//! The third session thread translates queued captions in sentence order.
//!
//! It opens no connection, writes no file and logs no sentence text. A translator
//! panic poisons only its engine lock; the captions and session keep running.

use crate::error::EngineError;
use crate::live_chain::{
    lock, read, ChainEnd, Clock, Engines, Shared, Translation, TranslationOutcome,
};
use crate::live_voice::VoiceJob;
use meeting_core::protocol::Language;
use std::panic::{self, AssertUnwindSafe};
use std::sync::Arc;

/// One translation call and one retry are allowed for each line.
const TRANSLATION_ATTEMPTS: u32 = 2;

pub(super) struct TranslationJob {
    pub(super) line_id: u64,
    pub(super) source_text: String,
    pub(super) source_delay_ms: u64,
    pub(super) ended_ms: u64,
}

enum CallError {
    Engine,
    Poisoned,
    Closed,
}

struct Answer {
    outcome: TranslationOutcome,
    stopped_now: bool,
}

fn translate_once(shared: &Shared, engines: &Engines, text: &str) -> Result<String, CallError> {
    let mut registry = engines.translator.lock().map_err(|_| CallError::Poisoned)?;
    if shared.is_closed() {
        return Err(CallError::Closed);
    }
    let translator = {
        let policy = read(&engines.policy);
        registry.get_translator(&policy)
    }
    .map_err(|_| CallError::Engine)?;
    translator
        .translate(text, Language::Vi, Language::En)
        .map_err(|_: EngineError| CallError::Engine)
}

fn translate_job(
    job: &TranslationJob,
    shared: &Shared,
    engines: &Engines,
    clock: &dyn Clock,
    stopped: &mut bool,
) -> Option<Answer> {
    if *stopped {
        return Some(Answer {
            outcome: TranslationOutcome::Failed,
            stopped_now: false,
        });
    }
    for _ in 0..TRANSLATION_ATTEMPTS {
        let call = panic::catch_unwind(AssertUnwindSafe(|| {
            translate_once(shared, engines, &job.source_text)
        }));
        match call {
            Ok(Ok(text)) if text.trim().is_empty() => {
                return Some(Answer {
                    outcome: TranslationOutcome::Empty,
                    stopped_now: false,
                })
            }
            Ok(Ok(text)) => {
                return Some(Answer {
                    outcome: TranslationOutcome::Done {
                        text,
                        delay_ms: clock.now_ms().saturating_sub(job.ended_ms),
                    },
                    stopped_now: false,
                });
            }
            Ok(Err(CallError::Closed)) => return None,
            Ok(Err(CallError::Poisoned)) | Err(_) => {
                *stopped = true;
                return Some(Answer {
                    outcome: TranslationOutcome::Failed,
                    stopped_now: true,
                });
            }
            Ok(Err(CallError::Engine)) => {}
        }
    }
    Some(Answer {
        outcome: TranslationOutcome::Failed,
        stopped_now: false,
    })
}

fn send_outcome(shared: &Shared, job: TranslationJob, answer: Answer) {
    let spoken = match &answer.outcome {
        TranslationOutcome::Done { text, .. } => Some(VoiceJob {
            line_id: job.line_id,
            text: text.clone(),
            ended_ms: job.ended_ms,
        }),
        _ => None,
    };
    let sent = shared.send(|sink| {
        if answer.stopped_now {
            sink.translation_stopped();
        }
        let done_delay = match &answer.outcome {
            TranslationOutcome::Done { delay_ms, .. } => Some(*delay_ms),
            _ => None,
        };
        sink.translation(Translation {
            line_id: job.line_id,
            source_text: job.source_text,
            source_delay_ms: job.source_delay_ms,
            outcome: answer.outcome,
        });
        if let Some(delay_ms) = done_delay {
            sink.latency(lock(&shared.latency).add_target(delay_ms));
        }
    });
    // Queued after the send: no voice result comes before its English line.
    if let (true, Some(spoken)) = (sent, spoken) {
        shared.voices.push(spoken, &shared.closed);
    }
}

pub(super) fn run(
    shared: Arc<Shared>,
    engines: Arc<Engines>,
    clock: Arc<dyn Clock>,
) -> Result<(), ChainEnd> {
    let mut stopped = false;
    while let Some(job) = shared.translations.next(&shared.closed) {
        if let Some(answer) = translate_job(&job, &shared, &engines, clock.as_ref(), &mut stopped) {
            send_outcome(&shared, job, answer);
        } else {
            return Ok(());
        }
    }
    Ok(())
}
