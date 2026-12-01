//! Pure assignment of audio devices to the roles used by a meeting mode.

use crate::capture::{capture_plan, CaptureMethod};
use crate::devices::{DeviceInfo, DeviceKind, Transport};
use crate::setup_report::microphone;

/// The meeting mode whose audio roles are being planned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MeetingMode {
    Off,
    Listen,
    Speak,
    Both,
}

/// A role in report order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioRole {
    Microphone,
    Capture,
    VoiceOutput,
    Listening,
}

/// Caller-selected device ids. Selections for unused roles are ignored.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ChosenDevices<'a> {
    pub microphone: Option<&'a str>,
    pub capture: Option<&'a str>,
    pub voice_output: Option<&'a str>,
    pub listening: Option<&'a str>,
}

/// Facts used to produce a topology without opening devices or changing state.
#[derive(Debug, Clone, Copy)]
pub struct TopologyFacts<'a> {
    pub devices: &'a [DeviceInfo],
    pub tap_available: bool,
    pub app_id: &'a str,
    pub mode: MeetingMode,
    pub chosen: ChosenDevices<'a>,
}

/// One assigned device (or capture source) for each role used by the mode.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct AudioPlan {
    pub microphone: Option<String>,
    pub capture: Option<CaptureMethod>,
    pub voice_output: Option<String>,
    pub listening: Option<String>,
}

/// Whether a routing problem is a readiness or safety failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProblemClass {
    Readiness,
    Unsafe,
}

/// A reason why a complete topology cannot be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoutingProblem {
    Missing(AudioRole),
    WrongDevice(AudioRole),
    UnrecognisedOutput,
    SharedDevice(AudioRole, AudioRole),
}

impl RoutingProblem {
    /// Returns the category used by the caller to present this problem.
    pub fn class(&self) -> ProblemClass {
        match self {
            Self::Missing(_) => ProblemClass::Readiness,
            Self::WrongDevice(_) | Self::UnrecognisedOutput | Self::SharedDevice(_, _) => {
                ProblemClass::Unsafe
            }
        }
    }
}

/// All reasons for refusing the requested topology.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the audio routing is refused")]
pub struct TopologyError {
    pub problems: Vec<RoutingProblem>,
    pub needs_second_virtual_device: bool,
}

fn is_route_kind(kind: DeviceKind) -> bool {
    matches!(
        kind,
        DeviceKind::VirtualInput2ch | DeviceKind::VirtualOutput16ch
    )
}

fn contains_device_id(devices: &[DeviceInfo], id: &str) -> bool {
    devices.iter().any(|device| device.id == id)
}

fn is_virtual_id(devices: &[DeviceInfo], id: &str) -> bool {
    devices.iter().any(|device| {
        device.id == id && (device.transport == Transport::Virtual || is_route_kind(device.kind))
    })
}

fn entries<'a>(devices: &'a [DeviceInfo], id: &'a str) -> impl Iterator<Item = &'a DeviceInfo> {
    devices.iter().filter(move |device| device.id == id)
}

fn ids_with_kind(devices: &[DeviceInfo], kind: DeviceKind) -> Vec<String> {
    let mut ids: Vec<String> = devices
        .iter()
        .filter(|device| device.kind == kind)
        .map(|device| device.id.clone())
        .collect();
    ids.sort();
    ids
}

fn route_candidates(
    devices: &[DeviceInfo],
    chosen: Option<&str>,
    kind: DeviceKind,
    role: AudioRole,
    active: bool,
) -> (Vec<String>, Option<RoutingProblem>) {
    let candidates = if active {
        match chosen {
            Some(id) if contains_device_id(devices, id) => vec![id.to_owned()],
            Some(_) => Vec::new(),
            None => ids_with_kind(devices, kind),
        }
    } else {
        Vec::new()
    };
    let problem = (active && candidates.is_empty()).then_some(RoutingProblem::Missing(role));
    (candidates, problem)
}

fn all_output_entries_match(
    devices: &[DeviceInfo],
    id: &str,
    kind_matches: impl Fn(DeviceKind) -> bool,
) -> bool {
    let mut outputs = entries(devices, id).filter(|device| device.output_channels > 0);
    let Some(first) = outputs.next() else {
        return false;
    };
    kind_matches(first.kind) && outputs.all(|device| kind_matches(device.kind))
}

fn is_recognised_output(devices: &[DeviceInfo], id: &str) -> bool {
    all_output_entries_match(devices, id, |kind| {
        matches!(kind, DeviceKind::Headphones | DeviceKind::BuiltInSpeakers)
    })
}

fn is_headphone_device(devices: &[DeviceInfo], id: &str) -> bool {
    all_output_entries_match(devices, id, |kind| kind == DeviceKind::Headphones)
}

fn is_wrong_device(devices: &[DeviceInfo], id: &str, role: AudioRole) -> bool {
    let group: Vec<&DeviceInfo> = entries(devices, id).collect();
    let has_route_kind = group.iter().any(|device| is_route_kind(device.kind));
    match role {
        AudioRole::Microphone => {
            !group.iter().any(|device| device.input_channels > 0) || has_route_kind
        }
        AudioRole::Capture => !group
            .iter()
            .any(|device| device.kind == DeviceKind::VirtualInput2ch),
        AudioRole::VoiceOutput => !group
            .iter()
            .any(|device| device.kind == DeviceKind::VirtualOutput16ch),
        AudioRole::Listening => {
            !group.iter().any(|device| device.output_channels > 0) || has_route_kind
        }
    }
}

struct RoleAssignment {
    role: AudioRole,
    device_id: Option<String>,
    capture_method: Option<CaptureMethod>,
    problem: Option<RoutingProblem>,
}

impl RoleAssignment {
    fn assigned(
        role: AudioRole,
        device_id: Option<String>,
        capture_method: Option<CaptureMethod>,
    ) -> Self {
        Self {
            role,
            device_id,
            capture_method,
            problem: None,
        }
    }

    fn unused(role: AudioRole) -> Self {
        Self::assigned(role, None, None)
    }

    fn missing(role: AudioRole) -> Self {
        Self {
            problem: Some(RoutingProblem::Missing(role)),
            ..Self::unused(role)
        }
    }
}

fn assign_microphone(facts: &TopologyFacts<'_>, active: bool) -> RoleAssignment {
    if !active {
        return RoleAssignment::unused(AudioRole::Microphone);
    }
    let id = match facts.chosen.microphone {
        Some(id) if contains_device_id(facts.devices, id) => Some(id.to_owned()),
        Some(_) => None,
        None => {
            let devices: Vec<DeviceInfo> = facts
                .devices
                .iter()
                .filter(|device| !is_virtual_id(facts.devices, &device.id))
                .cloned()
                .collect();
            microphone(&devices).map(|device| device.id.clone())
        }
    };
    id.map_or_else(
        || RoleAssignment::missing(AudioRole::Microphone),
        |id| RoleAssignment::assigned(AudioRole::Microphone, Some(id), None),
    )
}

fn assign_capture(
    facts: &TopologyFacts<'_>,
    direct: Option<CaptureMethod>,
    id: Option<String>,
) -> RoleAssignment {
    let method = direct.or_else(|| {
        id.as_deref().and_then(|id| {
            entries(facts.devices, id)
                .find(|device| device.kind == DeviceKind::VirtualInput2ch)
                .and_then(|device| capture_plan(false, facts.app_id, Some(device)).ok())
        })
    });
    RoleAssignment::assigned(AudioRole::Capture, id, method)
}

fn assign_listening(facts: &TopologyFacts<'_>, active: bool, strict: bool) -> RoleAssignment {
    let role = AudioRole::Listening;
    if !active {
        return RoleAssignment::unused(role);
    }
    if let Some(id) = facts.chosen.listening {
        if contains_device_id(facts.devices, id) {
            return RoleAssignment::assigned(role, Some(id.to_owned()), None);
        }
        return RoleAssignment::missing(role);
    }

    let candidates: Vec<&DeviceInfo> = facts
        .devices
        .iter()
        .filter(|device| device.output_channels > 0 && !is_virtual_id(facts.devices, &device.id))
        .collect();
    let default = candidates
        .iter()
        .copied()
        .find(|device| device.is_default_output);
    let selected = default
        .filter(|device| is_recognised_output(facts.devices, &device.id) || !strict)
        .map(|device| device.id.clone())
        .or_else(|| {
            candidates
                .iter()
                .filter(|device| is_headphone_device(facts.devices, &device.id))
                .map(|device| device.id.as_str())
                .min()
                .map(str::to_owned)
        });
    match selected {
        Some(id) => RoleAssignment::assigned(role, Some(id), None),
        None if default.is_some() => RoleAssignment {
            problem: Some(RoutingProblem::UnrecognisedOutput),
            ..RoleAssignment::unused(role)
        },
        None => RoleAssignment::missing(role),
    }
}

fn role_problem(
    devices: &[DeviceInfo],
    assignment: &RoleAssignment,
    strict_listening: bool,
) -> Option<RoutingProblem> {
    let id = assignment.device_id.as_deref()?;
    if is_wrong_device(devices, id, assignment.role) {
        Some(RoutingProblem::WrongDevice(assignment.role))
    } else if assignment.role == AudioRole::Listening
        && strict_listening
        && !is_recognised_output(devices, id)
    {
        Some(RoutingProblem::UnrecognisedOutput)
    } else {
        None
    }
}

fn pair_route_candidates(capture: &[String], voice: &[String]) -> (Option<String>, Option<String>) {
    if capture.is_empty() || voice.is_empty() {
        return (capture.first().cloned(), voice.first().cloned());
    }
    capture
        .iter()
        .find_map(|capture_id| {
            voice
                .iter()
                .find(|voice_id| *voice_id != capture_id)
                .map(|voice_id| (Some(capture_id.clone()), Some(voice_id.clone())))
        })
        .unwrap_or_else(|| (capture.first().cloned(), voice.first().cloned()))
}

fn shared_problems(
    devices: &[DeviceInfo],
    assignments: &[RoleAssignment; 4],
) -> Vec<RoutingProblem> {
    let mut problems = Vec::new();
    for left in 0..assignments.len() {
        for right in left + 1..assignments.len() {
            let (Some(left_id), Some(right_id)) = (
                assignments[left].device_id.as_deref(),
                assignments[right].device_id.as_deref(),
            ) else {
                continue;
            };
            if left_id == right_id && is_virtual_id(devices, left_id) {
                problems.push(RoutingProblem::SharedDevice(
                    assignments[left].role,
                    assignments[right].role,
                ));
            }
        }
    }
    problems
}

fn needs_second_device(facts: &TopologyFacts<'_>, direct_capture: bool) -> bool {
    if facts.mode != MeetingMode::Both || direct_capture {
        return false;
    }
    let mut route_ids: Vec<&str> = facts
        .devices
        .iter()
        .filter(|device| is_route_kind(device.kind))
        .map(|device| device.id.as_str())
        .collect();
    route_ids.sort_unstable();
    route_ids.dedup();
    route_ids.len() == 1
}

/// Selects devices for the roles used by a mode, or returns every refusal reason.
pub fn plan_topology(facts: &TopologyFacts<'_>) -> Result<AudioPlan, TopologyError> {
    let speaks = matches!(facts.mode, MeetingMode::Speak | MeetingMode::Both);
    let captures = matches!(facts.mode, MeetingMode::Listen | MeetingMode::Both);
    let direct_method = (captures && facts.chosen.capture.is_none())
        .then(|| capture_plan(facts.tap_available, facts.app_id, None).ok())
        .flatten();
    let direct_capture = direct_method.is_some();
    let strict_listening = !(facts.mode == MeetingMode::Listen && direct_capture);
    let (capture_candidates, capture_problem) = route_candidates(
        facts.devices,
        facts.chosen.capture,
        DeviceKind::VirtualInput2ch,
        AudioRole::Capture,
        captures && !direct_capture,
    );
    let (voice_candidates, voice_problem) = route_candidates(
        facts.devices,
        facts.chosen.voice_output,
        DeviceKind::VirtualOutput16ch,
        AudioRole::VoiceOutput,
        speaks,
    );
    let (capture_id, voice_id) = pair_route_candidates(&capture_candidates, &voice_candidates);
    let mut assignments = [
        assign_microphone(facts, speaks),
        RoleAssignment {
            problem: capture_problem,
            ..assign_capture(facts, direct_method, capture_id)
        },
        RoleAssignment {
            problem: voice_problem,
            ..RoleAssignment::assigned(AudioRole::VoiceOutput, voice_id, None)
        },
        assign_listening(facts, facts.mode != MeetingMode::Off, strict_listening),
    ];
    for assignment in &mut assignments {
        if assignment.problem.is_none() {
            assignment.problem = role_problem(facts.devices, assignment, strict_listening);
        }
    }

    let mut problems: Vec<RoutingProblem> = assignments
        .iter()
        .filter_map(|assignment| assignment.problem.clone())
        .collect();
    problems.extend(shared_problems(facts.devices, &assignments));
    if problems.is_empty() {
        let [microphone, capture, voice_output, listening] = assignments;
        Ok(AudioPlan {
            microphone: microphone.device_id,
            capture: capture.capture_method,
            voice_output: voice_output.device_id,
            listening: listening.device_id,
        })
    } else {
        Err(TopologyError {
            problems,
            needs_second_virtual_device: needs_second_device(facts, direct_capture),
        })
    }
}
