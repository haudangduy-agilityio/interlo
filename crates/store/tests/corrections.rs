//! Caption corrections: a separate, append-only record beside a final line.
//! The saved line never changes (TASK-281).

// Test helpers outside #[test] functions may unwrap and expect.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use meeting_core::protocol::{Language, SegmentStatus};
use store::{
    Correction, CorrectionText, CorrectionTextError, EffectiveLine, Store, StoreError, Utterance,
    MAX_CORRECTION_CHARS,
};

fn line(id: &str, meeting: &str, start_ms: u64, status: SegmentStatus, text: &str) -> Utterance {
    Utterance {
        id: id.into(),
        meeting_id: meeting.into(),
        source_id: "incoming".into(),
        speaker_id: None,
        start_ms,
        end_ms: start_ms + 1_000,
        status,
        language: Language::En,
        revision: 1,
        text: text.into(),
    }
}

/// Meeting `m1` with the final line `u1`, and meeting `m2` with the final line `x1`.
fn store_with_lines() -> Store {
    let s = Store::open_in_memory().expect("open");
    s.insert_meeting("m1", "first", 1).unwrap();
    s.insert_meeting("m2", "second", 1).unwrap();
    s.upsert_utterance(&line("u1", "m1", 0, SegmentStatus::Final, "hello wrold"))
        .unwrap();
    s.upsert_utterance(&line("x1", "m2", 0, SegmentStatus::Final, "other"))
        .unwrap();
    s
}

const RAW_INSERT: &str =
    "INSERT INTO utterance_corrections (meeting_id, utterance_id, text, created_ms)
                          VALUES (?1, ?2, ?3, ?4)";

fn correction_rows(s: &Store) -> Vec<(i64, String, String, Option<String>, i64)> {
    let mut stmt = s
        .conn()
        .prepare(
            "SELECT seq, meeting_id, utterance_id, text, created_ms
             FROM utterance_corrections ORDER BY seq",
        )
        .unwrap();
    let rows = stmt
        .query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .unwrap();
    rows.collect::<Result<_, _>>().unwrap()
}

#[test]
fn correction_update_aborts() {
    let s = store_with_lines();
    s.conn()
        .execute(
            RAW_INSERT,
            raw_insert_args("m1", "u1", Some("hello world"), 5),
        )
        .unwrap();
    let before = correction_rows(&s);

    for change in [
        "UPDATE utterance_corrections SET text = 'changed'",
        "UPDATE utterance_corrections SET created_ms = 99",
        "UPDATE utterance_corrections SET text = NULL",
        "UPDATE utterance_corrections SET seq = 40",
    ] {
        let err = s.conn().execute(change, []).unwrap_err().to_string();
        assert!(err.contains("append-only"), "{change}: {err}");
    }

    assert_eq!(correction_rows(&s), before);
}

#[test]
fn correction_delete_aborts_outside_a_meeting_delete() {
    let s = store_with_lines();
    s.conn()
        .execute(
            RAW_INSERT,
            raw_insert_args("m1", "u1", Some("hello world"), 5),
        )
        .unwrap();
    let before = correction_rows(&s);

    let err = s
        .conn()
        .execute("DELETE FROM utterance_corrections", [])
        .unwrap_err()
        .to_string();

    assert!(err.contains("append-only"), "{err}");
    assert_eq!(correction_rows(&s), before);
}

#[test]
fn correction_replace_aborts() {
    let s = store_with_lines();
    s.conn()
        .execute(
            RAW_INSERT,
            raw_insert_args("m1", "u1", Some("hello world"), 5),
        )
        .unwrap();
    let before = correction_rows(&s);

    let err = s
        .conn()
        .execute(
            "INSERT OR REPLACE INTO utterance_corrections
                 (seq, meeting_id, utterance_id, text, created_ms)
             VALUES (1, 'm1', 'u1', 'replaced', 9)",
            [],
        )
        .unwrap_err()
        .to_string();

    assert!(err.contains("append-only"), "{err}");
    assert_eq!(correction_rows(&s), before);
}

#[test]
fn a_raw_insert_for_a_wrong_target_aborts() {
    let s = store_with_lines();
    s.upsert_utterance(&line("p1", "m1", 10, SegmentStatus::Partial, "partial"))
        .unwrap();
    s.upsert_utterance(&line("t1", "m1", 20, SegmentStatus::Stable, "stable"))
        .unwrap();

    // unknown line, a line of another meeting, a partial and a stable line
    for (meeting, target) in [("m1", "nope"), ("m1", "x1"), ("m1", "p1"), ("m1", "t1")] {
        let err = s
            .conn()
            .execute(RAW_INSERT, raw_insert_args(meeting, target, Some("fix"), 5))
            .unwrap_err()
            .to_string();
        assert!(err.contains("final"), "{target}: {err}");
    }
    // the revert row has the same guard
    let err = s
        .conn()
        .execute(RAW_INSERT, raw_insert_args("m1", "p1", None, 5))
        .unwrap_err()
        .to_string();
    assert!(err.contains("final"), "{err}");

    assert!(correction_rows(&s).is_empty());
}

#[test]
fn final_line_triggers_still_abort() {
    let s = store_with_lines();
    s.conn()
        .execute(
            RAW_INSERT,
            raw_insert_args("m1", "u1", Some("hello world"), 5),
        )
        .unwrap();
    let saved = |s: &Store| -> String {
        s.conn()
            .query_row(
                "SELECT concat_ws('|', id, meeting_id, status, revision, text)
                 FROM utterances WHERE id = 'u1'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    };
    let before = saved(&s);

    for change in [
        "UPDATE utterances SET text = 'hello world' WHERE id = 'u1'",
        "UPDATE utterances SET id = 'u9' WHERE id = 'u1'",
        "INSERT OR REPLACE INTO utterances
             (id, meeting_id, source_id, start_ms, end_ms, status, language, revision, text)
         VALUES ('u1', 'm1', 'incoming', 0, 1, 'final', 'en', 9, 'hello world')",
        "DELETE FROM utterances WHERE id = 'u1'",
    ] {
        assert!(s.conn().execute(change, []).is_err(), "{change}");
    }

    assert_eq!(saved(&s), before);
}

/// Positional parameters for `RAW_INSERT`.
fn raw_insert_args(
    meeting: &str,
    line: &str,
    text: Option<&str>,
    created_ms: i64,
) -> (String, String, Option<String>, i64) {
    (
        meeting.to_string(),
        line.to_string(),
        text.map(str::to_string),
        created_ms,
    )
}

// ---- text rules, add, revert, history ----

fn text(raw: &str) -> CorrectionText {
    CorrectionText::from_user_input(raw).unwrap()
}

fn saved_line(s: &Store, id: &str) -> String {
    s.conn()
        .query_row(
            "SELECT concat_ws('|', id, meeting_id, source_id, speaker_id, start_ms, end_ms,
                 status, language, revision, text)
             FROM utterances WHERE id = ?1",
            [id],
            |r| r.get(0),
        )
        .unwrap()
}

fn count_corrections(s: &Store) -> i64 {
    s.conn()
        .query_row("SELECT count(*) FROM utterance_corrections", [], |r| {
            r.get(0)
        })
        .unwrap()
}

fn texts(history: &[Correction]) -> Vec<Option<&str>> {
    history.iter().map(|c| c.text.as_deref()).collect()
}

#[test]
fn add_correction_stores_one_row() {
    let s = store_with_lines();

    let stored = s
        .add_correction("m1", "u1", &text("hello world"), 1_000)
        .unwrap();

    assert_eq!(count_corrections(&s), 1);
    assert_eq!(stored.text.as_deref(), Some("hello world"));
    assert_eq!(stored.created_ms, 1_000);
    let history = s.correction_history("m1", "u1").unwrap();
    assert_eq!(history, [stored]);
}

#[test]
fn saved_line_is_byte_identical() {
    let s = store_with_lines();
    let before = saved_line(&s, "u1");

    s.add_correction("m1", "u1", &text("hello world"), 1)
        .unwrap();
    assert_eq!(saved_line(&s, "u1"), before);
    s.add_revert("m1", "u1", 2).unwrap();
    assert_eq!(saved_line(&s, "u1"), before);
}

#[test]
fn wrong_target_is_refused() {
    let s = store_with_lines();
    s.upsert_utterance(&line("p1", "m1", 10, SegmentStatus::Partial, "partial"))
        .unwrap();
    s.upsert_utterance(&line("t1", "m1", 20, SegmentStatus::Stable, "stable"))
        .unwrap();

    // unknown line, a line of another meeting, a partial and a stable line,
    // and an unknown meeting
    for (meeting, target) in [
        ("m1", "nope"),
        ("m1", "x1"),
        ("m1", "p1"),
        ("m1", "t1"),
        ("nope", "u1"),
    ] {
        let err = s
            .add_correction(meeting, target, &text("fix"), 5)
            .unwrap_err();
        assert!(
            matches!(err, StoreError::CorrectionTarget),
            "{meeting}/{target}: {err}"
        );
    }

    assert_eq!(count_corrections(&s), 0);
}

#[test]
fn empty_text_is_refused() {
    let s = store_with_lines();

    for raw in ["", " ", "\n\t ", "\u{a0}\u{2003}"] {
        let err = CorrectionText::from_user_input(raw).unwrap_err();
        assert_eq!(err, CorrectionTextError::Empty, "{raw:?}");
    }

    assert_eq!(count_corrections(&s), 0);
}

#[test]
fn control_character_is_refused() {
    let s = store_with_lines();

    for raw in ["a\nb", "a\tb", "a\u{0}b", "a\u{7f}", "a\u{85}b", " x\ry "] {
        let err = CorrectionText::from_user_input(raw).unwrap_err();
        assert_eq!(err, CorrectionTextError::ControlCharacter, "{raw:?}");
    }

    assert_eq!(count_corrections(&s), 0);
}

#[test]
fn ends_are_trimmed() {
    let s = store_with_lines();

    let stored = s.add_correction("m1", "u1", &text(" abc\n"), 1).unwrap();

    assert_eq!(stored.text.as_deref(), Some("abc"));
    let history = s.correction_history("m1", "u1").unwrap();
    assert_eq!(texts(&history), [Some("abc")]);
}

#[test]
fn exactly_2000_chars_are_stored() {
    let s = store_with_lines();
    assert_eq!(MAX_CORRECTION_CHARS, 2_000);
    // Characters, not bytes: one emoji is four bytes and one character.
    let long = "\u{1F600}".repeat(2_000);

    s.add_correction("m1", "u1", &text(&format!("  {long} ")), 1)
        .unwrap();

    let history = s.correction_history("m1", "u1").unwrap();
    assert_eq!(history[0].text.as_deref(), Some(long.as_str()));
}

#[test]
fn above_2000_chars_is_refused() {
    let s = store_with_lines();

    let err = CorrectionText::from_user_input(&"\u{1F600}".repeat(2_001)).unwrap_err();

    assert_eq!(err, CorrectionTextError::TooLong);
    assert_eq!(count_corrections(&s), 0);
}

#[test]
fn history_keeps_every_correction() {
    let s = store_with_lines();
    for (i, fixed) in ["one", "two", "three"].into_iter().enumerate() {
        s.add_correction("m1", "u1", &text(fixed), 10 + i as u64)
            .unwrap();
    }

    let history = s.correction_history("m1", "u1").unwrap();

    assert_eq!(texts(&history), [Some("one"), Some("two"), Some("three")]);
    assert!(history.windows(2).all(|w| w[0].seq < w[1].seq));
    // another line and another meeting have no history of this line
    assert!(s.correction_history("m2", "x1").unwrap().is_empty());
    assert!(s.correction_history("m2", "u1").unwrap().is_empty());
}

#[test]
fn same_millisecond_uses_seq() {
    let s = store_with_lines();

    let first = s.add_correction("m1", "u1", &text("first"), 77).unwrap();
    let second = s.add_correction("m1", "u1", &text("second"), 77).unwrap();

    assert_eq!(first.created_ms, second.created_ms);
    assert!(first.seq < second.seq);
    let history = s.correction_history("m1", "u1").unwrap();
    assert_eq!(texts(&history), [Some("first"), Some("second")]);
}

#[test]
fn revert_stores_a_row_without_text() {
    let s = store_with_lines();
    s.add_correction("m1", "u1", &text("hello world"), 1)
        .unwrap();

    s.add_revert("m1", "u1", 2).unwrap();

    assert_eq!(count_corrections(&s), 2);
    let history = s.correction_history("m1", "u1").unwrap();
    assert_eq!(history[1].text, None);
    assert_eq!(history[1].created_ms, 2);
}

#[test]
fn revert_keeps_earlier_rows() {
    let s = store_with_lines();
    s.add_correction("m1", "u1", &text("hello world"), 1)
        .unwrap();
    let before = s.correction_history("m1", "u1").unwrap();

    s.add_revert("m1", "u1", 2).unwrap();

    let history = s.correction_history("m1", "u1").unwrap();
    assert_eq!(history.len(), 2);
    assert_eq!(history[0], before[0]);
    assert_eq!(texts(&history), [Some("hello world"), None]);
}

#[test]
fn revert_then_correct_again_is_kept_in_order() {
    let s = store_with_lines();
    s.add_correction("m1", "u1", &text("one"), 1).unwrap();
    s.add_revert("m1", "u1", 2).unwrap();
    s.add_correction("m1", "u1", &text("two"), 3).unwrap();
    s.add_revert("m1", "u1", 4).unwrap();

    let history = s.correction_history("m1", "u1").unwrap();

    assert_eq!(texts(&history), [Some("one"), None, Some("two"), None]);
}

#[test]
fn revert_with_nothing_is_refused() {
    let s = store_with_lines();

    // a line that never had a correction
    let err = s.add_revert("m1", "u1", 1).unwrap_err();
    assert!(matches!(err, StoreError::NothingToRevert), "{err}");
    assert_eq!(count_corrections(&s), 0);

    // a line whose newest row is already a revert
    s.add_correction("m1", "u1", &text("fix"), 2).unwrap();
    s.add_revert("m1", "u1", 3).unwrap();
    let err = s.add_revert("m1", "u1", 4).unwrap_err();
    assert!(matches!(err, StoreError::NothingToRevert), "{err}");
    assert_eq!(count_corrections(&s), 2);
}

#[test]
fn revert_on_wrong_target_is_refused() {
    let s = store_with_lines();
    s.upsert_utterance(&line("p1", "m1", 10, SegmentStatus::Partial, "partial"))
        .unwrap();
    s.add_correction("m1", "u1", &text("fix"), 1).unwrap();
    let before = count_corrections(&s);

    for (meeting, target) in [("m1", "nope"), ("m1", "x1"), ("m1", "p1"), ("m2", "u1")] {
        let err = s.add_revert(meeting, target, 2).unwrap_err();
        assert!(
            matches!(err, StoreError::CorrectionTarget),
            "{meeting}/{target}: {err}"
        );
    }

    assert_eq!(count_corrections(&s), before);
}

#[test]
fn no_text_in_logs() {
    const SECRET: &str = "zqx-correction-text-7731";
    let s = store_with_lines();
    let mut captured: Vec<String> = Vec::new();

    let ok = text(SECRET);
    captured.push(format!("{ok:?}"));
    s.add_correction("m1", "u1", &ok, 1).unwrap();
    s.add_revert("m1", "u1", 2).unwrap();
    // refused add (wrong target) and refused revert (nothing to revert)
    let refused = s.add_correction("m1", "nope", &ok, 3).unwrap_err();
    captured.push(format!("{refused} {refused:?}"));
    let refused = s.add_revert("m1", "u1", 4).unwrap_err();
    captured.push(format!("{refused} {refused:?}"));
    // refused text: the text itself is never in the message
    for raw in [
        format!("{SECRET}\n{SECRET}"),
        format!("{SECRET}{}", "x".repeat(MAX_CORRECTION_CHARS)),
    ] {
        let refused = CorrectionText::from_user_input(&raw).unwrap_err();
        captured.push(format!("{refused} {refused:?}"));
    }
    // the store module and the command module have no print, log or trace
    // statement at all
    for (name, source) in [
        (
            "store corrections.rs",
            include_str!("../src/corrections.rs"),
        ),
        (
            "command corrections.rs",
            include_str!("../../../apps/desktop/src-tauri/src/commands/corrections.rs"),
        ),
    ] {
        for call in [
            "println!",
            "eprintln!",
            "print!",
            "dbg!",
            "log::",
            "tracing::",
        ] {
            assert!(!source.contains(call), "{name} holds {call}");
        }
    }

    for line in captured {
        assert!(!line.contains(SECRET), "{line}");
    }
}

// ---- effective transcript and stale summary ----

fn seen(s: &Store, meeting: &str) -> Vec<(String, String, Option<String>)> {
    s.effective_transcript(meeting)
        .unwrap()
        .into_iter()
        .map(|l| (l.line_id, l.original_text, l.correction))
        .collect()
}

fn add_summary(s: &Store, id: &str, meeting: &str, created_ms: i64) {
    s.conn()
        .execute(
            "INSERT INTO summaries (id, meeting_id, body, created_ms) VALUES (?1, ?2, 'body', ?3)",
            summary_insert_args(id, meeting, created_ms),
        )
        .unwrap();
}

fn summary_insert_args(id: &str, meeting: &str, created_ms: i64) -> (String, String, i64) {
    (id.to_string(), meeting.to_string(), created_ms)
}

#[test]
fn transcript_has_id_original_and_correction_in_time_order() {
    let s = store_with_lines();
    // stored out of time order; two lines share a start time and sort by id
    s.upsert_utterance(&line("u3", "m1", 20, SegmentStatus::Final, "third"))
        .unwrap();
    s.upsert_utterance(&line("u2b", "m1", 10, SegmentStatus::Final, "second b"))
        .unwrap();
    s.upsert_utterance(&line("u2a", "m1", 10, SegmentStatus::Final, "second a"))
        .unwrap();
    s.add_correction("m1", "u3", &text("third fixed"), 1)
        .unwrap();
    s.add_correction("m1", "u1", &text("hello world"), 2)
        .unwrap();

    let found = seen(&s, "m1");

    let line = |id: &str, original: &str, fix: Option<&str>| {
        (
            id.to_string(),
            original.to_string(),
            fix.map(str::to_string),
        )
    };
    assert_eq!(
        found,
        [
            line("u1", "hello wrold", Some("hello world")),
            line("u2a", "second a", None),
            line("u2b", "second b", None),
            line("u3", "third", Some("third fixed")),
        ]
    );
}

#[test]
fn transcript_without_corrections_shows_originals() {
    let s = store_with_lines();
    s.upsert_utterance(&line("u2", "m1", 10, SegmentStatus::Final, "second"))
        .unwrap();

    let lines: Vec<EffectiveLine> = s.effective_transcript("m1").unwrap();

    assert_eq!(lines.len(), 2);
    for l in &lines {
        assert_eq!(l.correction, None);
        assert_eq!(l.text(), l.original_text);
    }
    assert_eq!(lines[0].text(), "hello wrold");
}

#[test]
fn transcript_has_only_final_lines() {
    let s = store_with_lines();
    s.upsert_utterance(&line("p1", "m1", 10, SegmentStatus::Partial, "partial"))
        .unwrap();
    s.upsert_utterance(&line("t1", "m1", 20, SegmentStatus::Stable, "stable"))
        .unwrap();

    let ids: Vec<String> = seen(&s, "m1").into_iter().map(|l| l.0).collect();

    assert_eq!(ids, ["u1"]);
    assert!(seen(&s, "nope").is_empty());
}

#[test]
fn effective_text_follows_the_newest_row() {
    let s = store_with_lines();
    let effective =
        |s: &Store| -> String { s.effective_transcript("m1").unwrap()[0].text().to_string() };
    assert_eq!(effective(&s), "hello wrold");

    s.add_correction("m1", "u1", &text("one"), 5).unwrap();
    assert_eq!(effective(&s), "one");
    // two rows in one millisecond: the higher seq wins
    s.add_correction("m1", "u1", &text("two"), 9).unwrap();
    s.add_correction("m1", "u1", &text("three"), 9).unwrap();
    assert_eq!(effective(&s), "three");
    // a row that carries an earlier time but a higher seq still wins
    s.add_correction("m1", "u1", &text("four"), 1).unwrap();
    assert_eq!(effective(&s), "four");
    // a revert gives the original back and keeps the history
    s.add_revert("m1", "u1", 10).unwrap();
    assert_eq!(effective(&s), "hello wrold");
    assert_eq!(s.effective_transcript("m1").unwrap()[0].correction, None);
    assert_eq!(s.correction_history("m1", "u1").unwrap().len(), 5);
    s.add_correction("m1", "u1", &text("five"), 11).unwrap();
    assert_eq!(effective(&s), "five");
}

#[test]
fn stale_when_correction_is_strictly_newer() {
    let s = store_with_lines();
    add_summary(&s, "s1", "m1", 100);
    s.add_correction("m1", "u1", &text("fix"), 101).unwrap();

    assert!(s.summary_is_stale("m1").unwrap());
    // a revert row is a change of the text too
    let s = store_with_lines();
    add_summary(&s, "s1", "m1", 100);
    s.add_correction("m1", "u1", &text("fix"), 50).unwrap();
    assert!(!s.summary_is_stale("m1").unwrap(), "older correction");
    s.add_revert("m1", "u1", 101).unwrap();
    assert!(s.summary_is_stale("m1").unwrap());
}

#[test]
fn not_stale_without_reason() {
    // no summary
    let s = store_with_lines();
    s.add_correction("m1", "u1", &text("fix"), 101).unwrap();
    assert!(!s.summary_is_stale("m1").unwrap(), "no summary");

    // no correction
    let s = store_with_lines();
    add_summary(&s, "s1", "m1", 100);
    assert!(!s.summary_is_stale("m1").unwrap(), "no correction");

    // a summary newer than every correction, and a correction of another meeting
    let s = store_with_lines();
    s.add_correction("m1", "u1", &text("fix"), 99).unwrap();
    s.add_correction("m2", "x1", &text("other"), 500).unwrap();
    add_summary(&s, "s1", "m1", 100);
    assert!(!s.summary_is_stale("m1").unwrap(), "newer summary");
}

#[test]
fn not_stale_when_times_are_equal() {
    let s = store_with_lines();
    add_summary(&s, "s1", "m1", 100);
    s.add_correction("m1", "u1", &text("fix"), 100).unwrap();

    assert!(!s.summary_is_stale("m1").unwrap());
}

// ---- meeting delete ----

#[test]
fn delete_removes_corrections_in_the_same_transaction() {
    let s = store_with_lines();
    s.add_correction("m1", "u1", &text("fix one"), 1).unwrap();
    s.add_revert("m1", "u1", 2).unwrap();
    s.add_correction("m2", "x1", &text("kept"), 3).unwrap();
    assert_eq!(count_corrections(&s), 3, "precondition");

    let outcome = s.delete_meeting("m1").unwrap();

    assert!(outcome.deleted);
    let left = correction_rows(&s);
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].1, "m2");
    assert!(s.correction_history("m1", "u1").unwrap().is_empty());

    // The delete cannot be done in pieces: a failure after the meeting row is
    // gone (the cleanup mark is the last statement of the transaction) rolls the
    // corrections back with it.
    let s = store_with_lines();
    s.add_correction("m1", "u1", &text("fix one"), 1).unwrap();
    s.conn().execute_batch("DROP TABLE settings").unwrap();

    assert!(s.delete_meeting("m1").is_err());

    assert_eq!(count_corrections(&s), 1);
    assert_eq!(s.effective_transcript("m1").unwrap().len(), 1);
}

struct TempDir(std::path::PathBuf);

impl TempDir {
    fn new() -> Self {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "store-corrections-{}-{nanos}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn on_disk(db: &std::path::Path, needle: &str) -> bool {
    let wal = std::path::PathBuf::from(format!("{}-wal", db.display()));
    [db.to_path_buf(), wal].iter().any(|file| {
        std::fs::read(file)
            .unwrap_or_default()
            .windows(needle.len())
            .any(|w| w == needle.as_bytes())
    })
}

#[test]
fn no_correction_text_stays_in_file_or_log() {
    const MARKER: &str = "zqx-unique-correction-marker-90210";
    let dir = TempDir::new();
    let db = dir.0.join("interlo.db");
    let s = Store::open(&db).unwrap();
    s.insert_meeting("m1", "first", 1).unwrap();
    s.insert_meeting("m2", "second", 1).unwrap();
    for i in 0..30_u64 {
        s.upsert_utterance(&line(
            &format!("u{i}"),
            "m1",
            i * 1_000,
            SegmentStatus::Final,
            &format!("line {i}"),
        ))
        .unwrap();
        s.add_correction("m1", &format!("u{i}"), &text(&format!("{MARKER} {i}")), i)
            .unwrap();
    }
    s.upsert_utterance(&line("x1", "m2", 0, SegmentStatus::Final, "other"))
        .unwrap();
    assert!(on_disk(&db, MARKER), "precondition: the text is on disk");

    let outcome = s.delete_meeting("m1").unwrap();

    assert!(outcome.deleted && outcome.scrubbed, "{outcome:?}");
    assert!(!on_disk(&db, MARKER), "correction text is left on disk");
    assert_eq!(count_corrections(&s), 0);
}

// ---- no other table changes ----

/// Every row of every table except the correction table and the internal
/// sequence table, as one text per row, keyed by table name.
fn other_tables(s: &Store) -> Vec<(String, Vec<String>)> {
    let names: Vec<String> = {
        let mut stmt = s
            .conn()
            .prepare(
                "SELECT name FROM sqlite_master
                 WHERE type = 'table' AND name NOT LIKE 'sqlite_%'
                   AND name <> 'utterance_corrections' AND sql NOT LIKE 'CREATE VIRTUAL%'
                 ORDER BY name",
            )
            .unwrap();
        stmt.query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    names
        .into_iter()
        .map(|name| {
            let mut stmt = s.conn().prepare(&format!("SELECT * FROM {name}")).unwrap();
            let width = stmt.column_count();
            let mut rows: Vec<String> = stmt
                .query_map([], |r| {
                    (0..width)
                        .map(|i| {
                            r.get::<_, rusqlite::types::Value>(i)
                                .map(|v| format!("{v:?}"))
                        })
                        .collect::<Result<Vec<_>, _>>()
                        .map(|cells| cells.join("|"))
                })
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            rows.sort();
            (name, rows)
        })
        .collect()
}

/// One row in each table that holds meeting data.
fn fill_other_tables(s: &Store) {
    s.conn()
        .execute_batch(
            "INSERT INTO speakers VALUES ('m1', 'sp1', 'Ann');
             INSERT INTO summaries VALUES ('s1', 'm1', 'the summary body', 5);
             INSERT INTO insights VALUES ('i1', 'm1', 'kind', 'body', '[\"u1\"]');
             INSERT INTO tags VALUES ('work');
             INSERT INTO tasks VALUES ('t1', 'm1', 'task', 7, 'open');
             INSERT INTO jobs (id, meeting_id, kind, state, run_at_ms)
                 VALUES ('j1', 'm1', 'summary', 'queued', 8);
             INSERT INTO models VALUES ('mod1', 'https://example.test/m', 'ab', 3, 9);
             INSERT INTO settings VALUES ('k', 'v');",
        )
        .unwrap();
    s.insert_note("n1", Some("m1"), "a note", Some("work"), 6)
        .unwrap();
    s.journal().append(&journal_event("e1", "m1", 1)).unwrap();
}

fn journal_event(id: &str, session: &str, sequence: u64) -> meeting_core::protocol::Envelope {
    use meeting_core::protocol::{Envelope, EventPayload, TranscriptSegment};
    let payload = EventPayload::TranscriptSegmentUpdated(TranscriptSegment {
        segment_id: format!("seg_{sequence}"),
        source_id: "incoming".into(),
        revision: 1,
        start_ms: 0,
        end_ms: 1_000,
        status: SegmentStatus::Final,
        language: Language::En,
        text: "hello wrold".into(),
    });
    Envelope::new(id, session, sequence, "2026-12-02T00:00:00.000Z", &payload).unwrap()
}

#[test]
fn other_tables_are_unchanged_by_add_and_revert() {
    let s = store_with_lines();
    fill_other_tables(&s);
    let before = other_tables(&s);
    assert!(
        before.iter().all(|(_, rows)| !rows.is_empty()),
        "precondition: {:?}",
        before
            .iter()
            .filter(|(_, r)| r.is_empty())
            .map(|(n, _)| n)
            .collect::<Vec<_>>()
    );

    s.add_correction("m1", "u1", &text("hello world"), 100)
        .unwrap();
    s.add_correction("m1", "u1", &text("hello there"), 101)
        .unwrap();
    s.add_revert("m1", "u1", 102).unwrap();

    assert_eq!(other_tables(&s), before);
    assert_eq!(count_corrections(&s), 3);
}

#[test]
fn summaries_rows_are_unchanged() {
    let s = store_with_lines();
    fill_other_tables(&s);
    let summaries = |s: &Store| -> Vec<String> {
        let mut stmt = s
            .conn()
            .prepare("SELECT concat_ws('|', id, meeting_id, body, created_ms) FROM summaries")
            .unwrap();
        stmt.query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    let before = summaries(&s);
    assert_eq!(before.len(), 1, "precondition");

    // a correction made later than the summary makes it stale and leaves it alone
    s.add_correction("m1", "u1", &text("hello world"), 100)
        .unwrap();
    assert!(s.summary_is_stale("m1").unwrap());
    s.add_revert("m1", "u1", 101).unwrap();

    assert_eq!(summaries(&s), before);
}
