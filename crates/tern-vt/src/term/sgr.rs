//! SGR: character attributes.

use super::Term;
use crate::UnderlineStyle;
use crate::cell::{BOLD, Color, DIM, HIDDEN, INVERSE, ITALIC, Pen, STRIKE, palette, rgb};
use crate::decode::Params;

/// Which color an extended-color parameter (38, 48, 58) sets.
#[derive(Clone, Copy)]
enum Target {
    Fg,
    Bg,
    Ul,
}

fn target(n: u16) -> Target {
    match n {
        38 => Target::Fg,
        48 => Target::Bg,
        _ => Target::Ul,
    }
}

/// Reads an extended color from `next(k)`, the k-th number after the
/// 38/48/58 (None when there are no more). Returns the color, if valid, and
/// how many numbers were taken.
fn extended_color(next: impl Fn(usize) -> Option<u16>) -> (Option<Color>, usize) {
    let byte = |k: usize| next(k).map(|n| u8::try_from(n).ok());
    let Some(kind) = next(0) else {
        return (None, 0);
    };
    match kind {
        5 => match byte(1) {
            Some(Some(i)) => (Some(palette(i)), 2),
            Some(None) => (None, 2),
            None => (None, 1),
        },
        2 => {
            let mut parts = [0u8; 3];
            for (k, part) in parts.iter_mut().enumerate() {
                match byte(k + 1) {
                    Some(Some(v)) => *part = v,
                    Some(None) => return (None, k + 2),
                    None => return (None, k + 1),
                }
            }
            (Some(rgb(parts[0], parts[1], parts[2])), 4)
        }
        _ => (None, 1),
    }
}

fn set_color(pen: &mut Pen, target: Target, color: Color) {
    match target {
        Target::Fg => pen.base.fg = color,
        Target::Bg => pen.base.bg = color,
        Target::Ul => pen.base.ul = color,
    }
}

impl Term {
    pub(crate) fn sgr(&mut self, p: &Params) {
        let pen = &mut self.cursor_mut().pen;
        if p.count() == 0 {
            pen.reset_style();
            return;
        }
        let mut i = 0;
        while i < p.count() {
            let group = p.group(i);
            let n = group.first().copied().unwrap_or(0);
            i += 1;
            if group.len() > 1 {
                match n {
                    4 => {
                        let style = match group {
                            [_, 0] => UnderlineStyle::NoLine,
                            [_, 2] => UnderlineStyle::Double,
                            [_, 3] => UnderlineStyle::Curly,
                            [_, 4] => UnderlineStyle::Dotted,
                            [_, 5] => UnderlineStyle::Dashed,
                            _ => UnderlineStyle::Single,
                        };
                        pen.set_underline(style);
                    }
                    38 | 48 | 58 => {
                        // `38:2::r:g:b`: with more than four numbers after
                        // the 38, the second (a color space) is skipped.
                        let after = &group[1..];
                        let skip = after.len() > 4;
                        let nth = |k: usize| {
                            if skip && k > 0 {
                                after.get(k + 1)
                            } else {
                                after.get(k)
                            }
                            .copied()
                        };
                        if let (Some(color), _) = extended_color(nth) {
                            set_color(pen, target(n), color);
                        }
                    }
                    _ => {}
                }
                continue;
            }
            match n {
                0 => pen.reset_style(),
                1 => pen.set_attr(BOLD, true),
                2 => pen.set_attr(DIM, true),
                3 => pen.set_attr(ITALIC, true),
                4 => pen.set_underline(UnderlineStyle::Single),
                7 => pen.set_attr(INVERSE, true),
                8 => pen.set_attr(HIDDEN, true),
                9 => pen.set_attr(STRIKE, true),
                21 => pen.set_attr(BOLD, false),
                22 => pen.set_attr(BOLD | DIM, false),
                23 => pen.set_attr(ITALIC, false),
                24 => pen.set_underline(UnderlineStyle::NoLine),
                27 => pen.set_attr(INVERSE, false),
                28 => pen.set_attr(HIDDEN, false),
                29 => pen.set_attr(STRIKE, false),
                30..=37 => pen.base.fg = palette((n - 30) as u8),
                39 => pen.base.fg = 0,
                40..=47 => pen.base.bg = palette((n - 40) as u8),
                49 => pen.base.bg = 0,
                59 => pen.base.ul = 0,
                90..=97 => pen.base.fg = palette((n - 90 + 8) as u8),
                100..=107 => pen.base.bg = palette((n - 100 + 8) as u8),
                38 | 48 | 58 => {
                    let (color, used) =
                        extended_color(|k| (i + k < p.count()).then(|| p.get(i + k)));
                    i += used;
                    if let Some(color) = color {
                        set_color(pen, target(n), color);
                    }
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn semicolons(nums: &[u16]) -> (Option<Color>, usize) {
        extended_color(|k| nums.get(k).copied())
    }

    #[test]
    fn extended_colors_take_only_what_they_need() {
        assert_eq!(semicolons(&[5, 300, 1]), (None, 2));
        assert_eq!(semicolons(&[7, 1]), (None, 1));
        assert_eq!(semicolons(&[5, 196]), (Some(palette(196)), 2));
        assert_eq!(semicolons(&[2, 1, 2]), (None, 3));
        assert_eq!(semicolons(&[2, 1, 2, 3, 9]), (Some(rgb(1, 2, 3)), 4));
        assert_eq!(semicolons(&[2, 1, 256, 3]), (None, 3));
        assert_eq!(semicolons(&[]), (None, 0));
    }
}
