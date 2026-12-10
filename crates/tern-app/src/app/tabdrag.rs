//! Docking a tab. A tab dragged out of its tab bar and let go over the edge
//! of a pane joins that pane's tab: its panes go beside the pane, on the
//! side that was highlighted, arranged as they were, and its own tab is
//! gone. Let go anywhere else, the tab does what AppKit has always done
//! with it: it becomes a window, or moves along or into a tab bar.
//!
//! The tab bar and the drag are AppKit's. A press on a tab does not return
//! until the mouse is let go, and the events in between reach none of the
//! app's windows. So the window notes the press on its way in (see
//! TabWindow), a timer looks at where the pointer is while AppKit follows
//! it, and when the press returns the tab docks if it was let go over a
//! pane's edge. By then AppKit has made the tab a window of its own, not
//! yet visible, which closes once its panes have left it.
//!
//! From macOS 27 the press returns at once, with the button still down; the
//! timer then also watches for the release, as it does in full screen. A tab
//! dragged off its bar becomes a window of its own before or after the
//! release, which may lie over the one it left. Until then AppKit may leave
//! the dragged tab up, or bring it up: a tab that was showing it takes off
//! only on a gentle drag. So while a tab is off its bar and still up, Tern
//! brings up the tab that is to stay, whose panes it can dock beside.

use std::time::Duration;

use objc2::rc::Retained;
use objc2_app_kit::{
    NSApplication, NSEvent, NSEventModifierFlags, NSEventType, NSWindow, NSWindowOrderingMode,
};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSTimer};
use tern_layout::Zone;
use tern_types::PaneId;

use super::rename::contains;
use super::{App, app};
use crate::mainthread::schedule_timer;
use crate::window::{bar_window, has_sibling_tabs, is_class};

/// How often, in seconds, the pointer is looked at while a tab is held.
const LOOK_INTERVAL: f64 = 1.0 / 30.0;
/// The most windows looked through, front to back, for the one a point is
/// over.
const MAX_WINDOWS_DEEP: usize = 64;
/// The left button in NSEvent's pressedMouseButtons.
const LEFT_BUTTON: usize = 1;

/// A press that returns sooner than this with the button still down was not
/// followed by AppKit; one called off later was, and docks nowhere.
const PRESS_NOT_FOLLOWED: Duration = Duration::from_millis(200);
/// AppKit's class for the picture of a tab being dragged. Up to macOS 26 it
/// takes no clicks, so the window server leaves it out of what is under the
/// pointer; from macOS 27 it is a window of the app's that does.
const TAB_PICTURE_CLASS: &[u8] = b"NSTearOffTabWindow";
/// How far, in points, the pointer may stray during what is still a click.
const CLICK_SLOP: f64 = 4.0;

/// The press that took hold of a tab.
#[derive(Clone, Copy)]
struct Press {
    /// The window whose tab it is.
    tab: u64,
    /// Where the pointer was, on the screen.
    at: NSPoint,
    /// The tab bar pressed, on the screen.
    bar: NSRect,
    /// Where the tab's window was.
    frame: NSRect,
    /// The tab to stay in that window if this one leaves: the one showing,
    /// or beside it if it was the one. None for a tab on its own.
    stays: Option<u64>,
}

impl Press {
    /// Whether the tab, with the pointer at `at`, has been dragged off its
    /// bar. A click has not, and over the bar it is AppKit's to move,
    /// whatever window lies behind.
    fn pulled_off(&self, at: NSPoint) -> bool {
        (at.x - self.at.x).hypot(at.y - self.at.y) > CLICK_SLOP && !contains(self.bar, at)
    }
}

/// A tab the mouse holds, from the press on it until it is let go.
pub(super) struct TabDrag {
    press: Press,
    /// Looks at the pointer while AppKit has the mouse.
    timer: Retained<NSTimer>,
    /// Where the tab would dock if let go now.
    over: Option<Dock>,
    /// No press returning will tell of the release (a press from the
    /// full-screen toolbar monitor, or one AppKit did not follow): the timer
    /// watches for it.
    polled_release: bool,
    /// AppKit did not follow the press, as from macOS 27.
    not_followed: bool,
    /// The held tab was showing, and another is up in its place.
    stood_aside: bool,
    /// The pointer was observed outside the tab bar while the button was held.
    dragged_off: bool,
}

/// Where a tab docks: beside a pane in another window, or merged into a
/// single-tab window's titlebar as a new tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dock {
    Split {
        window: u64,
        pane: PaneId,
        zone: Zone,
    },
    Tab {
        window: u64,
    },
}

impl Dock {
    fn window(self) -> u64 {
        match self {
            Dock::Split { window, .. } | Dock::Tab { window } => window,
        }
    }
}

impl App {
    /// A mouse press on its way to a window. True when it is a left press
    /// on a tab, which may drag the tab: the pointer is watched from here
    /// until tab_released.
    pub fn tab_pressed(
        &self,
        window: &NSWindow,
        event_window: &NSWindow,
        event: &NSEvent,
        polled_release: bool,
    ) -> bool {
        // With Control the press opens the tab's menu.
        if event.r#type() != NSEventType::LeftMouseDown
            || event
                .modifierFlags()
                .contains(NSEventModifierFlags::Control)
            || self.tab_drag.borrow().is_some()
        {
            return false;
        }
        let Some(tab) = self.tab_under(window, event_window, event.locationInWindow()) else {
            return false;
        };
        // Common modes keep it going while AppKit tracks the mouse.
        let timer = schedule_timer(self.mtm, LOOK_INTERVAL, true, true, || {
            app().tab_drag_moved();
        });
        let bar = bar_window(window);
        let held = self.window(tab);
        let press = Press {
            tab,
            at: bar.convertPointToScreen(event.locationInWindow()),
            bar: bar_rect(window, &bar),
            frame: held.as_ref().map_or_else(|| window.frame(), |w| w.frame()),
            stays: held.and_then(|w| self.tab_staying(&w)),
        };
        *self.tab_drag.borrow_mut() = Some(TabDrag {
            press,
            timer,
            over: None,
            polled_release,
            not_followed: false,
            stood_aside: false,
            dragged_off: false,
        });
        true
    }

    /// The press on a tab has come back from AppKit, after `held`. Either
    /// the tab was let go, or AppKit left the button down to be watched.
    pub fn tab_press_returned(&self, held: Duration) {
        // The automation socket's pointer stands for a button held down.
        let down =
            self.tab_pointer.get().is_some() || NSEvent::pressedMouseButtons() & LEFT_BUTTON != 0;
        if down && held < PRESS_NOT_FOLLOWED {
            if let Some(drag) = self.tab_drag.borrow_mut().as_mut() {
                drag.polled_release = true;
                drag.not_followed = true;
            }
            return;
        }
        self.tab_released();
    }

    /// Whether the release of the held tab has to be seen by Tern itself.
    pub fn tab_release_is_watched(&self) -> bool {
        self.tab_drag
            .borrow()
            .as_ref()
            .is_some_and(|d| d.polled_release)
    }

    /// Drops an active tab drag without docking (e.g. when a new press starts
    /// or a polled click ended without ever dragging off the tab bar).
    pub fn cancel_tab_drag(&self) {
        let Some(drag) = self.tab_drag.take() else {
            return;
        };
        drag.timer.invalidate();
        self.tab_pointer.set(None);
        self.dock_marks_changed([drag.over, None]);
        if drag.stood_aside {
            self.show_tab(drag.press.tab);
        }
    }

    /// Handles live `LeftMouseDragged` and `LeftMouseUp` events for a watched
    /// tab press so normal clicks end at their exact release point instead of
    /// waiting for the 30 Hz timer to sample a later pointer position.
    pub fn tab_drag_event(&self, event: &NSEvent) {
        if self.tab_pointer.get().is_some() {
            return;
        }
        let at = event_screen_point(self.mtm, event);
        match event.r#type() {
            NSEventType::LeftMouseDragged => self.update_tab_drag(at, false),
            NSEventType::LeftMouseUp => self.tab_released_at(Some(at)),
            _ => {}
        }
    }

    /// The press on a tab is over, and AppKit is done with the mouse:
    /// a tab let go over the edge of a pane docks there.
    pub fn tab_released(&self) {
        self.tab_released_at(None);
    }

    fn tab_released_at(&self, explicit_at: Option<NSPoint>) {
        let stand_in = self.tab_pointer.get().map(|(_, at)| at);
        let release_at = stand_in.or(explicit_at);
        // A press that returned with the button still down was called off.
        let let_go = release_at.is_some() || NSEvent::pressedMouseButtons() & LEFT_BUTTON == 0;
        let at = release_at.unwrap_or_else(NSEvent::mouseLocation);
        if let_go {
            // A quick drag may be over before the timer has seen it.
            self.stand_aside(at);
        }
        let Some(drag) = self.tab_drag.take() else {
            return;
        };
        drag.timer.invalidate();
        self.tab_pointer.set(None);
        let dock = if let_go {
            self.dock_at(drag.press, at, stand_in.is_some())
        } else {
            None
        };
        // The drag is over, and its mark goes.
        self.dock_marks_changed([drag.over, None]);
        match dock {
            Some(dock) => self.dock_tab(drag.press.tab, dock),
            // Docked nowhere, it shows again.
            None if drag.stood_aside => self.show_tab(drag.press.tab),
            None => {}
        }
    }

    /// While a tab AppKit has left up is off its bar, the tab that is to
    /// stay comes up, as it does when AppKit takes the other off; back over
    /// the bar, the held one shows again.
    fn stand_aside(&self, at: NSPoint) {
        let held = self
            .tab_drag
            .borrow()
            .as_ref()
            .filter(|d| d.not_followed)
            .map(|d| (d.press, d.stood_aside));
        let Some((press, aside)) = held else {
            return;
        };
        let off = press.pulled_off(at);
        let up = if off {
            press.stays.filter(|_| self.is_up_among_others(press.tab))
        } else {
            aside.then_some(press.tab)
        };
        let Some(up) = up else {
            return;
        };
        if let Some(drag) = self.tab_drag.borrow_mut().as_mut() {
            drag.stood_aside = off;
        }
        // Not while the drag is borrowed: the window coming up draws.
        self.show_tab(up);
    }

    /// The tab that would be left showing if a tab's window were dragged out
    /// of its group: the one showing, or if that is the one, the one before
    /// it, or after the first. None for a tab on its own.
    fn tab_staying(&self, window: &NSWindow) -> Option<u64> {
        let tabs = window.tabbedWindows()?.to_vec();
        let shown = window.tabGroup()?.selectedWindow()?;
        let stays = if std::ptr::eq(&*shown, window) {
            let here = tabs.iter().position(|t| std::ptr::eq(&**t, window))?;
            tabs.get(if here == 0 { 1 } else { here - 1 })?.clone()
        } else {
            shown
        };
        self.id_of(&stays)
    }

    /// Whether a tab is the one showing of several in its window.
    fn is_up_among_others(&self, id: u64) -> bool {
        self.window(id).is_some_and(|window| {
            has_sibling_tabs(&window)
                && window
                    .tabGroup()
                    .and_then(|group| group.selectedWindow())
                    .is_some_and(|shown| std::ptr::eq(&*shown, &*window))
        })
    }

    /// The timer while a tab is held: where the tab would dock follows the
    /// pointer, and so does the mark that shows it.
    fn tab_drag_moved(&self) {
        let held = self
            .tab_drag
            .borrow()
            .as_ref()
            .map(|d| (d.over, d.polled_release, d.dragged_off));
        let Some((was, polled_release, dragged_off)) = held else {
            return;
        };
        let stand_in = self.tab_pointer.get().map(|(_, at)| at);
        // With the button up the press is about to return, or was no drag.
        let down = stand_in.is_some() || NSEvent::pressedMouseButtons() & LEFT_BUTTON != 0;
        if !down && polled_release {
            // If we never saw the pointer leave the tab bar while the button
            // was actually held, any movement happened after a normal click.
            if !dragged_off && stand_in.is_none() {
                self.cancel_tab_drag();
            } else {
                self.tab_released();
            }
            return;
        }
        if down {
            self.update_tab_drag(
                stand_in.unwrap_or_else(NSEvent::mouseLocation),
                stand_in.is_some(),
            );
        } else if was.is_some() {
            if let Some(drag) = self.tab_drag.borrow_mut().as_mut() {
                drag.over = None;
            }
            self.dock_marks_changed([was, None]);
        }
    }

    fn update_tab_drag(&self, at: NSPoint, through: bool) {
        let held = self.tab_drag.borrow().as_ref().map(|d| (d.press, d.over));
        let Some((press, was)) = held else {
            return;
        };
        if press.pulled_off(at)
            && let Some(drag) = self.tab_drag.borrow_mut().as_mut()
        {
            drag.dragged_off = true;
        }
        self.stand_aside(at);
        let now = self.dock_at(press, at, through);
        if now == was {
            return;
        }
        if let Some(drag) = self.tab_drag.borrow_mut().as_mut() {
            drag.over = now;
        }
        self.dock_marks_changed([was, now]);
    }

    /// The windows whose marks for a held tab changed draw again.
    fn dock_marks_changed(&self, docks: [Option<Dock>; 2]) {
        self.notify_marks_changed(docks.map(|d| d.map(Dock::window)));
    }

    /// Where a held tab would dock as a split in a window, which the window marks.
    pub fn tab_dock_mark(&self, id: u64) -> Option<(PaneId, Zone)> {
        match self.tab_drag.borrow().as_ref()?.over? {
            Dock::Split { window, pane, zone } if window == id => Some((pane, zone)),
            _ => None,
        }
    }

    /// Whether a held tab is poised over `id`'s titlebar to merge as a tab.
    pub fn tab_merge_mark(&self, id: u64) -> bool {
        matches!(
            self.tab_drag.borrow().as_ref().and_then(|d| d.over),
            Some(Dock::Tab { window }) if window == id
        )
    }

    /// The window whose tab the mouse holds.
    pub fn tab_dragged(&self) -> Option<u64> {
        self.tab_drag.borrow().as_ref().map(|d| d.press.tab)
    }

    /// Where the automation socket has the pointer while it drags a tab,
    /// on the screen, and the number of the window its events go to.
    pub fn tab_pointer(&self) -> Option<(isize, NSPoint)> {
        self.tab_pointer.get()
    }

    /// The automation socket drags a tab: the pointer is where it says,
    /// not where the user's mouse is, until the tab is let go.
    pub fn set_tab_pointer(&self, pointer: (isize, NSPoint)) {
        self.tab_pointer.set(Some(pointer));
    }

    /// Where a tab would dock if let go where the pointer is: the edge of a
    /// pane in the window showing there, or nowhere.
    fn dock_at(&self, press: Press, at: NSPoint, through: bool) -> Option<Dock> {
        if !press.pulled_off(at) {
            return None;
        }
        let from = self.state(press.tab)?;
        let held = from.window()?;
        // A tab that has come away, to a window of its own or one moving
        // with the pointer, only hides what it is over.
        let away =
            held.frame() != press.frame || (press.stays.is_some() && !has_sibling_tabs(&held));
        let (id, window) = self.terminal_at(at, through, away.then_some(press.tab))?;
        // A question on either window is answered first.
        if id == press.tab || window.attachedSheet().is_some() || held.attachedSheet().is_some() {
            return None;
        }
        let view = self.view_of(&window)?;
        let in_view = view.convertPoint_fromView(window.convertPointFromScreen(at), None);
        if in_view.y < 0.0 {
            // Over another window's titlebar: if that window has no visible
            // tab bar yet, accept the drop to combine both into a tabbed window.
            let same_group = window
                .tabbedWindows()
                .is_some_and(|tabs| tabs.iter().any(|w| std::ptr::eq(&*w, &*held)));
            if !same_group && !self.tab_bar_visible(&window) {
                return Some(Dock::Tab { window: id });
            }
            return None;
        }
        let (pane, zone) = self.state(id)?.dock_spot(view.to_px(in_view), &from)?;
        Some(Dock::Split {
            window: id,
            pane,
            zone,
        })
    }

    /// The terminal window showing at a point of the screen, if that is
    /// what is frontmost there. The picture of the tab that follows the
    /// pointer does not count. Behind another app's window there is nothing
    /// to drop on. The automation socket's pointer is not the user's, so it looks
    /// through other apps' windows, and finds the app's own even on a
    /// desktop that is not the one showing. `held` is a tab dragged off
    /// into a window of its own: what shows there is what lies under it.
    pub(super) fn terminal_at(
        &self,
        at: NSPoint,
        through: bool,
        held: Option<u64>,
    ) -> Option<(u64, Retained<NSWindow>)> {
        let ns = NSApplication::sharedApplication(self.mtm);
        let mut below = 0;
        for _ in 0..MAX_WINDOWS_DEEP {
            let number =
                NSWindow::windowNumberAtPoint_belowWindowWithWindowNumber(at, below, self.mtm);
            if number <= 0 {
                break;
            }
            match ns.windowWithWindowNumber(number) {
                Some(window) if is_class(&window, TAB_PICTURE_CLASS) => below = number,
                Some(window) => {
                    // Right after a tab switch the window server can still
                    // name the tab that was showing; the tab group knows
                    // which one shows now.
                    let shown = self.selected_tab(window);
                    let id = self.id_of(&shown);
                    if id.is_some() && id == held {
                        below = number;
                        continue;
                    }
                    return id.map(|id| (id, shown));
                }
                None if through => below = number,
                None => return None,
            }
        }
        if !through {
            return None;
        }
        // Nothing of the app's is on the screen there: by the app's own
        // order, the tab showing in the frontmost window around the point.
        let window = ns.orderedWindows().iter().find(|w| {
            self.id_of(w).is_some_and(|id| Some(id) != held)
                && w.isVisible()
                && contains(w.frame(), at)
        })?;
        let shown = self.selected_tab(window);
        self.id_of(&shown).map(|id| (id, shown))
    }

    /// Moves `tab` into `dest`'s tab group as the selected tab and shows it.
    pub fn move_tab_into(&self, tab: &NSWindow, dest: &NSWindow) {
        if let Some(group) = tab.tabGroup() {
            group.removeWindow(tab);
        }
        dest.addTabbedWindow_ordered(tab, NSWindowOrderingMode::Above);
        if let Some(group) = tab.tabGroup() {
            group.setSelectedWindow(Some(tab));
        }
        self.show(tab);
    }

    /// Moves a tab's panes to where the tab was let go, or merges the tab into
    /// another window's tab group.
    fn dock_tab(&self, tab: u64, dock: Dock) {
        match dock {
            Dock::Tab { window: dest_id } => {
                if let (Some(from_win), Some(to_win)) = (self.window(tab), self.window(dest_id)) {
                    self.move_tab_into(&from_win, &to_win);
                }
            }
            Dock::Split {
                window: dest_id,
                pane,
                zone,
            } => {
                let (Some(from), Some(to)) = (self.state(tab), self.state(dest_id)) else {
                    return;
                };
                let window = from.window();
                // Text still being composed in the tab was meant for where it was.
                if let Some(view) = window.as_ref().and_then(|w| self.view_of(w)) {
                    view.discard_composition();
                }
                if let Err(e) = from.send_all(&to, pane, zone) {
                    eprintln!("tern: cannot move the tab: {e}");
                    return;
                }
                // Nothing is left in the tab, wherever AppKit put it.
                if let Some(window) = window {
                    window.close();
                }
                if let Some(window) = to.window() {
                    self.show(&window);
                }
            }
        }
    }
}

/// An event's pointer location in screen coordinates.
fn event_screen_point(mtm: objc2::MainThreadMarker, event: &NSEvent) -> NSPoint {
    let at = event.locationInWindow();
    match event.window(mtm) {
        Some(window) => window.convertPointToScreen(at),
        None => at,
    }
}

/// The part of a window, on the screen, that holds its tab bar: what is
/// above the terminal, or in full screen the window AppKit moved the bar to.
fn bar_rect(window: &NSWindow, bar: &NSWindow) -> NSRect {
    let frame = bar.frame();
    if !std::ptr::eq(bar, window) {
        return frame;
    }
    let Some(content) = window.contentView() else {
        return frame;
    };
    let content = window.convertRectToScreen(content.frame());
    let bottom = content.origin.y + content.size.height;
    NSRect::new(
        NSPoint::new(frame.origin.x, bottom),
        NSSize::new(
            frame.size.width,
            frame.origin.y + frame.size.height - bottom,
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pulled_off_requires_leaving_bar_and_slop() {
        let bar = NSRect::new(NSPoint::new(0.0, 1222.0), NSSize::new(2056.0, 68.0));
        let press = Press {
            tab: 1,
            at: NSPoint::new(500.0, 1276.0),
            bar,
            frame: NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(2056.0, 1254.0)),
            stays: Some(2),
        };
        assert!(!press.pulled_off(NSPoint::new(500.0, 1276.0)));
        assert!(!press.pulled_off(NSPoint::new(900.0, 1276.0)));
        assert!(press.pulled_off(NSPoint::new(500.0, 54.0)));
    }
}
