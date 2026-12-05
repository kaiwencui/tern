//! What the app does outside its own windows: opening links and files in
//! other apps, showing files in the Finder, running the open-command,
//! notifications, the Dock icon, the system beep, the pointer and context
//! menus. Under automation each of these is recorded instead of done, so
//! tests run all of the app's own logic up to the point where it would
//! reach outside itself, and nothing on the user's desktop changes.

use std::cell::RefCell;
use std::path::Path;
use std::process::Command;

use objc2::MainThreadMarker;
use objc2_app_kit::{
    NSApplication, NSBeep, NSCursor, NSEvent, NSMenu, NSRequestUserAttentionType, NSView,
    NSWorkspace, NSWorkspaceOpenConfiguration,
};
use objc2_foundation::{NSArray, NSString, NSURL, ns_string};

/// What one recorded action was.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Something opened, shown in the Finder, or run.
    Open,
    /// Anything else: a notification, the Dock, the beep, a menu.
    Other,
}

pub enum Desktop {
    /// The user's desktop.
    System(MainThreadMarker),
    /// Records what would have been done, oldest first.
    Recorder(RefCell<Vec<(Kind, String)>>),
}

impl Desktop {
    /// The real desktop, or under automation a recorder.
    pub fn new(mtm: MainThreadMarker, record: bool) -> Desktop {
        if record {
            Desktop::Recorder(RefCell::default())
        } else {
            Desktop::System(mtm)
        }
    }

    fn record(&self, kind: Kind, what: String) -> bool {
        match self {
            Desktop::System(_) => false,
            Desktop::Recorder(log) => {
                log.borrow_mut().push((kind, what));
                true
            }
        }
    }

    /// Everything recorded, oldest first; empty for the real desktop.
    pub fn recorded(&self) -> Vec<(Kind, String)> {
        match self {
            Desktop::System(_) => Vec::new(),
            Desktop::Recorder(log) => log.borrow().clone(),
        }
    }

    /// Opens a link in its default app. False when nothing could.
    pub fn open_url(&self, url: &str) -> bool {
        if self.record(Kind::Open, url.to_string()) {
            return true;
        }
        let Some(link) = NSURL::URLWithString(&NSString::from_str(url)) else {
            return false;
        };
        NSWorkspace::sharedWorkspace().openURL(&link)
    }

    /// Shows what a link names in the Finder.
    pub fn reveal_url(&self, url: &str) {
        if self.record(Kind::Open, format!("reveal {url}")) {
            return;
        }
        if let Some(link) = NSURL::URLWithString(&NSString::from_str(url)) {
            reveal(&link);
        }
    }

    /// Opens a file or folder in its default app. False when nothing could.
    pub fn open_file(&self, path: &Path) -> bool {
        if self.record(Kind::Open, format!("open {}", path.display())) {
            return true;
        }
        NSWorkspace::sharedWorkspace().openURL(&file_url(path))
    }

    /// Opens a file in its default app, or in TextEdit when it has none.
    pub fn open_in_editor(&self, path: &Path) {
        let url = file_url(path);
        let workspace = NSWorkspace::sharedWorkspace();
        if workspace.URLForApplicationToOpenURL(&url).is_some() {
            self.open_file(path);
        } else if let Some(editor) =
            workspace.URLForApplicationWithBundleIdentifier(ns_string!("com.apple.TextEdit"))
        {
            // A file with no extension has no default app.
            let name = editor
                .lastPathComponent()
                .map_or_else(String::new, |n| n.to_string());
            if self.record(Kind::Open, format!("open {} with {name}", path.display())) {
                return;
            }
            workspace.openURLs_withApplicationAtURL_configuration_completionHandler(
                &NSArray::from_slice(&[&*url]),
                &editor,
                &NSWorkspaceOpenConfiguration::configuration(),
                None,
            );
        }
    }

    /// Shows a file or folder in the Finder.
    pub fn reveal_file(&self, path: &Path) {
        if self.record(Kind::Open, format!("reveal {}", path.display())) {
            return;
        }
        reveal(&file_url(path));
    }

    /// Starts a program with arguments, without a shell, and does not wait.
    pub fn run(&self, argv: &[String]) -> std::io::Result<()> {
        if self.record(Kind::Open, format!("run {}", argv.join(" "))) {
            return Ok(());
        }
        spawn_reaped(argv).map(drop)
    }

    /// Bounces the Dock icon once.
    pub fn bounce(&self) {
        if let Desktop::System(mtm) = self {
            NSApplication::sharedApplication(*mtm)
                .requestUserAttention(NSRequestUserAttentionType::InformationalRequest);
        } else {
            self.record(Kind::Other, "bounce".into());
        }
    }

    /// Posts a notification to the Notification Center.
    pub fn notify(&self, title: &str, body: &str) {
        if !self.record(Kind::Other, format!("notify {title}: {body}")) {
            crate::app::post_notification(title, body);
        }
    }

    /// The system's alert sound.
    pub fn beep(&self) {
        if !self.record(Kind::Other, "beep".into()) {
            NSBeep();
        }
    }

    /// Hides the pointer until the mouse moves. The pointer is the user's,
    /// so under automation only the window's own state says it is hidden.
    pub fn hide_pointer(&self) {
        if let Desktop::System(_) = self {
            NSCursor::setHiddenUntilMouseMoves(true);
        }
    }

    /// Pops up a context menu where the event happened. AppKit tracks the
    /// menu until it is dismissed, so under automation it is recorded
    /// instead: its items, a dash for a separator, and an asterisk after an
    /// item that is disabled.
    pub fn pop_up_menu(&self, menu: &NSMenu, event: &NSEvent, view: &NSView) {
        if let Desktop::System(_) = self {
            NSMenu::popUpContextMenu_withEvent_forView(menu, event, view);
            return;
        }
        let items: Vec<String> = menu
            .itemArray()
            .iter()
            .map(|item| {
                if item.isSeparatorItem() {
                    "-".to_string()
                } else if item.isEnabled() {
                    item.title().to_string()
                } else {
                    format!("{}*", item.title())
                }
            })
            .collect();
        self.record(Kind::Other, format!("menu {}", items.join("|")));
    }
}

fn file_url(path: &Path) -> objc2::rc::Retained<NSURL> {
    NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()))
}

fn reveal(url: &NSURL) {
    NSWorkspace::sharedWorkspace().activateFileViewerSelectingURLs(&NSArray::from_slice(&[url]));
}

/// Starts a program and has a thread wait for it, so it does not linger as
/// a zombie once it exits. Returns its process id.
fn spawn_reaped(argv: &[String]) -> std::io::Result<u32> {
    let (program, args) = argv
        .split_first()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "no program"))?;
    let mut child = Command::new(program).args(args).spawn()?;
    let pid = child.id();
    std::thread::Builder::new()
        .name("tern-open-command".into())
        .spawn(move || {
            let _ = child.wait();
        })?;
    Ok(pid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programs_run_for_a_click_are_reaped() {
        let argv = ["/bin/sh".to_string(), "-c".into(), "exit 0".into()];
        let pid = spawn_reaped(&argv).expect("spawn") as libc::pid_t;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        // SAFETY: signal 0 only asks whether the process (or its zombie) exists.
        while unsafe { libc::kill(pid, 0) } == 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "{pid} was never reaped"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
}
