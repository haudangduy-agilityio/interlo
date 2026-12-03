//! The caption feed of one meeting: chain facts go through the recorder (the
//! coordinator and the journal), and the caption that the coordinator holds for
//! the line goes to the screen in batches of one per `CAPTION_WINDOW_MS`.
//!
//! The screen event is built from the coordinator's caption, never from the
//! chain fact, so what the screen shows is what a replay of the journal shows.
//!
//! Lock order: phase lock, then the feed lock, then the store lock. A caller
//! holds the phase lock when it calls in. The feed never takes the phase lock.

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use engine_host::live_chain::{Caption, Clock, Translation, TranslationOutcome as ChainOutcome};
use meeting_core::coordinator::Caption as Line;
use meeting_core::protocol::{Envelope, Language, SegmentStatus, TranslationStatus};
use meeting_core::recorder::{
    CaptionRecorder, EventLog, LineFact, LogFailure, Recorded, Refusal, TranslationOutcome,
};
use store::{AppendOutcome, JournalError, Store};

use crate::events::{
    BannerEvent, BannerKind, CaptionCoalescer, CaptionEvent, LatencyEvent, RunState, SessionSink,
    StatusSink, TargetStatus, VoiceEvent, CAPTION_WINDOW_MS,
};
use crate::ipc::Direction;

/// The one warning of a meeting whose journal does not take events.
pub const JOURNAL_WARNING: &str = "Transcript is not being saved.";

/// The chain sends each line once, final: its revision never changes.
const LINE_REVISION: u32 = 1;

/// The source id of the owner's microphone.
const OUTGOING: &str = "outgoing";

/// The store that the journal writer uses; none when no database opened.
pub type SharedStore = Option<Arc<Mutex<Store>>>;

/// The id of a caption line, as every event of that line carries it.
pub(super) fn line_name(line: u64) -> String {
    format!("line-{line}")
}

/// Milliseconds as the events carry them.
pub(super) fn wire_ms(milliseconds: u64) -> u32 {
    u32::try_from(milliseconds).unwrap_or(u32::MAX)
}

/// The journal writer: appends under the store lock. A `Duplicate` answer is a
/// failure too: one recorder per meeting cannot send an event twice.
pub struct StoreLog {
    store: SharedStore,
}

impl StoreLog {
    pub fn new(store: SharedStore) -> Self {
        Self { store }
    }
}

impl EventLog for StoreLog {
    fn append(&mut self, env: &Envelope) -> Result<(), LogFailure> {
        let Some(store) = &self.store else {
            return Err(LogFailure {
                code: "no_database",
            });
        };
        let store = store.lock().unwrap_or_else(PoisonError::into_inner);
        match store.journal().append(env) {
            Ok(AppendOutcome::Inserted) => Ok(()),
            Ok(AppendOutcome::Duplicate) => Err(LogFailure { code: "duplicate" }),
            Err(JournalError::SequenceConflict { .. }) => Err(LogFailure { code: "conflict" }),
            Err(_) => Err(LogFailure { code: "append" }),
        }
    }
}

/// Chain facts about a line that the journal does not hold.
#[derive(Clone, Copy, Default)]
struct Delays {
    source_ms: u64,
    target_ms: Option<u64>,
}

struct State {
    recorder: CaptionRecorder,
    batcher: CaptionCoalescer,
    delays: HashMap<String, Delays>,
    /// The last start time given to a line: lines keep the order they arrived in.
    last_start_ms: u64,
    refused: usize,
    closed: bool,
}

pub struct CaptionFeed {
    state: Mutex<State>,
    wake: Condvar,
    clock: Arc<dyn Clock>,
}

impl CaptionFeed {
    pub fn new(meeting_id: &str, log: Box<dyn EventLog>, clock: Arc<dyn Clock>) -> Self {
        Self {
            state: Mutex::new(State {
                recorder: CaptionRecorder::new(meeting_id, log),
                batcher: CaptionCoalescer::new(CAPTION_WINDOW_MS),
                delays: HashMap::new(),
                last_start_ms: 0,
                refused: 0,
                closed: false,
            }),
            wake: Condvar::new(),
            clock,
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A recognized line.
    pub fn caption(&self, caption: &Caption, events: &dyn SessionSink) {
        let mut state = self.lock();
        let line_id = line_name(caption.line_id);
        let start_ms = self.start_ms(&mut state);
        state.delays.insert(
            line_id.clone(),
            Delays {
                source_ms: caption.delay_ms,
                target_ms: None,
            },
        );
        let recorded = state.recorder.record_line(
            &now_iso(),
            LineFact {
                line_id,
                source_id: OUTGOING.to_string(),
                language: Language::Vi,
                start_ms,
                end_ms: start_ms,
                revision: LINE_REVISION,
                status: SegmentStatus::Final,
                text: caption.text.clone(),
            },
        );
        self.after(&mut state, recorded, events);
    }

    /// How the translation of a line ended.
    pub fn translation(&self, translation: &Translation, events: &dyn SessionSink) {
        let mut state = self.lock();
        let line_id = line_name(translation.line_id);
        let (outcome, text, target_ms) = match &translation.outcome {
            ChainOutcome::Done { text, delay_ms } => {
                (TranslationOutcome::Done, text.as_str(), Some(*delay_ms))
            }
            ChainOutcome::Empty => (TranslationOutcome::Empty, "", None),
            ChainOutcome::Failed => (TranslationOutcome::Failed, "", None),
        };
        state.delays.insert(
            line_id.clone(),
            Delays {
                source_ms: translation.source_delay_ms,
                target_ms,
            },
        );
        let recorded =
            state
                .recorder
                .record_translation(&now_iso(), &line_id, LINE_REVISION, outcome, text);
        self.after(&mut state, recorded, events);
    }

    /// Send every queued caption now. Called before any other event goes out,
    /// and when the meeting stops.
    pub fn flush(&self, events: &dyn SessionSink) {
        let batch = self.lock().batcher.flush();
        send(events, batch);
    }

    /// Send the batch whose window has ended.
    pub fn flush_due(&self, events: &dyn SessionSink) {
        let mut state = self.lock();
        if let Some(batch) = state.batcher.poll(self.clock.now_ms()) {
            send(events, batch);
        }
    }

    /// Block until a window has ended. `false` once the feed is closed.
    pub fn wait_due(&self) -> bool {
        let mut state = self.lock();
        loop {
            if state.closed {
                return false;
            }
            state = match state.batcher.next_deadline_ms() {
                None => self
                    .wake
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner),
                Some(deadline) => {
                    let now = self.clock.now_ms();
                    if now >= deadline {
                        return true;
                    }
                    self.wake
                        .wait_timeout(state, Duration::from_millis(deadline - now))
                        .unwrap_or_else(PoisonError::into_inner)
                        .0
                }
            };
        }
    }

    /// The meeting ended. Wakes the flusher so that it can leave.
    pub fn close(&self) {
        self.lock().closed = true;
        self.wake.notify_all();
    }

    /// How many facts the coordinator refused. Their log lines hold codes only.
    pub fn refused(&self) -> usize {
        self.lock().refused
    }

    fn start_ms(&self, state: &mut State) -> u64 {
        let start = self.clock.now_ms().max(state.last_start_ms + 1);
        state.last_start_ms = start;
        start
    }

    /// Queue the screen event of an applied fact, and handle a refusal or a
    /// failed append. A refusal sends nothing.
    fn after(&self, state: &mut State, recorded: Recorded, events: &dyn SessionSink) {
        if let Some(refusal) = recorded.refusal {
            state.refused += 1;
            eprintln!("{}", refusal_line(refusal));
            return;
        }
        if let Some(line) = recorded.caption {
            let delays = state
                .delays
                .get(&line.segment_id)
                .copied()
                .unwrap_or_default();
            let event = wire(&line, delays);
            if let Some(released) = state.batcher.push(event, self.clock.now_ms()) {
                send(events, released);
            }
            self.wake.notify_all();
        }
        if let Some(code) = recorded.journal_failed_now {
            eprintln!("journal off: {code}");
            // Queued captions go before the warning.
            send(events, state.batcher.flush());
            events.emit_banner(BannerEvent {
                kind: BannerKind::Warning,
                message: JOURNAL_WARNING.to_string(),
            });
        }
    }
}

/// Sends every event except a caption after the captions that wait in the feed,
/// so that a voice, latency, banner or status event never overtakes a caption.
pub(super) struct Ordered<'a> {
    feed: &'a CaptionFeed,
    events: &'a dyn SessionSink,
}

impl<'a> Ordered<'a> {
    pub(super) fn new(feed: &'a CaptionFeed, events: &'a dyn SessionSink) -> Self {
        Self { feed, events }
    }
}

impl StatusSink for Ordered<'_> {
    fn emit_status(&self, state: RunState) {
        self.feed.flush(self.events);
        self.events.emit_status(state);
    }
}

impl SessionSink for Ordered<'_> {
    fn emit_caption(&self, event: CaptionEvent) {
        self.events.emit_caption(event);
    }

    fn emit_latency(&self, event: LatencyEvent) {
        self.feed.flush(self.events);
        self.events.emit_latency(event);
    }

    fn emit_banner(&self, event: BannerEvent) {
        self.feed.flush(self.events);
        self.events.emit_banner(event);
    }

    fn emit_voice(&self, event: VoiceEvent) {
        self.feed.flush(self.events);
        self.events.emit_voice(event);
    }
}

fn send(events: &dyn SessionSink, batch: Vec<CaptionEvent>) {
    for event in batch {
        events.emit_caption(event);
    }
}

/// The log line of a refused fact: the reason, never the text.
pub(super) fn refusal_line(refusal: Refusal) -> String {
    match refusal {
        Refusal::Duplicate => "caption refused: duplicate".to_string(),
        Refusal::Rejected(code) => format!("caption refused: {code}"),
    }
}

/// The screen event of a line, from the caption that the coordinator holds.
fn wire(line: &Line, delays: Delays) -> CaptionEvent {
    let (target, target_status, target_delay_ms) =
        match (line.translation_status, &line.target_text) {
            (Some(TranslationStatus::Failed), _) => (String::new(), TargetStatus::Failed, None),
            (Some(TranslationStatus::Final), Some(text)) if text.is_empty() => {
                (String::new(), TargetStatus::None, None)
            }
            (Some(TranslationStatus::Final), Some(text)) => (
                text.clone(),
                TargetStatus::Done,
                delays.target_ms.map(wire_ms),
            ),
            _ => (String::new(), TargetStatus::Pending, None),
        };
    CaptionEvent {
        line_id: line.segment_id.clone(),
        direction: if line.source_id == OUTGOING {
            Direction::Out
        } else {
            Direction::In
        },
        is_final: line.source_status == SegmentStatus::Final,
        source: line.source_text.clone(),
        target,
        target_status,
        target_delay_ms,
        delay_ms: wire_ms(delays.source_ms),
    }
}

/// The wall clock as the journal writes it: `2026-12-02T09:30:00.123Z`.
fn now_iso() -> String {
    utc(crate::clock::now_ms())
}

fn utc(ms: u64) -> String {
    let (secs, millis) = (ms / 1000, ms % 1000);
    let days = i64::try_from(secs / 86_400).unwrap_or(0);
    let rest = secs % 86_400;
    // Days since 1970-01-01 to a calendar date (civil-from-days).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        rest / 3_600,
        rest % 3_600 / 60,
        rest % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::{LatencyEvent, RunState, VoiceEvent, VoiceStatus};
    use crate::session::testing::{memory_store, Events, Journal, ManualClock, Sent};
    use engine_host::live_chain::{Caption, Translation, TranslationOutcome};

    fn feed_on(clock: &Arc<ManualClock>) -> CaptionFeed {
        CaptionFeed::new(
            "m1",
            Box::new(StoreLog::new(Some(memory_store()))),
            Arc::clone(clock) as Arc<dyn Clock>,
        )
    }

    fn said(feed: &CaptionFeed, events: &Events, line: u64) {
        feed.caption(
            &Caption {
                line_id: line,
                text: format!("text {line}"),
                delay_ms: 5,
            },
            events,
        );
    }

    fn translated(feed: &CaptionFeed, events: &Events, line: u64) {
        feed.translation(
            &Translation {
                line_id: line,
                source_text: format!("text {line}"),
                source_delay_ms: 5,
                outcome: TranslationOutcome::Done {
                    text: format!("en {line}"),
                    delay_ms: 7,
                },
            },
            events,
        );
    }

    fn lines_of(events: &Events) -> Vec<(String, TargetStatus)> {
        events
            .captions()
            .into_iter()
            .map(|c| (c.line_id, c.target_status))
            .collect()
    }

    #[test]
    fn feed_sends_one_batch_per_window_with_one_event_per_line() {
        let clock = Arc::new(ManualClock::default());
        let feed = feed_on(&clock);
        let events = Events::new(Journal::default());
        said(&feed, &events, 1);
        translated(&feed, &events, 1);
        clock.set(10);
        said(&feed, &events, 2);
        translated(&feed, &events, 2);
        clock.set(20);
        said(&feed, &events, 3);
        clock.set(49);
        feed.flush_due(&events);
        assert!(
            lines_of(&events).is_empty(),
            "nothing before the window ends"
        );

        clock.set(50);
        feed.flush_due(&events);
        let done = TargetStatus::Done;
        assert_eq!(
            lines_of(&events),
            [
                ("line-1".to_string(), done),
                ("line-2".to_string(), done),
                ("line-3".to_string(), TargetStatus::Pending)
            ]
        );
        clock.set(500);
        feed.flush_due(&events);
        assert_eq!(events.captions().len(), 3, "no second batch");
    }

    #[test]
    fn a_final_source_line_still_takes_its_translation_in_the_same_window() {
        let clock = Arc::new(ManualClock::default());
        let feed = feed_on(&clock);
        let events = Events::new(Journal::default());
        said(&feed, &events, 1);
        translated(&feed, &events, 1);
        clock.set(50);
        feed.flush_due(&events);
        let sent = events.captions();
        assert_eq!(sent.len(), 1);
        assert!(sent[0].is_final);
        assert_eq!(sent[0].target, "en 1");
        assert_eq!(sent[0].target_status, TargetStatus::Done);
        assert_eq!(sent[0].target_delay_ms, Some(7));
        assert_eq!(sent[0].delay_ms, 5);
    }

    #[test]
    fn feed_event_at_49_ms_joins_and_event_at_50_ms_starts_the_next_batch() {
        let clock = Arc::new(ManualClock::default());
        let feed = feed_on(&clock);
        let events = Events::new(Journal::default());
        said(&feed, &events, 1);
        clock.set(49);
        said(&feed, &events, 2);
        assert!(
            events.captions().is_empty(),
            "the event at 49 ms joined the open batch"
        );

        clock.set(50);
        said(&feed, &events, 3);
        let first: Vec<String> = lines_of(&events).into_iter().map(|l| l.0).collect();
        assert_eq!(
            first,
            ["line-1", "line-2"],
            "the event at 50 ms closed the batch"
        );
        clock.set(99);
        feed.flush_due(&events);
        assert_eq!(events.captions().len(), 2);
        clock.set(100);
        feed.flush_due(&events);
        let all: Vec<String> = lines_of(&events).into_iter().map(|l| l.0).collect();
        assert_eq!(all, ["line-1", "line-2", "line-3"]);
    }

    #[test]
    fn queued_captions_go_before_a_voice_latency_banner_or_status_event() {
        let latency = LatencyEvent {
            p50_ms: 1,
            p95_ms: 2,
            target: None,
            voice: None,
        };
        let voice = VoiceEvent {
            line_id: "line-1".to_string(),
            status: VoiceStatus::Pending,
            delay_ms: None,
        };
        let banner = BannerEvent {
            kind: BannerKind::Info,
            message: "x".to_string(),
        };
        type Send = Box<dyn Fn(&Ordered<'_>)>;
        let sends: Vec<(&str, Send)> = vec![
            ("voice", Box::new(move |o| o.emit_voice(voice.clone()))),
            (
                "latency",
                Box::new(move |o| o.emit_latency(latency.clone())),
            ),
            ("banner", Box::new(move |o| o.emit_banner(banner.clone()))),
            ("status", Box::new(|o| o.emit_status(RunState::Idle))),
        ];
        for (name, send) in sends {
            let clock = Arc::new(ManualClock::default());
            let feed = feed_on(&clock);
            let events = Events::new(Journal::default());
            said(&feed, &events, 1);
            send(&Ordered::new(&feed, &events));
            let order: Vec<bool> = events
                .all()
                .iter()
                .map(|e| matches!(e, Sent::Caption(_)))
                .collect();
            assert_eq!(order, [true, false], "{name} came first");
        }
    }

    #[test]
    fn the_warning_goes_out_after_the_queued_captions() {
        let clock = Arc::new(ManualClock::default());
        let feed = CaptionFeed::new(
            "m1",
            Box::new(StoreLog::new(None)),
            Arc::clone(&clock) as Arc<dyn Clock>,
        );
        let events = Events::new(Journal::default());
        said(&feed, &events, 1);
        let order: Vec<bool> = events
            .all()
            .iter()
            .map(|e| matches!(e, Sent::Caption(_)))
            .collect();
        assert_eq!(order, [true, false]);
        assert_eq!(events.banners()[0].message, JOURNAL_WARNING);
    }

    #[test]
    fn the_journal_timestamp_has_the_protocol_shape() {
        assert_eq!(utc(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(utc(1_700_000_000_123), "2023-11-14T22:13:20.123Z");
        assert_eq!(utc(1_709_164_800_000), "2024-02-29T00:00:00.000Z");
    }

    #[test]
    fn a_refusal_line_holds_a_code_and_no_text() {
        assert_eq!(
            refusal_line(Refusal::Rejected("segment_final")),
            "caption refused: segment_final"
        );
        assert_eq!(
            refusal_line(Refusal::Duplicate),
            "caption refused: duplicate"
        );
    }
}
