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
        matches!(self, Self::Scheduled | Self::Uncertain | Self::CancelUncertain)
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
    pub message_id: String,
    pub reveal_key: [u8; 32],
    pub envelope: Vec<u8>,
}

impl fmt::Debug for Record {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScheduleRecord")
            .field("state", &self.summary.state)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert!(!State::Posted.can_cancel());
        assert!(!State::Cancelled.can_cancel());
    }
}
