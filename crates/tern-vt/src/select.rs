//! Selection: its ends, the span it covers, its text, and how
//! it follows lines that move.

use crate::line::LineBuf;
use crate::term::Term;
use crate::{GridPos, Half, SelectMode, Span, ViewPoint};

/// One end of a selection: a line (0 at the top of the screen, negative in
/// the history), a column and a side.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct End {
    pub(crate) line: i32,
    pub(crate) col: usize,
    pub(crate) half: Half,
}

impl End {
    fn pos(self) -> (i32, usize) {
        (self.line, self.col)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Selection {
    pub(crate) kind: SelectMode,
    pub(crate) fixed: End,
    pub(crate) moving: End,
}

impl Selection {
    /// The ends in text order (the fixed end first when they are equal),
    /// and whether the fixed end is the earlier.
    fn ordered(&self) -> (End, End, bool) {
        if self.moving.pos() < self.fixed.pos() {
            (self.moving, self.fixed, false)
        } else {
            (self.fixed, self.moving, true)
        }
    }

    pub(crate) fn min_line(&self) -> i32 {
        self.fixed.line.min(self.moving.line)
    }

    pub(crate) fn max_line(&self) -> i32 {
        self.fixed.line.max(self.moving.line)
    }

    /// Whether the selection is empty; only the ends are looked at.
    pub(crate) fn is_empty(&self) -> bool {
        let (a, b, _) = self.ordered();
        empty(self.kind, a, b)
    }
}

fn empty(kind: SelectMode, a: End, b: End) -> bool {
    match kind {
        SelectMode::Characters => {
            a == b
                || (a.half == Half::RightHalf
                    && b.half == Half::LeftHalf
                    && a.line == b.line
                    && b.col == a.col + 1)
        }
        SelectMode::Rectangle => {
            let (l, r) = if a.col <= b.col { (a, b) } else { (b, a) };
            (a.col == b.col && a.half == b.half)
                || (r.col == l.col + 1 && l.half == Half::RightHalf && r.half == Half::LeftHalf)
                || {
                    let (from, to) = rect_columns(a, b);
                    from > to
                }
        }
        SelectMode::Words | SelectMode::WholeLines => false,
    }
}

/// The first and last column of a block selection with ends `a` and `b`
/// (in text order): each end's column, moved inwards when the pointer is
/// on the outer half of its cell. When they cross, no column is selected.
fn rect_columns(mut a: End, mut b: End) -> (usize, usize) {
    if a.col > b.col {
        (a.col, a.half, b.col, b.half) = (b.col, b.half, a.col, a.half);
    }
    if b.half == Half::LeftHalf && b.col > 0 && b.pos() != a.pos() {
        b.col -= 1;
    }
    if a.half == Half::RightHalf && a.pos() != b.pos() {
        a.col += 1;
    }
    (a.col, b.col)
}

/// What copying carries from one row to the next of a line.
#[derive(Default)]
struct Copying {
    /// A tab came last: the spaces it passed over may go on into this row.
    after_tab: bool,
    /// Where in the text the current line began.
    line_start: usize,
}

/// How much of a line counts as text: the width when the line is wrapped,
/// else one past the last cell with a character other than a space or
/// with zero-width characters.
pub(crate) fn text_length(buf: &LineBuf) -> usize {
    let w = buf.cells.len();
    if buf.cells.last().is_some_and(|c| c.wraps()) {
        return w;
    }
    buf.cells
        .iter()
        .rposition(|c| c.ch() != ' ' || c.has_zw())
        .map_or(0, |i| i + 1)
}

impl Term {
    /// The selection end for a point the app gives.
    fn end_at(&self, at: ViewPoint) -> End {
        let last_col = self.cols - 1;
        let (row, col, half) = if at.y < 0 {
            (0, 0, Half::LeftHalf)
        } else if at.y as usize >= self.rows {
            (self.rows - 1, last_col, Half::RightHalf)
        } else {
            (at.y as usize, at.x.min(last_col), at.half)
        };
        End {
            line: row as i32 - self.view_offset() as i32,
            col,
            half,
        }
    }

    pub(crate) fn begin_selection(&mut self, at: ViewPoint, kind: SelectMode) {
        let end = self.end_at(at);
        self.selection = Some(Selection {
            kind,
            fixed: end,
            moving: end,
        });
    }

    pub(crate) fn extend_selection(&mut self, to: ViewPoint) {
        let end = self.end_at(to);
        if let Some(s) = &mut self.selection {
            s.moving = end;
        }
    }

    pub(crate) fn select_cells(&mut self, from: GridPos, to: GridPos) {
        self.selection = Some(Selection {
            kind: SelectMode::Characters,
            fixed: End {
                line: from.y,
                col: from.x,
                half: Half::LeftHalf,
            },
            moving: End {
                line: to.y,
                col: to.x,
                half: Half::RightHalf,
            },
        });
    }

    pub(crate) fn select_everything(&mut self) {
        self.select_cells(
            GridPos {
                y: self.oldest_line(),
                x: 0,
            },
            GridPos {
                y: self.last_line(),
                x: self.cols - 1,
            },
        );
    }

    /// Drops the selection if a line in `lo..=hi` lies between its ends.
    pub(crate) fn drop_selection_touching(&mut self, lo: i32, hi: i32) {
        if self
            .selection
            .as_ref()
            .is_some_and(|s| lo <= s.max_line() && s.min_line() <= hi)
        {
            self.selection = None;
        }
    }

    /// Lines `top..bottom` moved up by `d` (down when negative): ends on
    /// them follow, an end that leaves the range is clamped to its edge, and
    /// a selection whose lines all leave is dropped. A `top` of `i32::MIN`
    /// includes the history.
    pub(crate) fn move_selection(&mut self, top: i32, bottom: i32, d: i32) {
        let last = self.last_line();
        let Some(s) = &mut self.selection else { return };
        let in_range = |line: i32| line >= top && line < bottom;
        let (mut a, mut b, fixed_first) = s.ordered();
        let block = s.kind == SelectMode::Rectangle;
        let b_original = b.line;
        if in_range(a.line) {
            a.line = (a.line - d).min(last);
            if a.line >= bottom && b_original < bottom {
                self.selection = None;
                return;
            }
            if a.line < top {
                a.line = top;
                if !block {
                    a.col = 0;
                    a.half = Half::LeftHalf;
                }
            }
        }
        if in_range(b_original) {
            b.line = (b.line - d).min(last);
            if b.line < a.line {
                self.selection = None;
                return;
            }
            if b.line >= bottom {
                b.line = bottom - 1;
                if !block {
                    b.col = self.cols - 1;
                    b.half = Half::RightHalf;
                }
            }
        }
        if fixed_first {
            (s.fixed, s.moving) = (a, b);
        } else {
            (s.moving, s.fixed) = (a, b);
        }
    }

    /// Clamps an end into the existing lines.
    fn clamp_end(&self, e: End) -> End {
        if e.line < self.oldest_line() {
            End {
                line: self.oldest_line(),
                col: 0,
                half: e.half,
            }
        } else if e.line > self.last_line() {
            End {
                line: self.last_line(),
                col: self.cols - 1,
                half: e.half,
            }
        } else {
            End {
                col: e.col.min(self.cols - 1),
                ..e
            }
        }
    }

    /// The cell before (line, col) in text order.
    fn cell_before(&self, line: i32, col: usize) -> (i32, usize) {
        if col == 0 {
            (line - 1, self.cols - 1)
        } else {
            (line, col - 1)
        }
    }

    pub(crate) fn cell_after(&self, line: i32, col: usize) -> (i32, usize) {
        if col + 1 >= self.cols {
            (line + 1, 0)
        } else {
            (line, col + 1)
        }
    }

    pub(crate) fn line_wrapped(&self, line: i32) -> bool {
        self.line(line).is_some_and(|l| l.wrapped(self.cols))
    }

    /// The selected span.
    pub(crate) fn selection_span(&self) -> Option<Span> {
        let s = self.selection.as_ref()?;
        let (a, b, _) = s.ordered();
        // Emptiness looks at the ends as stored, before clamping.
        if empty(s.kind, a, b) || b.line < self.oldest_line() {
            return None;
        }
        let (mut a, mut b) = (self.clamp_end(a), self.clamp_end(b));
        let pos = |line: i32, col: usize| GridPos { y: line, x: col };
        match s.kind {
            SelectMode::Characters => {
                if b.half == Half::LeftHalf && b.pos() != a.pos() {
                    (b.line, b.col) = self.cell_before(b.line, b.col);
                }
                if a.half == Half::RightHalf && a.pos() != b.pos() {
                    (a.line, a.col) = self.cell_after(a.line, a.col);
                }
                Some(Span {
                    from: pos(a.line, a.col),
                    to: pos(b.line, b.col),
                    rect: false,
                })
            }
            SelectMode::Rectangle => {
                let (from, to) = rect_columns(a, b);
                if from > to {
                    return None;
                }
                Some(Span {
                    from: pos(a.line, from),
                    to: pos(b.line, to),
                    rect: true,
                })
            }
            SelectMode::Words => {
                if a.pos() == b.pos()
                    && let Some(other) = self.matching_bracket(a.line, a.col)
                {
                    let (from, to) = if other < a.pos() {
                        (other, a.pos())
                    } else {
                        (a.pos(), other)
                    };
                    return Some(Span {
                        from: pos(from.0, from.1),
                        to: pos(to.0, to.1),
                        rect: false,
                    });
                }
                let from = self.word_start(a.line, a.col);
                let to = self.word_end(b.line, b.col);
                Some(Span {
                    from: pos(from.0, from.1),
                    to: pos(to.0, to.1),
                    rect: false,
                })
            }
            SelectMode::WholeLines => {
                let mut first = a.line;
                while first > self.oldest_line() && self.line_wrapped(first - 1) {
                    first -= 1;
                }
                let mut last = b.line;
                while last < self.last_line() && self.line_wrapped(last) {
                    last += 1;
                }
                Some(Span {
                    from: pos(first, 0),
                    to: pos(last, self.cols - 1),
                    rect: false,
                })
            }
        }
    }

    /// The selected text.
    pub(crate) fn selection_text(&self) -> Option<String> {
        let kind = self.selection.as_ref()?.kind;
        let span = self.selection_span()?;
        let mut out = String::new();
        let mut buf = LineBuf::default();
        let w = self.cols;
        let (from, to) = (span.from, span.to);
        let mut state = Copying::default();
        for line in from.y..=to.y {
            let line_ref = self.line(line)?;
            buf.load(line_ref, w);
            if span.rect {
                let mut piece = String::new();
                let joining = line == to.y || from.x != 0;
                let mut fresh = Copying::default();
                self.line_text(
                    &buf,
                    line,
                    from.x..to.x + 1,
                    joining,
                    &mut fresh,
                    &mut piece,
                );
                out.push_str(piece.trim_end());
                if line != to.y {
                    out.push('\n');
                }
            } else {
                let a = if line == from.y { from.x } else { 0 };
                let b = if line == to.y { to.x + 1 } else { w };
                self.line_text(&buf, line, a..b, line == to.y, &mut state, &mut out);
            }
        }
        if !span.rect {
            if out.ends_with('\n') {
                out.pop();
            }
            if kind == SelectMode::WholeLines {
                out.push('\n');
            }
        }
        (!out.is_empty()).then_some(out)
    }

    /// "Line text" of columns `cols` (`a..b`) of a line, appended to
    /// `out`, carrying `state` from the row before.
    fn line_text(
        &self,
        buf: &LineBuf,
        line: i32,
        cols: std::ops::Range<usize>,
        joining: bool,
        state: &mut Copying,
        out: &mut String,
    ) {
        let (a, b) = (cols.start, cols.end);
        let w = buf.cells.len();
        let n = b.min(text_length(buf));
        let mut start = a;
        if 0 < a && a < w && buf.cells[a].is_tail() {
            start = a - 1;
        }
        for x in start..n {
            let cell = buf.cells[x];
            let ch = cell.ch();
            if state.after_tab {
                if cell.is_tab_fill() {
                    continue;
                }
                state.after_tab = false;
            }
            if cell.is_filler() {
                continue;
            }
            out.push(ch);
            out.push_str(buf.zw(x));
            state.after_tab = ch == '\t';
        }
        if n == w
            && n > 0
            && line < self.last_line()
            && joining
            && buf.cells[n - 1].is_padding()
            && let Some((first, _)) = self.line(line + 1).and_then(|l| l.walk(w).next())
        {
            out.push(first.ch());
        }
        // The row's own cells decide whether its line ends here (a row of
        // cells copy leaves out still runs on into the next).
        if b == w && (n == 0 || !buf.cells[n - 1].wraps()) {
            // Spaces at the end of a line are left out, also where they end
            // a wrapped row and nothing follows them.
            let end = state.line_start.max(out.trim_end_matches(' ').len());
            out.truncate(end);
            out.push('\n');
            *state = Copying {
                after_tab: false,
                line_start: out.len(),
            };
        }
    }
}
