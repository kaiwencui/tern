//! Read access to one line, wherever it is stored: a screen row, an
//! uncompacted history row (cells), or a compacted history line (bytes).

use std::sync::Arc;

use crate::cell::Cell;
use crate::codec::{self, PackedWalk};
use crate::extras::{Extra, LineExtras};

/// Prompt marks of a line.
pub(crate) const MARK_PROMPT: u8 = 1;
pub(crate) const MARK_OUTPUT: u8 = 2;
/// OSC 133;D. If output ended mid-line, its last cell carries OUTPUT_END.
pub(crate) const MARK_FINISHED: u8 = 4;

/// A line, borrowed. Cells past the stored ones are default cells.
#[derive(Clone, Copy)]
pub(crate) enum LineRef<'a> {
    Cells {
        cells: &'a [Cell],
        extras: Option<&'a LineExtras>,
        marks: u8,
    },
    /// A compacted line's record and its page's hyperlink table.
    Packed {
        bytes: &'a [u8],
        links: &'a [Arc<str>],
    },
}

impl<'a> LineRef<'a> {
    pub(crate) fn marks(self) -> u8 {
        match self {
            LineRef::Cells { marks, .. } => marks,
            LineRef::Packed { bytes, .. } => codec::marks(bytes),
        }
    }

    /// Whether the line's last cell carries the soft-wrap flag.
    pub(crate) fn wrapped(self, width: usize) -> bool {
        match self {
            LineRef::Cells { cells, .. } => cells.get(width - 1).is_some_and(|c| c.wraps()),
            LineRef::Packed { bytes, .. } => codec::wrapped(bytes),
        }
    }

    /// The line's `width` cells, each with its zero-width characters.
    pub(crate) fn walk(self, width: usize) -> Walk<'a> {
        match self {
            LineRef::Cells { cells, extras, .. } => Walk::Cells {
                cells: &cells[..cells.len().min(width)],
                extras: extras.map_or(&[], |x| x.entries()),
                at: 0,
                next_extra: 0,
                width,
            },
            LineRef::Packed { bytes, .. } => Walk::Packed(PackedWalk::new(bytes, width)),
        }
    }

    /// The hyperlink target of the cell at column `x`.
    pub(crate) fn link_at(self, x: usize) -> Option<&'a str> {
        match self {
            LineRef::Cells { cells, extras, .. } => {
                if !cells.get(x)?.linked() {
                    return None;
                }
                extras?.get(x)?.link.as_deref()
            }
            LineRef::Packed { bytes, links } => codec::link_at(bytes, links, x),
        }
    }
}

/// The cells of a [LineRef], left to right.
pub(crate) enum Walk<'a> {
    Cells {
        cells: &'a [Cell],
        extras: &'a [Extra],
        at: usize,
        next_extra: usize,
        width: usize,
    },
    Packed(PackedWalk<'a>),
}

impl<'a> Walk<'a> {
    /// Cells not yet returned.
    pub(crate) fn remaining(&self) -> usize {
        match self {
            Walk::Cells { at, width, .. } => width - at,
            Walk::Packed(p) => p.remaining(),
        }
    }
}

impl<'a> Iterator for Walk<'a> {
    type Item = (Cell, &'a str);

    #[inline]
    fn next(&mut self) -> Option<(Cell, &'a str)> {
        match self {
            Walk::Cells {
                cells,
                extras,
                at,
                next_extra,
                width,
            } => {
                let x = *at;
                if x >= *width {
                    return None;
                }
                *at = x + 1;
                let Some(&cell) = cells.get(x) else {
                    return Some((Cell::DEFAULT, ""));
                };
                if !cell.has_zw() {
                    return Some((cell, ""));
                }
                while let Some(e) = extras.get(*next_extra) {
                    if e.col as usize >= x {
                        break;
                    }
                    *next_extra += 1;
                }
                let zw = match extras.get(*next_extra) {
                    Some(e) if e.col as usize == x => e.zw.as_str(),
                    _ => "",
                };
                Some((cell, zw))
            }
            Walk::Packed(p) => p.next(),
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let n = self.remaining();
        (n, Some(n))
    }
}

/// A line copied out as cells, for the operations that need random access
/// or rewrite lines (word bounds, reflow).
#[derive(Clone, Debug, Default)]
pub(crate) struct LineBuf {
    pub(crate) cells: Vec<Cell>,
    pub(crate) extras: Option<Box<LineExtras>>,
    pub(crate) marks: u8,
}

impl LineBuf {
    /// Fills `self` with `line`'s cells (exactly `width` of them).
    pub(crate) fn load(&mut self, line: LineRef<'_>, width: usize) {
        self.cells.clear();
        self.extras = None;
        self.marks = line.marks();
        match line {
            LineRef::Cells { cells, extras, .. } => {
                self.cells
                    .extend_from_slice(&cells[..cells.len().min(width)]);
                self.cells.resize(width, Cell::DEFAULT);
                if let Some(x) = extras.filter(|x| !x.is_empty()) {
                    self.extras = Some(Box::new(x.clone()));
                }
            }
            LineRef::Packed { bytes, links } => codec::unpack(bytes, links, width, self),
        }
    }

    pub(crate) fn zw(&self, x: usize) -> &str {
        match &self.extras {
            Some(e) if self.cells[x].has_zw() => e.get(x).map_or("", |e| e.zw.as_str()),
            _ => "",
        }
    }

    pub(crate) fn extras_mut(&mut self) -> &mut LineExtras {
        self.extras.get_or_insert_with(LineExtras::new)
    }
}
