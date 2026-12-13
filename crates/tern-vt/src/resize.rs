//! Resizing: the rows step, then reflow of the primary screen
//! and its history when the width changes, streaming one line at a time.

use std::collections::VecDeque;

use crate::Role;
use crate::cell::Cell;
use crate::extras::{Extra, LineExtras};
use crate::grid::Grid;
use crate::history::History;
use crate::line::{LineBuf, LineRef};
use crate::term::{Cursor, Damage, Term};

thread_local! {
    /// Cell buffers of lines reflow is done with, for the next lines: a
    /// long history passes hundreds of thousands of lines through reflow,
    /// and allocating each would be a good part of its time.
    static SPARE: std::cell::RefCell<Vec<Vec<Cell>>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// An empty cell buffer, reused if one is spare.
fn spare_cells() -> Vec<Cell> {
    SPARE.with(|s| s.borrow_mut().pop()).unwrap_or_default()
}

/// Keeps `cells`' buffer for reuse (a few dozen at most).
fn recycle(mut cells: Vec<Cell>) {
    if cells.capacity() == 0 {
        return;
    }
    cells.clear();
    SPARE.with(|s| {
        let mut s = s.borrow_mut();
        if s.len() < 64 {
            s.push(cells);
        }
    });
}

/// A line being reflowed: any number of cells, with their rare data.
#[derive(Default)]
struct Work {
    cells: Vec<Cell>,
    extras: Vec<Extra>,
    marks: u8,
}

impl Work {
    fn load(line: LineRef<'_>, width: usize) -> Work {
        let mut buf = LineBuf {
            cells: spare_cells(),
            ..LineBuf::default()
        };
        buf.load(line, width);
        Work::from_buf(buf)
    }

    fn from_buf(buf: LineBuf) -> Work {
        let extras = buf.extras.map(|x| x.entries().to_vec()).unwrap_or_default();
        Work {
            cells: buf.cells,
            extras,
            marks: buf.marks,
        }
    }

    /// The line as a buffer of `width` cells.
    fn into_buf(mut self, width: usize) -> LineBuf {
        self.cells.resize(width, Cell::DEFAULT);
        let extras = (!self.extras.is_empty()).then(|| {
            let mut x = LineExtras::new();
            for e in self.extras {
                x.push_sorted(e);
            }
            x
        });
        LineBuf {
            cells: self.cells,
            extras,
            marks: self.marks,
        }
    }

    fn len(&self) -> usize {
        self.cells.len()
    }

    fn last(&self) -> Option<Cell> {
        self.cells.last().copied()
    }

    fn last_wraps(&self) -> bool {
        self.last().is_some_and(|c| c.wraps())
    }

    fn set_last_wrap(&mut self, on: bool) {
        if let Some(c) = self.cells.last_mut() {
            c.set_wrap(on);
        }
    }

    fn pad(&mut self, width: usize) {
        if self.cells.len() < width {
            self.cells.resize(width, Cell::DEFAULT);
        }
    }

    /// Removes and returns the cells from `at` on (with no marks).
    fn split_off(&mut self, at: usize) -> Work {
        let at = at.min(self.cells.len());
        let mut cells = spare_cells();
        cells.extend_from_slice(&self.cells[at..]);
        self.cells.truncate(at);
        let split = self.extras.partition_point(|e| (e.col as usize) < at);
        let mut extras = self.extras.split_off(split);
        for e in &mut extras {
            e.col -= at as u32;
        }
        Work {
            cells,
            extras,
            marks: 0,
        }
    }

    /// Appends `other`'s cells (its marks are not taken).
    fn append(&mut self, other: Work) {
        let base = self.cells.len() as u32;
        self.cells.extend_from_slice(&other.cells);
        recycle(other.cells);
        self.extras.extend(other.extras.into_iter().map(|e| Extra {
            col: e.col + base,
            ..e
        }));
    }

    fn pop(&mut self) -> Option<(Cell, Option<Extra>)> {
        let cell = self.cells.pop()?;
        let col = self.cells.len() as u32;
        let extra = match self.extras.last() {
            Some(e) if e.col == col => self.extras.pop(),
            _ => None,
        };
        Some((cell, extra))
    }

    fn push(&mut self, cell: Cell, extra: Option<Extra>) {
        if let Some(e) = extra {
            self.extras.push(Extra {
                col: self.cells.len() as u32,
                ..e
            });
        }
        self.cells.push(cell);
    }

    /// Puts a cell in front of the line.
    fn push_front(&mut self, cell: Cell, extra: Option<Extra>) {
        for e in &mut self.extras {
            e.col += 1;
        }
        if let Some(e) = extra {
            self.extras.insert(0, Extra { col: 0, ..e });
        }
        self.cells.insert(0, cell);
    }

    fn is_blank(&self) -> bool {
        self.cells.iter().all(|&c| vacant(c))
    }
}

/// Whether reflow may drop the cell where a line ends: a blank, but not a
/// tab, which copied text keeps.
fn vacant(c: Cell) -> bool {
    c.is_blank() && c.ch() != '\t'
}

/// A default cell with the padding role, as reflow creates them.
fn padding() -> Cell {
    Cell::DEFAULT.with_role(Role::Padding)
}

/// The lines reflow produces: the newest are kept for the final steps, older
/// ones go to the new history as soon as they are final.
struct Output {
    lines: VecDeque<Work>,
    keep: usize,
    width: usize,
    history: History,
}

impl Output {
    fn push(&mut self, line: Work) {
        self.lines.push_back(line);
        if self.lines.len() > self.keep
            && let Some(old) = self.lines.pop_front()
        {
            let line = old.into_buf(self.width);
            self.history.push_packed(&line);
            recycle(line.cells);
        }
    }

    /// Lines produced so far.
    fn count(&self) -> usize {
        self.history.len() + self.lines.len()
    }
}

/// Where the cursors and view offset are during reflow: screen lines are
/// counted from the top of a screen whose bottom is the last line.
struct Track {
    rows: i64,
    cursor: Spot,
    /// The saved cursor (DECSC), which follows its text the same way but
    /// decides nothing about the lines.
    saved: Spot,
    offset: i64,
}

/// A position that reflow carries along, in `Track`'s terms.
#[derive(Clone, Copy)]
struct Spot {
    y: i64,
    x: i64,
    pending: bool,
}

impl Spot {
    /// For a cursor: with the pending-wrap flag set, the column is taken to
    /// be one past the cursor's.
    fn of(c: &Cursor) -> Spot {
        Spot {
            y: c.y as i64,
            x: c.x as i64 + c.pending as i64,
            pending: false,
        }
    }

    /// Distance from the bottom: a line at this distance from the end of
    /// the sequence is this spot's.
    fn distance(self, rows: i64) -> i64 {
        rows - 1 - self.y
    }

    /// `room` cells back on a grid `w` wide (the line above may be in the
    /// history, at a negative line), stepping one cell further with
    /// `pending` set if that lands at column 0 of a blank remainder.
    fn pull_back(self, room: i64, w: i64, blank: bool) -> Spot {
        let back = |y: i64, x: i64, k: i64| {
            let i = y * w + x - k;
            (i.div_euclid(w), i.rem_euclid(w))
        };
        let (mut y, mut x) = back(self.y, self.x, room);
        let mut pending = self.pending;
        if x == 0 && blank {
            (y, x) = back(y, x, 1);
            pending = true;
        }
        Spot { y, x, pending }
    }
}

/// Pads or cuts a line to `width` cells, as the alternate screen does: a
/// wide character left without its right half becomes a plain space.
fn fit(line: &mut LineBuf, width: usize) {
    if line.cells.len() <= width {
        line.cells.resize(width, Cell::DEFAULT);
        return;
    }
    line.cells.truncate(width);
    if let Some(x) = line.extras.as_mut() {
        x.remove_range(width, usize::MAX);
    }
    if let Some(last) = line.cells.last_mut()
        && last.is_wide()
    {
        if last.has_zw()
            && let Some(x) = line.extras.as_mut()
        {
            x.clear_zw(width - 1);
        }
        *last = last.as_plain_space();
    }
    if line.extras.as_ref().is_some_and(|x| x.is_empty()) {
        line.extras = None;
    }
}

fn limit_cursor(c: &mut Cursor, cols: usize, rows: usize) {
    c.y = c.y.min(rows - 1);
    c.x = c.x.min(cols - 1);
}

fn blank_line(width: usize) -> LineBuf {
    LineBuf {
        cells: vec![Cell::DEFAULT; width],
        ..LineBuf::default()
    }
}

impl Term {
    pub(crate) fn resize(&mut self, cols: usize, rows: usize) {
        if cols == self.cols && rows == self.rows {
            return;
        }
        let (old_cols, old_rows) = (self.cols, self.rows);
        let history_before = self.history_len() as i64;
        let cursor_line = self.cursor().y as i64;

        self.primary_rows_step(rows);
        if cols != old_cols {
            self.reflow(cols, rows);
        }
        limit_cursor(&mut self.primary.cursor, cols, rows);
        limit_cursor(&mut self.primary.saved, cols, rows);
        self.resize_alternate(cols, rows);

        self.cols = cols;
        self.rows = rows;
        self.top = 0;
        self.bottom = rows - 1;
        self.tabs.truncate(cols);
        for x in self.tabs.len()..cols {
            self.tabs.push(x % 8 == 0);
        }
        self.damage = Damage::new(rows);
        if cols != old_cols {
            self.selection = None;
        } else {
            let (new, old) = (rows as i64, old_rows as i64);
            let k = (new - old)
                .max((new - cursor_line - 1).min(0))
                .min(history_before);
            // Growing, the lines move within the larger screen: none of them
            // leaves it.
            let bottom = old_rows.max(rows) as i32;
            self.move_selection(i32::MIN, bottom, -(k as i32));
        }
        self.scrolled = self.scrolled.min(self.history.len());
    }

    /// The change of rows for the primary screen, at the old width: lines
    /// move between the history and the screen by their slots (fewer rows
    /// push lines above the cursor into the history, more pull them back).
    fn primary_rows_step(&mut self, rows: usize) {
        let old_rows = self.rows;
        let grid = &mut self.primary.grid;
        let mut order = std::mem::take(grid.order_mut());
        if rows > old_rows {
            let g = rows - old_rows;
            let pulled = g.min(self.history.len());
            let mut top: Vec<u32> = (0..pulled)
                .filter_map(|_| self.history.pop_newest(&mut grid.slots))
                .collect();
            top.reverse();
            top.append(&mut order);
            order = top;
            while order.len() < rows {
                order.push(grid.slots.alloc());
            }
            self.primary.cursor.y += pulled;
            self.primary.saved.y += pulled;
            self.scrolled = self.scrolled.saturating_sub(g);
        } else if rows < old_rows {
            let y = self.primary.cursor.y;
            if y + 1 > rows {
                let s = y + 1 - rows;
                for id in order.drain(..s) {
                    self.history.push_slot(id, &mut grid.slots);
                }
                self.primary.cursor.y -= s;
                // The saved cursor's line moves up with the rest (it is
                // put at the home position if its line left the screen).
                let saved = &mut self.primary.saved;
                if saved.y >= s {
                    saved.y -= s;
                } else {
                    (saved.y, saved.x, saved.pending) = (0, 0, false);
                }
                if self.scrolled > 0 {
                    self.scrolled = (self.scrolled + s).min(self.history.limit());
                }
            }
            for id in order.drain(rows.min(order.len())..) {
                grid.slots.release(id);
            }
            self.primary.cursor.y = self.primary.cursor.y.min(rows - 1);
            self.primary.saved.y = self.primary.saved.y.min(rows - 1);
            self.scrolled = self.scrolled.min(self.history.len());
        }
        *grid.order_mut() = order;
    }

    /// Reflows the history and the screen (the new number of rows, old
    /// width) to `cols` columns. The new history is
    /// all compacted; the old storage goes back to the system.
    fn reflow(&mut self, cols: usize, rows: usize) {
        let old_cols = self.cols;
        let old = std::mem::replace(&mut self.history, History::new(0, 0, 0));
        let old_grid = std::mem::replace(&mut self.primary.grid, Grid::new(cols, 0));
        let screen_rows = old_grid.rows();
        let n = old.len() + screen_rows;
        let mut t = Track {
            rows: rows as i64,
            cursor: Spot::of(&self.primary.cursor),
            saved: Spot::of(&self.primary.saved),
            offset: self.scrolled as i64,
        };
        let mut out = Output {
            lines: VecDeque::new(),
            keep: 2 * rows + 2,
            width: cols,
            history: old.empty_like(),
        };
        let slots = &old_grid.slots;
        let history_lines = (0..old.len()).map(|i| Work::load(old.line(i, slots), old_cols));
        let screen_lines = (0..screen_rows).map(|y| Work::load(old_grid.line(y), old_cols));
        let input = history_lines
            .chain(screen_lines)
            .enumerate()
            .map(|(i, w)| (w, (n - 1 - i) as i64));
        if cols > old_cols {
            widen(input, &mut out, &mut t, cols);
        } else {
            narrow(input, &mut out, &mut t, cols);
        }
        // The old storage goes back to the system.
        drop(old);
        drop(old_grid);

        // The newest `rows` lines are the screen, the rest the history.
        SPARE.with(|s| s.borrow_mut().clear());
        let mut tail: Vec<LineBuf> = out.lines.into_iter().map(|w| w.into_buf(cols)).collect();
        let mut history = out.history;
        let split = tail.len().saturating_sub(rows);
        for line in tail.drain(..split) {
            history.push_packed(&line);
        }
        tail.resize_with(rows, || blank_line(cols));
        self.history = history;
        self.scrolled = t.offset.clamp(0, self.history.len() as i64) as usize;
        let grid = Grid::rebuild(cols, tail);
        let narrower = cols < old_cols;
        for (cursor, spot) in [
            (&mut self.primary.cursor, t.cursor),
            (&mut self.primary.saved, t.saved),
        ] {
            place_after(cursor, spot, &grid, cols, rows, narrower);
        }
        self.primary.grid = grid;
    }

    /// The alternate screen does not reflow: fewer rows drop lines above
    /// the cursor, and each line is padded or cut to the new width.
    fn resize_alternate(&mut self, cols: usize, rows: usize) {
        let old_rows = self.rows;
        let old_cols = self.cols;
        let grid = std::mem::replace(&mut self.alternate.grid, Grid::new(cols, 0));
        let mut lines = grid.into_lines();
        let c = &mut self.alternate.cursor;
        if rows < old_rows && c.y + 1 > rows {
            let s = c.y + 1 - rows;
            lines.drain(..s);
            c.y -= s;
        }
        lines.truncate(rows);
        lines.resize_with(rows, || blank_line(old_cols));
        for line in &mut lines {
            fit(line, cols);
        }
        self.alternate.grid = Grid::rebuild(cols, lines);
        for cursor in [&mut self.alternate.cursor, &mut self.alternate.saved] {
            // A pending wrap means the next character belongs just past the
            // old right margin. On a wider screen that column now exists.
            if cursor.pending && cols > old_cols {
                cursor.x = old_cols;
                cursor.pending = false;
            }
            limit_cursor(cursor, cols, rows);
        }
    }
}

/// Puts a cursor where reflow carried it (`at`) on the new screen `grid`.
fn place_after(c: &mut Cursor, at: Spot, grid: &Grid, cols: usize, rows: usize, narrower: bool) {
    c.pending = at.pending;
    if narrower {
        if (0..rows as i64).contains(&at.y)
            && at.x == cols as i64
            && !grid.line(at.y as usize).wrapped(cols)
        {
            (c.y, c.x, c.pending) = (at.y as usize, cols - 1, true);
            return;
        }
        if at.y < 0 {
            (c.y, c.x) = (0, 0);
            return;
        }
        if at.y >= rows as i64 {
            (c.y, c.x) = (rows - 1, cols - 1);
            return;
        }
    }
    c.y = at.y.clamp(0, rows as i64 - 1) as usize;
    c.x = at.x.clamp(0, cols as i64 - 1) as usize;
}

/// Reflow to more columns: a wrapped line pulls the start of the next one
/// up, keeping the cursor on its character.
fn widen(input: impl Iterator<Item = (Work, i64)>, out: &mut Output, t: &mut Track, width: usize) {
    let w = width as i64;
    let mut moved_up = 0i64;
    for (mut line, dist) in input {
        let pull = out
            .lines
            .back()
            .is_some_and(|p| p.len() < width && p.last_wraps());
        if !pull {
            out.push(line);
            continue;
        }
        let marks = line.marks;
        let Some(prev) = out.lines.back_mut() else {
            continue;
        };
        prev.set_last_wrap(false);
        if prev.last().is_some_and(|c| c.is_padding()) {
            prev.pop();
        }
        let mut room = width - prev.len();
        let mut take = room.min(line.len());
        let mut pad = false;
        if take == room && room > 0 && line.cells[room - 1].is_wide() {
            take = room - 1;
            room -= 1;
            pad = true;
        }
        let remainder = line.split_off(take);
        prev.append(line);
        if pad {
            prev.push(padding(), None);
        }
        let blank = remainder.is_blank();
        let c_dist = t.cursor.distance(t.rows);
        let disappears = if dist == c_dist {
            let p = t.cursor.pull_back(room as i64, w, blank);
            (t.cursor.x, t.cursor.pending) = (p.x, p.pending);
            if p.y != t.cursor.y && blank {
                true
            } else {
                moved_up += t.cursor.y - p.y;
                false
            }
        } else if blank {
            if dist < t.offset {
                t.offset -= 1;
            }
            if dist < c_dist {
                t.cursor.y += 1;
            }
            true
        } else {
            false
        };
        let s_dist = t.saved.distance(t.rows);
        if dist == s_dist {
            let p = t.saved.pull_back(room as i64, w, blank);
            if !disappears {
                // Onto the line above, or along the line that stays.
                t.saved = p;
            } else if p.y != t.saved.y {
                // Onto the line above, which takes this one's place.
                (t.saved.x, t.saved.pending) = (p.x, p.pending);
            } else {
                // On blanks that go: at the end of the joined line.
                (t.saved.x, t.saved.pending) = (w - 1, false);
            }
        } else if disappears && dist < s_dist {
            t.saved.y += 1;
        }
        if disappears {
            prev.marks |= marks;
        } else {
            prev.set_last_wrap(true);
            out.push(Work { marks, ..remainder });
        }
    }
    let rows = t.rows;
    let count = out.count() as i64;
    if count < rows {
        for _ in count..rows {
            out.lines.push_back(Work::default());
        }
        for spot in [&mut t.cursor, &mut t.saved] {
            spot.y = (spot.y - (rows - count)).max(0);
        }
    }
    if moved_up > 0 {
        let below = rows - 1 - t.cursor.y;
        let beyond = out.count() as i64 - rows;
        // Keep the cursor at its old height only if there are unused rows
        // below it. A program can move back up over text it already drew.
        let mut removed = 0;
        while removed < moved_up.min(below).min(beyond)
            && out.lines.back().is_some_and(|line| {
                line.marks == 0 && line.cells.iter().all(|&cell| cell == Cell::DEFAULT)
            })
        {
            out.lines.pop_back();
            removed += 1;
        }
        t.cursor.y = (t.cursor.y - (moved_up - removed)).max(0);
        t.saved.y += removed;
    }
}

/// Reflow to fewer columns: a line too long is split, the rest wrapped onto
/// the next line, keeping the cursor on its character.
fn narrow(input: impl Iterator<Item = (Work, i64)>, out: &mut Output, t: &mut Track, width: usize) {
    let w = width as i64;
    let mut carry: Option<Work> = None;
    let mut carried = [false; 2];
    for (line, dist) in input {
        let mut line = match carry.take() {
            Some(mut c) => {
                for (spot, flag) in [&mut t.cursor, &mut t.saved].into_iter().zip(&mut carried) {
                    if !std::mem::take(flag) && dist == spot.distance(t.rows) {
                        spot.x += c.len() as i64;
                    }
                }
                c.marks = line.marks;
                c.append(line);
                c
            }
            None => line,
        };
        loop {
            line.pad(width);
            let mut overflow = line.split_off(width);
            let mut head = line;
            while overflow.last().is_some_and(vacant) {
                overflow.pop();
            }
            if overflow.cells.is_empty() && !(dist == t.cursor.distance(t.rows) && t.cursor.x > w) {
                out.push(head);
                break;
            }
            // Where the next line starts in this one: a wide character cut
            // in two moves whole to the next line, which then starts a
            // column earlier.
            let mut cut = w;
            if head.last().is_some_and(|c| c.is_wide()) {
                if let Some((cell, extra)) = head.pop() {
                    overflow.push_front(cell, extra);
                }
                head.push(padding(), None);
                cut = w - 1;
            }
            if overflow.last().is_some_and(|c| c.is_padding()) {
                if overflow.len() == 1 {
                    head.set_last_wrap(true);
                    out.push(head);
                    break;
                }
                overflow.pop();
                overflow.set_last_wrap(true);
            }
            head.set_last_wrap(true);
            out.push(head);
            if overflow.last_wraps() && dist != 0 && overflow.len() < width {
                overflow.set_last_wrap(false);
                // A cursor in the part carried over goes with it to the
                // start of the next line.
                for (spot, flag) in [&mut t.cursor, &mut t.saved].into_iter().zip(&mut carried) {
                    if dist == spot.distance(t.rows) && spot.x >= cut {
                        spot.x -= cut;
                        spot.y += 1;
                        *flag = true;
                    }
                }
                carry = Some(overflow);
                break;
            }
            // Unlike the cursor, the saved cursor may leave the screen with
            // its line (it is put at the home position then).
            for (spot, keep_on_screen) in [(&mut t.cursor, true), (&mut t.saved, false)] {
                let d = spot.distance(t.rows);
                if (dist == d && spot.x < cut) || dist < d {
                    spot.y -= 1;
                    if keep_on_screen {
                        spot.y = spot.y.max(0);
                    }
                } else if dist == d {
                    spot.x -= cut;
                }
            }
            if dist < t.offset {
                t.offset += 1;
            }
            line = overflow;
        }
    }
}
