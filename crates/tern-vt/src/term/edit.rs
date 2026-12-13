//! Cursor movement, line feeds and scrolling, erasing, inserting and
//! deleting, tabs.

use super::Term;
use crate::cell::{Cell, OUTPUT_END, TAB_FILL};
use crate::line::{MARK_FINISHED, MARK_OUTPUT, MARK_PROMPT};

impl Term {
    // ---- Cursor movement

    /// Places the cursor at line `line`, column `col` (0-based), counting
    /// lines from the top of the scrolling region in origin mode, and clears
    /// the pending-wrap flag.
    pub(crate) fn place(&mut self, line: i64, col: i64) {
        let origin = if self.modes.origin {
            self.top as i64
        } else {
            0
        };
        self.move_to(line + origin, col);
    }

    /// Moves the cursor to screen line `y`, column `col` (0-based, counted
    /// from the top of the screen whatever the mode), kept inside the
    /// scrolling region in origin mode, and clears the pending-wrap flag.
    /// The relative moves (CUU, CUD, CNL, CPL, VPR, CHA, HPA) start from the
    /// cursor's own line through this.
    pub(crate) fn move_to(&mut self, y: i64, col: i64) {
        let y = if self.modes.origin {
            y.clamp(self.top as i64, self.bottom as i64)
        } else {
            y.clamp(0, self.rows as i64 - 1)
        };
        let x = col.clamp(0, self.cols as i64 - 1);
        let c = self.cursor_mut();
        c.y = y as usize;
        c.x = x as usize;
        c.pending = false;
    }

    /// CUU: up `n` lines, stopping at the top margin, or at the top line if
    /// the cursor starts above the margin (VT510 CUU), in origin mode too.
    pub(crate) fn cursor_up(&mut self, n: i64) {
        let (y, x) = (self.cursor().y, self.cursor().x as i64);
        let stop = if y >= self.top { self.top } else { 0 };
        let to = (y as i64 - n).max(stop as i64);
        self.move_to(to, x);
    }

    /// CUD: down `n` lines, stopping at the bottom margin, or at the last
    /// line if the cursor starts below the margin (VT510 CUD).
    pub(crate) fn cursor_down(&mut self, n: i64) {
        let (y, x) = (self.cursor().y, self.cursor().x as i64);
        let stop = if y <= self.bottom {
            self.bottom
        } else {
            self.rows - 1
        };
        let to = (y as i64 + n).min(stop as i64);
        self.move_to(to, x);
    }

    /// Moves within the line (CUF, CUB): the column changes by `delta`.
    pub(crate) fn move_columns(&mut self, delta: i64) {
        let last = self.cols as i64 - 1;
        let c = self.cursor_mut();
        c.x = (c.x as i64 + delta).clamp(0, last) as usize;
        c.pending = false;
    }

    pub(crate) fn carriage_return(&mut self) {
        let c = self.cursor_mut();
        c.x = 0;
        c.pending = false;
    }

    /// The cursor home, as DECSTBM and DECOM do it.
    pub(crate) fn home(&mut self) {
        self.place(0, 0);
    }

    // ---- Line feed, reverse index and scrolling

    /// LF, VT, FF and IND; NEL and wrapping go through it too. Like every
    /// other move of the cursor, it clears the pending-wrap flag.
    pub(crate) fn line_feed(&mut self) {
        self.cursor_mut().pending = false;
        let y = self.cursor().y;
        if y == self.bottom {
            self.scroll_up(self.top, self.bottom, 1);
        } else if y + 1 < self.rows {
            self.cursor_mut().y = y + 1;
        }
    }

    /// CR and then LF, `count` times: the cursor goes to the line's start
    /// and down, and once it is at the bottom of the scrolling region, the
    /// region scrolls by the line feeds left, as many lines at once as the
    /// region holds.
    ///
    /// Inlining is left to the compiler: kept out of line, plain scrolling in
    /// the app was 0.9 ms a sample slower (vtebench), though `examples/parse`
    /// favoured it. Judge changes here in the app.
    pub(crate) fn newlines(&mut self, count: usize) {
        let c = self.cursor_mut();
        c.x = 0;
        c.pending = false;
        let y = c.y;
        if y > self.bottom {
            // Below the region: down to the last line, and no further.
            self.cursor_mut().y = (y + count).min(self.rows - 1);
            return;
        }
        let down = (self.bottom - y).min(count);
        self.cursor_mut().y = y + down;
        let mut left = count - down;
        let height = self.bottom + 1 - self.top;
        while left > 0 {
            let n = left.min(height);
            self.scroll_up(self.top, self.bottom, n);
            left -= n;
        }
    }

    pub(crate) fn reverse_index(&mut self) {
        let y = self.cursor().y;
        if y == self.top {
            self.scroll_down(self.top, self.bottom, 1);
        } else if y > 0 {
            self.cursor_mut().y = y - 1;
        }
    }

    /// Lines `top..=bottom` move up by `n` (at most their number); erased
    /// lines enter at the bottom. From the primary screen's line 0, the lines
    /// leaving go into the history.
    pub(crate) fn scroll_up(&mut self, top: usize, bottom: usize, n: usize) {
        self.shift_up(top, bottom, n, true);
    }

    /// As `scroll_up`; the lines leaving go into the history only with
    /// `keep` (DL deletes them).
    fn shift_up(&mut self, top: usize, bottom: usize, n: usize, keep: bool) {
        let n = n.min(bottom + 1 - top);
        if n == 0 {
            return;
        }
        let into_history = keep && top == 0 && !self.on_alt && self.history.limit() > 0;
        if into_history {
            // The lines' slots go to the history; fresh slots take their place.
            let grid = &mut self.primary.grid;
            for y in 0..n {
                self.history.push_slot(grid.slot(y), &mut grid.slots);
                let fresh = grid.slots.alloc();
                grid.set_slot(y, fresh);
            }
            if self.scrolled > 0 {
                self.scrolled = (self.scrolled + n).min(self.history.len());
            }
        }
        let blank = self.cursor().pen.blank();
        let grid = &mut self.screen_mut().grid;
        grid.rotate_up(top, bottom, n);
        // Fresh slots from the pool already hold empty lines.
        if !into_history || blank != Cell::DEFAULT {
            for y in bottom + 1 - n..=bottom {
                grid.row(y).reset(blank);
            }
        }
        // From line 0 (lines that leave go into the history) the selection
        // moves along wherever it is; DL's lines are gone.
        let from = if keep && top == 0 {
            i32::MIN
        } else {
            top as i32
        };
        self.move_selection(from, bottom as i32 + 1, n as i32);
        self.touch_all();
    }

    /// Lines `top..=bottom` move down by `n`; erased lines enter at the top.
    pub(crate) fn scroll_down(&mut self, top: usize, bottom: usize, n: usize) {
        let n = n.min(bottom + 1 - top);
        if n == 0 {
            return;
        }
        let blank = self.cursor().pen.blank();
        let grid = &mut self.screen_mut().grid;
        grid.rotate_down(top, bottom, n);
        for y in top..top + n {
            grid.row(y).reset(blank);
        }
        // The history does not move.
        self.move_selection(top as i32, bottom as i32 + 1, -(n as i32));
        self.touch_all();
    }

    /// DECSTBM.
    pub(crate) fn set_region(&mut self, top: u16, bottom: u16) {
        let top = top.max(1) as usize;
        let bottom = if bottom == 0 {
            self.rows
        } else {
            (bottom as usize).min(self.rows)
        };
        if top >= bottom {
            return;
        }
        self.top = top - 1;
        self.bottom = bottom - 1;
        self.home();
    }

    /// IL.
    pub(crate) fn insert_lines(&mut self, n: usize) {
        let y = self.cursor().y;
        if y < self.top || y > self.bottom {
            return;
        }
        self.scroll_down(y, self.bottom, n);
    }

    /// DL.
    pub(crate) fn delete_lines(&mut self, n: usize) {
        let y = self.cursor().y;
        if y < self.top || y > self.bottom {
            return;
        }
        self.shift_up(y, self.bottom, n, false);
    }

    // ---- Erasing

    /// Erases columns `from..to` of screen line `y`, clearing wide
    /// characters cut at either edge first.
    fn erase_cells(&mut self, y: usize, from: usize, to: usize) {
        let blank = self.cursor().pen.blank();
        let mut row = self.screen_mut().grid.row(y);
        row.cut(from);
        row.cut(to);
        row.fill(from, to, blank);
        self.touch(y);
    }

    /// Erases the whole of screen line `y`, marks included.
    fn erase_line(&mut self, y: usize) {
        let blank = self.cursor().pen.blank();
        self.screen_mut().grid.row(y).reset(blank);
        self.touch(y);
    }

    /// EL.
    pub(crate) fn erase_in_line(&mut self, mode: u16) {
        let c = self.cursor();
        let (y, x, pending) = (c.y, c.x, c.pending);
        let last = self.cols - 1;
        match mode {
            // With the pending-wrap flag set, EL 0 does nothing at all.
            0 if pending => return,
            0 if x == 0 => self.erase_line(y),
            0 => self.erase_cells(y, x, self.cols),
            1 if x == last => self.erase_line(y),
            1 => self.erase_cells(y, 0, x + 1),
            2 => self.erase_line(y),
            _ => return,
        }
        self.drop_selection_touching(y as i32, y as i32);
    }

    /// ED.
    pub(crate) fn erase_in_display(&mut self, mode: u16) {
        let c = self.cursor();
        let (y, x) = (c.y, c.x);
        match mode {
            0 => {
                self.erase_cells(y, x, self.cols);
                for line in y + 1..self.rows {
                    self.erase_line(line);
                }
                self.drop_selection_touching(y as i32, self.last_line());
            }
            1 => {
                for line in 0..y {
                    self.erase_line(line);
                }
                self.erase_cells(y, 0, x + 1);
                self.drop_selection_touching(0, y as i32);
            }
            2 => self.erase_display(),
            3 => self.erase_history(),
            _ => {}
        }
        self.touch_all();
    }

    /// ED 2: on the primary screen the text first scrolls into the history.
    pub(crate) fn erase_display(&mut self) {
        if !self.on_alt {
            let grid = &self.primary.grid;
            let used = (0..self.rows)
                .rev()
                .find(|&y| !grid.line(y).walk(self.cols).all(|(c, _)| c.is_blank()))
                .map_or(0, |y| y + 1);
            if used > 0 {
                self.scroll_up(0, self.rows - 1, used);
            }
        }
        let blank = self.cursor().pen.blank();
        self.screen_mut().grid.clear(blank);
        self.selection = None;
        self.touch_all();
    }

    /// ED 3.
    pub(crate) fn erase_history(&mut self) {
        if self.on_alt {
            return;
        }
        if self.history.len() > 0 {
            self.history.clear(&mut self.primary.grid.slots);
            if self.selection.as_ref().is_some_and(|s| s.min_line() < 0) {
                self.selection = None;
            }
        }
        self.scrolled = 0;
    }

    /// ECH.
    pub(crate) fn erase_chars(&mut self, n: usize) {
        let c = self.cursor();
        let (y, x) = (c.y, c.x);
        let to = x.saturating_add(n).min(self.cols);
        self.erase_cells(y, x, to);
    }

    // ---- Inserting and deleting characters

    /// Moves the cells from column `x` right by `w` for insert mode, wide
    /// characters cut at either edge cleared first; nothing when `x + w`
    /// reaches the end of the line.
    pub(crate) fn insert_shift(&mut self, x: usize, w: usize) {
        let cols = self.cols;
        if x + w >= cols {
            return;
        }
        let y = self.cursor().y;
        let mut row = self.screen_mut().grid.row(y);
        row.cut(x);
        row.cut(cols - w);
        row.rotate(x, w as isize);
    }

    /// ICH (`insert`) and DCH (`!insert`).
    pub(crate) fn shift_chars(&mut self, n: usize, insert: bool) {
        let c = self.cursor();
        let (y, x) = (c.y, c.x);
        let cols = self.cols;
        let n = n.min(cols - x);
        let blank = c.pen.blank();
        let (edge, delta, clear) = if insert {
            (cols - n, n as isize, x..x + n)
        } else {
            (x + n, -(n as isize), cols - n..cols)
        };
        let mut row = self.screen_mut().grid.row(y);
        row.cut(x);
        row.cut(edge);
        row.rotate(x, delta);
        row.fill(clear.start, clear.end, blank);
        self.touch(y);
    }

    // ---- DECALN

    pub(crate) fn alignment_pattern(&mut self) {
        let e = Cell::DEFAULT.with_char('E');
        let grid = &mut self.screen_mut().grid;
        for y in 0..grid.rows() {
            let mut row = grid.row(y);
            let marks = row.marks();
            row.reset(e);
            row.set_marks(marks);
        }
        self.touch_all();
    }

    // ---- Tabs

    fn next_stop(&self, x: usize) -> usize {
        (x + 1..self.cols)
            .find(|&t| self.tabs[t])
            .unwrap_or(self.cols - 1)
    }

    /// HT.
    pub(crate) fn tab(&mut self) {
        if self.cursor().pending {
            self.wrap();
            return;
        }
        let next = self.next_stop(self.cursor().x);
        let screen = self.screen_mut();
        let (y, x) = (screen.cursor.y, screen.cursor.x);
        let mut row = screen.grid.row(y);
        let cell = row.get(x);
        if cell.ch() == ' ' && !cell.is_filler() {
            row.set(x, cell.with_char('\t'));
        }
        // The blanks passed over, so that copied text leaves them out after
        // the tab even once reflow has moved the tab stops.
        for f in x + 1..next {
            let c = row.get(f);
            if c.ch() == ' ' && !c.has_role() && c.text & TAB_FILL == 0 {
                row.set(
                    f,
                    Cell {
                        text: c.text | TAB_FILL,
                        ..c
                    },
                );
            }
        }
        screen.cursor.x = next;
    }

    /// CHT.
    pub(crate) fn tab_forward(&mut self, n: u16) {
        for _ in 0..n {
            let x = self.cursor().x;
            if x == self.cols - 1 {
                break;
            }
            self.cursor_mut().x = self.next_stop(x);
        }
    }

    /// CBT. Like every other move of the cursor, it clears the pending-wrap
    /// flag.
    pub(crate) fn tab_backward(&mut self, n: u16) {
        self.cursor_mut().pending = false;
        for _ in 0..n {
            let x = self.cursor().x;
            match (0..x).rev().find(|&t| self.tabs[t]) {
                Some(t) => self.cursor_mut().x = t,
                None => break,
            }
        }
    }

    /// TBC.
    pub(crate) fn clear_tabs(&mut self, mode: u16) {
        match mode {
            0 => {
                let x = self.cursor().x;
                self.tabs[x] = false;
            }
            3 => self.tabs.fill(false),
            _ => {}
        }
    }

    // ---- Prompt marks

    pub(crate) fn mark_line(&mut self, prompt: bool) {
        if self.on_alt {
            return;
        }
        let y = self.cursor().y;
        let mut row = self.primary.grid.row(y);
        let marks = if prompt {
            row.marks() | MARK_PROMPT
        } else {
            (row.marks() & !MARK_FINISHED) | MARK_OUTPUT
        };
        row.set_marks(marks);
    }

    /// The next prompt may start immediately after the last character.
    /// A pending wrap puts the boundary just past the rightmost cell.
    pub(crate) fn mark_output_end(&mut self) {
        if self.on_alt {
            return;
        }
        let c = &self.primary.cursor;
        let end = c.x + usize::from(c.pending);
        let mut row = self.primary.grid.row(c.y);
        row.set_marks(row.marks() | MARK_FINISHED);
        if end > 0 {
            let mut last = row.get(end - 1);
            last.fg |= OUTPUT_END;
            row.set(end - 1, last);
        }
    }
}
