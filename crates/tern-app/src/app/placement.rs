//! Where new windows go and how big they are.

use objc2::rc::Retained;
use objc2_app_kit::{NSScreen, NSWindow};
use objc2_foundation::{NSPoint, NSRect, NSSize};

use super::{App, keep_in_front};
use crate::window::window_style;

impl App {
    /// The content size, in points, of a window holding the configured
    /// number of cells at this backing scale.
    pub(super) fn content_size(&self, scale: f64) -> NSSize {
        let m = self.renderer().metrics(scale as f32);
        let c = self.config();
        let side = |cells: u16, cell: u32, pad_pt: u16| {
            let pad = (f64::from(pad_pt) * scale).round();
            (f64::from(cells) * f64::from(cell) + 2.0 * pad) / scale
        };
        NSSize::new(
            side(c.window_width, m.cell_w, c.window_padding_x).ceil(),
            side(c.window_height, m.cell_h, c.window_padding_y).ceil(),
        )
    }

    fn configured_point(&self, area: NSRect, frame: NSSize) -> NSPoint {
        let c = self.config();
        let x = match c.window_position_x.map(f64::from) {
            Some(x) if x >= 0.0 => area.origin.x + x,
            Some(x) => area.origin.x + area.size.width + x - frame.width,
            None => area.origin.x + (area.size.width - frame.width) / 2.0,
        };
        // AppKit's y grows upward; the setting counts from the top.
        let y = match c.window_position_y.map(f64::from) {
            Some(y) if y >= 0.0 => area.origin.y + area.size.height - y - frame.height,
            Some(y) => area.origin.y - y,
            None => area.origin.y + (area.size.height - frame.height) / 2.0,
        };
        NSPoint::new(x, y)
    }

    /// The screen a window placed by the configuration opens on: the one
    /// its top-left corner lands on, or the main screen.
    pub(super) fn first_window_screen(&self) -> Option<Retained<NSScreen>> {
        let main = NSScreen::mainScreen(self.mtm)?;
        // Where the window's top-left corner goes; the far-edge forms of the
        // position need the window's size, but its corner's screen is enough.
        let corner = self.configured_point(main.visibleFrame(), NSSize::ZERO);
        let on = NSScreen::screens(self.mtm).iter().find(|s| {
            let f = s.frame();
            corner.x >= f.origin.x
                && corner.x < f.origin.x + f.size.width
                && corner.y >= f.origin.y
                && corner.y <= f.origin.y + f.size.height
        });
        Some(on.unwrap_or(main))
    }

    /// Cascades from another window, places at the configured origin, or
    /// centers the window on the main screen.
    pub(super) fn place(&self, window: &NSWindow, size: NSSize, cascade_from: Option<&NSWindow>) {
        match cascade_from {
            Some(previous) => {
                let top_left = previous.cascadeTopLeftFromPoint(NSPoint::new(0.0, 0.0));
                window.cascadeTopLeftFromPoint(top_left);
            }
            // AppKit keeps a window made on a screen inside it; the
            // setting may ask for a corner past the edge.
            None => match self.configured_origin(size) {
                Some(origin) => window.setFrameOrigin(origin),
                None => window.center(),
            },
        }
    }

    /// Where the configured window position puts the bottom-left corner of
    /// a window with this content size, in screen coordinates; None when no
    /// position is configured.
    pub(super) fn configured_origin(&self, content: NSSize) -> Option<NSPoint> {
        let c = self.config();
        if c.window_position_x.is_none() && c.window_position_y.is_none() {
            return None;
        }
        let area = NSScreen::mainScreen(self.mtm)?.visibleFrame();
        let frame = NSWindow::frameRectForContentRect_styleMask(
            NSRect::new(NSPoint::new(0.0, 0.0), content),
            window_style(),
            self.mtm,
        );
        Some(self.configured_point(area, frame.size))
    }

    pub(super) fn show(&self, window: &NSWindow) {
        window.makeKeyAndOrderFront(None);
        keep_in_front(window);
    }
}
