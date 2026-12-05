//! The primary screen's history: the newest lines are slots of
//! the primary screen's pool (uncompacted, "hot"), older ones are compacted
//! into pages of bytes ("cold").

use std::collections::VecDeque;
use std::sync::Arc;

use crate::cell::Cell;
use crate::codec;
use crate::extras::LineExtras;
use crate::line::{LineBuf, LineRef};
use crate::rows::Slots;

/// Settling leaves at most this many of the newest lines uncompacted.
pub(crate) const KEEP_HOT: usize = 32;

#[derive(Clone, Copy)]
struct Loc {
    page: u32,
    start: u32,
}

/// Compacted lines, oldest first, in pages of bytes.
/// A page of compacted lines: their records, and the hyperlink targets the
/// records name by number.
struct Page {
    bytes: Vec<u8>,
    links: Vec<Arc<str>>,
}

struct ColdLines {
    pages: VecDeque<Page>,
    first_page: u32,
    index: VecDeque<Loc>,
    /// A page takes records until it holds this many bytes.
    page_size: usize,
}

impl ColdLines {
    fn new(page_size: usize) -> ColdLines {
        ColdLines {
            pages: VecDeque::new(),
            first_page: 0,
            index: VecDeque::new(),
            page_size: page_size.max(1),
        }
    }

    fn len(&self) -> usize {
        self.index.len()
    }

    /// Compacts a line of `width` cells and adds it as the newest.
    fn push(&mut self, cells: &[Cell], width: usize, extras: Option<&LineExtras>, marks: u8) {
        if self
            .pages
            .back()
            .is_none_or(|p| p.bytes.len() >= self.page_size)
        {
            let bytes = Vec::with_capacity(self.page_size);
            self.pages.push_back(Page {
                bytes,
                links: Vec::new(),
            });
        }
        let page = self.first_page.wrapping_add(self.pages.len() as u32 - 1);
        let Some(last) = self.pages.back_mut() else {
            return;
        };
        let start = last.bytes.len() as u32;
        codec::pack(
            cells,
            width,
            extras,
            marks,
            &mut last.links,
            &mut last.bytes,
        );
        self.index.push_back(Loc { page, start });
    }

    fn line(&self, i: usize) -> LineRef<'_> {
        let loc = self.index[i];
        let page = &self.pages[loc.page.wrapping_sub(self.first_page) as usize];
        let end = match self.index.get(i + 1) {
            Some(next) if next.page == loc.page => next.start as usize,
            _ => page.bytes.len(),
        };
        LineRef::Packed {
            bytes: &page.bytes[loc.start as usize..end],
            links: &page.links,
        }
    }

    fn drop_front(&mut self) {
        let Some(loc) = self.index.pop_front() else {
            return;
        };
        let still_used = self.index.front().is_some_and(|next| next.page == loc.page);
        if !still_used {
            self.pages.pop_front();
            self.first_page = self.first_page.wrapping_add(1);
        }
    }

    fn pop_back(&mut self, out: &mut LineBuf, width: usize) {
        let Some(&loc) = self.index.back() else {
            return;
        };
        out.load(self.line(self.index.len() - 1), width);
        self.index.pop_back();
        if let Some(page) = self.pages.back_mut() {
            page.bytes.truncate(loc.start as usize);
            if page.bytes.is_empty() {
                self.pages.pop_back();
            }
        }
    }

    fn clear(&mut self) {
        self.pages.clear();
        self.index.clear();
    }

    /// Bytes held by compacted lines: the records, the link tables (with
    /// their targets, counted once per page) and the index.
    fn bytes(&self) -> usize {
        let pages: usize = self
            .pages
            .iter()
            .map(|p| {
                p.bytes.len()
                    + p.links
                        .iter()
                        .map(|l| l.len() + std::mem::size_of::<Arc<str>>())
                        .sum::<usize>()
            })
            .sum();
        pages + self.index.len() * std::mem::size_of::<Loc>()
    }
}

/// The history of the primary screen, oldest line first. The uncompacted
/// lines are slots of the primary screen's pool, which every method that
/// touches them is given.
pub(crate) struct History {
    limit: usize,
    /// The most rows kept uncompacted (the `flood_rows` knob, at least 1).
    hot_rows: usize,
    /// Uncompacted lines' slots, oldest first.
    hot: VecDeque<u32>,
    cold: ColdLines,
}

impl History {
    pub(crate) fn new(limit: usize, flood_rows: usize, page_size: usize) -> History {
        History {
            limit,
            hot_rows: flood_rows.max(1),
            hot: VecDeque::new(),
            cold: ColdLines::new(page_size),
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.cold.len() + self.hot.len()
    }

    pub(crate) fn limit(&self) -> usize {
        self.limit
    }

    /// Line `i`, counting from the oldest (0).
    pub(crate) fn line<'a>(&'a self, i: usize, slots: &'a Slots) -> LineRef<'a> {
        let cold = self.cold.len();
        if i < cold {
            self.cold.line(i)
        } else {
            slots.line(self.hot[i - cold])
        }
    }

    /// Adds the line in slot `id` as the newest (the slot now belongs to the
    /// history), dropping the oldest line when the history is full. With a
    /// limit of 0 the line is lost.
    pub(crate) fn push_slot(&mut self, id: u32, slots: &mut Slots) {
        if self.limit == 0 {
            slots.release(id);
            return;
        }
        if self.len() >= self.limit {
            self.drop_oldest(self.len() + 1 - self.limit, slots);
        }
        let most = self.hot_rows.min(slots.budget());
        while !self.hot.is_empty() && self.hot.len() >= most {
            self.compact_front(slots);
        }
        self.hot.push_back(id);
    }

    /// An empty history with the same limit and knobs.
    pub(crate) fn empty_like(&self) -> History {
        History::new(self.limit, self.hot_rows, self.cold.page_size)
    }

    /// Adds a line straight to compacted storage (reflow builds a new
    /// history this way, oldest first).
    pub(crate) fn push_packed(&mut self, line: &LineBuf) {
        debug_assert!(self.hot.is_empty());
        if self.limit == 0 {
            return;
        }
        if self.cold.len() >= self.limit {
            self.cold.drop_front();
        }
        self.cold.push(
            &line.cells,
            line.cells.len(),
            line.extras.as_deref(),
            line.marks,
        );
    }

    fn compact_front(&mut self, slots: &mut Slots) {
        let Some(id) = self.hot.pop_front() else {
            return;
        };
        if let LineRef::Cells {
            cells,
            extras,
            marks,
        } = slots.line(id)
        {
            self.cold.push(cells, slots.cols(), extras, marks);
        }
        slots.release(id);
    }

    fn drop_oldest(&mut self, n: usize, slots: &mut Slots) {
        for _ in 0..n {
            if self.cold.len() > 0 {
                self.cold.drop_front();
            } else if let Some(id) = self.hot.pop_front() {
                slots.release(id);
            } else {
                return;
            }
        }
    }

    /// Removes the newest line and gives its slot (a compacted line is
    /// unpacked into a new one).
    pub(crate) fn pop_newest(&mut self, slots: &mut Slots) -> Option<u32> {
        if let Some(id) = self.hot.pop_back() {
            return Some(id);
        }
        if self.cold.len() == 0 {
            return None;
        }
        let mut line = LineBuf::default();
        self.cold.pop_back(&mut line, slots.cols());
        Some(slots.put(line))
    }

    /// The newest line's cells (the stored ones), for the rare change output
    /// makes to history. A compacted newest line is unpacked
    /// first.
    pub(crate) fn newest_mut<'a>(&mut self, slots: &'a mut Slots) -> Option<&'a mut [Cell]> {
        if self.hot.is_empty() {
            let id = self.pop_newest(slots)?;
            self.hot.push_back(id);
        }
        let (cells, meta) = slots.parts_mut(*self.hot.back()?);
        Some(&mut cells[..meta.used])
    }

    pub(crate) fn clear(&mut self, slots: &mut Slots) {
        self.hot.drain(..).for_each(|id| slots.release(id));
        self.cold.clear();
    }

    pub(crate) fn set_limit(&mut self, limit: usize, slots: &mut Slots) {
        self.limit = limit;
        if self.len() > limit {
            self.drop_oldest(self.len() - limit, slots);
        }
    }

    pub(crate) fn unsettled(&self) -> bool {
        self.hot.len() > KEEP_HOT
    }

    /// Compacts up to `max` of the oldest uncompacted lines; returns whether
    /// more wait.
    pub(crate) fn compact(&mut self, max: usize, slots: &mut Slots) -> bool {
        for _ in 0..max {
            if !self.unsettled() {
                break;
            }
            self.compact_front(slots);
        }
        self.unsettled()
    }

    /// The uncompacted lines' slots, for moving them to fresh storage.
    pub(crate) fn hot_slots_mut(&mut self) -> impl Iterator<Item = &mut u32> {
        self.hot.iter_mut()
    }

    /// (lines, compacted lines, bytes of compacted lines).
    pub(crate) fn figures(&self) -> (usize, usize, usize) {
        (self.len(), self.cold.len(), self.cold.bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cell::Pen;

    fn push_text(h: &mut History, slots: &mut Slots, s: &str, marks: u8) {
        let pen = Pen::default();
        let cells = s.chars().map(|c| pen.cell(c)).collect();
        let id = slots.put(LineBuf {
            cells,
            extras: None,
            marks,
        });
        h.push_slot(id, slots);
    }

    fn text_of(line: LineRef<'_>, width: usize) -> String {
        line.walk(width)
            .map(|(c, _)| c.ch())
            .collect::<String>()
            .trim_end()
            .to_owned()
    }

    #[test]
    fn push_drop_and_compact_keep_lines_in_order() {
        for (rows, page) in [(1, 256), (3, 64), (usize::MAX, 65536)] {
            let mut slots = Slots::new(20);
            let mut h = History::new(50, rows, page);
            for i in 0..120 {
                push_text(&mut h, &mut slots, &format!("line {i}"), (i % 4) as u8);
            }
            assert_eq!(h.len(), 50);
            for i in 0..50 {
                assert_eq!(text_of(h.line(i, &slots), 20), format!("line {}", i + 70));
                assert_eq!(h.line(i, &slots).marks(), ((i + 70) % 4) as u8);
            }
            while h.compact(7, &mut slots) {}
            assert!(h.figures().1 + KEEP_HOT >= h.len());
            for i in 0..50 {
                assert_eq!(text_of(h.line(i, &slots), 20), format!("line {}", i + 70));
            }
            let last = h.pop_newest(&mut slots).map(|id| slots.take(id));
            assert_eq!(last.map(|l| l.cells.len()), Some(20));
            assert_eq!(h.len(), 49);
            h.set_limit(10, &mut slots);
            assert_eq!(text_of(h.line(0, &slots), 20), "line 109");
        }
    }

    #[test]
    fn pop_newest_reaches_compacted_lines() {
        let mut slots = Slots::new(8);
        let mut h = History::new(10, 1, 256);
        for i in 0..5 {
            push_text(&mut h, &mut slots, &format!("x{i}"), 0);
        }
        for i in (0..5).rev() {
            let id = h.pop_newest(&mut slots);
            assert_eq!(
                id.map(|id| text_of(slots.line(id), 8)),
                Some(format!("x{i}"))
            );
        }
        assert_eq!(h.len(), 0);
        assert_eq!(h.pop_newest(&mut slots), None);
        push_text(&mut h, &mut slots, "again", 0);
        assert_eq!(text_of(h.line(0, &slots), 8), "again");
    }
}
