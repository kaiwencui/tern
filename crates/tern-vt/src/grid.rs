//! A screen: `rows` lines, each a slot of a pool (`rows.rs`). Scrolling
//! permutes the slots; a line leaving the primary screen for the history
//! takes its slot along.

use crate::cell::Cell;
use crate::extras::LineExtras;
use crate::line::{LineBuf, LineRef};
use crate::rows::{SlotMeta, Slots};

pub(crate) struct Grid {
    pub(crate) slots: Slots,
    /// The slot of each screen line, top first, from `start` on: scrolling
    /// the whole screen up moves `start` along instead of every entry.
    order: Vec<u32>,
    start: usize,
}

/// How far the screen lines may move along `order` before they are moved
/// back to its front.
const SLIDE: usize = 256;

impl Grid {
    pub(crate) fn new(cols: usize, rows: usize) -> Grid {
        let mut slots = Slots::new(cols);
        let order = (0..rows).map(|_| slots.alloc()).collect();
        Grid {
            slots,
            order,
            start: 0,
        }
    }

    pub(crate) fn rows(&self) -> usize {
        self.order.len() - self.start
    }

    fn lines(&self) -> &[u32] {
        &self.order[self.start..]
    }

    fn lines_mut(&mut self) -> &mut [u32] {
        &mut self.order[self.start..]
    }

    pub(crate) fn line(&self, y: usize) -> LineRef<'_> {
        self.slots.line(self.lines()[y])
    }

    pub(crate) fn row(&mut self, y: usize) -> Row<'_> {
        let id = self.lines()[y];
        let (cells, meta) = self.slots.parts_mut(id);
        Row { cells, meta }
    }

    /// The slot of screen line `y`.
    pub(crate) fn slot(&self, y: usize) -> u32 {
        self.lines()[y]
    }

    /// Gives screen line `y` the slot `id` (its old slot now belongs to the
    /// caller).
    pub(crate) fn set_slot(&mut self, y: usize, id: u32) {
        self.lines_mut()[y] = id;
    }

    /// Moves the screen lines back to the front of `order`.
    fn settle(&mut self) {
        if self.start > 0 {
            self.order.drain(..self.start);
            self.start = 0;
        }
    }

    /// The slots of the screen lines, top first.
    pub(crate) fn order_mut(&mut self) -> &mut Vec<u32> {
        self.settle();
        &mut self.order
    }

    /// The pool and the screen lines' slots together.
    pub(crate) fn slots_and_order(&mut self) -> (&mut Slots, &mut Vec<u32>) {
        self.settle();
        (&mut self.slots, &mut self.order)
    }

    /// Lines `top..=bottom` move up by `n`: the top `n` come back at the
    /// bottom (the caller resets them).
    pub(crate) fn rotate_up(&mut self, top: usize, bottom: usize, n: usize) {
        if top == 0 && bottom + 1 == self.rows() && n == 1 {
            // The whole screen, as a line feed at the bottom moves it.
            let first = self.order[self.start];
            self.order.push(first);
            self.start += 1;
            if self.start >= SLIDE {
                self.settle();
            }
            return;
        }
        let lines = &mut self.lines_mut()[top..=bottom];
        if n == 1 {
            // One shift instead of the general rotation's three copies.
            let first = lines[0];
            lines.copy_within(1.., 0);
            lines[lines.len() - 1] = first;
        } else {
            lines.rotate_left(n);
        }
    }

    /// Lines `top..=bottom` move down by `n`.
    pub(crate) fn rotate_down(&mut self, top: usize, bottom: usize, n: usize) {
        self.lines_mut()[top..=bottom].rotate_right(n);
    }

    /// Erases every line of the screen to `blank`, marks and extras included.
    pub(crate) fn clear(&mut self, blank: Cell) {
        for y in 0..self.rows() {
            self.row(y).reset(blank);
        }
    }

    /// A screen of `lines` (`cols` cells each).
    pub(crate) fn rebuild(cols: usize, lines: impl IntoIterator<Item = LineBuf>) -> Grid {
        let mut slots = Slots::new(cols);
        let order = lines.into_iter().map(|line| slots.put(line)).collect();
        Grid {
            slots,
            order,
            start: 0,
        }
    }

    /// Takes every line out as buffers, top first.
    pub(crate) fn into_lines(mut self) -> Vec<LineBuf> {
        self.settle();
        let order = std::mem::take(&mut self.order);
        order.into_iter().map(|id| self.slots.take(id)).collect()
    }
}

/// One line of a screen, for changing it.
pub(crate) struct Row<'a> {
    cells: &'a mut [Cell],
    meta: &'a mut SlotMeta,
}

impl Row<'_> {
    pub(crate) fn width(&self) -> usize {
        self.cells.len()
    }

    pub(crate) fn get(&self, x: usize) -> Cell {
        if x < self.meta.used {
            self.cells[x]
        } else {
            Cell::DEFAULT
        }
    }

    /// Makes the cells before `end` real, filling the stale part with
    /// default cells.
    pub(crate) fn reach(&mut self, end: usize) {
        let used = self.meta.used;
        if end > used {
            self.cells[used..end].fill(Cell::DEFAULT);
            self.meta.used = end;
        }
    }

    /// Whether overwriting the cells from column `x` on needs no fix-up and
    /// replaces no extras: no cell of the line has a wide-character role or
    /// extras, or the cells from `x` on are all default.
    pub(crate) fn plain_from(&self, x: usize) -> bool {
        #[cfg(test)]
        if crate::test_support::slow_paths() {
            return false;
        }
        x >= self.meta.used || (!self.meta.roles && self.meta.extras.is_none())
    }

    /// Whether the cells from column `x` on are stale (default cells whose
    /// storage is never read).
    pub(crate) fn stale_from(&self, x: usize) -> bool {
        x >= self.meta.used
    }

    /// The cells `x..x + n`, for the caller to overwrite every one of them
    /// (their old contents are not made real); `roles` when some of the new
    /// cells have a wide-character role.
    pub(crate) fn overwrite(&mut self, x: usize, n: usize, roles: bool) -> &mut [Cell] {
        let used = self.meta.used;
        if x > used {
            self.cells[used..x].fill(Cell::DEFAULT);
        }
        self.meta.used = used.max(x + n);
        self.meta.roles |= roles;
        &mut self.cells[x..x + n]
    }

    /// Writes a run of cells from column `x`: `write` gets the cells
    /// `x..` (their old contents are stale beyond the stored ones) and
    /// returns how many it wrote and whether any has a wide-character role.
    /// Only for writes that need no fix-up (see `plain_from`).
    pub(crate) fn write_run(&mut self, x: usize, write: impl FnOnce(&mut [Cell]) -> (usize, bool)) {
        let used = self.meta.used;
        if x > used {
            self.cells[used..x].fill(Cell::DEFAULT);
        }
        let (n, roles) = write(&mut self.cells[x..]);
        self.meta.used = used.max(x + n);
        self.meta.roles |= roles;
    }

    /// Stores a cell as it is, leaving the extras alone.
    pub(crate) fn set(&mut self, x: usize, cell: Cell) {
        self.reach(x + 1);
        self.meta.roles |= cell.has_role();
        self.cells[x] = cell;
    }

    /// Fills `from..to` with `cell` and drops those cells' extras.
    pub(crate) fn fill(&mut self, from: usize, to: usize, cell: Cell) {
        if from >= to {
            return;
        }
        self.drop_extras(from, to);
        if cell == Cell::DEFAULT && to >= self.meta.used {
            self.meta.used = self.meta.used.min(from);
            return;
        }
        self.meta.roles |= cell.has_role();
        self.reach(to);
        self.cells[from..to].fill(cell);
    }

    /// The whole line erased to `blank`, its marks and extras gone.
    pub(crate) fn reset(&mut self, blank: Cell) {
        self.meta.extras = None;
        self.meta.marks = 0;
        self.meta.used = 0;
        self.meta.roles = false;
        if blank != Cell::DEFAULT {
            let w = self.width();
            self.reach(w);
            self.cells.fill(blank);
        }
    }

    pub(crate) fn marks(&self) -> u8 {
        self.meta.marks
    }

    pub(crate) fn set_marks(&mut self, marks: u8) {
        self.meta.marks = marks;
    }

    pub(crate) fn extras_mut(&mut self) -> &mut LineExtras {
        self.meta.extras.get_or_insert_with(LineExtras::new)
    }

    /// Drops the extras of columns `from..to`.
    pub(crate) fn drop_extras(&mut self, from: usize, to: usize) {
        if let Some(x) = &mut self.meta.extras {
            x.remove_range(from, to);
            if x.is_empty() {
                self.meta.extras = None;
            }
        }
    }

    /// Rotates the cells `from..` by `delta` columns (positive: right),
    /// with their extras: the cells pushed off one end come back at the
    /// other (insert mode shows them under the cursor).
    pub(crate) fn rotate(&mut self, from: usize, delta: isize) {
        let w = self.width();
        let span = w - from;
        if span == 0 {
            return;
        }
        let d = delta.rem_euclid(span as isize) as usize;
        if d == 0 {
            return;
        }
        self.reach(w);
        self.cells[from..].rotate_right(d);
        if let Some(x) = &mut self.meta.extras {
            x.rotate(from, d, w);
        }
    }

    /// A wide character cut by the boundary before column `x` (its head at
    /// `x - 1`, its right half at `x`) loses both halves' roles: the head
    /// becomes a plain space with its style, the right half an ordinary
    /// space (as erasing and inserting do it).
    pub(crate) fn cut(&mut self, x: usize) {
        if x == 0 || x >= self.width() || !self.get(x).is_tail() || !self.get(x - 1).is_wide() {
            return;
        }
        self.plain(x - 1);
        self.plain(x);
    }

    /// The cell at `x` becomes a plain space keeping its style.
    pub(crate) fn plain(&mut self, x: usize) {
        let c = self.get(x);
        if c.has_zw() {
            self.drop_zero_width(x);
        }
        self.set(x, c.as_plain_space());
    }

    /// Drops the zero-width characters of the cell at `x` (its flag is the
    /// caller's to clear).
    pub(crate) fn drop_zero_width(&mut self, x: usize) {
        if let Some(e) = &mut self.meta.extras {
            e.clear_zw(x);
            if e.is_empty() {
                self.meta.extras = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cell::Pen;

    fn text(g: &Grid, y: usize) -> String {
        g.line(y)
            .walk(g.slots.cols())
            .map(|(c, _)| c.ch())
            .collect()
    }

    #[test]
    fn rows_fill_lazily_and_rotate() {
        let mut g = Grid::new(4, 3);
        let pen = Pen::default();
        g.row(0).set(2, pen.cell('x'));
        assert_eq!(text(&g, 0), "  x ");
        g.rotate_up(0, 2, 1);
        assert_eq!(text(&g, 2), "  x ");
        g.row(2).reset(Cell::DEFAULT);
        assert_eq!(text(&g, 2), "    ");
        g.row(1).set(3, pen.cell('y'));
        g.rotate_down(0, 2, 1);
        assert_eq!(text(&g, 2), "   y");
    }

    #[test]
    fn whole_screen_rotations_slide_and_settle() {
        let mut g = Grid::new(4, 5);
        let mut model: Vec<u32> = (0..5).map(|y| g.slot(y)).collect();
        for i in 0..3 * SLIDE + 7 {
            match i % 5 {
                0 => {
                    g.rotate_up(1, 3, 1);
                    model[1..=3].rotate_left(1);
                }
                1 => {
                    g.rotate_down(0, 4, 2);
                    model.rotate_right(2);
                }
                _ => {
                    g.rotate_up(0, 4, 1);
                    model.rotate_left(1);
                }
            }
            assert_eq!(g.rows(), 5);
            assert!((0..5).map(|y| g.slot(y)).eq(model.iter().copied()));
        }
        assert_eq!(*g.order_mut(), model);
        g.rotate_up(0, 4, 1);
        model.rotate_left(1);
        let (_, order) = g.slots_and_order();
        assert_eq!(*order, model);
    }

    /// The zero-width characters of cell `x` of screen line `y`.
    fn zw(g: &Grid, y: usize, x: usize) -> String {
        g.line(y)
            .walk(6)
            .nth(x)
            .map(|(_, zw)| zw.to_owned())
            .unwrap_or_default()
    }

    #[test]
    fn rotating_moves_cells_and_extras() {
        let mut g = Grid::new(6, 1);
        let pen = Pen::default();
        for (x, c) in "abcdef".chars().enumerate() {
            g.row(0).set(x, pen.cell(c));
        }
        g.row(0).extras_mut().entry(4).zw.push('\u{301}');
        let e = g.row(0).get(4);
        g.row(0).set(
            4,
            Cell {
                fg: e.fg | crate::cell::ZERO_WIDTH,
                ..e
            },
        );
        g.row(0).rotate(2, 2);
        assert_eq!(text(&g, 0), "abefcd");
        assert_eq!(zw(&g, 0, 2), "\u{301}");
        g.row(0).rotate(1, -2);
        assert_eq!(text(&g, 0), "afcdbe");
        assert_eq!(zw(&g, 0, 5), "\u{301}");
    }
}
