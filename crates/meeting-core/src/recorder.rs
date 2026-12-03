//! Caption recorder: gives chain facts an identity, asks the coordinator to
//! apply them and appends only the applied events to the event log.
//!
//! One recorder per meeting. It is the only writer of the log. A refused event
//! takes no sequence number, so the journal runs 1..n with no gap. A failed
//! append never stops the caption: the recorder reports the first failure once
//! and does not try the log again.
//!
//! Must never: compare text to find duplicates; put text in a refusal or a
//! failure report.

use crate::coordinator::{opposite, Caption, Refused, SessionView};
use crate::protocol::{
    Envelope, EventPayload, Language, SegmentStatus, TranscriptSegment, TranslationFailure,
    TranslationSegment, TranslationStatus,
};

/// Provider id of a translation made on this Mac.
const LOCAL_PROVIDER: &str = "local";

/// Why the event log did not take an event. A code, never text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogFailure {
    pub code: &'static str,
}

/// Where applied events go. The shell provides the journal writer.
pub trait EventLog: Send {
    fn append(&mut self, env: &Envelope) -> Result<(), LogFailure>;
}

/// Why an event was not applied. A code, never text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    Duplicate,
    Rejected(&'static str),
}

/// What the recorder did with one fact.
#[derive(Debug, Clone, PartialEq)]
pub struct Recorded {
    /// The caption of the touched line after the event; the screen event comes from it.
    pub caption: Option<Caption>,
    /// Set when the coordinator did not apply the event. Nothing was journaled.
    pub refusal: Option<Refusal>,
    /// The code of the first failed append of this meeting, on that fact only.
    pub journal_failed_now: Option<&'static str>,
}

/// A recognized line from the chain.
#[derive(Debug, Clone)]
pub struct LineFact {
    pub line_id: String,
    pub source_id: String,
    pub language: Language,
    pub start_ms: u64,
    pub end_ms: u64,
    pub revision: u32,
    pub status: SegmentStatus,
    pub text: String,
}

/// How the chain's translation of a line ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranslationOutcome {
    Done,
    Empty,
    Failed,
}

pub struct CaptionRecorder {
    meeting_id: String,
    view: SessionView,
    log: Box<dyn EventLog>,
    journal_off: bool,
    last_sequence: u64,
}

impl CaptionRecorder {
    pub fn new(meeting_id: &str, log: Box<dyn EventLog>) -> Self {
        Self {
            meeting_id: meeting_id.to_string(),
            view: SessionView::new(meeting_id),
            log,
            journal_off: false,
            last_sequence: 0,
        }
    }

    /// Record a recognized line. Its segment id is the chain line id.
    pub fn record_line(&mut self, occurred_at: &str, fact: LineFact) -> Recorded {
        let payload = EventPayload::TranscriptSegmentUpdated(TranscriptSegment {
            segment_id: fact.line_id,
            source_id: fact.source_id,
            revision: fact.revision,
            start_ms: fact.start_ms,
            end_ms: fact.end_ms,
            status: fact.status,
            language: fact.language,
            text: fact.text,
        });
        self.record_payload(occurred_at, None, payload)
    }

    /// Record how the translation of a line ended. `source_revision` is the
    /// revision of the text that was translated; the coordinator refuses an
    /// older one and an unknown line.
    pub fn record_translation(
        &mut self,
        occurred_at: &str,
        line_id: &str,
        source_revision: u32,
        outcome: TranslationOutcome,
        text: &str,
    ) -> Recorded {
        let source_language = self
            .view
            .caption(line_id)
            .map_or(Language::Vi, |c| c.source_language);
        let translation_id = format!("tr-{line_id}");
        let payload = match outcome {
            TranslationOutcome::Failed => {
                EventPayload::TranslationSegmentFailed(TranslationFailure {
                    translation_id,
                    source_segment_id: line_id.to_string(),
                    source_revision,
                    provider_id: LOCAL_PROVIDER.to_string(),
                    reason: "failed".to_string(),
                })
            }
            TranslationOutcome::Done | TranslationOutcome::Empty => {
                let text = match outcome {
                    TranslationOutcome::Done => text.to_string(),
                    _ => String::new(),
                };
                EventPayload::TranslationSegmentUpdated(TranslationSegment {
                    translation_id,
                    source_segment_id: line_id.to_string(),
                    source_revision,
                    target_language: opposite(source_language),
                    text,
                    status: TranslationStatus::Final,
                    provider_id: LOCAL_PROVIDER.to_string(),
                    revision: 1,
                })
            }
        };
        self.record_payload(occurred_at, None, payload)
    }

    /// Record any caption event. `event_id` is the caller's id when the fact
    /// can arrive twice; without it the id is `<meeting id>-<sequence>`.
    pub fn record_payload(
        &mut self,
        occurred_at: &str,
        event_id: Option<&str>,
        payload: EventPayload,
    ) -> Recorded {
        let sequence = self.last_sequence + 1;
        let line_id = line_of(&payload).map(str::to_string);
        let event_id =
            event_id.map_or_else(|| format!("{}-{sequence}", self.meeting_id), str::to_string);
        let Ok(env) = Envelope::new(event_id, &self.meeting_id, sequence, occurred_at, &payload)
        else {
            return refused(Refusal::Rejected("invalid_event"));
        };
        if let Err(why) = self.view.apply_event(&env) {
            return refused(match why {
                Refused::Duplicate => Refusal::Duplicate,
                other => Refusal::Rejected(other.code()),
            });
        }
        self.last_sequence = sequence;
        let journal_failed_now = self.append(&env);
        Recorded {
            caption: line_id.and_then(|id| self.view.caption(&id)),
            refusal: None,
            journal_failed_now,
        }
    }

    fn append(&mut self, env: &Envelope) -> Option<&'static str> {
        if self.journal_off {
            return None;
        }
        match self.log.append(env) {
            Ok(()) => None,
            Err(failure) => {
                self.journal_off = true;
                Some(failure.code)
            }
        }
    }

    /// The captions of the live view, in start order.
    pub fn captions(&self) -> Vec<Caption> {
        self.view.captions()
    }

    /// The sequence of the last applied event; 0 before the first.
    pub fn last_sequence(&self) -> u64 {
        self.last_sequence
    }
}

fn refused(refusal: Refusal) -> Recorded {
    Recorded {
        caption: None,
        refusal: Some(refusal),
        journal_failed_now: None,
    }
}

/// The line that a caption event touches.
fn line_of(payload: &EventPayload) -> Option<&str> {
    match payload {
        EventPayload::TranscriptSegmentUpdated(seg) => Some(&seg.segment_id),
        EventPayload::TranslationSegmentUpdated(tr) => Some(&tr.source_segment_id),
        EventPayload::TranslationSegmentFailed(f) => Some(&f.source_segment_id),
        _ => None,
    }
}
