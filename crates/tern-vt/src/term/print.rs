//! Printing characters.

use super::{Charset, Term};
use crate::Role;
use crate::cell::{Cell, ZERO_WIDTH};
use crate::extras::MAX_ZERO_WIDTH;
use crate::grid::Row;
use crate::width::{Widths, width};

/// DEC Special Graphics for 0x5F-0x7E.
const DEC_GRAPHICS: [char; 32] = [
    ' ', '\u{25c6}', '\u{2592}', '\u{2409}', '\u{240c}', '\u{240d}', '\u{240a}', '\u{b0}',
    '\u{b1}', '\u{2424}', '\u{240b}', '\u{2518}', '\u{2510}', '\u{250c}', '\u{2514}', '\u{253c}',
    '\u{23ba}', '\u{23bb}', '\u{2500}', '\u{23bc}', '\u{23bd}', '\u{251c}', '\u{2524}', '\u{2534}',
    '\u{252c}', '\u{2502}', '\u{2264}', '\u{2265}', '\u{3c0}', '\u{2260}', '\u{a3}', '\u{b7}',
];

fn dec_graphics(ch: char) -> char {
    match ch {
        '_'..='~' => DEC_GRAPHICS[ch as usize - '_' as usize],
        _ => ch,
    }
}

/// Writes `cell` over column `x`, fixing up a wide character it lands on,
/// and replaces the column's rare data. Returns whether a
/// wide character was fixed up in column 0 or 1, which also removes the
/// padding role from the end of the line above.
#[inline]
fn put(row: &mut Row<'_>, x: usize, cell: Cell, link: Option<&std::sync::Arc<str>>) -> bool {
    let old = row.get(x);
    let mut fixed = false;
    if old.has_role() {
        if old.is_wide() && x + 1 < row.width() {
            let next = row.get(x + 1);
            if next.is_tail() {
                row.set(x + 1, next.with_role(Role::Ordinary));
            }
            fixed = true;
        } else if old.is_tail() && x > 0 && row.get(x - 1).is_wide() {
            row.plain(x - 1);
            fixed = true;
        }
    }
    if old.has_extras() {
        row.drop_extras(x, x + 1);
    }
    row.set(x, cell);
    if let Some(link) = link {
        row.extras_mut().entry(x).link = Some(link.clone());
    }
    fixed && x <= 1
}

impl Term {
    /// Prints a run of printable ASCII.
    pub(crate) fn print_run(&mut self, run: &[u8]) {
        if let Some(&last) = run.last() {
            self.rep = Some(last as char);
        }
        self.write_narrow(run);
    }

    /// Prints 2 or more consecutive printable-ASCII lines each terminated by
    /// CR LF when the cursor is at the start of the bottom margin line;
    /// returns how many bytes of `bytes` were taken, or 0 to fall back.
    ///
    /// Kept out of line so the 2 KB `lines` stack frame stays out of
    /// `Decoder::feed`'s hot loop on dense non-newline streams.
    #[inline(never)]
    pub(crate) fn print_ascii_lines(&mut self, bytes: &[u8], first_len: usize) -> usize {
        const MAX_LINES: usize = 256;

        let bytes = &bytes[..bytes.len().min(u32::MAX as usize)];
        let cols = self.cols;
        let height = self.bottom.saturating_sub(self.top) + 1;
        if height < 2
            || first_len == 0
            || first_len >= cols
            || self.modes.insert
            || self.selection.is_some()
        {
            return 0;
        }
        let c = self.cursor();
        if c.y != self.bottom
            || c.x != 0
            || c.pending
            || c.pen.link.is_some()
            || c.charsets[self.gl] != Charset::Ascii
        {
            return 0;
        }

        // Line 0 (`0..first_len`) and its trailing CR LF were already checked
        // by the decoder; check line 1 before initializing the range table so
        // a single line followed by a wrapped or unfinished second line exits
        // immediately.
        let start1 = first_len + 2;
        if bytes.get(start1).is_none_or(|b| !(0x20..=0x7e).contains(b)) {
            return 0;
        }
        let end1 = crate::decode::ascii_run_end(bytes, start1);
        if end1 - start1 >= cols || bytes.get(end1..end1 + 2) != Some(b"\r\n") {
            return 0;
        }

        let mut lines = [(0u32, 0u32); MAX_LINES];
        lines[0] = (0, first_len as u32);
        lines[1] = (start1 as u32, end1 as u32);
        let mut count = 2;
        let mut at = end1 + 2;
        while count < MAX_LINES {
            let Some(&b) = bytes.get(at) else { break };
            if !(0x20..=0x7e).contains(&b) {
                break;
            }
            let end = crate::decode::ascii_run_end(bytes, at);
            if end - at >= cols || bytes.get(end..end + 2) != Some(b"\r\n") {
                break;
            }
            lines[count] = (at as u32, end as u32);
            count += 1;
            at = end + 2;
        }

        let into_history = self.top == 0 && !self.on_alt && self.history.limit() > 0;
        if !into_history {
            if count >= height {
                self.scroll_up(self.top, self.bottom, height);
                let skip = count - (height - 1);
                self.write_fresh_ascii_lines(bytes, &lines[skip..count], self.top);
            } else {
                let (s0, e0) = lines[0];
                self.write_narrow(&bytes[s0 as usize..e0 as usize]);
                let c = self.cursor_mut();
                c.x = 0;
                c.pending = false;
                self.scroll_up(self.top, self.bottom, count);
                let first_row = self.bottom + 1 - count;
                self.write_fresh_ascii_lines(bytes, &lines[1..count], first_row);
            }
        } else {
            let (s0, e0) = lines[0];
            self.write_narrow(&bytes[s0 as usize..e0 as usize]);
            let c = self.cursor_mut();
            c.x = 0;
            c.pending = false;

            let k0 = (count - 1).min(height - 1);
            self.scroll_up(0, self.bottom, k0 + 1);
            self.write_fresh_ascii_lines(bytes, &lines[1..1 + k0], self.bottom - k0);
            let mut pos = 1 + k0;

            while pos < count {
                self.write_fresh_ascii_lines(bytes, &lines[pos..pos + 1], self.bottom);
                let k = (count - (pos + 1)).min(height - 1);
                self.scroll_up(0, self.bottom, k + 1);
                self.write_fresh_ascii_lines(bytes, &lines[pos + 1..pos + 1 + k], self.bottom - k);
                pos += 1 + k;
            }
        }

        let last_end = lines[count - 1].1 as usize;
        self.rep = Some(bytes[last_end - 1] as char);
        at
    }

    /// Writes printable-ASCII slices onto consecutive fresh blank rows
    /// starting at `first_row` (each slice narrower than `self.cols`, with no
    /// wide roles or extras on the target rows).
    #[inline]
    fn write_fresh_ascii_lines(&mut self, bytes: &[u8], ranges: &[(u32, u32)], first_row: usize) {
        let screen = self.screen_mut();
        let base = screen.cursor.pen.cell('\0');
        for (offset, &(start, end)) in ranges.iter().enumerate() {
            let line = &bytes[start as usize..end as usize];
            for (cell, &b) in screen
                .grid
                .row(first_row + offset)
                .overwrite(0, line.len(), false)
                .iter_mut()
                .zip(line)
            {
                *cell = Cell {
                    text: base.text | b as u32,
                    ..base
                };
            }
        }
    }

    /// Prints one character as its width says: none, joined to the cell
    /// before, narrow or wide.
    pub(crate) fn print_char(&mut self, ch: char) {
        self.print_sized(ch, width(ch));
    }

    fn print_sized(&mut self, ch: char, width: Option<usize>) {
        match width {
            None => {}
            Some(0) => self.attach_zero_width(ch),
            Some(1) => self.write_narrow(&[ch]),
            Some(_) => self.write_wide(ch),
        }
    }

    /// Prints characters one after another as `print_char` does.
    pub(crate) fn print_chars(&mut self, chars: &[char]) {
        let Some(&last) = chars.last() else { return };
        let mut i = 0;
        while i < chars.len() {
            i += self.store_run(&chars[i..]);
            if let Some(&ch) = chars.get(i) {
                self.print_char(ch);
                i += 1;
            }
        }
        self.rep = Some(last);
    }

    /// Stores the leading characters of `chars` that fit on the cursor's
    /// line with nothing to wrap, shift, map, fix up or replace (exactly as
    /// printing them one by one would); returns how many it stored. When no
    /// fix-up is needed where the run starts, none is needed anywhere in it:
    /// it only overwrites cells it has not written itself.
    fn store_run(&mut self, chars: &[char]) -> usize {
        let cols = self.cols;
        let insert = self.modes.insert;
        let gl = self.gl;
        let screen = self.screen_mut();
        let c = &screen.cursor;
        if c.pending || insert || c.pen.link.is_some() {
            return 0;
        }
        let ascii_as_is = c.charsets[gl] == Charset::Ascii;
        let (y, x) = (c.y, c.x);
        let mut row = screen.grid.row(y);
        if !row.plain_from(x) {
            return 0;
        }
        let pen = &screen.cursor.pen;
        let widths = Widths::get();
        // The cells written, but for the character.
        let narrow = pen.cell('\0');
        let head = narrow.with_role(Role::WideHead);
        let tail = pen.cell(' ').with_role(Role::WideTail);
        let (mut n, mut end) = (0, x);
        // Cells from x on are stale: a cell may be written past the last one
        // stored, to be overwritten by the next character or left stale.
        let stale = row.stale_from(x);
        row.write_run(x, |cells| {
            let mut wide = false;
            let mut at = 0;
            if stale {
                // Narrow and wide characters alike, without a branch that
                // tells them apart: a wide one's right half is written, and
                // after a narrow one the next character takes its place.
                while at + 2 <= cells.len()
                    && let Some(&ch) = chars.get(n)
                {
                    let w = widths.quick(ch);
                    if w == 0 || (w == 1 && !ascii_as_is && ch.is_ascii()) {
                        break;
                    }
                    let two = w == 2;
                    let base = if two { head } else { narrow };
                    cells[at] = Cell {
                        text: base.text | ch as u32,
                        ..base
                    };
                    cells[at + 1] = tail;
                    at += 1 + two as usize;
                    wide |= two;
                    n += 1;
                }
            }
            for &ch in &chars[n..] {
                let room = cells.len() - at;
                match widths.quick(ch) {
                    1 if room >= 1 && (ascii_as_is || !ch.is_ascii()) => {
                        cells[at] = Cell {
                            text: narrow.text | ch as u32,
                            ..narrow
                        };
                        at += 1;
                    }
                    2 if room >= 2 => {
                        cells[at] = Cell {
                            text: head.text | ch as u32,
                            ..head
                        };
                        cells[at + 1] = tail;
                        at += 2;
                        wide = true;
                    }
                    _ => break,
                }
                n += 1;
                if at == cells.len() {
                    break;
                }
            }
            end = x + at;
            (at, wide)
        });
        if n > 0 {
            screen.cursor.advance(end, cols);
            self.touch(y);
        }
        n
    }

    /// REP.
    pub(crate) fn repeat(&mut self, n: u16) {
        if let Some(ch) = self.rep {
            for _ in 0..n {
                self.print_char(ch);
            }
        }
    }

    /// Narrow characters, as many as fit on each line at a
    /// time.
    fn write_narrow<T: Copy + Into<char>>(&mut self, chars: &[T]) {
        let cols = self.cols;
        let mut done = 0;
        while done < chars.len() {
            if self.cursor().pending {
                self.wrap();
            }
            let insert = self.modes.insert;
            if insert {
                let x = self.cursor().x;
                self.insert_shift(x, 1);
            }
            let graphics = self.cursor().charsets[self.gl] == Charset::DecGraphics;
            let screen = self.screen_mut();
            let (y, x) = (screen.cursor.y, screen.cursor.x);
            // Insert mode shifts the line once per character.
            let k = if insert {
                1
            } else {
                (chars.len() - done).min(cols - x)
            };
            let part = &chars[done..done + k];
            let pen = &screen.cursor.pen;
            let link = pen.link.as_ref();
            let mut row = screen.grid.row(y);
            let mut fixed = false;
            if link.is_none() && row.plain_from(x) {
                // Nothing to fix up or replace: store the cells as they are.
                let cells = row.overwrite(x, k, false);
                if graphics {
                    for (cell, &ch) in cells.iter_mut().zip(part) {
                        *cell = pen.cell(dec_graphics(ch.into()));
                    }
                } else {
                    for (cell, &ch) in cells.iter_mut().zip(part) {
                        *cell = pen.cell(ch.into());
                    }
                }
            } else {
                for (i, &ch) in part.iter().enumerate() {
                    let ch = if graphics {
                        dec_graphics(ch.into())
                    } else {
                        ch.into()
                    };
                    fixed |= put(&mut row, x + i, pen.cell(ch), link);
                }
            }
            screen.cursor.advance(x + k, cols);
            done += k;
            self.touch(y);
            if fixed {
                self.unpad_above(y);
            }
        }
    }

    /// A wide character.
    fn write_wide(&mut self, ch: char) {
        if self.cursor().pending {
            self.wrap();
        }
        if self.modes.insert {
            let x = self.cursor().x;
            self.insert_shift(x, 2);
        }
        let cols = self.cols;
        if self.cursor().x == cols - 1 {
            if !self.modes.autowrap {
                self.cursor_mut().pending = true;
                return;
            }
            let screen = self.screen_mut();
            let y = screen.cursor.y;
            let pen = &screen.cursor.pen;
            let fixed = put(
                &mut screen.grid.row(y),
                cols - 1,
                pen.cell(' ').with_role(Role::Padding),
                pen.link.as_ref(),
            );
            self.touch(y);
            if fixed {
                self.unpad_above(y);
            }
            self.wrap();
        }
        let screen = self.screen_mut();
        let (y, x) = (screen.cursor.y, screen.cursor.x);
        let pen = &screen.cursor.pen;
        let mut row = screen.grid.row(y);
        let head = pen.cell(ch).with_role(Role::WideHead);
        let tail = pen.cell(' ').with_role(Role::WideTail);
        let mut fixed = false;
        if pen.link.is_none() && row.plain_from(x) {
            row.overwrite(x, 2, true).copy_from_slice(&[head, tail]);
        } else {
            fixed = put(&mut row, x, head, pen.link.as_ref());
            fixed |= put(&mut row, x + 1, tail, pen.link.as_ref());
        }
        screen.cursor.advance(x + 2, cols);
        self.touch(y);
        if fixed {
            self.unpad_above(y);
        }
    }

    /// A zero-width character joins a cell.
    fn attach_zero_width(&mut self, ch: char) {
        let screen = self.screen_mut();
        let c = &screen.cursor;
        let y = c.y;
        let mut x = if c.pending || c.x == 0 { c.x } else { c.x - 1 };
        let mut row = screen.grid.row(y);
        if x > 0 && row.get(x).is_tail() {
            x -= 1;
        }
        let entry = row.extras_mut().entry(x);
        if entry.zw.chars().count() < MAX_ZERO_WIDTH {
            entry.zw.push(ch);
        }
        let cell = row.get(x);
        row.set(
            x,
            Cell {
                fg: cell.fg | ZERO_WIDTH,
                ..cell
            },
        );
        self.touch(y);
    }

    /// Wrapping: with autowrap off it does nothing.
    pub(crate) fn wrap(&mut self) {
        if !self.modes.autowrap {
            return;
        }
        let screen = self.screen_mut();
        let (y, x) = (screen.cursor.y, screen.cursor.x);
        let mut row = screen.grid.row(y);
        let mut cell = row.get(x);
        cell.set_wrap(true);
        row.set(x, cell);
        let c = self.cursor_mut();
        c.pending = false;
        c.x = 0;
        self.line_feed();
    }

    /// Removes the padding role from the last cell of the line above screen
    /// line `y`.
    fn unpad_above(&mut self, y: usize) {
        let last = self.cols - 1;
        if y > 0 {
            let mut row = self.screen_mut().grid.row(y - 1);
            let cell = row.get(last);
            if cell.is_padding() {
                row.set(last, cell.with_role(Role::Ordinary));
            }
        } else if !self.on_alt
            && let Some(cells) = self.history.newest_mut(&mut self.primary.grid.slots)
            && let Some(cell) = cells.get_mut(last)
            && cell.is_padding()
        {
            *cell = cell.with_role(Role::Ordinary);
        }
    }
}
