//! Caption corrections reach the summary input: the effective text goes in, the
//! line ids stay the same, and the citation check still passes (TASK-281).

// Test helpers outside #[test] functions may unwrap and expect.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use meeting_core::protocol::{Language, SegmentStatus};
use store::{CorrectionText, Store, Utterance};
use summary_jobs::{check_citations, Point, TranscriptLine};

fn final_line(id: &str, start_ms: u64, text: &str) -> Utterance {
    Utterance {
        id: id.into(),
        meeting_id: "m1".into(),
        source_id: "incoming".into(),
        speaker_id: None,
        start_ms,
        end_ms: start_ms + 1_000,
        status: SegmentStatus::Final,
        language: Language::En,
        revision: 1,
        text: text.into(),
    }
}

/// Meeting `m1` with three final lines; the second one is corrected.
fn corrected_meeting() -> Store {
    let s = Store::open_in_memory().expect("open");
    s.insert_meeting("m1", "Weekly sync", 1).expect("meeting");
    s.upsert_utterance(&final_line("u1", 0, "We ship on Friday."))
        .expect("u1");
    s.upsert_utterance(&final_line("u2", 2_000, "Ann owns the relese."))
        .expect("u2");
    s.upsert_utterance(&final_line("u3", 4_000, "Bob will test it."))
        .expect("u3");
    let fixed = CorrectionText::from_user_input("Ann owns the release.").expect("text");
    s.add_correction("m1", "u2", &fixed, 10)
        .expect("correction");
    s
}

/// What the summary job reads: one `TranscriptLine` per entry of the
/// effective transcript.
fn summary_input(s: &Store) -> Vec<TranscriptLine> {
    s.effective_transcript("m1")
        .expect("transcript")
        .iter()
        .map(|l| TranscriptLine {
            line_id: l.line_id.clone(),
            text: l.text().to_string(),
        })
        .collect()
}

#[test]
fn summary_text_is_the_effective_text_with_the_same_ids() {
    let s = corrected_meeting();

    let input = summary_input(&s);

    let ids: Vec<&str> = input.iter().map(|l| l.line_id.as_str()).collect();
    assert_eq!(ids, ["u1", "u2", "u3"]);
    let texts: Vec<&str> = input.iter().map(|l| l.text.as_str()).collect();
    assert_eq!(
        texts,
        [
            "We ship on Friday.",
            "Ann owns the release.",
            "Bob will test it."
        ]
    );
    // the saved line keeps its wrong word
    let saved: String = s
        .conn()
        .query_row("SELECT text FROM utterances WHERE id = 'u2'", [], |r| {
            r.get(0)
        })
        .expect("saved");
    assert_eq!(saved, "Ann owns the relese.");
}

#[test]
fn a_point_citing_a_corrected_line_passes() {
    let s = corrected_meeting();
    let known: Vec<String> = summary_input(&s).into_iter().map(|l| l.line_id).collect();
    let point = Point {
        text: "Ann owns the release".into(),
        line_ids: vec!["u2".into()],
    };

    let report = check_citations(&[point], &known);

    assert!(report.is_clean(), "{:?}", report.rejected);
    assert_eq!(report.accepted.len(), 1);
}
