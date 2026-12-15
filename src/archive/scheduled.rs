//! Durable native schedules. All rows use the account's encrypted archive.

use super::{Archive, Result};
use crate::scheduling::{ReceivedEnvelope, Record, ReleasedEnvelope, State, Summary};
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
    CREATE INDEX IF NOT EXISTS native_schedule_terminal_payload
        ON native_schedules(state, scheduled_at) WHERE length(envelope) > 0;
    CREATE TABLE IF NOT EXISTS native_schedule_inbox (
        key_id TEXT PRIMARY KEY NOT NULL,
        chat TEXT NOT NULL,
        sender TEXT NOT NULL,
        message_id TEXT NOT NULL,
        from_me INTEGER NOT NULL,
        push_name TEXT NOT NULL,
        scheduled_at INTEGER,
        raw BLOB NOT NULL
    );
    CREATE INDEX IF NOT EXISTS native_schedule_inbox_target
        ON native_schedule_inbox(chat, message_id, sender);
    CREATE TABLE IF NOT EXISTS native_schedule_reveals (
        key_id TEXT PRIMARY KEY NOT NULL,
        chat TEXT,
        scheduled_at INTEGER,
        received_at INTEGER NOT NULL,
        reveal_key BLOB CHECK(reveal_key IS NULL OR length(reveal_key) = 32)
    );
    CREATE INDEX IF NOT EXISTS native_schedule_reveals_pending
        ON native_schedule_reveals(received_at, key_id) WHERE reveal_key IS NOT NULL;
    CREATE TABLE IF NOT EXISTS native_schedule_posts (
        key_id TEXT PRIMARY KEY NOT NULL,
        success INTEGER NOT NULL,
        received_at INTEGER NOT NULL
    );
    CREATE INDEX IF NOT EXISTS native_schedule_posts_received
        ON native_schedule_posts(received_at, key_id);
    CREATE TABLE IF NOT EXISTS native_schedule_unscheduled (
        chat TEXT NOT NULL,
        message_id TEXT NOT NULL,
        sender TEXT NOT NULL,
        PRIMARY KEY(chat, message_id, sender)
    );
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
    /// Keep a sealed message away from normal chat, search and notification
    /// code. A release/cancellation tombstone prevents old replays reviving it.
    pub(crate) fn hold_received_schedule(&self, envelope: &ReceivedEnvelope) -> Result<bool> {
        self.connection.execute(
            "INSERT OR IGNORE INTO native_schedule_inbox
                (key_id, chat, sender, message_id, from_me, push_name, scheduled_at, raw)
             SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8
             WHERE NOT EXISTS (SELECT 1 FROM native_schedule_reveals WHERE key_id = ?1 AND reveal_key IS NULL)
               AND NOT EXISTS (SELECT 1 FROM native_schedule_unscheduled WHERE chat = ?2 AND message_id = ?4 AND sender = ?3)",
            params![envelope.key_id, envelope.chat, envelope.sender, envelope.message_id,
                envelope.from_me, envelope.push_name, envelope.at, envelope.raw],
        ).map(|changed| changed != 0)
    }

    /// The release may arrive before the encrypted message. A duplicate
    /// cannot overwrite a previously consumed key or its original metadata.
    pub(crate) fn hold_schedule_reveal(
        &self,
        key_id: &str,
        chat: Option<&str>,
        at: Option<i64>,
        received_at: i64,
        key: &[u8; 32],
    ) -> Result<()> {
        self.connection.execute(
            "INSERT INTO native_schedule_reveals
             (key_id, chat, scheduled_at, received_at, reveal_key) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(key_id) DO UPDATE SET
                 reveal_key = excluded.reveal_key,
                 chat = COALESCE(native_schedule_reveals.chat, excluded.chat),
                 scheduled_at = COALESCE(native_schedule_reveals.scheduled_at, excluded.scheduled_at)
             WHERE native_schedule_reveals.reveal_key IS NOT NULL
               AND (native_schedule_reveals.chat IS NULL OR excluded.chat IS NULL OR native_schedule_reveals.chat = excluded.chat)
               AND (native_schedule_reveals.scheduled_at IS NULL OR excluded.scheduled_at IS NULL OR native_schedule_reveals.scheduled_at = excluded.scheduled_at)",
            params![key_id, chat, at, received_at, key.as_slice()],
        )?;
        Ok(())
    }

    /// A corrupt release key is not a cancellation or a consumed message.
    /// Keep the envelope and allow an authentic later release to recover it.
    pub(crate) fn forget_invalid_schedule_key(&self, key_id: &str) -> Result<()> {
        self.connection.execute(
            "DELETE FROM native_schedule_reveals WHERE key_id = ?1 AND reveal_key IS NOT NULL",
            [key_id],
        )?;
        Ok(())
    }

    /// Retire crypto payloads only after confirmed delivery, or after a
    /// rejected/confirmed-cancelled schedule has passed a seven-day grace.
    /// Keep the history row and replay barriers; never scrub uncertain work.
    pub(crate) fn prune_schedule_payloads(&self, now: i64) -> Result<usize> {
        self.connection.execute(
            "UPDATE native_schedules SET reveal_key = zeroblob(32), envelope = X''
             WHERE key_id IN (SELECT key_id FROM native_schedules
                WHERE length(envelope) > 0 AND
                 ((state = ?1 AND EXISTS (SELECT 1 FROM native_schedule_reveals r
                     WHERE r.key_id = native_schedules.key_id AND r.reveal_key IS NULL))
                  OR (state IN (?2, ?3) AND scheduled_at <= ?4))
                LIMIT 64)",
            params![
                State::Posted.code(),
                State::Cancelled.code(),
                State::Rejected.code(),
                now.saturating_sub(7 * 86400)
            ],
        )
    }

    pub(crate) fn ready_schedule_keys(&self, now: i64) -> Result<Vec<String>> {
        let mut stmt = self.connection.prepare(
            "SELECT e.key_id FROM native_schedule_inbox e JOIN native_schedule_reveals r USING(key_id)
             WHERE r.reveal_key IS NOT NULL AND COALESCE(e.scheduled_at, 0) <= ?1
               AND COALESCE(r.scheduled_at, 0) <= ?1
               AND (r.chat IS NULL OR r.chat = e.chat)
               AND NOT EXISTS (SELECT 1 FROM native_schedule_unscheduled c
                   WHERE c.chat = e.chat AND c.message_id = e.message_id AND c.sender = e.sender)
               AND (r.scheduled_at IS NULL OR e.scheduled_at IS NULL OR r.scheduled_at = e.scheduled_at)
             ORDER BY r.received_at, e.key_id LIMIT 32",
        )?;
        let rows = stmt.query_map([now], |row| row.get(0))?;
        rows.collect()
    }

    pub(crate) fn released_schedule(
        &self,
        key_id: &str,
        now: i64,
    ) -> Result<Option<ReleasedEnvelope>> {
        self.connection.query_row(
            "SELECT e.key_id, e.chat, e.sender, e.message_id, e.from_me, e.push_name,
                    e.scheduled_at, e.raw, COALESCE(e.scheduled_at, r.scheduled_at, r.received_at), r.reveal_key
             FROM native_schedule_inbox e JOIN native_schedule_reveals r USING(key_id)
             WHERE e.key_id = ?1 AND r.reveal_key IS NOT NULL
               AND COALESCE(e.scheduled_at, 0) <= ?2 AND COALESCE(r.scheduled_at, 0) <= ?2
               AND (r.chat IS NULL OR r.chat = e.chat)
               AND NOT EXISTS (SELECT 1 FROM native_schedule_unscheduled c
                   WHERE c.chat = e.chat AND c.message_id = e.message_id AND c.sender = e.sender)
               AND (r.scheduled_at IS NULL OR e.scheduled_at IS NULL OR r.scheduled_at = e.scheduled_at)",
            params![key_id, now],
            |row| {
                let key = zeroize::Zeroizing::new(row.get::<_, Vec<u8>>(9)?);
                let key = key.as_slice().try_into().map_err(|_| rusqlite::Error::InvalidColumnType(
                    9, "reveal_key".into(), rusqlite::types::Type::Blob,
                ))?;
                Ok(ReleasedEnvelope {
                    envelope: ReceivedEnvelope {
                        key_id: row.get(0)?, chat: row.get(1)?, sender: row.get(2)?,
                        message_id: row.get(3)?, from_me: row.get(4)?, push_name: row.get(5)?,
                        at: row.get(6)?, raw: row.get(7)?,
                    },
                    at: row.get(8)?,
                    key: whatsapp_rust::wacore::scheduled::ScheduledRevealKey::from_bytes(key),
                })
            },
        ).optional()
    }

    /// Leave only an opaque identifier after successful delivery (or a
    /// cancelled/malformed envelope); forget ciphertext and reveal key.
    pub(crate) fn finish_received_schedule(&self, key_id: &str, now: i64) -> Result<()> {
        let batch = super::Batch::begin(&self.connection)?;
        self.connection.execute(
            "INSERT OR IGNORE INTO native_schedule_reveals (key_id, received_at) VALUES (?1, ?2)",
            params![key_id, now],
        )?;
        self.connection.execute(
            "UPDATE native_schedule_reveals SET reveal_key = NULL, chat = NULL, scheduled_at = NULL WHERE key_id = ?1",
            [key_id],
        )?;
        self.connection.execute(
            "DELETE FROM native_schedule_inbox WHERE key_id = ?1",
            [key_id],
        )?;
        batch.commit()?;
        Ok(())
    }

    /// Only a protocol cancellation from the same chat and author is allowed
    /// to remove the pending envelope. Record even an out-of-order cancellation.
    pub(crate) fn cancel_received_schedule(
        &self,
        chat: &str,
        id: &str,
        sender: &str,
        now: i64,
    ) -> Result<()> {
        let batch = super::Batch::begin(&self.connection)?;
        self.connection.execute(
            "INSERT OR IGNORE INTO native_schedule_unscheduled(chat, message_id, sender) VALUES (?1, ?2, ?3)",
            params![chat, id, sender],
        )?;
        self.connection.execute(
            "INSERT OR IGNORE INTO native_schedule_reveals (key_id, received_at)
             SELECT key_id, ?4 FROM native_schedule_inbox WHERE chat = ?1 AND message_id = ?2 AND sender = ?3",
            params![chat, id, sender, now],
        )?;
        self.connection.execute(
            "UPDATE native_schedule_reveals SET reveal_key = NULL, chat = NULL, scheduled_at = NULL
             WHERE key_id IN (SELECT key_id FROM native_schedule_inbox WHERE chat = ?1 AND message_id = ?2 AND sender = ?3)",
            params![chat, id, sender],
        )?;
        self.connection.execute(
            "DELETE FROM native_schedule_inbox WHERE chat = ?1 AND message_id = ?2 AND sender = ?3",
            params![chat, id, sender],
        )?;
        batch.commit()?;
        Ok(())
    }

    /// An own-device cancellation can reconcile an existing outgoing row.
    /// Positive post events are stronger and must not be overwritten.
    pub(crate) fn cancel_schedule_from_device(&self, chat: &str, id: &str) -> Result<bool> {
        self.connection.execute(
            "UPDATE native_schedules SET state = ?3 WHERE chat = ?1 AND message_id = ?2 AND state IN (0,1,2,3,4)",
            params![chat, id, State::Cancelled.code()],
        ).map(|changed| changed != 0)
    }

    /// Import a schedule authored on an authenticated linked device. Old
    /// snapshots can enrich the wire author but must not reopen a terminal
    /// record or undo an in-flight cancellation.
    pub(crate) fn import_own_schedule(&self, record: &Record, sender: &str) -> Result<bool> {
        self.connection.execute(
            "INSERT INTO native_schedules
             (key_id, chat, wire_chat, message_id, scheduled_at, text, state, reveal_key, envelope, wire_author)
             SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10
             WHERE NOT EXISTS (SELECT 1 FROM native_schedule_unscheduled
                 WHERE chat = ?2 AND message_id = ?4 AND sender = ?11)
               AND NOT EXISTS (SELECT 1 FROM native_schedule_reveals
                 WHERE key_id = ?1 AND reveal_key IS NULL)
             ON CONFLICT(key_id) DO UPDATE SET
                 wire_author = COALESCE(native_schedules.wire_author, excluded.wire_author)
             WHERE native_schedules.chat = excluded.chat
               AND native_schedules.message_id = excluded.message_id
               AND native_schedules.scheduled_at = excluded.scheduled_at
               AND native_schedules.reveal_key = excluded.reveal_key
               AND native_schedules.envelope = excluded.envelope",
            params![record.summary.key_id, record.summary.chat, record.wire_chat,
                record.message_id, record.summary.at, record.summary.text,
                record.summary.state.code(), record.reveal_key.as_slice(), record.envelope,
                record.wire_author, sender],
        ).map(|changed| changed != 0)
    }

    /// The server may confirm publication before the matching own-device
    /// envelope arrives. Retain the outcome and prefer positive evidence.
    pub(crate) fn remember_schedule_post(
        &self,
        key_id: &str,
        success: bool,
        now: i64,
    ) -> Result<()> {
        self.connection.execute(
            "INSERT INTO native_schedule_posts(key_id, success, received_at)
             SELECT ?1, ?2, ?3 WHERE EXISTS (SELECT 1 FROM native_schedules WHERE key_id = ?1)
                OR NOT EXISTS (SELECT 1 FROM native_schedule_reveals WHERE key_id = ?1 AND reveal_key IS NULL)
             ON CONFLICT(key_id) DO UPDATE SET success = MAX(success, excluded.success)",
            params![key_id, success, now],
        )?;
        Ok(())
    }

    pub(crate) fn pending_schedule_posts(&self) -> Result<Vec<(String, bool)>> {
        let mut stmt = self.connection.prepare(
            "SELECT p.key_id, p.success FROM native_schedule_posts p
             JOIN native_schedules s USING(key_id) ORDER BY p.received_at LIMIT 32",
        )?;
        let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        rows.collect()
    }

    /// For our own schedule only, a positive post notice authorizes opening
    /// its locally retained envelope at the scheduled time. No network send.
    pub(crate) fn apply_schedule_post(
        &self,
        record: &Record,
        success: bool,
        sender: &str,
        now: i64,
    ) -> Result<()> {
        let batch = super::Batch::begin(&self.connection)?;
        if success {
            self.mark_schedule_posted(&record.summary.key_id)?;
            if !record.envelope.is_empty() {
                let envelope = ReceivedEnvelope {
                    key_id: record.summary.key_id.clone(),
                    chat: record.summary.chat.clone(),
                    sender: sender.to_owned(),
                    message_id: record.message_id.clone(),
                    from_me: true,
                    push_name: String::new(),
                    at: Some(record.summary.at),
                    raw: record.envelope.clone(),
                };
                self.hold_received_schedule(&envelope)?;
                let held: bool = self.connection.query_row(
                    "SELECT EXISTS(SELECT 1 FROM native_schedule_inbox
                        WHERE key_id = ?1 AND chat = ?2 AND message_id = ?3 AND from_me = 1
                        AND NOT EXISTS (SELECT 1 FROM native_schedule_unscheduled c
                            WHERE c.chat = native_schedule_inbox.chat AND c.message_id = native_schedule_inbox.message_id AND c.sender = native_schedule_inbox.sender))",
                    params![record.summary.key_id, record.summary.chat, record.message_id],
                    |row| row.get(0),
                )?;
                if held {
                    self.hold_schedule_reveal(
                        &record.summary.key_id,
                        Some(&record.summary.chat),
                        Some(record.summary.at),
                        now,
                        &record.reveal_key,
                    )?;
                }
            }
        } else {
            self.mark_schedule_post_uncertain(&record.summary.key_id)?;
        }
        self.connection.execute(
            "DELETE FROM native_schedule_posts WHERE key_id = ?1",
            [&record.summary.key_id],
        )?;
        batch.commit()?;
        Ok(())
    }

    /// Removing terminal history must not permit an old phone snapshot to
    /// recreate it. Keep only the opaque reveal ID, not text or crypto data.
    pub(crate) fn purge_terminal_schedules(&self, chat: &str, now: i64) -> Result<()> {
        let batch = super::Batch::begin(&self.connection)?;
        let cancelled = State::Cancelled.code();
        let rejected = State::Rejected.code();
        let posted = State::Posted.code();
        self.connection.execute(
            "INSERT INTO native_schedule_reveals(key_id, received_at)
             SELECT key_id, ?5 FROM native_schedules WHERE chat = ?1 AND state IN (?2, ?3, ?4)
             ON CONFLICT(key_id) DO UPDATE SET reveal_key = NULL, chat = NULL, scheduled_at = NULL",
            params![chat, cancelled, rejected, posted, now],
        )?;
        for table in ["native_schedule_inbox", "native_schedule_posts"] {
            self.connection.execute(
                &format!("DELETE FROM {table} WHERE key_id IN
                    (SELECT key_id FROM native_schedules WHERE chat = ?1 AND state IN (?2, ?3, ?4))"),
                params![chat, cancelled, rejected, posted],
            )?;
        }
        self.connection.execute(
            "DELETE FROM native_schedules WHERE chat = ?1 AND state IN (?2, ?3, ?4)",
            params![chat, cancelled, rejected, posted],
        )?;
        batch.commit()
    }

    /// The network operation may start only after an independently committed
    /// recovery record. FULL sync also covers an OS crash or power loss;
    /// restore the normal archive setting for all other writes.
    fn durable_schedule_write<T>(&self, write: impl FnOnce() -> Result<T>) -> Result<T> {
        if !self.connection.is_autocommit() {
            return Err(rusqlite::Error::InvalidQuery);
        }
        let previous: i64 = self
            .connection
            .pragma_query_value(None, "synchronous", |row| row.get(0))?;
        self.connection.pragma_update(None, "synchronous", 2_i64)?;
        let result = write();
        if let Err(error) = self.connection.pragma_update(None, "synchronous", previous) {
            log::warn!("could not restore archive synchronization setting: {error}");
        }
        result
    }

    pub(crate) fn persist_schedule_before_publish(&self, record: &Record) -> Result<()> {
        self.durable_schedule_write(|| self.insert_schedule(record))
    }

    pub(crate) fn begin_schedule_cancel(&self, key_id: &str, from: State) -> Result<bool> {
        self.durable_schedule_write(|| self.transition_schedule(key_id, from, State::Cancelling))
    }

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
        self.connection
            .query_row(
                "SELECT key_id, chat, scheduled_at, text, state,
                    wire_chat, message_id, reveal_key, envelope, wire_author
             FROM native_schedules WHERE key_id = ?1",
                [key_id],
                |row| {
                    let key = zeroize::Zeroizing::new(row.get::<_, Vec<u8>>(7)?);
                    let reveal_key = key.as_slice().try_into().map_err(|_| {
                        rusqlite::Error::InvalidColumnType(
                            7,
                            "reveal_key".into(),
                            rusqlite::types::Type::Blob,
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
            )
            .optional()
    }

    /// Compare-and-set: a delayed task cannot overwrite a newer server event.
    pub(crate) fn transition_schedule(&self, key_id: &str, from: State, to: State) -> Result<bool> {
        self.connection
            .execute(
                "UPDATE native_schedules SET state = ?3 WHERE key_id = ?1 AND state = ?2",
                params![key_id, from.code(), to.code()],
            )
            .map(|changed| changed != 0)
    }

    /// Persist the original sender even if a post notice has already
    /// advanced the state. Both database writes are atomic.
    pub(crate) fn settle_schedule_with_author(
        &self,
        key_id: &str,
        from: State,
        to: State,
        author: Option<&str>,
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
        self.connection
            .execute(
                "UPDATE native_schedules SET state = ?2 WHERE key_id = ?1 AND state IN (?3, ?4)",
                params![
                    key_id,
                    State::Uncertain.code(),
                    State::Publishing.code(),
                    State::Scheduled.code()
                ],
            )
            .map(|changed| changed != 0)
    }

    /// A positive post event is stronger than a publication/cancel ACK. Keep
    /// the row for now so a duplicate notification is idempotent.
    pub(crate) fn mark_schedule_posted(&self, key_id: &str) -> Result<bool> {
        self.connection
            .execute(
                "UPDATE native_schedules SET state = ?2 WHERE key_id = ?1 AND state != ?2",
                params![key_id, State::Posted.code()],
            )
            .map(|changed| changed != 0)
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
        a.insert_schedule(&record("k1", "1@lid", State::Publishing))
            .unwrap();
        a.insert_schedule(&record("k2", "2@lid", State::Scheduled))
            .unwrap();
        assert_eq!(a.schedules_for_chat("1@lid").unwrap().len(), 1);
        assert!(b.schedules_for_chat("1@lid").unwrap().is_empty());
        assert!(
            a.insert_schedule(&record("k1", "1@lid", State::Publishing))
                .is_err()
        );
        let stored = a.schedule_record("k1").unwrap().unwrap();
        assert_eq!(stored.reveal_key, [9; 32]);
        assert_eq!(stored.envelope, vec![1, 2, 3]);
        a.clear().unwrap();
        assert!(a.schedule_record("k1").unwrap().is_none());
    }

    fn incoming() -> ReceivedEnvelope {
        ReceivedEnvelope {
            key_id: "release".into(),
            chat: "1@lid".into(),
            sender: "1@lid".into(),
            message_id: "message".into(),
            from_me: false,
            push_name: String::new(),
            at: Some(200),
            raw: vec![1, 2, 3],
        }
    }

    #[test]
    fn release_waits_for_both_parts_and_due_time_in_either_order() {
        for reverse in [false, true] {
            let a = Archive::in_memory().unwrap();
            let b = Archive::in_memory().unwrap();
            if reverse {
                a.hold_schedule_reveal("release", Some("1@lid"), Some(200), 100, &[9; 32])
                    .unwrap();
                assert!(a.released_schedule("release", 200).unwrap().is_none());
                a.hold_received_schedule(&incoming()).unwrap();
            } else {
                a.hold_received_schedule(&incoming()).unwrap();
                assert!(a.released_schedule("release", 200).unwrap().is_none());
                a.hold_schedule_reveal("release", Some("1@lid"), Some(200), 100, &[9; 32])
                    .unwrap();
            }
            assert!(a.released_schedule("release", 199).unwrap().is_none());
            assert!(b.released_schedule("release", 200).unwrap().is_none());
            assert_eq!(a.ready_schedule_keys(200).unwrap(), vec!["release"]);
            assert_eq!(
                a.released_schedule("release", 200)
                    .unwrap()
                    .unwrap()
                    .key
                    .as_bytes(),
                &[9; 32]
            );
            a.finish_received_schedule("release", 200).unwrap();
            assert!(!a.hold_received_schedule(&incoming()).unwrap());
            a.hold_schedule_reveal("release", None, None, 201, &[9; 32])
                .unwrap();
            assert!(a.ready_schedule_keys(201).unwrap().is_empty());
        }
    }

    #[test]
    fn mismatched_chat_and_cancelled_envelopes_are_never_released() {
        let a = Archive::in_memory().unwrap();
        a.hold_received_schedule(&incoming()).unwrap();
        a.hold_schedule_reveal("release", Some("2@lid"), Some(200), 200, &[9; 32])
            .unwrap();
        assert!(a.ready_schedule_keys(200).unwrap().is_empty());
        a.cancel_received_schedule("1@lid", "message", "2@lid", 100)
            .unwrap();
        // Another sender cannot cancel the actual pending envelope.
        a.cancel_received_schedule("1@lid", "message", "1@lid", 100)
            .unwrap();
        assert!(!a.hold_received_schedule(&incoming()).unwrap());
        let b = Archive::in_memory().unwrap();
        b.cancel_received_schedule("1@lid", "message", "1@lid", 100)
            .unwrap();
        assert!(!b.hold_received_schedule(&incoming()).unwrap());
        b.clear().unwrap();
        assert!(b.hold_received_schedule(&incoming()).unwrap());
    }

    #[test]
    fn an_alias_merge_cannot_revive_a_cancelled_envelope() {
        let archive = Archive::in_memory().unwrap();
        archive.hold_received_schedule(&incoming()).unwrap();
        archive
            .hold_schedule_reveal("release", None, Some(200), 200, &[9; 32])
            .unwrap();
        archive
            .cancel_received_schedule(
                "15550000000@s.whatsapp.net",
                "message",
                "15550000000@s.whatsapp.net",
                100,
            )
            .unwrap();
        archive.put_lid("1", "15550000000").unwrap();
        assert!(archive.ready_schedule_keys(200).unwrap().is_empty());
        assert!(archive.released_schedule("release", 200).unwrap().is_none());
    }

    #[test]
    fn phone_snapshot_never_reopens_a_cancelled_schedule() {
        let archive = Archive::in_memory().unwrap();
        let mut own = record("phone", "1@lid", State::Scheduled);
        assert!(archive.import_own_schedule(&own, "me@lid").unwrap());
        archive
            .transition_schedule("phone", State::Scheduled, State::Cancelled)
            .unwrap();
        own.wire_author = Some("me@lid".into());
        archive.import_own_schedule(&own, "me@lid").unwrap();
        assert_eq!(
            archive
                .schedule_record("phone")
                .unwrap()
                .unwrap()
                .summary
                .state,
            State::Cancelled
        );
        archive
            .cancel_received_schedule("1@lid", "other", "me@lid", 100)
            .unwrap();
        let other = record("other", "1@lid", State::Scheduled);
        assert!(!archive.import_own_schedule(&other, "me@lid").unwrap());
    }

    #[test]
    fn early_post_waits_for_phone_import_and_positive_outcome_wins() {
        let archive = Archive::in_memory().unwrap();
        archive.remember_schedule_post("early", false, 100).unwrap();
        archive.remember_schedule_post("early", true, 101).unwrap();
        archive.remember_schedule_post("early", false, 102).unwrap();
        assert!(archive.pending_schedule_posts().unwrap().is_empty());
        let mut own = record("early", "1@lid", State::Scheduled);
        own.summary.at = 200;
        archive.import_own_schedule(&own, "me@lid").unwrap();
        assert_eq!(
            archive.pending_schedule_posts().unwrap(),
            vec![("early".to_owned(), true)]
        );
        archive
            .apply_schedule_post(&own, true, "me@lid", 150)
            .unwrap();
        assert_eq!(
            archive
                .schedule_record("early")
                .unwrap()
                .unwrap()
                .summary
                .state,
            State::Posted
        );
        assert!(archive.released_schedule("early", 199).unwrap().is_none());
        assert!(archive.released_schedule("early", 200).unwrap().is_some());
        assert!(archive.pending_schedule_posts().unwrap().is_empty());
    }

    #[test]
    fn invalid_release_key_can_be_replaced_without_reviving_consumed_message() {
        let archive = Archive::in_memory().unwrap();
        archive.hold_received_schedule(&incoming()).unwrap();
        archive
            .hold_schedule_reveal("release", None, Some(200), 100, &[1; 32])
            .unwrap();
        archive.forget_invalid_schedule_key("release").unwrap();
        assert!(archive.released_schedule("release", 200).unwrap().is_none());
        archive
            .hold_schedule_reveal("release", None, Some(200), 101, &[9; 32])
            .unwrap();
        assert_eq!(
            archive
                .released_schedule("release", 200)
                .unwrap()
                .unwrap()
                .key
                .as_bytes(),
            &[9; 32]
        );
        archive.finish_received_schedule("release", 200).unwrap();
        archive
            .hold_schedule_reveal("release", None, Some(200), 201, &[9; 32])
            .unwrap();
        assert!(!archive.hold_received_schedule(&incoming()).unwrap());
        assert!(archive.released_schedule("release", 201).unwrap().is_none());
    }

    #[test]
    fn payload_cleanup_keeps_uncertain_schedules_and_history() {
        let archive = Archive::in_memory().unwrap();
        for (key, state) in [
            ("done", State::Posted),
            ("cancelled", State::Cancelled),
            ("unknown", State::Uncertain),
        ] {
            let mut item = record(key, "1@lid", state);
            item.summary.at = 100;
            archive.insert_schedule(&item).unwrap();
        }
        archive.finish_received_schedule("done", 100).unwrap();
        assert_eq!(archive.prune_schedule_payloads(100).unwrap(), 1);
        assert!(
            archive
                .schedule_record("done")
                .unwrap()
                .unwrap()
                .envelope
                .is_empty()
        );
        assert_eq!(archive.prune_schedule_payloads(100 + 7 * 86400).unwrap(), 1);
        assert!(
            archive
                .schedule_record("cancelled")
                .unwrap()
                .unwrap()
                .envelope
                .is_empty()
        );
        assert!(
            !archive
                .schedule_record("unknown")
                .unwrap()
                .unwrap()
                .envelope
                .is_empty()
        );
        assert_eq!(archive.schedules_for_chat("1@lid").unwrap().len(), 3);
    }

    #[test]
    fn original_group_author_survives_late_ack() {
        let archive = Archive::in_memory().unwrap();
        archive
            .insert_schedule(&record("g", "1-2@g.us", State::Publishing))
            .unwrap();
        archive.mark_schedule_posted("g").unwrap();
        assert!(
            !archive
                .settle_schedule_with_author(
                    "g",
                    State::Publishing,
                    State::Scheduled,
                    Some("42@lid")
                )
                .unwrap()
        );
        let stored = archive.schedule_record("g").unwrap().unwrap();
        assert_eq!(stored.wire_author.as_deref(), Some("42@lid"));
        assert_eq!(stored.summary.state, State::Posted);
    }

    #[test]
    fn non_success_posts_never_override_a_confirmed_terminal_state() {
        let archive = Archive::in_memory().unwrap();
        archive
            .insert_schedule(&record("p", "1@lid", State::Scheduled))
            .unwrap();
        assert!(archive.mark_schedule_post_uncertain("p").unwrap());
        assert_eq!(
            archive.schedule_record("p").unwrap().unwrap().summary.state,
            State::Uncertain
        );
        assert!(archive.mark_schedule_posted("p").unwrap());
        assert!(!archive.mark_schedule_post_uncertain("p").unwrap());
        assert_eq!(
            archive.schedule_record("p").unwrap().unwrap().summary.state,
            State::Posted
        );
    }

    #[test]
    fn alias_merge_preserves_wire_reference_and_purge_preserves_active_rows() {
        let archive = Archive::in_memory().unwrap();
        archive
            .insert_schedule(&record("active", "42@lid", State::Scheduled))
            .unwrap();
        archive
            .insert_schedule(&record("done", "42@lid", State::Posted))
            .unwrap();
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
    fn purged_terminal_schedule_cannot_be_restored_by_replay() {
        let archive = Archive::in_memory().unwrap();
        let chat = "1@lid";
        let done = record("release", chat, State::Cancelled);
        archive.insert_schedule(&done).unwrap();
        archive.hold_received_schedule(&incoming()).unwrap();
        archive
            .hold_schedule_reveal("release", Some(chat), Some(200), 100, &[9; 32])
            .unwrap();
        archive
            .remember_schedule_post("release", true, 100)
            .unwrap();
        archive
            .insert_schedule(&record("active", chat, State::Scheduled))
            .unwrap();
        archive.delete_chat(chat).unwrap();
        assert!(archive.schedule_record("release").unwrap().is_none());
        assert!(archive.schedule_record("active").unwrap().is_some());
        assert!(!archive.import_own_schedule(&done, "me@lid").unwrap());
        assert!(!archive.hold_received_schedule(&incoming()).unwrap());
        archive
            .hold_schedule_reveal("release", Some(chat), Some(200), 201, &[9; 32])
            .unwrap();
        archive
            .remember_schedule_post("release", true, 201)
            .unwrap();
        assert!(archive.released_schedule("release", 201).unwrap().is_none());
        let posts: i64 = archive
            .connection
            .query_row(
                "SELECT count(*) FROM native_schedule_posts WHERE key_id = 'release'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(posts, 0);
    }

    #[test]
    fn network_authorization_requires_a_committed_recovery_record() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("archive.db");
        let archive = Archive::open_encrypted_for_test(&path, &[42; 32]).unwrap();
        let item = record("pending", "1@lid", State::Publishing);
        let prior: i64 = archive
            .connection
            .pragma_query_value(None, "synchronous", |row| row.get(0))
            .unwrap();
        archive.begin_batch().unwrap();
        assert!(archive.persist_schedule_before_publish(&item).is_err());
        archive.end_batch().unwrap();
        assert!(archive.schedule_record("pending").unwrap().is_none());
        archive.persist_schedule_before_publish(&item).unwrap();
        archive
            .insert_schedule(&record("cancel", "1@lid", State::Scheduled))
            .unwrap();
        archive.begin_batch().unwrap();
        assert!(
            archive
                .begin_schedule_cancel("cancel", State::Scheduled)
                .is_err()
        );
        archive.end_batch().unwrap();
        assert!(
            archive
                .begin_schedule_cancel("cancel", State::Scheduled)
                .unwrap()
        );
        let after: i64 = archive
            .connection
            .pragma_query_value(None, "synchronous", |row| row.get(0))
            .unwrap();
        assert_eq!(prior, after);
        drop(archive);
        let reopened = Archive::open_encrypted_for_test(&path, &[42; 32]).unwrap();
        reopened.recover_schedule_states().unwrap();
        assert_eq!(
            reopened
                .schedule_record("pending")
                .unwrap()
                .unwrap()
                .summary
                .state,
            State::Uncertain
        );
        assert_eq!(
            reopened
                .schedule_record("cancel")
                .unwrap()
                .unwrap()
                .summary
                .state,
            State::CancelUncertain
        );
        assert!(reopened.mark_schedule_posted("cancel").unwrap());
        assert!(
            !reopened
                .transition_schedule("cancel", State::Cancelling, State::Cancelled)
                .unwrap()
        );
    }

    #[test]
    fn stable_archive_migration_preserves_existing_rows_and_is_idempotent() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("archive.db");
        let archive = Archive::open_encrypted_for_test(&path, &[41; 32]).unwrap();
        archive.ensure_chat("fixture@lid", "Fixture").unwrap();
        archive
            .insert_message(
                &crate::archive::tests::message("fixture@lid", "m", 100, false),
                None,
            )
            .unwrap();
        archive
            .connection
            .execute_batch(
                "
            DROP TABLE native_schedules;
            DROP TABLE native_schedule_inbox;
            DROP TABLE native_schedule_reveals;
            DROP TABLE native_schedule_posts;
            DROP TABLE native_schedule_unscheduled;
            ALTER TABLE messages DROP COLUMN bot_edit_raw;
        ",
            )
            .unwrap();
        drop(archive);
        for _ in 0..2 {
            let reopened = Archive::open_encrypted_for_test(&path, &[41; 32]).unwrap();
            assert!(reopened.message("fixture@lid", "m").unwrap().is_some());
            assert!(
                reopened
                    .schedules_for_chat("fixture@lid")
                    .unwrap()
                    .is_empty()
            );
            assert!(reopened.bot_reply_placeholders(0).is_ok());
        }
    }

    #[test]
    fn interrupted_attempts_are_uncertain_and_late_acks_cannot_regress_posted() {
        let archive = Archive::in_memory().unwrap();
        archive
            .insert_schedule(&record("p", "1@lid", State::Publishing))
            .unwrap();
        archive
            .insert_schedule(&record("c", "1@lid", State::Cancelling))
            .unwrap();
        archive.recover_schedule_states().unwrap();
        assert_eq!(
            archive.schedule_record("p").unwrap().unwrap().summary.state,
            State::Uncertain
        );
        assert_eq!(
            archive.schedule_record("c").unwrap().unwrap().summary.state,
            State::CancelUncertain
        );
        assert!(archive.mark_schedule_posted("c").unwrap());
        assert!(
            !archive
                .transition_schedule("c", State::Cancelling, State::Cancelled)
                .unwrap()
        );
        assert!(!archive.mark_schedule_posted("c").unwrap());
        assert_eq!(
            archive.schedule_record("c").unwrap().unwrap().summary.state,
            State::Posted
        );
    }
}
