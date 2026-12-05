//! Character widths: exactly `UnicodeWidthChar::width` of unicode-width
//! 0.2.3, with planes 0 and 1 answered from a table built
//! once per process (the crate's lookup is a large part of the
//! cost of printing non-ASCII text).

use std::sync::OnceLock;

use unicode_width::UnicodeWidthChar;

/// Code points below this are in the table: planes 0 and 1 (the latter
/// holds the emoji).
const TABLE_END: u32 = 0x20000;

/// Two bits per code point below `TABLE_END`: the width (0, 1, 2), or 3
/// for the few the crate answers otherwise (not printed, or wider than 2).
static TABLE: OnceLock<Box<[u8; TABLE_END as usize / 4]>> = OnceLock::new();

fn code(ch: Option<char>) -> u8 {
    match ch.and_then(|c| c.width()) {
        Some(w @ 0..=2) => w as u8,
        _ => 3,
    }
}

fn table() -> &'static [u8; TABLE_END as usize / 4] {
    TABLE.get_or_init(|| {
        let mut t = Box::new([0u8; TABLE_END as usize / 4]);
        for cp in 0..TABLE_END {
            t[(cp >> 2) as usize] |= code(char::from_u32(cp)) << ((cp & 3) * 2);
        }
        t
    })
}

/// The width of `ch`: `None` for characters that are not printed.
pub(crate) fn width(ch: char) -> Option<usize> {
    Widths::get().of(ch)
}

/// The table, fetched once for a run of lookups.
#[derive(Clone, Copy)]
pub(crate) struct Widths(&'static [u8; TABLE_END as usize / 4]);

impl Widths {
    pub(crate) fn get() -> Widths {
        Widths(table())
    }

    /// The width of `ch` if it is 1 or 2 and the table knows it, else 0
    /// (for `of` to answer): one lookup, for the loops that store runs.
    #[inline]
    pub(crate) fn quick(self, ch: char) -> usize {
        let cp = ch as u32;
        if cp >= TABLE_END {
            return 0;
        }
        match (self.0[(cp >> 2) as usize] >> ((cp & 3) * 2)) & 3 {
            w @ (1 | 2) => w as usize,
            _ => 0,
        }
    }

    #[inline]
    pub(crate) fn of(self, ch: char) -> Option<usize> {
        let cp = ch as u32;
        if cp >= TABLE_END {
            return ch.width();
        }
        match (self.0[(cp >> 2) as usize] >> ((cp & 3) * 2)) & 3 {
            3 => ch.width(),
            w => Some(w as usize),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_matches_the_crate_everywhere() {
        for cp in 0..=0x10ffffu32 {
            if let Some(ch) = char::from_u32(cp) {
                assert_eq!(width(ch), ch.width(), "U+{cp:04X}");
            }
        }
    }
}
