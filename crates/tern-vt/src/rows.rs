//! A pool of line slots: fixed-width rows of cells in chunks, each with its
//! own record. A screen names its lines by slot, and so does the
//! uncompacted history of the primary screen, so a line that scrolls off
//! the screen into the history changes owner without being copied.

use crate::cell::Cell;
use crate::extras::LineExtras;
use crate::line::{LineBuf, LineRef};
use crate::pages::CellBlock;

/// Roughly how many bytes of cells a chunk holds: a mapping of its own,
/// large enough that mapping and unmapping them is rare.
const CHUNK_BYTES: usize = 1 << 20;
/// Uncompacted history never takes more than this: 40 MiB,
/// less room for the slot records and a chunk being filled.
const HOT_BUDGET_BYTES: usize = 38 << 20;

/// The record of one slot.
#[derive(Default)]
pub(crate) struct SlotMeta {
    /// Cells at `used..` are default cells; their storage is stale and is
    /// never read.
    pub(crate) used: usize,
    pub(crate) extras: Option<Box<LineExtras>>,
    pub(crate) marks: u8,
    /// Some cell may have a wide-character role (kept conservatively: set
    /// when such a cell is stored, cleared when the line is reset).
    pub(crate) roles: bool,
}

pub(crate) struct Slots {
    cols: usize,
    /// Slots per chunk: `1 << chunk_shift` (a power of two, so that finding
    /// a slot needs no division).
    chunk_shift: u32,
    per_chunk: usize,
    /// How many slots fit in the memory budget for uncompacted history.
    budget: usize,
    /// Mapped from the system and unmapped when dropped (`pages.rs`), so
    /// that what is given back really goes. A slot's cells past its `used`
    /// are stale (zero bits in a fresh chunk) and never read.
    chunks: Vec<CellBlock>,
    meta: Vec<SlotMeta>,
    free: Vec<u32>,
}

impl Slots {
    pub(crate) fn new(cols: usize) -> Slots {
        let row_bytes = cols * std::mem::size_of::<Cell>();
        let chunk_shift = (CHUNK_BYTES / row_bytes).max(1).ilog2();
        let budget = (HOT_BUDGET_BYTES / row_bytes).max(1);
        Slots {
            cols,
            chunk_shift,
            per_chunk: 1 << chunk_shift,
            budget,
            chunks: Vec::new(),
            meta: Vec::new(),
            free: Vec::new(),
        }
    }

    pub(crate) fn cols(&self) -> usize {
        self.cols
    }

    /// How many history lines may stay uncompacted in this pool.
    pub(crate) fn budget(&self) -> usize {
        self.budget
    }

    /// Slots in use.
    pub(crate) fn live(&self) -> usize {
        self.meta.len() - self.free.len()
    }

    /// A slot holding an empty line (all default cells, no marks).
    pub(crate) fn alloc(&mut self) -> u32 {
        if let Some(id) = self.free.pop() {
            // `release` reset the record.
            return id;
        }
        let id = self.meta.len();
        if id >> self.chunk_shift == self.chunks.len() {
            self.chunks.push(CellBlock::new(self.per_chunk * self.cols));
        }
        self.meta.push(SlotMeta::default());
        id as u32
    }

    /// Gives a slot back to the pool (its rare data goes at once).
    pub(crate) fn release(&mut self, id: u32) {
        self.meta[id as usize] = SlotMeta::default();
        self.free.push(id);
    }

    fn span(&self, id: u32) -> (usize, usize) {
        let id = id as usize;
        (
            id >> self.chunk_shift,
            (id & (self.per_chunk - 1)) * self.cols,
        )
    }

    pub(crate) fn line(&self, id: u32) -> LineRef<'_> {
        let (chunk, start) = self.span(id);
        let meta = &self.meta[id as usize];
        LineRef::Cells {
            cells: &self.chunks[chunk].cells()[start..start + meta.used],
            extras: meta.extras.as_deref(),
            marks: meta.marks,
        }
    }

    /// The slot's cells (all of them) and record, for changing the line.
    pub(crate) fn parts_mut(&mut self, id: u32) -> (&mut [Cell], &mut SlotMeta) {
        let (chunk, start) = self.span(id);
        (
            &mut self.chunks[chunk].cells_mut()[start..start + self.cols],
            &mut self.meta[id as usize],
        )
    }

    /// A slot holding `line` (its cells beyond the width are not kept).
    pub(crate) fn put(&mut self, line: LineBuf) -> u32 {
        let id = self.alloc();
        let width = self.cols;
        let (cells, meta) = self.parts_mut(id);
        let n = line.cells.len().min(width);
        cells[..n].copy_from_slice(&line.cells[..n]);
        meta.used = line.cells[..n]
            .iter()
            .rposition(|&c| c != Cell::DEFAULT)
            .map_or(0, |i| i + 1);
        meta.roles = line.cells[..n].iter().any(|c| c.has_role());
        meta.extras = line.extras.filter(|x| !x.is_empty());
        meta.marks = line.marks;
        id
    }

    /// Takes a slot's line out as a buffer of the full width, releasing it.
    pub(crate) fn take(&mut self, id: u32) -> LineBuf {
        let extras = self.meta[id as usize].extras.take();
        let mut buf = LineBuf::default();
        buf.load(self.line(id), self.cols);
        buf.extras = extras;
        self.release(id);
        buf
    }

    /// Bytes of cell storage held.
    pub(crate) fn held_bytes(&self) -> usize {
        self.chunks.iter().map(CellBlock::bytes).sum()
    }

    /// How many slots hold rare data (each one entry of
    /// `rare_cell_data_live`).
    #[cfg(test)]
    pub(crate) fn extras_held(&self) -> usize {
        self.meta.iter().filter(|m| m.extras.is_some()).count()
    }

    /// Whether many more slots are held than used (after a flood).
    pub(crate) fn mostly_free(&self) -> bool {
        self.free.len() > self.per_chunk.max(self.live())
    }

    /// Moves the slots `ids` (each replaced by its new number) into fresh
    /// storage and gives everything else back to the system (the old chunks
    /// are unmapped as they drop).
    pub(crate) fn repack<'a>(&mut self, ids: impl Iterator<Item = &'a mut u32>) {
        let mut fresh = Slots::new(self.cols);
        for id in ids {
            let (cells, meta) = self.parts_mut(*id);
            let meta = std::mem::take(meta);
            let new = fresh.alloc();
            let (to, to_meta) = fresh.parts_mut(new);
            to[..meta.used].copy_from_slice(&cells[..meta.used]);
            *to_meta = meta;
            *id = new;
        }
        *self = fresh;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cell::Pen;

    fn text(slots: &Slots, id: u32) -> String {
        slots
            .line(id)
            .walk(slots.cols())
            .map(|(c, _)| c.ch())
            .collect::<String>()
            .trim_end()
            .to_owned()
    }

    #[test]
    fn slots_are_reused_and_repacked() {
        let pen = Pen::default();
        let mut s = Slots::new(10);
        let ids: Vec<u32> = (0..100)
            .map(|i| {
                let cells = format!("line {i}")
                    .chars()
                    .map(|c| pen.cell(c))
                    .collect::<Vec<_>>();
                s.put(LineBuf {
                    cells,
                    ..LineBuf::default()
                })
            })
            .collect();
        assert_eq!(s.live(), 100);
        for &id in &ids[..95] {
            s.release(id);
        }
        let again = s.alloc();
        assert!(ids[..95].contains(&again));
        assert_eq!(text(&s, again), "");
        s.release(again);
        // With chunks of thousands of 10-cell slots, 95 free are not many.
        assert!(!s.mostly_free());
        let mut keep: Vec<u32> = ids[95..].to_vec();
        s.repack(keep.iter_mut());
        assert_eq!(s.live(), 5);
        for (n, &id) in keep.iter().enumerate() {
            assert_eq!(text(&s, id), format!("line {}", 95 + n));
        }
        let buf = s.take(keep[0]);
        assert_eq!(buf.cells.len(), 10);
        assert_eq!(s.live(), 4);
    }
}
