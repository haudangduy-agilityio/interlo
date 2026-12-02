//! Caption corrections: a separate, append-only record beside a final line.
//!
//! The saved line in `utterances` never changes. A correction is one new row in
//! `utterance_corrections` for that line. A revert is a row with no text and
//! means "use the original text again". The newest row of a line (the highest
//! `seq`, not the highest time) decides which text is used.
//!
//! Nothing here writes a log line or prints: a correction text must not reach
//! a log, a diagnostics file or the network.

use crate::{ms_to_sql, Store, StoreError};
use rusqlite::{params, Connection, OptionalExtension};

/// The longest correction, in Unicode scalar values of the trimmed text.
pub const MAX_CORRECTION_CHARS: usize = 2_000;

/// Why a text is not a valid correction. The messages are fixed: they never
/// carry the text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CorrectionTextError {
    #[error("Correction text must not be empty.")]
    Empty,
    #[error("Correction text must not hold a control character.")]
    ControlCharacter,
    #[error("Correction text must be at most {MAX_CORRECTION_CHARS} characters.")]
    TooLong,
}

/// A checked correction text: trimmed, not empty, no control character, at
/// most `MAX_CORRECTION_CHARS` characters. This is the only place of these
/// rules; the app layer calls it.
#[derive(Clone, PartialEq, Eq)]
pub struct CorrectionText(String);

/// A debug print never holds the text.
impl std::fmt::Debug for CorrectionText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CorrectionText(..)")
    }
}

impl CorrectionText {
    /// Trim first. Then refuse empty text, a control character (Unicode
    /// category Cc, tab and newline included) and more than
    /// `MAX_CORRECTION_CHARS` Unicode scalar values.
    pub fn from_user_input(raw: &str) -> Result<Self, CorrectionTextError> {
        let text = raw.trim();
        if text.is_empty() {
            return Err(CorrectionTextError::Empty);
        }
        if text.chars().any(char::is_control) {
            return Err(CorrectionTextError::ControlCharacter);
        }
        if text.chars().count() > MAX_CORRECTION_CHARS {
            return Err(CorrectionTextError::TooLong);
        }
        Ok(Self(text.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// One row of the history of a line. `text` is `None` for a revert.
#[derive(Clone, PartialEq, Eq)]
pub struct Correction {
    pub seq: i64,
    pub text: Option<String>,
    pub created_ms: u64,
}

/// A debug print never holds the text.
impl std::fmt::Debug for Correction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Correction")
            .field("seq", &self.seq)
            .field("has_text", &self.text.is_some())
            .field("created_ms", &self.created_ms)
            .finish()
    }
}

/// The target must be a final line of the meeting.
fn require_final_line(
    conn: &Connection,
    meeting_id: &str,
    line_id: &str,
) -> Result<(), StoreError> {
    let found: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM utterances
         WHERE id = ?1 AND meeting_id = ?2 AND status = 'final')",
        params![line_id, meeting_id],
        |r| r.get(0),
    )?;
    if found {
        Ok(())
    } else {
        Err(StoreError::CorrectionTarget)
    }
}

impl Store {
    /// Keep a fix of the text that a speaker said, beside the saved line. The
    /// line must be final and belong to the meeting. Every fix is kept; the
    /// newest one counts. `now_ms` is the time of the fix.
    pub fn add_correction(
        &self,
        meeting_id: &str,
        line_id: &str,
        text: &CorrectionText,
        now_ms: u64,
    ) -> Result<Correction, StoreError> {
        let created_ms = ms_to_sql(now_ms)?;
        let tx = self.conn.unchecked_transaction()?;
        require_final_line(&tx, meeting_id, line_id)?;
        tx.execute(
            "INSERT INTO utterance_corrections (meeting_id, utterance_id, text, created_ms)
             VALUES (?1, ?2, ?3, ?4)",
            params![meeting_id, line_id, text.as_str(), created_ms],
        )?;
        let seq = tx.last_insert_rowid();
        tx.commit()?;
        Ok(Correction {
            seq,
            text: Some(text.as_str().to_string()),
            created_ms: now_ms,
        })
    }

    /// Go back to the original text of a line. The line must be final, belong
    /// to the meeting, and have a correction as its newest row.
    pub fn add_revert(
        &self,
        meeting_id: &str,
        line_id: &str,
        now_ms: u64,
    ) -> Result<(), StoreError> {
        let created_ms = ms_to_sql(now_ms)?;
        let tx = self.conn.unchecked_transaction()?;
        require_final_line(&tx, meeting_id, line_id)?;
        let newest: Option<Option<String>> = tx
            .query_row(
                "SELECT text FROM utterance_corrections
                 WHERE utterance_id = ?1 ORDER BY seq DESC LIMIT 1",
                params![line_id],
                |r| r.get(0),
            )
            .optional()?;
        if !matches!(newest, Some(Some(_))) {
            return Err(StoreError::NothingToRevert);
        }
        tx.execute(
            "INSERT INTO utterance_corrections (meeting_id, utterance_id, text, created_ms)
             VALUES (?1, ?2, NULL, ?3)",
            params![meeting_id, line_id, created_ms],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Every row of one line, in the order they were made (oldest first).
    pub fn correction_history(
        &self,
        meeting_id: &str,
        line_id: &str,
    ) -> Result<Vec<Correction>, StoreError> {
        // The `+` keeps the planner on the (utterance_id, seq) index: that
        // index returns the rows of one line already in seq order.
        let mut stmt = self.conn.prepare(
            "SELECT seq, text, created_ms FROM utterance_corrections
             WHERE utterance_id = ?2 AND +meeting_id = ?1 ORDER BY seq",
        )?;
        let rows = stmt.query_map(params![meeting_id, line_id], |r| {
            Ok(Correction {
                seq: r.get(0)?,
                text: r.get(1)?,
                created_ms: u64::try_from(r.get::<_, i64>(2)?).unwrap_or(0),
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }
}

/// One final line of a meeting with the text that counts.
#[derive(Clone, PartialEq, Eq)]
pub struct EffectiveLine {
    pub line_id: String,
    /// The saved text. It never changes.
    pub original_text: String,
    /// The active correction, when the newest row of the line holds text.
    pub correction: Option<String>,
}

/// A debug print never holds the text.
impl std::fmt::Debug for EffectiveLine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EffectiveLine")
            .field("line_id", &self.line_id)
            .field("corrected", &self.correction.is_some())
            .finish()
    }
}

impl EffectiveLine {
    /// The text that counts: the active correction, else the original.
    pub fn text(&self) -> &str {
        self.correction.as_deref().unwrap_or(&self.original_text)
    }
}

impl Store {
    /// The final lines of a meeting in time order (`start_ms`, then `id`), each
    /// with its saved text and its active correction. One statement reads all
    /// of it: the newest row of every line comes from the index on
    /// `(utterance_id, seq)`.
    pub fn effective_transcript(&self, meeting_id: &str) -> Result<Vec<EffectiveLine>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT u.id, u.text, c.text
             FROM utterances u
             LEFT JOIN utterance_corrections c
                 ON c.seq = (SELECT max(seq) FROM utterance_corrections WHERE utterance_id = u.id)
             WHERE u.meeting_id = ?1 AND u.status = 'final'
             ORDER BY u.start_ms, u.id",
        )?;
        let rows = stmt.query_map(params![meeting_id], |r| {
            Ok(EffectiveLine {
                line_id: r.get(0)?,
                original_text: r.get(1)?,
                correction: r.get(2)?,
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// True when the newest summary of the meeting is older than the newest
    /// correction row (a revert row too). Equal times are not stale. A meeting
    /// with no summary or no correction row is not stale.
    pub fn summary_is_stale(&self, meeting_id: &str) -> Result<bool, StoreError> {
        Ok(self.conn.query_row(
            "SELECT coalesce(
                 (SELECT max(created_ms) FROM summaries WHERE meeting_id = ?1)
                 < (SELECT max(created_ms) FROM utterance_corrections WHERE meeting_id = ?1),
                 0)",
            params![meeting_id],
            |r| r.get(0),
        )?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use meeting_core::protocol::{Language, SegmentStatus};
    use rusqlite::trace::{TraceEvent, TraceEventCodes};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    fn final_line(id: String, start_ms: u64, text: String) -> crate::Utterance {
        crate::Utterance {
            id,
            meeting_id: "big".into(),
            source_id: "incoming".into(),
            speaker_id: None,
            start_ms,
            end_ms: start_ms + 1_000,
            status: SegmentStatus::Final,
            language: Language::En,
            revision: 1,
            text,
        }
    }

    /// The read of a long meeting is one statement against the
    /// correction table, not one per line. The trace hook needs `&mut` access to
    /// the connection, which only this crate has.
    #[test]
    fn transcript_reads_corrections_with_one_statement() {
        let mut s = Store::open_in_memory().unwrap();
        s.insert_meeting("big", "long call", 1).unwrap();
        for i in 0..2_000_u64 {
            s.upsert_utterance(&final_line(format!("l{i:04}"), i * 10, format!("line {i}")))
                .unwrap();
        }
        for i in (0..2_000_u64).step_by(20) {
            let fix = CorrectionText::from_user_input(&format!("fixed {i}")).unwrap();
            s.add_correction("big", &format!("l{i:04}"), &fix, i)
                .unwrap();
        }
        let corrections: i64 = s
            .conn
            .query_row("SELECT count(*) FROM utterance_corrections", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(corrections, 100, "precondition");

        let statements = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&statements);
        s.conn
            .trace_v2(
                TraceEventCodes::SQLITE_TRACE_STMT,
                Some(move |event: TraceEvent<'_>| {
                    if let TraceEvent::Stmt(_, sql) = event {
                        if sql.contains("utterance_corrections") {
                            counter.fetch_add(1, Ordering::SeqCst);
                        }
                    }
                }),
            )
            .unwrap();
        let lines = s.effective_transcript("big").unwrap();
        s.conn
            .trace_v2(TraceEventCodes::empty(), None::<fn(TraceEvent<'_>)>)
            .unwrap();

        assert_eq!(lines.len(), 2_000);
        assert_eq!(lines.iter().filter(|l| l.correction.is_some()).count(), 100);
        assert_eq!(statements.load(Ordering::SeqCst), 1);
    }
}
