//! Native WhatsApp one-off scheduling. Only the server dispatches the message.
//! Persist the prepared reference and reveal key before authorizing a write.

use super::*;
use crate::scheduling::{self, ReceivedEnvelope, Record, State, Summary};
use whatsapp_rust::wacore::scheduled::{
    ScheduledMessage, ScheduledMessageMetadata, ScheduledRevealKey,
};

pub(super) struct HistorySchedule {
    envelope: ReceivedEnvelope,
    wire_chat: String,
    wire_author: Option<String>,
    own_key: Option<ScheduledRevealKey>,
}

pub(super) struct HistoryUnschedule {
    pub id: String,
    pub sender: Option<String>,
    pub from_me: bool,
    pub protocol: wa::message::ProtocolMessage,
}

/// Parse only authenticated history metadata. A recipient never gets a
/// reveal key from an ordinary history envelope.
pub(super) fn history_schedule(
    chat: &str,
    id: &str,
    info: &wa::WebMessageInfo,
    message: &wa::Message,
) -> Option<HistorySchedule> {
    let sealed = ScheduledMessage::from_message(message)?;
    let key = info.key.as_option()?;
    let from_me = key.from_me == Some(true);
    let meta = ScheduledMessageMetadata::from_history(info);
    if meta
        .as_ref()
        .is_some_and(|meta| meta.reveal_key_id.as_str() != sealed.reveal_key_id())
    {
        return None;
    }
    let raw = message.encode_to_vec();
    if raw.len() > 4 * 1024 * 1024 || sealed.reveal_key_id().len() > 256 {
        return None;
    }
    let sender = key
        .participant
        .clone()
        .or_else(|| (!chat.ends_with("@g.us")).then(|| chat.to_owned()))
        .unwrap_or_default();
    if !from_me && sender.is_empty() {
        return None;
    }
    Some(HistorySchedule {
        envelope: ReceivedEnvelope {
            key_id: sealed.reveal_key_id().to_owned(),
            chat: chat.to_owned(),
            sender,
            message_id: id.to_owned(),
            from_me,
            push_name: String::new(),
            at: meta
                .as_ref()
                .and_then(|meta| i64::try_from(meta.scheduled_at).ok())
                .filter(|at| *at > 0),
            raw,
        },
        wire_chat: key.remote_jid.clone().unwrap_or_else(|| chat.to_owned()),
        wire_author: key.participant.clone(),
        own_key: meta.and_then(|meta| meta.reveal_key),
    })
}

pub(super) fn is_sealed(message: &wa::Message) -> bool {
    use wa::message::conditional_reveal_message::ConditionalRevealMessageType;
    message
        .base_message()
        .conditional_reveal_message
        .as_option()
        .is_some_and(|reveal| {
            reveal.conditional_reveal_message_type
                == Some(ConditionalRevealMessageType::SCHEDULED_MESSAGE)
        })
}
use whatsapp_rust::features::{ScheduledAcknowledgement, ScheduledError};

pub(super) struct PendingSettlement {
    chat: String,
    from: State,
    to: State,
    wire_author: Option<String>,
}

impl Worker {
    /// Retry the recorded network outcome locally. Never publish or cancel
    /// a second time, and never let this stale outcome regress a server post.
    pub(super) fn pump_schedule_settlements(&mut self) {
        let pending = std::mem::take(&mut self.pending_schedule_settlements);
        for (key, settlement) in pending {
            match self.archive.settle_schedule_with_author(
                &key,
                settlement.from,
                settlement.to,
                settlement.wire_author.as_deref(),
            ) {
                Ok(_) => self.load_schedules(&self.canonical_str(&settlement.chat)),
                Err(_) => {
                    self.pending_schedule_settlements.insert(key, settlement);
                }
            }
        }
    }

    /// Persist only the encrypted body and routing metadata. A key attached
    /// to a sender's own metadata is NOT a recipient-side release.
    pub(super) fn receive_scheduled(&mut self, message: &wa::Message, info: &MessageInfo) {
        let Some(sealed) = ScheduledMessage::from_message(message) else {
            return;
        };
        let Some(chat) = self.message_chat(info) else {
            return;
        };
        if !scheduling::supported_chat(&chat) {
            return;
        }
        let sender = if info.source.is_from_me {
            self.me()
        } else {
            self.canonical(&info.source.sender)
        };
        let meta = info
            .meta_info
            .as_ref()
            .and_then(|meta| meta.scheduled.as_deref());
        if meta.is_some_and(|meta| meta.reveal_key_id.as_str() != sealed.reveal_key_id()) {
            return;
        }
        let raw = message.encode_to_vec();
        if raw.len() > 4 * 1024 * 1024 || sealed.reveal_key_id().len() > 256 {
            return;
        }
        let key_id = sealed.reveal_key_id().to_owned();
        let envelope = ReceivedEnvelope {
            key_id: key_id.clone(),
            chat,
            sender,
            message_id: info.id.to_string(),
            from_me: info.source.is_from_me,
            push_name: info.push_name.to_string(),
            at: meta
                .and_then(|meta| i64::try_from(meta.scheduled_at).ok())
                .filter(|at| *at > 0),
            raw,
        };
        let wire_chat = info.source.chat.to_non_ad_string();
        let wire_author = info
            .source
            .chat
            .is_group()
            .then(|| info.source.sender.to_string());
        let own_key = if info.source.is_from_me {
            meta.and_then(|meta| meta.reveal_key.as_ref())
        } else {
            None
        };
        self.retain_device_schedule(&envelope, &wire_chat, wire_author.as_deref(), own_key);
        self.file_released_schedule(&key_id);
    }

    pub(super) fn receive_history_schedule(&mut self, mut history: HistorySchedule) {
        if history.envelope.from_me && self.me_pn.is_none() && self.me_lid.is_none() {
            return;
        }
        history.envelope.chat = self.canonical_str(&history.envelope.chat);
        history.envelope.sender = if history.envelope.from_me {
            self.me()
        } else {
            self.canonical_str(&history.envelope.sender)
        };
        if !scheduling::supported_chat(&history.envelope.chat)
            || self.canonical_str(&history.wire_chat) != history.envelope.chat
        {
            return;
        }
        self.retain_device_schedule(
            &history.envelope,
            &history.wire_chat,
            history.wire_author.as_deref(),
            history.own_key.as_ref(),
        );
    }

    fn retain_device_schedule(
        &self,
        envelope: &ReceivedEnvelope,
        wire_chat: &str,
        author: Option<&str>,
        own_key: Option<&ScheduledRevealKey>,
    ) {
        if let Err(error) = self.archive.hold_received_schedule(envelope) {
            log::warn!("could not retain scheduled envelope: {error}");
            return;
        }
        let (true, Some(key), Some(at)) = (envelope.from_me, own_key, envelope.at) else {
            return;
        };
        let opened = wa::Message::decode_from_slice(&envelope.raw)
            .ok()
            .and_then(|sealed| {
                ScheduledMessage::from_message(&sealed)
                    .filter(|sealed| sealed.reveal_key_id() == envelope.key_id)
                    .and_then(|sealed| sealed.open(key).ok())
            });
        let Some(content) = opened.as_ref().and_then(classify) else {
            return;
        };
        // This is the sender's private schedule list, not the conversation.
        // Never feed an own-device key into the recipient reveal table.
        let text = match content {
            Content::Text { text, .. } => text,
            Content::Image { .. } | Content::Video { .. } => content.summary(),
            _ => return,
        };
        let record = Record {
            summary: Summary {
                key_id: envelope.key_id.clone(),
                chat: envelope.chat.clone(),
                at,
                text,
                state: if at > crate::util::now() {
                    State::Scheduled
                } else {
                    State::Uncertain
                },
            },
            wire_chat: wire_chat.to_owned(),
            wire_author: author.map(str::to_owned),
            message_id: envelope.message_id.clone(),
            reveal_key: *key.as_bytes(),
            envelope: envelope.raw.clone(),
        };
        match self.archive.import_own_schedule(&record, &envelope.sender) {
            Ok(true) => self.load_schedules(&envelope.chat),
            Ok(false) => {}
            Err(error) => log::warn!("could not import own-device schedule: {error}"),
        }
    }

    pub(super) fn schedule_revealed(&mut self, revealed: &wa_events::ScheduledMessageRevealed) {
        let key_id = revealed.reveal_key_id.as_str();
        if key_id.is_empty() || key_id.len() > 256 {
            return;
        }
        let chat = revealed.chat.as_ref().map(|chat| self.canonical(chat));
        let at = revealed
            .scheduled_at
            .and_then(|at| i64::try_from(at).ok())
            .filter(|at| *at > 0);
        match self.archive.hold_schedule_reveal(
            key_id,
            chat.as_deref(),
            at,
            crate::util::now(),
            revealed.reveal_key.as_bytes(),
        ) {
            Ok(()) => self.file_released_schedule(key_id),
            Err(error) => log::warn!("could not retain schedule release: {error}"),
        }
    }

    /// Reuse the worker's existing housekeeping tick for restart and early
    /// release recovery. No new timer, thread or local outgoing send.
    pub(super) fn pump_schedule_reveals(&mut self) {
        if !self.privacy_ready {
            return;
        }
        self.pump_schedule_posts();
        let now = crate::util::now();
        if let Ok(keys) = self.archive.ready_schedule_keys(now) {
            for key in keys {
                self.file_released_schedule(&key);
            }
        }
        let _ = self.archive.prune_schedule_payloads(now);
    }

    fn file_released_schedule(&mut self, key_id: &str) {
        if !self.privacy_ready {
            return;
        }
        let now = crate::util::now();
        let Ok(Some(released)) = self.archive.released_schedule(key_id, now) else {
            return;
        };
        let envelope = &released.envelope;
        let chat = self.canonical_str(&envelope.chat);
        let id = &envelope.message_id;
        // A database read failure is not proof of deletion. Preserve the
        // ciphertext and server key until we can check the archive again.
        let (Ok(existing), Ok(removed), Ok(through)) = (
            self.archive.message(&chat, id),
            self.archive.message_removed(&chat, id),
            self.archive.removal_point(&chat),
        ) else {
            return;
        };
        let already_filed = existing.is_some_and(|row| !row.content.is_placeholder());
        if already_filed || removed || through.is_some_and(|cutoff| released.at <= cutoff) {
            let _ = self.archive.finish_received_schedule(key_id, now);
            return;
        }
        let opened = wa::Message::decode_from_slice(&envelope.raw)
            .ok()
            .and_then(|sealed| {
                ScheduledMessage::from_message(&sealed)
                    .filter(|sealed| sealed.reveal_key_id() == key_id)
                    .and_then(|sealed| sealed.open(&released.key).ok())
            });
        let Some(message) = opened else {
            // The SDK authenticates the ciphertext. Never display invalid
            // data or attempt to interpret it by another method.
            log::warn!(
                "scheduled envelope did not authenticate; retaining ciphertext for recovery"
            );
            let _ = self.archive.forget_invalid_schedule_key(key_id);
            return;
        };
        let Some(content) = classify(&message) else {
            let _ = self.archive.finish_received_schedule(key_id, now);
            return;
        };
        // Accept ordinary message bodies only; don't route decrypted
        // schedule content through the protocol command dispatch path.
        if !matches!(
            &content,
            Content::Text { .. } | Content::Image { .. } | Content::Video { .. }
        ) {
            let _ = self.archive.finish_received_schedule(key_id, now);
            return;
        }
        let base = message.base_message();
        let row = Message {
            id: id.clone(),
            chat: chat.clone(),
            sender: self.canonical_str(&envelope.sender),
            sender_name: (!envelope.from_me && !envelope.push_name.is_empty())
                .then(|| envelope.push_name.clone()),
            from_me: envelope.from_me,
            timestamp: released.at,
            content,
            status: if envelope.from_me {
                Delivery::Sent
            } else {
                Delivery::None
            },
            delivered_at: None,
            read_at: None,
            quoted: self.quoted_of(base),
            reactions: Vec::new(),
            history_order: None,
            edited: false,
            mentions: self.mentions_of(&recorded_mention_ids(base)),
            forwarded: forwarded_of(base),
            thumbnail: thumbnail_of(base),
        };
        self.archive_message(
            row,
            Some(message.encode_to_vec()),
            Some(&envelope.push_name),
            false,
        );
        // Keep the sealed pair for retry on a failed SQLite write. Do not
        // emit another message after the normal archive has accepted its ID.
        if self
            .archive
            .message(&chat, id)
            .ok()
            .flatten()
            .is_some_and(|row| !row.content.is_placeholder())
        {
            let _ = self.archive.finish_received_schedule(key_id, now);
        }
    }

    pub(super) fn receive_unschedule(
        &mut self,
        chat: &str,
        id: &str,
        sender: &str,
        from_me: bool,
        protocol: &wa::message::ProtocolMessage,
    ) {
        let Some(target) = protocol.key.as_option() else {
            return;
        };
        if target
            .remote_jid
            .as_deref()
            .is_some_and(|target| self.canonical_str(target) != chat)
            || target
                .participant
                .as_deref()
                .is_some_and(|author| self.canonical_str(author) != sender)
        {
            return;
        }
        let now = crate::util::now();
        if let Err(error) = self.archive.cancel_received_schedule(chat, id, sender, now) {
            log::warn!("could not reconcile scheduled cancellation: {error}");
            return;
        }
        if from_me && matches!(self.archive.cancel_schedule_from_device(chat, id), Ok(true)) {
            self.load_schedules(chat);
        }
    }

    pub(super) fn schedule_finished(
        &self,
        request: u64,
        chat: &str,
        result: Result<State, String>,
    ) {
        self.emit(Event::ScheduleFinished {
            request,
            chat: chat.to_owned(),
            result,
        });
    }

    pub(super) fn load_schedules(&self, chat: &str) {
        if !self.privacy_ready {
            self.emit(Event::ScheduledList {
                chat: chat.to_owned(),
                result: Err("Account is still synchronizing".into()),
            });
            return;
        }
        let result = self
            .archive
            .schedules_for_chat(&self.canonical_str(chat))
            .map(|mut rows| {
                for row in &mut rows {
                    if let Some(pending) = self.pending_schedule_settlements.get(&row.key_id)
                        && row.state == pending.from
                    {
                        row.state = if pending.from == State::Cancelling {
                            State::CancelUncertain
                        } else {
                            State::Uncertain
                        };
                    }
                }
                rows
            })
            .map_err(|_| "Could not read scheduled messages".to_owned());
        self.emit(Event::ScheduledList {
            chat: chat.to_owned(),
            result,
        });
    }

    pub(super) fn schedule_text(&mut self, request: u64, chat: ChatId, text: String, at: i64) {
        let text = text.trim().to_owned();
        if let Err(error) = scheduling::validate(&text, crate::util::now(), at) {
            self.schedule_finished(request, &chat, Err(error.to_owned()));
            return;
        }
        if !scheduling::supported_chat(&chat) || !self.destination_writable(&chat) {
            self.schedule_finished(
                request,
                &chat,
                Err("This chat cannot schedule messages".into()),
            );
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
                    let _ = commands.send(Command::ScheduleFailed {
                        session,
                        request,
                        chat,
                        error: error.to_string(),
                    });
                    return;
                }
            };
            let message_id = match prepared.message_ref() {
                Ok(reference) => reference.id().as_str().to_owned(),
                Err(error) => {
                    let _ = commands.send(Command::ScheduleFailed {
                        session,
                        request,
                        chat,
                        error: error.to_string(),
                    });
                    return;
                }
            };
            let key_id = prepared.reveal_key_id().to_owned();
            let record = Record {
                summary: Summary {
                    key_id: key_id.clone(),
                    chat: chat.clone(),
                    at,
                    text,
                    state: State::Publishing,
                },
                wire_chat: jid.to_string(),
                wire_author: None,
                message_id,
                reveal_key: *prepared.reveal_key().as_bytes(),
                envelope: prepared.envelope().encode_to_vec(),
            };
            let (proceed, stored) = tokio::sync::oneshot::channel();
            if commands
                .send(Command::SchedulePrepared {
                    session,
                    request,
                    record: Box::new(record),
                    proceed,
                })
                .is_err()
                || !matches!(stored.await, Ok(true))
            {
                return;
            }

            // Do not retry an indeterminate write on reconnect or restart.
            let mut wire_author = None;
            let (to, error) = match prepared.publish().await {
                Ok(result) => {
                    wire_author = result
                        .message_ref()
                        .ok()
                        .and_then(|reference| reference.sender().map(ToString::to_string));
                    match result.acknowledgement {
                        ScheduledAcknowledgement::Accepted => (State::Scheduled, None),
                        ScheduledAcknowledgement::Rejected { code } => (
                            State::Rejected,
                            Some(format!("WhatsApp rejected the schedule ({code})")),
                        ),
                        _ => (State::Uncertain, None),
                    }
                }
                Err(
                    error @ (ScheduledError::Disabled
                    | ScheduledError::MediaDisabled
                    | ScheduledError::OutsideWindow { .. }
                    | ScheduledError::InvalidTimestamp
                    | ScheduledError::AccountChanged),
                ) => (State::Rejected, Some(error.to_string())),
                Err(_) => (State::Uncertain, None),
            };
            let _ = commands.send(Command::ScheduleSettled {
                session,
                request,
                chat,
                key_id,
                from: State::Publishing,
                to,
                error,
                wire_author,
            });
        });
    }

    pub(super) fn schedule_prepared(
        &self,
        session: u64,
        request: u64,
        mut record: Record,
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
            self.schedule_finished(
                request,
                &chat,
                Err("Chat is no longer available for sending".into()),
            );
            return;
        }
        record.summary.chat = canonical;
        if let Err(error) = self.archive.persist_schedule_before_publish(&record) {
            log::warn!("could not persist native schedule: {error}");
            let _ = proceed.send(false);
            self.schedule_finished(
                request,
                &chat,
                Err("Could not save the schedule; nothing was sent".into()),
            );
            return;
        }
        if proceed.send(true).is_err() {
            let _ = self.archive.transition_schedule(
                &record.summary.key_id,
                State::Publishing,
                State::Rejected,
            );
            self.schedule_finished(
                request,
                &chat,
                Err("Schedule publication was interrupted".into()),
            );
        }
        self.load_schedules(&chat);
    }

    pub(super) fn cancel_schedule(&mut self, request: u64, chat: ChatId, key_id: String) {
        if !self.privacy_ready {
            self.schedule_finished(request, &chat, Err("Account is still synchronizing".into()));
            return;
        }
        if self.pending_schedule_settlements.contains_key(&key_id) {
            self.schedule_finished(request, &chat, Err("A local schedule update is awaiting recovery; check WhatsApp before trying again.".into()));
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
            self.schedule_finished(
                request,
                &chat,
                Err("This scheduled message cannot be cancelled".into()),
            );
            return;
        }
        let (Some(client), Some(jid)) = (self.connected_client(), Self::jid_of(&record.wire_chat))
        else {
            self.schedule_finished(request, &chat, Err("Not connected to WhatsApp".into()));
            return;
        };
        let Ok(message_id) = whatsapp_rust::MessageId::new(&record.message_id) else {
            self.schedule_finished(
                request,
                &chat,
                Err("Invalid scheduled message reference".into()),
            );
            return;
        };
        let author = record.wire_author.as_deref().and_then(Self::jid_of);
        if jid.is_group() && author.is_none() {
            self.schedule_finished(
                request,
                &chat,
                Err("Original group author unavailable; verify and cancel on your phone.".into()),
            );
            return;
        }
        let previous = record.summary.state;
        if !matches!(
            self.archive.begin_schedule_cancel(&key_id, previous),
            Ok(true)
        ) {
            self.schedule_finished(
                request,
                &chat,
                Err("The scheduled message changed; refresh the list".into()),
            );
            return;
        }
        self.load_schedules(&chat);
        let session = self.account_session;
        let commands = self.commands.clone();
        tokio::spawn(async move {
            let (to, error) =
                match whatsapp_rust::MessageRef::new(&jid, message_id, author.as_ref(), true) {
                    Ok(target) => match client.scheduled().unschedule(&target, &key_id).await {
                        Ok(result) => match result.acknowledgement {
                            ScheduledAcknowledgement::Accepted => (State::Cancelled, None),
                            ScheduledAcknowledgement::Rejected { code } => (
                                previous,
                                Some(format!("WhatsApp rejected cancellation ({code})")),
                            ),
                            _ => (State::CancelUncertain, None),
                        },
                        Err(_) => (State::CancelUncertain, None),
                    },
                    Err(error) => (previous, Some(error.to_string())),
                };
            let _ = commands.send(Command::ScheduleSettled {
                session,
                request,
                chat,
                key_id,
                from: State::Cancelling,
                to,
                error,
                wire_author: None,
            });
        });
    }

    pub(super) fn schedule_settled(
        &mut self,
        request: u64,
        chat: &str,
        key_id: &str,
        transition: (State, State),
        error: Option<String>,
        wire_author: Option<&str>,
    ) {
        let (from, to) = transition;
        // Retry only the local compare-and-set, never the network operation.
        let write = self
            .archive
            .settle_schedule_with_author(key_id, from, to, wire_author)
            .or_else(|first| {
                log::warn!("retrying local schedule settlement: {first}");
                self.archive
                    .settle_schedule_with_author(key_id, from, to, wire_author)
            });
        let result = match write {
            Ok(true) => {
                if let Some(error) = error {
                    Err(error)
                } else {
                    Ok(to)
                }
            }
            Ok(false) => match self.archive.schedule_record(key_id) {
                Ok(Some(record)) => Ok(record.summary.state),
                _ => Err("Scheduled message state is unavailable".into()),
            },
            Err(error) => {
                log::warn!("could not settle native schedule: {error}");
                self.pending_schedule_settlements.insert(
                    key_id.to_owned(),
                    PendingSettlement {
                        chat: chat.to_owned(),
                        from,
                        to,
                        wire_author: wire_author.map(str::to_owned),
                    },
                );
                Ok(if from == State::Cancelling {
                    State::CancelUncertain
                } else {
                    State::Uncertain
                })
            }
        };
        self.schedule_finished(request, chat, result);
        self.load_schedules(chat);
    }

    pub(super) fn schedule_posted(&mut self, posted: &wa_events::ScheduledMessagePosted) {
        let key_id = posted.reveal_key_id.as_str();
        if key_id.is_empty() || key_id.len() > 256 {
            return;
        }
        if let Err(error) =
            self.archive
                .remember_schedule_post(key_id, posted.was_posted(), crate::util::now())
        {
            log::warn!("could not retain schedule post: {error}");
            return;
        }
        self.pump_schedule_reveals();
    }

    fn pump_schedule_posts(&self) {
        let Ok(posts) = self.archive.pending_schedule_posts() else {
            return;
        };
        let sender = self.me();
        if sender == "me" || sender.is_empty() {
            return;
        }
        for (key, success) in posts {
            if let Ok(Some(record)) = self.archive.schedule_record(&key) {
                match self.archive.apply_schedule_post(
                    &record,
                    success,
                    &sender,
                    crate::util::now(),
                ) {
                    Ok(()) => self.load_schedules(&record.summary.chat),
                    Err(error) => log::warn!("could not reconcile native schedule post: {error}"),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use whatsapp_rust::wacore::scheduled::seal;

    const PEER: &str = "15550000123@s.whatsapp.net";
    const ME: &str = "15550000124@s.whatsapp.net";

    fn own_history(key_id: &str, at: i64) -> wa::Conversation {
        let sealed = seal(
            wa::Message::text("phone schedule"),
            key_id.into(),
            &mut rand::rng(),
        )
        .unwrap();
        let mut info = wa::WebMessageInfo::default();
        {
            let key = info.key.get_or_insert_default();
            key.id = Some(format!("id-{key_id}"));
            key.remote_jid = Some(PEER.into());
            key.from_me = Some(true);
        }
        {
            let metadata = info.scheduled_message_metadata.get_or_insert_default();
            metadata.reveal_key_id = Some(key_id.into());
            metadata.scheduled_time = Some(at as u64);
            metadata.reveal_key = Some(sealed.reveal_key.as_bytes().to_vec());
        }
        info.message_timestamp = Some(crate::util::now().max(0) as u64);
        info.message = MessageField::some(sealed.message);
        let mut entry = wa::HistorySyncMsg::default();
        entry.message = MessageField::some(info);
        let mut chat = wa::Conversation::default();
        chat.id = PEER.into();
        chat.messages.push(entry);
        chat
    }

    fn import_history(worker: &mut Worker, chat: wa::Conversation) {
        worker.apply_history(
            ParsedHistory {
                chats: vec![parse_conversation(chat)],
                push_names: Vec::new(),
                lids: Vec::new(),
                stickers: Vec::new(),
            },
            true,
        );
    }

    #[test]
    fn native_schedule_own_phone_history_is_private_until_server_post() {
        let (mut worker, _, _, _) = super::super::receipt_tests::worker();
        worker.me_pn = Some(ME.into());
        let at = crate::util::now() - 60;
        let conversation = own_history("past", at);
        import_history(&mut worker, conversation.clone());
        let record = worker.archive.schedule_record("past").unwrap().unwrap();
        assert_eq!(record.summary.state, State::Uncertain);
        assert_eq!(record.summary.text, "phone schedule");
        assert!(worker.archive.message(PEER, "id-past").unwrap().is_none());
        assert!(
            worker
                .archive
                .released_schedule("past", crate::util::now())
                .unwrap()
                .is_none()
        );
        worker
            .archive
            .remember_schedule_post("past", true, crate::util::now())
            .unwrap();
        worker.pump_schedule_reveals();
        let delivered = worker.archive.message(PEER, "id-past").unwrap().unwrap();
        assert_eq!(delivered.content, Content::text("phone schedule"));
        assert!(delivered.from_me);
        assert_eq!(delivered.timestamp, at);
        assert_eq!(
            worker
                .archive
                .schedule_record("past")
                .unwrap()
                .unwrap()
                .summary
                .state,
            State::Posted
        );
        import_history(&mut worker, conversation);
        worker.pump_schedule_reveals();
        assert_eq!(worker.archive.messages(PEER, None, 10).unwrap().len(), 1);
    }

    #[test]
    fn native_schedule_history_cancellation_precedes_old_snapshot() {
        let (mut worker, _, _, _) = super::super::receipt_tests::worker();
        worker.me_pn = Some(ME.into());
        let mut chat = own_history("future", crate::util::now() + 600);
        let mut target = wa::MessageKey::default();
        target.id = Some("id-future".into());
        target.remote_jid = Some(PEER.into());
        target.from_me = Some(true);
        let mut protocol = wa::message::ProtocolMessage::default();
        protocol.r#type = Some(wa::message::protocol_message::Type::MESSAGE_UNSCHEDULE);
        protocol.key = MessageField::some(target);
        let mut body = wa::Message::default();
        body.protocol_message = MessageField::some(protocol);
        let mut info = wa::WebMessageInfo::default();
        let key = info.key.get_or_insert_default();
        key.id = Some("cancel-future".into());
        key.remote_jid = Some(PEER.into());
        key.from_me = Some(true);
        info.message = MessageField::some(body);
        let mut entry = wa::HistorySyncMsg::default();
        entry.message = MessageField::some(info);
        chat.messages.push(entry);
        import_history(&mut worker, chat);
        assert!(worker.archive.schedule_record("future").unwrap().is_none());
        assert!(worker.archive.message(PEER, "id-future").unwrap().is_none());
    }
}
