//! The criteria of a session: its load, its start, its stop and its failures
//! (SL-01, AC-12 to AC-27, AC-36, AC-38, AC-39).

use std::fs;
use std::panic::{self, AssertUnwindSafe};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use audio_io::{DeviceInfo, DeviceKind, HeadphoneOpenError, MicConfig, MicPermission, Transport};
use engine_host::live_chain::Clock;
use meeting_core::egress::test_support::{FakeTransport, RecordingLog};
use meeting_core::egress::{GuardedClient, Purpose, Request};
use model_store::DownloadRegistry;

use crate::commands::models::request_download_with;
use crate::events::{
    BannerEvent, BannerKind, CaptionEvent, LatencyEvent, LatencyTarget, LatencyVoice, RunState,
    TargetStatus, VoiceStatus,
};
use crate::ipc::SetupState::{Error, Missing, Ok as Ready};
use crate::ipc::{Direction, ErrorCode, IpcError, IpcResult, MeetingHandle, SetMuteArgs};
use crate::native_confirm;
use crate::session::testing::{
    model_states, start_args, until, working_devices, Headphones, Load, ManualClock, Mode,
    PlayerClock, ReleaseOnDrop, ReportPanic, Rig, Sent, TranslationScript, VoiceScript,
    SENTENCE_SAMPLES,
};
use crate::session::voice::TICK;
use meeting_core::protocol::Language;

const MODELS_FAILED: &str = "The speech models could not be loaded.";
const FILE_FAILED: &str = "A model file failed its check.";
const MIC_FAILED: &str = "The microphone could not be opened.";
const STOPPED: &str = "Speech processing stopped. Press Start to try again.";
const LOST: &str = "Microphone disconnected. Your outgoing direction is stopped. \
                    Reconnect it, then press Start.";

use RunState::{Idle, Running, Starting};

fn latency_events(rig: &Rig) -> Vec<LatencyEvent> {
    rig.events
        .all()
        .into_iter()
        .filter_map(|event| match event {
            Sent::Latency(latency) => Some(latency),
            _ => None,
        })
        .collect()
}

fn captions_for_source(rig: &Rig, source: &str) -> Vec<CaptionEvent> {
    rig.events
        .captions()
        .into_iter()
        .filter(|caption| caption.source == source)
        .collect()
}

fn refusal(result: IpcResult<MeetingHandle>) -> (ErrorCode, String) {
    let IpcError { code, message, .. } = result.expect_err("the start is not refused");
    (code, message)
}

fn failed(message: &str) -> (ErrorCode, String) {
    (ErrorCode::StartFailed, message.to_string())
}

fn named(device: &str) -> MicConfig {
    MicConfig {
        device_name: Some(device.to_string()),
    }
}

/// The first event of each line. A later event of a line carries its translation.
fn spoken(rig: &Rig) -> Vec<CaptionEvent> {
    rig.events
        .captions()
        .into_iter()
        .filter(|caption| caption.target_status == TargetStatus::Pending)
        .collect()
}

/// Speak one sentence into the n-th microphone and wait for the n-th caption.
fn caption_one(rig: &Rig, microphone: usize, captions: usize) {
    rig.fake.feed(microphone).utterance();
    until("the caption", || spoken(rig).len() >= captions);
}

fn wait_for_banner(rig: &Rig) {
    until("the banner", || !rig.events.banners().is_empty());
}

fn active(rig: &Rig) -> bool {
    rig.session.privacy_policy().is_session_active()
}

/// Sends one model download to a pinned host through the guard, under the policy
/// of the app. Returns how many requests reached the transport.
fn guarded_attempts(rig: &Rig) -> usize {
    let transport = FakeTransport::ok();
    let guard = GuardedClient::new(transport.clone(), RecordingLog::new());
    let host = model_store::pinned_hosts().first().expect("a pinned host");
    let request = Request::new(Purpose::ModelDownload, format!("https://{host}/file"));
    let sent = guard.get(&rig.session.privacy_policy(), &request).is_ok();
    assert_eq!(sent, !transport.calls().is_empty());
    transport.calls().len()
}

/// The working computer with another default output.
fn with_output(output: Option<DeviceKind>) -> Vec<DeviceInfo> {
    let mut devices = working_devices();
    devices.retain(|device| device.kind != DeviceKind::Headphones);
    if let Some(kind) = output {
        devices.push(
            DeviceInfo::new("Out", "Out", kind)
                .with_channels(0, 2)
                .with_transport(Transport::BuiltIn)
                .with_defaults(false, true),
        );
    }
    devices
}

#[test]
fn file_changed_after_launch_is_not_loaded() {
    for removed in [false, true] {
        let rig = Rig::new();
        assert_eq!(
            model_states(&rig.session.check_setup()),
            [Ready, Ready, Ready, Ready]
        );
        let file = rig.folder.at("asr/vad/vad.onnx");
        if removed {
            fs::remove_file(file).unwrap();
        } else {
            fs::write(file, b"abd").unwrap();
        }
        assert_eq!(refusal(rig.start()), failed(FILE_FAILED));
        assert!(rig.fake.loads.lock().unwrap().is_empty());
        assert_eq!(rig.events.statuses(), [Starting, Idle]);
        let sr = if removed { Missing } else { Error };
        assert_eq!(
            model_states(&rig.session.check_setup()),
            [sr, Ready, Ready, Ready]
        );
    }
}

#[test]
fn models_load_once_per_app_run() {
    let rig = Rig::new();
    rig.start().unwrap();
    caption_one(&rig, 0, 1);
    // One reset and then each frame of the sentence.
    let detector_calls = || rig.fake.engines.detector_calls.lock().unwrap().len();
    until("every frame is read", || detector_calls() == 21);
    rig.stop().unwrap();
    // Once at launch and once before the load.
    assert_eq!(rig.hashed("asr/a.bin"), 2);
    rig.start().unwrap();
    caption_one(&rig, 1, 2);
    assert_eq!(
        *rig.fake.loads.lock().unwrap(),
        [rig.folder.path().to_path_buf()]
    );
    assert_eq!(rig.hashed("asr/a.bin"), 2);
    assert_eq!(rig.hashed("asr/vad/vad.onnx"), 2);
    let calls = rig.fake.engines.detector_calls.lock().unwrap().clone();
    assert_eq!(
        calls.iter().filter(|reset| **reset).count(),
        2,
        "one reset in each session"
    );
    assert!(calls[0], "the reset comes before the first frame");
    assert!(calls[21], "the second session starts with its reset");
}

#[test]
fn failed_load_is_tried_again() {
    for plan in [Load::Fail, Load::Panic] {
        let rig = Rig::new();
        rig.fake.next_loads.lock().unwrap().push_back(plan);
        assert_eq!(refusal(rig.start()), failed(MODELS_FAILED), "{plan:?}");
        assert_eq!(rig.events.statuses(), [Starting, Idle]);
        assert_eq!(rig.hashed("asr/a.bin"), 2);
        rig.start().unwrap();
        assert_eq!(rig.hashed("asr/a.bin"), 3);
        assert_eq!(rig.fake.loads.lock().unwrap().len(), 2);
        assert_eq!(rig.events.statuses(), [Starting, Idle, Starting, Running]);
    }
}

#[test]
fn load_error_names_no_folder() {
    let rig = Rig::new();
    rig.fake.next_loads.lock().unwrap().push_back(Load::Fail);
    let (_, message) = refusal(rig.start());
    assert!(!message.contains(&rig.folder.path().display().to_string()));
    assert_eq!(message, MODELS_FAILED);
}

#[test]
fn remote_engine_is_refused_by_the_registry() {
    let rig = Rig::new();
    rig.fake.next_loads.lock().unwrap().push_back(Load::Remote);
    assert_eq!(refusal(rig.start()), failed(MODELS_FAILED));
    assert!(rig.fake.engines.detector_calls.lock().unwrap().is_empty());
    assert_eq!(rig.fake.engines.recognizer_calls.load(Ordering::SeqCst), 0);
    assert!(rig.fake.opened.lock().unwrap().is_empty());
}

#[test]
fn start_refusals_run_in_the_fixed_order() {
    let rig = Rig::new();
    let deny = || *rig.fake.permission.lock().unwrap() = MicPermission::Denied;
    deny();
    let code = |mode, headphones| refusal(rig.start_with(&start_args(mode, headphones)));
    assert_eq!(code("loud", false).0, ErrorCode::InvalidInput);
    for mode in ["off", "listen"] {
        assert_eq!(
            code(mode, false),
            (
                ErrorCode::NotImplemented,
                "This mode is not available yet.".to_string()
            )
        );
    }
    *rig.fake.devices.lock().unwrap() = with_output(Some(DeviceKind::BuiltInSpeakers));
    assert_eq!(code("speak", false).0, ErrorCode::SetupIncomplete);
    assert!(
        rig.events.all().is_empty(),
        "a refused start sends no event"
    );

    *rig.fake.permission.lock().unwrap() = MicPermission::Granted;
    let refused = rig.start_with(&start_args("speak", false)).unwrap_err();
    assert_eq!(refused.code, ErrorCode::StartCheckFailed);
    assert_eq!(refused.details, Some(vec!["headphones".to_string()]));
    assert!(rig.events.all().is_empty());

    // A session that is starting comes before the setup.
    *rig.fake.devices.lock().unwrap() = working_devices();
    rig.fake.load_gate.hold();
    thread::scope(|scope| {
        let held = scope.spawn(|| rig.start());
        rig.fake.load_gate.wait_for_arrival(1);
        // A granted microphone is remembered, so the setup fails on a device.
        rig.fake.devices.lock().unwrap().clear();
        // The mode comes before the session that exists.
        assert_eq!(code("loud", false).0, ErrorCode::InvalidInput);
        for mode in ["off", "listen"] {
            assert_eq!(
                code(mode, false),
                (
                    ErrorCode::NotImplemented,
                    "This mode is not available yet.".to_string()
                ),
                "{mode}"
            );
        }
        assert_eq!(
            code("speak", false),
            (
                ErrorCode::MeetingRunning,
                "A meeting is already running.".to_string()
            )
        );
        assert_eq!(rig.events.statuses(), [Starting]);
        rig.fake.load_gate.release();
        held.join().unwrap().unwrap();
    });
}

#[test]
fn denied_microphone_blocks_start() {
    let rig = Rig::new();
    *rig.fake.permission.lock().unwrap() = MicPermission::Denied;
    assert_eq!(
        refusal(rig.start()),
        (
            ErrorCode::SetupIncomplete,
            "Finish setup first. Not turned on yet: Microphone.".to_string()
        )
    );
    assert!(rig.fake.opened.lock().unwrap().is_empty());
    assert!(rig.events.all().is_empty());
}

#[test]
fn start_checks_the_permission_while_starting() {
    let rig = Rig::new();
    rig.fake.load_gate.hold();
    thread::scope(|scope| {
        let held = scope.spawn(|| rig.start());
        rig.fake.load_gate.wait_for_arrival(1);
        rig.session.check_setup();
        rig.fake.load_gate.release();
        held.join().unwrap().unwrap();
    });
    rig.session.check_setup();
    // The start's own check, a check while it starts, a check while it runs.
    assert_eq!(*rig.fake.asked.lock().unwrap(), [false, true, true]);
    assert_eq!(rig.fake.probes.load(Ordering::SeqCst), 1);

    // An answer that skipped the microphone is not the answer of this start.
    let rig = Rig::new();
    rig.fake.waits.store(1, Ordering::SeqCst);
    rig.start().unwrap();
    assert_eq!(rig.fake.asked.lock().unwrap().len(), 2);
}

/// The limit of the wait for a probe worker (AC-10).
const PROBE_WAIT: Duration = Duration::from_millis(2000);

#[test]
fn check_setup_opens_no_microphone_while_starting() {
    let rig = Rig::new();
    rig.fake.load_gate.hold();
    thread::scope(|scope| {
        let held = scope.spawn(|| rig.start());
        rig.fake.load_gate.wait_for_arrival(1);
        assert_eq!(rig.fake.probes.load(Ordering::SeqCst), 1, "the start's own");
        let status = rig.session.check_setup();
        // This app run already saw the permission granted: the row keeps it.
        assert_eq!(status.items[0].state, Ready);
        assert_eq!(
            rig.fake.probes.load(Ordering::SeqCst),
            1,
            "a check that finds the session starting opens no microphone"
        );
        assert_eq!(*rig.fake.asked.lock().unwrap(), [false, true]);
        rig.fake.load_gate.release();
        held.join().unwrap().unwrap();
    });
}

#[test]
fn start_joins_a_live_check() {
    let rig = Rig::new();
    rig.fake.probe_gate.hold();
    thread::scope(|scope| {
        let check = scope.spawn(|| rig.session.check_setup());
        rig.fake.probe_gate.wait_for_arrival(1);
        let start = scope.spawn(|| rig.start());
        until("the start asks for its check", || {
            rig.fake.asked.lock().unwrap().len() == 2
        });
        settle();
        assert_eq!(rig.fake.probes.load(Ordering::SeqCst), 1);
        assert!(
            rig.fake.loads.lock().unwrap().is_empty(),
            "the start waits for the live run"
        );
        rig.fake.probe_gate.release();
        check.join().unwrap();
        start.join().unwrap().unwrap();
    });
    assert_eq!(
        rig.fake.probes.load(Ordering::SeqCst),
        1,
        "one probe serves both"
    );
    assert_eq!(rig.fake.opened.lock().unwrap().len(), 1);
}

#[test]
fn start_waits_for_an_abandoned_probe_worker() {
    let rig = Rig::new();
    rig.fake.worker_gate.hold();
    thread::scope(|scope| {
        let start = scope.spawn(|| rig.start());
        rig.fake.worker_gate.wait_for_arrival(1);
        settle();
        assert_eq!(rig.fake.journal.all().last().unwrap(), "load end");
        assert!(rig.fake.opened.lock().unwrap().is_empty());
        assert_eq!(rig.events.statuses(), [Starting]);
        rig.fake.worker_gate.release();
        start.join().unwrap().unwrap();
    });
    assert_eq!(rig.fake.opened.lock().unwrap().len(), 1);
    assert_eq!(rig.events.statuses(), [Starting, Running]);
}

#[test]
fn start_fails_when_the_probe_worker_does_not_end() {
    let rig = Rig::new();
    rig.fake.worker_stuck.store(true, Ordering::SeqCst);
    assert_eq!(refusal(rig.start()), failed(MIC_FAILED));
    assert_eq!(*rig.fake.idle_limits.lock().unwrap(), [PROBE_WAIT]);
    assert_eq!(rig.events.statuses(), [Starting, Idle]);
    assert!(rig.fake.opened.lock().unwrap().is_empty());
    assert!(rig.fake.asked_headphones.lock().unwrap().is_empty());
    assert!(!active(&rig));

    // The next start finds the worker gone.
    rig.fake.worker_stuck.store(false, Ordering::SeqCst);
    rig.start().unwrap();
    assert_eq!(rig.fake.opened.lock().unwrap().len(), 1);
}

#[test]
fn stop_during_the_probe_wait() {
    let rig = Rig::new();
    rig.fake.worker_gate.hold();
    thread::scope(|scope| {
        let start = scope.spawn(|| rig.start());
        rig.fake.worker_gate.wait_for_arrival(1);
        // Returns while the start still waits for the worker.
        assert_eq!(rig.stop().unwrap().meeting_id, "m1");
        assert_eq!(rig.events.statuses(), [Starting, Idle]);
        rig.fake.worker_gate.release();
        assert_eq!(
            refusal(start.join().unwrap()),
            (ErrorCode::NoMeeting, "No meeting is running.".to_string())
        );
    });
    assert_eq!(rig.events.statuses(), [Starting, Idle], "nothing follows");
    assert!(rig.fake.opened.lock().unwrap().is_empty());
    assert!(!active(&rig));
}

#[test]
fn later_phase_modes_are_refused_on_the_real_session() {
    for mode in ["off", "listen"] {
        let rig = Rig::new();
        assert_eq!(
            refusal(rig.start_with(&start_args(mode, true))),
            (
                ErrorCode::NotImplemented,
                "This mode is not available yet.".to_string()
            ),
            "{mode}"
        );
        assert!(rig.events.all().is_empty(), "{mode}");
        assert!(rig.fake.asked.lock().unwrap().is_empty(), "{mode}");
        assert!(rig.fake.opened.lock().unwrap().is_empty(), "{mode}");
        assert!(rig.fake.idle_limits.lock().unwrap().is_empty(), "{mode}");
        assert!(!active(&rig), "{mode}");
    }
}

/// Each command of the ticket that a session answers, once. `list_meetings`
/// stands on a function that a test build replaces by a sample, so its answer
/// is pinned by `reads_that_stood_on_sample_data_are_not_implemented` in
/// `tests/demo_data_gate.rs`.
#[test]
fn every_command_answers_once() {
    let rig = Rig::new();
    let mute = || {
        let args = SetMuteArgs {
            direction: Direction::Out,
            muted: true,
        };
        rig.session.mute(&args).unwrap_err()
    };
    assert_eq!(rig.session.check_setup().items.len(), 8);
    assert_eq!(mute().code, ErrorCode::NoMeeting);
    let started = rig.start().unwrap();
    assert_eq!(started.meeting_id, "m1");
    let error = mute();
    assert_eq!(error.code, ErrorCode::NotImplemented);
    assert_eq!(error.message, "Muting is not available yet.");
    assert_eq!(rig.stop().unwrap().meeting_id, started.meeting_id);
}

#[test]
fn start_checks_read_the_output_device() {
    for output in [
        Some(DeviceKind::Headphones),
        Some(DeviceKind::BuiltInSpeakers),
        None,
        Some(DeviceKind::Other),
    ] {
        for ticked in [true, false] {
            let rig = Rig::new();
            *rig.fake.devices.lock().unwrap() = with_output(output);
            let result = rig.start_with(&start_args("speak", ticked));
            if output == Some(DeviceKind::Headphones) && ticked {
                assert!(result.is_ok(), "{result:?}");
            } else {
                let refused = result.unwrap_err();
                assert_eq!(refused.code, ErrorCode::StartCheckFailed, "{output:?}");
                assert_eq!(refused.details, Some(vec!["headphones".to_string()]));
                assert!(rig.fake.asked_headphones.lock().unwrap().is_empty());
            }
            assert_eq!(rig.fake.asked.lock().unwrap().len(), 1, "one device read");
        }
    }
}

#[test]
fn start_opens_the_setup_microphone_after_the_load() {
    for mode in ["speak", "both"] {
        let rig = Rig::new();
        let mut devices = working_devices();
        devices[0] = devices[0].clone().with_defaults(false, false);
        devices[1] = devices[1].clone().with_defaults(true, false);
        *rig.fake.devices.lock().unwrap() = devices;
        let handle = rig.start_with(&start_args(mode, true)).unwrap();
        assert_eq!(handle.meeting_id, "m1");
        assert_eq!(
            rig.fake.journal.all(),
            [
                "status Starting",
                "load start",
                "load end",
                "open",
                "open headphones",
                "status Running"
            ]
        );
        assert_eq!(*rig.fake.opened.lock().unwrap(), [named("Mic")]);
    }
    // A default input that is not virtual is the setup microphone.
    let rig = Rig::new();
    rig.start().unwrap();
    assert_eq!(*rig.fake.opened.lock().unwrap(), [named("Mic")]);
}

#[test]
fn a_default_input_changed_during_the_load_is_not_opened() {
    let rig = Rig::new();
    rig.fake.load_gate.hold();
    thread::scope(|scope| {
        let held = scope.spawn(|| rig.start());
        rig.fake.load_gate.wait_for_arrival(1);
        let mut devices = working_devices();
        devices[0] = devices[0].clone().with_defaults(false, false);
        let plugged_in = DeviceInfo::new("Plugged in", "Plugged in", DeviceKind::Microphone)
            .with_defaults(true, false);
        devices.push(plugged_in);
        *rig.fake.devices.lock().unwrap() = devices;
        rig.fake.load_gate.release();
        held.join().unwrap().unwrap();
    });
    assert_eq!(*rig.fake.opened.lock().unwrap(), [named("Mic")]);
}

#[test]
fn capture_open_failure_ends_the_session() {
    let rig = Rig::new();
    rig.fake.open_fails.store(true, Ordering::SeqCst);
    assert_eq!(refusal(rig.start()), failed(MIC_FAILED));
    assert_eq!(rig.events.statuses(), [Starting, Idle]);
    assert!(!active(&rig));
    rig.fake.open_fails.store(false, Ordering::SeqCst);
    rig.start().unwrap();
}

#[test]
fn stop_while_starting_cancels_the_start() {
    for held_in in ["setup", "load", "open"] {
        let rig = Rig::new();
        let gate = match held_in {
            "setup" => &rig.fake.setup_gate,
            "load" => &rig.fake.load_gate,
            _ => &rig.fake.open_gate,
        };
        gate.hold();
        thread::scope(|scope| {
            let held = scope.spawn(|| rig.start());
            gate.wait_for_arrival(1);
            // Returns while the start is still held.
            assert_eq!(rig.stop().unwrap().meeting_id, "m1", "{held_in}");
            assert_eq!(rig.events.statuses().last(), Some(&Idle));
            gate.release();
            assert_eq!(
                refusal(held.join().unwrap()),
                (ErrorCode::NoMeeting, "No meeting is running.".to_string()),
                "{held_in}"
            );
        });
        let statuses = rig.events.statuses();
        assert!(!statuses.contains(&Running), "{held_in}: {statuses:?}");
        assert_eq!(statuses.last(), Some(&Idle));
        assert_eq!(rig.fake.open_captures(), 0, "{held_in}");
        assert!(!active(&rig));
    }
}

#[test]
fn new_start_after_a_stop_reuses_pending_work() {
    // A load that has not ended.
    let rig = Rig::new();
    rig.fake.load_gate.hold();
    thread::scope(|scope| {
        let first = scope.spawn(|| rig.start());
        rig.fake.load_gate.wait_for_arrival(1);
        rig.stop().unwrap();
        let second = scope.spawn(|| rig.start());
        until("the second start", || {
            rig.events.statuses() == [Starting, Idle, Starting]
        });
        thread::sleep(Duration::from_millis(100));
        assert!(!second.is_finished(), "it waits for the load");
        rig.fake.load_gate.release();
        assert_eq!(refusal(first.join().unwrap()).0, ErrorCode::NoMeeting);
        second.join().unwrap().unwrap();
    });
    assert_eq!(rig.fake.loads.lock().unwrap().len(), 1);

    // A recognition call that has not returned.
    let rig = Rig::new();
    let gate = &rig.fake.engines.recognizer_gate;
    gate.hold();
    rig.start().unwrap();
    rig.fake.feed(0).utterance();
    gate.wait_for_arrival(1);
    rig.stop().unwrap();
    rig.start().unwrap();
    rig.fake.feed(1).utterance();
    gate.release();
    until("the new caption", || !spoken(&rig).is_empty());
    let texts: Vec<String> = spoken(&rig).into_iter().map(|c| c.source).collect();
    assert_eq!(texts, ["text 2"]);
}

#[test]
fn no_event_of_a_session_follows_its_stop() {
    let rig = Rig::new();
    let gate = &rig.fake.engines.recognizer_gate;
    gate.hold();
    rig.start().unwrap();
    let feed = rig.fake.feed(0);
    feed.utterance();
    feed.utterance();
    gate.wait_for_arrival(1);
    until("both sentences are read", || {
        rig.fake.engines.detector_calls.lock().unwrap().len() > 40
    });
    // Returns while the call is held.
    rig.stop().unwrap();
    assert_eq!(rig.fake.open_captures(), 0);
    let at_stop = rig.events.all();
    assert_eq!(at_stop.last(), Some(&Sent::Status(Idle)));
    gate.release();
    thread::sleep(Duration::from_millis(200));
    assert_eq!(rig.events.all(), at_stop);
    assert_eq!(
        rig.fake.engines.recognizer_calls.load(Ordering::SeqCst),
        1,
        "the waiting span is not recognized"
    );
}

#[test]
fn session_blocks_egress_from_start_to_end() {
    let rig = Rig::new();
    assert!(!active(&rig));
    assert_eq!(guarded_attempts(&rig), 1, "without a session");
    // A refusal and a failed start leave no session.
    assert!(rig.start_with(&start_args("listen", true)).is_err());
    assert!(!active(&rig));
    *rig.fake.permission.lock().unwrap() = MicPermission::Denied;
    assert!(rig.start().is_err());
    assert!(!active(&rig));
    *rig.fake.permission.lock().unwrap() = MicPermission::Granted;
    *rig.fake.devices.lock().unwrap() = with_output(Some(DeviceKind::BuiltInSpeakers));
    assert_eq!(
        refusal(rig.start_with(&start_args("speak", false))).0,
        ErrorCode::StartCheckFailed
    );
    assert!(!active(&rig));
    *rig.fake.devices.lock().unwrap() = working_devices();
    rig.fake.open_fails.store(true, Ordering::SeqCst);
    assert!(rig.start().is_err());
    assert!(!active(&rig));
    rig.fake.open_fails.store(false, Ordering::SeqCst);

    rig.fake.open_gate.hold();
    thread::scope(|scope| {
        let held = scope.spawn(|| rig.start());
        rig.fake.open_gate.wait_for_arrival(2);
        assert!(active(&rig), "from the accepted start");
        assert_eq!(guarded_attempts(&rig), 0, "while starting");
        for mode in ["loud", "listen", "speak"] {
            assert!(rig.start_with(&start_args(mode, true)).is_err());
            assert!(active(&rig), "after a refused {mode}");
        }
        rig.fake.open_gate.release();
        held.join().unwrap().unwrap();
    });
    assert!(active(&rig));
    assert_eq!(guarded_attempts(&rig), 0, "while running");
    rig.stop().unwrap();
    assert!(!active(&rig));
    assert_eq!(guarded_attempts(&rig), 1, "after the session");
    assert!(rig.stop().is_err());
    assert!(!active(&rig));

    rig.start().unwrap();
    rig.fake.feed(1).fail();
    wait_for_banner(&rig);
    assert!(!active(&rig));
}

#[test]
fn download_is_refused_during_a_session() {
    let rig = Rig::new();
    let registry = DownloadRegistry::default();
    let folder = rig.folder.at("downloads");
    let meeting = (
        ErrorCode::MeetingRunning,
        "A meeting is running.".to_string(),
    );
    let download = |confirm: &dyn Fn(&native_confirm::ConfirmPrompt)| {
        request_download_with(
            "sr",
            true,
            &registry,
            &folder,
            &|| rig.session.is_active(),
            |prompt| {
                confirm(prompt);
                Some(native_confirm::confirmation_for_tests(&prompt.model_id))
            },
            |_| panic!("no transfer during a session"),
        )
        .map_err(|error| (error.code, error.message))
    };
    rig.start().unwrap();
    assert_eq!(
        download(&|_| panic!("no dialog during a session")),
        Err(meeting.clone())
    );
    rig.stop().unwrap();
    // The dialog is open when a start is accepted; then the owner confirms.
    let confirmed = download(&|_| {
        rig.start().expect("an open dialog does not block a start");
    });
    assert_eq!(confirmed, Err(meeting));
}

#[test]
fn lost_microphone_ends_the_session() {
    let rig = Rig::new();
    rig.start().unwrap();
    rig.fake.feed(0).fail();
    wait_for_banner(&rig);
    let banners = rig.events.banners();
    assert_eq!(banners.len(), 1);
    assert_eq!(
        (banners[0].kind, banners[0].message.as_str()),
        (BannerKind::Error, LOST)
    );
    assert_eq!(rig.events.statuses(), [Starting, Running, Idle]);
    assert_eq!(rig.fake.open_captures(), 0);
    thread::sleep(Duration::from_millis(300));
    assert_eq!(rig.fake.opened.lock().unwrap().len(), 1, "no restart");
    assert_eq!(rig.events.statuses(), [Starting, Running, Idle]);
    assert_eq!(rig.stop().unwrap_err().code, ErrorCode::NoMeeting);
    // The engines are fine, so they are kept.
    rig.start().unwrap();
    assert_eq!(rig.fake.loads.lock().unwrap().len(), 1);
}

#[test]
fn detector_error_ends_the_session() {
    let rig = Rig::new();
    *rig.fake.engines.detector.lock().unwrap() = Mode::Fail;
    rig.start().unwrap();
    rig.fake.feed(0).utterance();
    wait_for_banner(&rig);
    let banners = rig.events.banners();
    assert_eq!(
        (banners[0].kind, banners[0].message.as_str()),
        (BannerKind::Error, STOPPED)
    );
    assert_eq!(rig.events.statuses(), [Starting, Running, Idle]);
    assert_eq!(rig.fake.open_captures(), 0);
    assert!(!active(&rig));
    // The engines of a failed session are dropped.
    *rig.fake.engines.detector.lock().unwrap() = Mode::Work;
    rig.start().unwrap();
    assert_eq!(rig.fake.loads.lock().unwrap().len(), 2);
}

/// No session is left to hear about a panic in a call that outlives its own.
#[test]
fn a_panic_after_stop_loads_new_engines() {
    let rig = Rig::new();
    let gate = &rig.fake.engines.recognizer_gate;
    gate.hold();
    rig.start().unwrap();
    rig.fake.feed(0).utterance();
    gate.wait_for_arrival(1);
    rig.stop().unwrap();
    *rig.fake.engines.recognizer.lock().unwrap() = Mode::Panic;
    gate.release();
    // A start that comes before the panic reuses the engines, so try again.
    until("a start loads new engines", || {
        rig.start().unwrap();
        let reloaded = rig.fake.loads.lock().unwrap().len() == 2;
        if !reloaded {
            rig.stop().unwrap();
        }
        reloaded
    });
    assert!(rig.events.banners().is_empty());
}

#[test]
fn worker_failure_ends_the_session_not_the_app() {
    for worker in ["recognizer", "detector"] {
        let rig = Rig::new();
        let mode = if worker == "recognizer" {
            &rig.fake.engines.recognizer
        } else {
            &rig.fake.engines.detector
        };
        *mode
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Mode::Panic;
        rig.start().unwrap();
        rig.fake.feed(0).utterance();
        wait_for_banner(&rig);
        assert_eq!(rig.events.banners()[0].message, STOPPED, "{worker}");
        assert_eq!(rig.events.statuses(), [Starting, Running, Idle]);
        assert_eq!(rig.fake.open_captures(), 0);
        assert!(!active(&rig), "{worker}");
        *mode
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Mode::Work;
        rig.start().unwrap();
        assert_eq!(rig.hashed("asr/a.bin"), 3, "{worker}: checked again");
        assert_eq!(rig.fake.loads.lock().unwrap().len(), 2);
        assert_eq!(rig.events.statuses().last(), Some(&Running));
        caption_one(&rig, 1, 1);
    }
}

#[test]
fn a_caption_goes_out_as_one_final_outgoing_line() {
    let clock = Arc::new(ManualClock::default());
    let rig = Rig::timed(Arc::clone(&clock) as Arc<dyn Clock>);
    let gate = &rig.fake.engines.recognizer_gate;
    rig.fake.translator.hold.hold();
    let _release = ReleaseOnDrop(&rig.fake.translator.hold);
    rig.start().unwrap();
    // The recognizer is held while the clock moves, so each delay is exact.
    for (n, answered_ms) in [(1, 300), (2, 400)] {
        gate.hold();
        rig.fake.feed(0).utterance();
        gate.wait_for_arrival(n);
        clock.set(answered_ms);
        gate.release();
        until("the latency", || {
            let sent = rig.events.all();
            rig.events.captions().len() == n && matches!(sent.last(), Some(Sent::Latency(_)))
        });
    }
    let caption = rig.events.captions().remove(0);
    let number = caption.line_id.strip_prefix("line-").unwrap();
    assert!(number.parse::<u64>().is_ok(), "{}", caption.line_id);
    assert_eq!(caption.direction, Direction::Out);
    assert!(caption.is_final);
    assert_eq!(
        (caption.source.as_str(), caption.target.as_str()),
        ("text 1", "")
    );
    let delays: Vec<u32> = rig.events.captions().iter().map(|c| c.delay_ms).collect();
    assert_eq!(delays, [300, 100]);
    let percentiles: Vec<(u32, u32)> = rig
        .events
        .all()
        .into_iter()
        .filter_map(|sent| match sent {
            Sent::Latency(latency) => Some((latency.p50_ms, latency.p95_ms)),
            _ => None,
        })
        .collect();
    assert_eq!(percentiles, [(300, 300), (100, 300)]);
}

#[test]
fn a_panic_in_a_start_releases_the_session() {
    for (panics_in, sent) in [("setup", vec![]), ("open", vec![Starting, Idle])] {
        let rig = Rig::new();
        let flag = match panics_in {
            "setup" => &rig.fake.setup_panics,
            _ => &rig.fake.open_panics,
        };
        flag.store(true, Ordering::SeqCst);
        let start = panic::catch_unwind(AssertUnwindSafe(|| rig.start()));
        assert!(start.is_err(), "{panics_in}");
        assert!(!active(&rig), "{panics_in}");
        assert_eq!(rig.events.statuses(), sent, "{panics_in}");
        rig.start().unwrap();
    }
}

#[test]
fn stop_drops_waiting_speech_before_it_closes_the_microphone() {
    let rig = Rig::new();
    let gate = &rig.fake.engines.recognizer_gate;
    gate.hold();
    rig.start().unwrap();
    let feed = rig.fake.feed(0);
    feed.utterance();
    feed.utterance();
    gate.wait_for_arrival(1);
    until("both sentences are read", || {
        rig.fake.engines.detector_calls.lock().unwrap().len() == 41
    });
    // The held call returns while the microphone closes slowly. It finds no words,
    // so no event waits for the session lock and the recognizer thread is free to
    // take the waiting span: the sleep is its time to do that.
    *rig.fake.engines.recognizer.lock().unwrap() = Mode::Silent;
    *rig.fake.while_closing.lock().unwrap() = Some(Box::new({
        let engines = Arc::clone(&rig.fake.engines);
        move || {
            engines.recognizer_gate.release();
            thread::sleep(Duration::from_millis(200));
        }
    }));
    rig.stop().unwrap();
    assert_eq!(
        rig.fake.engines.recognizer_calls.load(Ordering::SeqCst),
        1,
        "the waiting span is not recognized"
    );
}

fn fixture(name: &str) -> serde_json::Value {
    let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../fixtures/ipc");
    let text = fs::read_to_string(format!("{folder}/{name}")).unwrap();
    serde_json::from_str(&text).unwrap()
}

#[test]
fn session_errors_equal_the_fixtures() {
    let rig = Rig::new();
    let same = |error: IpcError, name: &str| {
        assert_eq!(
            serde_json::to_value(error).unwrap(),
            fixture(name),
            "{name}"
        );
    };
    same(rig.stop().unwrap_err(), "ipc_error_no_meeting.json");

    *rig.fake.devices.lock().unwrap() = with_output(Some(DeviceKind::BuiltInSpeakers));
    let mut unchecked = start_args("speak", false);
    unchecked.checks.meeting_mic_confirmed = false;
    same(
        rig.start_with(&unchecked).unwrap_err(),
        "ipc_error_start_check_failed.json",
    );
    *rig.fake.devices.lock().unwrap() = working_devices();

    rig.fake.next_loads.lock().unwrap().push_back(Load::Fail);
    same(rig.start().unwrap_err(), "ipc_error_start_failed.json");

    rig.start().unwrap();
    same(rig.start().unwrap_err(), "ipc_error_meeting_running.json");
}

#[test]
fn a_failed_sentence_shows_a_warning_and_keeps_the_session() {
    let rig = Rig::new();
    *rig.fake.engines.recognizer.lock().unwrap() = Mode::Fail;
    rig.start().unwrap();
    rig.fake.feed(0).utterance();
    wait_for_banner(&rig);
    let banners = rig.events.banners();
    assert_eq!(
        (banners[0].kind, banners[0].message.as_str()),
        (BannerKind::Warning, "One sentence could not be recognized.")
    );
    assert_eq!(rig.events.statuses(), [Starting, Running]);
    assert!(rig.session.is_active());
}

#[test]
fn mute_needs_a_running_session() {
    let rig = Rig::new();
    let mute = || {
        let args = SetMuteArgs {
            direction: Direction::Out,
            muted: true,
        };
        rig.session.mute(&args).unwrap_err()
    };
    assert_eq!(mute().code, ErrorCode::NoMeeting);
    rig.start().unwrap();
    assert_eq!(mute().message, "Muting is not available yet.");
    rig.stop().unwrap();
    assert_eq!(mute().code, ErrorCode::NoMeeting);
}

#[test]
fn caption_goes_pending_then_done_on_one_line() {
    let clock = Arc::new(ManualClock::default());
    let rig = Rig::timed(Arc::clone(&clock) as Arc<dyn Clock>);
    rig.fake.translator.hold.hold();
    let _release = ReleaseOnDrop(&rig.fake.translator.hold);
    rig.start().unwrap();
    caption_one(&rig, 0, 1);
    rig.fake.translator.hold.wait_for_arrival(1);
    let first = rig.events.captions()[0].clone();
    assert_eq!(
        rig.events.captions(),
        [CaptionEvent {
            line_id: first.line_id.clone(),
            direction: Direction::Out,
            is_final: true,
            source: "text 1".to_string(),
            target: String::new(),
            target_status: TargetStatus::Pending,
            target_delay_ms: None,
            delay_ms: 0,
        }]
    );
    assert_eq!(
        *rig.fake.translator.calls.lock().unwrap(),
        [("text 1".to_string(), Language::Vi, Language::En)]
    );
    clock.set(700);
    rig.fake.translator.hold.release();
    until("translation returned", || {
        rig.fake.translator.returned.load(Ordering::SeqCst)
    });
    until("translation update", || rig.events.captions().len() == 2);
    let events = rig.events.captions();
    let mut expected = first.clone();
    expected.target = "en text 1".to_string();
    expected.target_status = TargetStatus::Done;
    expected.target_delay_ms = Some(700);
    assert_eq!(events, [first.clone(), expected]);
    assert_eq!(rig.fake.translator.calls.lock().unwrap().len(), 1);
}

#[test]
fn latency_event_carries_target_percentiles() {
    let clock = Arc::new(ManualClock::default());
    let rig = Rig::timed(Arc::clone(&clock) as Arc<dyn Clock>);
    rig.fake.translator.hold.hold();
    let _release = ReleaseOnDrop(&rig.fake.translator.hold);
    rig.start().unwrap();
    caption_one(&rig, 0, 1);
    rig.fake.translator.hold.wait_for_arrival(1);
    assert_eq!(latency_events(&rig).last().unwrap().target, None);
    clock.set(700);
    rig.fake.translator.hold.release();
    until("translation returned", || {
        rig.fake.translator.returned.load(Ordering::SeqCst)
    });
    until("target latency", || {
        latency_events(&rig)
            .iter()
            .any(|latency| latency.target.is_some())
    });
    let captions = rig.events.captions();
    let target_delay = captions[1].target_delay_ms.unwrap();
    assert_eq!(target_delay, 700);
    let latest = latency_events(&rig).last().unwrap().clone();
    assert_eq!(
        latest,
        LatencyEvent {
            p50_ms: 0,
            p95_ms: 0,
            target: Some(LatencyTarget {
                p50_ms: target_delay,
                p95_ms: target_delay,
            }),
            voice: None,
        }
    );
    // A second line with a shorter English delay makes the two percentiles differ.
    rig.fake.translator.hold.hold();
    caption_one(&rig, 0, 2);
    rig.fake.translator.hold.wait_for_arrival(2);
    clock.set(1000);
    rig.fake.translator.hold.release();
    // One latency event per source line and one per translated line.
    until("second target latency", || latency_events(&rig).len() == 4);
    let second_delay = rig.events.captions()[3].target_delay_ms.unwrap();
    assert_eq!(second_delay, 300);
    let latest = latency_events(&rig).last().unwrap().clone();
    assert_eq!(
        latest,
        LatencyEvent {
            p50_ms: 0,
            p95_ms: 0,
            target: Some(LatencyTarget {
                p50_ms: second_delay,
                p95_ms: target_delay,
            }),
            voice: None,
        }
    );
}

#[test]
fn failed_line_keeps_source_without_banner() {
    let clock = Arc::new(ManualClock::default());
    let rig = Rig::timed(Arc::clone(&clock) as Arc<dyn Clock>);
    rig.fake
        .translator
        .script
        .lock()
        .unwrap()
        .extend([TranslationScript::Error, TranslationScript::Error]);
    rig.start().unwrap();
    caption_one(&rig, 0, 1);
    until("translation result", || rig.events.captions().len() == 2);
    let first_line = captions_for_source(&rig, "text 1");
    let mut failed = first_line[0].clone();
    failed.target_status = TargetStatus::Failed;
    assert_eq!(first_line, [first_line[0].clone(), failed]);
    assert_eq!(rig.fake.translator.calls.lock().unwrap().len(), 2);
    assert!(rig.events.banners().is_empty());
    assert!(latency_events(&rig)
        .iter()
        .all(|latency| latency.target.is_none()));
    rig.fake.feed(0).utterance();
    until("second source", || rig.events.captions().len() >= 3);
    until("second line target latency", || {
        latency_events(&rig)
            .iter()
            .any(|latency| latency.target.is_some())
    });
    let second_line = captions_for_source(&rig, "text 2");
    assert_eq!(
        second_line,
        [
            second_line[0].clone(),
            CaptionEvent {
                target: "en text 2".to_string(),
                target_status: TargetStatus::Done,
                target_delay_ms: Some(0),
                ..second_line[0].clone()
            },
        ]
    );
}

#[test]
fn empty_translation_reads_not_translated() {
    let rig = Rig::new();
    rig.fake
        .translator
        .script
        .lock()
        .unwrap()
        .push_back(TranslationScript::Reply("   ".to_string()));
    rig.start().unwrap();
    caption_one(&rig, 0, 1);
    until("translation result", || rig.events.captions().len() == 2);
    let first = rig.events.captions()[0].clone();
    assert_eq!(
        rig.events.captions()[1],
        CaptionEvent {
            target: String::new(),
            target_status: TargetStatus::None,
            target_delay_ms: None,
            ..first
        }
    );
    assert_eq!(rig.fake.translator.calls.lock().unwrap().len(), 1);
    assert!(rig.events.banners().is_empty());
    assert!(latency_events(&rig)
        .iter()
        .all(|latency| latency.target.is_none()));
}

#[test]
fn stopped_translator_warns_once_and_next_start_reloads() {
    let clock = Arc::new(ManualClock::default());
    let rig = Rig::timed(Arc::clone(&clock) as Arc<dyn Clock>);
    rig.fake
        .translator
        .script
        .lock()
        .unwrap()
        .push_back(TranslationScript::Panic);
    rig.start().unwrap();
    caption_one(&rig, 0, 1);
    rig.fake.feed(0).utterance();
    until("both translation outcomes", || {
        rig.events.captions().len() == 4
    });
    for source in ["text 1", "text 2"] {
        let line = captions_for_source(&rig, source);
        assert_eq!(line.len(), 2);
        assert_eq!(
            line,
            [
                line[0].clone(),
                CaptionEvent {
                    target: String::new(),
                    target_status: TargetStatus::Failed,
                    target_delay_ms: None,
                    ..line[0].clone()
                },
            ]
        );
    }
    let warning = BannerEvent {
        kind: BannerKind::Warning,
        message: "Translation stopped. Captions keep running in Vietnamese.".to_string(),
    };
    assert_eq!(rig.events.banners(), std::slice::from_ref(&warning));
    assert_eq!(rig.events.statuses(), [Starting, Running]);
    rig.stop().unwrap();
    rig.start().unwrap();
    assert_eq!(rig.fake.loads.lock().unwrap().len(), 2);
    rig.fake.feed(1).utterance();
    until("new-session caption", || rig.events.captions().len() >= 5);
    until("new-session translation", || {
        rig.events.captions().len() == 6
    });
    let source = rig.events.captions()[4].clone();
    assert_eq!(
        rig.events.captions()[5],
        CaptionEvent {
            target: "en text 3".to_string(),
            target_status: TargetStatus::Done,
            target_delay_ms: Some(0),
            ..source
        }
    );
    assert_eq!(rig.events.banners(), [warning]);
}

#[test]
fn bad_translation_pack_refuses_start() {
    let rig = Rig::new();
    assert_eq!(
        model_states(&rig.session.check_setup()),
        [Ready, Ready, Ready, Ready]
    );
    fs::write(rig.folder.at("translation/t.bin"), b"abd").unwrap();
    assert_eq!(refusal(rig.start()), failed(FILE_FAILED));
    assert_eq!(
        rig.hashed("translation/t.bin"),
        2,
        "launch check and pre-load check"
    );
    assert!(rig.fake.loads.lock().unwrap().is_empty());
    assert!(rig.fake.opened.lock().unwrap().is_empty());
    assert!(!rig.events.statuses().contains(&Running));
}

#[test]
fn translator_load_failure_refuses_start() {
    let rig = Rig::new();
    rig.fake
        .next_loads
        .lock()
        .unwrap()
        .push_back(Load::RemoteTranslator);
    assert_eq!(refusal(rig.start()), failed(MODELS_FAILED));
    assert!(rig.fake.opened.lock().unwrap().is_empty());
    assert!(!rig.events.statuses().contains(&Running));
    rig.start().unwrap();
    assert_eq!(rig.fake.loads.lock().unwrap().len(), 2);
}

#[test]
fn no_caption_follows_stop_with_a_held_translator() {
    let rig = Rig::new();
    let sink_count_before_start = rig.events.strong_count();
    rig.fake.translator.hold.hold();
    let _release = ReleaseOnDrop(&rig.fake.translator.hold);
    rig.start().unwrap();
    caption_one(&rig, 0, 1);
    rig.fake.translator.hold.wait_for_arrival(1);
    let result = rig.stop();
    let not_timed_out = !rig.fake.translator.hold_timed_out.load(Ordering::SeqCst);
    rig.fake.translator.hold.release();
    assert_eq!(result.unwrap().meeting_id, "m1");
    assert!(not_timed_out);
    let after_stop = rig.events.all();
    assert_eq!(after_stop.last(), Some(&Sent::Status(Idle)));
    until("translator call returned", || {
        rig.fake.translator.returned.load(Ordering::SeqCst)
    });
    until("translation worker dropped its event sink", || {
        rig.events.strong_count() == sink_count_before_start
    });
    assert_eq!(rig.events.all(), after_stop);
}

#[test]
fn bad_voice_pack_refuses_start() {
    let rig = Rig::new();
    assert_eq!(
        model_states(&rig.session.check_setup()),
        [Ready, Ready, Ready, Ready]
    );
    fs::write(rig.folder.at("voice/sub/w.bin"), b"abd").unwrap();
    assert_eq!(refusal(rig.start()), failed(FILE_FAILED));
    assert_eq!(
        rig.hashed("voice/sub/w.bin"),
        2,
        "launch check and pre-load check"
    );
    assert!(rig.fake.loads.lock().unwrap().is_empty());
    assert!(rig.fake.opened.lock().unwrap().is_empty());
    assert!(!rig.events.statuses().contains(&Running));
}

#[test]
fn voice_load_failure_refuses_start() {
    for plan in [Load::VoiceFails, Load::RemoteSynthesizer] {
        let rig = Rig::new();
        rig.fake.next_loads.lock().unwrap().push_back(plan);
        assert_eq!(refusal(rig.start()), failed(MODELS_FAILED), "{plan:?}");
        assert!(rig.fake.opened.lock().unwrap().is_empty());
        assert!(!rig.events.statuses().contains(&Running));
        assert_eq!(rig.fake.voice.call_count(), 0);
        rig.start().unwrap();
        assert_eq!(rig.fake.loads.lock().unwrap().len(), 2);
    }
}

/// The lines of `source` that print, log or write a file. Only the body of a
/// test module is left out, so product code before and after it is scanned.
fn logging_lines(source: &str) -> Vec<&str> {
    const BANNED: [&str; 13] = [
        "print!",
        "println!",
        "writeln!",
        "dbg!",
        "log::",
        "tracing::",
        "fs::",
        "File::",
        "OpenOptions",
        "write!",
        "write_all",
        "stdout",
        "stderr",
    ];
    let mut lines = source.lines();
    let mut found = Vec::new();
    let mut after_cfg_test = false;
    while let Some(line) = lines.next() {
        let code = line.trim();
        if after_cfg_test && opens_module(code) {
            // The formatter puts the closing brace at the indentation of `mod`.
            let end = line.replace(line.trim_start(), "}");
            assert!(lines.any(|line| line == end), "no end of `{code}`");
        } else if !code.starts_with("//") && BANNED.iter().any(|banned| code.contains(banned)) {
            found.push(code);
        }
        after_cfg_test = code == "#[cfg(test)]";
    }
    found
}

/// A line like `pub(crate) mod tests {`.
fn opens_module(code: &str) -> bool {
    code.ends_with('{') && code.split(' ').rev().nth(2) == Some("mod")
}

/// Every Rust file below `folder`, as a path below `root`.
fn rust_files(root: &str, folder: &str) -> Vec<String> {
    let mut files = Vec::new();
    for entry in fs::read_dir(format!("{root}/{folder}")).unwrap() {
        let entry = entry.unwrap();
        let path = format!("{folder}/{}", entry.file_name().to_string_lossy());
        if entry.file_type().unwrap().is_dir() {
            files.extend(rust_files(root, &path));
        } else if path.ends_with(".rs") {
            files.push(path);
        }
    }
    files
}

/// Every file of these crates holds sentence text or voice samples, or can.
const SCANNED_FOLDERS: [&str; 2] = ["crates/engine-host/src", "crates/playback/src"];

/// The files of the shell and of the audio output that hold them.
const SCANNED_FILES: [&str; 11] = [
    "apps/desktop/src-tauri/src/events.rs",
    "apps/desktop/src-tauri/src/session/controller.rs",
    "apps/desktop/src-tauri/src/session/engines.rs",
    "apps/desktop/src-tauri/src/session/machine.rs",
    "apps/desktop/src-tauri/src/session/test_phrase.rs",
    "apps/desktop/src-tauri/src/session/voice.rs",
    "crates/audio-io/src/headphone_output.rs",
    "crates/audio-io/src/output.rs",
    "crates/audio-io/src/output_callback.rs",
    "crates/audio-io/src/resample.rs",
    "crates/audio-io/src/ring.rs",
];

/// The only such lines in the scanned files, each exactly as written and in the
/// order of the paths: the name of an event, constant messages, and reads of
/// model files.
const ALLOWED_LINES: [(&str, &str); 8] = [
    (
        "apps/desktop/src-tauri/src/events.rs",
        r#"eprintln!("emit failed: {name}");"#,
    ),
    (
        "apps/desktop/src-tauri/src/session/test_phrase.rs",
        r#"eprintln!("test phrase: {code}");"#,
    ),
    (
        "crates/engine-host/src/live_chain.rs",
        r#"eprintln!("{FORCED_CUT_LINE}");"#,
    ),
    (
        "crates/engine-host/src/onnx_seq2seq.rs",
        "let length = std::fs::metadata(path).map_err(unreadable)?.len();",
    ),
    (
        "crates/engine-host/src/onnx_seq2seq.rs",
        "std::fs::read_to_string(path).map_err(unreadable)",
    ),
    (
        "crates/engine-host/src/onnx_voice.rs",
        "let metadata = std::fs::metadata(path).map_err(|error| {",
    ),
    (
        "crates/engine-host/src/onnx_voice.rs",
        r#"std::fs::read(path).map_err(|_| EngineError::Backend(format!("cannot read {name}")))?;"#,
    ),
    (
        "crates/engine-host/src/onnx_voice_graphs.rs",
        "let file = std::fs::File::open(path)",
    ),
];

#[test]
fn voice_code_logs_no_text_and_writes_no_file() {
    // The scan itself finds each kind.
    for bad in [
        "eprintln!(\"{line}\");",
        "    log::info!(\"{text}\");",
        "std::fs::write(path, samples)?;",
        "writeln!(out, \"{text}\")?;",
        "std::io::stderr().lock().flush()?;",
        "io::stdout().lock().flush()?;",
        "file.write_all(&bytes)?;",
    ] {
        assert_eq!(logging_lines(bad).len(), 1, "{bad}");
    }
    assert!(logging_lines("// a comment may say println!").is_empty());
    // Only a test module is left out: the lines after it are scanned, also
    // after a nested one.
    let source = "#[cfg(test)]\npub(crate) mod tests {\n    fn a() {\n        \
                  dbg!(a);\n    }\n}\nfn b() { dbg!(b) }";
    assert_eq!(logging_lines(source), ["fn b() { dbg!(b) }"]);
    let source = "mod a {\n    #[cfg(test)]\n    mod tests {\n        \
                  dbg!(a);\n    }\n    fn b() { dbg!(b) }\n}";
    assert_eq!(logging_lines(source), ["fn b() { dbg!(b) }"]);
    // A module that the app builds is scanned.
    assert_eq!(logging_lines("mod tests {\n    dbg!(a);\n}"), ["dbg!(a);"]);

    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../..");
    let mut files = SCANNED_FILES.map(String::from).to_vec();
    for folder in SCANNED_FOLDERS {
        files.extend(rust_files(root, folder));
    }
    files.sort();
    for needed in [
        "crates/engine-host/src/live_chain.rs",
        "crates/engine-host/src/live_translate.rs",
        "crates/engine-host/src/live_voice.rs",
        "crates/playback/src/player.rs",
    ] {
        assert!(files.iter().any(|file| file == needed), "{needed}");
    }
    let mut found = Vec::new();
    for file in &files {
        let source = fs::read_to_string(format!("{root}/{file}"))
            .unwrap_or_else(|error| panic!("{file}: {error}"));
        let lines = logging_lines(&source).into_iter();
        found.extend(lines.map(|line| (file.clone(), line.to_string())));
    }
    let allowed = ALLOWED_LINES.map(|(file, line)| (file.to_string(), line.to_string()));
    assert_eq!(found, allowed);
}

const VOICE_STOPPED: &str = "English voice stopped. Captions and translation keep running.";
const HEADPHONES_LOST: &str = "Headphones disconnected. The English voice stopped. \
                               Reconnect them, press Stop, then Start.";
const HEADPHONES_FAILED: &str = "The headphone output could not be opened.";

const PENDING: (VoiceStatus, Option<u32>) = (VoiceStatus::Pending, None);

fn started(delay_ms: u32) -> (VoiceStatus, Option<u32>) {
    (VoiceStatus::Started, Some(delay_ms))
}

fn warning(message: &str) -> BannerEvent {
    BannerEvent {
        kind: BannerKind::Warning,
        message: message.to_string(),
    }
}

/// The working computer with other headphones as the default output.
fn with_default_headphones(name: &str) -> Vec<DeviceInfo> {
    let mut devices = with_output(None);
    devices.push(
        DeviceInfo::new(name, name, DeviceKind::Headphones)
            .with_channels(0, 2)
            .with_transport(Transport::Bluetooth)
            .with_defaults(false, true),
    );
    devices
}

fn asked_headphones(rig: &Rig) -> Vec<String> {
    rig.fake.asked_headphones.lock().unwrap().clone()
}

fn voice_calls_returned(rig: &Rig) -> usize {
    rig.fake.voice.returned.load(Ordering::SeqCst)
}

/// The lines with an English text, in the order they got it.
fn english_lines(rig: &Rig) -> Vec<String> {
    rig.events
        .captions()
        .into_iter()
        .filter(|caption| caption.target_status == TargetStatus::Done)
        .map(|caption| caption.line_id)
        .collect()
}

/// Speak one sentence into the n-th microphone and wait for its English text.
fn translated_line(rig: &Rig, microphone: usize) -> String {
    let before = english_lines(rig).len();
    rig.fake.feed(microphone).utterance();
    until("the English line", || english_lines(rig).len() > before);
    english_lines(rig).remove(before)
}

/// Wait for `count` voice states of the line, and give all that it has.
fn voice_of(rig: &Rig, line: &str, count: usize) -> Vec<(VoiceStatus, Option<u32>)> {
    until("the voice events", || {
        rig.events.voice_of(line).len() >= count
    });
    rig.events.voice_of(line)
}

fn states_of(rig: &Rig, line: &str, count: usize) -> Vec<VoiceStatus> {
    voice_of(rig, line, count)
        .into_iter()
        .map(|(state, _)| state)
        .collect()
}

fn wait_written(output: &Headphones, samples: usize) {
    until("the sound reaches the output", || {
        output.written().len() >= samples
    });
}

/// Wait until a whole tick of the player has run after this call.
fn wait_for_ticks(output: &Headphones) {
    let seen = output.looks();
    until("the player ticks", || output.looks() >= seen + 2);
}

/// Time for a wrong event or a wrong call to arrive. A right build cannot fail
/// because this wait was too short.
fn settle() {
    thread::sleep(Duration::from_millis(100));
}

/// Start a session and play its first sentence up to its first sample.
fn playing_sentence(rig: &Rig) -> (String, Headphones) {
    rig.start().unwrap();
    let line = translated_line(rig, 0);
    let output = rig.fake.headphones(0);
    wait_written(&output, SENTENCE_SAMPLES);
    output.take(1);
    voice_of(rig, &line, 2);
    (line, output)
}

/// A playing sentence, a pending one whose voice call is held, and a player
/// thread that is held before its next tick: only the code that ends the
/// session can close the output now.
fn held_mid_speech(rig: &Rig, clock: &PlayerClock) -> (String, Headphones) {
    let (_, output) = playing_sentence(rig);
    rig.fake.voice.hold.hold();
    let waiting = translated_line(rig, 0);
    rig.fake.voice.hold.wait_for_arrival(2);
    let seen = clock.player.hold_from_here();
    clock.player.wait_for_arrival(seen + 1);
    (waiting, output)
}

#[test]
fn start_opens_the_checked_headphones() {
    let rig = Rig::new();
    rig.fake.load_gate.hold();
    thread::scope(|scope| {
        let held = scope.spawn(|| rig.start());
        rig.fake.load_gate.wait_for_arrival(1);
        // Another default output after the check: the checked one is opened.
        *rig.fake.devices.lock().unwrap() = with_default_headphones("Buds");
        rig.fake.load_gate.release();
        held.join().unwrap().unwrap();
    });
    assert_eq!(asked_headphones(&rig), ["Phones"]);
    assert_eq!(
        rig.fake.journal.all(),
        [
            "status Starting",
            "load start",
            "load end",
            "open",
            "open headphones",
            "status Running"
        ]
    );
    // A made sentence reaches that output by itself.
    translated_line(&rig, 0);
    let output = rig.fake.headphones(0);
    wait_written(&output, SENTENCE_SAMPLES);
    assert_eq!(output.written(), vec![0.25; SENTENCE_SAMPLES]);
    assert!(!output.closed());
}

#[test]
fn an_output_that_cannot_open_refuses_start_and_closes_the_microphone() {
    for why in [
        HeadphoneOpenError::DeviceNotFound,
        HeadphoneOpenError::NameNotUnique,
        HeadphoneOpenError::OpenFailed,
    ] {
        let rig = Rig::new();
        *rig.fake.headphone_error.lock().unwrap() = Some(why);
        assert_eq!(refusal(rig.start()), failed(HEADPHONES_FAILED), "{why:?}");
        assert_eq!(rig.events.statuses(), [Starting, Idle]);
        assert_eq!(rig.fake.opened.lock().unwrap().len(), 1);
        assert_eq!(rig.fake.open_captures(), 0, "{why:?}");
        assert!(!active(&rig));
        *rig.fake.headphone_error.lock().unwrap() = None;
        rig.start().unwrap();
    }
}

#[test]
fn a_translated_line_reports_pending_then_started() {
    let clock = Arc::new(ManualClock::default());
    let rig = Rig::timed(Arc::clone(&clock) as Arc<dyn Clock>);
    rig.start().unwrap();
    let line = translated_line(&rig, 0);
    assert_eq!(voice_of(&rig, &line, 1), [PENDING]);
    let output = rig.fake.headphones(0);
    wait_written(&output, SENTENCE_SAMPLES);
    wait_for_ticks(&output);
    assert_eq!(rig.events.voice_of(&line), [PENDING], "no first sound yet");
    clock.set(2_000);
    wait_for_ticks(&output);
    output.take(1);
    assert_eq!(voice_of(&rig, &line, 2), [PENDING, started(2_000)]);

    // The English text goes out before the voice state of its line.
    let events = rig.events.all();
    let english = events
        .iter()
        .position(|sent| matches!(sent, Sent::Caption(c) if c.target_status == TargetStatus::Done));
    let pending = events
        .iter()
        .position(|sent| matches!(sent, Sent::Voice(_)));
    assert!(english.unwrap() < pending.unwrap(), "{events:?}");

    // The first sound adds the voice delays to the latency report.
    until("the voice latency", || {
        latency_events(&rig)
            .iter()
            .any(|latency| latency.voice.is_some())
    });
    assert_eq!(
        latency_events(&rig).last().unwrap().voice,
        Some(LatencyVoice {
            p50_ms: 2_000,
            p95_ms: 2_000
        })
    );
    output.take_all();
    wait_for_ticks(&output);
    assert_eq!(rig.events.voice_of(&line), [PENDING, started(2_000)]);
}

#[test]
fn the_reported_delay_is_within_20_ms() {
    // A tick sees a first sample within half of the tolerance.
    assert!(TICK <= Duration::from_millis(10), "{TICK:?}");
    let clock = Arc::new(ManualClock::default());
    let rig = Rig::timed(Arc::clone(&clock) as Arc<dyn Clock>);
    rig.start().unwrap();
    // The speech ends now.
    clock.set(1_000);
    let line = translated_line(&rig, 0);
    let output = rig.fake.headphones(0);
    wait_written(&output, SENTENCE_SAMPLES);
    // The output takes the first sample between two ticks, at 4420 ms.
    clock.set(4_420);
    wait_for_ticks(&output);
    output.take(1);
    let (state, delay) = voice_of(&rig, &line, 2)[1];
    assert_eq!(state, VoiceStatus::Started);
    let delay = delay.unwrap();
    assert!((3_420..=3_440).contains(&delay), "{delay}");
}

/// One sentence from its end of speech at 1000 ms to its first sound at
/// 3000 ms: what the output got and what the screen got.
fn heard(owner_speaks: bool) -> (Vec<f32>, Vec<(VoiceStatus, Option<u32>)>) {
    let clock = Arc::new(ManualClock::default());
    let rig = Rig::timed(Arc::clone(&clock) as Arc<dyn Clock>);
    let _voice = ReleaseOnDrop(&rig.fake.voice.hold);
    let _recognizer = ReleaseOnDrop(&rig.fake.engines.recognizer_gate);
    let ramp: Vec<f32> = (0..SENTENCE_SAMPLES)
        .map(|n| n as f32 / SENTENCE_SAMPLES as f32)
        .collect();
    rig.fake
        .voice
        .script
        .lock()
        .unwrap()
        .push_back(VoiceScript::Sound(ramp));
    rig.fake.voice.hold.hold();
    rig.start().unwrap();
    clock.set(1_000);
    let line = translated_line(&rig, 0);
    rig.fake.voice.hold.wait_for_arrival(1);
    if owner_speaks {
        // The next sentence ended and waits for the recognizer, and another one
        // goes on.
        rig.fake.engines.recognizer_gate.hold();
        rig.fake.feed(0).utterance();
        rig.fake.engines.recognizer_gate.wait_for_arrival(2);
        rig.fake.feed(0).speech(40);
        until("the speech is read", || rig.fake.feed(0).waiting() == 0);
    }
    rig.fake.voice.hold.release();
    let output = rig.fake.headphones(0);
    wait_written(&output, SENTENCE_SAMPLES);
    clock.set(3_000);
    wait_for_ticks(&output);
    output.take(1);
    let voice = voice_of(&rig, &line, 2);
    (output.written(), voice)
}

#[test]
fn a_sentence_plays_the_same_while_the_owner_speaks() {
    let silent = heard(false);
    assert_eq!(silent.1, [PENDING, started(2_000)]);
    assert_eq!(silent.0.len(), SENTENCE_SAMPLES);
    assert_eq!(heard(true), silent);
}

#[test]
fn a_sentence_without_voice_reads_not_spoken() {
    let rig = Rig::new();
    rig.fake
        .voice
        .script
        .lock()
        .unwrap()
        .extend([VoiceScript::Error, VoiceScript::Error]);
    rig.start().unwrap();
    let failed_line = translated_line(&rig, 0);
    assert_eq!(
        states_of(&rig, &failed_line, 2),
        [VoiceStatus::Pending, VoiceStatus::NotSpoken]
    );
    let next = translated_line(&rig, 0);
    let output = rig.fake.headphones(0);
    wait_written(&output, SENTENCE_SAMPLES);
    output.take(1);
    assert_eq!(
        states_of(&rig, &next, 2),
        [VoiceStatus::Pending, VoiceStatus::Started]
    );
    assert!(rig.events.banners().is_empty());
}

#[test]
fn a_lost_output_warns_once_and_reopens_nothing() {
    use VoiceStatus::{NotSpoken, Pending, Started};
    let rig = Rig::new();
    let _release = ReleaseOnDrop(&rig.fake.voice.hold);
    let (playing, output) = playing_sentence(&rig);
    rig.fake.voice.hold.hold();
    let unmade = translated_line(&rig, 0);
    rig.fake.voice.hold.wait_for_arrival(2);
    output.fail();
    // Both lines read it while the voice call of the second one still runs.
    assert_eq!(states_of(&rig, &playing, 3), [Pending, Started, NotSpoken]);
    assert_eq!(states_of(&rig, &unmade, 2), [Pending, NotSpoken]);
    assert_eq!(voice_calls_returned(&rig), 1);
    wait_for_banner(&rig);
    assert!(output.closed());
    // A line that gets its English text now does not wait for that call.
    let during = translated_line(&rig, 0);
    assert_eq!(states_of(&rig, &during, 2), [Pending, NotSpoken]);
    assert_eq!(voice_calls_returned(&rig), 1);
    rig.fake.voice.hold.release();
    until("the held call returns", || voice_calls_returned(&rig) == 2);
    let later = translated_line(&rig, 0);
    assert_eq!(states_of(&rig, &later, 2), [Pending, NotSpoken]);
    settle();
    assert_eq!(rig.events.banners(), [warning(HEADPHONES_LOST)]);
    assert_eq!(rig.events.voice_of(&playing).len(), 3);
    assert_eq!(rig.events.voice_of(&unmade).len(), 2, "once");
    assert_eq!(rig.events.voice_of(&during).len(), 2, "once");
    assert_eq!(rig.events.voice_of(&later).len(), 2);
    assert_eq!(asked_headphones(&rig), ["Phones"]);
    assert_eq!(output.written().len(), SENTENCE_SAMPLES);
    assert_eq!(rig.events.statuses(), [Starting, Running]);
    assert!(rig.session.is_active());
}

#[test]
fn captions_continue_after_a_lost_output() {
    let rig = Rig::new();
    let (_, output) = playing_sentence(&rig);
    output.fail();
    wait_for_banner(&rig);
    for _ in 0..2 {
        let line = translated_line(&rig, 0);
        assert_eq!(
            states_of(&rig, &line, 2),
            [VoiceStatus::Pending, VoiceStatus::NotSpoken]
        );
    }
    settle();
    let english: Vec<String> = rig
        .events
        .captions()
        .into_iter()
        .filter(|caption| caption.target_status == TargetStatus::Done)
        .map(|caption| caption.target)
        .collect();
    assert_eq!(english, ["en text 1", "en text 2", "en text 3"]);
    assert_eq!(
        rig.fake.voice.call_count(),
        1,
        "no voice call is made after the loss"
    );
    assert_eq!(rig.events.statuses(), [Starting, Running]);
}

#[test]
fn the_next_start_chooses_the_headphones_again() {
    let rig = Rig::new();
    let (_, lost) = playing_sentence(&rig);
    lost.fail();
    wait_for_banner(&rig);
    rig.stop().unwrap();
    *rig.fake.devices.lock().unwrap() = with_default_headphones("Buds");
    rig.start().unwrap();
    assert_eq!(asked_headphones(&rig), ["Phones", "Buds"]);
    let line = translated_line(&rig, 1);
    let output = rig.fake.headphones(1);
    wait_written(&output, SENTENCE_SAMPLES);
    output.take(1);
    assert_eq!(
        states_of(&rig, &line, 2),
        [VoiceStatus::Pending, VoiceStatus::Started]
    );
    assert_eq!(rig.events.banners(), [warning(HEADPHONES_LOST)]);
    assert_eq!(lost.written().len(), SENTENCE_SAMPLES);
}

#[test]
fn a_loss_before_running_is_reported_once_running() {
    let rig = Rig::new();
    rig.fake.next_output_failed.store(true, Ordering::SeqCst);
    rig.start().unwrap();
    wait_for_banner(&rig);
    let line = translated_line(&rig, 0);
    assert_eq!(
        states_of(&rig, &line, 2),
        [VoiceStatus::Pending, VoiceStatus::NotSpoken]
    );
    settle();
    let events = rig.events.all();
    let running = events
        .iter()
        .position(|sent| *sent == Sent::Status(Running));
    let banner = events
        .iter()
        .position(|sent| matches!(sent, Sent::Banner(_)));
    assert!(running.unwrap() < banner.unwrap(), "{events:?}");
    assert_eq!(rig.events.banners(), [warning(HEADPHONES_LOST)]);
    assert_eq!(rig.events.statuses(), [Starting, Running]);
    assert_eq!(rig.fake.voice.call_count(), 0);
    assert!(rig.fake.headphones(0).written().is_empty());
}

#[test]
fn a_default_change_keeps_the_device() {
    let rig = Rig::new();
    rig.start().unwrap();
    let output = rig.fake.headphones(0);
    for devices in [
        with_default_headphones("Buds"),
        with_output(Some(DeviceKind::BuiltInSpeakers)),
    ] {
        *rig.fake.devices.lock().unwrap() = devices;
        rig.session.check_setup();
        let before = output.written().len();
        let line = translated_line(&rig, 0);
        wait_written(&output, before + SENTENCE_SAMPLES);
        output.take_all();
        assert_eq!(
            states_of(&rig, &line, 2),
            [VoiceStatus::Pending, VoiceStatus::Started]
        );
    }
    assert_eq!(asked_headphones(&rig), ["Phones"]);
    assert!(!output.closed());
    assert!(rig.events.banners().is_empty());
}

#[test]
fn a_stopped_voice_warns_once_and_next_start_reloads() {
    use VoiceStatus::{NotSpoken, Pending, Started};
    let rig = Rig::new();
    let first = vec![0.5; SENTENCE_SAMPLES];
    let second = vec![-0.5; SENTENCE_SAMPLES];
    rig.fake.voice.script.lock().unwrap().extend([
        VoiceScript::Sound(first.clone()),
        VoiceScript::Sound(second.clone()),
        VoiceScript::Panic,
    ]);
    // One sentence plays and the next one is ready when the voice stops.
    let (playing, output) = playing_sentence(&rig);
    let ready = translated_line(&rig, 0);
    until("the next sentence is made", || {
        voice_calls_returned(&rig) == 2
    });
    let at_panic = translated_line(&rig, 0);
    assert_eq!(states_of(&rig, &at_panic, 2), [Pending, NotSpoken]);
    let later = translated_line(&rig, 0);
    assert_eq!(states_of(&rig, &later, 2), [Pending, NotSpoken]);
    assert_eq!(output.written(), first, "the ready sentence waits");
    // Both made sentences still play to their end, in order.
    output.take_all();
    wait_written(&output, 2 * SENTENCE_SAMPLES);
    output.take_all();
    assert_eq!(states_of(&rig, &ready, 2), [Pending, Started]);
    assert_eq!(states_of(&rig, &playing, 2), [Pending, Started]);
    assert_eq!(output.written(), [first, second].concat());
    assert!(!output.closed());
    assert_eq!(rig.events.banners(), [warning(VOICE_STOPPED)]);
    assert_eq!(rig.fake.voice.call_count(), 3);
    assert_eq!(rig.events.statuses(), [Starting, Running]);

    rig.stop().unwrap();
    rig.start().unwrap();
    assert_eq!(rig.fake.loads.lock().unwrap().len(), 2);
    translated_line(&rig, 1);
    wait_written(&rig.fake.headphones(1), SENTENCE_SAMPLES);
    assert_eq!(rig.fake.voice.call_count(), 4);
    assert_eq!(rig.events.banners().len(), 1);
}

/// The screen holds one banner, so the later one replaces the earlier one
/// (SPEC, known limits). Each criterion asks for its own banner once.
#[test]
fn a_voice_stop_after_a_lost_output_still_warns() {
    let rig = Rig::new();
    let _release = ReleaseOnDrop(&rig.fake.voice.hold);
    rig.fake.voice.hold.hold();
    rig.start().unwrap();
    let line = translated_line(&rig, 0);
    rig.fake.voice.hold.wait_for_arrival(1);
    rig.fake.headphones(0).fail();
    assert_eq!(
        states_of(&rig, &line, 2),
        [VoiceStatus::Pending, VoiceStatus::NotSpoken]
    );
    wait_for_banner(&rig);
    rig.fake
        .voice
        .script
        .lock()
        .unwrap()
        .push_back(VoiceScript::Panic);
    rig.fake.voice.hold.release();
    until("the second banner", || rig.events.banners().len() == 2);
    settle();
    assert_eq!(
        rig.events.banners(),
        [warning(HEADPHONES_LOST), warning(VOICE_STOPPED)]
    );
    assert_eq!(rig.events.voice_of(&line).len(), 2);
}

/// The end of a panicked player thread does not close the output by itself: the
/// session still holds the closer.
fn wait_closed(output: &Headphones) {
    until("the output of the crashed player closes", || {
        output.closed()
    });
}

#[test]
fn a_crashed_player_closes_the_output_and_reads_not_spoken() {
    use VoiceStatus::{NotSpoken, Pending, Started};
    let rig = Rig::new();
    let _release = ReleaseOnDrop(&rig.fake.voice.hold);
    let (playing, output) = playing_sentence(&rig);
    let made = translated_line(&rig, 0);
    until("the next sentence is made", || {
        voice_calls_returned(&rig) == 2
    });
    rig.fake.voice.hold.hold();
    let unmade = translated_line(&rig, 0);
    rig.fake.voice.hold.wait_for_arrival(3);
    output.panic_at_next_look();
    wait_closed(&output);
    // All three read it while the voice call of the last one still runs.
    assert_eq!(states_of(&rig, &playing, 3), [Pending, Started, NotSpoken]);
    assert_eq!(states_of(&rig, &made, 2), [Pending, NotSpoken]);
    assert_eq!(states_of(&rig, &unmade, 2), [Pending, NotSpoken]);
    wait_for_banner(&rig);
    assert_eq!(voice_calls_returned(&rig), 2);
    // A line that gets its English text now does not wait for that call.
    let during = translated_line(&rig, 0);
    assert_eq!(states_of(&rig, &during, 2), [Pending, NotSpoken]);
    assert_eq!(voice_calls_returned(&rig), 2, "the call still runs");
    rig.fake.voice.hold.release();
    until("the held call returns", || voice_calls_returned(&rig) >= 3);
    let later = translated_line(&rig, 0);
    assert_eq!(states_of(&rig, &later, 2), [Pending, NotSpoken]);
    settle();
    assert_eq!(
        rig.fake.voice.call_count(),
        3,
        "no voice call is made after the crash"
    );
    assert_eq!(rig.events.banners(), [warning(VOICE_STOPPED)]);
    assert_eq!(rig.events.voice_of(&playing).len(), 3);
    for line in [made, unmade, during, later] {
        assert_eq!(rig.events.voice_of(&line).len(), 2, "once");
    }
    assert_eq!(output.written().len(), SENTENCE_SAMPLES);
    assert_eq!(asked_headphones(&rig), ["Phones"]);
    assert_eq!(rig.events.statuses(), [Starting, Running]);
    assert!(rig.session.is_active());
}

#[test]
fn a_crashed_player_keeps_the_delay_of_a_sentence_that_ended() {
    use VoiceStatus::{NotSpoken, Pending, Started};
    // `at_once`: one tick sees the first sound and the end of the sentence, and
    // writes the next one.
    for at_once in [false, true] {
        let rig = Rig::new();
        let _release = ReleaseOnDrop(&rig.fake.voice.hold);
        rig.start().unwrap();
        let ended = translated_line(&rig, 0);
        let output = rig.fake.headphones(0);
        wait_written(&output, SENTENCE_SAMPLES);
        if !at_once {
            output.take(1);
            voice_of(&rig, &ended, 2);
        }
        let next = translated_line(&rig, 0);
        until("the next sentence is made", || {
            voice_calls_returned(&rig) == 2
        });
        // The third call starts after the next sentence was handed over.
        rig.fake.voice.hold.hold();
        translated_line(&rig, 0);
        rig.fake.voice.hold.wait_for_arrival(3);
        wait_for_ticks(&output);
        output.take_all();
        wait_written(&output, 2 * SENTENCE_SAMPLES);
        output.panic_at_next_look();
        wait_closed(&output);
        assert_eq!(states_of(&rig, &next, 2), [Pending, NotSpoken], "{at_once}");
        wait_for_banner(&rig);
        assert_eq!(
            states_of(&rig, &ended, 2),
            [Pending, Started],
            "at once: {at_once}"
        );
    }
}

#[test]
fn a_crashed_player_keeps_the_delay_of_a_sentence_taken_after_its_last_reading() {
    use VoiceStatus::{Pending, Started};
    let rig = Rig::new();
    let (line, output) = playing_sentence(&rig);
    output.take_all_and_panic_at_next_look();
    wait_closed(&output);
    wait_for_banner(&rig);
    assert_eq!(states_of(&rig, &line, 2), [Pending, Started]);
}

#[test]
fn a_crashed_player_cuts_a_sentence_that_is_written_in_parts() {
    use VoiceStatus::{NotSpoken, Pending, Started};
    let rig = Rig::new();
    rig.start().unwrap();
    let output = rig.fake.headphones(0);
    output.accept_at_most(SENTENCE_SAMPLES / 4);
    let line = translated_line(&rig, 0);
    wait_written(&output, SENTENCE_SAMPLES);
    // The device is past the length of the last part and short of the end.
    output.take(SENTENCE_SAMPLES - 1);
    voice_of(&rig, &line, 2);
    output.panic_at_next_look();
    wait_closed(&output);
    assert_eq!(states_of(&rig, &line, 3), [Pending, Started, NotSpoken]);
}

#[test]
fn a_crashed_player_warns_once_and_the_next_start_speaks() {
    use VoiceStatus::{NotSpoken, Pending, Started};
    // The voice engine stops too, before or after the player.
    for engine_first in [false, true] {
        let rig = Rig::new();
        let _release = ReleaseOnDrop(&rig.fake.voice.hold);
        rig.fake
            .voice
            .script
            .lock()
            .unwrap()
            .push_back(VoiceScript::Panic);
        if !engine_first {
            rig.fake.voice.hold.hold();
        }
        rig.start().unwrap();
        let line = translated_line(&rig, 0);
        rig.fake.voice.hold.wait_for_arrival(1);
        if engine_first {
            wait_for_banner(&rig);
        }
        let output = rig.fake.headphones(0);
        output.panic_at_next_look();
        wait_closed(&output);
        wait_for_banner(&rig);
        rig.fake.voice.hold.release();
        until("the voice call returns", || voice_calls_returned(&rig) == 1);
        settle();
        assert_eq!(
            rig.events.banners(),
            [warning(VOICE_STOPPED)],
            "engine first: {engine_first}"
        );
        assert_eq!(states_of(&rig, &line, 2), [Pending, NotSpoken]);

        rig.stop().unwrap();
        rig.start().unwrap();
        let next = translated_line(&rig, 1);
        let output = rig.fake.headphones(1);
        wait_written(&output, SENTENCE_SAMPLES);
        output.take(1);
        assert_eq!(states_of(&rig, &next, 2), [Pending, Started]);
        assert_eq!(rig.events.banners().len(), 1);
    }

    // A player that panics after the end of its session reports nothing.
    let clock = Arc::new(PlayerClock::default());
    let rig = Rig::timed(Arc::clone(&clock) as Arc<dyn Clock>);
    let _voice = ReleaseOnDrop(&rig.fake.voice.hold);
    let _player = ReleaseOnDrop(&clock.player);
    held_mid_speech(&rig, &clock);
    rig.stop().unwrap();
    let at_end = rig.events.all();
    clock.player_panics.store(true, Ordering::SeqCst);
    clock.player.release();
    until("the old player panics", || {
        !clock.player_panics.load(Ordering::SeqCst)
    });
    settle();
    assert_eq!(rig.events.all(), at_end);
}

#[test]
fn a_panic_during_a_report_still_reads_not_spoken() {
    use VoiceStatus::{NotSpoken, Pending, Started};
    // `at_once`: the sentence also ends in the tick of its first sound.
    for (during, at_once) in [
        (ReportPanic::Voice(Started), false),
        (ReportPanic::Voice(Started), true),
        // The first report of a lost output.
        (ReportPanic::Voice(NotSpoken), false),
        // Sent while the chain holds its gate.
        (ReportPanic::Latency, false),
    ] {
        let rig = Rig::new();
        let _release = ReleaseOnDrop(&rig.fake.voice.hold);
        rig.start().unwrap();
        let first = translated_line(&rig, 0);
        let output = rig.fake.headphones(0);
        wait_written(&output, SENTENCE_SAMPLES);
        rig.fake.voice.hold.hold();
        let waiting = [translated_line(&rig, 0), translated_line(&rig, 0)];
        rig.fake.voice.hold.wait_for_arrival(2);
        rig.events.panic_at(during);
        output.take(if at_once { SENTENCE_SAMPLES } else { 1 });
        if during == ReportPanic::Voice(NotSpoken) {
            voice_of(&rig, &first, 2);
            output.fail();
        }
        let first_states: &[VoiceStatus] = if during == ReportPanic::Voice(Started) {
            &[Pending, NotSpoken]
        } else {
            &[Pending, Started, NotSpoken]
        };
        for line in &waiting {
            assert_eq!(states_of(&rig, line, 2), [Pending, NotSpoken], "{during:?}");
        }
        assert_eq!(
            states_of(&rig, &first, first_states.len()),
            first_states,
            "{during:?}"
        );
        wait_for_banner(&rig);
        assert!(output.closed(), "{during:?}");
        // Captions, translation and the stop still work.
        rig.fake.voice.hold.release();
        let later = translated_line(&rig, 0);
        assert_eq!(states_of(&rig, &later, 2), [Pending, NotSpoken]);
        settle();
        assert_eq!(rig.events.banners(), [warning(VOICE_STOPPED)], "{during:?}");
        rig.stop().unwrap();
        assert_eq!(rig.events.statuses(), [Starting, Running, Idle]);
    }
}

#[test]
fn stop_closes_the_output_before_it_returns() {
    let clock = Arc::new(PlayerClock::default());
    let rig = Rig::timed(Arc::clone(&clock) as Arc<dyn Clock>);
    let _voice = ReleaseOnDrop(&rig.fake.voice.hold);
    let _player = ReleaseOnDrop(&clock.player);
    let (_, output) = held_mid_speech(&rig, &clock);
    assert!(!output.closed());
    rig.stop().unwrap();
    assert!(output.closed(), "closed before the stop returns");
    assert_eq!(
        voice_calls_returned(&rig),
        1,
        "the stop does not wait for the voice call"
    );
    assert_eq!(output.written().len(), SENTENCE_SAMPLES);
}

#[test]
fn no_voice_event_follows_the_end() {
    for by_itself in [false, true] {
        let rig = Rig::new();
        let _release = ReleaseOnDrop(&rig.fake.voice.hold);
        let (playing, output) = playing_sentence(&rig);
        rig.fake.voice.hold.hold();
        let waiting = translated_line(&rig, 0);
        rig.fake.voice.hold.wait_for_arrival(2);
        if by_itself {
            rig.fake.feed(0).fail();
            wait_for_banner(&rig);
        } else {
            rig.stop().unwrap();
        }
        let at_end = rig.events.all();
        assert_eq!(rig.events.statuses().last(), Some(&Idle));
        // Whatever could still report happens now.
        output.take_all();
        rig.fake.voice.hold.release();
        until("the held call returns", || voice_calls_returned(&rig) == 2);
        settle();
        assert_eq!(rig.events.all(), at_end, "by itself: {by_itself}");
        assert_eq!(rig.events.voice_of(&playing).len(), 2);
        assert_eq!(rig.events.voice_of(&waiting), [PENDING]);
    }
}

#[test]
fn a_session_that_ends_by_itself_closes_the_output_before_idle() {
    for failure in ["source", "detector"] {
        let clock = Arc::new(PlayerClock::default());
        let rig = Rig::timed(Arc::clone(&clock) as Arc<dyn Clock>);
        let _voice = ReleaseOnDrop(&rig.fake.voice.hold);
        let _player = ReleaseOnDrop(&clock.player);
        let (_, output) = held_mid_speech(&rig, &clock);
        if failure == "source" {
            rig.fake.feed(0).fail();
            // The time of the next check of the source.
            clock.now.set(1_000);
        } else {
            *rig.fake.engines.detector.lock().unwrap() = Mode::Fail;
            rig.fake.feed(0).utterance();
        }
        wait_for_banner(&rig);
        let journal = rig.fake.journal.all();
        let at = |entry: &str| journal.iter().position(|seen| seen == entry);
        let closed = at("headphones closed").expect("the output is closed");
        assert!(
            closed < at("status Idle").unwrap(),
            "{failure}: {journal:?}"
        );
        assert!(output.closed());
    }
}

/// The page-load handler (`navigation.rs`) stops an active session with this
/// call and returns after it.
#[test]
fn a_page_load_closes_the_output() {
    let clock = Arc::new(PlayerClock::default());
    let rig = Rig::timed(Arc::clone(&clock) as Arc<dyn Clock>);
    let _voice = ReleaseOnDrop(&rig.fake.voice.hold);
    let _player = ReleaseOnDrop(&clock.player);
    let (waiting, output) = held_mid_speech(&rig, &clock);
    assert!(rig.session.is_active());
    rig.session.stop(&rig.events).unwrap();
    assert!(output.closed());
    assert_eq!(rig.fake.open_captures(), 0);
    clock.player.release();
    rig.fake.voice.hold.release();
    until("the held call returns", || voice_calls_returned(&rig) == 2);
    settle();
    assert_eq!(output.written().len(), SENTENCE_SAMPLES);
    assert_eq!(rig.events.voice_of(&waiting), [PENDING]);
}

#[test]
fn a_start_that_fails_or_stops_after_the_output_opened_closes_it() {
    // Stopped while the output opens.
    let rig = Rig::new();
    rig.fake.headphone_gate.hold();
    thread::scope(|scope| {
        let _release = ReleaseOnDrop(&rig.fake.headphone_gate);
        let held = scope.spawn(|| rig.start());
        rig.fake.headphone_gate.wait_for_arrival(1);
        rig.stop().unwrap();
        rig.fake.headphone_gate.release();
        assert_eq!(refusal(held.join().unwrap()).0, ErrorCode::NoMeeting);
    });
    assert!(rig.fake.headphones(0).closed(), "stopped");
    assert_eq!(rig.fake.open_captures(), 0);
    assert!(!rig.events.statuses().contains(&Running));

    // Fails after the output opened: the first reading of the clock is in the
    // start of the chain.
    let clock = Arc::new(PlayerClock::default());
    let rig = Rig::timed(Arc::clone(&clock) as Arc<dyn Clock>);
    clock.panic_once.store(true, Ordering::SeqCst);
    let start = panic::catch_unwind(AssertUnwindSafe(|| rig.start()));
    assert!(start.is_err());
    assert!(rig.fake.headphones(0).closed(), "failed");
    assert!(!active(&rig));
    assert_eq!(rig.events.statuses(), [Starting, Idle]);
    rig.start().unwrap();
    assert!(!rig.fake.headphones(1).closed());
}
