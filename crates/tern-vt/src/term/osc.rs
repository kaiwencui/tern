//! Operating system commands.

use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use tern_types::CursorShape;

use super::{TITLE_LIMIT, Term};
use crate::decode::Osc;
use crate::{ClipboardRead, ColorQuery};
use crate::{CursorLook, ProgressState, Report, SLOT_CURSOR, SLOT_FOREGROUND};

/// A decimal number: one or more ASCII digits and nothing else; `None`
/// otherwise. Large values saturate.
fn decimal(bytes: &[u8]) -> Option<u32> {
    if bytes.is_empty() || !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    Some(bytes.iter().fold(0u32, |v, &d| {
        v.saturating_mul(10).saturating_add((d - b'0') as u32)
    }))
}

/// A palette index: a decimal number 0-255.
fn palette_index(bytes: &[u8]) -> Option<usize> {
    decimal(bytes).filter(|&v| v <= 255).map(|v| v as usize)
}

/// The parameters that are valid UTF-8, joined with `;`.
fn joined<'a>(params: impl Iterator<Item = &'a [u8]>) -> String {
    let mut out = String::new();
    for (i, s) in params
        .filter_map(|p| std::str::from_utf8(p).ok())
        .enumerate()
    {
        if i > 0 {
            out.push(';');
        }
        out.push_str(s);
    }
    out
}

/// One part of a color specification: 1 to `max` hex digits and nothing
/// else (Xlib's color string grammar: `h | hh | hhh | hhhh` for `rgb:`).
fn hex_part(part: &[u8], max: usize) -> Option<(u64, u32)> {
    if part.is_empty() || part.len() > max || !part.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    let v = part.iter().fold(0u64, |v, &d| {
        v << 4 | (d as char).to_digit(16).unwrap_or(0) as u64
    });
    Some((v, part.len() as u32))
}

/// A color specification as 0xRRGGBB.
pub(crate) fn parse_color(spec: &[u8]) -> Option<u32> {
    let bytes = if let Some(hex) = spec.strip_prefix(b"#") {
        hash_color(hex)?
    } else {
        rgb_color(spec.strip_prefix(b"rgb:")?)?
    };
    Some((bytes[0] as u32) << 16 | (bytes[1] as u32) << 8 | bytes[2] as u32)
}

/// `#` and hex digits, split into three parts.
fn hash_color(hex: &[u8]) -> Option<[u8; 3]> {
    let third = hex.len() / 3;
    let parts = [&hex[..third], &hex[third..2 * third], &hex[2 * third..]];
    let mut out = [0u8; 3];
    for (o, part) in out.iter_mut().zip(parts) {
        let (v, k) = hex_part(part, 16)?;
        *o = (v.wrapping_mul(16) >> (4 * (k - 1))) as u8;
    }
    Some(out)
}

/// `rgb:` and three parts separated by `/`.
fn rgb_color(rest: &[u8]) -> Option<[u8; 3]> {
    let mut parts = rest.split(|&b| b == b'/');
    let mut out = [0u8; 3];
    for o in &mut out {
        let (v, k) = hex_part(parts.next()?, 4)?;
        *o = (255 * v / ((1u64 << (4 * k)) - 1)) as u8;
    }
    if parts.next().is_some() {
        return None;
    }
    Some(out)
}

/// Percent-decoding for OSC 7: `%` and two hex digits become that byte.
fn percent_decode(text: &str) -> Option<String> {
    let b = text.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |j: usize| b.get(j).and_then(|&c| (c as char).to_digit(16));
        if b[i] == b'%'
            && let (Some(h), Some(l)) = (hex(i + 1), hex(i + 2))
        {
            out.push((h * 16 + l) as u8);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8(out).ok().filter(|s| s.starts_with('/'))
}

/// This machine's host name.
fn host_name() -> String {
    let mut buf = [0u8; 256];
    // SAFETY: `buf` is valid for writes of `buf.len()` bytes for the whole
    // call; gethostname writes at most that many.
    let ok = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) } == 0;
    if !ok {
        return String::new();
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).into_owned()
}

fn strip_local(host: &str) -> &[u8] {
    let b = host.as_bytes();
    match b.split_last_chunk::<6>() {
        Some((stem, tail)) if tail.eq_ignore_ascii_case(b".local") => stem,
        _ => b,
    }
}

/// The working directory an OSC 7 value names.
fn working_directory(value: &str) -> Option<String> {
    let value = value.trim();
    if value.starts_with('/') {
        return percent_decode(value);
    }
    let rest = value
        .strip_prefix("file://")
        .or_else(|| value.strip_prefix("kitty-shell-cwd://"))?;
    let slash = rest.find('/')?;
    let host = &rest[..slash];
    let known = host.is_empty()
        || host.eq_ignore_ascii_case("localhost")
        || strip_local(host).eq_ignore_ascii_case(strip_local(&host_name()));
    if !known {
        return None;
    }
    percent_decode(&rest[slash..])
}

/// OSC 133;D's exit status: an optional `-` and 1-10 digits that fit an i32.
fn exit_status(param: &[u8]) -> Option<i32> {
    let digits = param.strip_prefix(b"-").unwrap_or(param);
    if digits.is_empty() || digits.len() > 10 || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(param).ok()?.parse().ok()
}

impl Term {
    pub(crate) fn osc_dispatch(&mut self, osc: &Osc<'_>, bell: bool) {
        let Some(command) = osc.get(0) else { return };
        let n = osc.len();
        match command {
            b"0" | b"2" if n >= 2 => {
                let mut title = joined(osc.from(1)).trim().to_owned();
                if title.len() > TITLE_LIMIT {
                    let mut end = TITLE_LIMIT;
                    while !title.is_char_boundary(end) {
                        end -= 1;
                    }
                    title.truncate(end);
                }
                self.title = Some(title);
                self.report_title();
            }
            b"4" => self.palette_colors(osc, bell),
            b"7" if n >= 2 => {
                self.cwd = working_directory(&joined(osc.from(1)));
                self.redraw = true;
            }
            b"8" if n >= 3 => self.hyperlink(osc),
            b"9" => self.notify_or_progress(osc),
            b"10" | b"11" | b"12" if n >= 2 => {
                let first = SLOT_FOREGROUND + (command[1] - b'0') as usize;
                for (slot, spec) in (first..=SLOT_CURSOR).zip(osc.from(1)) {
                    let number = slot - SLOT_FOREGROUND + 10;
                    self.color_command(slot, spec, number.to_string(), bell);
                }
            }
            b"50" => self.cursor_shape_command(osc.get(1).unwrap_or_default()),
            b"52" if n >= 3 => self.clipboard(osc, bell),
            b"104" => match osc.get(1) {
                None | Some(b"") => (0..256).for_each(|slot| self.set_slot(slot, None)),
                Some(_) => osc
                    .from(1)
                    .filter_map(palette_index)
                    .for_each(|slot| self.set_slot(slot, None)),
            },
            b"110" | b"111" | b"112" => {
                self.set_slot(SLOT_FOREGROUND + (command[2] - b'0') as usize, None)
            }
            b"133" => self.shell_integration(osc),
            b"777" => self.notify_777(osc),
            _ => {}
        }
    }

    /// Sets or unsets a color slot; a change to a slot other than the
    /// cursor's damages the whole view.
    fn set_slot(&mut self, slot: usize, color: Option<u32>) {
        if self.colors[slot] != color {
            self.colors[slot] = color;
            if slot != SLOT_CURSOR {
                self.touch_all();
            }
        }
    }

    /// Resolve program overrides here. A later sequence in this same read
    /// can change them before the consumer gets the reports.
    pub(super) fn query_color(&mut self, query: ColorQuery) {
        match self.colors[query.slot()] {
            Some(color) => self.reply(query.answer(color)),
            None => self.report(Report::ColorQuery(query)),
        }
    }

    /// One `slot ; spec` of OSC 4/10/11/12: set, query or nothing.
    fn color_command(&mut self, slot: usize, spec: &[u8], prefix: String, bell: bool) {
        if spec == b"?" {
            self.query_color(ColorQuery::color(slot, prefix, bell));
        } else if let Some(color) = parse_color(spec) {
            self.set_slot(slot, Some(color));
        }
    }

    fn palette_colors(&mut self, osc: &Osc<'_>, bell: bool) {
        let n = osc.len() - 1;
        if n == 0 || !n.is_multiple_of(2) {
            return;
        }
        for pair in 0..n / 2 {
            let (index, spec) = (osc.get(1 + 2 * pair), osc.get(2 + 2 * pair));
            if let (Some(slot), Some(spec)) = (index.and_then(palette_index), spec) {
                self.color_command(slot, spec, format!("4;{slot}"), bell);
            }
        }
    }

    fn hyperlink(&mut self, osc: &Osc<'_>) {
        let mut uri = String::new();
        for (i, p) in osc.from(2).enumerate() {
            if i > 0 {
                uri.push(';');
            }
            uri.push_str(std::str::from_utf8(p).unwrap_or(""));
        }
        let link = (!uri.is_empty()).then(|| Arc::from(uri));
        self.cursor_mut().pen.set_link(link);
    }

    fn notify_or_progress(&mut self, osc: &Osc<'_>) {
        if osc.get(1) == Some(b"4") {
            let percent = osc.get(3).and_then(palette_index).unwrap_or(0).min(100) as u8;
            let state = match osc.get(2) {
                Some(b"0") => ProgressState::Cleared,
                Some(b"1") => ProgressState::Normal(percent),
                Some(b"2") => ProgressState::Failed(percent),
                Some(b"3") => ProgressState::Busy,
                Some(b"4") => ProgressState::Paused(percent),
                _ => return,
            };
            self.report(Report::ProgressChanged(state));
            return;
        }
        let body = joined(osc.from(1)).trim().to_owned();
        if !body.is_empty() {
            self.report(Report::Notification { title: None, body });
        }
    }

    fn notify_777(&mut self, osc: &Osc<'_>) {
        if osc.get(1) != Some(b"notify") || osc.len() < 3 {
            return;
        }
        let title = (osc.len() > 3)
            .then(|| osc.get(2))
            .flatten()
            .and_then(|p| std::str::from_utf8(p).ok())
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_owned);
        let body = joined(osc.from(if osc.len() > 3 { 3 } else { 2 }))
            .trim()
            .to_owned();
        if !body.is_empty() || title.is_some() {
            self.report(Report::Notification { title, body });
        }
    }

    fn clipboard(&mut self, osc: &Osc<'_>, bell: bool) {
        let target = osc.get(1).and_then(|t| t.first().copied()).unwrap_or(b'c');
        if !matches!(target, b'c' | b'p' | b's') {
            return;
        }
        let data = osc.get(2).unwrap_or_default();
        if data == b"?" {
            self.report(Report::ClipboardRead(ClipboardRead::new(target, bell)));
        } else if let Some(text) = STANDARD
            .decode(data)
            .ok()
            .and_then(|b| String::from_utf8(b).ok())
        {
            self.report(Report::ClipboardWrite(text));
        }
    }

    /// OSC 50.
    fn cursor_shape_command(&mut self, param: &[u8]) {
        let form = match param.strip_prefix(b"CursorShape=").and_then(|r| r.first()) {
            Some(b'0') => CursorShape::Block,
            Some(b'1') => CursorShape::Bar,
            Some(b'2') => CursorShape::Underline,
            _ => return,
        };
        let blinks = self.cursor_look().blinks;
        self.program_look = Some(CursorLook { form, blinks });
    }

    /// OSC 133.
    fn shell_integration(&mut self, osc: &Osc<'_>) {
        match osc.get(1).and_then(|k| k.first()) {
            Some(b'A') => self.mark_line(true),
            Some(b'C') => {
                self.mark_line(false);
                self.report(Report::CommandStarted);
            }
            Some(b'D') => {
                self.mark_output_end();
                let status = osc.get(2).and_then(exit_status);
                self.report(Report::CommandFinished(status));
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_specifications() {
        assert_eq!(parse_color(b"#abc"), Some(0xa0b0c0));
        assert_eq!(parse_color(b"#aabbcc"), Some(0xaabbcc));
        assert_eq!(parse_color(b"#1234567"), Some(0x123456));
        assert_eq!(parse_color(b"rgb:f/e/d"), Some(0xffeedd));
        assert_eq!(parse_color(b"rgb:1234/5678/9abc"), Some(0x12569a));
        assert_eq!(parse_color(b"rgb:+f/e/d"), None);
        assert_eq!(parse_color(b"rgb:f/+e/d"), None);
        assert_eq!(parse_color(b"#+ab+cd+ef"), None);
        assert_eq!(parse_color(b"rgb:+/e/d"), None);
        assert_eq!(parse_color(b"rgb:-f/e/d"), None);
        assert_eq!(parse_color(b"rgb:1/2/3/4"), None);
        assert_eq!(parse_color(b"#ab"), None);
        assert_eq!(parse_color(b"red"), None);
        assert_eq!(parse_color(b"#"), None);
    }

    #[test]
    fn working_directories() {
        assert_eq!(
            working_directory("file:///tmp/a%20b"),
            Some("/tmp/a b".into())
        );
        assert_eq!(
            working_directory("file://localhost/var"),
            Some("/var".into())
        );
        assert_eq!(working_directory("/usr"), Some("/usr".into()));
        assert_eq!(working_directory("file://elsewhere.example/x"), None);
        assert_eq!(working_directory("file://host"), None);
        assert_eq!(working_directory("x"), None);
        assert_eq!(working_directory("/a%zz%41"), Some("/a%zzA".into()));
        assert_eq!(working_directory("/%ff"), None);
    }

    #[test]
    fn exit_statuses() {
        assert_eq!(exit_status(b"0"), Some(0));
        assert_eq!(exit_status(b"-12"), Some(-12));
        assert_eq!(exit_status(b"2147483648"), None);
        assert_eq!(exit_status(b"aid=3"), None);
        assert_eq!(exit_status(b""), None);
    }
}
