//! What the app learns about the work in a session: the commands a shell
//! reports, when input last went to the program, when output arrived and
//! for how long it has kept arriving, and which job has the terminal.

mod common;

use std::time::{Duration, Instant};

use common::{TIMEOUT, sh, spawn};
use tern_core::SessionConfig;

#[test]
fn commands_the_shell_reports_reach_the_app() {
    let h =
        sh(r"printf '\033]133;C\007'; printf '\033]133;D;3\007'; printf '\033]133;D\007'; sleep 5");
    h.events.wait("both commands", |r| r.commands.len() == 3);
    assert_eq!(
        h.events.with(|r| r.commands.clone()),
        ["started", "finished Some(3)", "finished None"]
    );
}

#[test]
fn input_focus_reports_and_resizes_count_as_input() {
    // Asks for focus reports, then waits.
    let h = sh(r"printf '\033[?1004hready'; sleep 5");
    h.wait_for("ready");
    assert_eq!(h.session.last_input(), None, "nothing was sent yet");
    let wrote = Instant::now();
    h.session.write(b"x");
    let after_write = h.session.last_input().expect("the write counts");
    assert!(after_write >= wrote);
    std::thread::sleep(Duration::from_millis(20));
    // A focus report goes to the program as input does.
    h.session.focus(false);
    h.wait_until("the focus report", || {
        h.session.last_input().is_some_and(|t| t > after_write)
    });
    let after_focus = h.session.last_input().unwrap();
    std::thread::sleep(Duration::from_millis(20));
    // A resize makes programs redraw.
    h.session.resize(81, 25, 8, 16);
    let after_resize = h.session.last_input().unwrap();
    assert!(after_resize > after_focus);
    std::thread::sleep(Duration::from_millis(20));
    // Repeating the size sends nothing.
    h.session.resize(81, 25, 8, 16);
    assert_eq!(h.session.last_input(), Some(after_resize));
}

#[test]
fn output_arrival_and_its_streaks_are_timed() {
    let h = sh(
        "i=0; while [ $i -lt 20 ]; do printf .; sleep 0.05; i=$((i+1)); done; \
                sleep 1; printf x; sleep 5",
    );
    let start = Instant::now();
    h.wait_for("x");
    let out = h.session.output_activity();
    let last = out.last.expect("output arrived");
    let streak = out.streak_start.expect("a streak");
    assert!(last > start && last <= Instant::now());
    // The x came alone, a second after the dots: a streak of its own.
    assert_eq!(streak, last);
    // While the dots came, they were one streak lasting most of a second.
    let h = sh("i=0; while [ $i -lt 20 ]; do printf .; sleep 0.05; i=$((i+1)); done; sleep 5");
    h.wait_for("....................");
    let out = h.session.output_activity();
    let span = out.last.unwrap() - out.streak_start.unwrap();
    assert!(span >= Duration::from_millis(700), "{span:?}");
}

#[test]
fn a_wakeup_can_be_taken_without_a_snapshot() {
    let h = sh("printf a; read x; printf b; read y; printf c; sleep 5");
    h.events.wait("the first wakeup", |r| r.wakeups >= 1);
    h.wait_for("a");
    let woken = h.events.with(|r| r.wakeups);
    // Without a snapshot, more output brings no more wakeups...
    h.session.write(b"\n");
    h.wait_for("b");
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(h.events.with(|r| r.wakeups), woken);
    // ...until the app has taken note of the last one.
    h.session.rearm_wakeup();
    h.session.write(b"\n");
    h.events
        .wait("a wakeup after rearming", |r| r.wakeups > woken);
}

#[test]
fn the_job_that_has_the_terminal_is_known() {
    let h = spawn(SessionConfig {
        command: Some(vec!["/bin/sleep".into(), "5".into()]),
        ..SessionConfig::default()
    });
    let deadline = Instant::now() + TIMEOUT;
    while h.session.foreground_group().is_none() {
        assert!(Instant::now() < deadline, "no foreground job");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        h.session.foreground_group(),
        Some(h.session.child_pid() as i32)
    );
}
