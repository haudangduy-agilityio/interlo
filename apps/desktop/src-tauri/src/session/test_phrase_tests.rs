//! The criteria of the test phrase (TASK-289, AC-6 to AC-15).

use std::fs;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use audio_io::{DeviceInfo, DeviceKind, HeadphoneOpenError, Transport};
use engine_host::live_chain::Clock;
use playback::PlayerEvent;

use crate::events::RunState;
use crate::ipc::{ErrorCode, IpcError, IpcResult, TestPhrase};
use crate::session::test_phrase::{failure_code, END_MARGIN, PHRASE};
use crate::session::testing::{
    until, working_devices, Headphones, Load, ManualClock, ReleaseOnDrop, Rig, VoiceScript,
    SENTENCE_SAMPLES,
};

const FILE_FAILED: &str = "A model file failed its check.";
const VOICE_FAILED: &str = "The English voice could not be loaded.";
const NO_HEADPHONES: &str = "No headphones detected. Connect headphones, then press Re-check.";
const HEADPHONES_FAILED: &str = "The headphone output could not be opened.";

/// The default headphones, the built-in speakers and both virtual devices.
fn devices_with_speakers() -> Vec<DeviceInfo> {
    let mut devices = working_devices();
    devices.push(
        DeviceInfo::new("Speakers", "Speakers", DeviceKind::BuiltInSpeakers)
            .with_channels(0, 2)
            .with_transport(Transport::BuiltIn),
    );
    devices
}

/// The same devices with the built-in speakers as the default output.
fn speakers_by_default() -> Vec<DeviceInfo> {
    devices_with_speakers()
        .into_iter()
        .map(|device| {
            let speakers = device.kind == DeviceKind::BuiltInSpeakers;
            let input = device.is_default_input;
            device.with_defaults(input, speakers)
        })
        .collect()
}

fn refusal(answer: IpcResult<TestPhrase>) -> IpcError {
    answer.expect_err("the play is refused")
}

fn model_error(message: &str) -> IpcError {
    IpcError::new(ErrorCode::ModelError, message)
}

fn headphones(message: &str) -> IpcError {
    IpcError::start_check_failed(message, vec!["headphones".to_string()])
}

fn meeting_running() -> IpcError {
    IpcError::new(ErrorCode::MeetingRunning, "A meeting is running.")
}

fn already_playing() -> IpcError {
    IpcError::invalid_input("The test phrase is already playing.")
}

/// A play that sounds on the first opened output.
fn sounding(rig: &Rig) -> Headphones {
    rig.session.play_test().expect("the test phrase plays");
    let output = rig.fake.headphones(0);
    until("the phrase is written", || {
        output.written().len() == SENTENCE_SAMPLES
    });
    output
}

/// Nothing was loaded or read for a play, and only `outputs` outputs were
/// asked for (a meeting's own).
fn assert_untouched(rig: &Rig, outputs: usize) {
    assert!(
        rig.fake.voice_loads.lock().unwrap().is_empty(),
        "no voice load"
    );
    assert_eq!(
        rig.fake.device_reads.load(Ordering::SeqCst),
        0,
        "no device read"
    );
    assert_eq!(rig.fake.asked_headphones.lock().unwrap().len(), outputs);
}

// AC-6
#[test]
fn the_phrase_is_written_to_the_default_headphones_only() {
    let rig = Rig::new();
    *rig.fake.devices.lock().unwrap() = devices_with_speakers();
    let answer = rig.session.play_test().expect("the test phrase plays");
    assert_eq!(
        answer.duration_ms, 510,
        "480 samples at 48 kHz, then the margin"
    );
    let output = rig.fake.headphones(0);
    until("the phrase is written", || {
        output.written().len() == SENTENCE_SAMPLES
    });
    assert_eq!(*rig.fake.asked_headphones.lock().unwrap(), ["Phones"]);
    assert_eq!(rig.fake.outputs.lock().unwrap().len(), 1);
    assert_eq!(output.written(), vec![0.25; SENTENCE_SAMPLES]);
    assert_eq!(*rig.fake.voice.calls.lock().unwrap(), [PHRASE]);
    assert!(rig.fake.opened.lock().unwrap().is_empty(), "no microphone");
    assert!(rig.fake.asked.lock().unwrap().is_empty(), "no setup check");
}

// AC-7
#[test]
fn only_the_voice_engine_is_loaded() {
    let rig = Rig::new();
    sounding(&rig);
    assert_eq!(
        *rig.fake.voice_loads.lock().unwrap(),
        [rig.folder.path().to_path_buf()]
    );
    assert!(
        rig.fake.loads.lock().unwrap().is_empty(),
        "no meeting engines"
    );
    assert!(rig.fake.engines.detector_calls.lock().unwrap().is_empty());
    assert_eq!(rig.fake.engines.recognizer_calls.load(Ordering::SeqCst), 0);
    assert!(rig.fake.translator.calls.lock().unwrap().is_empty());
}

// AC-7, AC-9
#[test]
fn a_remote_voice_is_refused_by_the_policy() {
    let rig = Rig::new();
    rig.fake
        .next_loads
        .lock()
        .unwrap()
        .push_back(Load::RemoteSynthesizer);
    assert_eq!(refusal(rig.session.play_test()), model_error(VOICE_FAILED));
    assert_eq!(
        rig.fake.voice.call_count(),
        0,
        "the policy refused it first"
    );
    assert!(rig.fake.asked_headphones.lock().unwrap().is_empty());
}

// AC-8
#[test]
fn a_voice_pack_that_fails_its_check_opens_nothing() {
    let rig = Rig::new();
    fs::write(rig.folder.at("voice/sub/w.bin"), b"abd").unwrap();
    assert_eq!(refusal(rig.session.play_test()), model_error(FILE_FAILED));
    assert_untouched(&rig, 0);
}

// AC-9
#[test]
fn a_voice_that_fails_to_load_or_speak_is_refused() {
    for plan in [Load::VoiceFails, Load::Panic] {
        let rig = Rig::new();
        rig.fake.next_loads.lock().unwrap().push_back(plan);
        assert_eq!(
            refusal(rig.session.play_test()),
            model_error(VOICE_FAILED),
            "{plan:?}"
        );
        assert!(rig.fake.asked_headphones.lock().unwrap().is_empty());
        rig.session.play_test().expect("the slot is free again");
    }
    for script in [
        VoiceScript::Error,
        VoiceScript::Panic,
        VoiceScript::Sound(vec![]),
    ] {
        let rig = Rig::new();
        rig.fake
            .voice
            .script
            .lock()
            .unwrap()
            .push_back(script.clone());
        assert_eq!(
            refusal(rig.session.play_test()),
            model_error(VOICE_FAILED),
            "{script:?}"
        );
        assert!(rig.fake.asked_headphones.lock().unwrap().is_empty());
    }
}

// AC-10
#[test]
fn a_play_during_a_running_meeting_is_refused() {
    let rig = Rig::new();
    rig.start().unwrap();
    assert_eq!(refusal(rig.session.play_test()), meeting_running());
    assert_untouched(&rig, 1);
}

// AC-10
#[test]
fn a_play_during_a_starting_meeting_is_refused() {
    let rig = Rig::new();
    rig.fake.load_gate.hold();
    thread::scope(|scope| {
        let start = scope.spawn(|| rig.start());
        rig.fake.load_gate.wait_for_arrival(1);
        assert_eq!(refusal(rig.session.play_test()), meeting_running());
        assert!(rig.fake.voice_loads.lock().unwrap().is_empty());
        assert_eq!(rig.fake.device_reads.load(Ordering::SeqCst), 0);
        rig.fake.load_gate.release();
        start.join().unwrap().unwrap();
    });
}

// AC-11
#[test]
fn a_play_while_one_sounds_is_refused_and_the_first_goes_on() {
    let rig = Rig::new();
    let output = sounding(&rig);
    assert_eq!(refusal(rig.session.play_test()), already_playing());
    assert!(!output.closed(), "the first play goes on");
    assert_eq!(rig.fake.voice_loads.lock().unwrap().len(), 1);
}

// AC-11
#[test]
fn a_play_while_one_loads_is_refused_and_the_first_goes_on() {
    let rig = Rig::new();
    rig.fake.load_gate.hold();
    thread::scope(|scope| {
        let first = scope.spawn(|| rig.session.play_test());
        rig.fake.load_gate.wait_for_arrival(1);
        assert_eq!(refusal(rig.session.play_test()), already_playing());
        rig.fake.load_gate.release();
        first.join().unwrap().expect("the first play sounds");
    });
    assert_eq!(rig.fake.voice_loads.lock().unwrap().len(), 1);
}

// AC-12
#[test]
fn no_default_headphones_opens_nothing() {
    let rig = Rig::new();
    *rig.fake.devices.lock().unwrap() = speakers_by_default();
    assert_eq!(refusal(rig.session.play_test()), headphones(NO_HEADPHONES));
    assert!(rig.fake.asked_headphones.lock().unwrap().is_empty());
    rig.fake.devices.lock().unwrap().clear();
    assert_eq!(refusal(rig.session.play_test()), headphones(NO_HEADPHONES));
    assert!(rig.fake.asked_headphones.lock().unwrap().is_empty());
}

// AC-12, AC-17
#[test]
fn the_no_headphones_fixture_is_the_refusal_of_the_shell() {
    let rig = Rig::new();
    *rig.fake.devices.lock().unwrap() = speakers_by_default();
    let refused = serde_json::to_value(refusal(rig.session.play_test())).unwrap();
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../fixtures/ipc/ipc_error_no_headphones.json");
    let fixture: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
    assert_eq!(refused, fixture);
}

// AC-12
#[test]
fn an_unreadable_device_list_opens_nothing() {
    let rig = Rig::new();
    rig.fake.devices_fail.store(true, Ordering::SeqCst);
    assert_eq!(refusal(rig.session.play_test()), headphones(NO_HEADPHONES));
    assert!(rig.fake.asked_headphones.lock().unwrap().is_empty());
}

// AC-13
#[test]
fn headphones_that_cannot_open_are_refused() {
    let rig = Rig::new();
    *rig.fake.headphone_error.lock().unwrap() = Some(HeadphoneOpenError::OpenFailed);
    assert_eq!(
        refusal(rig.session.play_test()),
        headphones(HEADPHONES_FAILED)
    );
    assert_eq!(*rig.fake.asked_headphones.lock().unwrap(), ["Phones"]);
    *rig.fake.headphone_error.lock().unwrap() = None;
    rig.session.play_test().expect("the slot is free again");
}

// G11
#[test]
fn refusals_follow_the_contract_order() {
    // A meeting comes before a bad voice pack and missing headphones.
    let rig = Rig::new();
    rig.start().unwrap();
    fs::write(rig.folder.at("voice/sub/w.bin"), b"abd").unwrap();
    *rig.fake.devices.lock().unwrap() = speakers_by_default();
    assert_eq!(refusal(rig.session.play_test()), meeting_running());

    // A play in flight comes before a bad voice pack.
    let rig = Rig::new();
    sounding(&rig);
    fs::write(rig.folder.at("voice/sub/w.bin"), b"abd").unwrap();
    assert_eq!(refusal(rig.session.play_test()), already_playing());

    // The voice pack comes before the devices.
    let rig = Rig::new();
    fs::write(rig.folder.at("voice/sub/w.bin"), b"abd").unwrap();
    rig.fake.devices_fail.store(true, Ordering::SeqCst);
    assert_eq!(refusal(rig.session.play_test()), model_error(FILE_FAILED));

    // The voice comes before the devices.
    let rig = Rig::new();
    rig.fake
        .next_loads
        .lock()
        .unwrap()
        .push_back(Load::VoiceFails);
    rig.fake.devices_fail.store(true, Ordering::SeqCst);
    assert_eq!(refusal(rig.session.play_test()), model_error(VOICE_FAILED));

    // The device list comes before the open.
    let rig = Rig::new();
    rig.fake.devices_fail.store(true, Ordering::SeqCst);
    *rig.fake.headphone_error.lock().unwrap() = Some(HeadphoneOpenError::OpenFailed);
    assert_eq!(refusal(rig.session.play_test()), headphones(NO_HEADPHONES));
}

// AC-14
#[test]
fn a_start_during_a_test_closes_the_test_output_first() {
    let rig = Rig::new();
    let test = sounding(&rig);
    rig.start().unwrap();
    assert!(test.closed());
    let journal = rig.fake.journal.all();
    let closed = journal
        .iter()
        .position(|entry| entry == "headphones closed");
    let opens: Vec<usize> = journal
        .iter()
        .enumerate()
        .filter(|(_, entry)| *entry == "open headphones")
        .map(|(at, _)| at)
        .collect();
    assert_eq!(opens.len(), 2, "{journal:?}");
    assert!(closed.unwrap() < opens[1], "{journal:?}");
    assert_eq!(
        test.written().len(),
        SENTENCE_SAMPLES,
        "no frame after the close"
    );
    assert_eq!(
        rig.events.statuses(),
        [RunState::Starting, RunState::Running]
    );
    assert_eq!(
        *rig.fake.asked_headphones.lock().unwrap(),
        ["Phones", "Phones"]
    );
    assert!(
        !rig.fake.headphones(1).closed(),
        "the meeting keeps its output"
    );
}

// AC-14
#[test]
fn a_start_during_the_load_refuses_the_play_and_opens_nothing() {
    let rig = Rig::new();
    rig.fake.load_gate.hold();
    thread::scope(|scope| {
        let play = scope.spawn(|| rig.session.play_test());
        rig.fake.load_gate.wait_for_arrival(1);
        // The start loads its engines at the next arrival.
        let next = rig.fake.load_gate.arrived();
        let start = scope.spawn(|| rig.start());
        until("the start is reserved", || rig.session.is_active());
        rig.fake.load_gate.release();
        assert_eq!(refusal(play.join().unwrap()), meeting_running());
        start.join().unwrap().unwrap();
        assert!(rig.fake.load_gate.arrived() > next);
    });
    assert_eq!(*rig.fake.asked_headphones.lock().unwrap(), ["Phones"]);
    assert_eq!(
        rig.events.statuses(),
        [RunState::Starting, RunState::Running]
    );
}

// AC-15
#[test]
fn a_finished_test_lets_the_next_play_in() {
    // The clock stands still, so only the end timer can free the slot.
    let rig = Rig::timed(Arc::new(ManualClock::default()));
    let first = sounding(&rig);
    until("the end timer waits", || {
        !rig.fake.end_timer.waits().is_empty()
    });
    assert_eq!(
        rig.fake.end_timer.waits(),
        [Duration::from_millis(10) + END_MARGIN],
        "the phrase, then the margin"
    );
    assert_eq!(refusal(rig.session.play_test()), already_playing());
    assert!(!first.closed(), "open until the end");
    rig.fake.end_timer.end();
    until("the test output closes after the phrase", || first.closed());
    rig.session.play_test().expect("the next play is accepted");
    assert_eq!(rig.fake.outputs.lock().unwrap().len(), 2);
}

// AC-15
#[test]
fn a_press_after_the_answered_length_is_accepted_before_the_timer_runs() {
    let clock = Arc::new(ManualClock::default());
    let rig = Rig::timed(Arc::clone(&clock) as Arc<dyn Clock>);
    clock.set(1_000);
    let answer = rig.session.play_test().expect("the test phrase plays");
    let first = rig.fake.headphones(0);
    until("the phrase is written", || {
        first.written().len() == SENTENCE_SAMPLES
    });
    // The end timer never runs in this test: the time of the answer decides.
    clock.set(1_000 + u64::from(answer.duration_ms) - 1);
    assert_eq!(refusal(rig.session.play_test()), already_playing());
    clock.set(1_000 + u64::from(answer.duration_ms));
    rig.session.play_test().expect("the next play is accepted");
    assert!(
        first.closed(),
        "the first output closes before the next opens"
    );
    let journal = rig.fake.journal.all();
    let closed = journal
        .iter()
        .position(|entry| entry == "headphones closed");
    let opened = journal.iter().rposition(|entry| entry == "open headphones");
    assert!(
        closed.expect("the first output closed") < opened.expect("the next output opened"),
        "{journal:?}"
    );
    assert_eq!(rig.fake.outputs.lock().unwrap().len(), 2);
}

// AC-14
#[test]
fn a_start_waits_until_the_ended_test_output_is_closed() {
    let rig = Rig::new();
    let test = sounding(&rig);
    rig.fake.close_gate.hold();
    // A failed assertion still lets the output close, so the test fails cleanly.
    let _release = ReleaseOnDrop(&rig.fake.close_gate);
    rig.fake.end_timer.end();
    rig.fake.close_gate.wait_for_arrival(1);
    thread::scope(|scope| {
        let start = scope.spawn(|| rig.start());
        // The start cannot pass the slot while the test output closes.
        thread::sleep(Duration::from_millis(200));
        assert_eq!(rig.fake.setup_gate.arrived(), 0, "the start waits");
        rig.fake.close_gate.release();
        start.join().unwrap().unwrap();
    });
    assert!(test.closed());
    let journal = rig.fake.journal.all();
    let closed = journal
        .iter()
        .position(|entry| entry == "headphones closed");
    let opened = journal.iter().rposition(|entry| entry == "open headphones");
    assert!(
        closed.expect("the test output closed") < opened.expect("the meeting opened its output"),
        "{journal:?}"
    );
}

// A failure after the answer has no screen to go to: it goes to the log as a
// fixed code, never with the phrase.
#[test]
fn a_player_failure_after_the_answer_is_logged_by_code() {
    assert_eq!(
        failure_code(&PlayerEvent::Started {
            line: 0,
            delay_ms: 0
        }),
        None
    );
    assert_eq!(
        failure_code(&PlayerEvent::NotSpoken { line: 0 }),
        Some("not spoken")
    );
    assert_eq!(failure_code(&PlayerEvent::OutputLost), Some("output lost"));
}
