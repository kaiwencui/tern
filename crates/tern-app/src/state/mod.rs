//! The state of one window (one tab): its panes and their layout, its
//! geometry, and the frame loop that draws it.

use std::cell::{Cell, RefCell};
use std::sync::Arc;

use objc2::rc::{Retained, Weak};
use objc2_app_kit::NSWindow;
use objc2_core_foundation::CGSize;
use objc2_foundation::NSTimer;
use objc2_quartz_core::{CAMetalLayer, kCAGravityTopLeft};
use tern_config::Config;
use tern_core::Scroll;
use tern_layout::{Divider, Layout};
use tern_render::{CellMetrics, Present, Quad};
use tern_types::{PaneId, Rect};

use crate::app::app;
use crate::input::InputState;
use crate::mainthread::{post_to_main, schedule_timer};
use crate::pane::Pane;
use crate::startup::StartupProbe;

mod activity;
mod blink;
mod frames;
mod latency;
mod mouse;
mod overlay;
mod preedit;
mod search;
mod splits;
mod title;
mod transfer;

pub(crate) use activity::PaneActivity;
pub use frames::FrameTime;
use latency::LatencyProbe;

/// The largest texture Metal makes on the GPUs macOS 14 runs on. A larger
/// drawable gets no frames at all, and a window can be wider than this in
/// pixels (one spanning displays, or 8192 points wide at 2x), so the layer
/// draws at this size and scales up.
const MAX_DRAWABLE: i32 = 16384;
/// The mouse pointer over the view.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CursorStyle {
    Text,
    Arrow,
    Pointer,
    ColumnResize,
    RowResize,
    /// A pane picked up to move.
    Grab,
}

impl CursorStyle {
    pub const ALL: [CursorStyle; 6] = [
        CursorStyle::Text,
        CursorStyle::Arrow,
        CursorStyle::Pointer,
        CursorStyle::ColumnResize,
        CursorStyle::RowResize,
        CursorStyle::Grab,
    ];

    pub fn name(self) -> &'static str {
        match self {
            CursorStyle::Text => "text",
            CursorStyle::Arrow => "arrow",
            CursorStyle::Pointer => "pointer",
            CursorStyle::ColumnResize => "col-resize",
            CursorStyle::RowResize => "row-resize",
            CursorStyle::Grab => "grab",
        }
    }
}

/// Everything one window owns. Lives on the main thread; the view, the
/// window delegate and the app call into it.
pub struct WindowState {
    pub id: u64,
    window: Weak<NSWindow>,
    layer: Retained<CAMetalLayer>,
    frame_loop: frames::FrameLoop,
    blink: blink::CursorBlink,
    /// The window is key: the focused pane shows a solid, blinking cursor.
    focused: Cell<bool>,
    size_pt: Cell<(f64, f64)>,
    scale: Cell<f64>,
    font_size: Cell<f32>,
    metrics: Cell<CellMetrics>,
    layout: RefCell<Layout>,
    /// In the layout's visual order.
    panes: RefCell<Vec<Pane>>,
    /// The layout's dividers in the drawable, and the quads that draw them.
    /// Both change only when the layout or the geometry does.
    dividers: RefCell<Vec<Divider>>,
    quads: RefCell<Vec<Quad>>,
    mouse: mouse::MouseState,
    composition: preedit::Composition,
    search: RefCell<search::SearchState>,
    title: title::TitleState,
    activity: RefCell<activity::TabActivity>,
    key_timing: latency::KeyTiming,
    pub(crate) input: InputState,
}

impl WindowState {
    pub fn new(
        id: u64,
        window: &NSWindow,
        pane: Pane,
        metrics: CellMetrics,
        startup: Option<Arc<StartupProbe>>,
    ) -> WindowState {
        // Until the pane's first frame says otherwise.
        let chrome = app().config().theme.bg;
        crate::window::tint(window, chrome);
        let layer = CAMetalLayer::new();
        app().renderer().configure_layer(&layer);
        // A frame drawn for the old size stays put while the window grows,
        // instead of being stretched until the next one arrives.
        // SAFETY: reading a framework constant.
        layer.setContentsGravity(unsafe { kCAGravityTopLeft });
        let latency = Arc::new(LatencyProbe::default());
        let frame_loop = frames::FrameLoop::new(startup, Arc::clone(&latency));
        pane.events.set_frames(frame_loop.requests());
        WindowState {
            id,
            window: Weak::new(window),
            blink: blink::CursorBlink::new(&layer),
            layer,
            frame_loop,
            focused: Cell::new(false),
            size_pt: Cell::new((0.0, 0.0)),
            scale: Cell::new(1.0),
            font_size: Cell::new(app().config().font_size),
            metrics: Cell::new(metrics),
            layout: RefCell::new(Layout::new(pane.id)),
            panes: RefCell::new(vec![pane]),
            dividers: RefCell::new(Vec::new()),
            quads: RefCell::new(Vec::new()),
            mouse: mouse::MouseState::default(),
            composition: preedit::Composition::default(),
            search: RefCell::default(),
            title: title::TitleState::new(chrome),
            activity: RefCell::default(),
            key_timing: latency::KeyTiming::new(latency),
            input: InputState::new(app().records_input()),
        }
    }

    pub fn layer(&self) -> &CAMetalLayer {
        &self.layer
    }

    pub fn window(&self) -> Option<Retained<NSWindow>> {
        self.window.load()
    }

    pub(super) fn timer(
        &self,
        secs: f64,
        repeats: bool,
        common_modes: bool,
        f: fn(&WindowState),
    ) -> Retained<NSTimer> {
        let id = self.id;
        schedule_timer(app().mtm, secs, repeats, common_modes, move || {
            if let Some(state) = app().state(id) {
                f(&state);
            }
        })
    }

    // ---- geometry ----

    /// The view's size in points and the backing scale. Keeps the layer, the
    /// cell metrics and every pane's grid in step.
    pub fn set_geometry(&self, size_pt: (f64, f64), scale: f64) {
        if self.size_pt.get() == size_pt && self.scale.get() == scale {
            return;
        }
        let rescaled = self.scale.get() != scale;
        self.size_pt.set(size_pt);
        self.scale.set(scale);
        self.layer.setContentsScale(scale);
        let (w, h) = self.drawable_size();
        self.layer
            .setDrawableSize(CGSize::new(f64::from(w), f64::from(h)));
        if rescaled {
            self.update_metrics();
        }
        self.relayout();
        if self.frame_loop.live_resize() {
            // The frame for the new size goes out with the resize itself.
            self.draw(Present::WithTransaction);
        } else {
            self.mark_dirty();
        }
    }

    pub fn size_pt(&self) -> (f64, f64) {
        self.size_pt.get()
    }

    pub fn size_px(&self) -> (i32, i32) {
        let (w, h) = self.size_pt.get();
        let s = self.scale.get();
        ((w * s).round() as i32, (h * s).round() as i32)
    }

    /// The layer's drawable: the view in pixels, at least one pixel and no
    /// more than Metal makes. Panes are laid out in this space.
    pub fn drawable_size(&self) -> (u32, u32) {
        drawable_size(self.size_px())
    }

    pub fn scale(&self) -> f64 {
        self.scale.get()
    }

    pub fn metrics(&self) -> CellMetrics {
        self.metrics.get()
    }

    /// The configured padding, in pixels.
    pub fn padding_px(&self) -> (i32, i32) {
        let app = app();
        let config = app.config();
        let s = self.scale.get();
        let px = |pt: u16| (f64::from(pt) * s).round() as i32;
        (px(config.window_padding_x), px(config.window_padding_y))
    }

    pub fn font_size(&self) -> f32 {
        self.font_size.get()
    }

    pub fn set_font_size(&self, size: f32) {
        if (self.font_size.get() - size).abs() < 0.001 {
            return;
        }
        self.font_size.set(size);
        self.font_changed();
        app().session_changed();
    }

    fn update_metrics(&self) {
        self.metrics.set(
            app()
                .renderer()
                .metrics_at(self.font_size.get(), self.scale.get() as f32),
        );
    }

    /// The font changed: new cell metrics, and new grids to match.
    pub fn font_changed(&self) {
        self.update_metrics();
        self.relayout();
        self.mark_dirty();
    }

    /// The configuration was reloaded: open panes take its colors and
    /// cursor, and the layout its padding, dividers and the font's cells.
    pub fn config_changed(&self, old: &Config, new: &Config, font: bool) {
        let theme = old.theme != new.theme;
        let cursor = (old.cursor_style, old.cursor_style_blink)
            != (new.cursor_style, new.cursor_style_blink);
        for p in self.panes.borrow().iter() {
            if theme {
                p.session.set_theme(new.theme.clone());
            }
            if cursor {
                p.session
                    .set_cursor_style(new.cursor_style, new.cursor_style_blink);
            }
        }
        if new.font_size != old.font_size {
            self.font_size.set(new.font_size);
        }
        if font {
            self.update_metrics();
        }
        self.relayout();
        self.mark_dirty();
    }

    // ---- panes ----

    pub fn contains_pane(&self, id: PaneId) -> bool {
        self.panes.borrow().iter().any(|p| p.id == id)
    }

    pub fn focused_pane_id(&self) -> Option<PaneId> {
        self.layout.borrow().focused()
    }

    /// Runs f on the focused pane.
    pub fn with_focused<R>(&self, f: impl FnOnce(&Pane) -> R) -> Option<R> {
        self.with_pane(self.focused_pane_id()?, f)
    }

    /// Runs f on a pane of this window.
    pub fn with_pane<R>(&self, id: PaneId, f: impl FnOnce(&Pane) -> R) -> Option<R> {
        self.panes.borrow().iter().find(|p| p.id == id).map(f)
    }

    pub(super) fn with_pane_mut<R>(&self, id: PaneId, f: impl FnOnce(&mut Pane) -> R) -> Option<R> {
        self.panes
            .borrow_mut()
            .iter_mut()
            .find(|p| p.id == id)
            .map(f)
    }

    /// Takes a pane out of this window's list.
    pub(super) fn take_pane(&self, id: PaneId) -> Option<Pane> {
        let mut panes = self.panes.borrow_mut();
        let i = panes.iter().position(|p| p.id == id)?;
        Some(panes.remove(i))
    }

    /// Runs f on every pane, in layout order.
    pub fn with_panes<R>(&self, f: impl FnOnce(&[Pane]) -> R) -> R {
        f(&self.panes.borrow())
    }

    /// A pane's program ended: true when the pane stays to show why.
    pub fn hold_after_exit(&self, id: PaneId, status: Option<i32>) -> bool {
        let held = self
            .with_pane_mut(id, |p| p.hold_after_exit(status))
            .unwrap_or(false);
        if held {
            self.pane_changed(id);
            self.update_title();
            // Its command has ended with it.
            self.sync_tab_activity(true);
        }
        held
    }

    // ---- terminal actions on the focused pane ----

    pub fn scroll(&self, scroll: Scroll) {
        self.with_focused(|p| p.session.scroll(scroll));
        self.mark_dirty();
    }

    pub fn clear(&self) {
        self.with_focused(|p| p.session.clear());
        self.mark_dirty();
    }

    /// Writes bytes as if typed: the view returns to the bottom and the
    /// cursor stops blinking for a moment.
    pub fn send(&self, bytes: &[u8]) {
        if let Some(id) = self.focused_pane_id() {
            self.send_to(id, bytes);
        }
    }

    /// Writes bytes to a pane as if typed there.
    pub fn send_to(&self, id: PaneId, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        self.typed();
        let scrolled = self.with_pane(id, |p| {
            p.session.write(bytes);
            let back = p.frame.display_offset > 0;
            if back {
                p.session.scroll(Scroll::Bottom);
            }
            back
        });
        self.restart_blink();
        if scrolled == Some(true) {
            self.mark_dirty();
        }
    }

    pub fn select_all(&self) {
        self.with_focused(|p| p.session.select_all());
        self.mark_dirty();
    }

    pub fn select_last_output(&self) {
        if let Some(id) = self.focused_pane_id() {
            self.with_pane(id, |p| p.session.select_last_output());
            self.pane_changed(id);
            self.mark_dirty();
        }
    }

    pub fn jump_prompt(&self, delta: i32) {
        if let Some(id) = self.focused_pane_id() {
            self.with_pane(id, |p| p.session.jump_prompt(delta));
            self.pane_changed(id);
            self.mark_dirty();
        }
    }

    pub fn has_selection(&self) -> bool {
        self.with_focused(|p| p.session.has_selection())
            .unwrap_or(false)
    }

    /// Puts a pane's selection on the clipboard. The text is built on a
    /// thread of its own: a large selection takes a second or more, and
    /// meanwhile the session lets the main thread carry on without it.
    pub fn copy_selection(&self, id: PaneId) {
        let Some(session) = self.with_pane(id, |p| Arc::clone(&p.session)) else {
            return;
        };
        let spawned = std::thread::Builder::new()
            .name("tern-copy".into())
            .spawn(move || {
                if let Some(text) = session.selection_text() {
                    post_to_main(false, move |_| app().clipboard().set_text(&text));
                }
            });
        if let Err(e) = spawned {
            eprintln!("tern: cannot copy: {e}");
        }
    }

    pub fn paste(&self, text: &str) {
        if let Some(id) = self.focused_pane_id() {
            self.paste_to(id, text);
        }
    }

    /// Text as a paste into a pane: bracketed when its program asked.
    pub fn paste_to(&self, id: PaneId, text: &str) {
        let bracketed = self
            .with_pane(id, |p| p.session.modes().bracketed_paste)
            .unwrap_or(false);
        let bytes = tern_input::paste_bytes(text, bracketed);
        self.send_to(id, &bytes);
    }

    // ---- focus and visibility ----

    pub fn focused(&self) -> bool {
        self.focused.get()
    }

    /// The window became key or stopped being key.
    pub fn set_focused(&self, focused: bool) {
        if self.focused.replace(focused) == focused {
            return;
        }
        if focused {
            self.clear_tab_unread();
        }
        self.with_focused(|p| p.session.focus(focused));
        self.blink.show();
        self.mark_dirty();
    }

    // ---- other ----

    /// Where input method windows should appear, in view pixels: the
    /// focused pane's cursor cell.
    pub fn ime_cursor_rect(&self) -> Rect {
        let m = self.metrics.get();
        let (w, h) = (m.cell_w as i32, m.cell_h as i32);
        self.with_focused(|p| {
            let (row, col) = p
                .frame
                .cursor_point
                .map_or((0, 0), |(row, col)| (i32::from(row), i32::from(col)));
            Rect::new(p.origin.x + col * w, p.origin.y + row * h, w, h)
        })
        .unwrap_or(Rect::new(0, 0, w, h))
    }

    /// Stops the frame loop and the sessions; the window is closing.
    pub fn shutdown(&self) {
        self.frame_loop.stop();
        self.blink.stop();
        self.title.stop();
        self.stop_autoscroll();
        self.stop_activity();
        self.drop_move();
        let panes = std::mem::take(&mut *self.panes.borrow_mut());
        let app = app();
        let mut renderer = app.renderer();
        for pane in panes {
            renderer.forget_pane(pane.id);
        }
    }
}

/// The layer's drawable size for a view of this many pixels: at least one
/// pixel, and no more than Metal can make.
fn drawable_size((w, h): (i32, i32)) -> (u32, u32) {
    let clamp = |v: i32| v.clamp(1, MAX_DRAWABLE) as u32;
    (clamp(w), clamp(h))
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2_metal::{MTLCreateSystemDefaultDevice, MTLPixelFormat};

    #[test]
    fn drawable_size_stays_within_what_metal_makes() {
        assert_eq!(drawable_size((800, 500)), (800, 500));
        assert_eq!(drawable_size((0, -3)), (1, 1));
        assert_eq!(drawable_size((16384, 16385)), (16384, 16384));
        assert_eq!(drawable_size((40000, 2098)), (16384, 2098));
    }

    #[test]
    fn metal_takes_the_clamped_size() {
        // CAMetalLayer ignores a drawable size above the limit and keeps the
        // one it had, so an unclamped size would leave a stale drawable.
        let device = MTLCreateSystemDefaultDevice().expect("a Metal device");
        let layer = CAMetalLayer::new();
        layer.setDevice(Some(&device));
        layer.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
        for px in [(800, 500), (40000, 2098), (300, 20000)] {
            let (w, h) = drawable_size(px);
            let size = CGSize::new(f64::from(w), f64::from(h));
            layer.setDrawableSize(size);
            assert_eq!(layer.drawableSize(), size, "{px:?}");
            assert!(layer.nextDrawable().is_some(), "{px:?}");
        }
    }
}
