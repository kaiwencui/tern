//! Control sequences: the dispatch table.

use tern_types::{CursorShape, MouseEncoding, MouseTracking};

use super::{STACK_LIMIT, TITLE_STACK_LIMIT, Term};
use crate::decode::{Csi, Params};
use crate::{ColorQuery, PixelSizeQuery};
use crate::{CursorLook, Report, SLOT_BACKGROUND};

/// The kitty keyboard flag bits that exist.
const KITTY_BITS: u8 = 0x1f;

/// Secondary Device Attributes (`CSI > 1 ; Pv ; 0 c`), with `Pv` built at
/// compile time from the crate version as `major * 10000 + minor * 100 + patch`.
const DA2_REPLY: &[u8] = {
    const BUF: ([u8; 32], usize) = da2_reply(env!("CARGO_PKG_VERSION"));
    BUF.0.split_at(BUF.1).0
};

const fn da2_reply(version: &str) -> ([u8; 32], usize) {
    let v = version.as_bytes();
    let mut parts = [0u64; 3];
    let (mut part, mut i) = (0, 0);
    while i < v.len() && part < 3 {
        let b = v[i];
        if b.is_ascii_digit() {
            parts[part] = parts[part] * 10 + (b - b'0') as u64;
        } else if b == b'.' {
            part += 1;
        } else {
            break;
        }
        i += 1;
    }
    let pv = parts[0] * 10_000 + parts[1] * 100 + parts[2];
    let mut digits = [0u8; 20];
    let mut dlen = 0;
    let mut n = pv;
    loop {
        digits[dlen] = b'0' + (n % 10) as u8;
        dlen += 1;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    let mut out = [0u8; 32];
    let prefix = b"\x1b[>1;";
    let mut len = 0;
    while len < prefix.len() {
        out[len] = prefix[len];
        len += 1;
    }
    while dlen > 0 {
        dlen -= 1;
        out[len] = digits[dlen];
        len += 1;
    }
    let suffix = b";0c";
    let mut j = 0;
    while j < suffix.len() {
        out[len] = suffix[j];
        len += 1;
        j += 1;
    }
    (out, len)
}

impl Term {
    pub(crate) fn csi_dispatch(&mut self, csi: &Csi<'_>) {
        let p = csi.params;
        let fin = csi.fin;
        if fin == b'm' && csi.inter.is_empty() {
            return self.sgr(p);
        }
        let y = self.cursor().y as i64;
        let x = self.cursor().x as i64;
        match csi.inter {
            b"" => match fin {
                b'@' => self.shift_chars(p.or(0, 1) as usize, true),
                b'A' => self.cursor_up(p.or(0, 1) as i64),
                b'B' => self.cursor_down(p.or(0, 1) as i64),
                b'e' => self.move_to(y + p.or(0, 1) as i64, x),
                b'C' | b'a' => self.move_columns(p.or(0, 1) as i64),
                b'D' => self.move_columns(-(p.or(0, 1) as i64)),
                b'E' => self.move_to(y + p.or(0, 1) as i64, 0),
                b'F' => self.move_to(y - p.or(0, 1) as i64, 0),
                b'G' | b'`' => self.move_to(y, p.or(0, 1) as i64 - 1),
                b'H' | b'f' => self.place(p.or(0, 1) as i64 - 1, p.or(1, 1) as i64 - 1),
                b'd' => self.place(p.or(0, 1) as i64 - 1, x),
                b'I' => self.tab_forward(p.or(0, 1)),
                b'Z' => self.tab_backward(p.or(0, 1)),
                b'J' => self.erase_in_display(p.get(0)),
                b'K' => self.erase_in_line(p.get(0)),
                b'L' => self.insert_lines(p.or(0, 1) as usize),
                b'M' => self.delete_lines(p.or(0, 1) as usize),
                b'P' => self.shift_chars(p.or(0, 1) as usize, false),
                b'S' => self.scroll_up(self.top, self.bottom, p.or(0, 1) as usize),
                b'T' => self.scroll_down(self.top, self.bottom, p.or(0, 1) as usize),
                b'X' => self.erase_chars(p.or(0, 1) as usize),
                b'b' => self.repeat(p.or(0, 1)),
                b'c' if p.get(0) == 0 => self.primary_attributes(),
                b'g' => self.clear_tabs(p.get(0)),
                b'h' | b'l' => self.ansi_modes(p, fin == b'h'),
                b'n' => self.status_report(p.get(0)),
                b'r' => self.set_region(p.get(0), p.get(1)),
                b's' => self.save_cursor(),
                b'u' => self.restore_cursor(),
                b't' => self.window_op(p.get(0)),
                _ => {}
            },
            b"?" => match fin {
                b'h' | b'l' => self.dec_modes(p, fin == b'h'),
                b'n' if p.get(0) == 996 => {
                    self.report(Report::ColorQuery(ColorQuery::scheme(SLOT_BACKGROUND)))
                }
                b'u' => {
                    // The flags in effect, which CSI = u may have changed
                    // since the last push.
                    self.reply(format!("\x1b[?{}u", self.kitty_flags));
                }
                _ => {}
            },
            b">" => match fin {
                b'c' if p.get(0) == 0 => self.reply(DA2_REPLY),
                b'q' if p.get(0) == 0 => {
                    let version = concat!("\x1bP>|Tern ", env!("CARGO_PKG_VERSION"), "\x1b\\");
                    self.reply(version.as_bytes());
                }
                b'u' => self.kitty_push(p.get(0)),
                _ => {}
            },
            b"=" if fin == b'u' => self.kitty_set(p.get(0), p.get(1)),
            b"<" if fin == b'u' => self.kitty_pop(p.or(0, 1)),
            b"$" if fin == b'p' => self.ansi_mode_report(p.get(0)),
            b"?$" if fin == b'p' => self.dec_mode_report(p.get(0)),
            b" " if fin == b'q' => self.cursor_style(p.get(0)),
            _ => {}
        }
    }

    /// DA1 (also ESC Z).
    pub(crate) fn primary_attributes(&mut self) {
        self.reply(&b"\x1b[?6c"[..]);
    }

    /// DSR.
    fn status_report(&mut self, what: u16) {
        match what {
            5 => self.reply(&b"\x1b[0n"[..]),
            6 => {
                // In origin mode lines count from the top of the region.
                let origin = if self.modes.origin { self.top } else { 0 };
                let c = self.cursor();
                let line = (c.y as i64 - origin as i64 + 1).max(1);
                let text = format!("\x1b[{line};{}R", c.x + 1);
                self.reply(text);
            }
            _ => {}
        }
    }

    /// XTWINOPS.
    fn window_op(&mut self, op: u16) {
        match op {
            14 => self.report(Report::PixelSizeQuery(PixelSizeQuery::new())),
            18 => {
                let text = format!("\x1b[8;{};{}t", self.rows, self.cols);
                self.reply(text);
            }
            22 => {
                if self.titles.len() == TITLE_STACK_LIMIT {
                    self.titles.pop_front();
                }
                self.titles.push_back(self.title.clone());
            }
            23 => {
                if let Some(title) = self.titles.pop_back() {
                    self.title = title;
                    self.report_title();
                }
            }
            _ => {}
        }
    }

    // ---- Modes

    fn ansi_modes(&mut self, p: &Params, on: bool) {
        for i in 0..p.count() {
            match p.get(i) {
                4 => {
                    self.modes.insert = on;
                    if !on {
                        self.touch_all();
                    }
                }
                20 => self.modes.newline = on,
                _ => {}
            }
        }
    }

    fn dec_modes(&mut self, p: &Params, on: bool) {
        for i in 0..p.count() {
            self.dec_mode(p.get(i), on);
        }
    }

    fn dec_mode(&mut self, mode: u16, on: bool) {
        let m = &mut self.modes;
        match mode {
            1 => m.app_cursor = on,
            3 => self.column_mode(),
            6 => {
                m.origin = on;
                if on {
                    self.home();
                }
            }
            7 => m.autowrap = on,
            12 if self.blink_mode => {
                let form = self.cursor_look().form;
                self.program_look = Some(CursorLook { form, blinks: on });
                self.redraw = true;
            }
            // Otherwise mode 12 changes nothing.
            25 => m.show_cursor = on,
            1000 | 1002 | 1003 => {
                let which = match mode {
                    1000 => MouseTracking::Click,
                    1002 => MouseTracking::Drag,
                    _ => MouseTracking::Motion,
                };
                if on {
                    m.mouse = which;
                } else if m.mouse == which {
                    m.mouse = MouseTracking::Off;
                }
                self.redraw = true;
            }
            1004 => m.focus = on,
            1005 | 1006 => {
                let which = if mode == 1005 {
                    MouseEncoding::Utf8
                } else {
                    MouseEncoding::Sgr
                };
                if on {
                    m.mouse_encoding = which;
                } else if m.mouse_encoding == which {
                    m.mouse_encoding = MouseEncoding::Default;
                }
            }
            1007 => m.alt_scroll = on,
            1042 => m.bell_urgent = on,
            1049 => {
                if on {
                    self.enter_alternate();
                } else {
                    self.leave_alternate();
                }
            }
            2004 => m.bracketed_paste = on,
            2026 => self.set_sync(on),
            2031 => m.scheme_reports = on,
            _ => {}
        }
    }

    /// DECRQM for ANSI modes.
    fn ansi_mode_report(&mut self, mode: u16) {
        let state = match mode {
            4 => Some(self.modes.insert),
            20 => Some(self.modes.newline),
            _ => None,
        };
        let text = format!("\x1b[{mode};{}$y", mode_state(state));
        self.reply(text);
    }

    /// DECRQM for DEC private modes.
    fn dec_mode_report(&mut self, mode: u16) {
        let m = self.modes;
        let state = match mode {
            1 => Some(m.app_cursor),
            6 => Some(m.origin),
            7 => Some(m.autowrap),
            12 => Some(self.cursor_look().blinks),
            25 => Some(m.show_cursor),
            1000 => Some(m.mouse == MouseTracking::Click),
            1002 => Some(m.mouse == MouseTracking::Drag),
            1003 => Some(m.mouse == MouseTracking::Motion),
            1004 => Some(m.focus),
            1005 => Some(m.mouse_encoding == MouseEncoding::Utf8),
            1006 => Some(m.mouse_encoding == MouseEncoding::Sgr),
            1007 => Some(m.alt_scroll),
            1042 => Some(m.bell_urgent),
            1049 => Some(self.on_alt),
            2004 => Some(m.bracketed_paste),
            2026 => Some(self.sync.active),
            2031 => Some(m.scheme_reports),
            _ => None,
        };
        let text = format!("\x1b[?{mode};{}$y", mode_state(state));
        self.reply(text);
    }

    // ---- Cursor style

    /// DECSCUSR.
    fn cursor_style(&mut self, ps: u16) {
        let form = match ps {
            0 => {
                self.program_look = None;
                self.redraw = true;
                return;
            }
            1 | 2 => CursorShape::Block,
            3 | 4 => CursorShape::Underline,
            5 | 6 => CursorShape::Bar,
            _ => return,
        };
        self.program_look = Some(CursorLook {
            form,
            blinks: ps % 2 == 1,
        });
        self.redraw = true;
    }

    // ---- Kitty keyboard flags

    fn kitty_set(&mut self, flags: u16, how: u16) {
        let f = flags as u8 & KITTY_BITS;
        self.kitty_flags = match how {
            2 => self.kitty_flags | f,
            3 => self.kitty_flags & !f,
            _ => f,
        };
    }

    fn kitty_push(&mut self, flags: u16) {
        let f = flags as u8 & KITTY_BITS;
        let stack = &mut self.screen_mut().kitty;
        if stack.len() == STACK_LIMIT {
            stack.pop_front();
        }
        stack.push_back(f);
        self.kitty_flags = f;
    }

    fn kitty_pop(&mut self, n: u16) {
        let stack = &mut self.screen_mut().kitty;
        let keep = stack.len().saturating_sub(n as usize);
        stack.truncate(keep);
        self.kitty_flags = stack.back().copied().unwrap_or(0);
    }
}

/// DECRQM's Ps: 1 set, 2 reset, 0 not recognized.
fn mode_state(state: Option<bool>) -> u8 {
    match state {
        Some(true) => 1,
        Some(false) => 2,
        None => 0,
    }
}
