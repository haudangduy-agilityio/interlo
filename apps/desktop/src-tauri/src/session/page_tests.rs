//! A new load of the main page ends what the page before it asked for (BUG-244,
//! AC-01 to AC-04, AC-07, AC-08 and AC-17 to AC-19).

use std::sync::atomic::Ordering;
use std::thread;

use crate::events::RunState::{Idle, Running, Starting};
use crate::ipc::{ErrorCode, IpcError, IpcResult, MeetingHandle};
use crate::session::testing::{start_args, ReleaseOnDrop, Rig};
use crate::session::PageId;

const NO_MEETING: &str = "No meeting is running.";

fn refusal(result: IpcResult<MeetingHandle>) -> (ErrorCode, String) {
    let IpcError { code, message, .. } = result.expect_err("the start is not refused");
    (code, message)
}

#[test]
fn a_start_from_a_replaced_page_opens_nothing() {
    let rig = Rig::new();
    rig.session.start_requested();
    rig.session.page_replaced(&rig.events);
    let old = rig.session.take_requested_page();

    assert_eq!(
        refusal(rig.run(old, &start_args("speak", true))),
        (ErrorCode::NoMeeting, NO_MEETING.to_string())
    );
    assert!(rig.fake.asked.lock().unwrap().is_empty(), "no setup check");
    assert_eq!(rig.fake.probes.load(Ordering::SeqCst), 0);
    assert!(rig.fake.loads.lock().unwrap().is_empty(), "no engine load");
    assert!(rig.fake.opened.lock().unwrap().is_empty(), "no microphone");
    assert!(rig.events.all().is_empty(), "{:?}", rig.events.all());
    assert!(!rig.session.is_active());
    assert!(!rig.session.privacy_policy().is_session_active());
}

#[test]
fn a_start_from_the_new_page_runs() {
    let rig = Rig::new();
    let old = rig.request();
    rig.session.page_replaced(&rig.events);
    assert_eq!(
        refusal(rig.run(old, &start_args("speak", true))).0,
        ErrorCode::NoMeeting
    );

    let handle = rig.start().expect("the new page starts");

    assert!(!handle.meeting_id.is_empty());
    assert_eq!(rig.events.statuses(), [Starting, Running]);
    assert_eq!(rig.fake.open_captures(), 1);
}

#[test]
fn a_page_load_ends_a_starting_session() {
    for held_in in ["setup", "load", "probe wait", "open"] {
        let rig = Rig::new();
        let gate = match held_in {
            "setup" => &rig.fake.setup_gate,
            "load" => &rig.fake.load_gate,
            "probe wait" => &rig.fake.worker_gate,
            _ => &rig.fake.open_gate,
        };
        gate.hold();
        thread::scope(|scope| {
            let _release = ReleaseOnDrop(gate);
            let held = scope.spawn(|| rig.start());
            gate.wait_for_arrival(1);
            rig.session.page_replaced(&rig.events);
            gate.release();
            assert_eq!(
                refusal(held.join().unwrap()),
                (ErrorCode::NoMeeting, NO_MEETING.to_string()),
                "{held_in}"
            );
        });
        let statuses = rig.events.statuses();
        assert!(!statuses.contains(&Running), "{held_in}: {statuses:?}");
        assert_eq!(statuses.last(), Some(&Idle), "{held_in}");
        assert_eq!(rig.fake.open_captures(), 0, "{held_in}");
        // Held before the open: the microphone is never opened at all.
        if held_in != "open" {
            assert!(rig.fake.opened.lock().unwrap().is_empty(), "{held_in}");
        }
        assert!(rig.events.banners().is_empty(), "{held_in}");
        assert!(!rig.session.is_active(), "{held_in}");
    }
}

#[test]
fn a_page_load_ends_a_running_session() {
    let rig = Rig::new();
    rig.start().unwrap();

    rig.session.page_replaced(&rig.events);

    assert!(!rig.session.is_active());
    assert_eq!(rig.events.statuses().last(), Some(&Idle));
    assert_eq!(rig.fake.open_captures(), 0);
    assert!(rig.events.banners().is_empty());
}

#[test]
fn an_old_start_leaves_the_new_session_alone() {
    let rig = Rig::new();
    let old = rig.request();
    rig.session.page_replaced(&rig.events);
    let current = rig.start().unwrap();
    let events = rig.events.all();
    let policy = rig.session.privacy_policy();

    assert_eq!(
        refusal(rig.run(old, &start_args("speak", true))),
        (ErrorCode::NoMeeting, NO_MEETING.to_string())
    );

    assert_eq!(rig.events.all(), events);
    assert_eq!(rig.fake.open_captures(), 1);
    assert_eq!(rig.session.privacy_policy(), policy);
    assert_eq!(rig.stop().unwrap().meeting_id, current.meeting_id);
}

#[test]
fn the_mode_refusals_come_before_the_page_refusal() {
    for (mode, code) in [
        ("shout", ErrorCode::InvalidInput),
        ("off", ErrorCode::NotImplemented),
        ("listen", ErrorCode::NotImplemented),
    ] {
        let rig = Rig::new();
        let old = rig.request();
        rig.session.page_replaced(&rig.events);

        assert_eq!(
            refusal(rig.run(old, &start_args(mode, true))).0,
            code,
            "{mode}"
        );
        assert!(rig.fake.opened.lock().unwrap().is_empty(), "{mode}");
    }
}

/// A request of the old page waits while a new page loads and asks too; a third
/// request arrives before the last of them is read. Gives the three pages read.
fn read_across_a_page_load(rig: &Rig) -> [PageId; 3] {
    rig.session.start_requested();
    rig.session.page_replaced(&rig.events);
    rig.session.start_requested();
    let first = rig.session.take_requested_page();
    rig.session.start_requested();
    let second = rig.session.take_requested_page();
    [first, second, rig.session.take_requested_page()]
}

#[test]
fn a_waiting_old_request_never_takes_a_newer_page() {
    let rig = Rig::new();

    for page in read_across_a_page_load(&rig) {
        assert_eq!(
            refusal(rig.run(page, &start_args("speak", true))),
            (ErrorCode::NoMeeting, NO_MEETING.to_string())
        );
    }

    assert!(rig.fake.asked.lock().unwrap().is_empty(), "no setup check");
    assert!(rig.fake.opened.lock().unwrap().is_empty(), "no microphone");
    assert!(rig.events.all().is_empty(), "{:?}", rig.events.all());
    assert!(!rig.session.is_active());
    assert!(!rig.session.privacy_policy().is_session_active());
}

#[test]
fn a_start_runs_again_when_no_request_waits() {
    let rig = Rig::new();
    for page in read_across_a_page_load(&rig) {
        assert_eq!(
            refusal(rig.run(page, &start_args("speak", true))).0,
            ErrorCode::NoMeeting
        );
    }

    rig.start().expect("the next start runs");

    assert_eq!(rig.events.statuses(), [Starting, Running]);
    assert_eq!(rig.fake.open_captures(), 1);
}

#[test]
fn two_waiting_starts_of_one_page_behave_as_today() {
    let rig = Rig::new();
    rig.session.page_replaced(&rig.events);
    rig.session.start_requested();
    rig.session.start_requested();
    let first = rig.session.take_requested_page();
    let second = rig.session.take_requested_page();

    rig.run(first, &start_args("speak", true))
        .expect("the first start runs");

    assert_eq!(rig.events.statuses(), [Starting, Running]);
    assert_eq!(
        refusal(rig.run(second, &start_args("speak", true))).0,
        ErrorCode::MeetingRunning
    );
}
