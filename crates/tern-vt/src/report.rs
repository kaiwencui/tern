//! The reports whose replies only the consumer can finish.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

use crate::{ClipboardRead, ColorQuery, PixelSizeQuery, Rgb};

/// What a color query's answer looks like.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum QueryForm {
    /// `OSC prefix ; rgb:... terminator` (OSC 4, 10, 11, 12).
    Color { prefix: String, bell: bool },
    /// `CSI ? 997 ; 1|2 n` (`CSI ? 996 n`).
    Scheme,
}

fn terminator(bell: bool) -> &'static [u8] {
    if bell { b"\x07" } else { b"\x1b\\" }
}

impl ColorQuery {
    pub(crate) fn color(slot: usize, prefix: String, bell: bool) -> ColorQuery {
        ColorQuery {
            slot,
            form: QueryForm::Color { prefix, bell },
        }
    }

    pub(crate) fn scheme(slot: usize) -> ColorQuery {
        ColorQuery {
            slot,
            form: QueryForm::Scheme,
        }
    }

    pub(crate) fn reply(&self, color: Rgb) -> Vec<u8> {
        let [b, g, r, _] = color.to_le_bytes();
        match &self.form {
            QueryForm::Color { prefix, bell } => {
                let mut out =
                    format!("\x1b]{prefix};rgb:{r:02x}{r:02x}/{g:02x}{g:02x}/{b:02x}{b:02x}")
                        .into_bytes();
                out.extend_from_slice(terminator(*bell));
                out
            }
            QueryForm::Scheme => scheme_report(color).to_vec(),
        }
    }
}

/// The color-scheme report (`CSI ? 997 ; 1 n` dark, `; 2 n` light) for a
/// default background: dark when its luma (ITU-R BT.601 weights) is at most
/// half.
pub(crate) fn scheme_report(background: Rgb) -> &'static [u8] {
    let [b, g, r, _] = background.to_le_bytes();
    let dark = 299 * r as u32 + 587 * g as u32 + 114 * b as u32 <= 127_500;
    if dark {
        b"\x1b[?997;1n"
    } else {
        b"\x1b[?997;2n"
    }
}

impl PixelSizeQuery {
    pub(crate) fn new() -> PixelSizeQuery {
        PixelSizeQuery { _private: () }
    }

    pub(crate) fn reply(
        width_cells: u16,
        height_cells: u16,
        cell_px_wide: u16,
        cell_px_high: u16,
    ) -> Vec<u8> {
        // Up to 65535 x 65535: in 32 bits, nothing wraps.
        let h = height_cells as u32 * cell_px_high as u32;
        let w = width_cells as u32 * cell_px_wide as u32;
        format!("\x1b[4;{h};{w}t").into_bytes()
    }
}

impl ClipboardRead {
    pub(crate) fn new(target: u8, bell: bool) -> ClipboardRead {
        ClipboardRead { target, bell }
    }

    pub(crate) fn reply(&self, text: &str) -> Vec<u8> {
        let mut out = b"\x1b]52;".to_vec();
        out.push(self.target);
        out.push(b';');
        out.extend_from_slice(STANDARD.encode(text).as_bytes());
        out.extend_from_slice(terminator(self.bell));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replies() {
        let q = ColorQuery::color(1, "4;1".into(), true);
        assert_eq!(q.reply(0x1a2b3c), b"\x1b]4;1;rgb:1a1a/2b2b/3c3c\x07");
        assert_eq!(ColorQuery::scheme(257).reply(0x101112), b"\x1b[?997;1n");
        assert_eq!(ColorQuery::scheme(257).reply(0xffffff), b"\x1b[?997;2n");
        assert_eq!(PixelSizeQuery::reply(10, 4, 8, 16), b"\x1b[4;64;80t");
        assert_eq!(
            ClipboardRead::new(b'c', false).reply("hi"),
            b"\x1b]52;c;aGk=\x1b\\"
        );
    }
}
