//! Tern's terminal engine.
//!
//! Inside: `decode` turns bytes into characters and sequences, `term` gives
//! them their meaning, `grid` and `history` store the lines, `codec` is the
//! compacted line format, `select`, `search` and `resize` act on the text.

#![warn(rust_2018_idioms)]

#[cfg(test)]
mod behaviour;
mod cell;
mod codec;
mod decode;
mod extras;
mod grid;
mod history;
mod line;
mod pages;
mod report;
mod resize;
mod rows;
mod search;
mod select;
mod term;
mod width;

use std::time::Instant;

pub use tern_types::{CursorShape, Modes, MouseEncoding, MouseTracking, Rgb};

use crate::cell::{Cell, LINK, paint_of};
use crate::decode::Decoder;
use crate::line::{LineRef, Walk};
use crate::term::Term;

/// Number of color slots: 256 palette entries, then the three below.
pub const SLOT_COUNT: usize = 259;
/// The default foreground's slot (OSC 10).
pub const SLOT_FOREGROUND: usize = 256;
/// The default background's slot (OSC 11).
pub const SLOT_BACKGROUND: usize = 257;
/// The cursor color's slot (OSC 12).
pub const SLOT_CURSOR: usize = 258;

/// Length in bytes of the shortest sequence that begins a synchronized
/// update (`ESC [ ? 2 0 2 6 h`).
pub const SYNC_OPEN_MIN_LEN: usize = 8;

/// The default size in bytes of one page of compacted scrollback.
pub const DEFAULT_PAGE_SIZE: usize = 64 * 1024;

/// How an engine is set up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Setup {
    /// Lines of history kept for the primary screen; 0 keeps none.
    pub history_limit: usize,
    /// The cursor shown until a program chooses another.
    pub default_look: CursorLook,
    /// Whether DEC private mode 12 (the AT&T blinking cursor) starts and
    /// stops the cursor's blinking. When it does not, the mode changes
    /// nothing and DECRQM reports the blinking in effect: terminfo's cnorm
    /// and cvvis reset and set it, so a program that merely shows its cursor
    /// again would otherwise override the configured blinking, which only
    /// the configuration and DECSCUSR decide.
    pub blink_mode: bool,
    /// Test knob: at most this many of the newest history lines are kept
    /// uncompacted while output pours in. `usize::MAX` lets the engine
    /// choose. Fixed at creation; must not change anything observable.
    pub flood_rows: usize,
    /// Test knob: the size in bytes of a page of compacted history. Fixed at
    /// creation; must not change anything observable.
    pub page_size: usize,
}

impl Setup {
    /// What Tern uses: a 10,000-line history, a steady block cursor that
    /// mode 12 leaves alone, and the storage knobs left to the engine.
    pub const STANDARD: Setup = Setup {
        page_size: DEFAULT_PAGE_SIZE,
        flood_rows: usize::MAX,
        default_look: CursorLook {
            form: CursorShape::Block,
            blinks: false,
        },
        blink_mode: false,
        history_limit: 10_000,
    };
}

impl Default for Setup {
    fn default() -> Setup {
        Setup::STANDARD
    }
}

/// A cursor's shape and whether it blinks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CursorLook {
    pub form: CursorShape,
    pub blinks: bool,
}

/// Why [Emulator::consume_to_sync_edge] stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncEdge {
    /// It interpreted everything it was given.
    Exhausted,
    /// Right after the sequence that began a synchronized update, none having
    /// been under way.
    Opened,
    /// Right after the sequence that ended the synchronized update under way.
    Closed,
}

/// The modes the core and the app need.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ModeSet {
    /// The modes that change how input is encoded, as Tern's other crates
    /// read them.
    pub inputs: Modes,
    /// DECTCEM (mode 25).
    pub show_cursor: bool,
    /// DECOM (mode 6).
    pub origin: bool,
    /// IRM (ANSI mode 4).
    pub insert: bool,
    /// DECAWM (mode 7).
    pub autowrap: bool,
    /// Mode 1042.
    pub bell_urgent: bool,
}

/// A color as a cell stores it; the app resolves it with its theme and the
/// overrides of [Emulator::color_override].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Paint {
    /// The default foreground (for a foreground) or background (for a
    /// background).
    Default,
    /// Palette entry 0-255 (SGR 30-37, 90-97, 38;5;n and the rest).
    Palette(u8),
    /// A direct color, 0x00RRGGBB.
    Rgb(Rgb),
}

/// The underline style of a cell.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UnderlineStyle {
    #[default]
    NoLine,
    Single,
    Double,
    Curly,
    Dotted,
    Dashed,
}

/// The part a cell plays in wide-character layout.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Role {
    #[default]
    Ordinary,
    /// The left half of a wide character; holds the character.
    WideHead,
    /// The right half of a wide character; drawn as a blank.
    WideTail,
    /// The padding cell left at a line's end where a wide character did not
    /// fit; drawn as a blank.
    Padding,
}

/// A position in the engine's line numbering: line 0 is the top of the
/// screen, negative lines are history.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GridPos {
    /// Line, 0 at the top of the screen, negative in the history.
    pub y: i32,
    /// Column.
    pub x: usize,
}

/// An inclusive range of cells: a selection's span, or a search hit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub from: GridPos,
    pub to: GridPos,
    /// A rectangle (block selection) rather than a run of text.
    pub rect: bool,
}

impl Span {
    /// Whether the cell at line `y`, column `x` is in the span.
    pub fn covers(&self, y: i32, x: usize) -> bool {
        if self.rect {
            (self.from.y..=self.to.y).contains(&y) && (self.from.x..=self.to.x).contains(&x)
        } else {
            let at = GridPos { y, x };
            self.from <= at && at <= self.to
        }
    }
}

/// Which half of a cell the pointer is over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Half {
    LeftHalf,
    RightHalf,
}

/// A cell of the view, as the app's pointer gives it. `y` may lie outside
/// the view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ViewPoint {
    /// View row, 0 at the top of the view; may be negative or past the bottom.
    pub y: i32,
    /// Column.
    pub x: usize,
    pub half: Half,
}

/// The four kinds of selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectMode {
    Characters,
    Rectangle,
    Words,
    WholeLines,
}

/// A move of the view. Positive counts go back into the
/// history.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewStep {
    ByLines(i32),
    ByPages(i32),
    Oldest,
    Newest,
}

/// Where the cursor is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CursorPlace {
    /// Screen line, 0 at the top (not a view row).
    pub y: usize,
    /// Column.
    pub x: usize,
    /// The cell under the cursor is the right half of a wide character.
    pub on_wide_tail: bool,
}

/// OSC 9;4 progress states.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProgressState {
    Cleared,
    Normal(u8),
    Failed(u8),
    Busy,
    Paused(u8),
}

/// Something the engine tells its consumer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Report {
    /// Bytes to send to the program.
    Reply(Vec<u8>),
    /// A color the consumer must look up and answer.
    ColorQuery(ColorQuery),
    /// The text area's size in pixels, which only the consumer knows.
    PixelSizeQuery(PixelSizeQuery),
    /// The title, or None for the default.
    TitleChanged(Option<String>),
    BellRung,
    ClipboardWrite(String),
    ClipboardRead(ClipboardRead),
    Notification {
        title: Option<String>,
        body: String,
    },
    ProgressChanged(ProgressState),
    /// OSC 133;C.
    CommandStarted,
    /// OSC 133;D, with the exit status if one was given.
    CommandFinished(Option<i32>),
}

/// A query for a color slot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColorQuery {
    slot: usize,
    form: report::QueryForm,
}

impl ColorQuery {
    /// The slot asked about (0..SLOT_COUNT).
    pub fn slot(&self) -> usize {
        self.slot
    }

    /// The reply, given the slot's color as the consumer resolves it.
    pub fn answer(&self, color: Rgb) -> Vec<u8> {
        self.reply(color)
    }
}

/// `CSI 14 t`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PixelSizeQuery {
    _private: (),
}

impl PixelSizeQuery {
    /// The reply for a text area of `width_cells` x `height_cells` cells of
    /// the given size in pixels.
    pub fn answer(
        &self,
        width_cells: u16,
        height_cells: u16,
        cell_px_wide: u16,
        cell_px_high: u16,
    ) -> Vec<u8> {
        PixelSizeQuery::reply(width_cells, height_cells, cell_px_wide, cell_px_high)
    }
}

/// An OSC 52 read request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipboardRead {
    target: u8,
    bell: bool,
}

impl ClipboardRead {
    /// The reply carrying `text`.
    pub fn answer(&self, text: &str) -> Vec<u8> {
        self.reply(text)
    }
}

/// Scrollback statistics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScrollbackFigures {
    /// History lines.
    pub total: usize,
    pub compacted: usize,
    pub compacted_bytes: usize,
}

/// One row of the view, borrowed.
#[derive(Clone, Copy)]
pub struct RowPeek<'a> {
    line: LineRef<'a>,
    line_no: i32,
    width: usize,
}

impl<'a> RowPeek<'a> {
    /// The line this row shows (line 0 at the top of the screen, negative in
    /// the history), the number selection spans and search hits use.
    pub fn line_no(&self) -> i32 {
        self.line_no
    }

    /// The row's cells from column 0; exactly `width()` of them. Must not
    /// allocate, also for compacted history lines.
    pub fn walk(&self) -> CellWalk<'a> {
        CellWalk {
            inner: self.line.walk(self.width),
        }
    }
}

/// The cells of a [RowPeek].
pub struct CellWalk<'a> {
    inner: Walk<'a>,
}

impl<'a> Iterator for CellWalk<'a> {
    type Item = CellPeek<'a>;

    #[inline]
    fn next(&mut self) -> Option<CellPeek<'a>> {
        self.inner.next().map(|(cell, zw)| CellPeek { cell, zw })
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}

impl ExactSizeIterator for CellWalk<'_> {}

/// One cell, borrowed.
#[derive(Clone, Copy)]
pub struct CellPeek<'a> {
    cell: Cell,
    zw: &'a str,
}

impl<'a> CellPeek<'a> {
    /// The character as stored: a space for blanks and right halves, and a
    /// tab where HT stored one.
    pub fn ch(&self) -> char {
        self.cell.ch()
    }

    /// The foreground color.
    pub fn ink(&self) -> Paint {
        paint_of(self.cell.fg_color()).unwrap_or(Paint::Default)
    }

    /// The background color.
    pub fn paper(&self) -> Paint {
        paint_of(self.cell.bg_color()).unwrap_or(Paint::Default)
    }

    pub fn is_bold(&self) -> bool {
        self.cell.has(cell::BOLD)
    }

    pub fn is_dim(&self) -> bool {
        self.cell.has(cell::DIM)
    }

    pub fn is_italic(&self) -> bool {
        self.cell.has(cell::ITALIC)
    }

    pub fn is_inverse(&self) -> bool {
        self.cell.has(cell::INVERSE)
    }

    pub fn is_hidden(&self) -> bool {
        self.cell.has(cell::HIDDEN)
    }

    pub fn is_struck(&self) -> bool {
        self.cell.has(cell::STRIKE)
    }

    pub fn underline_style(&self) -> UnderlineStyle {
        self.cell.underline()
    }

    pub fn role(&self) -> Role {
        self.cell.role()
    }

    /// Whether the cell has zero-width characters.
    pub fn has_combining(&self) -> bool {
        self.cell.has_zw()
    }

    /// The zero-width characters joined to the cell, in order.
    pub fn combining(&self) -> impl Iterator<Item = char> + 'a {
        self.zw.chars()
    }

    /// The underline color, if one was set (SGR 58).
    pub fn underline_paint(&self) -> Option<Paint> {
        paint_of(self.cell.ul_color())
    }

    /// Whether the cell carries an OSC 8 hyperlink.
    pub fn linked(&self) -> bool {
        self.cell.text & LINK != 0
    }
}

/// One terminal: screens, history, modes, selection, and the interpreter of
/// a program's output. `Send`; used behind the core's lock, one thread at a
/// time.
pub struct Emulator {
    term: Term,
    decoder: Decoder,
}

impl Emulator {
    /// An engine of `width` x `height` cells, raised to at least 2 x 1.
    pub fn new(setup: &Setup, width: usize, height: usize) -> Emulator {
        Emulator {
            term: Term::new(setup, width, height),
            decoder: Decoder::default(),
        }
    }

    /// Applies a new history limit, default cursor and treatment of mode
    /// 12. The test knobs keep their values from creation.
    pub fn reconfigure(&mut self, setup: &Setup) {
        let t = &mut self.term;
        t.report_title();
        t.history
            .set_limit(setup.history_limit, &mut t.primary.grid.slots);
        t.scrolled = t.scrolled.min(t.history.len());
        t.default_look = setup.default_look;
        t.blink_mode = setup.blink_mode;
        t.touch_all();
    }

    // ---- Program output

    /// Interprets all of `bytes`.
    pub fn consume(&mut self, bytes: &[u8]) {
        self.term.begin_call(false);
        self.decoder.feed(&mut self.term, bytes);
        self.term.end_call();
    }

    /// Interprets `bytes` up to and including the sequence that begins or
    /// ends a synchronized update, if one comes; returns how many bytes it
    /// took (at least one if `bytes` is not empty) and why it stopped.
    pub fn consume_to_sync_edge(&mut self, bytes: &[u8]) -> (usize, SyncEdge) {
        self.term.begin_call(true);
        let taken = self.decoder.feed(&mut self.term, bytes);
        let edge = self.term.end_call();
        (taken, edge.unwrap_or(SyncEdge::Exhausted))
    }

    /// Writes text as if printed, through a fresh interpreter.
    pub fn write_local(&mut self, bytes: &[u8]) {
        self.term.as_local(|t| {
            Decoder::default().feed(t, bytes);
        });
    }

    // ---- Synchronized updates

    pub fn in_sync_update(&self) -> bool {
        self.term.sync.active
    }

    /// When the update under way is to be ended for lasting too long.
    pub fn sync_expiry(&self) -> Option<Instant> {
        self.term.sync.deadline
    }

    /// Ends the update under way, if any, as its time limit does.
    pub fn expire_sync_update(&mut self) {
        self.term.expire_sync();
    }

    /// Whether output ended an update since this was last asked.
    pub fn take_sync_closed(&mut self) -> bool {
        std::mem::take(&mut self.term.sync.ended)
    }

    // ---- Reports

    /// Moves the reports made since the last call into `into` (which the
    /// caller passes empty), in order, reusing both vectors' capacity.
    pub fn drain_reports(&mut self, into: &mut Vec<Report>) {
        self.term.title_report = None;
        if into.is_empty() {
            std::mem::swap(&mut self.term.reports, into);
        } else {
            into.append(&mut self.term.reports);
        }
    }

    /// Whether anything asked for a redraw since this was last asked.
    pub fn take_redraw_request(&mut self) -> bool {
        std::mem::take(&mut self.term.redraw)
    }

    // ---- State

    pub fn mode_set(&self) -> ModeSet {
        let t = &self.term;
        let m = &t.modes;
        ModeSet {
            inputs: Modes {
                app_cursor: m.app_cursor,
                app_keypad: m.app_keypad,
                bracketed_paste: m.bracketed_paste,
                focus_events: m.focus,
                alt_screen: t.on_alt,
                alternate_scroll: m.alt_scroll,
                mouse: m.mouse,
                mouse_encoding: m.mouse_encoding,
                kitty_flags: t.kitty_flags,
                line_feed_new_line: m.newline,
            },
            show_cursor: m.show_cursor,
            origin: m.origin,
            insert: m.insert,
            autowrap: m.autowrap,
            bell_urgent: m.bell_urgent,
        }
    }

    /// The report to send when the theme's default background changes from
    /// `old` to `new`: the color-scheme report (`CSI ? 997 ; 1|2 n`), if the
    /// program asked for them (mode 2031) and the background in effect
    /// turns from dark to light or back. A background the program set (OSC
    /// 11) stays in effect whatever the theme, so no report is due then.
    pub fn theme_change_report(&self, old: Rgb, new: Rgb) -> Option<&'static [u8]> {
        if !self.term.modes.scheme_reports || self.color_override(SLOT_BACKGROUND).is_some() {
            return None;
        }
        let (before, after) = (report::scheme_report(old), report::scheme_report(new));
        (before != after).then_some(after)
    }

    /// Columns.
    pub fn width(&self) -> usize {
        self.term.cols
    }

    /// Rows.
    pub fn height(&self) -> usize {
        self.term.rows
    }

    /// Lines of history of the screen shown (0 on the alternate screen).
    pub fn history_len(&self) -> usize {
        self.term.history_len()
    }

    /// How far the view is scrolled back.
    pub fn view_offset(&self) -> usize {
        self.term.view_offset()
    }

    /// The color a program set for a slot; None where the theme applies.
    pub fn color_override(&self, slot: usize) -> Option<Rgb> {
        self.term.colors.get(slot).copied().flatten()
    }

    /// The cursor style in effect.
    pub fn cursor_look(&self) -> CursorLook {
        self.term.cursor_look()
    }

    pub fn cursor_place(&self) -> CursorPlace {
        let c = self.term.cursor();
        let on_wide_tail = match self.term.screen().grid.line(c.y) {
            LineRef::Cells { cells, .. } => cells.get(c.x).is_some_and(|cell| cell.is_tail()),
            LineRef::Packed { .. } => false,
        };
        CursorPlace {
            y: c.y,
            x: c.x,
            on_wide_tail,
        }
    }

    /// Sets `flags[r]` for each view row `r` changed since the last call, leaves
    /// the other flags alone, and forgets the changes. `flags` normally has
    /// one flag per view row; extra flags are left alone, missing ones
    /// ignored.
    pub fn collect_damage(&mut self, flags: &mut [bool]) {
        self.term.collect_damage(flags);
    }

    /// The line view row `index` shows.
    fn view_line(&self, index: usize) -> (LineRef<'_>, i32) {
        let line_no = index as i32 - self.term.view_offset() as i32;
        (
            self.term.line(line_no).expect("view row in bounds"),
            line_no,
        )
    }

    /// View row `index` (0 at the top of the view; must be below `height()`).
    pub fn view_row(&self, index: usize) -> RowPeek<'_> {
        let (line, line_no) = self.view_line(index);
        RowPeek {
            line,
            line_no,
            width: self.term.cols,
        }
    }

    /// The view as text.
    pub fn view_text(&self) -> String {
        let mut out = String::new();
        for r in 0..self.term.rows {
            let start = out.len();
            for c in self.view_row(r).walk() {
                if c.cell.is_filler() {
                    continue;
                }
                out.push(if c.ch() == '\t' { ' ' } else { c.ch() });
                out.push_str(c.zw);
            }
            let end = start + out[start..].trim_end_matches(' ').len();
            out.truncate(end);
            out.push('\n');
        }
        out
    }

    /// The URI of the hyperlink under a view cell; None outside the view.
    pub fn link_at(&self, y: usize, x: usize) -> Option<String> {
        if y >= self.term.rows || x >= self.term.cols {
            return None;
        }
        self.view_line(y).0.link_at(x).map(str::to_owned)
    }

    /// The working directory reported by OSC 7.
    pub fn reported_dir(&self) -> Option<&str> {
        self.term.cwd.as_deref()
    }

    // ---- Changes from the app's side

    /// Changes the size (raised to at least 2 x 1), reflowing.
    pub fn set_size(&mut self, width: usize, height: usize) {
        self.term.resize(width.max(2), height.max(1));
    }

    pub fn move_view(&mut self, step: ViewStep) {
        let t = &mut self.term;
        t.redraw = true;
        let h = t.history_len() as i64;
        let offset = t.view_offset() as i64;
        let target = match step {
            ViewStep::ByLines(n) => offset + (n as i64).clamp(-h, h),
            ViewStep::ByPages(n) => offset + (n as i64).saturating_mul(t.rows as i64).clamp(-h, h),
            ViewStep::Oldest => h,
            ViewStep::Newest => 0,
        };
        t.set_view_offset(target.clamp(0, h) as usize);
    }

    pub fn begin_selection(&mut self, at: ViewPoint, mode: SelectMode) {
        self.term.begin_selection(at, mode);
    }

    pub fn extend_selection(&mut self, to: ViewPoint) {
        self.term.extend_selection(to);
    }

    pub fn drop_selection(&mut self) {
        self.term.selection = None;
    }

    pub fn select_everything(&mut self) {
        self.term.select_everything();
    }

    /// Whether a non-empty selection exists.
    pub fn selection_present(&self) -> bool {
        self.term.selection.as_ref().is_some_and(|s| !s.is_empty())
    }

    /// The selected text; None for none or empty.
    pub fn selection_contents(&self) -> Option<String> {
        self.term.selection_text()
    }

    /// The selected cells.
    pub fn selection_span(&self) -> Option<Span> {
        self.term.selection_span()
    }

    /// Every match of `query`, in text order.
    pub fn find_all(&self, query: &str) -> Vec<Span> {
        self.term.find_all(query)
    }

    /// Brings a match into view and selects it.
    pub fn reveal(&mut self, hit: Span) {
        self.term.reveal(hit);
    }

    /// Scrolls to the previous or next prompt; whether it
    /// moved.
    pub fn jump_to_prompt(&mut self, forward: bool) -> bool {
        self.term.jump_to_prompt(forward)
    }

    /// Selects the last command's output; whether it did.
    pub fn select_previous_output(&mut self) -> bool {
        self.term.select_previous_output()
    }

    /// The report to send for a change of focus, if the program asked for
    /// them.
    pub fn focus_report(&mut self, focused: bool) -> Option<&'static [u8]> {
        if !self.term.modes.focus {
            return None;
        }
        Some(if focused { b"\x1b[I" } else { b"\x1b[O" })
    }

    /// Clears the screen and drops the history; false, doing
    /// nothing, on the alternate screen.
    pub fn wipe(&mut self) -> bool {
        let t = &mut self.term;
        if t.on_alt {
            return false;
        }
        t.erase_in_display(2);
        t.erase_in_display(3);
        t.place(0, 0);
        true
    }

    // ---- History compaction

    /// Whether history lines wait to be compacted.
    pub fn needs_compaction(&self) -> bool {
        self.term.history.unsettled()
    }

    /// Compacts up to `budget` waiting lines, oldest first; returns
    /// whether more wait. Returns memory to the system once none wait.
    pub fn compact(&mut self, budget: usize) -> bool {
        self.term.compact(budget)
    }

    pub fn scrollback_figures(&self) -> ScrollbackFigures {
        let (total, compacted, compacted_bytes) = self.term.history.figures();
        ScrollbackFigures {
            total,
            compacted,
            compacted_bytes,
        }
    }

    /// Bytes of cell storage mapped for uncompacted lines, for measuring
    /// memory (`examples/perfcheck.rs`).
    #[doc(hidden)]
    pub fn uncompacted_bytes(&self) -> usize {
        self.term.primary.grid.slots.held_bytes()
    }
}

/// How many heap entries for rare per-cell data (zero-width characters,
/// underline colors, hyperlinks) are alive in the whole process. For a test
/// that checks none leak: it is 0 when no engine exists.
#[doc(hidden)]
pub fn rare_cell_data_live() -> usize {
    extras::live()
}

/// A switch for tests: with it on, the fast paths (direct stores, the
/// whole-sequence CSI shortcut) are not taken, so tests can compare them
/// with the general paths.
#[cfg(test)]
pub(crate) mod test_support {
    use std::cell::Cell;

    thread_local! {
        static SLOW: Cell<bool> = const { Cell::new(false) };
    }

    pub(crate) fn slow_paths() -> bool {
        SLOW.with(Cell::get)
    }

    pub(crate) fn set_slow_paths(on: bool) {
        SLOW.with(|s| s.set(on));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A small deterministic generator.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
    }

    /// Random program output: text of all widths, combining characters,
    /// controls, cursor movement, editing, modes, links and charsets.
    fn random_output(rng: &mut Rng, pieces: usize) -> Vec<u8> {
        const BITS: &[&str] = &[
            "abc",
            "hello world ",
            "x",
            "\u{4e2d}\u{6587}",
            "\u{1f600}",
            "e\u{301}",
            "\u{200d}",
            "\u{fe0f}",
            "\u{e9}",
            "\r",
            "\n",
            "\r\n",
            "\t",
            "\x08",
            "\x1b[4h",
            "\x1b[4l",
            "\x1b[2@",
            "\x1b[3P",
            "\x1b[2X",
            "\x1b[K",
            "\x1b[1K",
            "\x1b[2K",
            "\x1b[J",
            "\x1b[H",
            "\x1b[3;5H",
            "\x1b[5G",
            "\x1b[2A",
            "\x1b[3C",
            "\x1b[31;1m",
            "\x1b[0m",
            "\x1b[38;5;200;48;2;1;2;3m",
            "\x1b[4:3m",
            "\x1b]8;;http://e/\x07",
            "\x1b]8;;\x07",
            "\x1b(0",
            "\x1b(B",
            "\x0e",
            "\x0f",
            "\x1b[?7l",
            "\x1b[?7h",
            "\x1b[2;4r",
            "\x1b[r",
            "\x1bM",
            "\x1bD",
            "\x1b[2L",
            "\x1b[2M",
            "\x1b[S",
            "\x1b[T",
            "\x1b[3b",
            "\x1b7",
            "\x1b8",
            "\x1b[?1049h",
            "\x1b[?1049l",
            "qqqq",
        ];
        let mut out = String::new();
        for _ in 0..pieces {
            out.push_str(BITS[rng.below(BITS.len())]);
        }
        // Expand the escapes written above.
        let mut bytes = Vec::new();
        let mut chars = out.chars().peekable();
        while let Some(c) = chars.next() {
            if c != '\\' {
                let mut buf = [0; 4];
                bytes.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
                continue;
            }
            match chars.next() {
                Some('x') => {
                    let h: String = chars.by_ref().take(2).collect();
                    bytes.push(u8::from_str_radix(&h, 16).unwrap_or(0));
                }
                Some('u') => {
                    chars.next();
                    let h: String = chars.by_ref().take_while(|&c| c != '}').collect();
                    let ch = u32::from_str_radix(&h, 16)
                        .ok()
                        .and_then(char::from_u32)
                        .unwrap_or('?');
                    let mut buf = [0; 4];
                    bytes.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                }
                Some('r') => bytes.push(b'\r'),
                Some('n') => bytes.push(b'\n'),
                Some('t') => bytes.push(b'\t'),
                _ => {}
            }
        }
        bytes
    }

    /// Everything about every line, history included, and the cursor.
    fn snapshot(emu: &Emulator) -> String {
        let mut s = format!("{:?} {:?}\n", emu.cursor_place(), emu.mode_set());
        let oldest = -(emu.history_len() as i32);
        for y in oldest..emu.height() as i32 {
            let Some(line) = emu.term.line(y) else {
                continue;
            };
            for (cell, zw) in line.walk(emu.width()) {
                s.push_str(&format!("{cell:?}{zw}|"));
            }
            s.push('\n');
        }
        s
    }

    /// No wide character without its right half next to it, and the
    /// reverse.
    fn wide_characters_whole(emu: &Emulator) -> Result<(), String> {
        let oldest = -(emu.history_len() as i32);
        for y in oldest..emu.height() as i32 {
            let Some(line) = emu.term.line(y) else {
                continue;
            };
            let cells: Vec<Cell> = line.walk(emu.width()).map(|(c, _)| c).collect();
            for (x, c) in cells.iter().enumerate() {
                if c.is_wide() && !cells.get(x + 1).is_some_and(|n| n.is_tail()) {
                    return Err(format!(
                        "line {y}: wide character at {x} without its right half"
                    ));
                }
                if c.is_tail() && !(x > 0 && cells[x - 1].is_wide()) {
                    return Err(format!(
                        "line {y}: right half at {x} without its wide character"
                    ));
                }
            }
        }
        Ok(())
    }

    #[test]
    fn fast_paths_match_the_general_paths() {
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
        for round in 0..300 {
            let bytes = random_output(&mut rng, 60);
            let setup = Setup {
                history_limit: 20,
                ..Setup::default()
            };
            let (w, h) = (2 + rng.below(12), 1 + rng.below(6));
            let mut fast = Emulator::new(&setup, w, h);
            let mut slow = Emulator::new(&setup, w, h);
            // Random pieces, so that sequences and characters are also cut.
            let mut at = 0;
            while at < bytes.len() {
                let n = (1 + rng.below(40)).min(bytes.len() - at);
                fast.consume(&bytes[at..at + n]);
                test_support::set_slow_paths(true);
                slow.consume(&bytes[at..at + n]);
                test_support::set_slow_paths(false);
                at += n;
            }
            assert_eq!(
                snapshot(&fast),
                snapshot(&slow),
                "round {round}: {:?}",
                String::from_utf8_lossy(&bytes)
            );
        }
    }

    /// Output rich in line feeds: runs of CR LF, alone and after text, in
    /// and below scrolling regions, with origin mode, wide and combining
    /// characters, history and synchronized updates.
    fn line_feed_output(rng: &mut Rng, pieces: usize) -> Vec<u8> {
        const BITS: &[&str] = &[
            "y",
            "hello",
            "\u{4e2d}\u{6587}",
            "e\u{301}",
            "\u{1f600}",
            "\x1b[2;4r",
            "\x1b[3;3r",
            "\x1b[1;2r",
            "\x1b[r",
            "\x1b[?6h",
            "\x1b[?6l",
            "\x1b[9;1H",
            "\x1b[1;1H",
            "\x1b[4;7H",
            "\x1b[44m",
            "\x1b[32;1m",
            "\x1b[0m",
            "\x1b[b",
            "\x1b[3b",
            "\x1b(0",
            "\x1b(B",
            "\x1b[4h",
            "\x1b[4l",
            "\x1b[?2026h",
            "\x1b[?2026l",
            "\x1b[?1049h",
            "\x1b[?1049l",
            "\x1b[?7l",
            "\x1b[?7h",
            "\x1b[2S",
            "\x1bM",
            "\r",
            "\n",
            "\x1b]8;;http://e/\x07",
            "\x1b]8;;\x07",
            "\x1b]133;A\x07",
            "\x1b]133;C\x07",
        ];
        let mut out = Vec::new();
        for _ in 0..pieces {
            match rng.below(5) {
                0 => {
                    let line: &[u8] = match rng.below(3) {
                        0 => b"\r\n",
                        1 => b"y\r\n",
                        _ => b"text\r\n",
                    };
                    for _ in 0..1 + rng.below(12) {
                        out.extend_from_slice(line);
                    }
                }
                1 => {
                    // Long bursts of short printable-ASCII lines + CR LF
                    // (crossing the 256-line batch cap).
                    let lines = 20 + rng.below(281);
                    for i in 0..lines {
                        let len = 1 + rng.below(9);
                        for k in 0..len {
                            out.push(b'!' + ((i + k + rng.below(90)) % 94) as u8);
                        }
                        out.extend_from_slice(b"\r\n");
                    }
                }
                _ => out.extend_from_slice(BITS[rng.below(BITS.len())].as_bytes()),
            }
        }
        out
    }

    /// What a comparison of two engines looks at besides `snapshot`: the
    /// view, the selection and the changed rows since the last look.
    fn observed(emu: &mut Emulator) -> String {
        let mut damage = vec![false; emu.height() + 1];
        emu.collect_damage(&mut damage);
        format!(
            "{}view {} sel {:?} {:?} sync {} damage {damage:?}",
            snapshot(emu),
            emu.view_offset(),
            emu.selection_span(),
            emu.selection_contents(),
            emu.in_sync_update(),
        )
    }

    #[test]
    fn line_feeds_taken_together_match_one_byte_at_a_time() {
        let mut rng = Rng(0x6a09_e667_f3bc_c908);
        for round in 0..400 {
            let setup = Setup {
                history_limit: [0, 1, 3, 7, 40, 350][rng.below(6)],
                flood_rows: [1, 2, usize::MAX][rng.below(3)],
                page_size: 256,
                ..Setup::default()
            };
            let (w, h) = (2 + rng.below(12), 1 + rng.below(8));
            let mut fast = Emulator::new(&setup, w, h);
            let mut slow = Emulator::new(&setup, w, h);
            let bytes = line_feed_output(&mut rng, 28);
            let mut at = 0;
            let mut step = 0;
            while at < bytes.len() {
                let cap = if rng.below(3) == 0 { 2400 } else { 60 };
                let n = (1 + rng.below(cap)).min(bytes.len() - at);
                fast.consume(&bytes[at..at + n]);
                test_support::set_slow_paths(true);
                for b in &bytes[at..at + n] {
                    slow.consume(std::slice::from_ref(b));
                }
                test_support::set_slow_paths(false);
                at += n;
                step += 1;
                // The same changes from the app's side to both.
                match rng.below(9) {
                    0 => {
                        let at = ViewPoint {
                            y: rng.below(h + 2) as i32 - 1,
                            x: rng.below(w),
                            half: Half::LeftHalf,
                        };
                        let to = ViewPoint {
                            y: rng.below(h + 2) as i32 - 1,
                            x: rng.below(w),
                            half: Half::RightHalf,
                        };
                        let mode = [
                            SelectMode::Characters,
                            SelectMode::Rectangle,
                            SelectMode::WholeLines,
                        ][rng.below(3)];
                        for e in [&mut fast, &mut slow] {
                            e.begin_selection(at, mode);
                            e.extend_selection(to);
                        }
                    }
                    1 => {
                        let by = rng.below(5) as i32 - 1;
                        for e in [&mut fast, &mut slow] {
                            e.move_view(ViewStep::ByLines(by));
                        }
                    }
                    2 => {
                        let (w, h) = (2 + rng.below(12), 1 + rng.below(8));
                        for e in [&mut fast, &mut slow] {
                            e.set_size(w, h);
                        }
                    }
                    3 => {
                        let budget = [rng.below(4), usize::MAX][rng.below(2)];
                        for e in [&mut fast, &mut slow] {
                            if budget == usize::MAX {
                                while e.compact(usize::MAX) {}
                            } else {
                                e.compact(budget);
                            }
                        }
                    }
                    4 if fast.in_sync_update() => {
                        for e in [&mut fast, &mut slow] {
                            e.expire_sync_update();
                        }
                    }
                    5 => {
                        for e in [&mut fast, &mut slow] {
                            e.drop_selection();
                        }
                    }
                    _ => {}
                }
                assert_eq!(
                    observed(&mut fast),
                    observed(&mut slow),
                    "round {round}, step {step}: {:?}",
                    String::from_utf8_lossy(&bytes[..at])
                );
            }
        }
    }

    #[test]
    fn wide_characters_are_never_left_half() {
        let mut rng = Rng(0x2545_f491_4f6c_dd1d);
        for round in 0..300 {
            let setup = Setup {
                history_limit: 10,
                flood_rows: 1 + rng.below(3),
                page_size: 256,
                ..Setup::default()
            };
            let mut emu = Emulator::new(&setup, 2 + rng.below(10), 1 + rng.below(5));
            for step in 0..20 {
                if rng.below(4) == 0 {
                    emu.set_size(2 + rng.below(10), 1 + rng.below(5));
                } else {
                    emu.consume(&random_output(&mut rng, 8));
                }
                if rng.below(5) == 0 {
                    emu.compact(rng.below(4));
                }
                if let Err(e) = wide_characters_whole(&emu) {
                    panic!("round {round}, step {step}: {e}");
                }
            }
        }
    }

    #[test]
    fn a_long_link_is_not_copied_into_every_compacted_line() {
        let mut emu = Emulator::new(
            &Setup {
                history_limit: 3000,
                ..Setup::default()
            },
            20,
            4,
        );
        let uri = format!("http://e/{}", "x".repeat(1 << 20));
        emu.consume(format!("\x1b]8;;{uri}\x07").as_bytes());
        for i in 0..2000 {
            emu.consume(format!("line {i}\r\n").as_bytes());
        }
        while emu.compact(2000) {}
        let f = emu.scrollback_figures();
        assert!(f.compacted >= 1900);
        // Once per page at most (pages of 64 KiB hold every line here).
        assert!(f.compacted_bytes < 4 << 20, "{} bytes", f.compacted_bytes);
        emu.move_view(ViewStep::Oldest);
        assert_eq!(emu.link_at(0, 0).as_deref(), Some(uri.as_str()));
    }

    #[test]
    fn rare_data_stays_with_uncompacted_lines() {
        let setup = Setup {
            history_limit: 5,
            flood_rows: 1,
            ..Setup::default()
        };
        let mut emu = Emulator::new(&setup, 10, 3);
        let line = "\x1b]8;;http://e/\x07link\x1b]8;;\x07 e\u{301}\r\n";
        emu.consume(line.repeat(20).as_bytes());
        // Only uncompacted lines hold entries: the screen and the one
        // uncompacted history line (the process-wide count is checked by
        // Tern's core, in a process of its own).
        let held =
            emu.term.primary.grid.slots.extras_held() + emu.term.alternate.grid.slots.extras_held();
        assert!(held <= emu.height() + 1, "{held} entries");
        let history = emu.scrollback_figures();
        assert_eq!(history.total, 5);
        assert!(history.compacted >= 4);
    }
}

/// The engine and its reports cross threads in Tern's core.
const _: fn() = || {
    fn sendable<T: Send + 'static>() {}
    sendable::<Emulator>();
    sendable::<Report>();
};
