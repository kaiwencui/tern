//! Rare per-cell data of uncompacted lines: zero-width characters and
//! hyperlink targets. A line that has any owns one `LineExtras`; the number
//! of those alive in the process is `rare_cell_data_live`.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

static LIVE: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn live() -> usize {
    LIVE.load(Ordering::Relaxed)
}

/// At most this many zero-width characters join one cell.
pub(crate) const MAX_ZERO_WIDTH: usize = 32;

/// The rare data of one cell.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Extra {
    pub(crate) col: u32,
    /// Zero-width characters, in order.
    pub(crate) zw: String,
    pub(crate) link: Option<Arc<str>>,
}

/// The rare data of one line, sorted by column.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct LineExtras {
    entries: Vec<Extra>,
}

impl LineExtras {
    pub(crate) fn new() -> Box<LineExtras> {
        LIVE.fetch_add(1, Ordering::Relaxed);
        Box::new(LineExtras {
            entries: Vec::new(),
        })
    }

    pub(crate) fn entries(&self) -> &[Extra] {
        &self.entries
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn find(&self, col: usize) -> Result<usize, usize> {
        self.entries.binary_search_by_key(&col, |e| e.col as usize)
    }

    pub(crate) fn get(&self, col: usize) -> Option<&Extra> {
        self.find(col).ok().map(|i| &self.entries[i])
    }

    /// The entry of `col`, made empty first if it did not exist.
    pub(crate) fn entry(&mut self, col: usize) -> &mut Extra {
        let i = match self.find(col) {
            Ok(i) => i,
            Err(i) => {
                self.entries.insert(
                    i,
                    Extra {
                        col: col as u32,
                        ..Extra::default()
                    },
                );
                i
            }
        };
        &mut self.entries[i]
    }

    #[cfg(test)]
    fn take(&mut self, col: usize) -> Option<Extra> {
        self.find(col).ok().map(|i| self.entries.remove(i))
    }

    /// Clears `col`'s zero-width characters, removing the entry if nothing
    /// else remains on it.
    pub(crate) fn clear_zw(&mut self, col: usize) {
        if let Ok(i) = self.find(col) {
            if self.entries[i].link.is_some() {
                self.entries[i].zw.clear();
            } else {
                self.entries.remove(i);
            }
        }
    }

    /// Drops the entries of columns `from..to`.
    pub(crate) fn remove_range(&mut self, from: usize, to: usize) {
        self.entries
            .retain(|e| (e.col as usize) < from || e.col as usize >= to);
    }

    /// Rotates the entries at columns `from..width` right by `d` columns,
    /// as the cells move.
    pub(crate) fn rotate(&mut self, from: usize, d: usize, width: usize) {
        let span = width - from;
        for e in &mut self.entries {
            let col = e.col as usize;
            if col >= from {
                e.col = (from + (col - from + d) % span) as u32;
            }
        }
        self.entries.sort_by_key(|e| e.col);
    }

    pub(crate) fn push_sorted(&mut self, extra: Extra) {
        debug_assert!(self.entries.last().is_none_or(|e| e.col < extra.col));
        self.entries.push(extra);
    }
}

impl Clone for LineExtras {
    fn clone(&self) -> LineExtras {
        LIVE.fetch_add(1, Ordering::Relaxed);
        LineExtras {
            entries: self.entries.clone(),
        }
    }
}

impl Drop for LineExtras {
    fn drop(&mut self) {
        LIVE.fetch_sub(1, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_stay_sorted_and_rotate() {
        let mut x = LineExtras::new();
        x.entry(5).zw.push('\u{301}');
        x.entry(2).zw.push('\u{302}');
        x.entry(9).link = Some(Arc::from("u"));
        let cols: Vec<u32> = x.entries().iter().map(|e| e.col).collect();
        assert_eq!(cols, [2, 5, 9]);
        x.rotate(4, 3, 10);
        let cols: Vec<u32> = x.entries().iter().map(|e| e.col).collect();
        assert_eq!(cols, [2, 6, 8]);
        x.rotate(3, 6, 10);
        let cols: Vec<u32> = x.entries().iter().map(|e| e.col).collect();
        assert_eq!(cols, [2, 5, 7]);
        assert!(x.take(2).is_some());
        x.remove_range(0, 8);
        assert!(x.is_empty());
    }
}
