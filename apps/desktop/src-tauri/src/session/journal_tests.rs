//! The journal and the screen events of a meeting (M1-10, AC-01, AC-02, AC-07,
//! AC-09, AC-10). The chain is the fake one of the session tests.

use std::collections::BTreeSet;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use engine_host::live_chain::{Caption, Translation, TranslationOutcome};
use meeting_core::coordinator::{Applied, SessionView};
use meeting_core::protocol::{
    Envelope, EventPayload, SegmentStatus, SessionStatus, TranslationStatus,
};
use meeting_core::recorder::EventLog;
use store::Store;

use crate::events::{BannerKind, CaptionEvent, TargetStatus};
use crate::ipc::Direction;
use crate::session::feed::{CaptionFeed, SharedStore, StoreLog, JOURNAL_WARNING};
use crate::session::testing::{
    memory_store, until, Events, Folder, Journal, ManualClock, Rig, TranslationScript,
};

const AT: &str = "2026-12-02T00:00:00.000Z";

/// One caption line as a comparison sees it: direction, source text, source
/// status, English text, translation status. No timing.
type Line = (String, String, bool, String, String);

fn status_name(status: TargetStatus) -> String {
    format!("{status:?}")
}

/// The lines that a list of screen events reduces to: the last event of each
/// line, in the order the lines first appeared.
fn screen_lines(events: &[CaptionEvent]) -> Vec<Line> {
    let mut order: Vec<&str> = Vec::new();
    for event in events {
        if !order.contains(&event.line_id.as_str()) {
            order.push(&event.line_id);
        }
    }
    order
        .into_iter()
        .map(|id| {
            let last = events.iter().rev().find(|e| e.line_id == id).unwrap();
            (
                format!("{:?}", last.direction),
                last.source.clone(),
                last.is_final,
                last.target.clone(),
                status_name(last.target_status),
            )
        })
        .collect()
}

/// The lines of a replay of the journal of a meeting.
fn replay_lines(store: &Arc<Mutex<Store>>, meeting: &str) -> Vec<Line> {
    let rows = store.lock().unwrap().journal().load(meeting).unwrap();
    let mut view = SessionView::replay(meeting);
    for env in &rows {
        assert_eq!(
            view.apply(env),
            Applied::Applied,
            "replay of {}",
            env.event_id
        );
    }
    view.captions()
        .into_iter()
        .map(|c| {
            let target = c.target_text.clone().unwrap_or_default();
            let status = match c.translation_status {
                Some(TranslationStatus::Failed) => TargetStatus::Failed,
                Some(TranslationStatus::Final) if target.is_empty() => TargetStatus::None,
                Some(TranslationStatus::Final) => TargetStatus::Done,
                _ => TargetStatus::Pending,
            };
            (
                if c.source_id == "outgoing" {
                    format!("{:?}", Direction::Out)
                } else {
                    format!("{:?}", Direction::In)
                },
                c.source_text,
                c.source_status == SegmentStatus::Final,
                target,
                status_name(status),
            )
        })
        .collect()
}

fn lines_seen(rig: &Rig) -> usize {
    rig.events
        .captions()
        .iter()
        .map(|c| c.line_id.clone())
        .collect::<BTreeSet<_>>()
        .len()
}

/// Speak one sentence into the microphone of this start and wait until the
/// screen has `lines` lines.
fn speak(rig: &Rig, microphone: usize, lines: usize) {
    rig.fake.feed(microphone).utterance();
    until("the line", || lines_seen(rig) >= lines);
}

fn finished(rig: &Rig, lines: usize) {
    until("every translation ended", || {
        let captions = rig.events.captions();
        let lines_done = screen_lines(&captions)
            .iter()
            .filter(|l| l.4 != status_name(TargetStatus::Pending))
            .count();
        lines_done >= lines
    });
}

fn warnings(rig: &Rig) -> Vec<String> {
    rig.events
        .banners()
        .into_iter()
        .filter(|b| b.kind == BannerKind::Warning)
        .map(|b| b.message)
        .filter(|m| m == JOURNAL_WARNING)
        .collect()
}

fn status_event(from: SessionStatus, to: SessionStatus) -> EventPayload {
    EventPayload::SessionStatusChanged { from, to }
}

#[test]
fn replay_of_the_journal_equals_the_screen_captions() {
    let rig = Rig::with_store(Some(memory_store()));
    rig.fake.translator.script.lock().unwrap().extend([
        TranslationScript::Reply("en one".to_string()),
        TranslationScript::Error,
        TranslationScript::Error,
        TranslationScript::Reply(String::new()),
    ]);
    rig.start().unwrap();
    for n in 1..=3 {
        speak(&rig, 0, n);
        finished(&rig, n);
    }
    rig.stop().unwrap();

    let store = rig.store.clone().unwrap();
    let live = screen_lines(&rig.events.captions());
    assert_eq!(live.len(), 3);
    let ends: Vec<&str> = live.iter().map(|l| l.4.as_str()).collect();
    assert_eq!(ends, ["Done", "Failed", "None"]);
    assert_eq!(replay_lines(&store, "m1"), live);
}

fn chain_caption(n: u64, text: &str) -> Caption {
    Caption {
        line_id: n,
        text: text.to_string(),
        delay_ms: 5,
    }
}

fn chain_translation(n: u64, text: &str, english: &str) -> Translation {
    Translation {
        line_id: n,
        source_text: text.to_string(),
        source_delay_ms: 5,
        outcome: TranslationOutcome::Done {
            text: english.to_string(),
            delay_ms: 7,
        },
    }
}

#[test]
fn ten_minutes_of_lines_give_each_line_once() {
    let clock = Arc::new(ManualClock::default());
    let store = memory_store();
    let feed = CaptionFeed::new(
        "m1",
        Box::new(StoreLog::new(Some(Arc::clone(&store)))),
        Arc::clone(&clock) as Arc<_>,
    );
    let events = Events::new(Journal::default());
    let mut chain_captions = 0;
    // One sentence a second for 600 seconds; every seventh sentence is the same words.
    for n in 1..=600_u64 {
        clock.set(n * 1_000);
        let text = if n % 7 == 0 {
            "the same words again".to_string()
        } else {
            format!("sentence {n}")
        };
        feed.caption(&chain_caption(n, &text), &events);
        chain_captions += 1;
        feed.translation(&chain_translation(n, &text, &format!("en {n}")), &events);
        feed.flush_due(&events);
    }
    feed.flush(&events);

    let screen = events.captions();
    let lines = screen_lines(&screen);
    assert_eq!(lines.len(), chain_captions);
    let ids: BTreeSet<&str> = screen.iter().map(|e| e.line_id.as_str()).collect();
    assert_eq!(ids.len(), 600, "each line id once");
    assert!(lines.iter().all(|l| l.4 == "Done"));
    let same = lines
        .iter()
        .filter(|l| l.1 == "the same words again")
        .count();
    assert_eq!(same, 85, "identical sentences stay separate lines");

    let rows = store.lock().unwrap().journal().load("m1").unwrap();
    let sources = rows
        .iter()
        .filter(|r| r.event_type == "transcript.segment.updated")
        .count();
    assert_eq!(sources, 600, "one source event per line");
    assert_eq!(rows.len(), 1_200);
    let sequences: Vec<u64> = rows.iter().map(|r| r.sequence).collect();
    assert_eq!(sequences, (1..=1_200).collect::<Vec<u64>>());
    assert_eq!(replay_lines(&store, "m1"), lines);
}

#[test]
fn the_same_sentence_twice_in_a_row_stays_two_lines() {
    let store = memory_store();
    let feed = CaptionFeed::new(
        "m1",
        Box::new(StoreLog::new(Some(Arc::clone(&store)))),
        Arc::new(ManualClock::default()),
    );
    let events = Events::new(Journal::default());
    for n in 1..=2 {
        feed.caption(&chain_caption(n, "the same words again"), &events);
        feed.translation(&chain_translation(n, "the same words again", "en"), &events);
    }
    feed.flush(&events);

    let lines = screen_lines(&events.captions());
    assert_eq!(lines.len(), 2, "the second one is a line of its own");
    assert_eq!(store.lock().unwrap().journal().load("m1").unwrap().len(), 4);
    assert_eq!(replay_lines(&store, "m1"), lines);
}

/// Speak two lines into a rig whose journal does not work.
fn two_lines_without_a_journal(rig: &Rig) {
    rig.start().unwrap();
    speak(rig, 0, 1);
    speak(rig, 0, 2);
    finished(rig, 2);
    assert_eq!(
        warnings(rig),
        [JOURNAL_WARNING],
        "the warning goes out once"
    );
    speak(rig, 0, 3);
    finished(rig, 3);
    assert_eq!(warnings(rig), [JOURNAL_WARNING], "and not again");
    assert_eq!(
        screen_lines(&rig.events.captions()).len(),
        3,
        "the captions still come"
    );
    rig.stop().unwrap();
}

#[test]
fn a_failed_append_keeps_the_meeting_and_warns_once() {
    let store = memory_store();
    store
        .lock()
        .unwrap()
        .conn()
        .execute("DROP TABLE events", [])
        .unwrap();
    let rig = Rig::with_store(Some(store));
    two_lines_without_a_journal(&rig);
}

#[test]
fn no_database_keeps_the_meeting_and_warns_once() {
    let rig = Rig::with_store(None);
    two_lines_without_a_journal(&rig);
}

#[test]
fn a_duplicate_or_conflict_answer_counts_as_a_failed_append() {
    let store = memory_store();
    let mut log = StoreLog::new(Some(Arc::clone(&store)));
    let env = |id: &str| {
        Envelope::new(
            id,
            "m1",
            1,
            AT,
            &status_event(SessionStatus::Idle, SessionStatus::Preparing),
        )
        .unwrap()
    };
    assert_eq!(log.append(&env("a")), Ok(()));
    assert_eq!(log.append(&env("a")).unwrap_err().code, "duplicate");
    assert_eq!(log.append(&env("b")).unwrap_err().code, "conflict");
    assert_eq!(
        StoreLog::new(None).append(&env("c")).unwrap_err().code,
        "no_database"
    );
}

#[test]
fn the_next_session_tries_the_journal_again() {
    let store = memory_store();
    // Another writer already took sequence 1 of the first meeting.
    let taken = Envelope::new(
        "taken",
        "m1",
        1,
        AT,
        &status_event(SessionStatus::Idle, SessionStatus::Preparing),
    )
    .unwrap();
    store.lock().unwrap().journal().append(&taken).unwrap();
    let rig = Rig::with_store(Some(Arc::clone(&store)));

    rig.start().unwrap();
    speak(&rig, 0, 1);
    finished(&rig, 1);
    until("the warning", || warnings(&rig).len() == 1);
    rig.stop().unwrap();
    assert_eq!(store.lock().unwrap().journal().load("m1").unwrap().len(), 1);

    rig.start().unwrap();
    speak(&rig, 1, 2);
    finished(&rig, 2);
    rig.stop().unwrap();
    let second = store.lock().unwrap().journal().load("m2").unwrap();
    assert_eq!(second.len(), 2, "the second meeting is journaled");
    assert_eq!(warnings(&rig).len(), 1, "no second warning");
}

#[test]
fn the_journal_holds_no_audio() {
    let rig = Rig::with_store(Some(memory_store()));
    rig.start().unwrap();
    speak(&rig, 0, 1);
    finished(&rig, 1);
    rig.stop().unwrap();

    let rows = rig
        .store
        .clone()
        .unwrap()
        .lock()
        .unwrap()
        .journal()
        .load("m1")
        .unwrap();
    assert_eq!(rows.len(), 2);
    let allowed: BTreeSet<&str> = [
        "segmentId",
        "sourceId",
        "revision",
        "startMs",
        "endMs",
        "status",
        "language",
        "text",
        "translationId",
        "sourceSegmentId",
        "sourceRevision",
        "targetLanguage",
        "providerId",
        "reason",
    ]
    .into_iter()
    .collect();
    for row in &rows {
        assert!(
            [
                "transcript.segment.updated",
                "translation.segment.updated",
                "translation.segment.failed"
            ]
            .contains(&row.event_type.as_str()),
            "{}",
            row.event_type
        );
        let keys: Vec<&String> = row.payload.as_object().unwrap().keys().collect();
        assert!(
            keys.iter().all(|k| allowed.contains(k.as_str())),
            "{keys:?}"
        );
        assert!(
            row.payload
                .as_object()
                .unwrap()
                .values()
                .all(|v| !v.is_array()),
            "no sample array"
        );
    }
}

/// Set in the child process of the log test below.
const LOG_CHILD: &str = "INTERLO_LOG_CHILD";
/// Words that only the transcript of that test holds.
const SPOKEN: &str = "sentinel-source-words";
const TRANSLATED: &str = "sentinel-english-words";

/// A journal that cannot be written and a refused fact: both log paths of the feed.
fn log_a_failed_append_and_a_refusal() {
    let feed = CaptionFeed::new(
        "m1",
        Box::new(StoreLog::new(None)),
        Arc::new(ManualClock::default()),
    );
    let events = Events::new(Journal::default());
    feed.caption(&chain_caption(1, SPOKEN), &events);
    feed.translation(&chain_translation(1, SPOKEN, TRANSLATED), &events);
    // No line 2 was sent, so the coordinator refuses this one.
    feed.translation(&chain_translation(2, SPOKEN, TRANSLATED), &events);
}

/// Runs itself in a child process, because only a process shows what it logs.
#[test]
fn the_log_of_a_failed_append_or_a_refusal_holds_no_text() {
    if std::env::var_os(LOG_CHILD).is_some() {
        log_a_failed_append_and_a_refusal();
        return;
    }
    let (_, module) = module_path!().split_once("::").unwrap();
    let name = format!("{module}::the_log_of_a_failed_append_or_a_refusal_holds_no_text");
    let child = Command::new(std::env::current_exe().unwrap())
        .args([name.as_str(), "--exact", "--nocapture"])
        .env(LOG_CHILD, "1")
        .output()
        .unwrap();
    assert!(child.status.success(), "the child run failed");
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&child.stdout),
        String::from_utf8_lossy(&child.stderr)
    );
    assert!(log.contains("journal off: no_database"), "{log}");
    assert!(log.contains("caption refused: "), "{log}");
    assert!(!log.contains(SPOKEN), "{log}");
    assert!(!log.contains(TRANSLATED), "{log}");
}

/// The 99th percentile (nearest rank) of 600 appends to a journal file, in
/// microseconds.
fn append_p99_us() -> u128 {
    let folder = Folder::new();
    let store: SharedStore = Some(Arc::new(Mutex::new(
        Store::open(folder.at("journal.db")).unwrap(),
    )));
    let mut log = StoreLog::new(store);
    let mut micros = Vec::new();
    for sequence in 1..=600_u64 {
        let payload =
            EventPayload::TranscriptSegmentUpdated(meeting_core::protocol::TranscriptSegment {
                segment_id: format!("line-{sequence}"),
                source_id: "outgoing".into(),
                revision: 1,
                start_ms: sequence,
                end_ms: sequence,
                status: SegmentStatus::Final,
                language: meeting_core::protocol::Language::Vi,
                text: "một câu tiếng Việt khá dài để ghi vào nhật ký sự kiện".into(),
            });
        let env = Envelope::new(format!("m1-{sequence}"), "m1", sequence, AT, &payload).unwrap();
        let started = Instant::now();
        log.append(&env).unwrap();
        micros.push(started.elapsed().as_micros());
    }
    micros.sort_unstable();
    // Nearest rank: the 594th of 600 sorted samples.
    micros[593]
}

/// Wall-clock time moves with the load of the machine, so a slow round is
/// measured again, and only three slow rounds fail. A slow append is slow in all.
#[test]
fn six_hundred_appends_have_a_p99_of_at_most_5_ms() {
    let mut rounds = Vec::new();
    for _ in 0..3 {
        let p99 = append_p99_us();
        println!("journal append p99: {p99} us (limit 5000 us)");
        if p99 <= 5_000 {
            return;
        }
        rounds.push(p99);
    }
    panic!("p99 over the limit in every round: {rounds:?} us");
}
