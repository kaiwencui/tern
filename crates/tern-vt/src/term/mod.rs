//! The terminal: screens, history, modes and the rest of its state, and the
//! meaning of every character and sequence.
//!
//! Each sequence is given its meaning in exactly one place: `control`,
//! `esc_dispatch` (escape sequences), `csi.rs` (control sequences), `sgr.rs`
//! and `osc.rs`.

mod csi;
mod edit;
mod osc;
mod print;
mod screens;
mod sgr;

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use crate::cell::Pen;
use crate::decode::{Csi, Osc, Sink};
use crate::grid::Grid;
use crate::history::History;
use crate::line::LineRef;
use crate::select::Selection;
use crate::{CursorLook, Report, SLOT_COUNT, Setup, SyncEdge};

/// How long a synchronized update may last.
const SYNC_LIMIT: Duration = Duration::from_millis(150);
/// The kitty stacks hold at most this many entries.
pub(crate) const STACK_LIMIT: usize = 4096;
/// The title stack holds at most this many titles, as xterm's does.
pub(crate) const TITLE_STACK_LIMIT: usize = 10;
/// Titles are cut to at most this many bytes (on a character boundary).
pub(crate) const TITLE_LIMIT: usize = 4096;

/// A character set designation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Charset {
    #[default]
    Ascii,
    DecGraphics,
}

/// The cursor: position, template, designations, pending-wrap flag.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Cursor {
    pub(crate) y: usize,
    pub(crate) x: usize,
    pub(crate) pending: bool,
    pub(crate) pen: Pen,
    pub(crate) charsets: [Charset; 4],
}

impl Cursor {
    /// After writing cells up to column `end` (exclusive): the cursor moves
    /// there, or stays in the last column with the pending-wrap flag
    /// set.
    pub(crate) fn advance(&mut self, end: usize, cols: usize) {
        if end >= cols {
            self.x = cols - 1;
            self.pending = true;
        } else {
            self.x = end;
        }
    }
}

/// One of the two screens, with what each screen has of its own.
pub(crate) struct Screen {
    pub(crate) grid: Grid,
    pub(crate) cursor: Cursor,
    pub(crate) saved: Cursor,
    pub(crate) kitty: VecDeque<u8>,
}

impl Screen {
    fn new(cols: usize, rows: usize) -> Screen {
        Screen {
            grid: Grid::new(cols, rows),
            cursor: Cursor::default(),
            saved: Cursor::default(),
            kitty: VecDeque::new(),
        }
    }
}

/// The modes that are stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ModeFlags {
    pub(crate) app_cursor: bool,
    pub(crate) origin: bool,
    pub(crate) autowrap: bool,
    pub(crate) show_cursor: bool,
    pub(crate) mouse: tern_types::MouseTracking,
    pub(crate) focus: bool,
    pub(crate) mouse_encoding: tern_types::MouseEncoding,
    pub(crate) alt_scroll: bool,
    pub(crate) bell_urgent: bool,
    pub(crate) bracketed_paste: bool,
    pub(crate) scheme_reports: bool,
    pub(crate) insert: bool,
    pub(crate) newline: bool,
    pub(crate) app_keypad: bool,
}

impl Default for ModeFlags {
    fn default() -> ModeFlags {
        ModeFlags {
            app_cursor: false,
            origin: false,
            autowrap: true,
            show_cursor: true,
            mouse: tern_types::MouseTracking::Off,
            focus: false,
            mouse_encoding: tern_types::MouseEncoding::Default,
            alt_scroll: true,
            bell_urgent: true,
            bracketed_paste: false,
            scheme_reports: false,
            insert: false,
            newline: false,
            app_keypad: false,
        }
    }
}

/// Synchronized-update state.
#[derive(Default)]
pub(crate) struct SyncState {
    pub(crate) active: bool,
    pub(crate) deadline: Option<Instant>,
    /// A sequence setting mode 2026 came during the current call.
    seen_set: bool,
    /// Output ended an update since the consumer last asked.
    pub(crate) ended: bool,
    /// Where watch mode should stop.
    edge: Option<SyncEdge>,
    watch: bool,
    /// Inside a local message: the update machinery is bypassed.
    local: bool,
}

/// Which view rows changed, kept by screen line.
pub(crate) struct Damage {
    lines: Vec<bool>,
    all: bool,
}

impl Damage {
    pub(crate) fn new(rows: usize) -> Damage {
        Damage {
            lines: vec![false; rows],
            all: true,
        }
    }
}

pub(crate) struct Term {
    pub(crate) cols: usize,
    pub(crate) rows: usize,
    pub(crate) primary: Screen,
    pub(crate) alternate: Screen,
    pub(crate) on_alt: bool,
    pub(crate) history: History,
    pub(crate) top: usize,
    pub(crate) bottom: usize,
    pub(crate) modes: ModeFlags,
    pub(crate) tabs: Vec<bool>,
    /// The set invoked into GL: 0 (G0) or 1 (G1).
    pub(crate) gl: usize,
    pub(crate) colors: Box<[Option<tern_types::Rgb>; SLOT_COUNT]>,
    pub(crate) default_look: CursorLook,
    pub(crate) program_look: Option<CursorLook>,
    /// Whether mode 12 changes the blinking (`Setup::blink_mode`).
    pub(crate) blink_mode: bool,
    pub(crate) title: Option<String>,
    pub(crate) titles: VecDeque<Option<String>>,
    pub(crate) cwd: Option<String>,
    pub(crate) selection: Option<Selection>,
    pub(crate) sync: SyncState,
    pub(crate) redraw: bool,
    pub(crate) reports: Vec<Report>,
    /// Where in `reports` the title change waiting to be collected is: a
    /// newer one takes its place, so changes between collections queue one.
    pub(crate) title_report: Option<usize>,
    pub(crate) damage: Damage,
    /// The primary screen's view offset (the alternate screen's is 0).
    pub(crate) scrolled: usize,
    pub(crate) kitty_flags: u8,
    /// REP's "last printed character".
    pub(crate) rep: Option<char>,
}

impl Term {
    pub(crate) fn new(setup: &Setup, cols: usize, rows: usize) -> Term {
        let cols = cols.max(2);
        let rows = rows.max(1);
        Term {
            cols,
            rows,
            primary: Screen::new(cols, rows),
            alternate: Screen::new(cols, rows),
            on_alt: false,
            history: History::new(setup.history_limit, setup.flood_rows, setup.page_size),
            top: 0,
            bottom: rows - 1,
            modes: ModeFlags::default(),
            tabs: default_tabs(cols),
            gl: 0,
            colors: Box::new([None; SLOT_COUNT]),
            default_look: setup.default_look,
            program_look: None,
            blink_mode: setup.blink_mode,
            title: None,
            titles: VecDeque::new(),
            cwd: None,
            selection: None,
            sync: SyncState::default(),
            redraw: false,
            reports: Vec::new(),
            title_report: None,
            damage: Damage::new(rows),
            scrolled: 0,
            kitty_flags: 0,
            rep: None,
        }
    }

    pub(crate) fn screen(&self) -> &Screen {
        if self.on_alt {
            &self.alternate
        } else {
            &self.primary
        }
    }

    pub(crate) fn screen_mut(&mut self) -> &mut Screen {
        if self.on_alt {
            &mut self.alternate
        } else {
            &mut self.primary
        }
    }

    pub(crate) fn cursor(&self) -> &Cursor {
        &self.screen().cursor
    }

    pub(crate) fn cursor_mut(&mut self) -> &mut Cursor {
        &mut self.screen_mut().cursor
    }

    /// How far the view is scrolled back.
    pub(crate) fn view_offset(&self) -> usize {
        if self.on_alt { 0 } else { self.scrolled }
    }

    /// Lines of history of the screen shown.
    pub(crate) fn history_len(&self) -> usize {
        if self.on_alt { 0 } else { self.history.len() }
    }

    /// Line `y` (0 at the top of the screen, negative in the history);
    /// `None` outside the existing lines.
    pub(crate) fn line(&self, y: i32) -> Option<LineRef<'_>> {
        if y >= 0 {
            let y = y as usize;
            (y < self.rows).then(|| self.screen().grid.line(y))
        } else {
            let back = y.unsigned_abs() as usize;
            let h = self.history_len();
            (back <= h).then(|| self.history.line(h - back, &self.primary.grid.slots))
        }
    }

    /// The oldest existing line's number.
    pub(crate) fn oldest_line(&self) -> i32 {
        -(self.history_len() as i32)
    }

    pub(crate) fn last_line(&self) -> i32 {
        self.rows as i32 - 1
    }

    /// Compacts up to `max` waiting history lines; once none wait, the
    /// storage only a flood needed goes back to the system.
    pub(crate) fn compact(&mut self, max: usize) -> bool {
        let (slots, order) = self.primary.grid.slots_and_order();
        let more = self.history.compact(max, slots);
        if !more && slots.mostly_free() {
            slots.repack(order.iter_mut().chain(self.history.hot_slots_mut()));
        }
        more
    }

    pub(crate) fn touch(&mut self, y: usize) {
        if let Some(d) = self.damage.lines.get_mut(y) {
            *d = true;
        }
    }

    pub(crate) fn touch_all(&mut self) {
        self.damage.all = true;
    }

    /// Sets the flag of every view row that changed and forgets the changes.
    pub(crate) fn collect_damage(&mut self, flags: &mut [bool]) {
        let all = self.damage.all || self.modes.insert;
        let offset = self.view_offset();
        for (y, d) in self.damage.lines.iter_mut().enumerate() {
            let row = y + offset;
            if (all || *d)
                && let Some(f) = flags.get_mut(row)
            {
                *f = true;
            }
            *d = false;
        }
        if all {
            for f in flags.iter_mut().take(self.rows.min(offset)) {
                *f = true;
            }
        }
        self.damage.all = false;
    }

    pub(crate) fn report(&mut self, report: Report) {
        self.reports.push(report);
    }

    /// Reports the title in effect, replacing a title change not yet
    /// collected.
    pub(crate) fn report_title(&mut self) {
        let report = Report::TitleChanged(self.title.clone());
        match self.title_report {
            Some(i) if i < self.reports.len() => self.reports[i] = report,
            _ => {
                self.title_report = Some(self.reports.len());
                self.reports.push(report);
            }
        }
    }

    pub(crate) fn reply(&mut self, bytes: impl Into<Vec<u8>>) {
        self.reports.push(Report::Reply(bytes.into()));
    }

    pub(crate) fn cursor_look(&self) -> CursorLook {
        self.program_look.unwrap_or(self.default_look)
    }

    // ---- Interpretation calls and synchronized updates

    /// Starts an interpretation call; `watch` for watch mode.
    pub(crate) fn begin_call(&mut self, watch: bool) {
        self.sync.watch = watch;
        self.sync.seen_set = false;
        self.sync.edge = None;
    }

    /// Ends an interpretation call: works out the deadline and gives back
    /// where watch mode stopped.
    pub(crate) fn end_call(&mut self) -> Option<SyncEdge> {
        let s = &mut self.sync;
        if !s.active {
            s.deadline = None;
        } else if s.seen_set || s.deadline.is_none() {
            s.deadline = Some(Instant::now() + SYNC_LIMIT);
        }
        s.watch = false;
        s.edge.take()
    }

    /// Runs `f` as a local message: REP's character is kept
    /// aside and the update machinery is bypassed.
    pub(crate) fn as_local(&mut self, f: impl FnOnce(&mut Term)) {
        let rep = self.rep.take();
        self.sync.local = true;
        f(self);
        self.sync.local = false;
        self.rep = rep;
    }

    pub(crate) fn set_sync(&mut self, on: bool) {
        let s = &mut self.sync;
        if on {
            if !s.local {
                s.seen_set = true;
            }
            if !s.active {
                s.active = true;
                if s.watch && !s.local {
                    s.edge = Some(SyncEdge::Opened);
                }
            }
        } else if s.active {
            s.active = false;
            if !s.local {
                s.ended = true;
                if s.watch {
                    s.edge = Some(SyncEdge::Closed);
                }
            }
        }
    }

    pub(crate) fn expire_sync(&mut self) {
        self.sync.active = false;
        self.sync.deadline = None;
    }

    // ---- C0 controls and escape sequences

    fn esc_dispatch(&mut self, inter: &[u8], fin: u8) {
        match (inter, fin) {
            (&[], b'D') => self.line_feed(),
            (&[], b'E') => {
                self.line_feed();
                self.carriage_return();
            }
            (&[], b'H') => {
                let x = self.cursor().x;
                self.tabs[x] = true;
            }
            (&[], b'M') => self.reverse_index(),
            (&[], b'Z') => self.primary_attributes(),
            (&[], b'c') => self.full_reset(),
            (&[], b'7') => self.save_cursor(),
            (&[], b'8') => self.restore_cursor(),
            (&[], b'=') => self.modes.app_keypad = true,
            (&[], b'>') => self.modes.app_keypad = false,
            (&[b'#'], b'8') => self.alignment_pattern(),
            (&[g @ (b'(' | b')' | b'*' | b'+')], b'B' | b'0') => {
                let set = if fin == b'0' {
                    Charset::DecGraphics
                } else {
                    Charset::Ascii
                };
                self.cursor_mut().charsets[(g - b'(') as usize] = set;
            }
            _ => {}
        }
    }
}

impl Sink for Term {
    fn print_ascii(&mut self, run: &[u8]) {
        self.print_run(run);
    }

    fn print_ascii_lines(&mut self, bytes: &[u8], first_len: usize) -> usize {
        self.print_ascii_lines(bytes, first_len)
    }

    fn print_chars(&mut self, chars: &[char]) {
        self.print_chars(chars);
    }

    fn newlines(&mut self, count: usize) {
        self.newlines(count);
    }

    fn control(&mut self, byte: u8) {
        match byte {
            0x07 => self.report(Report::BellRung),
            0x08 => {
                let c = self.cursor_mut();
                if c.x > 0 {
                    c.x -= 1;
                    c.pending = false;
                }
            }
            0x09 => self.tab(),
            0x0a..=0x0c => self.line_feed(),
            0x0d => self.carriage_return(),
            0x0e => self.gl = 1,
            0x0f => self.gl = 0,
            _ => {}
        }
    }

    fn escape(&mut self, intermediates: &[u8], fin: u8) {
        self.esc_dispatch(intermediates, fin);
    }

    fn csi(&mut self, csi: &Csi<'_>) {
        self.csi_dispatch(csi);
    }

    fn osc(&mut self, osc: &Osc<'_>, bell: bool) {
        self.osc_dispatch(osc, bell);
    }

    fn stop_here(&self) -> bool {
        self.sync.edge.is_some()
    }
}

pub(crate) fn default_tabs(cols: usize) -> Vec<bool> {
    (0..cols).map(|x| x % 8 == 0).collect()
}
