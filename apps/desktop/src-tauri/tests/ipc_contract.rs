//! Each shared fixture in `fixtures/ipc/` deserializes into its Rust DTO and
//! serializes back to the same JSON value. The UI contract test reads the same
//! files, so a change to a shape breaks both sides.

// Test helpers outside #[test] functions may unwrap and expect.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::PathBuf;

use interlo_desktop::commands::meeting::{apply_mute, begin_meeting, end_meeting, MeetingState};
use interlo_desktop::commands::models::{
    check_download_request, request_cancel_download, request_download_with,
};
use interlo_desktop::commands::settings::validate_setting;
use interlo_desktop::commands::start_checks::{
    failed_checks, AudioFacts, OutputDevice, StartCheck,
};
use interlo_desktop::events::{
    BannerEvent, CaptionEvent, LatencyEvent, LatencyTarget, LatencyVoice, ModelProgressState,
    ModelsProgressEvent, StatusEvent, TargetStatus, VoiceEvent, VoiceStatus, MEETING_VOICE,
    MODELS_PROGRESS,
};
use interlo_desktop::ipc::{
    AddNoteArgs, AppSettings, CancelModelDownloadArgs, CorrectLineArgs, CorrectedLine,
    DownloadModelArgs, ErrorCode, IpcError, MeetingHandle, MeetingMode, MeetingSummary, ModelInfo,
    Note, RevertLineCorrectionArgs, SetMuteArgs, SetSettingArgs, SetupGroup, SetupStatus,
    StartMeetingArgs, TestPhrase,
};
use model_store::DownloadRegistry;
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;

fn fixture(name: &str) -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../fixtures/ipc")
        .join(name);
    let text = fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("parse {}: {e}", path.display()))
}

/// Deserialize the fixture into `T`, serialize it back and compare the values.
fn round_trip<T: DeserializeOwned + Serialize>(name: &str) -> T {
    let expected = fixture(name);
    let dto: T = serde_json::from_value(expected.clone())
        .unwrap_or_else(|e| panic!("{name} does not fit its DTO: {e}"));
    let actual = serde_json::to_value(&dto).expect("serialize");
    assert_eq!(actual, expected, "{name} changed in the round trip");
    dto
}

#[test]
fn setup_status_round_trips() {
    let status: SetupStatus = round_trip("setup_status.json");
    assert_eq!(status.items.len(), 8);
    assert!(!status.can_start);
    assert_eq!(
        status.missing_groups,
        ["Microphone", "Meeting audio", "Models"]
    );
}

#[test]
fn setup_status_fixture_derived_fields_match_from_items() {
    let status: SetupStatus = round_trip("setup_status.json");
    let derived = SetupStatus::from_items(status.items.clone());
    assert_eq!(status.can_start, derived.can_start);
    assert_eq!(status.missing_groups, derived.missing_groups);
    assert_eq!(status.can_start, status.missing_groups.is_empty());
}

#[test]
fn model_ids_equal_the_setup_item_ids_of_the_models() {
    let models: Vec<ModelInfo> = round_trip("model_info_list.json");
    let status: SetupStatus = round_trip("setup_status.json");
    let setup_model_ids: Vec<String> = status
        .items
        .iter()
        .filter(|i| i.group == SetupGroup::Models)
        .map(|i| {
            serde_json::to_value(i.id)
                .unwrap()
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect();
    let model_ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(model_ids, setup_model_ids);
}

#[test]
fn list_fixtures_are_newest_first() {
    let meetings: Vec<MeetingSummary> = round_trip("meeting_summary_list.json");
    assert!(meetings
        .windows(2)
        .all(|w| w[0].started_at_ms > w[1].started_at_ms));
    let notes: Vec<Note> = round_trip("note_list.json");
    assert!(notes
        .windows(2)
        .all(|w| w[0].created_at_ms > w[1].created_at_ms));
}

#[test]
fn ipc_error_setup_incomplete_round_trips() {
    let err: IpcError = round_trip("ipc_error_setup_incomplete.json");
    assert_eq!(err.code, ErrorCode::SetupIncomplete);
}

#[test]
fn model_info_list_round_trips() {
    let models: Vec<ModelInfo> = round_trip("model_info_list.json");
    assert_eq!(models.len(), 4);
    let tr = models.iter().find(|m| m.id == "tr").unwrap();
    assert!(tr.non_commercial);
    assert_eq!(
        tr.licence,
        "Apache-2.0. Training data is CC BY-NC-SA: non-commercial use only"
    );
    assert!(models.iter().filter(|m| m.non_commercial).count() == 1);
    assert!(models.iter().all(|m| !m.licence.trim().is_empty()));
}

#[test]
fn model_info_requires_licence_and_non_commercial() {
    use serde_json::json;
    let base = json!({ "id": "sr", "name": "n", "sizeBytes": 1, "state": "ok" });
    assert!(serde_json::from_value::<ModelInfo>(base.clone()).is_err());
    let mut only_licence = base.clone();
    only_licence["licence"] = json!("See NOTICE");
    assert!(serde_json::from_value::<ModelInfo>(only_licence).is_err());
    let mut full = base;
    full["licence"] = json!("See NOTICE");
    full["nonCommercial"] = json!(false);
    assert!(serde_json::from_value::<ModelInfo>(full).is_ok());
}

#[test]
fn model_info_list_fixture_keeps_the_licence_fields() {
    // The shell's sample rows are compared with this fixture in the unit tests of
    // `commands::models`; a default build has no sample rows to compare.
    let fixture_models: Vec<ModelInfo> = round_trip("model_info_list.json");
    assert!(!fixture_models.is_empty());
    assert!(fixture_models.iter().all(|m| !m.licence.is_empty()));
}

#[test]
fn meeting_summary_list_round_trips() {
    let meetings: Vec<MeetingSummary> = round_trip("meeting_summary_list.json");
    assert_eq!(meetings.len(), 4);
}

#[test]
fn app_settings_round_trips() {
    let settings: AppSettings = round_trip("app_settings.json");
    assert_eq!(settings.auto_delete_days, None);
}

#[test]
fn note_round_trips() {
    let note: Note = round_trip("note.json");
    assert_eq!(note.tag.as_deref(), Some("work"));
}

#[test]
fn start_meeting_result_round_trips() {
    let handle: MeetingHandle = round_trip("start_meeting_result.json");
    assert_eq!(handle.meeting_id, "m-005");
}

#[test]
fn test_phrase_result_round_trips() {
    let answer: TestPhrase = round_trip("test_phrase_result.json");
    assert_eq!(answer.duration_ms, 4200);
}

#[test]
fn caption_event_round_trips() {
    let event: CaptionEvent = round_trip("events/caption.json");
    assert!(event.is_final);
    assert_eq!(event.target_status, TargetStatus::Done);
    assert_eq!(event.target_delay_ms, Some(1200));
}

#[test]
fn a_caption_without_its_delay_does_not_fit_the_event() {
    let mut value = fixture("events/caption.json");
    value.as_object_mut().unwrap().remove("delayMs");
    assert!(serde_json::from_value::<CaptionEvent>(value).is_err());
}

#[test]
fn latency_event_round_trips() {
    let event: LatencyEvent = round_trip("events/latency.json");
    assert_eq!((event.p50_ms, event.p95_ms), (820, 1450));
    assert_eq!(
        event.target,
        Some(LatencyTarget {
            p50_ms: 900,
            p95_ms: 1800
        })
    );
    assert_eq!(
        event.voice,
        Some(LatencyVoice {
            p50_ms: 3100,
            p95_ms: 5200
        })
    );
    // Before the first sound the key is there and holds null.
    let silent = serialized(&LatencyEvent {
        voice: None,
        ..event
    });
    assert_eq!(silent.as_object().unwrap().get("voice"), Some(&Value::Null));
}

#[test]
fn voice_event_round_trips() {
    let event: VoiceEvent = round_trip("events/voice.json");
    assert_eq!(
        event,
        VoiceEvent {
            line_id: "line-7".to_string(),
            status: VoiceStatus::Started,
            delay_ms: Some(3420),
        }
    );
    for (status, wire) in [
        (VoiceStatus::Pending, "pending"),
        (VoiceStatus::Started, "started"),
        (VoiceStatus::NotSpoken, "notSpoken"),
    ] {
        let event = VoiceEvent {
            line_id: "line-1".to_string(),
            status,
            delay_ms: None,
        };
        // The delay key is always there, also without a delay.
        assert_eq!(
            serialized(&event),
            serde_json::json!({ "lineId": "line-1", "status": wire, "delayMs": null })
        );
    }
    assert_eq!(MEETING_VOICE, "meeting://voice");
}

#[test]
fn status_event_round_trips() {
    let _event: StatusEvent = round_trip("events/status.json");
}

#[test]
fn banner_event_round_trips() {
    let _event: BannerEvent = round_trip("events/banner.json");
}

#[test]
fn models_progress_event_round_trips() {
    let event: ModelsProgressEvent = round_trip("events/models_progress.json");
    assert_eq!(event.id, "tr");
    assert_eq!(event.state, ModelProgressState::Downloading);
    assert_eq!(
        (event.received_bytes, event.total_bytes),
        (123_456_789, 310_000_000)
    );
    assert_eq!(MODELS_PROGRESS, "models://progress");
}

#[test]
fn models_progress_states_are_the_four_wire_names() {
    use serde_json::json;
    for state in ["downloading", "verifying", "ok", "error"] {
        let value = json!({ "id": "sr", "receivedBytes": 0, "totalBytes": 1, "state": state });
        let event: ModelsProgressEvent = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(&event).unwrap(), value);
    }
    let bad = json!({ "id": "sr", "receivedBytes": 0, "totalBytes": 1, "state": "missing" });
    assert!(serde_json::from_value::<ModelsProgressEvent>(bad).is_err());
}

#[test]
fn note_list_round_trips() {
    let notes: Vec<Note> = round_trip("note_list.json");
    assert_eq!(notes.len(), 2);
}

#[test]
fn every_error_code_has_a_fixture() {
    let cases = [
        (
            "ipc_error_setup_incomplete.json",
            ErrorCode::SetupIncomplete,
        ),
        ("ipc_error_not_implemented.json", ErrorCode::NotImplemented),
        ("ipc_error_meeting_running.json", ErrorCode::MeetingRunning),
        ("ipc_error_no_meeting.json", ErrorCode::NoMeeting),
        ("ipc_error_invalid_input.json", ErrorCode::InvalidInput),
        ("ipc_error_start_failed.json", ErrorCode::StartFailed),
        (
            "ipc_error_start_check_failed.json",
            ErrorCode::StartCheckFailed,
        ),
        ("ipc_error_no_headphones.json", ErrorCode::StartCheckFailed),
    ];
    for (name, code) in cases {
        let err: IpcError = round_trip(name);
        assert_eq!(err.code, code, "{name}");
    }
}

fn serialized<T: Serialize>(value: &T) -> Value {
    serde_json::to_value(value).unwrap()
}

#[test]
fn error_fixtures_equal_the_errors_the_commands_return() {
    let state = MeetingState::default();
    let status = SetupStatus::from_items(Vec::new());
    let no_meeting = end_meeting(&state).unwrap_err();
    assert_eq!(
        serialized(&no_meeting),
        fixture("ipc_error_no_meeting.json")
    );

    let ready: SetupStatus = serde_json::from_value(fixture("setup_status.json")).unwrap();
    let mut items = ready.items;
    for item in &mut items {
        item.state = interlo_desktop::ipc::SetupState::Ok;
    }
    let ready = SetupStatus::from_items(items);
    begin_meeting(&state, &ready, &[], MeetingMode::Both, "m-1".into()).unwrap();
    let running = begin_meeting(&state, &ready, &[], MeetingMode::Both, "m-2".into()).unwrap_err();
    assert_eq!(
        serialized(&running),
        fixture("ipc_error_meeting_running.json")
    );

    let blocked = begin_meeting(
        &MeetingState::default(),
        &status,
        &[],
        MeetingMode::Both,
        "m".into(),
    )
    .unwrap_err();
    assert_eq!(blocked.code, ErrorCode::SetupIncomplete);

    let unchecked = begin_meeting(
        &MeetingState::default(),
        &ready,
        &[StartCheck::Headphones, StartCheck::MeetingMic],
        MeetingMode::Both,
        "m".into(),
    )
    .unwrap_err();
    assert_eq!(
        serialized(&unchecked),
        fixture("ipc_error_start_check_failed.json")
    );

    // A confirmed download stops at the downloader stub until M1-04.4 fills it. This line pins
    // the fixture's shape only; the unit test `a_confirmed_download_still_stops_at_the_missing_downloader`
    // compares the error of the real flow to the same fixture.
    let download = IpcError::not_implemented("Model download");
    assert_eq!(
        serialized(&download),
        fixture("ipc_error_not_implemented.json")
    );

    let licence = check_download_request("enV", false).unwrap_err();
    assert_eq!(
        serialized(&licence),
        fixture("ipc_error_licence_not_accepted.json")
    );

    // A pack that is downloading refuses a second download before any dialog.
    let registry = DownloadRegistry::default();
    let _running = registry.begin("voice").unwrap();
    let again = request_download_with(
        "enV",
        true,
        &registry,
        std::path::Path::new("unused"),
        &|| false,
        |_| panic!("no dialog for a pack that is downloading"),
        |_| Ok(()),
    )
    .unwrap_err();
    assert_eq!(
        serialized(&again),
        fixture("ipc_error_already_downloading.json")
    );

    let invalid = validate_setting("autoDeleteDays", &serde_json::json!(0)).unwrap_err();
    assert_eq!(
        serialized(&invalid),
        fixture("ipc_error_invalid_input.json")
    );
}

#[test]
fn set_mute_args_fixture_fits_the_rust_arguments() {
    let args: SetMuteArgs = round_trip("args/set_mute.json");
    assert!(args.muted);
    assert_eq!(
        apply_mute(&MeetingState::default(), &args)
            .unwrap_err()
            .code,
        ErrorCode::NoMeeting
    );
}

/// Fixed facts for this test: headphones, capture and voice on separate devices.
struct HeadphonesOnSeparateDevices;

impl AudioFacts for HeadphonesOnSeparateDevices {
    fn output_device(&self) -> OutputDevice {
        OutputDevice::Headphones
    }

    fn capture_and_voice_share_device(&self) -> bool {
        false
    }
}

#[test]
fn start_meeting_args_fixture_fits_the_rust_arguments() {
    let args: StartMeetingArgs = round_trip("args/start_meeting.json");
    assert_eq!(args.mode, "both");
    assert_eq!(args.meeting_app_id, "sample-meeting-app");
    assert!(args.checks.headphones_confirmed && args.checks.meeting_mic_confirmed);
    assert!(failed_checks(&args, &HeadphonesOnSeparateDevices).is_empty());
}

#[test]
fn add_note_args_fixture_fits_the_rust_arguments() {
    let args: AddNoteArgs = round_trip("args/add_note.json");
    assert_eq!(args.tag.as_deref(), Some("work"));
}

#[test]
fn set_setting_args_fixture_fits_the_rust_arguments() {
    let args: SetSettingArgs = round_trip("args/set_setting.json");
    assert!(validate_setting(&args.key, &args.value).is_ok());
}

#[test]
fn download_model_args_fixture_fits_the_rust_arguments() {
    let args: DownloadModelArgs = round_trip("args/download_model.json");
    assert!(args.licence_accepted);
    assert_eq!(
        check_download_request(&args.id, args.licence_accepted)
            .unwrap()
            .id,
        args.id
    );
}

#[test]
fn cancel_model_download_args_fixture_fits_the_rust_arguments() {
    let args: CancelModelDownloadArgs = round_trip("args/cancel_model_download.json");
    let registry = DownloadRegistry::default();
    assert_eq!(request_cancel_download(&args.id, &registry), Ok(()));
    assert_eq!(
        request_cancel_download("nope", &registry).unwrap_err().code,
        ErrorCode::InvalidInput
    );
}

#[test]
fn a_renamed_or_extra_argument_does_not_fit_the_rust_arguments() {
    use serde_json::json;
    assert!(serde_json::from_value::<SetMuteArgs>(json!({ "dir": "out", "muted": true })).is_err());
    assert!(serde_json::from_value::<SetMuteArgs>(json!({ "direction": "out" })).is_err());
    let checks = json!({ "headphonesConfirmed": true, "meetingMicConfirmed": true });
    assert!(serde_json::from_value::<StartMeetingArgs>(
        json!({ "mode": "both", "meetingAppId": "a", "checks": checks, "x": 1 })
    )
    .is_err());
    assert!(serde_json::from_value::<StartMeetingArgs>(json!({ "mode": "both" })).is_err());
    assert!(serde_json::from_value::<StartMeetingArgs>(
        json!({ "mode": "both", "meetingApp": "a", "checks": checks })
    )
    .is_err());
    assert!(serde_json::from_value::<AddNoteArgs>(json!({ "body": "a", "tag": null })).is_err());
    assert!(serde_json::from_value::<SetSettingArgs>(json!({ "name": "a", "value": 1 })).is_err());
    assert!(serde_json::from_value::<DownloadModelArgs>(json!({ "model": "sr" })).is_err());
    assert!(serde_json::from_value::<DownloadModelArgs>(json!({ "id": "sr" })).is_err());
    assert!(serde_json::from_value::<DownloadModelArgs>(
        json!({ "id": "sr", "licenceAccepted": true, "url": "x" })
    )
    .is_err());
    assert!(
        serde_json::from_value::<CancelModelDownloadArgs>(json!({ "id": "sr", "x": 1 })).is_err()
    );
    assert!(serde_json::from_value::<CancelModelDownloadArgs>(json!({})).is_err());
}

// ---- caption corrections (TASK-281) ----

#[test]
fn corrected_line_fixture_fits_the_rust_result() {
    let dto: CorrectedLine = round_trip("corrected_line.json");

    assert_eq!(dto.line_id, "u-007");
    assert_eq!(dto.text, "Ann owns the release.");
}

#[test]
fn correction_args_fixtures_fit_the_rust_arguments() {
    let correct: CorrectLineArgs = round_trip("args/correct_line.json");
    let revert: RevertLineCorrectionArgs = round_trip("args/revert_line_correction.json");

    assert_eq!(correct.meeting_id, revert.meeting_id);
    assert_eq!(correct.line_id, revert.line_id);
}

#[test]
fn correction_args_reject_unknown_and_missing_keys() {
    for bad in [
        serde_json::json!({ "meetingId": "m1", "lineId": "u1" }),
        serde_json::json!({ "meetingId": "m1", "lineId": "u1", "text": "x", "x": 1 }),
        serde_json::json!({ "meetingId": 1, "lineId": "u1", "text": "x" }),
    ] {
        assert!(
            serde_json::from_value::<CorrectLineArgs>(bad.clone()).is_err(),
            "{bad}"
        );
    }
    assert!(serde_json::from_value::<RevertLineCorrectionArgs>(
        serde_json::json!({ "meetingId": "m1", "lineId": "u1", "text": "x" })
    )
    .is_err());
}

#[test]
fn a_debug_print_of_a_correction_never_holds_the_text() {
    let line: CorrectedLine = round_trip("corrected_line.json");
    let args: CorrectLineArgs = round_trip("args/correct_line.json");

    assert!(!format!("{line:?}").contains(&line.text));
    assert!(!format!("{args:?}").contains(&args.text));
}

fn contract_text() -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../docs/ipc-contract.md");
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

/// The row of the command table that starts with `| <command> |`.
fn command_row(doc: &str, command: &str) -> String {
    let start = format!("| {command} |");
    doc.lines()
        .find(|l| l.starts_with(&start))
        .unwrap_or_else(|| panic!("no row for {command}"))
        .to_string()
}

#[test]
fn contract_lists_both_commands() {
    let doc = contract_text();

    let correct = command_row(&doc, "correct_line");
    assert!(
        correct.contains("`{ meetingId, lineId, text }`"),
        "{correct}"
    );
    assert!(
        correct.contains("`{ lineId, text, createdAtMs }`"),
        "{correct}"
    );
    for code in ["INVALID_INPUT", "MEETING_RUNNING", "NOT_IMPLEMENTED"] {
        assert!(correct.contains(code), "{code}: {correct}");
    }

    let revert = command_row(&doc, "revert_line_correction");
    assert!(revert.contains("`{ meetingId, lineId }`"), "{revert}");
    for code in ["INVALID_INPUT", "MEETING_RUNNING", "NOT_IMPLEMENTED"] {
        assert!(revert.contains(code), "{code}: {revert}");
    }
}

#[test]
fn contract_states_the_export_rule() {
    let doc = contract_text();

    assert!(
        doc.contains(
            "An export uses the effective text of a line and does not carry the original text."
        ),
        "the export rule is missing"
    );
}

#[test]
fn ipc_contract_doc_states_the_batching_rule() {
    // Line wraps are not part of the rule.
    let doc = contract_text()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let window = interlo_desktop::events::CAPTION_WINDOW_MS;

    assert!(
        !doc.contains("is not batched"),
        "the old line says that captions are not batched"
    );
    for needed in [
        "`meeting://caption` is batched".to_string(),
        format!("one batch per {window} ms"),
        "`CAPTION_WINDOW_MS`".to_string(),
        "one event per `lineId`".to_string(),
        // The whole sentence: "before `idle`" also stands in another rule.
        "Queued captions go out before any voice, latency or banner event and before `idle`; \
         no caption follows a stop."
            .to_string(),
        "Transcript is not being saved.".to_string(),
    ] {
        assert!(doc.contains(&needed), "ipc-contract.md lacks: {needed}");
    }
    assert_eq!(
        interlo_desktop::session::feed::JOURNAL_WARNING,
        "Transcript is not being saved."
    );
}
