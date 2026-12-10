//! Saving and restoring open windows, tabs, split trees and working
//! directories in the app's state directory. The session is saved shortly
//! after anything it holds changes, and when the app quits.
//!
//! Only the launch that restored the session saves it (see [claim]): one
//! started with -e, with saving turned off, or while another instance has
//! the session, never writes or deletes the file.

use std::collections::HashSet;
use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use objc2::rc::Retained;
use objc2_app_kit::{NSScreen, NSWindow, NSWindowTabbingMode};
use objc2_foundation::{NSPoint, NSRect, NSSize};
use tern_config::{Config, WindowSaveState};
use tern_layout::Layout;
use tern_types::PaneId;

use super::{App, MAX_FONT_SIZE, MIN_FONT_SIZE, Placement};
use crate::Options;
use crate::identity;
use crate::pane::{FrameRequest, Launch, Pane, cell_size, new_pane_id};

#[derive(Clone, Debug, PartialEq)]
pub struct SavedSession {
    pub groups: Vec<SavedGroup>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SavedGroup {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub font_size: f32,
    pub selected: usize,
    pub tabs: Vec<SavedTab>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SavedTab {
    pub name: Option<String>,
    pub color: Option<tern_types::Rgb>,
    pub layout: String,
    pub panes: Vec<(PaneId, Option<PathBuf>)>,
}

impl SavedSession {
    pub fn first_working_dir(&self) -> Option<PathBuf> {
        self.groups
            .first()?
            .tabs
            .first()?
            .panes
            .first()
            .and_then(|(_, dir)| dir.clone())
            .filter(|p| p.is_dir())
    }
}

/// How long after a change the session is saved: changes that come
/// together (a window dragged, a burst of output that changes directory)
/// are saved once.
const SAVE_DELAY: Duration = Duration::from_secs(1);

/// Whether the saved windows come back at launch. Paths given to open come
/// as windows of their own besides them.
pub fn should_restore(config: &Config, options: &Options) -> bool {
    config.window_save_state != WindowSaveState::Never && options.command.is_empty()
}

pub fn session_file_path(records_input: bool) -> Option<PathBuf> {
    session_file_path_in(
        std::env::var_os("TERN_SESSION_FILE"),
        records_input,
        std::env::var_os("XDG_STATE_HOME"),
        std::env::var_os("HOME"),
        identity::state_dir_name(),
    )
}

fn session_file_path_in(
    explicit: Option<OsString>,
    records_input: bool,
    xdg_state_home: Option<OsString>,
    home: Option<OsString>,
    app_directory: &str,
) -> Option<PathBuf> {
    if let Some(explicit) = explicit {
        let p = PathBuf::from(explicit);
        return (!p.as_os_str().is_empty()).then_some(p);
    }
    if records_input {
        return None;
    }
    // The XDG base directory spec says to ignore a relative path.
    let state_home = xdg_state_home
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .or_else(|| {
            let home = home.map(PathBuf::from).filter(|dir| dir.is_absolute())?;
            Some(home.join(".local/state"))
        })?;
    Some(state_home.join(app_directory).join("session"))
}

/// The session this launch restores and keeps up to date.
pub struct Claim {
    /// Held until the process exits; the kernel lets go of it then, even
    /// after a crash.
    pub lock: fs::File,
    /// What to restore: None when there was no file, or nothing in it.
    pub saved: Option<SavedSession>,
}

/// Claims the saved session for this launch, if it is the one to restore
/// and save it: a launch that restores windows at all (no -e, saving not
/// turned off) and that holds the lock beside the session file (no other
/// instance is using it). Any other launch leaves the file alone.
pub fn claim(config: &Config, options: &Options) -> Option<Claim> {
    if !should_restore(config, options) {
        return None;
    }
    claim_at(&session_file_path(options.control.is_some())?)
}

/// Claims the session file at path. A file this version cannot read (one
/// from a newer version, say) is kept under another name beside it, and
/// this run starts afresh and saves as usual.
fn claim_at(path: &Path) -> Option<Claim> {
    let lock = lock_beside(path)?;
    let saved = match fs::read_to_string(path) {
        Ok(text) => match parse_session(&text) {
            Some(saved) => Some(saved).filter(|s| !s.groups.is_empty()),
            None => {
                let kept = keep_unreadable(path);
                match &kept {
                    Ok(kept) => eprintln!(
                        "tern: {} is not a session this version can read; it was kept as {}",
                        path.display(),
                        kept.display()
                    ),
                    Err(e) => {
                        eprintln!(
                            "tern: {} is not a session this version can read, and cannot be \
                             kept aside ({e}); it is left as it is, and this run's windows \
                             are not saved",
                            path.display()
                        );
                        return None;
                    }
                }
                None
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            eprintln!("tern: cannot read {}: {e}", path.display());
            return None;
        }
    };
    Some(Claim { lock, saved })
}

/// Moves an unreadable session file aside, to a name not yet taken:
/// session.unreadable, then session.unreadable.2 and so on.
fn keep_unreadable(path: &Path) -> std::io::Result<PathBuf> {
    let name = path
        .file_name()
        .map_or_else(|| "session".into(), |n| n.to_string_lossy().into_owned());
    for n in 1..1000 {
        let suffix = if n == 1 {
            String::new()
        } else {
            format!(".{n}")
        };
        let kept = path.with_file_name(format!("{name}.unreadable{suffix}"));
        if fs::symlink_metadata(&kept).is_err() {
            fs::rename(path, &kept)?;
            return Ok(kept);
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "too many unreadable sessions kept already",
    ))
}

/// Takes the lock that says this process has the session at path: an
/// exclusive lock on a file beside it. None when another process holds it.
fn lock_beside(path: &Path) -> Option<fs::File> {
    let name = path.file_name()?.to_string_lossy();
    let lock_path = path.with_file_name(format!("{name}.lock"));
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).ok()?;
    }
    // Opened close-on-exec, as Rust opens every file, so no shell started
    // later holds the lock past the app.
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(&lock_path)
        .ok()?;
    // SAFETY: flock on a descriptor this function owns.
    let locked = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0;
    locked.then_some(file)
}

pub fn serialize_session(session: &SavedSession) -> String {
    let mut out = String::from("tern-session 1\n");
    for g in &session.groups {
        let _ = writeln!(
            out,
            "group {} {} {} {} {} {}",
            g.x, g.y, g.w, g.h, g.font_size, g.selected
        );
        for tab in &g.tabs {
            let name = tab
                .name
                .as_deref()
                .map_or_else(|| "-".to_owned(), escape_field);
            let _ = writeln!(out, "tab {name}");
            if let Some(color) = tab.color {
                let _ = writeln!(out, "color {color:06x}");
            }
            let _ = writeln!(out, "layout {}", tab.layout);
            for (id, cwd) in &tab.panes {
                let dir = cwd
                    .as_ref()
                    .and_then(|p| p.to_str())
                    .map_or_else(|| "-".to_owned(), escape_field);
                let _ = writeln!(out, "pane {id} {dir}");
            }
        }
    }
    out
}

pub fn parse_session(text: &str) -> Option<SavedSession> {
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    if lines.next()? != "tern-session 1" {
        return None;
    }
    let mut groups: Vec<SavedGroup> = Vec::new();
    // A group that cannot be used is left out with everything in it: its
    // tabs must not join the group before it.
    let mut skipping = false;
    for line in lines {
        let (kind, rest) = line.split_once(' ')?;
        if kind == "group" {
            let group = parse_group(rest);
            skipping = group.is_none();
            groups.extend(group);
            continue;
        }
        if skipping {
            continue;
        }
        match kind {
            "tab" => {
                let group = groups.last_mut()?;
                let name = (rest != "-").then(|| unescape_field(rest));
                group.tabs.push(SavedTab {
                    name,
                    color: None,
                    layout: String::new(),
                    panes: Vec::new(),
                });
            }
            "color" => {
                let tab = groups.last_mut()?.tabs.last_mut()?;
                tab.color = (rest.len() == 6)
                    .then(|| u32::from_str_radix(rest, 16).ok())
                    .flatten();
            }
            "layout" => {
                let tab = groups.last_mut()?.tabs.last_mut()?;
                tab.layout = rest.to_owned();
            }
            "pane" => {
                let tab = groups.last_mut()?.tabs.last_mut()?;
                let (id_str, dir_str) = rest.split_once(' ')?;
                let id: PaneId = id_str.parse().ok()?;
                let dir = (dir_str != "-").then(|| PathBuf::from(unescape_field(dir_str)));
                tab.panes.push((id, dir));
            }
            _ => {}
        }
    }
    groups.retain(|g| !g.tabs.is_empty() && g.tabs.iter().all(|t| !t.panes.is_empty()));
    Some(SavedSession { groups })
}

/// A group line's window: None when a number is missing or bad, or the
/// window is too small to use.
fn parse_group(rest: &str) -> Option<SavedGroup> {
    let mut parts = rest.split_whitespace();
    let mut number = || parts.next()?.parse::<f64>().ok();
    let (x, y, w, h) = (number()?, number()?, number()?, number()?);
    let font_size = number()? as f32;
    let selected = parts.next()?.parse::<usize>().ok()?;
    let usable = [x, y, w, h].iter().all(|v| v.is_finite()) && w >= 80.0 && h >= 50.0;
    usable.then(|| SavedGroup {
        x,
        y,
        w,
        h,
        font_size: font_size.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE),
        selected,
        tabs: Vec::new(),
    })
}

fn escape_field(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

fn unescape_field(s: &str) -> String {
    let inner = s
        .strip_prefix('"')
        .and_then(|v| v.strip_suffix('"'))
        .unwrap_or(s);
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some(other) => out.push(other),
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

impl App {
    /// Captures all currently open tab groups and split trees.
    pub(super) fn snapshot_session(&self) -> SavedSession {
        let mut seen_ids = HashSet::new();
        let mut groups = Vec::new();

        for (first_state, window, _) in self.all_windows() {
            if seen_ids.contains(&first_state.id) {
                continue;
            }
            let members: Vec<Retained<NSWindow>> = match window.tabbedWindows() {
                Some(arr) if !arr.is_empty() => arr.to_vec(),
                _ => vec![window.clone()],
            };
            let selected_win = self.selected_tab(window.clone());
            let selected_id = self.id_of(&selected_win);

            let frame = selected_win.frame();
            let mut selected_idx = 0usize;
            let mut font_size = self.config().font_size;
            let mut tabs = Vec::new();

            for member in &members {
                let Some(state) = self.state_of(member) else {
                    continue;
                };
                seen_ids.insert(state.id);
                if Some(state.id) == selected_id {
                    selected_idx = tabs.len();
                    font_size = state.font_size();
                }
                let layout = state.layout_text();
                let parsed = match layout.parse::<Layout>() {
                    Ok(l) if !l.is_empty() => l,
                    _ => continue,
                };
                let order = parsed.panes();
                let panes = state.with_panes(|ps| {
                    order
                        .iter()
                        .map(|&pid| {
                            let cwd = ps
                                .iter()
                                .find(|p| p.id == pid)
                                .and_then(|p| p.session.cwd());
                            (pid, cwd)
                        })
                        .collect::<Vec<_>>()
                });
                tabs.push(SavedTab {
                    name: state.name(),
                    color: state.tab_color(),
                    layout,
                    panes,
                });
            }

            if !tabs.is_empty() {
                groups.push(SavedGroup {
                    x: frame.origin.x,
                    y: frame.origin.y,
                    w: frame.size.width,
                    h: frame.size.height,
                    font_size,
                    selected: selected_idx,
                    tabs,
                });
            }
        }

        SavedSession { groups }
    }

    /// Something the saved session holds changed (a window, a tab, a
    /// split, a name, a directory, a window's place or size): it is saved
    /// shortly.
    pub fn session_changed(&self) {
        if self.save_timer.borrow().is_some() || self.session_lock.is_none() {
            return;
        }
        let timer = crate::mainthread::schedule_timer(
            self.mtm,
            SAVE_DELAY.as_secs_f64(),
            false,
            false,
            || super::app().save_session(),
        );
        *self.save_timer.borrow_mut() = Some(timer);
    }

    /// Writes the session file as things are now, unless it already says
    /// so. Only the launch that claimed the session does.
    pub(super) fn save_session(&self) {
        if let Some(timer) = self.save_timer.take() {
            timer.invalidate();
        }
        if self.session_lock.is_none() {
            return;
        }
        let Some(path) = session_file_path(self.records_input()) else {
            return;
        };
        let mode = self.config().window_save_state;
        let mut current = self.snapshot_session();
        if current.groups.is_empty()
            && mode == WindowSaveState::Always
            && let Some(last) = self.last_session.borrow().clone()
        {
            current = last;
        }
        let text = (mode != WindowSaveState::Never && !current.groups.is_empty())
            .then(|| serialize_session(&current));
        if *self.saved_session.borrow() == Some(text.clone()) {
            return;
        }
        match &text {
            Some(text) => {
                if let Err(e) = write_session_atomic(&path, text) {
                    eprintln!("tern: cannot save the session in {}: {e}", path.display());
                    return;
                }
            }
            None => {
                let _ = fs::remove_file(&path);
            }
        }
        *self.saved_session.borrow_mut() = Some(text);
    }

    /// With `window-save-state = always`, keeps the session as it is now if
    /// closing the windows `closing` (a tab, or every tab of a window)
    /// leaves none open, so that the whole of the last window is restored
    /// next time. A window closing as a whole was remembered as it began to
    /// close, so its tabs are not remembered again one by one.
    pub(super) fn remember_closing(&self, closing: &[u64]) {
        if self.closing_window.get() {
            return;
        }
        let open: Vec<u64> = self.windows.borrow().iter().map(|t| t.state.id).collect();
        if self.config().window_save_state == WindowSaveState::Always
            && self.session_lock.is_some()
            && closes_the_last_windows(&open, closing)
        {
            let snap = self.snapshot_session();
            if !snap.groups.is_empty() {
                *self.last_session.borrow_mut() = Some(snap);
            }
        }
    }

    /// Restores windows, tabs, split layouts and working directories, reusing
    /// `first_pane` for the very first leaf pane so launch stays instant.
    pub(super) fn restore_saved_session(&self, saved: SavedSession, first_pane: Pane) {
        let mut first_pane = Some(first_pane);
        let config = self.config();

        for group in saved.groups {
            let mut group_windows: Vec<Retained<NSWindow>> = Vec::new();
            for tab in group.tabs {
                let parsed = match tab.layout.parse::<Layout>() {
                    Ok(l) if l.panes().len() == tab.panes.len() => l,
                    _ => continue,
                };
                let first_dir = tab
                    .panes
                    .first()
                    .and_then(|(_, d)| d.clone())
                    .filter(|d| d.is_dir());
                let initial_pane = first_pane.take();
                let placement = match group_windows.first() {
                    Some(host) => Placement::TabOf(host.clone()),
                    None => Placement::Window,
                };
                // A tab whose shell could not start is left out; what is
                // restored next must not land on the window before it.
                let Some(id) = self.create_window(placement, initial_pane, first_dir) else {
                    continue;
                };
                let (Some(state), Some(win)) = (self.state(id), self.window(id)) else {
                    continue;
                };
                state.set_font_size(group.font_size);
                if let Some(name) = tab.name {
                    state.set_name(Some(name));
                }
                if let Some(color) = tab.color {
                    state.set_tab_color(Some(color));
                }

                if group_windows.is_empty() {
                    let clamped = clamp_frame_to_screens(
                        self.mtm,
                        NSRect::new(
                            NSPoint::new(group.x, group.y),
                            NSSize::new(group.w, group.h),
                        ),
                    );
                    win.setTabbingMode(NSWindowTabbingMode::Disallowed);
                    win.setFrame_display(clamped, true);
                    win.setTabbingMode(NSWindowTabbingMode::Preferred);
                }

                if tab.panes.len() > 1 {
                    let metrics = state.metrics();
                    let mut extra = Vec::with_capacity(tab.panes.len() - 1);
                    let mut ok = true;
                    for (_, dir) in &tab.panes[1..] {
                        let launch = Launch {
                            id: new_pane_id(),
                            command: None,
                            working_dir: dir.clone().filter(|d| d.is_dir()),
                            cols: 20,
                            rows: 8,
                            cell: cell_size(&metrics),
                        };
                        match Pane::spawn(&config, launch, Arc::new(FrameRequest::default())) {
                            Ok(p) => extra.push(p),
                            Err(e) => {
                                eprintln!("tern: cannot restore split pane: {e}");
                                ok = false;
                                break;
                            }
                        }
                    }
                    if ok {
                        state.restore_splits(parsed, extra);
                    }
                }

                group_windows.push(win);
            }

            if let Some(sel) = group_windows.get(group.selected) {
                if let Some(tg) = sel.tabGroup() {
                    tg.setSelectedWindow(Some(sel));
                }
                self.show(sel);
            }
        }
    }
}

fn clamp_frame_to_screens(mtm: objc2::MainThreadMarker, rect: NSRect) -> NSRect {
    let screens = NSScreen::screens(mtm);
    let Some(target) = screens
        .iter()
        .find(|s| {
            let f = s.visibleFrame();
            let cx = rect.origin.x + rect.size.width * 0.5;
            let cy = rect.origin.y + rect.size.height * 0.5;
            cx >= f.origin.x
                && cx <= f.origin.x + f.size.width
                && cy >= f.origin.y
                && cy <= f.origin.y + f.size.height
        })
        .or_else(|| NSScreen::mainScreen(mtm))
    else {
        return rect;
    };
    let v = target.visibleFrame();
    let w = rect.size.width.min(v.size.width).max(120.0);
    let h = rect.size.height.min(v.size.height).max(80.0);
    let x = rect
        .origin
        .x
        .clamp(v.origin.x, v.origin.x + v.size.width - w);
    let y = rect
        .origin
        .y
        .clamp(v.origin.y, v.origin.y + v.size.height - h);
    NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
}

/// Writes the file whole or not at all: beside it first, flushed to disk,
/// then renamed over it, so a crash or a full disk never leaves half a
/// session.
fn write_session_atomic(path: &Path, data: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("session");
    let tmp = path.with_file_name(format!(".{name}.tmp.{}", std::process::id()));
    let written = fs::File::create(&tmp)
        .and_then(|mut f| {
            std::io::Write::write_all(&mut f, data.as_bytes())?;
            f.sync_all()
        })
        .and_then(|()| fs::rename(&tmp, path));
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written
}

/// Whether closing the windows `closing` leaves none of `open` open.
fn closes_the_last_windows(open: &[u64], closing: &[u64]) -> bool {
    !closing.is_empty() && open.iter().all(|id| closing.contains(id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_every_tab_of_the_last_window_closes_the_last_windows() {
        // One window of three tabs, closed as a whole: the whole of it is
        // what is left to remember, before its first tab goes.
        assert!(closes_the_last_windows(&[1, 2, 3], &[1, 2, 3]));
        assert!(closes_the_last_windows(&[3], &[3]));
        // A tab of it closed alone, or a window while another stays open.
        assert!(!closes_the_last_windows(&[1, 2, 3], &[2]));
        assert!(!closes_the_last_windows(&[1, 2, 3, 4], &[1, 2, 3]));
        assert!(!closes_the_last_windows(&[1], &[]));
    }

    #[test]
    fn session_file_path_respects_variant_and_xdg_spec() {
        let os = |s: &str| Some(OsString::from(s));

        assert_eq!(
            session_file_path_in(None, false, None, os("/Users/kai"), "tern"),
            Some(PathBuf::from("/Users/kai/.local/state/tern/session"))
        );
        assert_eq!(
            session_file_path_in(None, false, None, os("/Users/kai"), "tern-next"),
            Some(PathBuf::from("/Users/kai/.local/state/tern-next/session"))
        );
        assert_eq!(
            session_file_path_in(None, false, os("/tmp/state"), os("/Users/kai"), "tern-next"),
            Some(PathBuf::from("/tmp/state/tern-next/session"))
        );
        // Relative XDG_STATE_HOME is ignored per XDG spec.
        assert_eq!(
            session_file_path_in(
                None,
                false,
                os("relative/state"),
                os("/Users/kai"),
                "tern-next"
            ),
            Some(PathBuf::from("/Users/kai/.local/state/tern-next/session"))
        );
        assert_eq!(
            session_file_path_in(None, false, os("relative"), os("also-relative"), "tern"),
            None
        );
        // Automation mode skips default session file unless explicitly overridden.
        assert_eq!(
            session_file_path_in(None, true, os("/tmp/state"), os("/Users/kai"), "tern"),
            None
        );
        assert_eq!(
            session_file_path_in(os("/tmp/custom"), true, None, None, "tern"),
            Some(PathBuf::from("/tmp/custom"))
        );
        assert_eq!(
            session_file_path_in(os(""), false, os("/tmp/state"), os("/Users/kai"), "tern"),
            None
        );
    }

    #[test]
    fn an_unreadable_session_is_kept_aside_and_the_run_saves_afresh() {
        let dir = std::env::temp_dir().join(format!("tern-unreadable-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("session");
        fs::write(&path, "tern-session 2\nsomething newer\n").unwrap();
        fs::write(dir.join("session.unreadable"), "kept before").unwrap();
        let claim = claim_at(&path).expect("this run owns the session");
        assert!(claim.saved.is_none());
        assert!(!path.exists());
        assert_eq!(
            fs::read_to_string(dir.join("session.unreadable.2")).unwrap(),
            "tern-session 2\nsomething newer\n"
        );
        assert_eq!(
            fs::read_to_string(dir.join("session.unreadable")).unwrap(),
            "kept before"
        );
        drop(claim);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_one_process_at_a_time_holds_the_session() {
        let dir = std::env::temp_dir().join(format!("tern-lock-{}", std::process::id()));
        let path = dir.join("session");
        let first = lock_beside(&path).expect("the first takes it");
        // Another open of the lock file, as another process would make,
        // cannot take it meanwhile.
        assert!(lock_beside(&path).is_none());
        drop(first);
        assert!(lock_beside(&path).is_some(), "free again once let go");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_group_that_cannot_be_used_takes_its_tabs_with_it() {
        let text = "tern-session 1\n\
                    group 0 0 700 450 13 0\ntab \"first\"\nlayout *1\npane 1 -\n\
                    group 0 0 10 10 13 0\ntab \"too small\"\nlayout *2\npane 2 -\n\
                    group x y 700 450 13 0\ntab \"bad numbers\"\nlayout *3\npane 3 -\n\
                    group 0 0 700 450 13 0\ntab \"last\"\nlayout *4\npane 4 -\n";
        let saved = parse_session(text).expect("a session");
        let names: Vec<Vec<Option<String>>> = saved
            .groups
            .iter()
            .map(|g| g.tabs.iter().map(|t| t.name.clone()).collect())
            .collect();
        assert_eq!(
            names,
            [
                vec![Some("first".to_string())],
                vec![Some("last".to_string())]
            ]
        );
        // Even when the first group is the one that cannot be used.
        let text = "tern-session 1\ngroup 0 0 1 1 13 0\ntab -\nlayout *1\npane 1 -\n\
                    group 0 0 700 450 13 0\ntab \"kept\"\nlayout *2\npane 2 -\n";
        let saved = parse_session(text).expect("a session");
        assert_eq!(saved.groups.len(), 1);
        assert_eq!(saved.groups[0].tabs[0].name.as_deref(), Some("kept"));
    }

    #[test]
    fn session_text_round_trips_groups_tabs_splits_and_paths() {
        let sample = SavedSession {
            groups: vec![SavedGroup {
                x: 120.0,
                y: 80.0,
                w: 960.0,
                h: 640.0,
                font_size: 15.0,
                selected: 1,
                tabs: vec![
                    SavedTab {
                        name: Some("work \"main\"".into()),
                        color: Some(0x4585d6),
                        layout: "h0.5(1,v0.25(!2,3))".into(),
                        panes: vec![
                            (1, Some(PathBuf::from("/Users/kai/work/tern"))),
                            (2, Some(PathBuf::from("/tmp/with spaces"))),
                            (3, None),
                        ],
                    },
                    SavedTab {
                        name: None,
                        color: None,
                        layout: "*4".into(),
                        panes: vec![(4, Some(PathBuf::from("/var/tmp")))],
                    },
                ],
            }],
        };
        let encoded = serialize_session(&sample);
        let decoded = parse_session(&encoded).expect("valid session");
        assert_eq!(decoded, sample);
    }
}
