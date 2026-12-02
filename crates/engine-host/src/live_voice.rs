//! The fourth session thread makes the voice of each translated line, in order.
//!
//! It opens no connection, writes no file and logs no sentence text. A voice
//! panic poisons only its engine lock; captions and translation keep running.

use crate::error::EngineError;
use crate::live_chain::{read, ChainEnd, Engines, Shared};
use meeting_core::protocol::Language;
use std::panic::{self, AssertUnwindSafe};

/// One voice call and one retry are allowed for each sentence.
const VOICE_ATTEMPTS: u32 = 2;

pub(super) struct VoiceJob {
    pub(super) line_id: u64,
    /// The English text of the line.
    pub(super) text: String,
    pub(super) ended_ms: u64,
}

/// A call that gave no result.
enum CallError {
    Engine,
    /// The session is closed or its voice is off.
    NotWanted,
    /// An earlier call panicked: the engine is not used again.
    Poisoned,
}

/// What the sink learns about one line.
enum Answer {
    Speech(Vec<f32>),
    Failed,
    /// The engine stopped working at this line.
    Stopped,
}

fn synthesize_once(shared: &Shared, engines: &Engines, text: &str) -> Result<Vec<f32>, CallError> {
    // A session that starts after a stop waits here for the old call.
    let mut registry = engines
        .synthesizer
        .lock()
        .map_err(|_| CallError::Poisoned)?;
    if shared.is_closed() || shared.is_voice_off() {
        return Err(CallError::NotWanted);
    }
    // The policy lock is free again before the engine runs.
    let synthesizer = {
        let policy = read(&engines.policy);
        registry.get_synthesizer(&policy)
    }
    .map_err(|_| CallError::Engine)?;
    synthesizer
        .synthesize(text, Language::En)
        .map_err(|_: EngineError| CallError::Engine)
}

/// The sound of one sentence, with the retry of FR-66. A call that gives no
/// sound counts as failed. A panic gets no retry.
fn make_voice(shared: &Shared, engines: &Engines, text: &str, stopped: &mut bool) -> Answer {
    if *stopped {
        return Answer::Failed;
    }
    for _ in 0..VOICE_ATTEMPTS {
        let call = panic::catch_unwind(AssertUnwindSafe(|| synthesize_once(shared, engines, text)));
        match call {
            Ok(Ok(samples)) if !samples.is_empty() => return Answer::Speech(samples),
            Ok(Ok(_)) | Ok(Err(CallError::Engine)) => {}
            Ok(Err(CallError::NotWanted)) => break,
            Ok(Err(CallError::Poisoned)) | Err(_) => {
                *stopped = true;
                return Answer::Stopped;
            }
        }
    }
    Answer::Failed
}

pub(super) fn run(shared: &Shared, engines: &Engines) -> Result<(), ChainEnd> {
    let mut stopped = false;
    while let Some(job) = shared.voices.next(&shared.closed) {
        let answer = make_voice(shared, engines, &job.text, &mut stopped);
        shared.send(|sink| match answer {
            // Sound that arrives after the voice went off is dropped.
            Answer::Speech(samples) if !shared.is_voice_off() => {
                sink.speech(job.line_id, job.ended_ms, samples);
            }
            Answer::Speech(_) | Answer::Failed => sink.speech_failed(job.line_id),
            Answer::Stopped => {
                sink.voice_stopped();
                sink.speech_failed(job.line_id);
            }
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::error::EngineError;
    use crate::live_chain::tests::{
        recognize, translation_events, until, utterance, workers_done, Feed, Recorder, Reply, Rig,
        Sent, TranslationReply, VoiceReply, WAIT,
    };
    use crate::live_chain::{
        ChainEnd, Engines, Latency, LiveChain, Percentiles, TranslationOutcome,
    };
    use crate::mock::Mock;
    use crate::registry::EngineRole;
    use crate::speech_events::FRAME_SAMPLES;
    use crate::traits::Recognition;
    use crate::utterance::CUT_SPAN_SAMPLES;
    use meeting_core::policy::PrivacyPolicy;
    use meeting_core::protocol::Language;
    use std::sync::atomic::Ordering;
    use std::sync::mpsc::channel;
    use std::sync::{Arc, RwLock};
    use std::thread;

    /// The line number of the translation of `source`.
    fn line_of(sink: &Recorder, source: &str) -> Option<u64> {
        translation_events(sink)
            .iter()
            .find(|translation| translation.source_text == source)
            .map(|translation| translation.line_id)
    }

    /// Recognize one utterance, translate it and wait for the English line.
    fn translated_line(
        rig: &Rig,
        feed: &Feed,
        sink: &Recorder,
        level: f32,
        source: &'static str,
        english: &'static str,
    ) -> u64 {
        recognize(rig, feed, level, source);
        assert_eq!(rig.next_translation(), format!("Vi->En:{source}"));
        rig.answer_translation(TranslationReply::Ok(english));
        until("the English line", || line_of(sink, source).is_some());
        line_of(sink, source).unwrap()
    }

    fn voice_events(sink: &Recorder) -> Vec<Sent> {
        sink.all()
            .into_iter()
            .filter(|sent| {
                matches!(
                    sent,
                    Sent::Speech { .. } | Sent::SpeechFailed(_) | Sent::VoiceStopped
                )
            })
            .collect()
    }

    fn wait_voice_events(sink: &Recorder, count: usize) -> Vec<Sent> {
        until("the voice results", || voice_events(sink).len() >= count);
        voice_events(sink)
    }

    fn speech(line_id: u64, samples: &[f32]) -> Sent {
        Sent::Speech {
            line_id,
            ended_ms: 0,
            samples: samples.to_vec(),
        }
    }

    /// Take the next call, which is for `english`, and answer it.
    fn answer_voice_for(rig: &Rig, english: &str, reply: VoiceReply) {
        assert_eq!(rig.next_voice_call(), format!("En:{english}"));
        rig.answer_voice(reply);
    }

    fn calls(rig: &Rig) -> usize {
        rig.voice_count.load(Ordering::SeqCst)
    }

    /// Stop the session on another thread and require that it returns.
    fn stop_returns(chain: &Arc<LiveChain>) {
        let (done, stopped) = channel();
        let stopper = Arc::clone(chain);
        thread::spawn(move || {
            stopper.stop();
            let _ = done.send(());
        });
        stopped
            .recv_timeout(WAIT)
            .expect("stop waits for the voice");
    }

    #[test]
    fn translated_lines_are_synthesized_in_order() {
        let rig = Rig::new();
        let (chain, feed, sink) = rig.session();
        let mut lines = Vec::new();
        for (level, source, english, ended_ms) in [
            (1.0, "một", "one", 1_000),
            (2.0, "hai", "two", 2_000),
            (3.0, "ba", "three", 3_000),
        ] {
            rig.clock.set(ended_ms);
            lines.push(translated_line(&rig, &feed, &sink, level, source, english));
        }
        rig.clock.set(9_000);
        for (count, (english, sample)) in [("one", 0.1), ("two", 0.2), ("three", 0.3)]
            .into_iter()
            .enumerate()
        {
            answer_voice_for(&rig, english, VoiceReply::Ok(vec![sample, -sample]));
            // Nothing else happens: the sound goes out by itself.
            wait_voice_events(&sink, count + 1);
        }
        let expected: Vec<Sent> = [(1_000, 0.1), (2_000, 0.2), (3_000, 0.3)]
            .into_iter()
            .zip(&lines)
            .map(|((ended_ms, sample), &line_id)| Sent::Speech {
                line_id,
                ended_ms,
                samples: vec![sample, -sample],
            })
            .collect();
        assert_eq!(voice_events(&sink), expected);
        assert_eq!(calls(&rig), 3, "one call for each line");
        let events = sink.all();
        for line in lines {
            let text = events
                .iter()
                .position(|e| matches!(e, Sent::Translation(t) if t.line_id == line));
            let sound = events
                .iter()
                .position(|e| matches!(e, Sent::Speech { line_id, .. } if *line_id == line));
            assert!(text < sound, "the English line comes before its voice");
        }
        chain.stop();
        until("the waiting workers return", || workers_done(&chain));
    }

    #[test]
    fn no_voice_call_without_english() {
        let rig = Rig::new();
        let (chain, feed, sink) = rig.session();
        recognize(&rig, &feed, 1.0, "failed");
        for _ in 0..2 {
            assert_eq!(rig.next_translation(), "Vi->En:failed");
            rig.answer_translation(TranslationReply::Err);
        }
        translated_line(&rig, &feed, &sink, 2.0, "empty", "  ");
        recognize(&rig, &feed, 3.0, "third");
        assert_eq!(rig.next_translation(), "Vi->En:third");
        // The third line is still translating.
        assert!(rig.no_voice_call());
        assert_eq!(voice_events(&sink), []);
        rig.answer_translation(TranslationReply::Ok("three"));
        // The first call of the session belongs to the first English line.
        answer_voice_for(&rig, "three", VoiceReply::Ok(vec![0.3]));
        wait_voice_events(&sink, 1);
        chain.stop();
        assert_eq!(
            translation_events(&sink)
                .iter()
                .map(|t| matches!(t.outcome, TranslationOutcome::Done { .. }))
                .collect::<Vec<_>>(),
            [false, false, true]
        );
        let line = line_of(&sink, "third").unwrap();
        assert_eq!(voice_events(&sink), [speech(line, &[0.3])]);
        assert_eq!(calls(&rig), 1);
    }

    #[test]
    fn a_failed_voice_call_is_retried_once() {
        let rig = Rig::new();
        let (chain, feed, sink) = rig.session();
        let first = translated_line(&rig, &feed, &sink, 1.0, "một", "one");
        answer_voice_for(&rig, "one", VoiceReply::Err);
        answer_voice_for(&rig, "one", VoiceReply::Ok(vec![0.1]));
        wait_voice_events(&sink, 1);
        let second = translated_line(&rig, &feed, &sink, 2.0, "hai", "two");
        answer_voice_for(&rig, "two", VoiceReply::Err);
        answer_voice_for(&rig, "two", VoiceReply::Err);
        wait_voice_events(&sink, 2);
        // No third call: the next one belongs to the next line.
        let third = translated_line(&rig, &feed, &sink, 3.0, "ba", "three");
        answer_voice_for(&rig, "three", VoiceReply::Ok(vec![0.3]));
        assert_eq!(
            wait_voice_events(&sink, 3),
            [
                speech(first, &[0.1]),
                Sent::SpeechFailed(second),
                speech(third, &[0.3])
            ]
        );
        assert_eq!(calls(&rig), 5);
        chain.stop();
    }

    #[test]
    fn empty_sound_counts_as_failed() {
        let rig = Rig::new();
        let (chain, feed, sink) = rig.session();
        let first = translated_line(&rig, &feed, &sink, 1.0, "một", "one");
        answer_voice_for(&rig, "one", VoiceReply::Ok(Vec::new()));
        answer_voice_for(&rig, "one", VoiceReply::Ok(Vec::new()));
        wait_voice_events(&sink, 1);
        let second = translated_line(&rig, &feed, &sink, 2.0, "hai", "two");
        answer_voice_for(&rig, "two", VoiceReply::Ok(Vec::new()));
        answer_voice_for(&rig, "two", VoiceReply::Ok(vec![0.2]));
        assert_eq!(
            wait_voice_events(&sink, 2),
            [Sent::SpeechFailed(first), speech(second, &[0.2])]
        );
        assert_eq!(calls(&rig), 4);
        chain.stop();
    }

    #[test]
    fn a_failed_sentence_raises_no_banner() {
        let rig = Rig::new();
        let (chain, feed, sink) = rig.session();
        let first = translated_line(&rig, &feed, &sink, 1.0, "một", "one");
        answer_voice_for(&rig, "one", VoiceReply::Err);
        answer_voice_for(&rig, "one", VoiceReply::Err);
        wait_voice_events(&sink, 1);
        // A later line shows that everything of the first one has been sent.
        let second = translated_line(&rig, &feed, &sink, 2.0, "hai", "two");
        answer_voice_for(&rig, "two", VoiceReply::Ok(vec![0.2]));
        assert_eq!(
            wait_voice_events(&sink, 2),
            [Sent::SpeechFailed(first), speech(second, &[0.2])]
        );
        chain.stop();
        // Every call of the sink that the app turns into a banner or an end.
        assert!(!sink.all().iter().any(|sent| matches!(
            sent,
            Sent::VoiceStopped
                | Sent::TranslationStopped
                | Sent::RecognitionFailed
                | Sent::Ended(_)
        )));
        assert!(!rig.engines.is_broken());
    }

    #[test]
    fn the_next_sentence_is_spoken_after_two_failed_calls() {
        let rig = Rig::new();
        let (chain, feed, sink) = rig.session();
        let first = translated_line(&rig, &feed, &sink, 1.0, "một", "one");
        // The second line waits behind the failing one.
        let second = translated_line(&rig, &feed, &sink, 2.0, "hai", "two");
        answer_voice_for(&rig, "one", VoiceReply::Err);
        answer_voice_for(&rig, "one", VoiceReply::Err);
        answer_voice_for(&rig, "two", VoiceReply::Ok(vec![0.2]));
        assert_eq!(
            wait_voice_events(&sink, 2),
            [Sent::SpeechFailed(first), speech(second, &[0.2])]
        );
        chain.stop();
    }

    #[test]
    fn a_voice_panic_reports_stopped_once_without_a_retry() {
        let rig = Rig::new();
        let (chain, feed, sink) = rig.session();
        let first = translated_line(&rig, &feed, &sink, 1.0, "một", "one");
        answer_voice_for(&rig, "one", VoiceReply::Panic);
        assert_eq!(
            wait_voice_events(&sink, 2),
            [Sent::VoiceStopped, Sent::SpeechFailed(first)]
        );
        assert!(rig.engines.is_broken(), "the next start loads again");
        let second = translated_line(&rig, &feed, &sink, 2.0, "hai", "two");
        assert_eq!(
            wait_voice_events(&sink, 3),
            [
                Sent::VoiceStopped,
                Sent::SpeechFailed(first),
                Sent::SpeechFailed(second)
            ]
        );
        assert!(rig.no_voice_call());
        assert_eq!(calls(&rig), 1);
        chain.stop();

        // A session on the same engines reports it too, and calls nothing.
        let (next, feed, later) = rig.session();
        let third = translated_line(&rig, &feed, &later, 3.0, "ba", "three");
        assert_eq!(
            wait_voice_events(&later, 2),
            [Sent::VoiceStopped, Sent::SpeechFailed(third)]
        );
        assert_eq!(calls(&rig), 1);
        next.stop();
    }

    #[test]
    fn captions_and_translation_continue_after_a_voice_panic() {
        let rig = Rig::new();
        let (chain, feed, sink) = rig.session();
        translated_line(&rig, &feed, &sink, 1.0, "một", "one");
        answer_voice_for(&rig, "one", VoiceReply::Panic);
        wait_voice_events(&sink, 2);
        translated_line(&rig, &feed, &sink, 2.0, "hai", "two");
        translated_line(&rig, &feed, &sink, 3.0, "ba", "three");
        assert_eq!(
            sink.captions()
                .iter()
                .map(|c| c.text.as_str())
                .collect::<Vec<_>>(),
            ["một", "hai", "ba"]
        );
        assert_eq!(
            translation_events(&sink)
                .into_iter()
                .map(|t| t.outcome)
                .collect::<Vec<_>>(),
            ["one", "two", "three"].map(|text| TranslationOutcome::Done {
                text: text.into(),
                delay_ms: 0
            })
        );
        assert!(!sink.all().iter().any(|sent| matches!(
            sent,
            Sent::Ended(ChainEnd::Failed | ChainEnd::SourceLost) | Sent::TranslationStopped
        )));
        chain.stop();
    }

    #[test]
    fn lines_without_made_audio_read_not_spoken_after_a_voice_stop() {
        let rig = Rig::new();
        let (chain, feed, sink) = rig.session();
        let made = translated_line(&rig, &feed, &sink, 1.0, "một", "one");
        answer_voice_for(&rig, "one", VoiceReply::Ok(vec![0.1]));
        wait_voice_events(&sink, 1);
        let in_call = translated_line(&rig, &feed, &sink, 2.0, "hai", "two");
        assert_eq!(rig.next_voice_call(), "En:two");
        let waiting = translated_line(&rig, &feed, &sink, 3.0, "ba", "three");
        rig.answer_voice(VoiceReply::Panic);
        wait_voice_events(&sink, 4);
        let later = translated_line(&rig, &feed, &sink, 4.0, "bốn", "four");
        assert_eq!(
            wait_voice_events(&sink, 5),
            [
                speech(made, &[0.1]),
                Sent::VoiceStopped,
                Sent::SpeechFailed(in_call),
                Sent::SpeechFailed(waiting),
                Sent::SpeechFailed(later)
            ]
        );
        assert_eq!(calls(&rig), 2);
        chain.stop();
    }

    #[test]
    fn a_forced_cut_gives_the_cut_as_end_of_speech() {
        let rig = Rig::new();
        let (chain, feed, sink) = rig.session();
        let mut speech_samples = vec![0.0; 10 * FRAME_SAMPLES];
        speech_samples.extend(vec![1.0; 100 * FRAME_SAMPLES]);
        feed.push(&speech_samples);
        feed.settle(2);
        // The speech goes on past the length limit: the cut happens now.
        rig.clock.set(5_000);
        feed.push(&vec![1.0; 380 * FRAME_SAMPLES]);
        assert_eq!(rig.next_call().samples, CUT_SPAN_SAMPLES);
        rig.clock.set(5_600);
        rig.answer(Reply::Text("cut source"));
        assert_eq!(rig.next_translation(), "Vi->En:cut source");
        rig.clock.set(6_000);
        rig.answer_translation(TranslationReply::Ok("cut english"));
        assert_eq!(rig.next_voice_call(), "En:cut english");
        rig.clock.set(9_000);
        rig.answer_voice(VoiceReply::Ok(vec![0.5]));
        let sent = wait_voice_events(&sink, 1);
        assert_eq!(
            sent,
            [Sent::Speech {
                line_id: sink.captions()[0].line_id,
                ended_ms: 5_000,
                samples: vec![0.5]
            }]
        );
        chain.stop();
    }

    #[test]
    fn text_continues_while_a_voice_call_is_held() {
        let rig = Rig::new();
        let (chain, feed, sink) = rig.session();
        translated_line(&rig, &feed, &sink, 1.0, "một", "one");
        assert_eq!(rig.next_voice_call(), "En:one");
        // The reader takes the policy lock for each frame: let it finish first.
        feed.settle(2);
        assert!(
            rig.engines.policy.try_write().is_ok(),
            "privacy policy lock is held during engine call"
        );
        translated_line(&rig, &feed, &sink, 2.0, "hai", "two");
        translated_line(&rig, &feed, &sink, 3.0, "ba", "three");
        assert_eq!(sink.captions().len(), 3);
        assert_eq!(translation_events(&sink).len(), 3);
        assert_eq!(voice_events(&sink), []);
        assert!(
            rig.voice_finished.try_recv().is_err(),
            "the call was not held to the end"
        );
        chain.stop();
        rig.answer_voice(VoiceReply::Err);
    }

    #[test]
    fn held_sentences_are_spoken_in_order_after_release() {
        let rig = Rig::new();
        let (chain, feed, sink) = rig.session();
        let first = translated_line(&rig, &feed, &sink, 1.0, "một", "one");
        assert_eq!(rig.next_voice_call(), "En:one");
        let second = translated_line(&rig, &feed, &sink, 2.0, "hai", "two");
        let third = translated_line(&rig, &feed, &sink, 3.0, "ba", "three");
        assert!(rig.no_voice_call(), "one call at a time");
        rig.answer_voice(VoiceReply::Ok(vec![0.1]));
        answer_voice_for(&rig, "two", VoiceReply::Ok(vec![0.2]));
        answer_voice_for(&rig, "three", VoiceReply::Ok(vec![0.3]));
        assert_eq!(
            wait_voice_events(&sink, 3),
            [
                speech(first, &[0.1]),
                speech(second, &[0.2]),
                speech(third, &[0.3])
            ]
        );
        assert_eq!(calls(&rig), 3);
        chain.stop();
    }

    #[test]
    fn stop_does_not_wait_for_a_held_voice_call() {
        let rig = Rig::new();
        let (chain, feed, sink) = rig.session();
        let chain = Arc::new(chain);
        translated_line(&rig, &feed, &sink, 1.0, "một", "one");
        assert_eq!(rig.next_voice_call(), "En:one");
        translated_line(&rig, &feed, &sink, 2.0, "hai", "two");
        until("the latency of the second line", || sink.all().len() >= 8);
        stop_returns(&chain);
        assert!(
            rig.voice_finished.try_recv().is_err(),
            "stop returned only after the call"
        );
        let at_stop = sink.all();

        // A new session waits for the old call and gets nothing from it.
        let (next, next_feed, next_sink) = rig.session();
        let line = translated_line(&rig, &next_feed, &next_sink, 3.0, "ba", "three");
        assert!(rig.no_voice_call(), "the old call is still running");
        rig.answer_voice(VoiceReply::Ok(vec![0.9]));
        // The waiting line of the stopped session is never spoken.
        answer_voice_for(&rig, "three", VoiceReply::Ok(vec![0.3]));
        assert_eq!(wait_voice_events(&next_sink, 1), [speech(line, &[0.3])]);
        until("the old workers return", || workers_done(&chain));
        assert_eq!(sink.all(), at_stop, "nothing follows a stop");
        assert_eq!(calls(&rig), 2);
        next.stop();

        // A call that fails after the stop gets no retry.
        let (last, feed, sink) = rig.session();
        translated_line(&rig, &feed, &sink, 4.0, "bốn", "four");
        assert_eq!(rig.next_voice_call(), "En:four");
        last.stop();
        rig.answer_voice(VoiceReply::Err);
        until("the last workers return", || workers_done(&last));
        assert!(rig.no_voice_call(), "a stopped session called again");
        assert_eq!(calls(&rig), 3);
    }

    #[test]
    fn voice_off_makes_no_further_call() {
        let rig = Rig::new();
        let (chain, feed, sink) = rig.session();
        let running = translated_line(&rig, &feed, &sink, 1.0, "một", "one");
        assert_eq!(rig.next_voice_call(), "En:one");
        let waiting = translated_line(&rig, &feed, &sink, 2.0, "hai", "two");
        chain.voice_off();
        // The call that runs gives sound, which is dropped.
        rig.answer_voice(VoiceReply::Ok(vec![0.1]));
        wait_voice_events(&sink, 2);
        let later = translated_line(&rig, &feed, &sink, 3.0, "ba", "three");
        assert_eq!(
            wait_voice_events(&sink, 3),
            [
                Sent::SpeechFailed(running),
                Sent::SpeechFailed(waiting),
                Sent::SpeechFailed(later)
            ]
        );
        assert!(rig.no_voice_call());
        assert_eq!(calls(&rig), 1);
        assert!(!rig.engines.is_broken());
        chain.stop();

        // The next session speaks again; a call that fails after the voice
        // went off gets no retry.
        let (next, feed, later) = rig.session();
        let line = translated_line(&rig, &feed, &later, 4.0, "bốn", "four");
        assert_eq!(rig.next_voice_call(), "En:four");
        next.voice_off();
        rig.answer_voice(VoiceReply::Err);
        assert_eq!(wait_voice_events(&later, 1), [Sent::SpeechFailed(line)]);
        assert!(rig.no_voice_call());
        assert_eq!(calls(&rig), 2);
        next.stop();
    }

    fn latencies(sink: &Recorder) -> Vec<Latency> {
        sink.all()
            .into_iter()
            .filter_map(|sent| match sent {
                Sent::Latency(latency) => Some(latency),
                _ => None,
            })
            .collect()
    }

    fn percentiles(p50_ms: u64, p95_ms: u64) -> Percentiles {
        Percentiles { p50_ms, p95_ms }
    }

    #[test]
    fn voice_delays_give_nearest_rank_percentiles() {
        let rig = Rig::new();
        let (chain, feed, sink) = rig.session();
        translated_line(&rig, &feed, &sink, 1.0, "một", "one");
        until("both text latencies", || latencies(&sink).len() == 2);
        assert!(latencies(&sink).iter().all(|l| l.voice.is_none()));

        // 20 delays out of order: the 95th percentile is the 19th, not the last.
        for step in [
            7_u64, 20, 1, 14, 9, 3, 18, 11, 5, 16, 2, 13, 19, 8, 4, 15, 10, 6, 17, 12,
        ] {
            chain.record_voice(10 * step);
        }
        let sent = latencies(&sink);
        assert_eq!(sent.len(), 22, "one report for each delay");
        assert_eq!(
            sent[2],
            Latency {
                source: percentiles(0, 0),
                target: Some(percentiles(0, 0)),
                voice: Some(percentiles(70, 70)),
            }
        );
        assert_eq!(sent[3].voice, Some(percentiles(70, 200)));
        assert_eq!(sent[21].voice, Some(percentiles(100, 190)));
        chain.stop();
        chain.record_voice(5);
        assert_eq!(latencies(&sink).len(), 22, "nothing follows a stop");

        let (next, feed, later) = rig.session();
        feed.push(&utterance(2.0, 10));
        assert_eq!(rig.next_call().level, 2.0);
        rig.answer(Reply::Text("hai"));
        until("the first report", || !latencies(&later).is_empty());
        assert_eq!(
            latencies(&later)[0].voice,
            None,
            "a new session starts empty"
        );
        next.stop();
    }

    #[test]
    fn a_cut_sentence_stays_in_the_percentiles() {
        let rig = Rig::new();
        let (chain, feed, sink) = rig.session();
        translated_line(&rig, &feed, &sink, 1.0, "một", "one");
        answer_voice_for(&rig, "one", VoiceReply::Ok(vec![0.1]));
        wait_voice_events(&sink, 1);
        until("both text latencies", || latencies(&sink).len() == 2);
        // The sentence starts, and then the output is lost while it plays.
        chain.record_voice(3_000);
        chain.voice_off();
        translated_line(&rig, &feed, &sink, 2.0, "hai", "two");
        until("the later reports", || latencies(&sink).len() == 5);
        assert!(latencies(&sink)[2..]
            .iter()
            .all(|l| l.voice == Some(percentiles(3_000, 3_000))));
        chain.stop();
    }

    #[test]
    fn a_remote_voice_engine_is_refused() {
        let remote = Mock::new(vec![0.5_f32]).remote("far-away");
        let calls = remote.calls();
        let result = Engines::new(
            Box::new(Mock::new(true)),
            Box::new(Mock::new(Recognition {
                text: "source".into(),
                detected: Language::Vi,
            })),
            Box::new(Mock::new(String::new())),
            Box::new(remote),
            Arc::new(RwLock::new(PrivacyPolicy::local_only())),
        );
        assert!(
            matches!(
                result,
                Err(EngineError::Denied {
                    role: EngineRole::Synthesizer,
                    ..
                })
            ),
            "a remote voice engine entered the chain"
        );
        assert_eq!(calls.count(), 0);
    }
}
