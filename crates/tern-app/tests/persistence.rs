//! Saving open windows, tabs, splits and directories, and restoring them
//! at launch. Each test's app has a session file of its own (see
//! tests/support), never the user's.
//!
//! These tests open windows, so they are ignored by default. Run them with
//!
//!     cargo test -p tern-app -- --include-ignored --test-threads=1
//!
//! See tests/support for the environment they read.

mod support;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use support::{App, read, session_path, test_dir, windows};

/// A folder of the test directory, made if missing, as the app names it.
fn folder(name: &str) -> PathBuf {
    let dir = test_dir().join(name);
    std::fs::create_dir_all(&dir).expect("folder");
    std::fs::canonicalize(&dir).expect("canonical folder")
}

/// Waits until the session file passes the test, without quitting the app.
fn wait_saved(name: &str, what: &str, test: impl Fn(&str) -> bool) -> String {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let text = read(&session_path(name));
        if test(&text) {
            return text;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {what}; the session file has:\n{text}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
#[ignore = "opens windows"]
fn launching_with_a_folder_restores_the_saved_windows_and_adds_the_folder() {
    let kept = folder("kept-dir");
    let opened = folder("opened-dir");
    let saved = format!(
        "tern-session 1\ngroup 120 120 700 450 13 0\ntab \"kept\"\nlayout *1\npane 1 \"{}\"\n",
        kept.display()
    );
    let mut app = App::launch_full("pf", "", &[opened.to_str().expect("utf-8")], Some(&saved));
    let state = app.wait_for("the saved window and the folder's", |s| {
        windows(s).len() == 2
    });
    let names: Vec<String> = windows(&state)
        .iter()
        .map(|w| w.get("tab_name").as_str().unwrap_or("-").to_string())
        .collect();
    assert!(names.contains(&"kept".to_string()), "{names:?}");
    let cwds: Vec<String> = app
        .all_panes()
        .iter()
        .map(|p| p.get("cwd").as_str().unwrap_or("").to_string())
        .collect();
    for dir in [&kept, &opened] {
        let dir = dir.display().to_string();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !app
            .all_panes()
            .iter()
            .any(|p| p.get("cwd").as_str() == Some(dir.as_str()))
        {
            assert!(Instant::now() < deadline, "no pane in {dir}: {cwds:?}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    app.quit();
    // Quitting keeps both.
    let text = read(&session_path("pf"));
    assert!(text.contains("tab \"kept\""), "{text}");
    assert!(text.contains(&opened.display().to_string()), "{text}");
}

#[test]
#[ignore = "opens windows"]
fn the_session_is_saved_as_it_changes() {
    let mut app = App::launch("ps", &[]);
    app.wait_prompt();
    app.ok("action new_tab");
    app.ok("action split:right");
    // Saved while the app runs, not only when it quits.
    let text = wait_saved("ps", "two tabs, one split", |t| {
        t.lines().filter(|l| l.starts_with("tab ")).count() == 2
            && t.lines().any(|l| l.starts_with("layout h"))
    });
    assert!(text.starts_with("tern-session 1\n"), "{text}");
    // A tab closed is saved too.
    app.ok("action close_tab");
    wait_saved("ps", "one tab", |t| {
        t.lines().filter(|l| l.starts_with("tab ")).count() == 1
    });
    app.quit();
}

/// A saved session with one window, its tab named after who saved it.
fn saved_by(owner: &str) -> String {
    let dir = folder("saved-dir");
    format!(
        "tern-session 1\ngroup 120 120 700 450 13 0\ntab \"{owner}\"\nlayout *1\npane 1 \"{}\"\n",
        dir.display()
    )
}

/// Changes what a session would save: a new tab, split, and a moment for
/// any save to happen.
fn change_windows(app: &mut App) {
    app.wait_prompt();
    app.ok("action new_tab");
    app.ok("action split:right");
    app.wait_for("the new tab", |s| windows(s).len() == 2);
    std::thread::sleep(Duration::from_secs(3));
}

#[test]
#[ignore = "opens windows"]
fn a_launch_with_a_command_leaves_the_saved_session_alone() {
    let saved = saved_by("mine");
    let mut app = App::launch_full("pe", "", &["-e", "/bin/zsh"], Some(&saved));
    let state = app.wait_for("the window", |s| windows(s).len() == 1);
    assert_eq!(
        windows(&state)[0].get("tab_name").as_str(),
        None,
        "nothing restored"
    );
    change_windows(&mut app);
    assert_eq!(read(&session_path("pe")), saved, "while it runs");
    app.ok("action close_window");
    app.wait_exit();
    assert_eq!(read(&session_path("pe")), saved, "after it quit");
}

#[test]
#[ignore = "opens windows"]
fn a_launch_with_saving_turned_off_leaves_the_saved_session_alone() {
    let saved = saved_by("mine");
    let mut app = App::launch_full("pn", "window-save-state = never\n", &[], Some(&saved));
    let state = app.wait_for("the window", |s| windows(s).len() == 1);
    assert_eq!(
        windows(&state)[0].get("tab_name").as_str(),
        None,
        "nothing restored"
    );
    change_windows(&mut app);
    app.quit();
    assert_eq!(read(&session_path("pn")), saved);
}

#[test]
#[ignore = "opens windows"]
fn a_second_instance_neither_restores_nor_saves_the_session() {
    let file = session_path("p1");
    std::fs::write(&file, saved_by("first")).expect("session file");
    let mut first = App::launch_sharing("p1", "", &[], &file);
    let state = first.wait_for("the restored window", |s| windows(s).len() == 1);
    assert_eq!(windows(&state)[0].get("tab_name").as_str(), Some("first"));
    first.wait_prompt();
    // The first one saves what it restored, as it would any change.
    let kept = wait_saved("p1", "the first instance's session", |t| {
        t.contains("tab \"first\"")
    });

    let mut second = App::launch_sharing("p2", "", &[], &file);
    let state = second.wait_for("its window", |s| windows(s).len() == 1);
    assert_eq!(
        windows(&state)[0].get("tab_name").as_str(),
        None,
        "not restored twice"
    );
    change_windows(&mut second);
    assert_eq!(
        read(&file),
        kept,
        "the second one saved nothing while it ran"
    );
    second.quit();
    assert_eq!(read(&file), kept, "or when it quit");

    // The first one still keeps it up to date.
    first.ok("action new_tab");
    wait_saved("p1", "the first instance's new tab", |t| {
        t.lines().filter(|l| l.starts_with("tab ")).count() == 2
    });
    first.quit();
}
