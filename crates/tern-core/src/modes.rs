//! Packs the input-relevant terminal modes into one word so the parser thread
//! can publish them and the UI can read them without taking the terminal lock.

use tern_types::{Modes, MouseEncoding, MouseTracking};

const APP_CURSOR: u32 = 1 << 0;
const APP_KEYPAD: u32 = 1 << 1;
const BRACKETED_PASTE: u32 = 1 << 2;
const FOCUS_EVENTS: u32 = 1 << 3;
const ALT_SCREEN: u32 = 1 << 4;
const ALTERNATE_SCROLL: u32 = 1 << 5;
const LINE_FEED_NEW_LINE: u32 = 1 << 6;
const MOUSE_SHIFT: u32 = 8;
const ENCODING_SHIFT: u32 = 10;
const KITTY_SHIFT: u32 = 16;

pub(crate) fn pack(modes: Modes) -> u32 {
    let bit = |on: bool, b: u32| if on { b } else { 0 };
    let mouse: u32 = match modes.mouse {
        MouseTracking::Off => 0,
        MouseTracking::Click => 1,
        MouseTracking::Drag => 2,
        MouseTracking::Motion => 3,
    };
    let encoding: u32 = match modes.mouse_encoding {
        MouseEncoding::Default => 0,
        MouseEncoding::Utf8 => 1,
        MouseEncoding::Sgr => 2,
    };
    bit(modes.app_cursor, APP_CURSOR)
        | bit(modes.app_keypad, APP_KEYPAD)
        | bit(modes.bracketed_paste, BRACKETED_PASTE)
        | bit(modes.focus_events, FOCUS_EVENTS)
        | bit(modes.alt_screen, ALT_SCREEN)
        | bit(modes.alternate_scroll, ALTERNATE_SCROLL)
        | bit(modes.line_feed_new_line, LINE_FEED_NEW_LINE)
        | mouse << MOUSE_SHIFT
        | encoding << ENCODING_SHIFT
        | u32::from(modes.kitty_flags) << KITTY_SHIFT
}

pub(crate) fn unpack(bits: u32) -> Modes {
    Modes {
        app_cursor: bits & APP_CURSOR != 0,
        app_keypad: bits & APP_KEYPAD != 0,
        bracketed_paste: bits & BRACKETED_PASTE != 0,
        focus_events: bits & FOCUS_EVENTS != 0,
        alt_screen: bits & ALT_SCREEN != 0,
        alternate_scroll: bits & ALTERNATE_SCROLL != 0,
        mouse: match (bits >> MOUSE_SHIFT) & 3 {
            1 => MouseTracking::Click,
            2 => MouseTracking::Drag,
            3 => MouseTracking::Motion,
            _ => MouseTracking::Off,
        },
        mouse_encoding: match (bits >> ENCODING_SHIFT) & 3 {
            1 => MouseEncoding::Utf8,
            2 => MouseEncoding::Sgr,
            _ => MouseEncoding::Default,
        },
        kitty_flags: ((bits >> KITTY_SHIFT) & 0xff) as u8,
        line_feed_new_line: bits & LINE_FEED_NEW_LINE != 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tern_vt::{Emulator, Setup};

    #[test]
    fn a_new_terminals_modes_round_trip() {
        let modes = Emulator::new(&Setup::default(), 10, 2).mode_set().inputs;
        let m = unpack(pack(modes));
        assert_eq!(m, modes);
        assert!(m.alternate_scroll);
        assert!(!m.app_cursor && !m.bracketed_paste && !m.alt_screen);
        assert_eq!(m.mouse, MouseTracking::Off);
        assert_eq!(m.mouse_encoding, MouseEncoding::Default);
        assert_eq!(m.kitty_flags, 0);
    }

    #[test]
    fn every_field_round_trips() {
        let modes = Modes {
            app_cursor: true,
            app_keypad: true,
            bracketed_paste: true,
            focus_events: true,
            alt_screen: true,
            alternate_scroll: false,
            mouse: MouseTracking::Drag,
            mouse_encoding: MouseEncoding::Sgr,
            kitty_flags: 1 | 8,
            line_feed_new_line: true,
        };
        assert_eq!(unpack(pack(modes)), modes);
        for mouse in [
            MouseTracking::Off,
            MouseTracking::Click,
            MouseTracking::Motion,
        ] {
            for mouse_encoding in [MouseEncoding::Default, MouseEncoding::Utf8] {
                let m = Modes {
                    mouse,
                    mouse_encoding,
                    kitty_flags: 31,
                    ..Modes::default()
                };
                assert_eq!(unpack(pack(m)), m);
            }
        }
    }

    #[test]
    fn modes_a_program_sets_are_published() {
        let mut term = Emulator::new(&Setup::default(), 10, 2);
        term.consume(b"\x1b[?1h\x1b[?1000h\x1b[?1003h\x1b[?1005h\x1b[?2004h\x1b[>5u\x1b[?1049h");
        let m = unpack(pack(term.mode_set().inputs));
        assert!(m.app_cursor && m.bracketed_paste && m.alt_screen);
        assert_eq!(m.mouse, MouseTracking::Motion);
        assert_eq!(m.mouse_encoding, MouseEncoding::Utf8);
        assert_eq!(m.kitty_flags, 0, "the other screen has a stack of its own");
        term.consume(b"\x1b[?1049l");
        assert_eq!(unpack(pack(term.mode_set().inputs)).kitty_flags, 5);
    }
}
