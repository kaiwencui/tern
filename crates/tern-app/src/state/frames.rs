//! The frame loop: a display link that draws a window when something in it
//! changed and pauses when nothing has.

use std::cell::{Cell, RefCell};
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::ProtocolObject;
use objc2_metal::MTLDrawable;
use objc2_quartz_core::CADisplayLink;
use tern_render::{Image, PaneDraw, Present, PresentedHandler, RenderError, Scene};

use super::WindowState;
use super::latency::LatencyProbe;
use crate::app::app;
use crate::pane::{FrameRequest, Pane};
use crate::startup::StartupProbe;
use tern_types::PaneId;

/// How long the display link keeps running after the last frame, so a burst
/// of output does not stop and restart it on every frame, while stopping
/// between key presses so each one draws as soon as its echo arrives instead
/// of waiting for the display link's next beat.
const IDLE_PAUSE: Duration = Duration::from_millis(64);
/// How many times in a row a frame Metal dropped is drawn again. A frame
/// drawn just before the window reaches the screen is dropped; after this
/// many tries the occlusion notification brings the next frame.
const MAX_REDRAWS: u8 = 3;
/// Frames that may wait for the compositor at once. With more, the next
/// one would wait in nextDrawable (up to a second) on the main thread, so
/// the display link skips a beat instead.
const MAX_IN_FLIGHT: u64 = 2;
/// Beats skipped in a row before drawing anyway, in case a presented
/// handler never came.
const MAX_HELD_BACK: u32 = 30;
/// Frames whose timings the automation socket reports.
const TIMED_FRAMES: usize = 120;

/// The main thread's cost of one frame, in wall-clock time (waits for a
/// session's lock included).
#[derive(Clone, Copy, Default, Debug)]
pub struct FrameTime {
    /// How many panes were snapshotted: those with new output, or all of
    /// them after a change on the main thread.
    pub snapshots: u32,
    /// Taking those snapshots.
    pub snapshot: Duration,
    /// The renderer's preparation and encoding.
    pub prepare: Duration,
    pub encode: Duration,
    /// The whole frame, snapshots and drawing.
    pub total: Duration,
}

/// The most recent frames' timings, in a fixed ring so recording them never
/// allocates.
pub struct FrameTimes {
    ring: [FrameTime; TIMED_FRAMES],
    next: usize,
    len: usize,
}

impl FrameTimes {
    pub(super) fn new() -> FrameTimes {
        FrameTimes {
            ring: [FrameTime::default(); TIMED_FRAMES],
            next: 0,
            len: 0,
        }
    }

    /// Forgets every timing, so what comes next is measured on its own.
    pub fn clear(&mut self) {
        self.len = 0;
    }

    fn push(&mut self, t: FrameTime) {
        self.ring[self.next] = t;
        self.next = (self.next + 1) % TIMED_FRAMES;
        self.len = (self.len + 1).min(TIMED_FRAMES);
    }

    /// Oldest first.
    pub fn recent(&self) -> impl Iterator<Item = &FrameTime> {
        let start = (self.next + TIMED_FRAMES - self.len) % TIMED_FRAMES;
        (0..self.len).map(move |i| &self.ring[(start + i) % TIMED_FRAMES])
    }
}

/// The frame loop's own state: the display link, whether a frame is due,
/// and what came of the frames drawn.
pub(super) struct FrameLoop {
    link: RefCell<Option<Retained<CADisplayLink>>>,
    /// Shared with the panes' sessions, which ask for frames through it.
    frames: Arc<FrameRequest>,
    dirty: Cell<bool>,
    occluded: Cell<bool>,
    live_resize: Cell<bool>,
    last_frame: Cell<Instant>,
    /// Counted by the presented handler on a Metal thread.
    presented_count: Arc<AtomicU64>,
    /// Set by the presented handler when Metal dropped a frame.
    dropped: Arc<AtomicBool>,
    /// Frames drawn that the compositor has not yet shown or dropped.
    in_flight: Arc<AtomicU64>,
    /// Display link callbacks in a row that skipped drawing because too
    /// many frames were in flight.
    held_back: Cell<u32>,
    presented: PresentedHandler,
    redraws: Cell<u8>,
    draws: Cell<u64>,
    startup: Option<Arc<StartupProbe>>,
    /// The next frame snapshots every pane, not only those with new output:
    /// something on the main thread changed what a pane shows.
    snapshot_all: Cell<bool>,
    /// Holds the allocation of each frame's pane list between frames.
    scratch: RefCell<Vec<PaneDraw<'static>>>,
    times: RefCell<FrameTimes>,
}

impl FrameLoop {
    /// A stopped loop, until the view gives it a display link. Key
    /// presses are timed to their frames through latency.
    pub(super) fn new(startup: Option<Arc<StartupProbe>>, latency: Arc<LatencyProbe>) -> FrameLoop {
        let presented_count = Arc::new(AtomicU64::new(0));
        let dropped = Arc::new(AtomicBool::new(false));
        let in_flight = Arc::new(AtomicU64::new(0));
        let presented = {
            let (count, dropped, startup, in_flight) = (
                Arc::clone(&presented_count),
                Arc::clone(&dropped),
                startup.clone(),
                Arc::clone(&in_flight),
            );
            // Every drawn frame comes through here once, in drawing order,
            // so this numbers them as the window's draw count does.
            let handled = AtomicU64::new(0);
            RcBlock::new(move |d: NonNull<ProtocolObject<dyn MTLDrawable>>| {
                let frame = handled.fetch_add(1, Ordering::Relaxed) + 1;
                // Never below zero, should a frame be reported twice.
                let _ = in_flight
                    .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1));
                // SAFETY: Metal passes the drawable this handler was added to.
                let at = unsafe { d.as_ref() }.presentedTime(); // Zero means the drawable was dropped instead of shown.
                latency.presented(frame, at);
                if at > 0.0 {
                    count.fetch_add(1, Ordering::Relaxed);
                    if let Some(probe) = &startup {
                        probe.presented(frame, at);
                    }
                } else {
                    dropped.store(true, Ordering::Relaxed);
                }
            })
        };
        FrameLoop {
            link: RefCell::new(None),
            frames: Arc::new(FrameRequest::default()),
            dirty: Cell::new(true),
            occluded: Cell::new(false),
            live_resize: Cell::new(false),
            last_frame: Cell::new(Instant::now()),
            presented_count,
            dropped,
            in_flight,
            held_back: Cell::new(0),
            presented,
            redraws: Cell::new(0),
            draws: Cell::new(0),
            startup,
            snapshot_all: Cell::new(true),
            scratch: RefCell::new(Vec::new()),
            times: RefCell::new(FrameTimes::new()),
        }
    }

    /// What the window's panes ask for frames through.
    pub(super) fn requests(&self) -> Arc<FrameRequest> {
        Arc::clone(&self.frames)
    }

    /// A frame is due.
    pub(super) fn is_dirty(&self) -> bool {
        self.dirty.get()
    }

    pub(super) fn occluded(&self) -> bool {
        self.occluded.get()
    }

    pub(super) fn live_resize(&self) -> bool {
        self.live_resize.get()
    }

    /// Frames drawn that the compositor has not yet shown or dropped.
    pub(super) fn in_flight(&self) -> u64 {
        self.in_flight.load(Ordering::Acquire)
    }

    /// The display link is stopped and no frame waits for the compositor
    /// beyond what it takes: a frame can be drawn right now without
    /// blocking or starting the link.
    pub(super) fn idle_and_free(&self) -> bool {
        let idle = self.link.borrow().as_ref().is_none_or(|l| l.isPaused());
        idle && self.in_flight() < MAX_IN_FLIGHT
    }

    /// A hidden window took note of the frame requests its sessions made
    /// without drawing: the next request asks the main thread again. A
    /// request that comes in meanwhile is taken too.
    pub(super) fn forget_requests(&self) {
        loop {
            self.frames.take();
            if self.frames.stop() {
                break;
            }
        }
    }

    /// Lets go of the display link; the window is closing.
    pub(super) fn stop(&self) {
        if let Some(link) = self.link.take() {
            // The link retains the view; invalidating breaks that cycle.
            link.invalidate();
        }
    }
}

impl WindowState {
    // ---- the frame loop ----

    /// The frame requests the window's panes make, for a pane joining it.
    pub(super) fn frame_requests(&self) -> Arc<FrameRequest> {
        self.frame_loop.requests()
    }

    pub fn frames_presented(&self) -> u64 {
        self.frame_loop.presented_count.load(Ordering::Relaxed)
    }

    pub fn draws(&self) -> u64 {
        self.frame_loop.draws.get()
    }

    pub fn frame_times(&self) -> std::cell::Ref<'_, FrameTimes> {
        self.frame_loop.times.borrow()
    }

    pub fn clear_frame_times(&self) {
        self.frame_loop.times.borrow_mut().clear();
    }

    pub fn link_running(&self) -> bool {
        self.frame_loop
            .link
            .borrow()
            .as_ref()
            .is_some_and(|link| !link.isPaused())
    }

    pub fn occluded(&self) -> bool {
        self.frame_loop.occluded.get()
    }

    pub fn set_occluded(&self, occluded: bool) {
        self.frame_loop.occluded.set(occluded);
        if occluded {
            // Nothing is drawn while hidden, so the blink would only wake
            // the main thread.
            self.update_blink();
        } else {
            self.mark_dirty();
        }
    }

    pub fn set_live_resize(&self, on: bool) {
        self.frame_loop.live_resize.set(on);
        self.layer.setPresentsWithTransaction(on);
        self.mark_dirty();
    }

    /// Takes the display link the view created.
    pub fn attach_display_link(&self, link: Retained<CADisplayLink>) {
        if let Some(old) = self.frame_loop.link.replace(Some(link)) {
            old.invalidate();
        }
        self.mark_dirty();
    }

    /// Something on the main thread changed what the panes show: the next
    /// frame snapshots every pane.
    pub fn mark_dirty(&self) {
        self.frame_loop.snapshot_all.set(true);
        self.request_frame();
    }

    /// One pane's content changed on the main thread (a selection, a
    /// scroll): only it is snapshotted.
    pub fn pane_changed(&self, id: PaneId) {
        self.with_pane(id, |p| p.events.mark_changed());
        self.request_frame();
    }

    /// Asks for a frame, starting the display link if it was idle. Only the
    /// panes flagged as changed are snapshotted.
    pub fn request_frame(&self) {
        self.frame_loop.dirty.set(true);
        self.frame_loop.redraws.set(0);
        if self.frame_loop.occluded.get() {
            return;
        }
        if let Some(link) = &*self.frame_loop.link.borrow() {
            self.frame_loop.frames.started();
            if link.isPaused() {
                link.setPaused(false);
            }
        }
    }

    /// A session has output while the display link was stopped: the frame
    /// is drawn now rather than at the next vsync, so it is presented one
    /// refresh sooner (an echoed key shows a frame earlier), and the link
    /// takes over from there.
    pub fn woke(&self) {
        let paused = self
            .frame_loop
            .link
            .borrow()
            .as_ref()
            .is_some_and(|l| l.isPaused());
        self.request_frame();
        if self.frame_loop.occluded.get() {
            self.check_output_soon();
            return;
        }
        if paused && !self.frame_loop.live_resize.get() {
            self.tick();
        }
    }

    /// One display link callback: draw if something changed, and pause the
    /// link once the window has been idle for a while.
    pub fn tick(&self) {
        // Drawables and command buffers are autoreleased; without a pool of
        // its own a stream of frames with no events would pile them up.
        autoreleasepool(|_| self.tick_inner());
    }

    fn tick_inner(&self) {
        let start = Instant::now();
        if self.frame_loop.frames.take() {
            self.frame_loop.dirty.set(true);
        }
        if self.frame_loop.dropped.swap(false, Ordering::Relaxed)
            && self.frame_loop.redraws.get() < MAX_REDRAWS
        {
            self.frame_loop
                .redraws
                .set(self.frame_loop.redraws.get() + 1);
            self.frame_loop.dirty.set(true);
        }
        if self.frame_loop.dirty.get()
            && !self.frame_loop.occluded.get()
            && self.frame_loop.in_flight.load(Ordering::Acquire) >= MAX_IN_FLIGHT
            && self.frame_loop.held_back.get() < MAX_HELD_BACK
        {
            // The compositor is behind; drawing now would block.
            self.frame_loop
                .held_back
                .set(self.frame_loop.held_back.get() + 1);
            return;
        }
        if self.frame_loop.dirty.get() && !self.frame_loop.occluded.get() {
            self.frame_loop.held_back.set(0);
            self.frame_loop.dirty.set(false);
            let present = if self.frame_loop.live_resize.get() {
                Present::WithTransaction
            } else {
                Present::Async
            };
            if !self.draw(present) {
                // No drawable this time; try again on the next vsync.
                self.frame_loop.dirty.set(true);
            }
            self.frame_loop.last_frame.set(start);
        } else if self.frame_loop.occluded.get()
            || start.duration_since(self.frame_loop.last_frame.get()) >= IDLE_PAUSE
        {
            self.pause();
        }
    }

    /// Draws now instead of at the next vsync, so a new window shows its
    /// content as soon as it is on screen.
    pub fn draw_now(&self) {
        if self.frame_loop.occluded.get() {
            return;
        }
        self.frame_loop.dirty.set(!self.draw(Present::Async));
        self.frame_loop.last_frame.set(Instant::now());
    }

    fn pause(&self) {
        let link = self.frame_loop.link.borrow();
        let Some(link) = &*link else { return };
        if link.isPaused() {
            return;
        }
        if self.frame_loop.frames.stop() {
            link.setPaused(true);
        } else {
            // A session asked for a frame as the loop was stopping.
            self.frame_loop.dirty.set(true);
        }
    }

    /// Snapshots the panes that changed and draws every pane the layout
    /// shows. A pane whose wakeup arrived while nothing was drawn keeps its
    /// flag until it is drawn, so it is never left stale.
    pub(super) fn draw(&self, present: Present) -> bool {
        let start = Instant::now();
        if self.blink.is_covered() {
            // This frame replaces the one under the cover. It shows the
            // cursor, and the blink starts over, as when a key is typed.
            self.uncover();
            self.blink.delay();
        }
        let mut panes = self.panes.borrow_mut();
        let all = self.frame_loop.snapshot_all.replace(false);
        let mut snapshots = 0;
        for pane in panes.iter_mut().filter(|p| p.shown) {
            // Not short-circuited: the flag is taken either way.
            if pane.events.take_changed() | all {
                pane.session.snapshot(&mut pane.frame);
                snapshots += 1;
            }
        }
        let snapshot = start.elapsed();
        // AppKit is told only once the panes are let go: tinting the window
        // could have AppKit lay it out, and so call back into the view.
        let chrome = super::title::chrome_color(&panes);
        if self.composition.is_composing() || self.search_open() || self.composition.has_frame() {
            self.update_preedit_frame(&mut panes);
        }
        let content = self
            .frame_loop
            .startup
            .as_ref()
            .filter(|probe| probe.wants_content())
            .is_some_and(|_| panes.iter().any(Pane::shows_content));
        let app = app();
        let mut renderer = app.renderer();
        // Counted before the frame can be reported back.
        self.frame_loop.in_flight.fetch_add(1, Ordering::AcqRel);
        let size_pt = self.font_size.get();
        let drawn = self.with_scene(&panes, |scene| {
            renderer.draw_sized(
                &self.layer,
                scene,
                size_pt,
                present,
                Some(&self.frame_loop.presented),
            )
        });
        if !drawn {
            self.frame_loop.in_flight.fetch_sub(1, Ordering::AcqRel);
        }
        let stats = renderer.stats();
        drop(renderer);
        drop(panes);
        self.sync_chrome(chrome);
        self.frame_loop.times.borrow_mut().push(FrameTime {
            snapshots,
            snapshot,
            prepare: stats.prepare,
            encode: stats.encode,
            total: start.elapsed(),
        });
        if drawn {
            self.blink.drawn(self.focused.get());
            self.frame_loop.draws.set(self.frame_loop.draws.get() + 1);
            let panes = self.panes.borrow();
            self.key_drawn(self.frame_loop.draws.get(), |id| {
                panes.iter().find(|p| p.id == id).map(|p| p.frame.seq)
            });
            drop(panes);
            if let Some(probe) = &self.frame_loop.startup {
                if self.frame_loop.draws.get() == 1 {
                    probe.mark("first frame drawn");
                }
                if content {
                    probe.content_drawn(self.frame_loop.draws.get());
                }
            }
        }
        self.update_blink();
        // Only output can have changed the directory or running command; a blink cannot.
        if drawn && snapshots > 0 {
            self.refresh_directory_title();
            self.check_activity_after_output();
        }
        drawn
    }

    /// Builds the window's scene from the panes' current frames.
    fn with_scene<R>(&self, panes: &[Pane], f: impl FnOnce(&Scene) -> R) -> R {
        let (width, height) = self.drawable_size();
        let focused_id = self.focused_pane_id();
        let dim = if panes.iter().filter(|p| p.shown).nth(1).is_some() {
            app().config().unfocused_split_dim
        } else {
            0.0
        };
        let clear = panes.first().map_or(0, |p| p.frame.bg);
        let preedit = self.composition.frame();
        let mut draws = recycle(std::mem::take(&mut *self.frame_loop.scratch.borrow_mut()));
        for pane in panes.iter().filter(|p| p.shown) {
            let focused = Some(pane.id) == focused_id;
            let frame = match &*preedit {
                Some((id, composed)) if *id == pane.id => composed,
                _ => &pane.frame,
            };
            draws.push(PaneDraw {
                id: pane.id,
                rect: pane.rect,
                origin: pane.origin,
                frame,
                focused: focused && self.focused.get(),
                cursor_on: !focused || self.blink.is_on(),
                dim: if focused { 0.0 } else { dim },
            });
        }
        let quads = self.quads.borrow();
        let scale = self.scale.get();
        let has_scrolled = draws
            .iter()
            .any(|p| p.frame.display_offset > 0 && p.frame.history > 0);
        let mut combined_quads = Vec::new();
        let scene_quads: &[tern_render::Quad] = if has_scrolled {
            combined_quads.reserve(quads.len() + draws.len());
            combined_quads.extend_from_slice(&quads);
            for p in &draws {
                if let Some(thumb) = super::overlay::scrollbar_thumb(
                    p.rect,
                    p.frame.rows,
                    p.frame.history,
                    p.frame.display_offset,
                    p.frame.fg,
                    scale,
                ) {
                    combined_quads.push(thumb);
                }
            }
            &combined_quads
        } else {
            &quads
        };
        let scene = Scene {
            width,
            height,
            scale: scale as f32,
            clear,
            panes: &draws,
            quads: scene_quads,
        };
        let result = f(&scene);
        drop(quads);
        *self.frame_loop.scratch.borrow_mut() = recycle(draws);
        drop(preedit);
        result
    }

    /// Brings every pane's frame up to date outside the frame loop, for
    /// readers that need the screen as it is now.
    pub fn refresh(&self) {
        let mut changed = false;
        for pane in self.panes.borrow_mut().iter_mut() {
            changed |= pane.session.snapshot(&mut pane.frame);
        }
        if changed {
            // The snapshot took the panes' pending changes; draw them on
            // screen too.
            self.mark_dirty();
        }
    }

    /// Renders what the window shows into memory, as of now.
    pub fn render_offscreen(&self) -> Result<Image, RenderError> {
        self.refresh();
        self.update_preedit_frame(&mut self.panes.borrow_mut());
        let panes = self.panes.borrow();
        let app = app();
        let mut renderer = app.renderer();
        let size_pt = self.font_size.get();
        self.with_scene(&panes, |scene| {
            renderer.render_offscreen_sized(scene, size_pt)
        })
    }
}

/// Reuses a vector's allocation for references of another lifetime. Its
/// elements are dropped first, and collecting an emptied vector's iterator
/// into a vector of a type of the same size and alignment reuses the buffer
/// in place, so no frame allocates its pane list.
fn recycle<'a, 'b>(mut v: Vec<PaneDraw<'a>>) -> Vec<PaneDraw<'b>> {
    v.clear();
    v.into_iter()
        .map(|_| unreachable!("the vector is empty"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tern_types::{Frame, Point, Rect};

    #[test]
    fn recycling_keeps_the_allocation() {
        let frame = Frame::default();
        let mut v: Vec<PaneDraw> = Vec::with_capacity(8);
        let ptr = v.as_ptr() as usize;
        v.push(PaneDraw {
            id: 1,
            rect: Rect::default(),
            origin: Point::default(),
            frame: &frame,
            focused: true,
            cursor_on: true,
            dim: 0.0,
        });
        let back: Vec<PaneDraw<'static>> = recycle(v);
        assert!(back.is_empty());
        assert_eq!(back.capacity(), 8);
        assert_eq!(back.as_ptr() as usize, ptr);
    }

    #[test]
    fn frame_times_keep_the_most_recent() {
        let mut t = FrameTimes::new();
        assert_eq!(t.recent().count(), 0);
        for i in 0..(TIMED_FRAMES as u64 + 5) {
            t.push(FrameTime {
                total: Duration::from_micros(i),
                ..FrameTime::default()
            });
        }
        let totals: Vec<u64> = t.recent().map(|f| f.total.as_micros() as u64).collect();
        assert_eq!(totals.len(), TIMED_FRAMES);
        assert_eq!(totals[0], 5);
        assert_eq!(*totals.last().unwrap(), TIMED_FRAMES as u64 + 4);
    }
}
