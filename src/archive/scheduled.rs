//! Durable native schedules. All rows use the account's encrypted archive.

use super::{Archive, Result};
use crate::scheduling::{Record, State, Summary};
use rusqlite::{OptionalExtension, Row, params};

pub(super) const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS native_schedules (
        key_id TEXT PRIMARY KEY NOT NULL,
        chat TEXT NOT NULL,
        wire_chat TEXT NOT NULL,
        wire_author TEXT,
        message_id TEXT NOT NULL,
        scheduled_at INTEGER NOT NULL,
        text TEXT NOT NULL,
        state INTEGER NOT NULL CHECK(state BETWEEN 0 AND 7),
        reveal_key BLOB NOT NULL CHECK(length(reveal_key) = 32),
        envelope BLOB NOT NULL,
        UNIQUE(wire_chat, message_id)
    );
    CREATE INDEX IF NOT EXISTS native_schedules_chat_at
        ON native_schedules(chat, scheduled_at);
";

fn summary(row: &Row<'_>) -> rusqlite::Result<Summary> {
    let code: i64 = row.get(4)?;
    let state = State::from_code(code).ok_or(rusqlite::Error::IntegralValueOutOfRange(4, code))?;
    Ok(Summary {
        key_id: row.get(0)?,
        chat: row.get(1)?,
        at: row.get(2)?,
        text: row.get(3)?,
        state,
    })
}

impl Archive {
    /// Insert before the first network write. A collision is not a retry.
    pub(crate) fn insert_schedule(&self, record: &Record) -> Result<()> {
        self.connection.execute(
            "INSERT INTO native_schedules
             (key_id, chat, wire_chat, message_id, scheduled_at, text, state, reveal_key, envelope, wire_author)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                record.summary.key_id,
                record.summary.chat,
                record.wire_chat,
                record.message_id,
                record.summary.at,
                record.summary.text,
                record.summary.state.code(),
                record.reveal_key.as_slice(),
                record.envelope,
                record.wire_author,
            ],
        )?;
        Ok(())
    }

    /// An interrupted process must never silently replay a possibly accepted
    /// publication or cancellation. Keep its original identifiers for repair.
    pub(crate) fn recover_schedule_states(&self) -> Result<()> {
        self.connection.execute(
            "UPDATE native_schedules SET state = CASE
                WHEN state = ?1 THEN ?2
                WHEN state = ?3 THEN ?4 ELSE state END
             WHERE state IN (?1, ?3)",
            params![
                State::Publishing.code(),
                State::Uncertain.code(),
                State::Cancelling.code(),
                State::CancelUncertain.code()
            ],
        )?;
        Ok(())
    }

    pub(crate) fn schedules_for_chat(&self, chat: &str) -> Result<Vec<Summary>> {
        let mut stmt = self.connection.prepare(
            "SELECT key_id, chat, scheduled_at, text, state FROM native_schedules
             WHERE chat = ?1 ORDER BY
               CASE WHEN state IN (5, 6, 7) THEN 1 ELSE 0 END,
               scheduled_at, key_id",
        )?;
        let rows = stmt.query_map([chat], summary)?;
        rows.collect()
    }

    pub(crate) fn schedule_record(&self, key_id: &str) -> Result<Option<Record>> {
        self.connection.query_row(
            "SELECT key_id, chat, scheduled_at, text, state,
                    wire_chat, message_id, reveal_key, envelope, wire_author
             FROM native_schedules WHERE key_id = ?1",
            [key_id],
            |row| {
                let key = zeroize::Zeroizing::new(row.get::<_, Vec<u8>>(7)?);
                let reveal_key = key.as_slice().try_into().map_err(|_| {
                    rusqlite::Error::InvalidColumnType(
                        7, "reveal_key".into(), rusqlite::types::Type::Blob,
                    )
                })?;
                Ok(Record {
                    summary: summary(row)?,
                    wire_chat: row.get(5)?,
                    wire_author: row.get(9)?,
                    message_id: row.get(6)?,
                    reveal_key,
                    envelope: row.get(8)?,
                })
            },
        ).optional()
    }

    /// Compare-and-set: a delayed task cannot overwrite a newer server event.
    pub(crate) fn transition_schedule(
        &self, key_id: &str, from: State, to: State,
    ) -> Result<bool> {
        self.connection.execute(
            "UPDATE native_schedules SET state = ?3 WHERE key_id = ?1 AND state = ?2",
            params![key_id, from.code(), to.code()],
        ).map(|changed| changed != 0)
    }

    /// Persist the original sender even if a post notice has already
    /// advanced the state. Both database writes are atomic.
    pub(crate) fn settle_schedule_with_author(
        &self, key_id: &str, from: State, to: State, author: Option<&str>,
    ) -> Result<bool> {
        let batch = super::Batch::begin(&self.connection)?;
        if let Some(author) = author {
            self.connection.execute(
                "UPDATE native_schedules SET wire_author = COALESCE(wire_author, ?2) WHERE key_id = ?1",
                params![key_id, author],
            )?;
        }
        let changed = self.transition_schedule(key_id, from, to)?;
        batch.commit()?;
        Ok(changed)
    }

    /// An unrecognized/non-success post is not evidence of cancellation or
    /// delivery. Mark the pending publication as uncertain, preserving a later
    /// SUCCESS and not overriding completed or cancellation states.
    pub(crate) fn mark_schedule_post_uncertain(&self, key_id: &str) -> Result<bool> {
        self.connection.execute(
            "UPDATE native_schedules SET state = ?2 WHERE key_id = ?1 AND state IN (?3, ?4)",
            params![key_id, State::Uncertain.code(), State::Publishing.code(), State::Scheduled.code()],
        ).map(|changed| changed != 0)
    }

    /// A positive post event is stronger than a publication/cancel ACK. Keep
    /// the row for now so a duplicate notification is idempotent.
    pub(crate) fn mark_schedule_posted(&self, key_id: &str) -> Result<bool> {
        self.connection.execute(
            "UPDATE native_schedules SET state = ?2 WHERE key_id = ?1 AND state != ?2",
            params![key_id, State::Posted.code()],
        ).map(|changed| changed != 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(key_id: &str, chat: &str, state: State) -> Record {
        Record {
            summary: Summary {
                key_id: key_id.to_owned(),
                chat: chat.to_owned(),
                at: 1_800_001_000,
                text: "fixture".into(),
                state,
            },
            wire_chat: chat.to_owned(),
            wire_author: None,
            message_id: key_id.to_owned(),
            reveal_key: [9; 32],
            envelope: vec![1, 2, 3],
        }
    }

    #[test]
    fn durable_records_are_account_and_chat_scoped() {
        let a = Archive::in_memory().unwrap();
        let b = Archive::in_memory().unwrap();
        a.insert_schedule(&record("k1", "1@lid", State::Publishing)).unwrap();
        a.insert_schedule(&record("k2", "2@lid", State::Scheduled)).unwrap();
        assert_eq!(a.schedules_for_chat("1@lid").unwrap().len(), 1);
        assert!(b.schedules_for_chat("1@lid").unwrap().is_empty());
        assert!(a.insert_schedule(&record("k1", "1@lid", State::Publishing)).is_err());
        let stored = a.schedule_record("k1").unwrap().unwrap();
        assert_eq!(stored.reveal_key, [9; 32]);
        assert_eq!(stored.envelope, vec![1, 2, 3]);
        a.clear().unwrap();
        assert!(a.schedule_record("k1").unwrap().is_none());
    }

    #[test]
    fn original_group_author_survives_late_ack() {
        let archive = Archive::in_memory().unwrap();
        archive.insert_schedule(&record("g", "1-2@g.us", State::Publishing)).unwrap();
        archive.mark_schedule_posted("g").unwrap();
        assert!(!archive.settle_schedule_with_author("g", State::Publishing, State::Scheduled, Some("42@lid")).unwrap());
        let stored = archive.schedule_record("g").unwrap().unwrap();
        assert_eq!(stored.wire_author.as_deref(), Some("42@lid"));
        assert_eq!(stored.summary.state, State::Posted);
    }

    #[test]
    fn non_success_posts_never_override_a_confirmed_terminal_state() {
        let archive = Archive::in_memory().unwrap();
        archive.insert_schedule(&record("p", "1@lid", State::Scheduled)).unwrap();
        assert!(archive.mark_schedule_post_uncertain("p").unwrap());
        assert_eq!(archive.schedule_record("p").unwrap().unwrap().summary.state, State::Uncertain);
        assert!(archive.mark_schedule_posted("p").unwrap());
        assert!(!archive.mark_schedule_post_uncertain("p").unwrap());
        assert_eq!(archive.schedule_record("p").unwrap().unwrap().summary.state, State::Posted);
    }

    #[test]
    fn alias_merge_preserves_wire_reference_and_purge_preserves_active_rows() {
        let archive = Archive::in_memory().unwrap();
        archive.insert_schedule(&record("active", "42@lid", State::Scheduled)).unwrap();
        archive.insert_schedule(&record("done", "42@lid", State::Posted)).unwrap();
        archive.put_lid("42", "15550000000").unwrap();
        let phone = "15550000000@s.whatsapp.net";
        assert!(archive.schedules_for_chat("42@lid").unwrap().is_empty());
        assert_eq!(archive.schedules_for_chat(phone).unwrap().len(), 2);
        let active = archive.schedule_record("active").unwrap().unwrap();
        assert_eq!(active.wire_chat, "42@lid");
        archive.delete_chat(phone).unwrap();
        assert!(archive.schedule_record("done").unwrap().is_none());
        assert!(archive.schedule_record("active").unwrap().is_some());
    }

    #[test]
    fn interrupted_attempts_are_uncertain_and_late_acks_cannot_regress_posted() {
        let archive = Archive::in_memory().unwrap();
        archive.insert_schedule(&record("p", "1@lid", State::Publishing)).unwrap();
        archive.insert_schedule(&record("c", "1@lid", State::Cancelling)).unwrap();
        archive.recover_schedule_states().unwrap();
        assert_eq!(archive.schedule_record("p").unwrap().unwrap().summary.state, State::Uncertain);
        assert_eq!(archive.schedule_record("c").unwrap().unwrap().summary.state, State::CancelUncertain);
        assert!(archive.mark_schedule_posted("c").unwrap());
        assert!(!archive.transition_schedule("c", State::Cancelling, State::Cancelled).unwrap());
        assert!(!archive.mark_schedule_posted("c").unwrap());
        assert_eq!(archive.schedule_record("c").unwrap().unwrap().summary.state, State::Posted);
    }
}
