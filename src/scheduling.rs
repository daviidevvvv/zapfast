//! State and validation for the native WhatsApp scheduled-message integration.
//! A schedule is published by the server, not by a local timer.

use std::fmt;

pub const MIN_DELAY: i64 = 10 * 60;
pub const MAX_DELAY: i64 = 14 * 24 * 60 * 60;
pub const MAX_TEXT_BYTES: usize = 64 * 1024;

/// The SDK still checks the account's actual server-side feature flags and
/// scheduling window at publication time. This is only an early UI guard.
pub fn validate(text: &str, now: i64, at: i64) -> Result<(), &'static str> {
    if text.trim().is_empty() {
        return Err("Write a message first");
    }
    if text.len() > MAX_TEXT_BYTES {
        return Err("The scheduled message is too long");
    }
    if !matches!(at.checked_sub(now), Some(delay) if (MIN_DELAY..=MAX_DELAY).contains(&delay)) {
        return Err("Choose a time between 10 minutes and 14 days from now");
    }
    Ok(())
}

pub fn supported_chat(chat: &str) -> bool {
    chat.rsplit_once('@').is_some_and(|(user, server)| {
        !user.is_empty() && matches!(server, "s.whatsapp.net" | "lid" | "g.us")
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Publishing,
    Scheduled,
    Uncertain,
    Cancelling,
    CancelUncertain,
    Cancelled,
    Rejected,
    Posted,
}

impl State {
    pub(crate) const fn code(self) -> i64 {
        match self {
            Self::Publishing => 0,
            Self::Scheduled => 1,
            Self::Uncertain => 2,
            Self::Cancelling => 3,
            Self::CancelUncertain => 4,
            Self::Cancelled => 5,
            Self::Rejected => 6,
            Self::Posted => 7,
        }
    }

    pub(crate) fn from_code(code: i64) -> Option<Self> {
        Some(match code {
            0 => Self::Publishing,
            1 => Self::Scheduled,
            2 => Self::Uncertain,
            3 => Self::Cancelling,
            4 => Self::CancelUncertain,
            5 => Self::Cancelled,
            6 => Self::Rejected,
            7 => Self::Posted,
            _ => return None,
        })
    }

    pub fn can_cancel(self) -> bool {
        // An uncertain cancellation may already have reached the server.
        // Require reconciliation before repeating it.
        matches!(self, Self::Scheduled | Self::Uncertain)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Publishing => "Publishing",
            Self::Scheduled => "Scheduled",
            Self::Uncertain => "Publication not confirmed",
            Self::Cancelling => "Cancelling",
            Self::CancelUncertain => "Cancellation not confirmed",
            Self::Cancelled => "Cancelled",
            Self::Rejected => "Rejected",
            Self::Posted => "Posted by WhatsApp",
        }
    }
}

/// UI-facing fields only. Never expose the reveal key or sealed payload to a
/// view, a diagnostic log or a process-wide settings file.
#[derive(Clone, PartialEq, Eq)]
pub struct Summary {
    pub key_id: String,
    pub chat: String,
    pub at: i64,
    pub text: String,
    pub state: State,
}

impl fmt::Debug for Summary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScheduleSummary")
            .field("state", &self.state)
            .field("at", &self.at)
            .finish_non_exhaustive()
    }
}

/// Stored only in the owning account's encrypted SQLite archive. No Debug
/// output containing its identifiers, text, envelope, or key.
pub struct Record {
    pub summary: Summary,
    pub wire_chat: String,
    pub wire_author: Option<String>,
    pub message_id: String,
    pub reveal_key: [u8; 32],
    pub envelope: Vec<u8>,
}

impl Drop for Record {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.reveal_key.zeroize();
    }
}

impl fmt::Debug for Record {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScheduleRecord")
            .field("state", &self.summary.state)
            .finish_non_exhaustive()
    }
}

/// A conditional envelope is never inserted into the visible message table
/// before the server releases it. Its ciphertext remains account-local.
pub(crate) struct ReceivedEnvelope {
    pub key_id: String,
    pub chat: String,
    pub sender: String,
    pub message_id: String,
    pub from_me: bool,
    pub push_name: String,
    pub at: Option<i64>,
    pub raw: Vec<u8>,
}

/// A server release matched to a retained envelope. The SDK key zeroizes
/// itself on drop and is never exposed to the UI.
pub(crate) struct ReleasedEnvelope {
    pub envelope: ReceivedEnvelope,
    pub at: i64,
    pub key: whatsapp_rust::wacore::scheduled::ScheduledRevealKey,
}

/// A user-composed one-off message. The original composer is only cleared
/// after the server accepts the schedule or a durable uncertain record exists.
pub struct Form {
    pub text: String,
    pub original: String,
    pub date: String,
    pub hour: i8,
    pub minute: i8,
    pub custom_minutes: u32,
    pub error: Option<String>,
}

impl Default for Form {
    fn default() -> Self {
        Self {
            text: String::new(),
            original: String::new(),
            date: String::new(),
            hour: 9,
            minute: 0,
            custom_minutes: 120,
            error: None,
        }
    }
}

impl Form {
    pub fn new(text: String, custom_minutes: u32, now: i64) -> Self {
        let mut form = Self {
            original: text.clone(),
            text,
            custom_minutes: custom_minutes.clamp(10, 14 * 24 * 60),
            ..Self::default()
        };
        form.relative(now, 60);
        form
    }

    pub fn relative(&mut self, now: i64, minutes: u32) {
        let at = now.saturating_add(i64::from(minutes) * 60);
        // Round up rather than unexpectedly choosing an earlier time.
        let at = if i64::from(minutes) * 60 >= MAX_DELAY {
            at.div_euclid(60).saturating_mul(60)
        } else {
            at.saturating_add(59).div_euclid(60).saturating_mul(60)
        };
        if let Ok(stamp) = jiff::Timestamp::from_second(at) {
            let when = stamp.to_zoned_datetime(jiff::tz::TimeZone::system());
            self.date = when.date().to_string();
            self.hour = when.hour();
            self.minute = when.minute();
            self.error = None;
        }
    }

    pub fn tomorrow_morning(&mut self) {
        if let Ok(date) = crate::util::today().tomorrow() {
            self.date = date.to_string();
            self.hour = 9;
            self.minute = 0;
            self.error = None;
        }
    }

    pub fn timestamp(&self) -> Result<i64, &'static str> {
        let date = self.date.parse::<jiff::civil::Date>().map_err(|_| "Enter a valid date (YYYY-MM-DD)")?;
        resolve_local(date, self.hour, self.minute, jiff::tz::TimeZone::system())
    }
}

/// Resolve a local wall-clock minute explicitly. On a daylight-saving gap or
/// fold the user must choose another minute rather than silently sending early
/// or late. This bounded scan runs only when confirming the dialog.
fn resolve_local(
    date: jiff::civil::Date, hour: i8, minute: i8, zone: jiff::tz::TimeZone,
) -> Result<i64, &'static str> {
    if !(0..24).contains(&hour) || !(0..60).contains(&minute) {
        return Err("Enter a valid time");
    }
    let start = date.to_zoned_datetime(zone.clone()).ok()
        .and_then(|z| z.start_of_day().ok())
        .ok_or("Date is outside the supported range")?.timestamp().as_second();
    let end = date.tomorrow().ok()
        .and_then(|d| d.to_zoned_datetime(zone.clone()).ok())
        .and_then(|z| z.start_of_day().ok())
        .ok_or("Date is outside the supported range")?.timestamp().as_second();
    let mut matched = None;
    for at in (start..end).step_by(60) {
        let Ok(stamp) = jiff::Timestamp::from_second(at) else { continue; };
        let local = stamp.to_zoned_datetime(zone.clone());
        if local.date() == date && local.hour() == hour && local.minute() == minute {
            if matched.replace(at).is_some() {
                return Err("This time occurs twice because the clock changes; choose another minute");
            }
        }
    }
    matched.ok_or("This time does not exist in the local time zone")
}

pub struct Pending {
    pub request: u64,
    pub chat: String,
    pub clear_text: Option<String>,
}

pub fn label(locale: crate::i18n::Locale, state: State) -> &'static str {
    if locale != crate::i18n::Locale::Italian {
        return state.label();
    }
    match state {
        State::Publishing => "Pubblicazione in corso",
        State::Scheduled => "Programmato",
        State::Uncertain => "Invio non confermato",
        State::Cancelling => "Annullamento in corso",
        State::CancelUncertain => "Annullamento non confermato",
        State::Cancelled => "Annullato",
        State::Rejected => "Rifiutato",
        State::Posted => "Pubblicato da WhatsApp",
    }
}

/// An elapsed delivery time alone does not prove that the server posted it.
pub fn label_at(locale: crate::i18n::Locale, state: State, at: i64, now: i64) -> &'static str {
    if state == State::Scheduled && at <= now {
        if locale == crate::i18n::Locale::Italian {
            "In attesa di verifica"
        } else {
            "Awaiting verification"
        }
    } else {
        label(locale, state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elapsed_schedules_are_not_displayed_as_confirmed_posts() {
        use crate::i18n::Locale;
        assert_eq!(label_at(Locale::Italian, State::Scheduled, 100, 100), "In attesa di verifica");
        assert_eq!(label_at(Locale::Italian, State::Scheduled, 101, 100), "Programmato");
        assert_eq!(label_at(Locale::Italian, State::Posted, 100, 101), "Pubblicato da WhatsApp");
    }

    #[test]
    fn resolves_local_time_and_rejects_clock_gaps_and_folds() {
        let zone = jiff::tz::TimeZone::get("Europe/Rome").unwrap();
        let date = jiff::civil::date(2026, 12, 15);
        let at = resolve_local(date, 17, 0, zone.clone()).unwrap();
        let expected = "2026-12-15T16:00:00Z".parse::<jiff::Timestamp>().unwrap();
        assert_eq!(at, expected.as_second());
        assert!(resolve_local(jiff::civil::date(2027, 3, 28), 2, 30, zone.clone()).is_err());
        assert!(resolve_local(jiff::civil::date(2027, 10, 31), 2, 30, zone).is_err());
    }

    #[test]
    fn validates_inclusive_window_without_overflow() {
        let now = 1_800_000_000;
        assert!(validate("hello", now, now + MIN_DELAY).is_ok());
        assert!(validate("hello", now, now + MAX_DELAY).is_ok());
        assert!(validate("hello", now, now + MIN_DELAY - 1).is_err());
        assert!(validate("hello", now, now + MAX_DELAY + 1).is_err());
        assert!(validate("hello", i64::MIN, i64::MAX).is_err());
        assert!(validate(" ", now, now + 900).is_err());
        assert!(validate(&"a".repeat(MAX_TEXT_BYTES + 1), now, now + 900).is_err());
    }

    #[test]
    fn only_direct_and_group_chats_are_supported() {
        for chat in ["1@s.whatsapp.net", "2@lid", "3@g.us"] {
            assert!(supported_chat(chat));
        }
        for chat in ["1@bot", "1@newsletter", "status@broadcast", "@lid", "bad"] {
            assert!(!supported_chat(chat));
        }
    }

    #[test]
    fn states_round_trip_and_terminal_states_cannot_be_cancelled() {
        for code in 0..=7 {
            let state = State::from_code(code).unwrap();
            assert_eq!(state.code(), code);
        }
        assert!(State::from_code(8).is_none());
        assert!(State::Scheduled.can_cancel());
        assert!(State::Uncertain.can_cancel());
        assert!(!State::CancelUncertain.can_cancel());
        assert!(!State::Posted.can_cancel());
        assert!(!State::Cancelled.can_cancel());
    }
}
