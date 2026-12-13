//! The compacted form of a history line, and reading it back.
//!
//! A record is a header byte (prompt marks, whether the line is wrapped), the
//! number of stored cells (trailing default cells are left out), then one
//! token per cell:
//!
//! - a printable ASCII byte, a tab, or a UTF-8 sequence: an ordinary cell
//!   holding that character in the current style;
//! - `OP_FILL`: a space that a tab moved the cursor over, in the current
//!   style;
//! - `OP_STYLE` and a style, or `OP_RESET`: the style of the cells that follow;
//! - `OP_PAIR` and a character: a wide character and its right half;
//! - `OP_HEAD`, `OP_TAIL`, `OP_PAD`, `OP_ODD`: the other layouts;
//! - `OP_REPEAT` and a count: that many more copies of the previous cell;
//!
//! and after a cell, `OP_ZW` and its zero-width characters. Bytes below 0x20
//! other than the tab are never characters of ordinary cells written as bare
//! tokens, so they are free to be opcodes.
//!
//! A style names its hyperlink by number in a table that the caller keeps
//! for a whole page of records (`links`). The table holds the shared
//! targets themselves, so a long target used by many lines is stored once.

use std::sync::Arc;

use crate::Role;
use crate::cell::{COLOR_BITS, Cell, LINK, OUTPUT_END, STYLE_BITS, TAB_FILL, WRAP, ZERO_WIDTH};
use crate::extras::{Extra, LineExtras};
use crate::line::LineBuf;

const HEADER_MARKS: u8 = 0b111;
/// The line's last cell carries the soft-wrap flag.
const HEADER_WRAPPED: u8 = 0b1000;

const OP_STYLE: u8 = 0x01;
const OP_RESET: u8 = 0x02;
const OP_PAIR: u8 = 0x03;
const OP_HEAD: u8 = 0x04;
const OP_TAIL: u8 = 0x05;
const OP_PAD: u8 = 0x06;
const OP_ZW: u8 = 0x07;
const OP_ODD: u8 = 0x08;
const OP_REPEAT: u8 = 0x0a;
pub(crate) const OP_FILL: u8 = 0x0b;

const HAS_FG: u8 = 1;
const HAS_BG: u8 = 2;
const HAS_UL: u8 = 4;
const HAS_ATTRS: u8 = 8;
const HAS_LINK: u8 = 16;
const HAS_WRAP: u8 = 32;
const HAS_OUTPUT_END: u8 = 64;

/// Runs of identical cells at least this long are written as a repeat.
const MIN_REPEAT: usize = 4;

fn put_varint(out: &mut Vec<u8>, mut v: u32) {
    while v >= 0x80 {
        out.push(v as u8 | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn get_varint(bytes: &[u8], pos: &mut usize) -> u32 {
    let mut v = 0u32;
    let mut shift = 0;
    while let Some(&b) = bytes.get(*pos) {
        *pos += 1;
        v |= ((b & 0x7f) as u32).checked_shl(shift).unwrap_or(0);
        if b < 0x80 {
            break;
        }
        shift += 7;
    }
    v
}

fn put_color(out: &mut Vec<u8>, color: u32) {
    let [b, g, r, kind] = color.to_le_bytes();
    out.push(kind);
    if kind == 1 {
        out.push(b);
    } else {
        out.extend_from_slice(&[r, g, b]);
    }
}

fn get_color(bytes: &[u8], pos: &mut usize) -> u32 {
    let byte = |pos: &mut usize| {
        let b = bytes.get(*pos).copied().unwrap_or(0);
        *pos += 1;
        b as u32
    };
    let kind = byte(pos);
    if kind == 1 {
        kind << 24 | byte(pos)
    } else {
        let (r, g, b) = (byte(pos), byte(pos), byte(pos));
        (kind << 24 | r << 16 | g << 8 | b) & COLOR_BITS
    }
}

/// The style of a run of cells as stored: the cell's style words plus the
/// number of its link in the page's table (1-based; 0 for none).
#[derive(Clone, Copy, PartialEq, Eq)]
struct RunStyle {
    key: (u32, u32, u32, u32),
    link: u32,
}

const PLAIN: RunStyle = RunStyle {
    key: (0, 0, 0, 0),
    link: 0,
};

fn put_style(out: &mut Vec<u8>, s: RunStyle) {
    if s == PLAIN {
        out.push(OP_RESET);
        return;
    }
    let (text, fg, bg, ul) = s.key;
    let attrs = (text & STYLE_BITS & !LINK) >> 21;
    out.push(OP_STYLE);
    let mask_at = out.len();
    out.push(0);
    let mut mask = if fg & WRAP != 0 { HAS_WRAP } else { 0 };
    if fg & OUTPUT_END != 0 {
        mask |= HAS_OUTPUT_END;
    }
    for (bit, color) in [(HAS_FG, fg & COLOR_BITS), (HAS_BG, bg), (HAS_UL, ul)] {
        if color != 0 {
            mask |= bit;
            put_color(out, color);
        }
    }
    for (bit, val) in [(HAS_ATTRS, attrs), (HAS_LINK, s.link)] {
        if val != 0 {
            mask |= bit;
            put_varint(out, val);
        }
    }
    out[mask_at] = mask;
}

/// Reads a style; returns the style cell (character 0) and the link index.
fn get_style(bytes: &[u8], pos: &mut usize) -> (Cell, u32) {
    let mask = bytes.get(*pos).copied().unwrap_or(0);
    *pos += 1;
    let mut cell = Cell::ZERO;
    if mask & HAS_FG != 0 {
        cell.fg = get_color(bytes, pos);
    }
    if mask & HAS_BG != 0 {
        cell.bg = get_color(bytes, pos);
    }
    if mask & HAS_UL != 0 {
        cell.ul = get_color(bytes, pos);
    }
    if mask & HAS_ATTRS != 0 {
        cell.text = (get_varint(bytes, pos) << 21) & STYLE_BITS & !LINK;
    }
    let mut link = 0;
    if mask & HAS_LINK != 0 {
        link = get_varint(bytes, pos);
        cell.text |= LINK;
    }
    if mask & HAS_WRAP != 0 {
        cell.fg |= WRAP;
    }
    if mask & HAS_OUTPUT_END != 0 {
        cell.fg |= OUTPUT_END;
    }
    (cell, link)
}

fn put_char(out: &mut Vec<u8>, ch: char) {
    let mut buf = [0; 4];
    out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
}

/// How many of the newest entries of a page's link table are looked at for
/// the same target before a new entry is made (entries share the target).
const LINK_LOOKBACK: usize = 16;

/// The number (1-based) of `link` in a page's table, adding it if needed.
fn link_number(links: &mut Vec<Arc<str>>, link: &Arc<str>) -> u32 {
    let from = links.len().saturating_sub(LINK_LOOKBACK);
    if let Some(i) = links[from..].iter().position(|l| Arc::ptr_eq(l, link)) {
        return (from + i) as u32 + 1;
    }
    links.push(link.clone());
    links.len() as u32
}

/// Appends the compacted form of a line of `width` cells (`cells` holds
/// the first of them; the rest are default) to `out`, its hyperlink targets
/// going to the page's table `links`.
pub(crate) fn pack(
    cells: &[Cell],
    width: usize,
    extras: Option<&LineExtras>,
    marks: u8,
    links: &mut Vec<Arc<str>>,
    out: &mut Vec<u8>,
) {
    let n = cells
        .iter()
        .rposition(|&c| c != Cell::DEFAULT)
        .map_or(0, |i| i + 1);
    let wrapped = n == width && cells[n - 1].wraps();
    let cells = &cells[..n];
    let entries = extras.map_or(&[][..], |x| x.entries());

    // Each linked entry's number in the page's table.
    let link_ids: Vec<u32> = entries
        .iter()
        .map(|e| match &e.link {
            Some(link) if (e.col as usize) < n && cells[e.col as usize].linked() => {
                link_number(links, link)
            }
            _ => 0,
        })
        .collect();

    let mut header = marks & HEADER_MARKS;
    if wrapped {
        header |= HEADER_WRAPPED;
    }
    out.push(header);
    put_varint(out, n as u32);

    let mut style = PLAIN;
    let mut next_entry = 0;
    let mut x = 0;
    while x < n {
        // The commonest stretch first: ordinary cells holding printable
        // ASCII other than a space, in the current style, without a link or
        // rare data. Each is its character's byte.
        if style.link == 0 {
            let (text, fg, bg, ul) = style.key;
            while let Some(&c) = cells.get(x) {
                let ch = c.text & 0x1f_ffff;
                if c.text ^ ch != text
                    || c.fg != fg
                    || c.bg != bg
                    || c.ul != ul
                    || !(0x21..0x7f).contains(&ch)
                {
                    break;
                }
                out.push(ch as u8);
                x += 1;
            }
            if x >= n {
                break;
            }
        }
        let cell = cells[x];
        let mut extra: Option<(&Extra, u32)> = None;
        if cell.has_extras() {
            while next_entry < entries.len() && (entries[next_entry].col as usize) < x {
                next_entry += 1;
            }
            if let Some(e) = entries.get(next_entry).filter(|e| e.col as usize == x) {
                extra = Some((e, link_ids[next_entry]));
            }
        }
        let link = if cell.linked() {
            extra.map_or(0, |(_, id)| id)
        } else {
            0
        };
        let run = RunStyle {
            key: cell.style_key(),
            link,
        };
        if run != style {
            put_style(out, run);
            style = run;
        }
        let ch = cell.ch();
        let mut width = 1;
        match cell.role() {
            Role::Ordinary => {
                if cell.is_tab_fill() {
                    out.push(OP_FILL);
                } else if (' '..='~').contains(&ch) || ch == '\t' {
                    out.push(ch as u8);
                } else if ch as u32 >= 0x80 {
                    put_char(out, ch);
                } else {
                    out.extend_from_slice(&[OP_ODD, 0]);
                    put_varint(out, ch as u32);
                }
                if !cell.has_extras() {
                    let same = cells[x + 1..].iter().take_while(|&&c| c == cell).count();
                    if same >= MIN_REPEAT {
                        out.push(OP_REPEAT);
                        put_varint(out, same as u32);
                        width += same;
                    }
                }
            }
            Role::WideHead => {
                let tail = cells.get(x + 1).copied();
                let pairs = tail.is_some_and(|t| {
                    t.is_tail() && t.ch() == ' ' && !t.has_zw() && t.style_key() == cell.style_key()
                });
                out.push(if pairs { OP_PAIR } else { OP_HEAD });
                put_varint(out, ch as u32);
                if pairs {
                    width = 2;
                }
            }
            Role::WideTail if ch == ' ' => out.push(OP_TAIL),
            Role::Padding if ch == ' ' => out.push(OP_PAD),
            role => {
                out.extend_from_slice(&[OP_ODD, if role == Role::WideTail { 2 } else { 3 }]);
                put_varint(out, ch as u32);
            }
        }
        if let Some((e, _)) = extra.filter(|_| cell.has_zw()) {
            out.push(OP_ZW);
            put_varint(out, e.zw.len() as u32);
            out.extend_from_slice(e.zw.as_bytes());
        }
        x += width;
    }
}

pub(crate) fn marks(bytes: &[u8]) -> u8 {
    bytes.first().map_or(0, |h| h & HEADER_MARKS)
}

/// Whether the line's last cell carries the soft-wrap flag.
pub(crate) fn wrapped(bytes: &[u8]) -> bool {
    bytes.first().is_some_and(|h| h & HEADER_WRAPPED != 0)
}

/// The position of the first cell token, and the stored cell count.
fn header(bytes: &[u8]) -> (usize, usize) {
    let mut pos = 1;
    let n = get_varint(bytes, &mut pos) as usize;
    (pos, n)
}

/// The cells of a compacted line, decoded as they are read.
pub(crate) struct PackedWalk<'a> {
    bytes: &'a [u8],
    pos: usize,
    /// Stored cells not yet returned.
    coded: usize,
    /// Default cells after them.
    blank: usize,
    style: Cell,
    link: u32,
    last: Cell,
    repeat: usize,
    tail: bool,
}

impl<'a> PackedWalk<'a> {
    pub(crate) fn new(bytes: &'a [u8], width: usize) -> PackedWalk<'a> {
        let (pos, n) = header(bytes);
        let coded = n.min(width);
        PackedWalk {
            bytes,
            pos,
            coded,
            blank: width - coded,
            style: Cell::ZERO,
            link: 0,
            last: Cell::DEFAULT,
            repeat: 0,
            tail: false,
        }
    }

    pub(crate) fn remaining(&self) -> usize {
        self.coded + self.blank
    }

    fn byte(&mut self) -> u8 {
        let b = self.bytes.get(self.pos).copied().unwrap_or(b' ');
        self.pos += 1;
        b
    }

    fn utf8(&mut self, lead: u8) -> char {
        let len = match lead {
            0xf0.. => 4,
            0xe0.. => 3,
            _ => 2,
        };
        let start = self.pos - 1;
        self.pos = start + len;
        self.bytes
            .get(start..start + len)
            .and_then(|b| std::str::from_utf8(b).ok())
            .and_then(|s| s.chars().next())
            .unwrap_or(' ')
    }

    fn varint_char(&mut self) -> char {
        char::from_u32(get_varint(self.bytes, &mut self.pos)).unwrap_or(' ')
    }

    fn zero_width(&mut self) -> &'a str {
        if self.bytes.get(self.pos) != Some(&OP_ZW) {
            return "";
        }
        self.pos += 1;
        let len = get_varint(self.bytes, &mut self.pos) as usize;
        let start = self.pos;
        self.pos += len;
        self.bytes
            .get(start..start + len)
            .and_then(|b| std::str::from_utf8(b).ok())
            .unwrap_or("")
    }

    /// The link index of the style of the cell last returned.
    fn link_index(&self) -> u32 {
        self.link
    }
}

impl<'a> Iterator for PackedWalk<'a> {
    type Item = (Cell, &'a str);

    #[inline]
    fn next(&mut self) -> Option<(Cell, &'a str)> {
        if self.coded == 0 {
            if self.blank == 0 {
                return None;
            }
            self.blank -= 1;
            return Some((Cell::DEFAULT, ""));
        }
        self.coded -= 1;
        if self.tail {
            self.tail = false;
            return Some((self.style.with_char(' ').with_role(Role::WideTail), ""));
        }
        if self.repeat > 0 {
            self.repeat -= 1;
            return Some((self.last, ""));
        }
        let cell = loop {
            let b = self.byte();
            match b {
                OP_FILL => {
                    break Cell {
                        text: self.style.text | ' ' as u32 | TAB_FILL,
                        ..self.style
                    };
                }
                b' '..=b'~' | b'\t' => {
                    break Cell {
                        text: self.style.text | b as u32,
                        ..self.style
                    };
                }
                0x80.. => {
                    let ch = self.utf8(b);
                    break self.style.with_char(ch);
                }
                OP_STYLE => (self.style, self.link) = get_style(self.bytes, &mut self.pos),
                OP_RESET => {
                    self.style = Cell::ZERO;
                    self.link = 0;
                }
                OP_PAIR | OP_HEAD => {
                    let ch = self.varint_char();
                    self.tail = b == OP_PAIR && self.coded > 0;
                    break self.style.with_char(ch).with_role(Role::WideHead);
                }
                OP_TAIL => break self.style.with_char(' ').with_role(Role::WideTail),
                OP_PAD => break self.style.with_char(' ').with_role(Role::Padding),
                OP_ODD => {
                    let role = match self.byte() {
                        2 => Role::WideTail,
                        3 => Role::Padding,
                        _ => Role::Ordinary,
                    };
                    let ch = self.varint_char();
                    break self.style.with_char(ch).with_role(role);
                }
                OP_REPEAT => {
                    let more = get_varint(self.bytes, &mut self.pos) as usize;
                    self.repeat = more.saturating_sub(1);
                    return Some((self.last, ""));
                }
                // Not produced by `pack`; a damaged record reads as blanks.
                _ => break Cell::DEFAULT,
            }
        };
        self.last = cell;
        let zw = self.zero_width();
        if zw.is_empty() {
            Some((cell, ""))
        } else {
            Some((
                Cell {
                    fg: cell.fg | ZERO_WIDTH,
                    ..cell
                },
                zw,
            ))
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let n = self.remaining();
        (n, Some(n))
    }
}

/// The hyperlink target of the cell at column `x` of a compacted line whose
/// page's link table is `links`.
pub(crate) fn link_at<'a>(bytes: &[u8], links: &'a [Arc<str>], x: usize) -> Option<&'a str> {
    let (_, n) = header(bytes);
    let mut walk = PackedWalk::new(bytes, n);
    let (cell, _) = walk.nth(x)?;
    if !cell.linked() {
        return None;
    }
    let id = walk.link_index() as usize;
    links.get(id.checked_sub(1)?).map(|l| &**l)
}

/// Decodes a compacted line (whose page's link table is `links`) into
/// cells, exactly `width` of them.
pub(crate) fn unpack(bytes: &[u8], links: &[Arc<str>], width: usize, out: &mut LineBuf) {
    let mut walk = PackedWalk::new(bytes, width);
    out.cells.reserve(width);
    let mut x = 0;
    while walk.coded > 0 {
        // Repeats and the default cells after the stored ones in bulk.
        if walk.repeat > 0 {
            let k = walk.repeat.min(walk.coded);
            out.cells.extend(std::iter::repeat_n(walk.last, k));
            (walk.repeat, walk.coded) = (walk.repeat - k, walk.coded - k);
            x += k;
            continue;
        }
        let Some((cell, zw)) = walk.next() else { break };
        out.cells.push(cell);
        if cell.has_extras() {
            let mut extra = Extra {
                col: x as u32,
                zw: zw.to_owned(),
                link: None,
            };
            if cell.linked() {
                let id = walk.link_index() as usize;
                extra.link = id.checked_sub(1).and_then(|i| links.get(i)).cloned();
            }
            out.extras_mut().push_sorted(extra);
        }
        x += 1;
    }
    out.cells.resize(width, Cell::DEFAULT);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cell::{BOLD, Pen, palette, rgb};

    fn round_trip(cells: &[Cell], extras: Option<&LineExtras>, line_marks: u8) -> LineBuf {
        let (mut bytes, mut links) = (Vec::new(), Vec::new());
        pack(
            cells,
            cells.len(),
            extras,
            line_marks,
            &mut links,
            &mut bytes,
        );
        assert_eq!(wrapped(&bytes), cells.last().is_some_and(|c| c.wraps()));
        let mut buf = LineBuf::default();
        unpack(&bytes, &links, cells.len(), &mut buf);
        assert_eq!(marks(&bytes), line_marks);
        let walked: Vec<Cell> = PackedWalk::new(&bytes, cells.len())
            .map(|(c, _)| c)
            .collect();
        assert_eq!(walked, buf.cells);
        buf
    }

    #[test]
    fn plain_and_styled_cells_survive() {
        let mut pen = Pen::default();
        let mut cells: Vec<Cell> = "hello  world".chars().map(|c| pen.cell(c)).collect();
        pen.base.fg = palette(3);
        pen.base.text |= BOLD;
        cells.extend("\u{e9}x\t".chars().map(|c| pen.cell(c)));
        pen.base.bg = rgb(1, 2, 3);
        cells.push(pen.cell('\u{4e2d}').with_role(Role::WideHead));
        cells.push(pen.cell(' ').with_role(Role::WideTail));
        cells.push(pen.cell(' ').with_role(Role::Padding));
        let mut last = pen.cell('q');
        last.set_wrap(true);
        cells.push(last);
        cells.extend([Cell::DEFAULT; 3]);
        let buf = round_trip(&cells, None, 3);
        assert_eq!(buf.cells, cells);
    }

    #[test]
    fn repeats_and_odd_cells_survive() {
        let pen = Pen::default();
        let mut cells = vec![pen.cell('-'); 40];
        cells.push(pen.cell('\u{1}'));
        cells.push(pen.cell('x').with_role(Role::WideTail));
        cells.push(pen.cell('\u{4e2d}').with_role(Role::WideHead));
        let mut tail = pen.cell(' ').with_role(Role::WideTail);
        tail.set_wrap(true);
        cells.push(tail);
        assert_eq!(round_trip(&cells, None, 0).cells, cells);
    }

    #[test]
    fn zero_width_and_links_survive() {
        let mut pen = Pen::default();
        let link: Arc<str> = Arc::from("http://e/");
        let mut cells: Vec<Cell> = "ab".chars().map(|c| pen.cell(c)).collect();
        pen.set_link(Some(link.clone()));
        cells.extend("cd".chars().map(|c| pen.cell(c)));
        let mut extras = LineExtras::new();
        cells[0].fg |= ZERO_WIDTH;
        extras.entry(0).zw.push_str("\u{301}\u{302}");
        extras.entry(2).link = Some(link.clone());
        extras.entry(3).link = Some(link.clone());
        cells[3].fg |= ZERO_WIDTH;
        extras.entry(3).zw.push('\u{308}');
        let buf = round_trip(&cells, Some(&extras), 0);
        assert_eq!(buf.cells, cells);
        assert_eq!(buf.zw(0), "\u{301}\u{302}");
        assert_eq!(buf.zw(3), "\u{308}");
        assert_eq!(
            buf.extras
                .as_ref()
                .and_then(|x| x.get(2))
                .and_then(|e| e.link.as_deref()),
            Some("http://e/")
        );
        let mut bytes = Vec::new();
        let mut links = Vec::new();
        pack(
            &cells,
            cells.len(),
            Some(&extras),
            0,
            &mut links,
            &mut bytes,
        );
        assert_eq!(link_at(&bytes, &links, 3), Some("http://e/"));
        assert_eq!(link_at(&bytes, &links, 1), None);
        // A second line with the same target shares the page's entry.
        pack(
            &cells,
            cells.len(),
            Some(&extras),
            0,
            &mut links,
            &mut bytes,
        );
        assert_eq!(links.len(), 1);
    }
}
