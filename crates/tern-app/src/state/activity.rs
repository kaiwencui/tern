//! What a tab shows of the work in it, on the trailing end of its tab
//! (`NSWindowTab.accessoryView`): a progress ring or a spinner while a
//! program reports progress (OSC 9;4), a spinner while a command runs, and
//! a dot on a tab not in front once a command there has ended (red if it
//! failed) or rang the bell, until the tab is selected.
//!
//! Whether a command runs comes from the shell when it has shell
//! integration (OSC 133;C and D), and otherwise from whether a program
//! other than the shell has the terminal. A command that keeps the
//! terminal in line mode (a build, a copy) is working until it ends. An
//! interactive program (an editor, Claude Code, ssh) takes the keyboard
//! itself, and counts as working only while it keeps producing output of
//! its own for a while: not the echo of what is typed, not answers to mouse
//! or focus reports, not a redraw for a new size, and not the brief redraw
//! that programs such as htop or watch make every second or two.
//!
//! The tab looks again on a timer only while time alone can change what
//! it shows: shortly after output, and while an interactive program counts
//! as working until it has been quiet for a while. A command that keeps the
//! terminal in line mode, or progress a program reported, holds until an
//! event says otherwise (the shell's report, output such as the prompt the
//! shell prints when the command ends, the program's exit), so a tab whose
//! command runs quietly for hours wakes nothing.

use std::cell::Cell;
use std::time::{Duration, Instant};

use objc2::rc::Retained;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSBezierPath, NSControlSize, NSProgressIndicator, NSProgressIndicatorStyle, NSResponder, NSView,
};
use objc2_foundation::{NSObject, NSPoint, NSRect, NSSize, NSTimer};
use tern_core::{OutputActivity, Progress, Session};
use tern_types::{PaneId, Rgb};

use super::WindowState;
use crate::app::app;
use crate::pane::CommandEvent;

/// After drawn output, the tab looks again at most this often, and output
/// that came sooner is looked at this long after the last look; a hidden
/// window, which draws nothing, looks this long after it was told of
/// output.
const ACTIVITY_CHECK_INTERVAL: Duration = Duration::from_millis(600);
/// How often the tab looks while time alone can change what it shows.
const BUSY_POLL_SECS: f64 = 0.75;
/// Output this soon after input (a key, a mouse or focus report, a new
/// size) is the program answering it, not work of its own.
const INPUT_ECHO_GRACE: Duration = Duration::from_millis(500);
/// An interactive program is working once its own output has kept coming
/// for this long (as a stream, see tern_core::OutputActivity)...
const SUSTAINED_OUTPUT: Duration = Duration::from_secs(1);
/// ...and stops once it has been quiet for this long.
const INTERACTIVE_QUIET_TIMEOUT: Duration = Duration::from_secs(3);

/// Matches `NSProgressIndicator` with `NSControlSize::Small` (16×16 pt) so
/// AppKit's `NSTabButton` Auto Layout places the spinner and completion dot at
/// the exact same trailing, vertically-centered slot.
const INDICATOR_SIZE: f64 = 16.0;
const DOT_DIAMETER: f64 = 6.0;

const UNREAD_DOT_COLOR: Rgb = 0x3d8af7;
const ERROR_DOT_COLOR: Rgb = 0xe06c75;
const PAUSE_DOT_COLOR: Rgb = 0xe5c07b;

struct DotIvars {
    color: Cell<Rgb>,
}

define_class!(
    // SAFETY: NSView has no subclassing requirements and DotIvars is plain data.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "TernTabDotView"]
    #[ivars = DotIvars]
    struct TabDotView;

    // SAFETY: signatures match NSView's intrinsicContentSize and drawRect:.
    impl TabDotView {
        #[unsafe(method(intrinsicContentSize))]
        fn intrinsic_content_size(&self) -> NSSize {
            NSSize::new(INDICATOR_SIZE, INDICATOR_SIZE)
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let rect = centered_dot_rect(self.bounds(), DOT_DIAMETER);
            crate::window::srgb(self.ivars().color.get()).setFill();
            NSBezierPath::bezierPathWithOvalInRect(rect).fill();
        }
    }
);

impl TabDotView {
    fn new(mtm: MainThreadMarker, color: Rgb) -> Retained<Self> {
        let frame = NSRect::new(
            NSPoint::new(0.0, 0.0),
            NSSize::new(INDICATOR_SIZE, INDICATOR_SIZE),
        );
        let this = Self::alloc(mtm).set_ivars(DotIvars {
            color: Cell::new(color),
        });
        // SAFETY: NSView's designated initializer with an NSRect frame.
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }

    fn set_color(&self, color: Rgb) {
        if self.ivars().color.replace(color) != color {
            self.setNeedsDisplay(true);
        }
    }
}

fn centered_dot_rect(bounds: NSRect, diameter: f64) -> NSRect {
    let x = bounds.origin.x + (bounds.size.width - diameter) * 0.5;
    let y = bounds.origin.y + (bounds.size.height - diameter) * 0.5;
    NSRect::new(NSPoint::new(x, y), NSSize::new(diameter, diameter))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Indicator {
    #[default]
    None,
    Spinner,
    Determinate(u8),
    Dot(Dot),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dot {
    /// A command ended, or the bell rang or a notification came.
    Unread,
    /// A command failed.
    Failed,
    /// The program reports an error (OSC 9;4;2).
    ProgressError,
    /// The program reports it is paused (OSC 9;4;4).
    Paused,
}

impl Dot {
    fn color(self) -> Rgb {
        match self {
            Dot::Unread => UNREAD_DOT_COLOR,
            Dot::Failed | Dot::ProgressError => ERROR_DOT_COLOR,
            Dot::Paused => PAUSE_DOT_COLOR,
        }
    }
}

pub(super) struct TabActivity {
    /// What the tab's state calls for, and what its tab shows: nothing
    /// while there is no tab bar.
    desired: Indicator,
    shown: Indicator,
    busy: bool,
    /// Time alone may change what the tab shows: output came lately, or an
    /// interactive program counts as working until it is quiet.
    watch: bool,
    /// Something ended or rang while the tab was not in front.
    unread: bool,
    /// A command failed while the tab was not in front.
    failed: bool,
    last_check: Instant,
    /// Looks again every BUSY_POLL_SECS while time alone can change the
    /// verdict (see sync_tab_activity).
    poll_timer: Option<Retained<NSTimer>>,
    /// Looks once at output not looked at yet: output a hidden window was
    /// told of, or output drawn too soon after the last look.
    output_check: Option<Retained<NSTimer>>,
    spinner: Option<Retained<NSProgressIndicator>>,
    dot: Option<Retained<TabDotView>>,
}

impl Default for TabActivity {
    fn default() -> Self {
        Self {
            desired: Indicator::None,
            shown: Indicator::None,
            busy: false,
            watch: false,
            unread: false,
            failed: false,
            last_check: Instant::now()
                .checked_sub(ACTIVITY_CHECK_INTERVAL)
                .unwrap_or_else(Instant::now),
            poll_timer: None,
            output_check: None,
            spinner: None,
            dot: None,
        }
    }
}

impl TabActivity {
    fn ensure_spinner(&mut self, mtm: MainThreadMarker) -> Retained<NSProgressIndicator> {
        if let Some(s) = &self.spinner {
            return s.clone();
        }
        let frame = NSRect::new(
            NSPoint::new(0.0, 0.0),
            NSSize::new(INDICATOR_SIZE, INDICATOR_SIZE),
        );
        let s = NSProgressIndicator::initWithFrame(NSProgressIndicator::alloc(mtm), frame);
        s.setStyle(NSProgressIndicatorStyle::Spinning);
        s.setControlSize(NSControlSize::Small);
        s.setDisplayedWhenStopped(true);
        s.setMinValue(0.0);
        s.setMaxValue(100.0);
        self.spinner = Some(s.clone());
        s
    }

    fn ensure_dot(&mut self, mtm: MainThreadMarker, color: Rgb) -> Retained<NSView> {
        let dot = match &self.dot {
            Some(v) => {
                v.set_color(color);
                v.clone()
            }
            None => {
                let v = TabDotView::new(mtm, color);
                self.dot = Some(v.clone());
                v
            }
        };
        Retained::into_super(dot)
    }

    fn stop_spinner(&self) {
        if let Some(s) = &self.spinner {
            // SAFETY: stopAnimation: accepts a nil sender on the main thread.
            unsafe { s.stopAnimation(None) };
        }
    }

    pub(super) fn stop(&mut self) {
        for timer in [self.poll_timer.take(), self.output_check.take()]
            .into_iter()
            .flatten()
        {
            timer.invalidate();
        }
        self.stop_spinner();
    }
}

impl WindowState {
    /// A program reported progress (OSC 9;4). The report holds while the
    /// job that made it has the terminal.
    pub fn set_pane_progress(&self, id: PaneId, progress: Progress) {
        let (changed, finished_active) = self
            .with_pane_mut(id, |p| {
                let job = p.session.foreground_group();
                p.activity.report_progress(progress, job)
            })
            .unwrap_or((false, false));
        if finished_active && !self.focused.get() {
            self.activity.borrow_mut().unread = true;
        }
        if changed {
            self.sync_tab_activity(true);
        }
    }

    /// The pane's shell started or finished a command line (shell
    /// integration). A finished one leaves a dot on a tab not in front, red
    /// if it failed. Progress a command reported ends with it.
    pub fn pane_commands(&self, id: PaneId, events: &[CommandEvent]) {
        let mut ended = None;
        self.with_pane_mut(id, |p| {
            for event in events {
                if let Some(status) = p.activity.command(*event) {
                    ended = Some(status);
                }
            }
        });
        if let Some(status) = ended
            && !self.focused.get()
        {
            let mut act = self.activity.borrow_mut();
            act.unread = true;
            act.failed |= status.is_some_and(|code| code != 0);
        }
        self.sync_tab_activity(true);
        if ended.is_some() {
            // It may have changed directory.
            app().session_changed();
        }
    }

    /// Marks the tab as having an unread bell or notification if it is not the
    /// active key window. For interactive raw-mode apps (e.g. Claude Code
    /// signaling turn completion), also ends output-busy spinning, so the dot
    /// shows at once: output before now no longer counts.
    pub fn mark_tab_attention(&self) {
        if self.focused.get() {
            return;
        }
        let now = Instant::now();
        for p in self.panes.borrow_mut().iter_mut() {
            p.activity.attention(now);
        }
        self.activity.borrow_mut().unread = true;
        self.sync_tab_activity(true);
    }

    pub(super) fn clear_tab_unread(&self) {
        let had = {
            let mut act = self.activity.borrow_mut();
            let was = act.unread || act.failed;
            act.unread = false;
            act.failed = false;
            was
        };
        if had {
            self.sync_tab_activity(false);
        }
    }

    /// Output was drawn. Output that came too soon after the last look is
    /// looked at shortly, never skipped: it may be the prompt that says a
    /// quiet command ended, which no timer looks for.
    pub(super) fn check_activity_after_output(&self) {
        let due = self.activity.borrow().last_check.elapsed() >= ACTIVITY_CHECK_INTERVAL;
        if due {
            self.sync_tab_activity(true);
        } else {
            self.check_output_soon();
        }
    }

    /// Looks at the output shortly. A hidden window, told of output that
    /// no frame will show, then has its sessions and its frame loop tell it
    /// of the next, which they would otherwise hold back until a frame took
    /// this.
    pub(super) fn check_output_soon(&self) {
        if self.activity.borrow().output_check.is_some() {
            return;
        }
        let timer = self.timer(
            ACTIVITY_CHECK_INTERVAL.as_secs_f64(),
            false,
            false,
            |state| {
                state.activity.borrow_mut().output_check = None;
                state.take_hidden_output();
            },
        );
        self.activity.borrow_mut().output_check = Some(timer);
    }

    fn take_hidden_output(&self) {
        if self.frame_loop.occluded() {
            for p in self.panes.borrow().iter() {
                p.session.rearm_wakeup();
            }
            self.frame_loop.forget_requests();
        }
        self.sync_tab_activity(true);
    }

    /// Recomputes busy/progress state and updates `NSWindowTab.accessoryView`.
    pub fn sync_tab_activity(&self, check_foreground: bool) {
        let app = app();
        let Some(window) = self.window() else {
            return;
        };

        let (mut busy, mut watch) = {
            let act = self.activity.borrow();
            (act.busy, act.watch)
        };
        if check_foreground {
            let now = Instant::now();
            let mut now_busy = false;
            let mut now_watch = false;
            for p in self.panes.borrow_mut().iter_mut() {
                let eval = p.activity.check(now, p.held, &p.session);
                now_busy |= eval.busy;
                // Working for as long as its output keeps coming, which a
                // later look has to see stop.
                now_watch |= eval.watch || eval.own_output.is_some();
            }
            let mut act = self.activity.borrow_mut();
            act.last_check = now;
            if act.busy && !now_busy && !self.focused.get() {
                act.unread = true;
            }
            act.busy = now_busy;
            act.watch = now_watch;
            busy = now_busy;
            watch = now_watch;
        }

        let explicit_progress = self.with_panes(|panes| {
            panes
                .iter()
                .map(|p| p.activity.progress())
                .find(|p| *p != Progress::Hidden)
                .unwrap_or(Progress::Hidden)
        });
        let desired = {
            let act = self.activity.borrow();
            desired_indicator(explicit_progress, busy, act.unread, act.failed)
        };
        self.activity.borrow_mut().desired = desired;
        // Only run AppKit's spinning animation when a tab bar can actually show it.
        let show_on_tab = crate::window::has_sibling_tabs(&window) || app.tab_bar_visible(&window);
        let applied = if show_on_tab {
            desired
        } else {
            Indicator::None
        };

        let mut act = self.activity.borrow_mut();
        if act.shown != applied {
            act.shown = applied;
            let tab = window.tab();
            match applied {
                Indicator::None => {
                    act.stop_spinner();
                    tab.setAccessoryView(None);
                }
                Indicator::Spinner => {
                    let s = act.ensure_spinner(app.mtm);
                    s.setIndeterminate(true);
                    // SAFETY: startAnimation: accepts a nil sender on the main thread.
                    unsafe { s.startAnimation(None) };
                    tab.setAccessoryView(Some(&s));
                }
                Indicator::Determinate(pct) => {
                    let s = act.ensure_spinner(app.mtm);
                    act.stop_spinner();
                    s.setIndeterminate(false);
                    s.setDoubleValue(f64::from(pct));
                    tab.setAccessoryView(Some(&s));
                }
                Indicator::Dot(dot) => {
                    act.stop_spinner();
                    let v = act.ensure_dot(app.mtm, dot.color());
                    tab.setAccessoryView(Some(&v));
                }
            }
        }

        // Only while time alone can change the verdict: output came lately,
        // or an interactive program works until it has been quiet a while.
        // A line-mode command and reported progress last until an event
        // ends them, which looks again itself.
        if watch && act.poll_timer.is_none() {
            act.poll_timer = Some(self.timer(BUSY_POLL_SECS, true, false, |s| {
                s.sync_tab_activity(true);
            }));
        } else if !watch && let Some(t) = act.poll_timer.take() {
            t.invalidate();
        }
    }

    /// What the tab's activity calls for, and what its tab shows, as the
    /// automation socket names them.
    pub fn activity(&self) -> (String, String) {
        let act = self.activity.borrow();
        (act.desired.name(), act.shown.name())
    }

    pub(super) fn stop_activity(&self) {
        self.activity.borrow_mut().stop();
        if let Some(window) = self.window() {
            window.tab().setAccessoryView(None);
        }
    }
}

/// What one pane knows of the work in it, for its tab's indicator.
#[derive(Default)]
pub(crate) struct PaneActivity {
    /// The progress the running program last reported (OSC 9;4).
    progress: Progress,
    /// True once the foreground program reports progress, whose report
    /// then holds instead of guessing from output; cleared when that job
    /// no longer has the terminal.
    progress_managed: bool,
    /// The job that had the terminal when progress was reported.
    progress_owner: Option<i32>,
    /// The shell reports its command lines (shell integration), and
    /// whether one is running.
    shell_reports: bool,
    command_running: bool,
    /// The latest output that counted as the program's own work.
    own_output: Option<Instant>,
    /// When the bell or a notification made output before it not count as
    /// work.
    attention_at: Option<Instant>,
}

impl PaneActivity {
    pub(crate) fn progress(&self) -> Progress {
        self.progress
    }

    /// A program reported progress while job had the terminal. Returns
    /// whether that changed anything, and whether progress under way
    /// just ended.
    fn report_progress(&mut self, progress: Progress, job: Option<i32>) -> (bool, bool) {
        let prev = self.progress;
        let was_managed = self.progress_managed;
        self.progress = progress;
        self.progress_managed = true;
        self.progress_owner = job;
        let finished = matches!(prev, Progress::Indeterminate | Progress::Set(_))
            && progress == Progress::Hidden;
        (prev != progress || !was_managed, finished)
    }

    /// The shell started or finished a command line. Progress a command
    /// reported ends with it. Returns the exit status, if one finished.
    fn command(&mut self, event: CommandEvent) -> Option<Option<i32>> {
        self.shell_reports = true;
        self.progress = Progress::Hidden;
        self.progress_managed = false;
        self.own_output = None;
        match event {
            CommandEvent::Started => {
                self.command_running = true;
                None
            }
            CommandEvent::Finished(status) => {
                self.command_running = false;
                Some(status)
            }
        }
    }

    /// The bell rang or a notification came: output before now no longer
    /// counts as work.
    fn attention(&mut self, now: Instant) {
        self.own_output = None;
        self.attention_at = Some(now);
    }

    /// Looks at the pane as of now: whether it is working, given what its
    /// session shows, and whether the program it ran (held) has ended.
    fn check(&mut self, now: Instant, held: bool, session: &Session) -> PaneActivityEval {
        if held {
            self.progress = Progress::Hidden;
            self.progress_managed = false;
            self.own_output = None;
            return PaneActivityEval {
                busy: false,
                watch: false,
                own_output: None,
            };
        }
        let job = session.foreground_group();
        if self.progress_managed && (job.is_none() || job != self.progress_owner) {
            // The job that reported progress is gone: it ended, was
            // killed, or gave the terminal back.
            self.progress = Progress::Hidden;
            self.progress_managed = false;
        }
        let running = if self.shell_reports {
            self.command_running
        } else {
            job.is_some()
        };
        let signals = PaneSignals {
            running,
            canonical: running && session.is_canonical_input(),
            progress_managed: self.progress_managed,
            output: session.output_activity(),
            stimulus: session.last_input().max(self.attention_at),
        };
        let eval = eval_pane_activity(now, &signals, self.own_output);
        self.own_output = eval.own_output;
        eval
    }
}

/// What one pane tells of the work in it, as of a check.
#[derive(Clone, Copy, Debug)]
struct PaneSignals {
    /// A command runs: as the shell reports, or else as a program other
    /// than the shell has the terminal.
    running: bool,
    /// The terminal is in line mode: a batch command rather than an
    /// interactive program.
    canonical: bool,
    /// The running program reports its own progress.
    progress_managed: bool,
    output: OutputActivity,
    /// When the program was last given something to answer (input, a focus
    /// report, a new size), or the bell made output before it not count.
    stimulus: Option<Instant>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PaneActivityEval {
    busy: bool,
    /// Not working yet, but output came lately that may turn out to be:
    /// look again soon.
    watch: bool,
    /// The latest output that counted as the program's own work.
    own_output: Option<Instant>,
}

/// Whether one pane is busy. At the shell's prompt, or with a program that
/// reports its own progress (trusted instead), it is not. A batch command
/// is until it ends. An interactive program is once output of its own has
/// kept coming for SUSTAINED_OUTPUT, and stays so until it has been quiet
/// for INTERACTIVE_QUIET_TIMEOUT. Output is judged by when it arrived.
fn eval_pane_activity(
    now: Instant,
    s: &PaneSignals,
    own_output: Option<Instant>,
) -> PaneActivityEval {
    let idle = PaneActivityEval {
        busy: false,
        watch: false,
        own_output: None,
    };
    if !s.running || s.progress_managed {
        return idle;
    }
    if s.canonical {
        return PaneActivityEval { busy: true, ..idle };
    }
    let quiet = |t: Instant| now.saturating_duration_since(t) >= INTERACTIVE_QUIET_TIMEOUT;
    let mut own_output = own_output.filter(|t| !quiet(*t));
    match own_output {
        // Working: more output of its own keeps it so.
        Some(seen) => {
            if let Some(last) = s.output.last
                && last > seen
                && is_own(last, s.stimulus)
            {
                own_output = Some(last);
            }
        }
        None => own_output = sustained(s.output, s.stimulus).filter(|t| !quiet(*t)),
    }
    let busy = own_output.is_some();
    PaneActivityEval {
        busy,
        watch: !busy
            && s.output.last.is_some_and(|t| {
                now.saturating_duration_since(t) < SUSTAINED_OUTPUT + INPUT_ECHO_GRACE
            }),
        own_output,
    }
}

/// Output that arrived at t is the program's own unless it came within
/// INPUT_ECHO_GRACE after the last stimulus.
fn is_own(t: Instant, stimulus: Option<Instant>) -> bool {
    stimulus.is_none_or(|i| t < i || t.saturating_duration_since(i) >= INPUT_ECHO_GRACE)
}

/// When the latest output of the program's own came, if the streak of
/// output it ends has been the program's own for SUSTAINED_OUTPUT since
/// the grace after the last stimulus. Output before that stimulus is not
/// counted: it may have answered earlier input, of which only the last is
/// known.
fn sustained(output: OutputActivity, stimulus: Option<Instant>) -> Option<Instant> {
    let (Some(start), Some(last)) = (output.streak_start, output.last) else {
        return None;
    };
    let from = stimulus.map_or(start, |i| (i + INPUT_ECHO_GRACE).max(start));
    (last >= from && last - from >= SUSTAINED_OUTPUT).then_some(last)
}

impl Indicator {
    fn name(self) -> String {
        match self {
            Indicator::None => "none".into(),
            Indicator::Spinner => "spinner".into(),
            Indicator::Determinate(pct) => format!("progress:{pct}"),
            Indicator::Dot(Dot::Unread) => "unread".into(),
            Indicator::Dot(Dot::Failed) => "failed".into(),
            Indicator::Dot(Dot::ProgressError) => "error".into(),
            Indicator::Dot(Dot::Paused) => "paused".into(),
        }
    }
}

fn desired_indicator(progress: Progress, busy: bool, unread: bool, failed: bool) -> Indicator {
    match progress {
        Progress::Indeterminate => Indicator::Spinner,
        Progress::Set(pct) => Indicator::Determinate(pct),
        Progress::Error(_) => Indicator::Dot(Dot::ProgressError),
        Progress::Pause(_) => Indicator::Dot(Dot::Paused),
        Progress::Hidden => {
            if busy {
                Indicator::Spinner
            } else if failed {
                Indicator::Dot(Dot::Failed)
            } else if unread {
                Indicator::Dot(Dot::Unread)
            } else {
                Indicator::None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indicator_precedence_prefers_explicit_progress_then_busy_then_failed_then_unread() {
        assert_eq!(
            desired_indicator(Progress::Set(42), true, true, true),
            Indicator::Determinate(42)
        );
        assert_eq!(
            desired_indicator(Progress::Indeterminate, false, false, false),
            Indicator::Spinner
        );
        assert_eq!(
            desired_indicator(Progress::Error(80), true, false, false),
            Indicator::Dot(Dot::ProgressError)
        );
        assert_eq!(
            desired_indicator(Progress::Hidden, true, true, true),
            Indicator::Spinner
        );
        assert_eq!(
            desired_indicator(Progress::Hidden, false, true, true),
            Indicator::Dot(Dot::Failed)
        );
        assert_eq!(
            desired_indicator(Progress::Hidden, false, true, false),
            Indicator::Dot(Dot::Unread)
        );
        assert_eq!(
            desired_indicator(Progress::Hidden, false, false, false),
            Indicator::None
        );
    }

    #[test]
    fn dot_is_centered_within_indicator_bounds() {
        let rect = centered_dot_rect(
            NSRect::new(
                NSPoint::new(0.0, 0.0),
                NSSize::new(INDICATOR_SIZE, INDICATOR_SIZE),
            ),
            DOT_DIAMETER,
        );
        assert_eq!(rect.origin.x, 5.0);
        assert_eq!(rect.origin.y, 5.0);
        assert_eq!(rect.size.width, DOT_DIAMETER);
        assert_eq!(rect.size.height, DOT_DIAMETER);

        let tall = centered_dot_rect(
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(20.0, 24.0)),
            DOT_DIAMETER,
        );
        assert_eq!(tall.origin.x, 7.0);
        assert_eq!(tall.origin.y, 9.0);
    }

    fn ms(t0: Instant, ms: u64) -> Instant {
        t0 + Duration::from_millis(ms)
    }

    /// An interactive program, its output from..to (in ms after t0), and
    /// input at the given time.
    fn interactive(t0: Instant, output: Option<(u64, u64)>, input: Option<u64>) -> PaneSignals {
        PaneSignals {
            running: true,
            canonical: false,
            progress_managed: false,
            output: OutputActivity {
                streak_start: output.map(|(from, _)| ms(t0, from)),
                last: output.map(|(_, to)| ms(t0, to)),
            },
            stimulus: input.map(|at| ms(t0, at)),
        }
    }

    #[test]
    fn the_echo_of_input_is_judged_by_when_it_arrived() {
        let t0 = Instant::now();
        // Keys at 0 and 100 ms, their echo right after; looked at much
        // later, the echo is still the echo.
        let echo = interactive(t0, Some((5, 105)), Some(100));
        let eval = eval_pane_activity(ms(t0, 750), &echo, None);
        assert!(!eval.busy);
        assert_eq!(eval.own_output, None);
    }

    #[test]
    fn an_interactive_program_works_while_its_own_output_streams() {
        let t0 = Instant::now();
        // Enter at 0; the answer streams from 50 ms on.
        let starting = interactive(t0, Some((50, 900)), Some(0));
        assert!(
            !eval_pane_activity(ms(t0, 900), &starting, None).busy,
            "not yet a second of its own"
        );
        let streaming = interactive(t0, Some((50, 1600)), Some(0));
        let eval = eval_pane_activity(ms(t0, 1600), &streaming, None);
        assert!(eval.busy);
        assert_eq!(eval.own_output, Some(ms(t0, 1600)));
        // A pause to think, and a new streak: still working throughout.
        let pause = interactive(t0, Some((50, 1600)), Some(0));
        let eval = eval_pane_activity(ms(t0, 4000), &pause, eval.own_output);
        assert!(eval.busy);
        let resumed = interactive(t0, Some((4200, 4300)), Some(0));
        let eval = eval_pane_activity(ms(t0, 4300), &resumed, eval.own_output);
        assert!(eval.busy);
        assert_eq!(eval.own_output, Some(ms(t0, 4300)));
        // Typing while it works: the echo does not count, its output after does.
        let typed = interactive(t0, Some((4200, 4350)), Some(4340));
        let eval = eval_pane_activity(ms(t0, 4400), &typed, eval.own_output);
        assert!(eval.busy);
        assert_eq!(eval.own_output, Some(ms(t0, 4300)));
        // Quiet for three seconds: done.
        let done = eval_pane_activity(ms(t0, 7400), &typed, eval.own_output);
        assert!(!done.busy);
        assert_eq!(done.own_output, None);
    }

    #[test]
    fn redraws_now_and_then_and_answers_to_input_are_not_work() {
        let t0 = Instant::now();
        // A redraw every 1.2 s, each a streak of its own of a few ms.
        let mut own = None;
        for n in 1..8u64 {
            let at = n * 1200;
            let redraw = interactive(t0, Some((at, at + 3)), None);
            let eval = eval_pane_activity(ms(t0, at + 100), &redraw, own);
            assert!(!eval.busy, "redraw {n}");
            own = eval.own_output;
        }
        // Mouse reports every 50 ms for two seconds, each answered at once:
        // one long streak, but every bit of it right after input.
        let answers = interactive(t0, Some((0, 2005)), Some(2000));
        assert!(!eval_pane_activity(ms(t0, 2100), &answers, None).busy);
        // A redraw for a new size, right after it.
        let resized = interactive(t0, Some((30, 60)), Some(0));
        assert!(!eval_pane_activity(ms(t0, 700), &resized, None).busy);
    }

    #[test]
    fn batch_commands_stay_busy_and_explicit_progress_overrides_guessing() {
        let t0 = Instant::now();
        let batch = PaneSignals {
            canonical: true,
            ..interactive(t0, None, None)
        };
        assert!(eval_pane_activity(t0, &batch, None).busy);
        let managed = PaneSignals {
            progress_managed: true,
            ..interactive(t0, Some((0, 5000)), None)
        };
        assert!(!eval_pane_activity(ms(t0, 5000), &managed, None).busy);
        let at_prompt = PaneSignals {
            running: false,
            ..interactive(t0, Some((0, 5000)), None)
        };
        let eval = eval_pane_activity(ms(t0, 5000), &at_prompt, Some(ms(t0, 4000)));
        assert!(!eval.busy && eval.own_output.is_none());
    }
}
