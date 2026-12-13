//! One cell of the grid in 16 bytes, and the template that
//! newly written cells take.

use std::sync::Arc;

use crate::{Paint, Role, UnderlineStyle};

/// A color as stored in a cell word: the kind in bits 24-25, the value in
/// bits 0-23. Kind 0 is the default color (or "none" for the underline
/// color).
pub(crate) type Color = u32;

const KIND_SHIFT: u32 = 24;
const KIND_PALETTE: u32 = 1 << KIND_SHIFT;
const KIND_RGB: u32 = 2 << KIND_SHIFT;
/// The bits of a cell word that hold a color.
pub(crate) const COLOR_BITS: u32 = (1 << 26) - 1;

pub(crate) const fn palette(index: u8) -> Color {
    KIND_PALETTE | index as u32
}

pub(crate) const fn rgb(r: u8, g: u8, b: u8) -> Color {
    KIND_RGB | (r as u32) << 16 | (g as u32) << 8 | b as u32
}

/// The color as the public interface gives it; `None` for kind 0.
pub(crate) fn paint_of(color: Color) -> Option<Paint> {
    match color & COLOR_BITS {
        c if c & KIND_RGB != 0 => Some(Paint::Rgb(c & 0x00ff_ffff)),
        c if c & KIND_PALETTE != 0 => Some(Paint::Palette(c as u8)),
        _ => None,
    }
}

// Word 0: the character and the style attributes.
const CHAR_BITS: u32 = (1 << 21) - 1;
pub(crate) const BOLD: u32 = 1 << 21;
pub(crate) const DIM: u32 = 1 << 22;
pub(crate) const ITALIC: u32 = 1 << 23;
pub(crate) const INVERSE: u32 = 1 << 24;
pub(crate) const HIDDEN: u32 = 1 << 25;
pub(crate) const STRIKE: u32 = 1 << 26;
const UNDERLINE_SHIFT: u32 = 27;
pub(crate) const UNDERLINE_BITS: u32 = 7 << UNDERLINE_SHIFT;
/// The cell carries a hyperlink (its target is in the line's extras).
pub(crate) const LINK: u32 = 1 << 30;
/// A blank cell that a tab moved the cursor over: copied text leaves it out
/// after the tab, wherever reflow puts the tab stops.
pub(crate) const TAB_FILL: u32 = 1 << 31;
/// Every style bit of word 0, the hyperlink bit included.
pub(crate) const STYLE_BITS: u32 = !CHAR_BITS & !(1 << 31);

// Word 1: the foreground color and the cell's place in the layout.
const ROLE_SHIFT: u32 = 26;
const ROLE_BITS: u32 = 3 << ROLE_SHIFT;
/// The soft-wrap flag.
pub(crate) const WRAP: u32 = 1 << 28;
/// The cell has zero-width characters (in the line's extras).
pub(crate) const ZERO_WIDTH: u32 = 1 << 29;
/// Last output cell when a command ends partway through a line. It stays
/// with the character when the prompt wraps or the line reflows.
pub(crate) const OUTPUT_END: u32 = 1 << 30;

/// Underline styles by their 3-bit code (0 is none).
pub(crate) fn underline_code(style: UnderlineStyle) -> u32 {
    match style {
        UnderlineStyle::NoLine => 0,
        UnderlineStyle::Single => 1,
        UnderlineStyle::Double => 2,
        UnderlineStyle::Curly => 3,
        UnderlineStyle::Dotted => 4,
        UnderlineStyle::Dashed => 5,
    }
}

fn underline_of(code: u32) -> UnderlineStyle {
    match code {
        1 => UnderlineStyle::Single,
        2 => UnderlineStyle::Double,
        3 => UnderlineStyle::Curly,
        4 => UnderlineStyle::Dotted,
        5 => UnderlineStyle::Dashed,
        _ => UnderlineStyle::NoLine,
    }
}

fn role_code(role: Role) -> u32 {
    match role {
        Role::Ordinary => 0,
        Role::WideHead => 1,
        Role::WideTail => 2,
        Role::Padding => 3,
    }
}

fn role_of(code: u32) -> Role {
    match code {
        1 => Role::WideHead,
        2 => Role::WideTail,
        3 => Role::Padding,
        _ => Role::Ordinary,
    }
}

/// One cell: character, style, colors, layout role and flags.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(C, align(16))]
pub(crate) struct Cell {
    pub(crate) text: u32,
    pub(crate) fg: u32,
    pub(crate) bg: u32,
    pub(crate) ul: u32,
}

impl Cell {
    /// All bits zero (character 0, default colors, no flags).
    pub(crate) const ZERO: Cell = Cell {
        text: 0,
        fg: 0,
        bg: 0,
        ul: 0,
    };

    /// A space with default colors and nothing else.
    pub(crate) const DEFAULT: Cell = Cell {
        text: ' ' as u32,
        ..Cell::ZERO
    };

    pub(crate) fn ch(self) -> char {
        char::from_u32(self.text & CHAR_BITS).unwrap_or(' ')
    }

    pub(crate) fn with_char(self, ch: char) -> Cell {
        Cell {
            text: (self.text & !CHAR_BITS) | ch as u32,
            ..self
        }
    }

    pub(crate) fn role(self) -> Role {
        role_of((self.fg & ROLE_BITS) >> ROLE_SHIFT)
    }

    pub(crate) fn with_role(self, role: Role) -> Cell {
        Cell {
            fg: (self.fg & !ROLE_BITS) | role_code(role) << ROLE_SHIFT,
            ..self
        }
    }

    pub(crate) fn is_wide(self) -> bool {
        self.fg & ROLE_BITS == 1 << ROLE_SHIFT
    }

    pub(crate) fn is_tail(self) -> bool {
        self.fg & ROLE_BITS == 2 << ROLE_SHIFT
    }

    pub(crate) fn is_padding(self) -> bool {
        self.fg & ROLE_BITS == 3 << ROLE_SHIFT
    }

    /// Whether the cell is a right half or a padding cell (drawn blank,
    /// skipped by text extraction).
    pub(crate) fn is_filler(self) -> bool {
        self.fg & (2 << ROLE_SHIFT) != 0
    }

    pub(crate) fn has_role(self) -> bool {
        self.fg & ROLE_BITS != 0
    }

    pub(crate) fn wraps(self) -> bool {
        self.fg & WRAP != 0
    }

    pub(crate) fn set_wrap(&mut self, on: bool) {
        if on {
            self.fg |= WRAP;
        } else {
            self.fg &= !WRAP;
        }
    }

    pub(crate) fn has_zw(self) -> bool {
        self.fg & ZERO_WIDTH != 0
    }

    /// Whether the cell is a space a tab moved the cursor over.
    pub(crate) fn is_tab_fill(self) -> bool {
        self.text & TAB_FILL != 0 && self.ch() == ' '
    }

    pub(crate) fn linked(self) -> bool {
        self.text & LINK != 0
    }

    /// Whether the cell has data in its line's extras.
    pub(crate) fn has_extras(self) -> bool {
        self.text & LINK != 0 || self.fg & ZERO_WIDTH != 0
    }

    pub(crate) fn has(self, attr: u32) -> bool {
        self.text & attr != 0
    }

    pub(crate) fn underline(self) -> UnderlineStyle {
        underline_of((self.text & UNDERLINE_BITS) >> UNDERLINE_SHIFT)
    }

    pub(crate) fn fg_color(self) -> Color {
        self.fg & COLOR_BITS
    }

    pub(crate) fn bg_color(self) -> Color {
        self.bg & COLOR_BITS
    }

    pub(crate) fn ul_color(self) -> Color {
        self.ul & COLOR_BITS
    }

    /// A plain space keeping this cell's colors and attributes (what a wide
    /// character becomes when one of its halves is cut). The zero-width
    /// characters go; the hyperlink stays with the style.
    pub(crate) fn as_plain_space(self) -> Cell {
        Cell {
            text: (self.text & !CHAR_BITS) | ' ' as u32,
            fg: self.fg & !(ROLE_BITS | ZERO_WIDTH),
            ..self
        }
    }

    /// "Blank" as ED 2, reflow and wrapping define it: a space
    /// or tab with default colors, no inverse, underline or strike, no
    /// soft-wrap flag, no role and no zero-width characters.
    pub(crate) fn is_blank(self) -> bool {
        let ch = self.text & CHAR_BITS;
        (ch == ' ' as u32 || ch == '\t' as u32)
            && self.text & (INVERSE | STRIKE | UNDERLINE_BITS) == 0
            && self.fg & (COLOR_BITS | ROLE_BITS | WRAP | ZERO_WIDTH | OUTPUT_END) == 0
            && self.bg & COLOR_BITS == 0
    }

    /// The style words without the character, role, wrap and zero-width
    /// flags: what a run of cells shares in compacted storage.
    pub(crate) fn style_key(self) -> (u32, u32, u32, u32) {
        (
            self.text & STYLE_BITS,
            self.fg & (COLOR_BITS | WRAP | OUTPUT_END),
            self.bg,
            self.ul,
        )
    }
}

/// The template: the style newly written cells take.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Pen {
    /// A cell with character 0 and the template's attributes and colors
    /// (and the link bit when `link` is set).
    pub(crate) base: Cell,
    pub(crate) link: Option<Arc<str>>,
}

impl Default for Pen {
    fn default() -> Pen {
        Pen {
            base: Cell::ZERO,
            link: None,
        }
    }
}

impl Pen {
    /// The cell this template writes for `ch` (an ordinary cell).
    pub(crate) fn cell(&self, ch: char) -> Cell {
        Cell {
            text: self.base.text | ch as u32,
            ..self.base
        }
    }

    /// An erased cell: a space with the template's background only.
    pub(crate) fn blank(&self) -> Cell {
        Cell {
            bg: self.base.bg,
            ..Cell::DEFAULT
        }
    }

    pub(crate) fn set_attr(&mut self, attr: u32, on: bool) {
        if on {
            self.base.text |= attr;
        } else {
            self.base.text &= !attr;
        }
    }

    pub(crate) fn set_underline(&mut self, style: UnderlineStyle) {
        self.base.text =
            (self.base.text & !UNDERLINE_BITS) | underline_code(style) << UNDERLINE_SHIFT;
    }

    pub(crate) fn set_link(&mut self, link: Option<Arc<str>>) {
        self.set_attr(LINK, link.is_some());
        self.link = link;
    }

    /// SGR 0: default colors, no attributes, no underline color; the
    /// hyperlink stays.
    pub(crate) fn reset_style(&mut self) {
        self.base = Cell {
            text: self.base.text & LINK,
            ..Cell::ZERO
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cell_is_sixteen_bytes() {
        assert_eq!(std::mem::size_of::<Cell>(), 16);
    }

    #[test]
    fn colors_round_trip() {
        assert_eq!(paint_of(0), None);
        assert_eq!(paint_of(palette(7)), Some(Paint::Palette(7)));
        assert_eq!(paint_of(palette(255)), Some(Paint::Palette(255)));
        assert_eq!(paint_of(rgb(1, 2, 3)), Some(Paint::Rgb(0x010203)));
    }

    #[test]
    fn roles_and_flags_are_independent_of_color() {
        let mut c = Pen::default().cell('x').with_role(Role::WideTail);
        c.fg |= palette(9);
        c.set_wrap(true);
        assert_eq!(c.role(), Role::WideTail);
        assert_eq!(c.fg_color(), palette(9));
        assert!(c.wraps() && c.is_filler() && !c.is_padding());
        let s = c.as_plain_space();
        assert_eq!(s.role(), Role::Ordinary);
        assert_eq!(s.ch(), ' ');
        assert!(s.wraps());
    }
}
