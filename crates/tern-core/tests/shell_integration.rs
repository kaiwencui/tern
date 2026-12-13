//! zsh started with the shell integration, as the app starts it: it
//! reports each command line, and reads the user's startup files exactly
//! as it does without the integration, whether or not ZDOTDIR is set.

mod common;

use std::fs;
use std::path::{Path, PathBuf};

use common::{Harness, spawn};
use tern_core::{SessionConfig, shell_integration};

/// A scratch folder for one test, removed first if a run left it.
fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("si-{name}"));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("scratch");
    dir
}

/// Startup files that each log their name, ZDOTDIR as they see it, and
/// whether the integration's variable is still around.
fn startup_files(dir: &Path, tag: &str, extra_zshenv: &str) {
    fs::create_dir_all(dir).expect("dir");
    for file in [".zshenv", ".zprofile", ".zshrc", ".zlogin"] {
        let mut text = format!(
            "print -r -- \"{tag}{file} ZDOTDIR=${{ZDOTDIR-unset}} carried=${{+TERN_ZSH_ZDOTDIR}}\" >> $LOG\n"
        );
        if file == ".zshenv" {
            text.push_str(extra_zshenv);
        }
        if file == ".zshrc" {
            text.push_str("PS1='%# '\nunsetopt PROMPT_SP\nunset HISTFILE\n");
        }
        fs::write(dir.join(file), text).expect("startup file");
    }
}

/// Starts zsh as a login shell with exactly this environment besides the
/// basics, and waits for its prompt.
fn zsh(home: &Path, log: &Path, env: &[(&str, &str)]) -> Harness {
    let mut argv: Vec<String> = vec![
        "/usr/bin/env".into(),
        "-i".into(),
        format!("HOME={}", home.display()),
        format!("LOG={}", log.display()),
        "PATH=/usr/bin:/bin".into(),
        "TERM=xterm-256color".into(),
    ];
    argv.extend(env.iter().map(|(k, v)| format!("{k}={v}")));
    argv.extend(["/bin/zsh".into(), "-l".into()]);
    let h = spawn(SessionConfig {
        // Wide enough that a line naming a folder of a deep checkout or
        // build directory is not cut at the edge.
        cols: 500,
        command: Some(argv),
        working_dir: Some(home.to_path_buf()),
        ..SessionConfig::default()
    });
    h.wait_text("the prompt", |t| prompts(t) > 0);
    h
}

/// Prompts on the screen: the startup files' `% `, or zsh's own
/// `user@host ~ % ` when none of them ran.
fn prompts(text: &str) -> usize {
    text.lines()
        .filter(|l| l.trim_end().ends_with('%') || l.contains("% "))
        .count()
}

/// Runs a command line and waits for the next prompt.
fn run(h: &Harness, line: &str) -> String {
    let before = prompts(&h.session.text());
    h.session.write(format!("{line}\r").as_bytes());
    h.wait_text("the next prompt", |t| prompts(t) > before)
}

/// Has the shell say how it sees ZDOTDIR, as the last line of the screen
/// before the prompt.
fn zdotdir_seen(h: &Harness) -> String {
    let text = run(
        h,
        "print -r -- \"seen ${+ZDOTDIR}:${ZDOTDIR-}:${+TERN_ZSH_ZDOTDIR}\"",
    );
    text.lines()
        .rev()
        .find_map(|l| l.strip_prefix("seen "))
        .expect("the answer")
        .to_string()
}

/// One way of starting zsh: with the integration or without, and the
/// user's own ZDOTDIR (None: not set).
struct Case<'a> {
    integration: Option<&'a Path>,
    user_zdotdir: Option<&'a str>,
}

impl Case<'_> {
    fn env(&self) -> Vec<(&str, String)> {
        match (self.integration, self.user_zdotdir) {
            // What the app sets (see pty::start_zsh_in).
            (Some(dir), own) => {
                let mut env = vec![("ZDOTDIR", dir.display().to_string())];
                if let Some(own) = own {
                    env.push(("TERN_ZSH_ZDOTDIR", own.to_string()));
                }
                env
            }
            (None, Some(own)) => vec![("ZDOTDIR", own.to_string())],
            (None, None) => Vec::new(),
        }
    }
}

/// Starts zsh both ways and checks it read the same files in the same
/// order, ending with the same ZDOTDIR; returns what it logged and what
/// the integrated shell reported for three command lines.
fn compare(name: &str, home: &Path, user_zdotdir: Option<&str>) -> (String, Vec<String>) {
    let base = scratch(name);
    let integration = base.join("integration");
    shell_integration::install(&integration).expect("install");
    let zdot = integration.join("zsh");
    let mut logs = Vec::new();
    let mut seen = Vec::new();
    let mut commands = Vec::new();
    for integration in [None, Some(zdot.as_path())] {
        let case = Case {
            integration,
            user_zdotdir,
        };
        let log = base.join(format!("log-{}", integration.is_some()));
        let env = case.env();
        let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let h = zsh(home, &log, &env);
        seen.push(zdotdir_seen(&h));
        run(&h, "true");
        run(&h, "false");
        run(&h, "(exit 7)");
        // A line with nothing on it runs nothing.
        run(&h, "");
        h.events.wait("the reports", |r| {
            integration.is_none() || r.commands.len() >= 8
        });
        commands.push(h.events.with(|r| r.commands.clone()));
        logs.push(fs::read_to_string(&log).unwrap_or_default());
    }
    assert_eq!(
        logs[0], logs[1],
        "the same startup files, in the same order"
    );
    assert_eq!(seen[0], seen[1], "the same ZDOTDIR afterwards");
    assert!(commands[0].is_empty(), "without it nothing is reported");
    (logs.remove(1), commands.remove(1))
}

const REPORTED: [&str; 8] = [
    // The command that asked about ZDOTDIR.
    "started",
    "finished Some(0)",
    "started",
    "finished Some(0)",
    "started",
    "finished Some(1)",
    "started",
    "finished Some(7)",
];

#[test]
fn without_zdotdir_the_files_in_home_are_read() {
    let base = scratch("home-case");
    let home = base.join("home");
    startup_files(&home, "home", "");
    let (log, commands) = compare("unset", &home, None);
    assert_eq!(
        log.lines().collect::<Vec<_>>(),
        [
            "home.zshenv ZDOTDIR=unset carried=0",
            "home.zprofile ZDOTDIR=unset carried=0",
            "home.zshrc ZDOTDIR=unset carried=0",
            "home.zlogin ZDOTDIR=unset carried=0",
        ]
    );
    assert_eq!(commands, REPORTED);
}

#[test]
fn with_zdotdir_set_the_files_there_are_read() {
    let base = scratch("zdot-case");
    let home = base.join("home");
    let zdot = base.join("zdot");
    startup_files(&home, "home", "");
    startup_files(&zdot, "zdot", "");
    let own = zdot.display().to_string();
    let (log, commands) = compare("set", &home, Some(&own));
    let want: Vec<String> = [".zshenv", ".zprofile", ".zshrc", ".zlogin"]
        .iter()
        .map(|f| format!("zdot{f} ZDOTDIR={own} carried=0"))
        .collect();
    assert_eq!(log.lines().collect::<Vec<_>>(), want);
    assert_eq!(commands, REPORTED);
}

#[test]
fn a_zshenv_that_moves_zdotdir_is_followed() {
    // As with ZDOTDIR=~/.config/zsh exported from ~/.zshenv.
    let base = scratch("moved-case");
    let home = base.join("home");
    let config = base.join("config-zsh");
    startup_files(
        &home,
        "home",
        &format!("export ZDOTDIR={}\n", config.display()),
    );
    startup_files(&config, "config", "");
    let (log, commands) = compare("moved", &home, None);
    let c = config.display();
    assert_eq!(
        log.lines().collect::<Vec<_>>(),
        [
            "home.zshenv ZDOTDIR=unset carried=0".to_string(),
            format!("config.zprofile ZDOTDIR={c} carried=0"),
            format!("config.zshrc ZDOTDIR={c} carried=0"),
            format!("config.zlogin ZDOTDIR={c} carried=0"),
        ]
    );
    assert_eq!(commands, REPORTED);
}

#[test]
fn an_empty_zdotdir_stays_empty() {
    // zsh then looks in the root folder rather than in HOME.
    let base = scratch("empty-case");
    let home = base.join("home");
    startup_files(&home, "home", "");
    let (log, _) = compare("empty", &home, Some(""));
    assert_eq!(log, "");
}

#[test]
fn the_app_starts_zsh_with_the_integration_and_the_users_zdotdir() {
    // The way the app starts the login shell, not by hand as above.
    let base = scratch("app-case");
    let integration = base.join("integration");
    shell_integration::install(&integration).expect("install");
    let home = base.join("home");
    let zdot = base.join("zdot");
    startup_files(&home, "home", "");
    startup_files(&zdot, "zdot", "");
    let log = base.join("log");
    let h = spawn(SessionConfig {
        cols: 500,
        shell: Some("/bin/zsh".into()),
        env: vec![
            ("ZDOTDIR".into(), zdot.display().to_string()),
            ("LOG".into(), log.display().to_string()),
        ],
        zsh_dotdir: Some(integration.join("zsh")),
        ..SessionConfig::default()
    });
    h.wait_text("the prompt", |t| t.lines().any(|l| l == "%"));
    assert_eq!(zdotdir_seen(&h), format!("1:{}:0", zdot.display()));
    run(&h, "false");
    h.events.wait("the reports", |r| r.commands.len() >= 4);
    assert_eq!(
        h.events.with(|r| r.commands.clone()),
        ["started", "finished Some(0)", "started", "finished Some(1)"]
    );
    let log = fs::read_to_string(&log).expect("log");
    assert!(log.starts_with("zdot.zshenv"), "{log}");
    assert!(!log.contains("home."), "{log}");
}

#[test]
fn bash_reports_command_lines_when_it_sources_the_script() {
    // macOS's /bin/bash is 3.2, which has no PS0: the DEBUG trap is used.
    let base = scratch("bash-case");
    let integration = base.join("integration");
    shell_integration::install(&integration).expect("install");
    let home = base.join("home");
    fs::create_dir_all(&home).expect("home");
    // A prompt command of the user's own, which must not count as a
    // command line, loaded before the script as the script asks.
    fs::write(
        home.join(".bashrc"),
        format!(
            "PS1='% '\nPROMPT_COMMAND='_mine=$((_mine+1)); true'\nsource {}/tern.bash\n",
            integration.display()
        ),
    )
    .expect("bashrc");
    let argv = vec![
        "/usr/bin/env".into(),
        "-i".into(),
        format!("HOME={}", home.display()),
        "PATH=/usr/bin:/bin".into(),
        "TERM=xterm-256color".into(),
        "/bin/bash".into(),
        "--rcfile".into(),
        home.join(".bashrc").display().to_string(),
        "-i".into(),
    ];
    let h = spawn(SessionConfig {
        command: Some(argv),
        working_dir: Some(home.clone()),
        ..SessionConfig::default()
    });
    h.wait_text("the prompt", |t| prompts(t) > 0);
    run(&h, "true");
    run(&h, "false");
    run(&h, "");
    run(&h, "(exit 7) | cat; (exit 4)");
    let text = run(&h, "echo mine=$_mine");
    h.events.wait("the reports", |r| r.commands.len() >= 8);
    assert_eq!(
        h.events.with(|r| r.commands.clone()),
        [
            "started",
            "finished Some(0)",
            "started",
            "finished Some(1)",
            "started",
            "finished Some(4)",
            "started",
            "finished Some(0)",
        ]
    );
    // The user's prompt command still ran at every prompt.
    assert!(text.contains("mine=5"), "{text}");

    // Bash prints the next prompt right after an unterminated output line.
    for (command, expected) in [
        ("printf beta", "beta"),
        ("printf 'line1\\nline2'", "line1\nline2"),
    ] {
        run(&h, command);
        h.session.select_last_output();
        assert_eq!(h.session.selection_text().as_deref(), Some(expected));
        h.session.selection_clear();
    }
}

#[test]
fn the_prompt_is_marked_on_its_own_line_after_output_without_a_newline() {
    // zsh's PROMPT_SP (on by default) moves the prompt down a line when the
    // output before it did not end its line. The prompt's mark must go with
    // it, so the output's last line still counts as output; also with a
    // prompt theme that sets PS1 afresh before every prompt.
    for theme in [false, true] {
        let name = if theme { "mark-theme" } else { "mark-plain" };
        let base = scratch(name);
        let integration = base.join("integration");
        shell_integration::install(&integration).expect("install");
        let home = base.join("home");
        fs::create_dir_all(&home).expect("home");
        let mut zshrc = String::from("PS1='%# '\nunset HISTFILE\n");
        if theme {
            zshrc.push_str(
                "autoload -Uz add-zsh-hook\n_theme() { PS1=\"[t$((++n))]%# \" }\n\
                 add-zsh-hook precmd _theme\n",
            );
        }
        fs::write(home.join(".zshrc"), zshrc).expect("zshrc");
        let zdot = integration.join("zsh").display().to_string();
        let h = zsh(&home, &base.join("log"), &[("ZDOTDIR", &zdot)]);
        for (line, ended) in [
            ("printf 'one\\ntwo'", false),
            ("printf 'one\\ntwo\\n'", true),
        ] {
            let screen = run(&h, line);
            h.session.select_last_output();
            let text = h.session.selection_text().unwrap_or_default();
            let lines: Vec<&str> = text.lines().collect();
            assert!(
                lines.len() == 2 && lines[0] == "one" && lines[1].starts_with("two"),
                "theme {theme}, newline at the end {ended}: selected {text:?} of\n{screen}"
            );
        }
    }
}
