//! Recorded sequences for the caption recorder (M1-10, AC-03 to AC-05, AC-07, AC-09).
//! Fixtures: fixtures/protocol/recorded/*.json, one sequence per file.

// Test-only file: its helper fns are not `#[test]` fns, so the clippy.toml test exemption skips them.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use meeting_core::coordinator::{Applied, Caption, SessionView};
use meeting_core::protocol::{Envelope, EventPayload, Language, SegmentStatus, TranslationStatus};
use meeting_core::recorder::{
    CaptionRecorder, EventLog, LineFact, LogFailure, Recorded, Refusal, TranslationOutcome,
};
use serde_json::Value;
use std::sync::{Arc, Mutex};

const MEETING: &str = "meeting-t";
const AT: &str = "2026-12-02T00:00:00.000Z";

const FIXTURES: [(&str, &str); 5] = [
    (
        "late_result",
        include_str!("../../../fixtures/protocol/recorded/late_result.json"),
    ),
    (
        "translation_first",
        include_str!("../../../fixtures/protocol/recorded/translation_first.json"),
    ),
    (
        "empty_result",
        include_str!("../../../fixtures/protocol/recorded/empty_result.json"),
    ),
    (
        "replaced_segment",
        include_str!("../../../fixtures/protocol/recorded/replaced_segment.json"),
    ),
    (
        "repeated_event_id",
        include_str!("../../../fixtures/protocol/recorded/repeated_event_id.json"),
    ),
];

#[derive(Clone, Default)]
struct MemoryLog {
    rows: Arc<Mutex<Vec<Envelope>>>,
    /// Fail every append from this one (1-based) on.
    fail_from: Option<usize>,
    tries: Arc<Mutex<usize>>,
}

impl MemoryLog {
    fn rows(&self) -> Vec<Envelope> {
        self.rows.lock().unwrap().clone()
    }
    fn tries(&self) -> usize {
        *self.tries.lock().unwrap()
    }
}

impl EventLog for MemoryLog {
    fn append(&mut self, env: &Envelope) -> Result<(), LogFailure> {
        let mut tries = self.tries.lock().unwrap();
        *tries += 1;
        if self.fail_from.is_some_and(|n| *tries >= n) {
            return Err(LogFailure { code: "append" });
        }
        self.rows.lock().unwrap().push(env.clone());
        Ok(())
    }
}

struct Run {
    steps: Vec<(String, Recorded)>,
    log: MemoryLog,
    recorder: CaptionRecorder,
    expected_captions: Vec<Value>,
}

fn run_fixture(text: &str) -> Run {
    let doc: Value = serde_json::from_str(text).unwrap();
    let log = MemoryLog::default();
    let mut recorder = CaptionRecorder::new(MEETING, Box::new(log.clone()));
    let mut steps = Vec::new();
    for step in doc["steps"].as_array().unwrap() {
        let payload: EventPayload =
            serde_json::from_value(step["payload"].clone()).expect("payload decodes");
        let event_id = step["eventId"].as_str();
        let recorded = recorder.record_payload(AT, event_id, payload);
        steps.push((step["expect"].as_str().unwrap().to_string(), recorded));
    }
    Run {
        steps,
        log,
        recorder,
        expected_captions: doc["expectedCaptions"].as_array().unwrap().clone(),
    }
}

fn status_text(status: SegmentStatus) -> &'static str {
    match status {
        SegmentStatus::Partial => "partial",
        SegmentStatus::Stable => "stable",
        SegmentStatus::Final => "final",
    }
}

fn translation_text(status: Option<TranslationStatus>) -> Value {
    match status {
        None => Value::Null,
        Some(TranslationStatus::Pending) => "pending".into(),
        Some(TranslationStatus::Partial) => "partial".into(),
        Some(TranslationStatus::Final) => "final".into(),
        Some(TranslationStatus::Failed) => "failed".into(),
    }
}

fn caption_json(c: &Caption) -> Value {
    serde_json::json!({
        "segmentId": c.segment_id,
        "sourceId": c.source_id,
        "sourceText": c.source_text,
        "sourceStatus": status_text(c.source_status),
        "targetText": c.target_text,
        "translationStatus": translation_text(c.translation_status),
        "sourceRevision": c.source_revision,
    })
}

fn expected_json(v: &Value) -> Value {
    let mut v = v.clone();
    v["sourceId"] = "outgoing".into();
    v
}

fn check_expectations(name: &str, run: &Run) {
    for (i, (expect, recorded)) in run.steps.iter().enumerate() {
        let got = match recorded.refusal {
            None => "applied",
            Some(Refusal::Duplicate) => "duplicate",
            Some(Refusal::Rejected(_)) => "rejected",
        };
        assert_eq!(got, expect, "{name}: step {}", i + 1);
    }
    let got: Vec<Value> = run.recorder.captions().iter().map(caption_json).collect();
    let want: Vec<Value> = run.expected_captions.iter().map(expected_json).collect();
    assert_eq!(got, want, "{name}: final captions");
    let applied = run.steps.iter().filter(|(e, _)| e == "applied").count();
    assert_eq!(
        run.log.rows().len(),
        applied,
        "{name}: only applied events are journaled"
    );
}

fn fixture(name: &str) -> &'static str {
    FIXTURES.iter().find(|(n, _)| *n == name).unwrap().1
}

#[test]
fn late_translation_result_after_a_newer_source_revision_is_refused() {
    let run = run_fixture(fixture("late_result"));
    check_expectations("late_result", &run);
}

#[test]
fn translation_before_the_final_source_revision_is_refused_and_not_journaled() {
    let run = run_fixture(fixture("translation_first"));
    check_expectations("translation_first", &run);
    let types: Vec<String> = run
        .log
        .rows()
        .iter()
        .map(|r| r.event_type.clone())
        .collect();
    assert_eq!(
        types,
        vec![
            "transcript.segment.updated",
            "transcript.segment.updated",
            "translation.segment.updated"
        ]
    );
}

#[test]
fn empty_translation_is_final_with_no_text() {
    let run = run_fixture(fixture("empty_result"));
    check_expectations("empty_result", &run);
    let captions = run.recorder.captions();
    assert_eq!(captions[0].target_text.as_deref(), Some(""));
    assert_eq!(
        captions[0].translation_status,
        Some(TranslationStatus::Final)
    );
}

#[test]
fn event_for_a_replaced_segment_is_refused() {
    let run = run_fixture(fixture("replaced_segment"));
    check_expectations("replaced_segment", &run);
}

#[test]
fn a_repeated_event_id_is_a_no_op_and_not_journaled() {
    let run = run_fixture(fixture("repeated_event_id"));
    check_expectations("repeated_event_id", &run);
    let ids: Vec<String> = run.log.rows().iter().map(|r| r.event_id.clone()).collect();
    assert_eq!(ids, vec!["evt-a", "evt-b"]);
}

#[test]
fn refused_event_takes_no_sequence_number() {
    for (name, text) in FIXTURES {
        let run = run_fixture(text);
        let sequences: Vec<u64> = run.log.rows().iter().map(|r| r.sequence).collect();
        assert!(!sequences.is_empty(), "{name}: the run journaled nothing");
        let want: Vec<u64> = (1..=sequences.len() as u64).collect();
        assert_eq!(sequences, want, "{name}: sequences run 1..n with no gap");
        assert_eq!(run.recorder.last_sequence(), want.len() as u64, "{name}");
    }
}

fn line(n: u32, text: &str) -> LineFact {
    LineFact {
        line_id: format!("line-{n}"),
        source_id: "outgoing".into(),
        language: Language::Vi,
        start_ms: u64::from(n) * 1_000,
        end_ms: u64::from(n) * 1_000 + 900,
        revision: 1,
        status: SegmentStatus::Final,
        text: text.into(),
    }
}

#[test]
fn a_repeated_sentence_stays_two_lines() {
    let log = MemoryLog::default();
    let mut recorder = CaptionRecorder::new(MEETING, Box::new(log.clone()));
    for n in 1..=2 {
        assert_eq!(recorder.record_line(AT, line(n, "xin chao")).refusal, None);
        let tr = recorder.record_translation(
            AT,
            &format!("line-{n}"),
            1,
            TranslationOutcome::Done,
            "hello",
        );
        assert_eq!(tr.refusal, None);
    }
    let captions = recorder.captions();
    assert_eq!(captions.len(), 2);
    assert_ne!(captions[0].segment_id, captions[1].segment_id);
    assert_eq!(captions[0].source_text, captions[1].source_text);

    let mut replay = SessionView::replay(MEETING);
    for env in log.rows() {
        assert_eq!(replay.apply(&env), Applied::Applied);
    }
    assert_eq!(replay.captions(), captions);
    assert_eq!(log.rows().len(), 4);
}

#[test]
fn a_translation_of_an_older_source_revision_is_refused() {
    let log = MemoryLog::default();
    let mut recorder = CaptionRecorder::new(MEETING, Box::new(log.clone()));
    let mut first = line(1, "xin");
    first.status = SegmentStatus::Partial;
    recorder.record_line(AT, first);
    let mut second = line(1, "xin chao");
    second.revision = 2;
    recorder.record_line(AT, second);

    let late = recorder.record_translation(AT, "line-1", 1, TranslationOutcome::Done, "hi");

    assert!(late.refusal.is_some());
    assert_eq!(log.rows().len(), 2);
    assert_eq!(recorder.captions()[0].translation_status, None);
}

#[test]
fn chain_facts_get_the_ids_of_the_decision_list() {
    let log = MemoryLog::default();
    let mut recorder = CaptionRecorder::new(MEETING, Box::new(log.clone()));
    recorder.record_line(AT, line(7, "a"));
    recorder.record_translation(AT, "line-7", 1, TranslationOutcome::Done, "b");
    recorder.record_line(AT, line(8, "c"));
    recorder.record_translation(AT, "line-8", 1, TranslationOutcome::Failed, "");
    let rows = log.rows();
    let ids: Vec<&str> = rows.iter().map(|r| r.event_id.as_str()).collect();
    assert_eq!(
        ids,
        ["meeting-t-1", "meeting-t-2", "meeting-t-3", "meeting-t-4"]
    );
    assert!(rows.iter().all(|r| r.session_id == MEETING));
    let first = rows[1].event().unwrap();
    match first {
        EventPayload::TranslationSegmentUpdated(t) => {
            assert_eq!(t.translation_id, "tr-line-7");
            assert_eq!(t.source_segment_id, "line-7");
            assert_eq!(t.source_revision, 1);
            assert_eq!(t.revision, 1);
            assert_eq!(t.provider_id, "local");
            assert_eq!(t.status, TranslationStatus::Final);
            assert_eq!(t.target_language, Language::En);
        }
        other => panic!("not a translation: {other:?}"),
    }
    assert_eq!(rows[3].event_type, "translation.segment.failed");
}

#[test]
fn final_line_and_final_translation_are_never_rewritten() {
    let log = MemoryLog::default();
    let mut recorder = CaptionRecorder::new(MEETING, Box::new(log.clone()));
    recorder.record_line(AT, line(1, "xin chao"));
    recorder.record_translation(AT, "line-1", 1, TranslationOutcome::Done, "hello");
    let before = recorder.captions();

    let mut rewrite = line(1, "other words");
    rewrite.revision = 2;
    assert!(matches!(
        recorder.record_line(AT, rewrite).refusal,
        Some(Refusal::Rejected(_))
    ));
    for outcome in [
        TranslationOutcome::Done,
        TranslationOutcome::Empty,
        TranslationOutcome::Failed,
    ] {
        let r = recorder.record_translation(AT, "line-1", 1, outcome, "changed");
        assert!(
            matches!(r.refusal, Some(Refusal::Rejected(_))),
            "{outcome:?}"
        );
    }
    assert_eq!(recorder.captions(), before);
    assert_eq!(log.rows().len(), 2);
}

fn rank(c: &Caption) -> (u32, u8, u8) {
    let source = match c.source_status {
        SegmentStatus::Partial => 0,
        SegmentStatus::Stable => 1,
        SegmentStatus::Final => 2,
    };
    let target = match c.translation_status {
        None | Some(TranslationStatus::Pending) => 0,
        Some(TranslationStatus::Partial) => 1,
        Some(TranslationStatus::Final | TranslationStatus::Failed) => 2,
    };
    (c.source_revision, source, target)
}

#[test]
fn a_lines_state_never_moves_back_in_the_screen_events() {
    let mut runs: Vec<Vec<Recorded>> = FIXTURES
        .iter()
        .map(|(_, text)| {
            run_fixture(text)
                .steps
                .into_iter()
                .map(|(_, r)| r)
                .collect()
        })
        .collect();
    let mut recorder = CaptionRecorder::new(MEETING, Box::new(MemoryLog::default()));
    let mut mixed = vec![recorder.record_line(AT, line(1, "a"))];
    mixed.push(recorder.record_translation(AT, "line-1", 1, TranslationOutcome::Done, "b"));
    mixed.push(recorder.record_line(AT, line(2, "c")));
    mixed.push(recorder.record_translation(AT, "line-2", 1, TranslationOutcome::Empty, ""));
    mixed.push(recorder.record_translation(AT, "line-2", 1, TranslationOutcome::Failed, ""));
    runs.push(mixed);

    let mut screen_events = 0;
    for events in &runs {
        let mut last: std::collections::HashMap<String, (u32, u8, u8)> = Default::default();
        for caption in events.iter().filter_map(|r| r.caption.as_ref()) {
            screen_events += 1;
            let now = rank(caption);
            if let Some(prev) = last.insert(caption.segment_id.clone(), now) {
                assert!(
                    now >= prev,
                    "{} went from {prev:?} to {now:?}",
                    caption.segment_id
                );
            }
        }
    }
    assert!(
        screen_events >= 10,
        "the runs gave {screen_events} screen events"
    );
}

#[test]
fn no_text_in_the_refusal_report() {
    let log = MemoryLog::default();
    let mut recorder = CaptionRecorder::new(MEETING, Box::new(log));
    recorder.record_line(AT, line(1, "secret words here"));
    let mut again = line(1, "more secret words");
    again.revision = 2;
    let refused = recorder.record_line(AT, again);
    assert!(refused.refusal.is_some());
    let report = format!("{refused:?}");
    assert!(!report.contains("secret"), "{report}");
    assert!(!report.contains("words"), "{report}");
    assert!(refused.caption.is_none());
    match refused.refusal {
        Some(Refusal::Rejected(code)) => {
            assert!(!code.contains(' '), "a code, not a sentence: {code}")
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_failed_append_is_reported_once_and_stops_more_appends() {
    let log = MemoryLog {
        fail_from: Some(2),
        ..MemoryLog::default()
    };
    let mut recorder = CaptionRecorder::new(MEETING, Box::new(log.clone()));
    let first = recorder.record_line(AT, line(1, "a"));
    assert_eq!(first.journal_failed_now, None);
    let second = recorder.record_translation(AT, "line-1", 1, TranslationOutcome::Done, "b");
    assert_eq!(second.journal_failed_now, Some("append"));
    assert!(
        second.caption.is_some(),
        "the caption still reaches the screen"
    );
    let third = recorder.record_line(AT, line(2, "c"));
    assert_eq!(third.journal_failed_now, None, "reported once");
    assert!(third.caption.is_some());
    assert_eq!(log.tries(), 2, "no append after the failure");
    assert_eq!(recorder.captions().len(), 2);
}
