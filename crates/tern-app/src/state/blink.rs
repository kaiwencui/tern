//! The blinking cursor. The blink runs only while the window is key and
//! visible and the focused pane's cursor blinks. Where it can, it hides the
//! cursor under a cover layer instead of drawing a frame (see
//! WindowState::blink_step).

use std::cell::{Cell, RefCell};

use objc2::rc::Retained;
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSDate, NSTimer};
use objc2_quartz_core::{CALayer, CAMetalLayer, CATransaction};
use tern_render::CellMetrics;
use tern_types::{Rect, Rgb};

use super::WindowState;
use crate::pane::Pane;

/// Half a blink: how long the cursor stays shown, then hidden.
const BLINK: f64 = 0.6;

/// The blink's own state.
pub(super) struct CursorBlink {
    timer: RefCell<Option<Retained<NSTimer>>>,
    /// The blink phase: false while a blinking cursor is hidden.
    on: Cell<bool>,
    /// Hides the cursor of an idle window without a frame being drawn: a
    /// rectangle in the background color, laid over the cursor's cell.
    cover: Retained<CALayer>,
    /// The cover is up: the frame on screen has the cursor in it, and the
    /// blink phase says hidden.
    covered: Cell<bool>,
    /// The frame last drawn shows the focused pane's cursor, solid.
    shown_on: Cell<bool>,
    /// Blink phases that have passed, for the automation socket.
    blinks: Cell<u64>,
}

impl CursorBlink {
    /// The blink of a window drawn into layer; the cover goes over it.
    pub(super) fn new(layer: &CAMetalLayer) -> CursorBlink {
        let cover = CALayer::new();
        cover.setHidden(true);
        layer.addSublayer(&cover);
        CursorBlink {
            timer: RefCell::new(None),
            on: Cell::new(true),
            cover,
            covered: Cell::new(false),
            shown_on: Cell::new(false),
            blinks: Cell::new(0),
        }
    }

    /// The blink phase: whether a blinking cursor shows now.
    pub(super) fn is_on(&self) -> bool {
        self.on.get()
    }

    /// The cursor shows, as when the window becomes key.
    pub(super) fn show(&self) {
        self.on.set(true);
    }

    /// The cover is up over the cursor.
    pub(super) fn is_covered(&self) -> bool {
        self.covered.get()
    }

    /// A frame was drawn: it shows the cursor solid if the window has focus
    /// and the cursor is in its on phase.
    pub(super) fn drawn(&self, focused: bool) {
        self.shown_on.set(focused && self.on.get());
    }

    /// The next phase change is a whole half blink away, as after typing.
    pub(super) fn delay(&self) {
        if let Some(t) = &*self.timer.borrow() {
            t.setFireDate(&NSDate::dateWithTimeIntervalSinceNow(BLINK));
        }
    }

    /// Stops the blink for good; the window is closing.
    pub(super) fn stop(&self) {
        if let Some(t) = self.timer.take() {
            t.invalidate();
        }
    }
}

impl WindowState {
    pub fn blinking(&self) -> bool {
        self.blink.timer.borrow().is_some()
    }

    /// How many times the blink has shown or hidden the cursor.
    pub fn blinks(&self) -> u64 {
        self.blink.blinks.get()
    }

    /// The cursor is hidden by the cover rather than by a frame without it.
    pub fn covered(&self) -> bool {
        self.blink.covered.get()
    }

    /// Starts or stops the blink timer: it runs only while the window is
    /// key and visible and the focused pane's cursor blinks.
    pub(super) fn update_blink(&self) {
        let blinks = self
            .with_focused(|p| p.frame.cursor.is_some_and(|c| c.blinking))
            .unwrap_or(false);
        let want = blinks && self.focused.get() && !self.frame_loop.occluded();
        let mut timer = self.blink.timer.borrow_mut();
        if want == timer.is_some() {
            return;
        }
        if let Some(t) = timer.take() {
            t.invalidate();
            // Hidden either way, by the cover or by a frame without it.
            let hidden = !self.blink.on.get();
            self.uncover();
            if hidden {
                drop(timer);
                self.mark_dirty();
            }
            return;
        }
        // Common modes keep the cursor blinking during live resize and menu tracking.
        let t = self.timer(BLINK, true, true, Self::blink_step);
        self.blink.on.set(true);
        *timer = Some(t);
    }

    /// Half a blink has passed: the cursor goes or comes back. Where it can,
    /// it goes under the cover and comes back by the cover's leaving, and
    /// no frame is drawn for either. The GPU's driver lets go of what it
    /// holds for drawing (some twenty megabytes after launch) only once no
    /// frame has been drawn for a couple of seconds, which a frame every
    /// 0.6 s would never allow a window that does nothing but blink.
    fn blink_step(&self) {
        self.blink.blinks.set(self.blink.blinks.get() + 1);
        if self.blink.covered.get() {
            self.uncover();
            return;
        }
        let on = !self.blink.on.get();
        self.blink.on.set(on);
        if on || !self.cover() {
            self.blink_frame();
        }
    }

    /// Hides the cursor under the cover, if what would then be on screen is
    /// what a frame without the cursor would show: the frame on screen is
    /// the newest and shows the cursor, and the cursor's cell is an empty
    /// one in the pane's own background with nothing drawn over it.
    fn cover(&self) -> bool {
        if !self.blink.shown_on.get()
            || self.frame_loop.is_dirty()
            || self.frame_loop.live_resize()
            || self.frame_loop.in_flight() != 0
            || self.composition.is_composing()
            || self.composition.has_frame()
        {
            return false;
        }
        let metrics = self.metrics.get();
        let Some((cell, bg)) = self
            .with_focused(|p| empty_cursor_cell(p, &metrics))
            .flatten()
        else {
            return false;
        };
        if self.quads.borrow().iter().any(|q| overlap(q.rect, cell)) {
            return false;
        }
        let scale = self.scale.get();
        let pt = |px: i32| f64::from(px) / scale;
        // Layers count from the bottom unless the view's is flipped.
        let y = if self.layer.contentsAreFlipped() {
            pt(cell.y)
        } else {
            self.layer.bounds().size.height - pt(cell.y + cell.h)
        };
        // sRGB, as the Metal layer is, so the cover is the color around it.
        let color = crate::window::srgb(bg);
        // Without the transaction's switch the cover would fade in.
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        self.blink.cover.setFrame(CGRect::new(
            CGPoint::new(pt(cell.x), y),
            CGSize::new(pt(cell.w), pt(cell.h)),
        ));
        self.blink.cover.setBackgroundColor(Some(&color.CGColor()));
        self.blink.cover.setHidden(false);
        CATransaction::commit();
        self.blink.covered.set(true);
        true
    }

    /// Takes the cover away, if it is up: the cursor in the frame under it
    /// shows again, and the blink phase says so.
    pub(super) fn uncover(&self) {
        self.blink.on.set(true);
        if !self.blink.covered.replace(false) {
            return;
        }
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        self.blink.cover.setHidden(true);
        CATransaction::commit();
    }

    /// The blink phase changed and a frame has to show it. Nothing else
    /// changed, so no pane is snapshotted, and an idle window draws the
    /// frame right here: starting the display link would keep it ticking
    /// for IDLE_PAUSE after every blink.
    fn blink_frame(&self) {
        // With frames still waiting for the compositor, asking for another
        // drawable here could block; the display link's tick checks for that.
        if self.frame_loop.idle_and_free() {
            self.draw_now();
        } else {
            self.request_frame();
        }
    }

    /// Typing shows the cursor and starts the blink over.
    pub fn restart_blink(&self) {
        self.blink.delay();
        if self.blink.covered.get() {
            // The frame on screen has the cursor in it.
            self.uncover();
        } else if !self.blink.on.replace(true) {
            self.mark_dirty();
        }
    }
}

/// The cursor's cell in the window's drawable and its color, if the cell is
/// an empty one in the pane's own background, inside the pane: then a frame
/// without the cursor shows that color there and nothing else.
fn empty_cursor_cell(pane: &Pane, m: &CellMetrics) -> Option<(Rect, Rgb)> {
    let frame = &pane.frame;
    let cursor = frame.cursor?;
    if !pane.shown || cursor.wide || cursor.row >= frame.rows || cursor.col >= frame.cols {
        return None;
    }
    let cell = frame.cell(cursor.row, cursor.col);
    if cell.ch != 0x20 || cell.flags != 0 || cell.bg != frame.bg {
        return None;
    }
    let (w, h) = (m.cell_w as i32, m.cell_h as i32);
    let rect = Rect::new(
        pane.origin.x + i32::from(cursor.col) * w,
        pane.origin.y + i32::from(cursor.row) * h,
        w,
        h,
    );
    let (inner, outer) = (rect, pane.rect);
    let inside = inner.x >= outer.x
        && inner.y >= outer.y
        && inner.x + inner.w <= outer.x + outer.w
        && inner.y + inner.h <= outer.y + outer.h;
    inside.then_some((rect, frame.bg))
}

/// Whether two rectangles share any pixel.
fn overlap(a: Rect, b: Rect) -> bool {
    a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h
}
