//! Native WhatsApp one-off scheduling. Only the server dispatches the message.
//! Persist the prepared reference and reveal key before authorizing a write.

use super::*;
use crate::scheduling::{self, Record, State, Summary};
use whatsapp_rust::features::{ScheduledAcknowledgement, ScheduledError};

impl Worker {
    pub(super) fn schedule_finished(&self, request: u64, chat: &str, result: Result<State, String>) {
        self.emit(Event::ScheduleFinished { request, chat: chat.to_owned(), result });
    }

    pub(super) fn load_schedules(&self, chat: &str) {
        if !self.privacy_ready {
            self.emit(Event::ScheduledList {
                chat: chat.to_owned(), result: Err("Account is still synchronizing".into()),
            });
            return;
        }
        let result = self.archive.schedules_for_chat(&self.canonical_str(chat))
            .map_err(|_| "Could not read scheduled messages".to_owned());
        self.emit(Event::ScheduledList { chat: chat.to_owned(), result });
    }

    pub(super) fn schedule_text(&mut self, request: u64, chat: ChatId, text: String, at: i64) {
        let text = text.trim().to_owned();
        if let Err(error) = scheduling::validate(&text, crate::util::now(), at) {
            self.schedule_finished(request, &chat, Err(error.to_owned()));
            return;
        }
        if !scheduling::supported_chat(&chat) || !self.destination_writable(&chat) {
            self.schedule_finished(request, &chat, Err("This chat cannot schedule messages".into()));
            return;
        }
        let (Some(client), Some(jid)) = (self.connected_client(), Self::jid_of(&chat)) else {
            self.schedule_finished(request, &chat, Err("Not connected to WhatsApp".into()));
            return;
        };
        let mut message = outgoing_text(text.clone(), None, &[]);
        self.apply_ephemeral(&chat, &mut message);
        let commands = self.commands.clone();
        let session = self.account_session;
        tokio::spawn(async move {
            let scheduler = client.scheduled();
            let mut prepared = match scheduler.prepare(jid.clone(), message, at as u64) {
                Ok(prepared) => prepared,
                Err(error) => {
                    let _ = commands.send(Command::ScheduleFailed { session, request, chat, error: error.to_string() });
                    return;
                }
            };
            let message_id = match prepared.message_ref() {
                Ok(reference) => reference.id().as_str().to_owned(),
                Err(error) => {
                    let _ = commands.send(Command::ScheduleFailed { session, request, chat, error: error.to_string() });
                    return;
                }
            };
            let key_id = prepared.reveal_key_id().to_owned();
            let record = Record {
                summary: Summary { key_id: key_id.clone(), chat: chat.clone(), at, text, state: State::Publishing },
                wire_chat: jid.to_string(),
                wire_author: None,
                message_id,
                reveal_key: *prepared.reveal_key().as_bytes(),
                envelope: prepared.envelope().encode_to_vec(),
            };
            let (proceed, stored) = tokio::sync::oneshot::channel();
            if commands.send(Command::SchedulePrepared {
                session, request, record: Box::new(record), proceed,
            }).is_err() || !matches!(stored.await, Ok(true)) {
                return;
            }

            // Do not retry an indeterminate write on reconnect or restart.
            let mut wire_author = None;
            let (to, error) = match prepared.publish().await {
                Ok(result) => {
                    wire_author = result.message_ref().ok()
                        .and_then(|reference| reference.sender().map(ToString::to_string));
                    match result.acknowledgement {
                    ScheduledAcknowledgement::Accepted => (State::Scheduled, None),
                    ScheduledAcknowledgement::Rejected { code } => (
                        State::Rejected, Some(format!("WhatsApp rejected the schedule ({code})")),
                    ),
                    _ => (State::Uncertain, None),
                    }
                }
                Err(error @ (ScheduledError::Disabled
                    | ScheduledError::MediaDisabled
                    | ScheduledError::OutsideWindow { .. }
                    | ScheduledError::InvalidTimestamp
                    | ScheduledError::AccountChanged)) => (State::Rejected, Some(error.to_string())),
                Err(_) => (State::Uncertain, None),
            };
            let _ = commands.send(Command::ScheduleSettled {
                session, request, chat, key_id, from: State::Publishing, to, error, wire_author,
            });
        });
    }

    pub(super) fn schedule_prepared(
        &self, session: u64, request: u64, mut record: Record,
        proceed: tokio::sync::oneshot::Sender<bool>,
    ) {
        if session != self.account_session {
            let _ = proceed.send(false);
            return;
        }
        let chat = record.summary.chat.clone();
        let canonical = self.canonical_str(&chat);
        if !self.destination_writable(&canonical) || self.connected_client().is_none() {
            let _ = proceed.send(false);
            self.schedule_finished(request, &chat, Err("Chat is no longer available for sending".into()));
            return;
        }
        record.summary.chat = canonical;
        if let Err(error) = self.archive.insert_schedule(&record) {
            log::warn!("could not persist native schedule: {error}");
            let _ = proceed.send(false);
            self.schedule_finished(request, &chat, Err("Could not save the schedule; nothing was sent".into()));
            return;
        }
        if proceed.send(true).is_err() {
            let _ = self.archive.transition_schedule(&record.summary.key_id, State::Publishing, State::Rejected);
            self.schedule_finished(request, &chat, Err("Schedule publication was interrupted".into()));
        }
        self.load_schedules(&chat);
    }

    pub(super) fn cancel_schedule(&mut self, request: u64, chat: ChatId, key_id: String) {
        if !self.privacy_ready {
            self.schedule_finished(request, &chat, Err("Account is still synchronizing".into()));
            return;
        }
        let Ok(Some(record)) = self.archive.schedule_record(&key_id) else {
            self.schedule_finished(request, &chat, Err("Scheduled message not found".into()));
            return;
        };
        if self.canonical_str(&record.summary.chat) != self.canonical_str(&chat)
            || !record.summary.state.can_cancel()
            || record.summary.at <= crate::util::now()
        {
            self.schedule_finished(request, &chat, Err("This scheduled message cannot be cancelled".into()));
            return;
        }
        let (Some(client), Some(jid)) = (self.connected_client(), Self::jid_of(&record.wire_chat)) else {
            self.schedule_finished(request, &chat, Err("Not connected to WhatsApp".into()));
            return;
        };
        let Ok(message_id) = whatsapp_rust::MessageId::new(&record.message_id) else {
            self.schedule_finished(request, &chat, Err("Invalid scheduled message reference".into()));
            return;
        };
        let author = record.wire_author.as_deref().and_then(Self::jid_of);
        if jid.is_group() && author.is_none() {
            self.schedule_finished(request, &chat, Err("Original group author unavailable; verify and cancel on your phone.".into()));
            return;
        }
        let previous = record.summary.state;
        if !matches!(self.archive.transition_schedule(&key_id, previous, State::Cancelling), Ok(true)) {
            self.schedule_finished(request, &chat, Err("The scheduled message changed; refresh the list".into()));
            return;
        }
        self.load_schedules(&chat);
        let session = self.account_session;
        let commands = self.commands.clone();
        tokio::spawn(async move {
            let (to, error) = match whatsapp_rust::MessageRef::new(&jid, message_id, author.as_ref(), true) {
                Ok(target) => match client.scheduled().unschedule(&target, &key_id).await {
                    Ok(result) => match result.acknowledgement {
                        ScheduledAcknowledgement::Accepted => (State::Cancelled, None),
                        ScheduledAcknowledgement::Rejected { code } => (previous, Some(format!("WhatsApp rejected cancellation ({code})"))),
                        _ => (State::CancelUncertain, None),
                    },
                    Err(_) => (State::CancelUncertain, None),
                },
                Err(error) => (previous, Some(error.to_string())),
            };
            let _ = commands.send(Command::ScheduleSettled {
                session, request, chat, key_id, from: State::Cancelling, to, error, wire_author: None,
            });
        });
    }

    pub(super) fn schedule_settled(
        &self, request: u64, chat: &str, key_id: &str,
        from: State, to: State, error: Option<String>, wire_author: Option<&str>,
    ) {
        // Retry only the local compare-and-set, never the network operation.
        let write = self.archive.settle_schedule_with_author(key_id, from, to, wire_author)
            .or_else(|first| {
                log::warn!("retrying local schedule settlement: {first}");
                self.archive.settle_schedule_with_author(key_id, from, to, wire_author)
            });
        let result = match write {
            Ok(true) => {
                if let Some(error) = error { Err(error) } else { Ok(to) }
            }
            Ok(false) => match self.archive.schedule_record(key_id) {
                Ok(Some(record)) => Ok(record.summary.state),
                _ => Err("Scheduled message state is unavailable".into()),
            },
            Err(error) => {
                log::warn!("could not settle native schedule: {error}");
                Ok(if from == State::Cancelling { State::CancelUncertain } else { State::Uncertain })
            }
        };
        self.schedule_finished(request, chat, result);
        self.load_schedules(chat);
    }

    pub(super) fn schedule_posted(&self, posted: &wa_events::ScheduledMessagePosted) {
        let key_id = posted.reveal_key_id.as_str();
        if let Ok(Some(record)) = self.archive.schedule_record(key_id) {
            let changed = if posted.was_posted() {
                self.archive.mark_schedule_posted(key_id)
            } else {
                self.archive.mark_schedule_post_uncertain(key_id)
            };
            match changed {
                Ok(true) => self.load_schedules(&record.summary.chat),
                Ok(false) => {}
                Err(error) => log::warn!("could not reconcile native schedule post: {error}"),
            }
        }
    }
}
