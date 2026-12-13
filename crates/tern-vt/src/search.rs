//! Word bounds and brackets, search and prompt navigation.

use crate::cell::OUTPUT_END;
use crate::codec;
use crate::line::{LineBuf, LineRef, MARK_FINISHED, MARK_OUTPUT, MARK_PROMPT};
use crate::select::text_length;
use crate::term::Term;
use crate::{GridPos, Span};

/// Marks a cell position (see `find_all`) as holding a wide character.
const WIDE: u32 = 1 << 31;

/// Appends `ch` lowercased (full mapping) with its cell.
#[inline]
fn lowercase_into(ch: char, at: u32, text: &mut Vec<char>, cells: &mut Vec<u32>) {
    if ch.is_ascii() {
        text.push(ch.to_ascii_lowercase());
        cells.push(at);
    } else {
        for l in ch.to_lowercase() {
            text.push(l);
            cells.push(at);
        }
    }
}

/// The characters other than an ASCII letter's own two cases whose
/// lowercase mapping contains that letter (checked against all of Unicode
/// in the tests).
const LOWERCASE_TO_ASCII: [(char, char); 2] = [('\u{212a}', 'k'), ('\u{130}', 'i')];

/// A quick test that a compacted line cannot contain a match, when the
/// query starts with an ASCII character: none of the characters that turn
/// into it in the searched text (its two cases, the characters listed above,
/// and a tab for a space) appears in the line's bytes (which hold every
/// character of an ordinary cell, and every zero-width character, as UTF-8;
/// a stray byte elsewhere can only stop a line from being ruled out).
struct Prefilter {
    bytes: [u8; 3],
}

impl Prefilter {
    fn new(first: char) -> Option<Prefilter> {
        if !first.is_ascii() {
            return None;
        }
        let lower = first as u8;
        // A tab cell, and a space a tab passed over, count as spaces in the
        // searched text.
        if first == ' ' {
            return Some(Prefilter {
                bytes: [b' ', codec::OP_FILL, b'\t'],
            });
        }
        let special = LOWERCASE_TO_ASCII
            .iter()
            .find(|(_, a)| *a == first)
            .map(|(c, _)| {
                let mut buf = [0; 4];
                c.encode_utf8(&mut buf).as_bytes()[0]
            });
        Some(Prefilter {
            bytes: [lower, lower.to_ascii_uppercase(), special.unwrap_or(lower)],
        })
    }

    fn rules_out(&self, line: LineRef<'_>) -> bool {
        match line {
            LineRef::Packed { bytes, .. } => {
                memchr::memchr3(self.bytes[0], self.bytes[1], self.bytes[2], bytes).is_none()
            }
            LineRef::Cells { .. } => false,
        }
    }
}

const DELIMITERS: &[char] = &[
    ',', '\u{2502}', '`', '|', ':', '"', '\'', ' ', '(', ')', '[', ']', '{', '}', '<', '>', '\t',
];

/// Cells of one line at a time, loaded on demand (word bounds and brackets
/// look at a few lines, often the same one again).
struct Lines<'a> {
    term: &'a Term,
    buf: LineBuf,
    loaded: Option<i32>,
}

impl<'a> Lines<'a> {
    fn new(term: &'a Term) -> Lines<'a> {
        Lines {
            term,
            buf: LineBuf::default(),
            loaded: None,
        }
    }

    fn get(&mut self, line: i32) -> &LineBuf {
        if self.loaded != Some(line) {
            match self.term.line(line) {
                Some(l) => self.buf.load(l, self.term.cols),
                None => {
                    self.buf.cells.clear();
                    self.buf
                        .cells
                        .resize(self.term.cols, crate::cell::Cell::DEFAULT);
                }
            }
            self.loaded = Some(line);
        }
        &self.buf
    }

    /// Whether the cell is a word delimiter (right halves and padding cells
    /// never are).
    fn delimiter(&mut self, line: i32, col: usize) -> bool {
        let c = self.get(line).cells[col];
        !c.is_filler() && DELIMITERS.contains(&c.ch())
    }

    fn filler(&mut self, line: i32, col: usize) -> bool {
        self.get(line).cells[col].is_filler()
    }
}

fn bracket_pair(ch: char) -> Option<(char, bool)> {
    match ch {
        '(' => Some((')', true)),
        '[' => Some((']', true)),
        '{' => Some(('}', true)),
        '<' => Some(('>', true)),
        ')' => Some(('(', false)),
        ']' => Some(('[', false)),
        '}' => Some(('{', false)),
        '>' => Some(('<', false)),
        _ => None,
    }
}

impl Term {
    /// The start of the word at (line, col).
    pub(crate) fn word_start(&self, line: i32, col: usize) -> (i32, usize) {
        let mut lines = Lines::new(self);
        let mut last_looked = (line, col);
        let (mut l, mut c) = (line, col);
        loop {
            for x in (0..c).rev() {
                if lines.delimiter(l, x) {
                    // The first cell after the delimiter that is not a right
                    // half or padding cell.
                    let mut at = self.next_cell(l, x);
                    while let Some((nl, nx)) = at {
                        if !lines.filler(nl, nx) {
                            return (nl, nx);
                        }
                        at = self.next_cell(nl, nx);
                    }
                    return (l, x);
                }
                last_looked = (l, x);
            }
            if l > self.oldest_line() && self.line_wrapped(l - 1) {
                l -= 1;
                c = self.cols;
            } else {
                return last_looked;
            }
        }
    }

    /// The end of the word at (line, col).
    pub(crate) fn word_end(&self, line: i32, col: usize) -> (i32, usize) {
        let mut lines = Lines::new(self);
        let last_col = self.cols - 1;
        if col == last_col && !self.line_wrapped(line) {
            return (line, col);
        }
        let mut last_looked = (line, col);
        let (mut l, mut c) = (line, col + 1);
        loop {
            for x in c..self.cols {
                if lines.delimiter(l, x) {
                    return last_looked;
                }
                last_looked = (l, x);
            }
            if self.line_wrapped(l) && l < self.last_line() {
                l += 1;
                c = 0;
            } else {
                return (l, last_col);
            }
        }
    }

    /// The cell after (line, col) in text order, within the existing lines.
    fn next_cell(&self, line: i32, col: usize) -> Option<(i32, usize)> {
        let (nl, nx) = self.cell_after(line, col);
        (nl <= self.last_line()).then_some((nl, nx))
    }

    /// The bracket matching the one at (line, col), if it is one and has a
    /// match.
    pub(crate) fn matching_bracket(&self, line: i32, col: usize) -> Option<(i32, usize)> {
        let mut lines = Lines::new(self);
        let me = lines.get(line).cells[col].ch();
        let (other, forward) = bracket_pair(me)?;
        let mut depth = 0usize;
        let mut check = |ch: char| {
            if ch == me {
                depth += 1;
            } else if ch == other {
                if depth == 0 {
                    return true;
                }
                depth -= 1;
            }
            false
        };
        if forward {
            for l in line..=self.last_line() {
                let from = if l == line { col + 1 } else { 0 };
                let buf = lines.get(l);
                for x in from..self.cols {
                    if check(buf.cells[x].ch()) {
                        return Some((l, x));
                    }
                }
            }
        } else {
            for l in (self.oldest_line()..=line).rev() {
                let to = if l == line { col } else { self.cols };
                let buf = lines.get(l);
                for x in (0..to).rev() {
                    if check(buf.cells[x].ch()) {
                        return Some((l, x));
                    }
                }
            }
        }
        None
    }

    /// Every match of `query`.
    pub(crate) fn find_all(&self, query: &str) -> Vec<Span> {
        let needle: Vec<char> = query.chars().flat_map(char::to_lowercase).collect();
        let mut hits = Vec::new();
        let Some(&first) = needle.first() else {
            return hits;
        };
        let filter = Prefilter::new(first);
        let w = self.cols;
        // The logical line's lowercased text, and for each character its
        // cell: (line - start) * width + column, with `WIDE` set when the
        // cell holds a wide character.
        let mut text: Vec<char> = Vec::new();
        let mut cells: Vec<u32> = Vec::new();
        let last = self.last_line();
        let mut line = self.oldest_line();
        while line <= last {
            let start = line;
            let mut end = line;
            while end < last && self.line_wrapped(end) {
                end += 1;
            }
            line = end + 1;
            if let Some(f) = &filter
                && (start..=end).all(|l| self.line(l).is_some_and(|r| f.rules_out(r)))
            {
                continue;
            }
            text.clear();
            cells.clear();
            // The line counts up to its last character other than a space,
            // whichever row that is on.
            let mut keep = 0;
            for l in start..=end {
                let Some(row) = self.line(l) else { break };
                let base = (l - start) as u32 * w as u32;
                for (x, (cell, zw)) in row.walk(w).enumerate() {
                    if cell.is_filler() {
                        continue;
                    }
                    let at = (base + x as u32) | if cell.is_wide() { WIDE } else { 0 };
                    let ch = cell.ch();
                    lowercase_into(if ch == '\t' { ' ' } else { ch }, at, &mut text, &mut cells);
                    for z in zw.chars() {
                        lowercase_into(z, at, &mut text, &mut cells);
                    }
                    if ch != ' ' || !zw.is_empty() {
                        keep = text.len();
                    }
                }
            }
            text.truncate(keep);
            cells.truncate(keep);
            let mut i = 0;
            while i + needle.len() <= text.len() {
                if text[i] == first && text[i..i + needle.len()] == needle[..] {
                    let pos = |at: u32| {
                        let at = (at & !WIDE) as usize;
                        GridPos {
                            y: start + (at / w) as i32,
                            x: at % w,
                        }
                    };
                    let (from, last) = (pos(cells[i]), cells[i + needle.len() - 1]);
                    let mut to = pos(last);
                    if last & WIDE != 0 && to.x + 1 < w {
                        to.x += 1;
                    }
                    hits.push(Span {
                        from,
                        to,
                        rect: false,
                    });
                    i += needle.len();
                } else {
                    i += 1;
                }
            }
        }
        hits
    }

    /// Brings a match into view and selects it.
    pub(crate) fn reveal(&mut self, hit: Span) {
        let top = -(self.view_offset() as i32);
        let bottom = top + self.rows as i32 - 1;
        if hit.from.y < top || hit.to.y > bottom {
            let offset = (self.rows as i64 / 2 - hit.from.y as i64)
                .clamp(0, self.history_len() as i64) as usize;
            self.set_view_offset(offset);
        }
        self.select_cells(hit.from, hit.to);
    }

    /// Changes the view offset, damaging the view and asking for a redraw
    /// when it changes (the alternate screen's stays 0).
    pub(crate) fn set_view_offset(&mut self, offset: usize) {
        if self.on_alt || offset == self.scrolled {
            return;
        }
        self.scrolled = offset;
        self.touch_all();
        self.redraw = true;
    }

    fn marks_of(&self, line: i32) -> u8 {
        self.line(line).map_or(0, |l| l.marks())
    }

    /// Scrolls to the previous or next prompt.
    pub(crate) fn jump_to_prompt(&mut self, forward: bool) -> bool {
        let offset = self.view_offset();
        let top = -(offset as i32);
        let history = self.history_len() as i64;
        let offset_for = |line: i32| (-(line as i64)).clamp(0, history) as usize;
        let is_prompt = |&l: &i32| self.marks_of(l) & MARK_PROMPT != 0 && offset_for(l) != offset;
        let found = if forward {
            (top + 1..=self.last_line()).find(is_prompt)
        } else {
            (self.oldest_line()..top).rev().find(is_prompt)
        };
        let target = match found {
            Some(l) => offset_for(l),
            None if forward && offset > 0 => 0,
            None => return false,
        };
        self.set_view_offset(target);
        true
    }

    /// Only decode the line marked by OSC 133;D. After reflow the mark
    /// and the last output cell can be on different rows of that line.
    fn inline_output_end(&self, first: i32, mut y: i32) -> Option<GridPos> {
        while y > first && self.line_wrapped(y - 1) {
            y -= 1;
        }
        loop {
            let row = self.line(y)?;
            if let Some(x) = row
                .walk(self.cols)
                .position(|(c, _)| c.fg & OUTPUT_END != 0)
            {
                return Some(GridPos { y, x });
            }
            if !row.wrapped(self.cols) {
                return None;
            }
            y += 1;
        }
    }

    /// Selects the last command's output.
    pub(crate) fn select_previous_output(&mut self) -> bool {
        let Some(marked) = (self.oldest_line()..=self.last_line())
            .rev()
            .find(|&l| self.marks_of(l) & MARK_OUTPUT != 0)
        else {
            return false;
        };
        let boundary = (marked..=self.last_line()).find(|&y| {
            let marks = self.marks_of(y);
            marks & MARK_FINISHED != 0 || (y != marked && marks & MARK_PROMPT != 0)
        });
        // Some shells send C on the command line, others on the first
        // output line. If D is there too, the prompt belongs to the next command.
        let first = if self.marks_of(marked) & MARK_PROMPT != 0 && boundary != Some(marked) {
            marked + 1
        } else {
            marked
        };
        if let Some(y) = boundary
            && self.marks_of(y) & MARK_FINISHED != 0
            && let Some(to) = self.inline_output_end(first, y)
        {
            self.reveal(Span {
                from: GridPos { y: first, x: 0 },
                to,
                rect: false,
            });
            return true;
        }
        let mut last = boundary.map_or(self.last_line(), |y| y - 1);
        if last < first {
            return false;
        }
        let mut buf = LineBuf::default();
        let mut length = |line: i32| match self.line(line) {
            Some(l) => {
                buf.load(l, self.cols);
                text_length(&buf)
            }
            None => 0,
        };
        while last > first && length(last) == 0 {
            last -= 1;
        }
        if last == first && length(first) == 0 {
            return false;
        }
        self.reveal(Span {
            from: GridPos { y: first, x: 0 },
            to: GridPos {
                y: last,
                x: self.cols - 1,
            },
            rect: false,
        });
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_listed_characters_lowercase_to_another_ascii_letter() {
        for cp in 0x80..=0x10ffffu32 {
            let Some(c) = char::from_u32(cp) else {
                continue;
            };
            for l in c.to_lowercase().filter(char::is_ascii) {
                assert!(
                    LOWERCASE_TO_ASCII.contains(&(c, l)),
                    "U+{cp:04X} lowercases to {l:?}"
                );
            }
        }
        for a in 0..0x80u8 {
            let c = a as char;
            for l in c.to_lowercase() {
                assert!(l == c || l == c.to_ascii_lowercase());
            }
        }
    }
}
