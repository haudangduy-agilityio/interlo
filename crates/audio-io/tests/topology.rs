// Helpers outside #[test] functions use unwrap, so enable these clippy allowances.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use audio_io::{
    plan_topology, AudioPlan, AudioRole, CaptureMethod, ChosenDevices, DeviceInfo, DeviceKind,
    MeetingMode, ProblemClass, RoutingProblem, TopologyError, TopologyFacts, Transport,
};

fn device(id: &str, kind: DeviceKind, input: u32, output: u32, transport: Transport) -> DeviceInfo {
    DeviceInfo::new(id, id, kind)
        .with_channels(input, output)
        .with_transport(transport)
}

fn mic() -> DeviceInfo {
    device("mic", DeviceKind::Microphone, 1, 0, Transport::BuiltIn).with_defaults(true, false)
}

fn phones() -> DeviceInfo {
    device("phones", DeviceKind::Headphones, 0, 2, Transport::BuiltIn).with_defaults(false, true)
}

fn speakers() -> DeviceInfo {
    device(
        "speakers",
        DeviceKind::BuiltInSpeakers,
        0,
        2,
        Transport::BuiltIn,
    )
}

fn display() -> DeviceInfo {
    device("display", DeviceKind::Other, 0, 2, Transport::Display)
}

fn v2(id: &str) -> DeviceInfo {
    device(id, DeviceKind::VirtualInput2ch, 2, 2, Transport::Virtual)
}

fn v16(id: &str) -> DeviceInfo {
    device(
        id,
        DeviceKind::VirtualOutput16ch,
        16,
        16,
        Transport::Virtual,
    )
}

fn usb_phones(id: &str) -> DeviceInfo {
    device(id, DeviceKind::Headphones, 0, 2, Transport::Usb)
}

fn usb_mic(id: &str) -> DeviceInfo {
    device(id, DeviceKind::Microphone, 1, 0, Transport::Usb)
}

fn facts<'a>(devices: &'a [DeviceInfo], mode: MeetingMode, tap: bool) -> TopologyFacts<'a> {
    TopologyFacts {
        devices,
        tap_available: tap,
        app_id: "meeting.app",
        mode,
        chosen: ChosenDevices::default(),
    }
}

fn plan(devices: &[DeviceInfo], mode: MeetingMode, tap: bool) -> Result<AudioPlan, TopologyError> {
    plan_topology(&facts(devices, mode, tap))
}

fn failure(result: Result<AudioPlan, TopologyError>) -> TopologyError {
    result.unwrap_err()
}

fn missing(role: AudioRole) -> RoutingProblem {
    RoutingProblem::Missing(role)
}

fn wrong(role: AudioRole) -> RoutingProblem {
    RoutingProblem::WrongDevice(role)
}

fn shared(a: AudioRole, b: AudioRole) -> RoutingProblem {
    RoutingProblem::SharedDevice(a, b)
}

#[test]
fn both_with_direct_capture_needs_one_virtual_device() {
    let ds = vec![mic(), phones(), v16("out")];
    let got = plan(&ds, MeetingMode::Both, true).unwrap();
    assert_eq!(
        got,
        AudioPlan {
            microphone: Some("mic".into()),
            capture: Some(CaptureMethod::ProcessTap {
                app_id: "meeting.app".into()
            }),
            voice_output: Some("out".into()),
            listening: Some("phones".into())
        }
    );
}

#[test]
fn lone_16ch_device_without_direct_capture_refuses_both() {
    let ds = vec![mic(), phones(), v16("out")];
    let e = failure(plan(&ds, MeetingMode::Both, false));
    assert_eq!(e.problems, vec![missing(AudioRole::Capture)]);
    assert!(e.needs_second_virtual_device);
}

#[test]
fn lone_2ch_device_without_direct_capture_refuses_both() {
    let ds = vec![mic(), phones(), v2("in")];
    let e = failure(plan(&ds, MeetingMode::Both, false));
    assert_eq!(e.problems, vec![missing(AudioRole::VoiceOutput)]);
    assert!(e.needs_second_virtual_device);
}

#[test]
fn no_virtual_device_gives_two_missing_routes() {
    let ds = vec![mic(), phones()];
    let e = failure(plan(&ds, MeetingMode::Both, false));
    assert_eq!(
        e.problems,
        vec![missing(AudioRole::Capture), missing(AudioRole::VoiceOutput)]
    );
    assert!(!e.needs_second_virtual_device);
}

#[test]
fn two_virtual_devices_carry_both_without_direct_capture() {
    let ds = vec![mic(), phones(), v2("in"), v16("out")];
    let got = plan(&ds, MeetingMode::Both, false).unwrap();
    assert_eq!(
        (got.capture, got.voice_output),
        (
            Some(CaptureMethod::VirtualDevice {
                device_id: "in".into()
            }),
            Some("out".into())
        )
    );
}

#[test]
fn capture_and_voice_on_one_chosen_device_are_refused() {
    for (id, role) in [("out", AudioRole::Capture), ("in", AudioRole::VoiceOutput)] {
        let ds = vec![mic(), phones(), v2("in"), v16("out")];
        let mut f = facts(&ds, MeetingMode::Both, false);
        f.chosen.capture = Some(id);
        f.chosen.voice_output = Some(id);
        let e = failure(plan_topology(&f));
        assert_eq!(
            e.problems,
            vec![
                wrong(role),
                shared(AudioRole::Capture, AudioRole::VoiceOutput)
            ]
        );
        assert!(!e.needs_second_virtual_device);
    }
}

#[test]
fn two_route_devices_with_one_name_are_one_device() {
    let ds = vec![mic(), phones(), v2("same"), v16("same")];
    let e = failure(plan(&ds, MeetingMode::Both, false));
    assert_eq!(
        e.problems,
        vec![shared(AudioRole::Capture, AudioRole::VoiceOutput)]
    );
    assert!(e.needs_second_virtual_device);
}

#[test]
fn planner_takes_a_pair_that_does_not_share() {
    let ds = vec![mic(), phones(), v2("A"), v2("B"), v16("A")];
    let got = plan(&ds, MeetingMode::Both, false).unwrap();
    assert_eq!(
        (got.capture, got.voice_output),
        (
            Some(CaptureMethod::VirtualDevice {
                device_id: "B".into()
            }),
            Some("A".into())
        )
    );
}

#[test]
fn route_devices_are_taken_in_name_order() {
    for ds in [
        vec![
            mic(),
            phones(),
            v2("B Loop"),
            v2("A Loop"),
            v16("D Out"),
            v16("C Out"),
        ],
        vec![
            v16("C Out"),
            v16("D Out"),
            v2("A Loop"),
            v2("B Loop"),
            phones(),
            mic(),
        ],
    ] {
        let got = plan(&ds, MeetingMode::Both, false).unwrap();
        assert_eq!(
            (got.capture, got.voice_output),
            (
                Some(CaptureMethod::VirtualDevice {
                    device_id: "A Loop".into()
                }),
                Some("C Out".into())
            )
        );
    }
}

#[test]
fn direct_capture_needs_a_chosen_app() {
    let ds = vec![mic(), phones(), v2("in"), v16("out")];
    assert!(matches!(
        plan(&ds, MeetingMode::Both, true).unwrap().capture,
        Some(CaptureMethod::ProcessTap { .. })
    ));
    let mut f = facts(&ds, MeetingMode::Both, true);
    f.app_id = "";
    assert_eq!(
        plan_topology(&f).unwrap().capture,
        Some(CaptureMethod::VirtualDevice {
            device_id: "in".into()
        })
    );
}

#[test]
fn mode_off_needs_nothing() {
    let mut f = facts(&[], MeetingMode::Off, false);
    f.chosen = ChosenDevices {
        microphone: Some("Gone"),
        capture: Some("Gone"),
        voice_output: Some("Gone"),
        listening: Some("Gone"),
    };
    assert_eq!(plan_topology(&f), Ok(AudioPlan::default()));
}

#[test]
fn mode_listen_needs_capture_and_listening_only() {
    let ds = vec![phones()];
    let got = plan(&ds, MeetingMode::Listen, true).unwrap();
    assert_eq!(
        got,
        AudioPlan {
            capture: Some(CaptureMethod::ProcessTap {
                app_id: "meeting.app".into()
            }),
            listening: Some("phones".into()),
            ..AudioPlan::default()
        }
    );
}

#[test]
fn mode_speak_needs_no_capture() {
    let ds = vec![mic(), phones(), v16("out")];
    let got = plan(&ds, MeetingMode::Speak, false).unwrap();
    assert_eq!(
        got,
        AudioPlan {
            microphone: Some("mic".into()),
            voice_output: Some("out".into()),
            listening: Some("phones".into()),
            ..AudioPlan::default()
        }
    );
}

#[test]
fn mode_speak_checks_the_listening_device() {
    let ds = vec![mic(), v16("out")];
    assert_eq!(
        failure(plan(&ds, MeetingMode::Speak, false)).problems,
        vec![missing(AudioRole::Listening)]
    );
}

#[test]
fn absent_chosen_device_is_not_replaced() {
    for role in 0..4 {
        let ds = vec![mic(), phones(), v2("in"), v16("out")];
        let mut f = facts(&ds, MeetingMode::Both, true);
        match role {
            0 => f.chosen.microphone = Some("Gone"),
            1 => f.chosen.capture = Some("Gone"),
            2 => f.chosen.voice_output = Some("Gone"),
            _ => f.chosen.listening = Some("Gone"),
        };
        let e = failure(plan_topology(&f));
        let r = [
            AudioRole::Microphone,
            AudioRole::Capture,
            AudioRole::VoiceOutput,
            AudioRole::Listening,
        ][role];
        assert_eq!(e.problems, vec![missing(r)]);
    }
}

#[test]
fn chosen_device_that_cannot_hold_the_role_is_refused() {
    let ds = vec![mic(), phones(), speakers(), v2("in"), v16("out")];
    for (role, id) in [
        (AudioRole::VoiceOutput, "speakers"),
        (AudioRole::Capture, "mic"),
        (AudioRole::Microphone, "phones"),
        (AudioRole::Listening, "mic"),
    ] {
        let mut f = facts(&ds, MeetingMode::Both, true);
        match role {
            AudioRole::VoiceOutput => f.chosen.voice_output = Some(id),
            AudioRole::Capture => f.chosen.capture = Some(id),
            AudioRole::Microphone => f.chosen.microphone = Some(id),
            _ => f.chosen.listening = Some(id),
        };
        assert_eq!(failure(plan_topology(&f)).problems, vec![wrong(role)]);
    }
}

#[test]
fn route_device_is_never_microphone_or_listening() {
    let ds = vec![mic(), phones(), v2("in"), v16("out")];
    for (mode, id, role) in [
        (MeetingMode::Listen, "in", AudioRole::Listening),
        (MeetingMode::Listen, "out", AudioRole::Listening),
        (MeetingMode::Both, "in", AudioRole::Microphone),
        (MeetingMode::Both, "out", AudioRole::Microphone),
    ] {
        let mut f = facts(&ds, mode, true);
        if role == AudioRole::Listening {
            f.chosen.listening = Some(id)
        } else {
            f.chosen.microphone = Some(id)
        };
        let error = failure(plan_topology(&f));
        let expected = if role == AudioRole::Microphone && id == "out" {
            vec![
                wrong(role),
                shared(AudioRole::Microphone, AudioRole::VoiceOutput),
            ]
        } else {
            vec![wrong(role)]
        };
        assert_eq!(error.problems, expected);
    }
}

#[test]
fn chosen_capture_device_wins_over_direct_capture() {
    let ds = vec![mic(), phones(), v2("in"), v16("out")];
    let mut f = facts(&ds, MeetingMode::Both, true);
    f.chosen.capture = Some("in");
    assert_eq!(
        plan_topology(&f).unwrap().capture,
        Some(CaptureMethod::VirtualDevice {
            device_id: "in".into()
        })
    );
}

#[test]
fn automatic_microphone_is_never_virtual() {
    let filter =
        device("filter", DeviceKind::Other, 1, 0, Transport::Virtual).with_defaults(true, false);
    let ds = vec![
        phones(),
        v16("out"),
        filter,
        mic().with_defaults(false, false),
    ];
    assert_eq!(
        plan(&ds, MeetingMode::Speak, false).unwrap().microphone,
        Some("mic".into())
    );
    let ds = vec![
        phones(),
        v16("out"),
        device("filter", DeviceKind::Other, 1, 0, Transport::Virtual).with_defaults(true, false),
    ];
    assert_eq!(
        failure(plan(&ds, MeetingMode::Speak, false)).problems,
        vec![missing(AudioRole::Microphone)]
    );
}

#[test]
fn one_virtual_device_holds_one_role() {
    let filter = device("filter", DeviceKind::Other, 1, 2, Transport::Virtual);
    let ds = vec![v16("out"), phones(), filter];
    let mut f = facts(&ds, MeetingMode::Speak, true);
    f.chosen.microphone = Some("filter");
    f.chosen.listening = Some("filter");
    let e = failure(plan_topology(&f));
    assert_eq!(
        e.problems,
        vec![
            RoutingProblem::UnrecognisedOutput,
            shared(AudioRole::Microphone, AudioRole::Listening)
        ]
    );
}

#[test]
fn headset_that_is_not_virtual_may_hold_two_roles() {
    let h = device("USB Headset", DeviceKind::Headphones, 1, 2, Transport::Usb)
        .with_defaults(true, true);
    let ds = vec![h, v16("out")];
    let got = plan(&ds, MeetingMode::Speak, false).unwrap();
    assert_eq!(
        (got.microphone, got.listening),
        (Some("USB Headset".into()), Some("USB Headset".into()))
    );
}

#[test]
fn name_shared_with_virtual_device_is_skipped() {
    let mut alias = usb_mic("Virtual Device 16ch");
    alias = alias.with_defaults(true, false);
    let ds = vec![
        alias,
        mic().with_defaults(false, false),
        phones(),
        v16("Virtual Device 16ch"),
    ];
    assert_eq!(
        plan(&ds, MeetingMode::Speak, false).unwrap().microphone,
        Some("mic".into())
    );
}

#[test]
fn unrecognised_default_output_passes_only_in_listen_with_direct_capture() {
    let d = display().with_defaults(false, true);
    let ds = vec![d, mic(), v2("in"), v16("out")];
    assert_eq!(
        plan(&ds, MeetingMode::Listen, true).unwrap().listening,
        Some("display".into())
    );
    for (mode, tap) in [
        (MeetingMode::Listen, false),
        (MeetingMode::Speak, true),
        (MeetingMode::Both, true),
    ] {
        assert_eq!(
            failure(plan(&ds, mode, tap)).problems,
            vec![RoutingProblem::UnrecognisedOutput]
        );
    }
}

#[test]
fn headphones_replace_an_unusable_default_output() {
    for default_on_v2 in [false, true] {
        for reverse in [false, true] {
            let mut ds = vec![
                mic(),
                display().with_defaults(false, !default_on_v2),
                v2("in").with_defaults(false, default_on_v2),
                v16("out"),
                usb_phones("B Headset"),
                usb_phones("A Headset"),
            ];
            if reverse {
                ds.reverse();
            }
            assert_eq!(
                plan(&ds, MeetingMode::Both, true).unwrap().listening,
                Some("A Headset".into()),
                "default on v2: {default_on_v2}, reversed: {reverse}"
            );
        }
    }
}

#[test]
fn built_in_speakers_pass_as_default_output() {
    let ds = vec![
        mic(),
        speakers().with_defaults(false, true),
        v2("in"),
        v16("out"),
    ];
    assert_eq!(
        plan(&ds, MeetingMode::Both, false).unwrap().listening,
        Some("speakers".into())
    );
}

#[test]
fn speakers_are_not_picked_when_not_default() {
    let ds = vec![
        mic(),
        speakers(),
        v2("in").with_defaults(false, true),
        v16("out"),
    ];
    assert_eq!(
        failure(plan(&ds, MeetingMode::Both, true)).problems,
        vec![missing(AudioRole::Listening)]
    );
}

#[test]
fn refusal_holds_every_missing_role_in_role_order() {
    let error = failure(plan(&[], MeetingMode::Both, false));
    assert_eq!(
        error.problems,
        vec![
            missing(AudioRole::Microphone),
            missing(AudioRole::Capture),
            missing(AudioRole::VoiceOutput),
            missing(AudioRole::Listening)
        ]
    );
    assert!(!error.needs_second_virtual_device);
}

#[test]
fn every_problem_has_a_class() {
    assert_eq!(
        missing(AudioRole::Microphone).class(),
        ProblemClass::Readiness
    );
    for x in [
        wrong(AudioRole::Microphone),
        RoutingProblem::UnrecognisedOutput,
        shared(AudioRole::Capture, AudioRole::VoiceOutput),
    ] {
        assert_eq!(x.class(), ProblemClass::Unsafe);
    }
}

#[test]
fn automatic_microphone_is_default_then_list_order() {
    let usb = usb_mic("USB Mic");
    let built = mic();
    for (ds, want) in [
        (
            vec![usb.clone(), built.clone(), phones(), v16("out")],
            "mic",
        ),
        (
            vec![
                usb.clone(),
                built.clone().with_defaults(false, false),
                phones(),
                v16("out"),
            ],
            "USB Mic",
        ),
        (
            vec![usb.with_defaults(true, false), built, phones(), v16("out")],
            "USB Mic",
        ),
    ] {
        assert_eq!(
            plan(&ds, MeetingMode::Speak, false).unwrap().microphone,
            Some(want.into())
        );
    }
}

#[test]
fn default_output_candidate_is_the_first_flagged_entry() {
    let devices = vec![
        mic(),
        usb_phones("A"),
        device("B", DeviceKind::BuiltInSpeakers, 0, 2, Transport::BuiltIn)
            .with_defaults(false, true),
        usb_phones("A").with_defaults(false, true),
        v16("Virtual Device 16ch"),
    ];
    assert_eq!(
        plan(&devices, MeetingMode::Speak, false).unwrap().listening,
        Some("B".into())
    );
}

#[test]
fn usable_default_output_wins_over_other_headphones() {
    let ds = vec![
        mic(),
        speakers().with_defaults(false, true),
        v2("in"),
        v16("out"),
        usb_phones("A Headset"),
    ];
    assert_eq!(
        plan(&ds, MeetingMode::Both, true).unwrap().listening,
        Some("speakers".into())
    );
    let ds = vec![
        mic(),
        display().with_defaults(false, true),
        v2("in"),
        v16("out"),
        usb_phones("A Headset"),
    ];
    assert_eq!(
        plan(&ds, MeetingMode::Listen, true).unwrap().listening,
        Some("display".into())
    );
    let ds = vec![
        mic(),
        speakers().with_defaults(false, true),
        phones().with_defaults(false, true),
        v2("in"),
        v16("out"),
        usb_phones("A Headset"),
    ];
    assert_eq!(
        plan(&ds, MeetingMode::Both, true).unwrap().listening,
        Some("speakers".into())
    );
}

#[test]
fn automatic_listening_device_is_never_virtual() {
    let filter =
        device("filter", DeviceKind::Other, 0, 2, Transport::Virtual).with_defaults(false, true);
    let ds = vec![filter, usb_phones("A Headset")];
    assert_eq!(
        plan(&ds, MeetingMode::Listen, true).unwrap().listening,
        Some("A Headset".into())
    );
    let ds = vec![
        device(
            "Virtual Device 2ch",
            DeviceKind::Headphones,
            0,
            2,
            Transport::Usb,
        )
        .with_defaults(false, true),
        v2("Virtual Device 2ch"),
        usb_phones("B Headset"),
    ];
    assert_eq!(
        plan(&ds, MeetingMode::Listen, true).unwrap().listening,
        Some("B Headset".into())
    );
}

#[test]
fn only_direct_capture_in_listen_accepts_unrecognised_output() {
    let ds = vec![display().with_defaults(false, true), v2("in")];
    let mut f = facts(&ds, MeetingMode::Listen, true);
    f.chosen.listening = Some("display");
    assert_eq!(plan_topology(&f).unwrap().listening, Some("display".into()));
    let ds = vec![display().with_defaults(false, true), v2("in")];
    let mut f = facts(&ds, MeetingMode::Listen, true);
    f.chosen.capture = Some("in");
    assert_eq!(
        failure(plan_topology(&f)).problems,
        vec![RoutingProblem::UnrecognisedOutput]
    );
    let mut f = facts(&ds, MeetingMode::Listen, true);
    f.app_id = "";
    assert_eq!(
        failure(plan_topology(&f)).problems,
        vec![RoutingProblem::UnrecognisedOutput]
    );
}

#[test]
fn capture_order_decides_before_voice_order() {
    let ds = vec![mic(), phones(), v2("A"), v2("B"), v16("A"), v16("B")];
    let got = plan(&ds, MeetingMode::Both, false).unwrap();
    assert_eq!(
        (got.capture, got.voice_output),
        (
            Some(CaptureMethod::VirtualDevice {
                device_id: "A".into()
            }),
            Some("B".into())
        )
    );
}

#[test]
fn chosen_route_device_steers_the_other_route() {
    let ds = vec![mic(), phones(), v2("A"), v2("B"), v16("A")];
    let mut f = facts(&ds, MeetingMode::Both, false);
    f.chosen.voice_output = Some("A");
    assert_eq!(
        plan_topology(&f).unwrap().capture,
        Some(CaptureMethod::VirtualDevice {
            device_id: "B".into()
        })
    );
    let ds = vec![mic(), phones(), v2("A"), v16("A"), v16("B")];
    let mut f = facts(&ds, MeetingMode::Both, false);
    f.chosen.capture = Some("A");
    assert_eq!(plan_topology(&f).unwrap().voice_output, Some("B".into()));
}

#[test]
fn single_role_problems_come_before_shared_ones() {
    let filter = device("filter", DeviceKind::Other, 1, 2, Transport::Virtual);
    let ds = vec![phones(), v16("out"), filter];
    let mut f = facts(&ds, MeetingMode::Both, false);
    f.chosen.microphone = Some("filter");
    f.chosen.listening = Some("filter");
    f.chosen.capture = Some("out");
    f.chosen.voice_output = Some("out");
    let e = failure(plan_topology(&f));
    assert_eq!(
        e.problems,
        vec![
            wrong(AudioRole::Capture),
            RoutingProblem::UnrecognisedOutput,
            shared(AudioRole::Microphone, AudioRole::Listening),
            shared(AudioRole::Capture, AudioRole::VoiceOutput)
        ]
    );
    assert!(e.needs_second_virtual_device);
}

#[test]
fn chosen_device_for_unused_role_is_ignored() {
    let ds = vec![phones()];
    let mut f = facts(&ds, MeetingMode::Listen, true);
    f.chosen.microphone = Some("Gone");
    f.chosen.voice_output = Some("Gone");
    assert_eq!(
        plan_topology(&f).unwrap(),
        AudioPlan {
            capture: Some(CaptureMethod::ProcessTap {
                app_id: "meeting.app".into()
            }),
            listening: Some("phones".into()),
            ..AudioPlan::default()
        }
    );
    let ds = vec![mic(), phones(), v16("out")];
    let mut f = facts(&ds, MeetingMode::Speak, true);
    f.chosen.capture = Some("out");
    assert_eq!(
        plan_topology(&f).unwrap(),
        AudioPlan {
            microphone: Some("mic".into()),
            voice_output: Some("out".into()),
            listening: Some("phones".into()),
            ..AudioPlan::default()
        }
    );
}

#[test]
fn id_with_a_route_entry_is_a_route_device_in_every_role() {
    let alias = usb_mic("Virtual Device 2ch");
    let ds = vec![
        alias,
        usb_phones("Virtual Device 2ch"),
        mic(),
        phones(),
        v2("Virtual Device 2ch"),
        v16("out"),
    ];
    let mut f = facts(&ds, MeetingMode::Both, true);
    f.chosen.microphone = Some("Virtual Device 2ch");
    assert_eq!(
        failure(plan_topology(&f)).problems,
        vec![wrong(AudioRole::Microphone)]
    );
    let mut f = facts(&ds, MeetingMode::Both, true);
    f.chosen.listening = Some("Virtual Device 2ch");
    assert_eq!(
        failure(plan_topology(&f)).problems,
        vec![wrong(AudioRole::Listening)]
    );
    let mut f = facts(&ds, MeetingMode::Both, true);
    f.chosen.capture = Some("Virtual Device 2ch");
    let got = plan_topology(&f).unwrap();
    assert_eq!(
        got,
        AudioPlan {
            microphone: Some("mic".into()),
            capture: Some(CaptureMethod::VirtualDevice {
                device_id: "Virtual Device 2ch".into()
            }),
            voice_output: Some("out".into()),
            listening: Some("phones".into())
        }
    );
}

#[test]
fn valid_chosen_devices_are_used() {
    let ds = vec![
        mic(),
        usb_mic("USB Mic"),
        v2("in"),
        v16("A Out"),
        v16("B Out"),
        phones(),
        usb_phones("USB Headphones"),
    ];
    let mut f = facts(&ds, MeetingMode::Both, true);
    f.chosen.capture = Some("in");
    f.chosen.microphone = Some("USB Mic");
    f.chosen.voice_output = Some("B Out");
    f.chosen.listening = Some("USB Headphones");
    let got = plan_topology(&f).unwrap();
    assert_eq!(
        got,
        AudioPlan {
            microphone: Some("USB Mic".into()),
            capture: Some(CaptureMethod::VirtualDevice {
                device_id: "in".into()
            }),
            voice_output: Some("B Out".into()),
            listening: Some("USB Headphones".into())
        }
    );
}

#[test]
fn second_device_note_follows_mode_and_direct_capture() {
    let ds = vec![phones(), v16("out")];
    let e = failure(plan(&ds, MeetingMode::Listen, false));
    assert_eq!(e.problems, vec![missing(AudioRole::Capture)]);
    assert!(!e.needs_second_virtual_device);
    let ds = vec![mic(), phones(), v2("in")];
    let e = failure(plan(&ds, MeetingMode::Both, true));
    assert_eq!(e.problems, vec![missing(AudioRole::VoiceOutput)]);
    assert!(!e.needs_second_virtual_device);
    let ds = vec![mic(), phones(), v16("out")];
    let mut f = facts(&ds, MeetingMode::Both, true);
    f.app_id = "";
    let e = failure(plan_topology(&f));
    assert_eq!(e.problems, vec![missing(AudioRole::Capture)]);
    assert!(e.needs_second_virtual_device);
    let mut f = facts(&ds, MeetingMode::Both, true);
    f.chosen.capture = Some("Gone");
    let e = failure(plan_topology(&f));
    assert_eq!(e.problems, vec![missing(AudioRole::Capture)]);
    assert!(e.needs_second_virtual_device);
}

#[test]
fn name_order_is_byte_order() {
    let ds = vec![
        mic(),
        display().with_defaults(false, true),
        v2("a Loop"),
        v2("B Loop"),
        v16("a Out"),
        v16("B Out"),
        usb_phones("a Headset"),
        usb_phones("B Headset"),
    ];
    let got = plan(&ds, MeetingMode::Both, false).unwrap();
    assert_eq!(
        (got.capture, got.voice_output, got.listening),
        (
            Some(CaptureMethod::VirtualDevice {
                device_id: "B Loop".into()
            }),
            Some("B Out".into()),
            Some("B Headset".into())
        )
    );
}

#[test]
fn output_is_recognised_only_when_every_entry_is() {
    let ds = vec![
        usb_phones("Dock").with_defaults(false, true),
        device("Dock", DeviceKind::Other, 0, 2, Transport::Display),
        mic(),
        v2("in"),
        v16("out"),
    ];
    assert_eq!(
        failure(plan(&ds, MeetingMode::Both, true)).problems,
        vec![RoutingProblem::UnrecognisedOutput]
    );
}

#[test]
fn chosen_microphone_or_listening_does_not_steer_voice_output() {
    let ds = vec![mic(), phones(), v16("A Out"), v16("Z Out")];
    let mut f = facts(&ds, MeetingMode::Both, true);
    f.chosen.microphone = Some("A Out");
    assert_eq!(
        failure(plan_topology(&f)).problems,
        vec![
            wrong(AudioRole::Microphone),
            shared(AudioRole::Microphone, AudioRole::VoiceOutput)
        ]
    );
    let mut f = facts(&ds, MeetingMode::Both, true);
    f.chosen.listening = Some("A Out");
    assert_eq!(
        failure(plan_topology(&f)).problems,
        vec![
            wrong(AudioRole::Listening),
            shared(AudioRole::VoiceOutput, AudioRole::Listening)
        ]
    );
}

#[test]
fn every_pair_of_roles_on_one_virtual_device_is_reported() {
    let ds = vec![mic(), phones(), v2("in"), v16("out")];
    let mut f = facts(&ds, MeetingMode::Both, true);
    f.chosen.microphone = Some("out");
    f.chosen.capture = Some("out");
    f.chosen.voice_output = Some("out");
    f.chosen.listening = Some("out");
    let e = failure(plan_topology(&f));
    assert_eq!(
        e.problems,
        vec![
            wrong(AudioRole::Microphone),
            wrong(AudioRole::Capture),
            wrong(AudioRole::Listening),
            shared(AudioRole::Microphone, AudioRole::Capture),
            shared(AudioRole::Microphone, AudioRole::VoiceOutput),
            shared(AudioRole::Microphone, AudioRole::Listening),
            shared(AudioRole::Capture, AudioRole::VoiceOutput),
            shared(AudioRole::Capture, AudioRole::Listening),
            shared(AudioRole::VoiceOutput, AudioRole::Listening),
        ]
    );
    assert!(!e.needs_second_virtual_device);
}

#[test]
fn input_entry_does_not_change_recognised_output() {
    let ds = vec![
        mic(),
        usb_mic("USB Set"),
        usb_phones("USB Set").with_defaults(false, true),
        v16("out"),
    ];
    assert_eq!(
        plan(&ds, MeetingMode::Speak, false).unwrap().listening,
        Some("USB Set".into())
    );
    let ds = vec![
        mic(),
        usb_mic("USB Set"),
        usb_phones("USB Set"),
        display().with_defaults(false, true),
        v16("out"),
    ];
    assert_eq!(
        plan(&ds, MeetingMode::Speak, false).unwrap().listening,
        Some("USB Set".into())
    );
}

#[test]
fn chosen_device_is_judged_on_all_entries() {
    let ds = vec![
        mic(),
        phones(),
        v16("out"),
        usb_mic("USB Set"),
        usb_phones("USB Set"),
    ];
    let mut f = facts(&ds, MeetingMode::Speak, false);
    f.chosen.listening = Some("USB Set");
    assert_eq!(plan_topology(&f).unwrap().listening, Some("USB Set".into()));
    let ds = vec![
        mic(),
        phones(),
        v16("out"),
        usb_phones("USB Set"),
        usb_mic("USB Set"),
    ];
    let mut f = facts(&ds, MeetingMode::Speak, false);
    f.chosen.microphone = Some("USB Set");
    assert_eq!(
        plan_topology(&f).unwrap().microphone,
        Some("USB Set".into())
    );
}

#[test]
fn unused_route_does_not_steer_the_used_one() {
    let ds = vec![mic(), phones(), v2("A"), v2("B"), v16("A")];
    assert_eq!(
        plan(&ds, MeetingMode::Listen, false).unwrap().capture,
        Some(CaptureMethod::VirtualDevice {
            device_id: "A".into()
        })
    );
    let ds = vec![mic(), phones(), v2("A"), v16("A"), v16("B")];
    assert_eq!(
        plan(&ds, MeetingMode::Speak, false).unwrap().voice_output,
        Some("A".into())
    );
}

#[test]
fn direct_capture_is_used_only_by_modes_that_capture() {
    let devices = vec![mic(), phones(), v16("out")];
    assert_eq!(
        plan(&devices, MeetingMode::Speak, true).unwrap().capture,
        None
    );
    assert_eq!(
        plan(&devices, MeetingMode::Off, true).unwrap().capture,
        None
    );
}

#[test]
fn speakers_under_a_headphone_name_are_not_a_headphone_device() {
    let devices = vec![
        mic(),
        usb_phones("Combo"),
        device(
            "Combo",
            DeviceKind::BuiltInSpeakers,
            0,
            2,
            Transport::BuiltIn,
        ),
        v2("in"),
        v16("out"),
    ];
    let error = failure(plan(&devices, MeetingMode::Both, true));
    assert_eq!(error.problems, vec![missing(AudioRole::Listening)]);
}

#[test]
fn headphone_fallback_skips_a_virtual_id() {
    let devices = vec![
        mic(),
        device("Set", DeviceKind::Other, 1, 0, Transport::Virtual),
        usb_phones("Set"),
        v16("out"),
    ];
    let error = failure(plan(&devices, MeetingMode::Speak, false));
    assert_eq!(error.problems, vec![missing(AudioRole::Listening)]);
}

#[test]
fn second_device_note_is_false_outside_mode_both() {
    let devices = vec![phones(), v16("out")];
    let error = failure(plan(&devices, MeetingMode::Speak, false));
    assert_eq!(error.problems, vec![missing(AudioRole::Microphone)]);
    assert!(!error.needs_second_virtual_device);
}

#[test]
fn default_output_candidate_needs_output_channels() {
    let devices = vec![
        mic(),
        usb_mic("Set").with_defaults(false, true),
        usb_phones("Set"),
        usb_phones("A"),
        v16("out"),
    ];
    assert_eq!(
        plan(&devices, MeetingMode::Speak, false).unwrap().listening,
        Some("A".into())
    );
}

#[test]
fn route_kind_alone_makes_a_device_virtual() {
    let devices = vec![
        v2("Loop")
            .with_transport(Transport::Usb)
            .with_defaults(true, false),
        mic().with_defaults(false, false),
        phones(),
        v16("out"),
    ];
    assert_eq!(
        plan(&devices, MeetingMode::Speak, false)
            .unwrap()
            .microphone,
        Some("mic".into())
    );
}
