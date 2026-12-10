//! What a window's title bar shows: its title, which is the tab's name,
//! or else the title the focused pane's program set, or else that pane's
//! working directory; and its color, which follows the pane under it.

use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};

use objc2::rc::Retained;
use objc2_foundation::{NSString, NSTimer};
use tern_types::{PaneId, Rgb};

use super::WindowState;
use crate::app::app;
use crate::identity;
use crate::pane::Pane;

/// The longest title kept from a program, in characters.
const MAX_TITLE_CHARS: usize = 256;
/// How often, at most, a window without a program-set title looks at its
/// pane's working directory again.
const DIRECTORY_TITLE_CHECK: Duration = Duration::from_secs(1);

/// The color the title bar should have, from the panes' frames: None
/// while the pane under its left end has not been drawn yet.
pub(super) fn chrome_color(panes: &[Pane]) -> Option<Rgb> {
    panes
        .iter()
        .find(|p| p.shown && p.frame.cols > 0)
        .map(|p| p.frame.bg)
}

/// The title bar's own state.
pub(super) struct TitleState {
    /// The name the user gave the tab, which is then its title whatever
    /// its panes do.
    name: RefCell<Option<String>>,
    /// The background tint the user chose for this tab, if any.
    tab_color: Cell<Option<Rgb>>,
    /// The color the window, and so its title bar, was last given.
    chrome: Cell<Rgb>,
    /// When the title last followed the working directory.
    cwd_checked: Cell<Instant>,
    /// Looks at the working directory again when the second is up.
    cwd_timer: RefCell<Option<Retained<NSTimer>>>,
}

impl TitleState {
    /// A title bar of this color, whose title follows the directory from
    /// the first frame on.
    pub(super) fn new(chrome: Rgb) -> TitleState {
        TitleState {
            name: RefCell::new(None),
            tab_color: Cell::new(None),
            chrome: Cell::new(chrome),
            // Due at the first frame, so a new window is named at once.
            cwd_checked: Cell::new(
                Instant::now()
                    .checked_sub(DIRECTORY_TITLE_CHECK)
                    .unwrap_or_else(Instant::now),
            ),
            cwd_timer: RefCell::new(None),
        }
    }

    /// Stops looking at the directory; the window is closing.
    pub(super) fn stop(&self) {
        if let Some(timer) = self.cwd_timer.take() {
            timer.invalidate();
        }
    }
}

impl WindowState {
    /// Keeps the title bar in the background color of the pane below its
    /// left end, the first one shown, which follows the theme and whatever
    /// the pane's program makes of it (OSC 11). A pane that has not been
    /// drawn yet has no colors to give.
    pub(super) fn sync_chrome(&self, bg: Option<Rgb>) {
        let Some(bg) = bg else {
            return;
        };
        if self.title.chrome.replace(bg) != bg
            && let Some(window) = self.window()
        {
            crate::window::tint(&window, bg);
            app().apply_tab_colors(&window);
        }
    }

    pub fn reapply_chrome(&self) {
        if let Some(window) = self.window() {
            crate::window::tint(&window, self.title.chrome.get());
            app().apply_tab_colors(&window);
        }
    }

    /// The chrome background color last applied to this window.
    pub fn chrome_bg(&self) -> Rgb {
        self.title.chrome.get()
    }

    /// The custom background tint chosen for this tab, if any.
    pub fn tab_color(&self) -> Option<Rgb> {
        self.title.tab_color.get()
    }

    /// Sets or clears this tab's custom background tint.
    pub fn set_tab_color(&self, color: Option<Rgb>) {
        if self.title.tab_color.replace(color) == color {
            return;
        }
        if let Some(window) = self.window() {
            let app = app();
            app.apply_tab_colors(&window);
            if let Some(host_state) = app.state_of(&app.selected_tab(window)) {
                host_state.reapply_chrome_soon();
            }
            app.session_changed();
        }
    }

    /// Reapplies chrome styling after a short delay because AppKit resets the
    /// titlebar and tab bar views asynchronously after full-screen transitions
    /// and tab-group changes on macOS 26/27.
    pub fn reapply_chrome_soon(&self) {
        let _ = self.timer(0.06, false, false, Self::reapply_chrome);
    }

    pub fn reapply_chrome_now_and_soon(&self) {
        self.reapply_chrome();
        self.reapply_chrome_soon();
    }

    pub fn set_pane_title(&self, id: PaneId, title: Option<String>) {
        let title = title.map(|t| shorten_title(&t));
        self.with_pane_mut(id, |p| p.title = title);
        self.update_title();
    }

    /// Names the tab, or with None gives its title back to its panes.
    pub fn set_name(&self, name: Option<String>) {
        *self.title.name.borrow_mut() = name.map(|n| shorten_title(&n));
        self.update_title();
        app().session_changed();
    }

    /// The name the user gave the tab.
    pub fn name(&self) -> Option<String> {
        self.title.name.borrow().clone()
    }

    /// The window's (and so the tab's) title is the name the user gave it.
    /// Without one it follows the focused pane: the title its program set,
    /// or else the name of its working directory.
    pub(super) fn update_title(&self) {
        let set = self.name().or_else(|| {
            self.with_focused(|p| p.title.clone())
                .flatten()
                .filter(|t| !t.trim().is_empty())
        });
        let title = match set {
            Some(title) => title,
            None => {
                self.title.cwd_checked.set(Instant::now());
                self.with_focused(|p| p.session.cwd())
                    .flatten()
                    .map_or_else(
                        || identity::app_name().to_owned(),
                        |dir| directory_title(&dir),
                    )
            }
        };
        if let Some(window) = self.window()
            && window.title().to_string() != title
        {
            window.setTitle(&NSString::from_str(&title));
        }
    }

    /// After output was drawn: a shell that set no title may have changed
    /// directory, so the title is looked at again, at most once a second;
    /// output within that second is looked at when it is up.
    pub(super) fn refresh_directory_title(&self) {
        if self.title.cwd_timer.borrow().is_some() || self.title.name.borrow().is_some() {
            return;
        }
        let wait = DIRECTORY_TITLE_CHECK.saturating_sub(self.title.cwd_checked.get().elapsed());
        if wait.is_zero() {
            self.title_from_directory();
            return;
        }
        let timer = self.timer(wait.as_secs_f64(), false, false, |state| {
            state.title.cwd_timer.take();
            state.title_from_directory();
        });
        *self.title.cwd_timer.borrow_mut() = Some(timer);
    }

    /// Names the window after its focused pane's directory, unless the
    /// user named the tab or the pane's program set a title. The directory
    /// may have changed, which the saved session holds too.
    fn title_from_directory(&self) {
        app().session_changed();
        let untitled = self.title.name.borrow().is_none()
            && self
                .with_focused(|p| p.title.as_deref().is_none_or(|t| t.trim().is_empty()))
                .unwrap_or(false);
        if untitled {
            self.update_title();
        }
    }
}

/// A title cut to a length a tab can show; programs may send megabytes.
fn shorten_title(title: &str) -> String {
    match title.char_indices().nth(MAX_TITLE_CHARS) {
        Some((cut, _)) => format!("{}…", &title[..cut]),
        None => title.to_string(),
    }
}

/// A working directory as a window title: its name, or ~ for home.
fn directory_title(dir: &std::path::Path) -> String {
    if std::env::var_os("HOME").is_some_and(|home| dir == std::path::Path::new(&home)) {
        return "~".into();
    }
    dir.file_name().map_or_else(
        || dir.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_are_kept_short_and_directories_named() {
        assert_eq!(shorten_title("vim"), "vim");
        let long = shorten_title(&"x".repeat(100_000));
        assert_eq!(long.chars().count(), MAX_TITLE_CHARS + 1);
        assert!(long.ends_with('…'));
        assert_eq!(directory_title(std::path::Path::new("/usr/share")), "share");
        assert_eq!(directory_title(std::path::Path::new("/")), "/");
        if let Some(home) = std::env::var_os("HOME") {
            assert_eq!(directory_title(std::path::Path::new(&home)), "~");
        }
    }
}
