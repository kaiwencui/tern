//! What a tab says about the work going on in it: a spinner while a
//! command runs, a progress ring a program reports, a dot for a bell or a
//! command that ended or failed while the tab was not in front.
//!
//! These tests open windows, so they are ignored by default. Run them with
//!
//!     cargo test -p tern-app -- --include-ignored --test-threads=1
//!
//! See tests/support for the environment they read.

mod support;

use std::time::{Duration, Instant};

use support::{App, window};

/// The programs these tests judge (see the helper).
fn program(args: &str) -> String {
    format!(
        "perl {}/tests/helpers/activity.pl {args}",
        env!("CARGO_MANIFEST_DIR")
    )
}

/// The helper that prints the bytes a program receives, with these modes on.
fn echo(modes: &str) -> String {
    format!(
        "perl {}/tests/helpers/bytes.pl {modes}",
        env!("CARGO_MANIFEST_DIR")
    )
}

fn activity(app: &mut App, id: i64) -> String {
    window(&app.state(), id).get("activity").str().to_string()
}

fn wait_activity(app: &mut App, id: i64, what: &str, test: impl Fn(&str) -> bool) {
    app.wait_for(what, |s| test(window(s, id).get("activity").str()));
}

/// Starts a program in the first window and waits until it has started and
/// whatever its start looked like has passed.
fn start(app: &mut App, line: &str) -> i64 {
    app.wait_prompt();
    let id = app.first_window().get("id").int();
    app.type_line(&format!("clear; {line}"));
    app.wait_screen("the program", |s| s.starts_with("READY"));
    std::thread::sleep(Duration::from_secs(4));
    id
}

/// Every activity a window showed while f ran, then for a while after.
fn seen_during(
    app: &mut App,
    id: i64,
    after: Duration,
    mut f: impl FnMut(&mut App),
) -> Vec<String> {
    let mut seen = vec![activity(app, id)];
    f(app);
    let end = Instant::now() + after;
    while Instant::now() < end {
        seen.push(activity(app, id));
        std::thread::sleep(Duration::from_millis(50));
    }
    seen.dedup();
    seen
}

fn no_spinner(seen: &[String], what: &str) {
    assert!(
        !seen.iter().any(|a| a == "spinner"),
        "{what} showed a spinner: {seen:?}"
    );
}

#[test]
#[ignore = "opens windows"]
fn typing_into_an_interactive_program_is_not_work() {
    let mut app = App::launch("ak", &[]);
    let id = start(&mut app, &echo(""));
    let seen = seen_during(&mut app, id, Duration::from_millis(2500), |app| {
        app.ok("text a");
        std::thread::sleep(Duration::from_millis(100));
        app.ok("text b");
    });
    app.wait_screen("the echo", |s| s.contains("GOT:b"));
    no_spinner(&seen, "the echo of two keys");
    app.quit();
}

#[test]
#[ignore = "opens windows"]
fn mouse_reports_and_what_answers_them_are_not_work() {
    let mut app = App::launch("am", &[]);
    let id = start(&mut app, &echo("1003 1006"));
    let seen = seen_during(&mut app, id, Duration::from_secs(1), |app| {
        for i in 0..40 {
            app.ok(&format!("mouse move {} 40", 20 + i * 4));
            if activity(app, id) == "spinner" {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    });
    app.wait_screen("the reports", |s| s.contains("GOT:<1b>[<35;"));
    no_spinner(&seen, "moving the mouse");
    app.quit();
}

#[test]
#[ignore = "opens windows"]
fn focus_reports_are_not_work() {
    let mut app = App::launch("af", &[]);
    let id = start(&mut app, &echo("1004"));
    let seen = seen_during(&mut app, id, Duration::from_secs(1), |app| {
        for i in 0..24 {
            app.ok(if i % 2 == 0 {
                "focus-window on"
            } else {
                "focus-window off"
            });
            std::thread::sleep(Duration::from_millis(80));
        }
    });
    app.wait_screen("the reports", |s| s.contains("GOT:<1b>[O"));
    no_spinner(&seen, "focus coming and going");
    app.quit();
}

#[test]
#[ignore = "opens windows"]
fn a_redraw_after_a_resize_is_not_work() {
    let mut app = App::launch("aw", &[]);
    let id = start(&mut app, &program("winch"));
    let seen = seen_during(&mut app, id, Duration::from_secs(1), |app| {
        for i in 0..12 {
            app.ok(&format!(
                "resize {} {}",
                600 + (i % 2) * 40,
                380 + (i % 2) * 20
            ));
            std::thread::sleep(Duration::from_millis(150));
        }
    });
    app.wait_screen("the redraws", |s| s.contains("xxxx"));
    no_spinner(&seen, "resizing");
    app.quit();
}

#[test]
#[ignore = "opens windows"]
fn a_program_that_redraws_now_and_then_is_not_work() {
    let mut app = App::launch("ap", &[]);
    // As htop or watch do: a short redraw every second or two.
    let id = start(&mut app, &program("every 1.2 8"));
    let seen = seen_during(&mut app, id, Duration::from_secs(6), |_| {});
    app.wait_screen("the redraws", |s| s.contains("..."));
    no_spinner(&seen, "a redraw every 1.2 s");
    app.quit();
}

#[test]
#[ignore = "opens windows"]
fn an_interactive_program_streaming_output_is_work() {
    let mut app = App::launch("as", &[]);
    let id = start(&mut app, &program("bursts 0.5 3 100 1"));
    wait_activity(&mut app, id, "the spinner", |a| a == "spinner");
    wait_activity(&mut app, id, "the spinner to stop", |a| a != "spinner");
    app.quit();
}

#[test]
#[ignore = "opens windows"]
fn a_hidden_tab_keeps_showing_its_work() {
    let mut app = App::launch("ah", &[]);
    app.wait_prompt();
    let id = app.first_window().get("id").int();
    // Two bursts of output, the first a few seconds after it starts.
    app.type_line(&format!("clear; {}", program("bursts 3 2 6 2")));
    app.wait_screen("the program", |s| s.starts_with("READY"));
    app.ok("action new_tab");
    app.wait_for("the first tab hidden", |s| {
        window(s, id).get("occluded").bool()
    });
    wait_activity(&mut app, id, "the first burst", |a| a == "spinner");
    wait_activity(&mut app, id, "the end of the first burst", |a| {
        a != "spinner"
    });
    wait_activity(&mut app, id, "the second burst", |a| a == "spinner");
    app.quit();
}

#[test]
#[ignore = "opens windows"]
fn progress_goes_when_the_program_that_reported_it_ends() {
    // Without shell integration, so the program's end is all there is to go by.
    let mut app = App::launch_with("ag", "shell-integration = false\n", &[]);
    app.wait_prompt();
    let id = app.first_window().get("id").int();
    app.type_line(&program("progress 40 2"));
    wait_activity(&mut app, id, "the progress", |a| a == "progress:40");
    app.wait_prompt();
    wait_activity(&mut app, id, "the progress gone", |a| {
        !a.starts_with("progress")
    });
    app.quit();
}

#[test]
#[ignore = "opens windows"]
fn progress_goes_when_the_program_that_reported_it_is_killed() {
    let mut app = App::launch_with("ai", "shell-integration = false\n", &[]);
    app.wait_prompt();
    let id = app.first_window().get("id").int();
    app.type_line(&program("progress 70 100"));
    wait_activity(&mut app, id, "the progress", |a| a == "progress:70");
    app.ok("key ctrl+c");
    app.wait_prompt();
    wait_activity(&mut app, id, "the progress gone", |a| {
        !a.starts_with("progress")
    });
    app.quit();
}

#[test]
#[ignore = "opens windows"]
fn the_shell_says_when_a_command_runs_and_how_it_ended() {
    // The tests' windows are never key, so every command that ends leaves
    // a dot, until the window is.
    let mut app = App::launch("ac", &[]);
    app.wait_prompt();
    let id = app.first_window().get("id").int();
    app.type_line("false");
    wait_activity(&mut app, id, "the failure", |a| a == "failed");
    app.ok("focus-window on");
    wait_activity(&mut app, id, "the dot gone", |a| a == "none");
    app.type_line("false");
    app.wait_prompt();
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(activity(&mut app, id), "none", "seen as it happened");
    app.ok("focus-window off");
    // A loop of the shell's own, with no program in the foreground: only
    // the shell can tell that it runs.
    app.type_line(
        "zmodload zsh/datetime; s=$EPOCHREALTIME; while (( EPOCHREALTIME - s < 4 )); do :; done",
    );
    wait_activity(&mut app, id, "the spinner", |a| a == "spinner");
    wait_activity(&mut app, id, "the end", |a| a == "unread");
    app.quit();
}

#[test]
#[ignore = "opens windows"]
fn a_quiet_command_ends_without_shell_integration() {
    // Nothing tells of the end but the prompt the shell prints after it;
    // no timer looks for it meanwhile.
    let mut app = App::launch_with("aq", "shell-integration = false\n", &[]);
    app.wait_prompt();
    let id = app.first_window().get("id").int();
    app.type_line("sleep 3");
    wait_activity(&mut app, id, "the spinner", |a| a == "spinner");
    wait_activity(&mut app, id, "the end", |a| a == "unread");
    app.quit();
}

#[test]
#[ignore = "opens windows"]
fn progress_goes_when_the_shell_says_the_command_ended() {
    let mut app = App::launch("ae", &[]);
    app.wait_prompt();
    let id = app.first_window().get("id").int();
    app.type_line(&program("progress 30 2"));
    wait_activity(&mut app, id, "the progress", |a| a == "progress:30");
    wait_activity(&mut app, id, "the progress gone", |a| {
        !a.starts_with("progress")
    });
    app.quit();
}

#[test]
#[ignore = "opens windows"]
fn a_burst_of_notifications_posts_one() {
    // As the bell sounds at most once a second, a program cannot flood the
    // Notification Center or keep the Dock icon bouncing.
    let mut app = App::launch("an", &[]);
    app.wait_prompt();
    app.type_line(r"for i in 1 2 3 4 5 6; do printf '\e]9;note %s\a' $i; done; printf '\e]777;notify;T;last\a'");
    app.wait_prompt();
    std::thread::sleep(Duration::from_millis(300));
    let state = app.state();
    let desktop = state.get("desktop").strs();
    let notes: Vec<&&str> = desktop
        .iter()
        .filter(|d| d.starts_with("notify "))
        .collect();
    assert_eq!(notes.len(), 1, "{desktop:?}");
    assert_eq!(
        desktop.iter().filter(|d| **d == "bounce").count(),
        1,
        "{desktop:?}"
    );
    app.quit();
}
