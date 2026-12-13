//! Behaviour tests through the public interface: each feeds a program's
//! output (or the app's calls) and looks at what can be seen.

use crate::*;

fn emu(cols: usize, rows: usize) -> Emulator {
    Emulator::new(&Setup::default(), cols, rows)
}

fn emu_with(setup: Setup, cols: usize, rows: usize) -> Emulator {
    Emulator::new(&setup, cols, rows)
}

/// The bytes of every reply made since the last call, joined.
fn replies(e: &mut Emulator) -> Vec<u8> {
    let mut reports = Vec::new();
    e.drain_reports(&mut reports);
    let mut out = Vec::new();
    for r in reports {
        if let Report::Reply(b) = r {
            out.extend_from_slice(&b);
        }
    }
    out
}

fn at(e: &Emulator) -> (usize, usize) {
    let c = e.cursor_place();
    (c.y, c.x)
}

fn point(y: i32, x: usize, half: Half) -> ViewPoint {
    ViewPoint { y, x, half }
}

// ---- Origin mode (A1)

#[test]
fn relative_moves_in_origin_mode_count_from_the_cursor() {
    let mut e = emu(10, 10);
    e.consume(b"\x1b[3;8r\x1b[?6h");
    assert_eq!(at(&e), (2, 0));
    e.consume(b"\x1b[3B");
    assert_eq!(at(&e), (5, 0), "CUD");
    e.consume(b"\x1b[2A");
    assert_eq!(at(&e), (3, 0), "CUU");
    e.consume(b"\x1b[5G");
    assert_eq!(at(&e), (3, 4), "CHA");
    e.consume(b"\x1b[2`");
    assert_eq!(at(&e), (3, 1), "HPA");
    e.consume(b"\x1b[E");
    assert_eq!(at(&e), (4, 0), "CNL");
    e.consume(b"\x1b[F");
    assert_eq!(at(&e), (3, 0), "CPL");
    e.consume(b"\x1b[e");
    assert_eq!(at(&e), (4, 0), "VPR");
    e.consume(b"\x1b[20B");
    assert_eq!(at(&e), (7, 0), "CUD stops at the bottom margin");
    e.consume(b"\x1b[20A");
    assert_eq!(at(&e), (2, 0), "CUU stops at the top margin");
    e.consume(b"\x1b[3;4H");
    assert_eq!(at(&e), (4, 3), "CUP");
    e.consume(b"\x1b[2d");
    assert_eq!(at(&e), (3, 3), "VPA");
}

#[test]
fn cursor_position_report_is_relative_to_the_region_in_origin_mode() {
    let mut e = emu(10, 10);
    e.consume(b"\x1b[3;8r\x1b[?6h\x1b[2;5H\x1b[6n");
    assert_eq!(replies(&mut e), b"\x1b[2;5R");
    e.consume(b"\x1b[?6l\x1b[4;6H\x1b[6n");
    assert_eq!(replies(&mut e), b"\x1b[4;6R");
}

// ---- Full reset during a synchronized update (A2)

#[test]
fn full_reset_ends_a_synchronized_update() {
    let mut e = emu(10, 3);
    e.consume(b"\x1b[?2026h");
    assert!(e.in_sync_update() && e.sync_expiry().is_some());
    e.consume(b"x\x1bcy");
    assert!(!e.in_sync_update());
    assert_eq!(e.sync_expiry(), None);
    assert!(e.take_sync_closed());
}

#[test]
fn watch_mode_stops_after_a_full_reset_that_ends_an_update() {
    let mut e = emu(10, 3);
    assert_eq!(
        e.consume_to_sync_edge(b"\x1b[?2026h"),
        (8, SyncEdge::Opened)
    );
    assert_eq!(e.consume_to_sync_edge(b"ab\x1bcde"), (4, SyncEdge::Closed));
    assert!(!e.in_sync_update());
    assert_eq!(e.sync_expiry(), None);
    // Without an update under way, a full reset is no edge.
    assert_eq!(e.consume_to_sync_edge(b"\x1bcde"), (4, SyncEdge::Exhausted));
}

#[test]
fn full_reset_in_a_local_message_ends_the_update() {
    let mut e = emu(10, 3);
    e.consume(b"\x1b[?2026h");
    e.write_local(b"\x1bc");
    assert!(!e.in_sync_update());
    assert_eq!(e.sync_expiry(), None);
}

// ---- The pending-wrap flag (A3, A7)

#[test]
fn backward_tab_clears_the_pending_wrap_flag() {
    let mut e = emu(10, 3);
    e.consume(b"abcdefghij\x1b[ZX");
    assert_eq!(e.view_text(), "abcdefghXj\n\n\n");
    assert_eq!(at(&e), (0, 9));
}

#[test]
fn line_feed_clears_the_pending_wrap_flag() {
    let mut e = emu(5, 3);
    e.consume(b"abcde\nX");
    assert_eq!(e.view_text(), "abcde\n    X\n\n");
    e.consume(b"\x1b[3;1Habcde\x1bDY");
    assert_eq!(e.view_text(), "    X\nabcde\n    Y\n");
    e.consume(b"\x1b[3;1Habcde\x1bEZ");
    assert_eq!(e.view_text(), "abcde\nabcde\nZ\n");
}

// ---- Mode 12 asked about (A4)

#[test]
fn asking_about_mode_12_changes_nothing() {
    let mut e = emu(10, 3);
    e.consume(b"\x1b[?12$p");
    assert_eq!(replies(&mut e), b"\x1b[?12;2$y");
    let blinking = Setup {
        default_look: CursorLook {
            form: CursorShape::Bar,
            blinks: true,
        },
        ..Setup::default()
    };
    e.reconfigure(&blinking);
    assert_eq!(e.cursor_look(), blinking.default_look);
}

// ---- Kitty keyboard flags asked about (A5)

#[test]
fn kitty_query_reports_the_flags_in_effect() {
    let mut e = emu(10, 3);
    e.consume(b"\x1b[>1u\x1b[=3;1u\x1b[?u");
    assert_eq!(replies(&mut e), b"\x1b[?3u");
    e.consume(b"\x1b[=4;2u\x1b[?u");
    assert_eq!(replies(&mut e), b"\x1b[?7u");
    e.consume(b"\x1b[<u\x1b[?u");
    assert_eq!(replies(&mut e), b"\x1b[?0u");
}

// ---- Delete line on line 0 (A9)

#[test]
fn delete_lines_from_the_top_line_keeps_them_out_of_the_history() {
    let mut e = emu(5, 3);
    e.consume(b"1\r\n2\r\n3\r\n4\r\n5");
    assert_eq!(e.history_len(), 2);
    // Select history line -1 ("2").
    e.move_view(ViewStep::ByLines(2));
    e.begin_selection(point(1, 0, Half::LeftHalf), SelectMode::WholeLines);
    e.move_view(ViewStep::Newest);
    e.consume(b"\x1b[H\x1b[M");
    assert_eq!(e.history_len(), 2);
    assert_eq!(e.view_text(), "4\n5\n\n");
    assert_eq!(e.selection_contents().as_deref(), Some("2\n"));
    e.consume(b"\x1b[2M");
    assert_eq!(e.history_len(), 2);
    assert_eq!(e.view_text(), "\n\n\n");
}

// ---- DECCOLM on one row (A10)

#[test]
fn column_mode_on_one_row_homes_the_cursor() {
    let mut e = emu(10, 1);
    e.consume(b"abc\x1b[?3h");
    assert_eq!(at(&e), (0, 0));
    assert_eq!(e.view_text(), "\n");
    let mut e = emu(10, 4);
    e.consume(b"\x1b[2;3r\x1b[4;5Habc\x1b[?3l");
    assert_eq!(at(&e), (0, 0));
    // The region is the whole screen again: a line feed at the bottom
    // scrolls everything.
    e.consume(b"top\x1b[4;1Hbottom\n");
    assert_eq!(e.view_text(), "\n\nbottom\n\n");
}

// ---- Block selection with crossed ends (A11)

#[test]
fn a_block_selection_whose_columns_cross_is_empty() {
    let mut e = emu(10, 4);
    e.consume(b"abcdefghij\r\nabcdefghij\r\nabcdefghij");
    // From the right half of column 3 to the left half of column 3, two
    // lines down: no column lies between.
    e.begin_selection(point(0, 3, Half::RightHalf), SelectMode::Rectangle);
    e.extend_selection(point(2, 3, Half::LeftHalf));
    assert!(!e.selection_present());
    assert_eq!(e.selection_span(), None);
    assert_eq!(e.selection_contents(), None);
    // A column between: one column.
    e.extend_selection(point(2, 5, Half::LeftHalf));
    assert_eq!(e.selection_contents().as_deref(), Some("e\ne\ne"));
}

// ---- Pixel size report (A12)

#[test]
fn pixel_size_report_does_not_wrap_at_16_bits() {
    assert_eq!(
        PixelSizeQuery::reply(300, 100, 300, 700),
        b"\x1b[4;70000;90000t"
    );
}

// ---- Rows growing under a selection (A13)

#[test]
fn growing_rows_keeps_the_selection_with_its_text() {
    let mut e = emu(10, 3);
    e.consume(b"l1\r\nl2\r\nl3\r\nl4\r\nl5");
    e.begin_selection(point(2, 0, Half::LeftHalf), SelectMode::Characters);
    e.extend_selection(point(2, 1, Half::RightHalf));
    e.set_size(10, 5);
    assert_eq!(e.view_text(), "l1\nl2\nl3\nl4\nl5\n");
    assert_eq!(e.selection_contents().as_deref(), Some("l5"));
    // A selection running from the history onto the screen.
    let mut e = emu(10, 3);
    e.consume(b"l1\r\nl2\r\nl3\r\nl4\r\nl5");
    e.move_view(ViewStep::ByLines(1));
    e.begin_selection(point(0, 0, Half::LeftHalf), SelectMode::Characters);
    e.move_view(ViewStep::Newest);
    e.extend_selection(point(2, 1, Half::RightHalf));
    e.set_size(10, 6);
    assert_eq!(e.selection_contents().as_deref(), Some("l2\nl3\nl4\nl5"));
}

// ---- Narrowing with a wide character at the cut (A14)

#[test]
fn narrowing_past_a_wide_character_keeps_the_cursor_on_its_cell() {
    // The cursor on the 'x' after a wide character that the cut moves to
    // the next line.
    let mut e = emu(8, 4);
    e.consume("abcd\u{4e2d}xy\r\x1b[6C".as_bytes());
    assert_eq!(at(&e), (0, 6));
    e.set_size(5, 4);
    assert!(!e.cursor_place().on_wide_tail);
    e.consume(b"Z");
    assert!(e.view_text().contains("\u{4e2d}Zy"), "{}", e.view_text());
    // The cursor on the wide character itself goes with it.
    let mut e = emu(8, 4);
    e.consume("abcd\u{4e2d}xy\r\x1b[4C".as_bytes());
    e.set_size(5, 4);
    e.consume(b"Z");
    assert!(e.view_text().contains("Z xy"), "{}", e.view_text());
}

// ---- Reflow and the saved cursor (A15)

#[test]
fn reflow_moves_the_saved_cursor_with_its_text() {
    let mut e = emu(10, 5);
    // Save the cursor on the 'x' of the second line, then go elsewhere.
    e.consume(b"0123456789abcdef\r\nuvwxyz\r\x1b[3C\x1b7\r\n\r\nend");
    e.set_size(5, 5);
    // The first line now takes four rows: "01234", "56789", "abcde", "f".
    e.consume(b"\x1b8X");
    assert!(e.view_text().contains("uvwXy\nz"), "{}", e.view_text());
    e.set_size(20, 5);
    e.consume(b"\x1b8Y");
    assert!(e.view_text().contains("uvwYyz"), "{}", e.view_text());
}

#[test]
fn fewer_rows_move_the_saved_cursor_with_its_text() {
    let mut e = emu(10, 5);
    e.consume(b"a\r\nb\r\nc\x1b7\r\nd\r\ne");
    e.set_size(10, 3);
    e.consume(b"\x1b8X");
    assert_eq!(e.view_text(), "cX\nd\ne\n");
}

// ---- Search in compacted lines (A6)

/// The same output in an engine that keeps every history line as cells and
/// in one that compacts them all: search finds the same matches.
#[test]
fn search_finds_the_same_in_compacted_lines() {
    // Every character whose lowercase differs from it, in runs that the
    // compacted form stores in each of its ways: one by one, as a repeat,
    // wide, joined to a cell, and across a wrapped line.
    let pool: Vec<char> = (0x80..0x20000u32)
        .filter_map(char::from_u32)
        .filter(|&c| crate::width::width(c).is_some_and(|w| w > 0))
        .filter(|&c| !c.to_lowercase().eq(std::iter::once(c)))
        .collect();
    let mut out = String::new();
    for (i, chunk) in pool.chunks(23).enumerate() {
        let line: String = chunk.iter().collect();
        out.push_str(&line);
        match i % 4 {
            0 => out.push_str(&chunk[0].to_string().repeat(6)),
            1 => out.push_str("e\u{130}\u{301}x\u{212a}"),
            2 => out.push_str("\u{ff2b}\u{ff49} \tk"),
            _ => {}
        }
        out.push_str("\r\n");
    }
    out.push_str("plain K and k and \u{212a} and I\u{307}\r\n");
    let hot = Setup {
        history_limit: 100_000,
        ..Setup::default()
    };
    let cold = Setup {
        flood_rows: 1,
        page_size: 512,
        ..hot
    };
    let (mut a, mut b) = (emu_with(hot, 37, 4), emu_with(cold, 37, 4));
    a.consume(out.as_bytes());
    b.consume(out.as_bytes());
    while b.compact(usize::MAX) {}
    assert!(
        b.scrollback_figures().compacted > 50,
        "{:?}",
        b.scrollback_figures()
    );
    assert_eq!(a.scrollback_figures().compacted, 0);
    let mut queries: Vec<String> = ('a'..='z').map(String::from).collect();
    queries.extend([" k", "\tk", "i\u{307}", "e\u{130}", "x\u{212a}"].map(String::from));
    for &c in &pool {
        queries.push(c.to_string());
        queries.push(c.to_lowercase().collect());
        queries.push(format!("{c}{c}"));
    }
    for q in &queries {
        assert_eq!(a.find_all(q), b.find_all(q), "query {q:?}");
    }
}

// ---- Scrolling down from line 0 under a selection in the history (A9b)

#[test]
fn scrolling_down_from_the_top_line_leaves_the_history_selection_alone() {
    for scroll in [&b"\x1b[H\x1bM"[..], b"\x1b[H\x1b[L", b"\x1b[T"] {
        let mut e = emu(5, 3);
        e.consume(b"1\r\n2\r\n3\r\n4\r\n5");
        e.move_view(ViewStep::ByLines(2));
        e.begin_selection(point(1, 0, Half::LeftHalf), SelectMode::WholeLines);
        e.move_view(ViewStep::Newest);
        e.consume(scroll);
        assert_eq!(e.view_text(), "\n3\n4\n");
        assert_eq!(e.selection_contents().as_deref(), Some("2\n"), "{scroll:?}");
    }
}

/// The character under the cursor.
fn under_cursor(e: &Emulator) -> char {
    let c = e.cursor_place();
    e.view_row(c.y).walk().nth(c.x).map_or('?', |p| p.ch())
}

#[test]
fn widening_preserves_text_below_a_cursor_moving_up_a_wrap() {
    for setup in hot_and_cold() {
        let mut e = emu_with(setup, 10, 4);
        e.consume(b"start\r\nabcdefghij12345\r\nother\r\nbottom\x1b[2;2H");
        for cols in [13, 10] {
            e.set_size(cols, 4);
            assert_eq!(under_cursor(&e), '2');
            assert_eq!(e.find_all("bottom").len(), 1);
            e.select_everything();
            assert_eq!(copied(&e), "start\nabcdefghij12345\nother\nbottom");
            e.drop_selection();
        }
    }
}

#[test]
fn widening_the_alternate_screen_releases_the_old_right_margin() {
    let mut e = emu(5, 3);
    e.consume(b"\x1b[?1049habcde\x1b7");
    e.set_size(8, 3);
    e.consume(b"f");
    assert_eq!(e.view_text(), "abcdef\n\n\n");
    e.consume(b"\x1b8XYZ!");
    assert_eq!(e.view_text(), "abcdeXYZ\n!\n\n");
}

#[test]
fn the_saved_cursor_stays_on_its_character_through_resizes() {
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    let mut checked = 0;
    let mut skipped = [0; 3];
    for _ in 0..600 {
        let cols = 4 + next(20) as usize;
        let mut text = String::new();
        for _ in 0..1 + next(8) {
            for _ in 0..next(40) {
                text.push((b'a' + next(26) as u8) as char);
            }
            text.push_str("\r\n");
        }
        // A marker somewhere in the text written so far, saved on.
        let len = text.len().max(1) as u64;
        let at = next(len) as usize;
        let mut marked = text.clone();
        if text.as_bytes()[at].is_ascii_lowercase() {
            marked.replace_range(at..at + 1, "Q");
        } else {
            skipped[0] += 1;
            continue;
        }
        let mut e2 = emu(cols, 80);
        let (head, tail) = marked.split_at(at + 1);
        // Room above for lines that grow when narrowed.
        e2.consume("\r\n".repeat(30).as_bytes());
        e2.consume(head.as_bytes());
        if e2.term.cursor().pending {
            // In the last column: a backspace would leave it.
            skipped[1] += 1;
            continue;
        }
        e2.consume(b"\x08\x1b7\x1b[C");
        e2.consume(tail.as_bytes());
        e2.consume(b"more\r\n");
        if e2.history_len() > 0 {
            // The screen scrolled: the saved cursor is a place on the
            // screen, no longer on the marker.
            skipped[0] += 1;
            continue;
        }
        let mut sizes = vec![(cols, 80)];
        let mut lost = false;
        for _ in 0..3 {
            let (w, h) = (3 + next(30) as usize, 40 + next(41) as usize);
            sizes.push((w, h));
            e2.set_size(w, h);
            // A line that goes into the history takes the saved cursor's
            // place with it.
            lost |= !e2.view_text().contains('Q');
        }
        if lost {
            skipped[2] += 1;
            continue;
        }
        e2.consume(b"\x1b8");
        assert_eq!(
            under_cursor(&e2),
            'Q',
            "{marked:?} {sizes:?}\n{}",
            e2.view_text()
        );
        checked += 1;
    }
    assert!(
        checked > 100,
        "only {checked} cases checked, skipped {skipped:?}"
    );
}

// ---- Mode 12 under Setup::blink_mode (E)

#[test]
fn mode_12_changes_the_blinking_only_where_set_up_to() {
    let steady = CursorLook {
        form: CursorShape::Bar,
        blinks: false,
    };
    let ignoring = Setup {
        default_look: steady,
        blink_mode: false,
        ..Setup::default()
    };
    let mut e = emu_with(ignoring, 10, 3);
    e.take_redraw_request();
    e.consume(b"\x1b[?12h\x1b[?12;2$y\x1b[?12$p");
    assert_eq!(e.cursor_look(), steady);
    assert!(!e.take_redraw_request());
    assert_eq!(replies(&mut e), b"\x1b[?12;2$y");
    // The configuration still decides.
    let blinking = CursorLook {
        blinks: true,
        ..steady
    };
    e.reconfigure(&Setup {
        default_look: blinking,
        ..ignoring
    });
    e.consume(b"\x1b[?12l");
    assert_eq!(e.cursor_look(), blinking);
    // DECSCUSR is a program's choice of cursor and applies.
    e.consume(b"\x1b[2 q");
    assert_eq!(
        e.cursor_look(),
        CursorLook {
            form: CursorShape::Block,
            blinks: false
        }
    );

    let mut e = emu_with(
        Setup {
            blink_mode: true,
            ..ignoring
        },
        10,
        3,
    );
    e.consume(b"\x1b[?12h");
    assert_eq!(e.cursor_look(), blinking);
    e.consume(b"\x1b[?12$p");
    assert_eq!(replies(&mut e), b"\x1b[?12;1$y");
}

// ---- The color-scheme report on a change of theme (E)

#[test]
fn theme_change_report_follows_the_background_in_effect() {
    let (dark, light) = (0x101112, 0xf0f0f0);
    let mut e = emu(10, 3);
    assert_eq!(e.theme_change_report(dark, light), None, "not asked for");
    e.consume(b"\x1b[?2031h");
    assert_eq!(
        e.theme_change_report(dark, light),
        Some(&b"\x1b[?997;2n"[..])
    );
    assert_eq!(
        e.theme_change_report(light, dark),
        Some(&b"\x1b[?997;1n"[..])
    );
    assert_eq!(e.theme_change_report(dark, 0x202020), None, "still dark");
    // A background the program set stays in effect.
    e.consume(b"\x1b]11;#ffffff\x07");
    assert_eq!(e.theme_change_report(dark, light), None);
    assert_eq!(e.theme_change_report(light, dark), None);
    e.consume(b"\x1b]111\x07");
    assert_eq!(
        e.theme_change_report(light, dark),
        Some(&b"\x1b[?997;1n"[..])
    );
    // The same rule answers CSI ? 996 n.
    e.consume(b"\x1b[?996n");
    let mut reports = Vec::new();
    e.drain_reports(&mut reports);
    let Some(Report::ColorQuery(q)) = reports.pop() else {
        panic!("no color query");
    };
    assert_eq!(q.answer(dark), b"\x1b[?997;1n");
    assert_eq!(q.answer(light), b"\x1b[?997;2n");
}

// ---- Prompt marks (OSC 133) through scrolling, compaction and reflow (F)

/// View row `r` as text, without trailing blanks.
fn row_text(e: &Emulator, r: usize) -> String {
    let s: String = e
        .view_row(r)
        .walk()
        .filter(|c| !matches!(c.role(), Role::WideTail | Role::Padding))
        .map(|c| c.ch())
        .collect();
    s.trim_end().to_owned()
}

/// A shell session marked up as shell integration does it: a prompt (A),
/// the command's output (C) and its end (D), `blocks` times, then a prompt.
fn shell_session(
    blocks: usize,
    cmd: impl Fn(usize) -> String,
    out: impl Fn(usize) -> String,
) -> String {
    let mut s = String::new();
    for i in 0..blocks {
        s.push_str(&format!(
            "\x1b]133;A\x07{}\r\n\x1b]133;C\x07{}\r\nout{i}b\r\n\x1b]133;D;0\x07",
            cmd(i),
            out(i)
        ));
    }
    s.push_str("\x1b]133;A\x07$ ");
    s
}

fn hot_and_cold() -> [Setup; 2] {
    let hot = Setup {
        history_limit: 1000,
        ..Setup::default()
    };
    [
        hot,
        Setup {
            flood_rows: 1,
            page_size: 256,
            ..hot
        },
    ]
}

#[test]
fn jumping_between_prompts_in_scrolled_and_compacted_history() {
    for setup in hot_and_cold() {
        let mut e = emu_with(setup, 30, 5);
        e.consume(shell_session(6, |i| format!("$ cmd{i}"), |i| format!("out{i}a")).as_bytes());
        while e.compact(usize::MAX) {}
        assert_eq!(e.history_len(), 14);
        if setup.flood_rows == 1 {
            assert!(e.scrollback_figures().compacted >= 13);
        }
        // Back from the bottom: each earlier prompt comes to the top.
        for i in (0..5).rev() {
            assert!(e.jump_to_prompt(false));
            assert_eq!(row_text(&e, 0), format!("$ cmd{i}"));
        }
        assert!(!e.jump_to_prompt(false), "no prompt before the first");
        for i in 1..5 {
            assert!(e.jump_to_prompt(true));
            assert_eq!(row_text(&e, 0), format!("$ cmd{i}"));
        }
        // The next prompts are on the screen: forward goes to the bottom.
        assert!(e.jump_to_prompt(true));
        assert_eq!(e.view_offset(), 0);
        assert!(!e.jump_to_prompt(true));
        // The last command's output, between its own marks.
        assert!(e.select_previous_output());
        assert_eq!(e.selection_contents().as_deref(), Some("out5a\nout5b"));
    }
}

#[test]
fn selecting_output_that_shares_a_row_with_the_next_prompt() {
    for setup in hot_and_cold() {
        for output in ["beta", "line1\r\nline2", "ab界", "1234567890"] {
            let mut e = emu_with(setup, 10, 3);
            let s = format!(
                "\x1b]133;A\x07$ cmd\r\n\x1b]133;C\x07{output}\x1b]133;D;0\x07\x1b]133;A\x07$ "
            );
            e.consume(s.as_bytes());
            for cols in [10, 4, 16] {
                e.set_size(cols, 3);
                assert!(e.select_previous_output(), "{output:?} at {cols}");
                assert_eq!(e.selection_contents(), Some(output.replace('\r', "")));
                e.drop_selection();
                if cols == 10 {
                    e.consume(b"\r\n\r\n\r\n\r\n");
                    while e.compact(usize::MAX) {}
                }
            }
        }
    }
}

#[test]
fn empty_command_output_excludes_the_prompt() {
    let mut e = emu(20, 3);
    e.consume(b"\x1b]133;A\x07$ true\r\n\x1b]133;C\x07\x1b]133;D;0\x07\x1b]133;A\x07$ ");
    assert!(!e.select_previous_output());
    assert_eq!(e.selection_contents(), None);
}

#[test]
fn selecting_output_that_scrolled_into_compacted_history() {
    for setup in hot_and_cold() {
        let mut e = emu_with(setup, 20, 4);
        let mut s = shell_session(2, |i| format!("$ cmd{i}"), |i| format!("out{i}a"));
        s.push_str("make\r\n\x1b]133;C\x07");
        for k in 0..12 {
            s.push_str(&format!("line {k}\r\n"));
        }
        s.push_str("\x1b]133;D;0\x07\x1b]133;A\x07$ ");
        e.consume(s.as_bytes());
        while e.compact(usize::MAX) {}
        assert!(e.select_previous_output());
        let lines: Vec<String> = (0..12).map(|k| format!("line {k}")).collect();
        assert_eq!(e.selection_contents(), Some(lines.join("\n")));
        // It was brought into view.
        assert!(e.view_offset() > 0);
        let shown: Vec<String> = (0..4).map(|r| row_text(&e, r)).collect();
        assert!(shown.contains(&"line 0".to_owned()), "{shown:?}");
    }
}

#[test]
fn prompt_marks_follow_their_lines_through_reflow() {
    for setup in hot_and_cold() {
        let mut e = emu_with(setup, 30, 6);
        let cmd = |i| format!("$ a-rather-long-command-{i}");
        let out = |i| format!("out{i}a-with-a-long-tail");
        e.consume(shell_session(6, cmd, out).as_bytes());
        for cols in [10, 40, 7] {
            e.set_size(cols, 6);
            while e.compact(usize::MAX) {}
            e.move_view(ViewStep::Newest);
            // The mark is on the first row of the prompt's line, whatever
            // the rows it takes now.
            let mut seen = Vec::new();
            while e.jump_to_prompt(false) {
                let rows = 26usize.div_ceil(cols);
                let text: String = (0..rows).map(|r| row_text(&e, r)).collect();
                seen.push(text);
            }
            let expected: Vec<String> = (0..6).rev().map(cmd).collect();
            assert!(
                expected.ends_with(&seen) && seen.len() >= 4,
                "{cols} columns: {seen:?}"
            );
            assert!(e.select_previous_output());
            assert_eq!(
                e.selection_contents().as_deref(),
                Some("out5a-with-a-long-tail\nout5b"),
                "{cols} columns"
            );
            e.drop_selection();
        }
    }
}

// ---- CUU and CUD stop at the margins outside origin mode (VT510 CUU, CUD)

#[test]
fn cursor_up_and_down_stop_at_the_margins() {
    let mut e = emu(10, 10);
    e.consume(b"\x1b[3;8r");
    // Inside the region: stops at its edges.
    e.consume(b"\x1b[5;4H\x1b[20A");
    assert_eq!(at(&e), (2, 3), "CUU stops at the top margin");
    e.consume(b"\x1b[20B");
    assert_eq!(at(&e), (7, 3), "CUD stops at the bottom margin");
    // Starting on a margin line counts as inside.
    e.consume(b"\x1b[3;1H\x1b[A");
    assert_eq!(at(&e), (2, 0));
    e.consume(b"\x1b[8;1H\x1b[B");
    assert_eq!(at(&e), (7, 0));
    // Above the region, CUU goes to the top line and CUD stops at the bottom
    // margin; below it, CUD goes to the last line and CUU stops at the top
    // margin.
    e.consume(b"\x1b[2;1H\x1b[5A");
    assert_eq!(at(&e), (0, 0));
    e.consume(b"\x1b[20B");
    assert_eq!(at(&e), (7, 0));
    e.consume(b"\x1b[9;1H\x1b[5B");
    assert_eq!(at(&e), (9, 0));
    e.consume(b"\x1b[20A");
    assert_eq!(at(&e), (2, 0));
    // The documents give CNL, CPL and VPR no margins: they stop at the
    // screen's edges.
    e.consume(b"\x1b[5;1H\x1b[20E");
    assert_eq!(at(&e), (9, 0), "CNL");
    e.consume(b"\x1b[20F");
    assert_eq!(at(&e), (0, 0), "CPL");
    e.consume(b"\x1b[20e");
    assert_eq!(at(&e), (9, 0), "VPR");
}

// ---- The cursor through reflow where a part of a line is carried over, and
// where its line joins one in the history

#[test]
fn narrowing_keeps_the_cursor_in_a_carried_part() {
    let mut e = emu(10, 5);
    e.consume(b"abcdefghijklmnopqrstuvwxy\x1b[2;7H");
    assert_eq!(under_cursor(&e), 'q');
    e.set_size(7, 5);
    assert_eq!(under_cursor(&e), 'q', "{}", e.view_text());
    e.set_size(4, 5);
    assert_eq!(under_cursor(&e), 'q', "{}", e.view_text());
    e.set_size(10, 5);
    assert_eq!(under_cursor(&e), 'q', "{}", e.view_text());
}

#[test]
fn widening_keeps_the_cursor_when_its_line_joins_one_in_the_history() {
    let mut e = emu(5, 2);
    e.consume(b"abcdefghijkl\x1b[1;3H");
    assert_eq!(e.history_len(), 1);
    assert_eq!(under_cursor(&e), 'h');
    e.set_size(12, 2);
    assert_eq!(under_cursor(&e), 'h', "{}", e.view_text());
    assert_eq!(at(&e), (0, 7));
}

#[test]
fn the_cursor_stays_on_its_character_through_resizes() {
    let mut seed = 0x1234_5678_9abc_def1u64;
    let mut next = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    let mut checked = 0;
    for _ in 0..800 {
        let cols = 4 + next(20) as usize;
        let mut text = String::new();
        for _ in 0..1 + next(6) {
            for _ in 0..next(60) {
                text.push((b'a' + next(26) as u8) as char);
            }
            text.push_str("\r\n");
        }
        let at_byte = next(text.len() as u64) as usize;
        if !text.as_bytes()[at_byte].is_ascii_lowercase() {
            continue;
        }
        text.replace_range(at_byte..at_byte + 1, "Q");
        let mut e = emu(cols, 80);
        e.consume("\r\n".repeat(30).as_bytes());
        e.consume(text.as_bytes());
        if e.history_len() > 0 {
            continue;
        }
        // Back onto the marker.
        let (mut y, mut x) = (0, 0);
        'find: for r in 0..80 {
            for (cx, cell) in e.view_row(r).walk().enumerate() {
                if cell.ch() == 'Q' {
                    (y, x) = (r, cx);
                    break 'find;
                }
            }
        }
        e.consume(format!("\x1b[{};{}H", y + 1, x + 1).as_bytes());
        let mut lost = false;
        for _ in 0..3 {
            e.set_size(3 + next(30) as usize, 40 + next(41) as usize);
            lost |= !e.view_text().contains('Q');
        }
        if lost {
            continue;
        }
        assert_eq!(under_cursor(&e), 'Q', "{text:?}\n{}", e.view_text());
        checked += 1;
    }
    assert!(checked > 200, "only {checked} cases checked");
}

// ---- Titles: bounded length, stack and reports

fn titles(e: &mut Emulator) -> Vec<Option<String>> {
    let mut reports = Vec::new();
    e.drain_reports(&mut reports);
    reports
        .into_iter()
        .filter_map(|r| match r {
            Report::TitleChanged(t) => Some(t),
            _ => None,
        })
        .collect()
}

#[test]
fn full_reset_reports_the_default_title_even_with_a_title_queued() {
    for drain in [true, false] {
        let mut e = emu(10, 3);
        e.consume(b"\x1b]2;editor\x07");
        if drain {
            assert_eq!(titles(&mut e), [Some("editor".to_owned())]);
        }
        e.consume(b"\x1bc");
        assert_eq!(titles(&mut e), [None]);
    }
}

#[test]
fn a_long_title_is_cut_on_a_character_boundary() {
    let mut e = emu(10, 3);
    e.consume(format!("\x1b]2;{}\x07", "\u{e9}".repeat(10_000)).as_bytes());
    let got = titles(&mut e);
    let [Some(title)] = got.as_slice() else {
        panic!("{got:?}");
    };
    assert!(
        title.len() <= 4096 && title.len() >= 4090,
        "{}",
        title.len()
    );
    assert!(title.chars().all(|c| c == '\u{e9}'));
}

#[test]
fn the_title_stack_is_ten_deep_and_pops_queue_one_report() {
    let mut e = emu(10, 3);
    for i in 0..20 {
        e.consume(format!("\x1b]2;t{i}\x07\x1b[22t").as_bytes());
    }
    titles(&mut e);
    e.consume("\x1b[23t".repeat(20).as_bytes());
    // Only the newest ten were kept; the reports of a call supersede each
    // other, so many pops queue one.
    assert_eq!(titles(&mut e), [Some("t10".to_owned())]);
    // A long title pushed and popped many times still queues one report.
    e.consume(format!("\x1b]2;{}\x07", "x".repeat(4000)).as_bytes());
    e.consume("\x1b[22t\x1b[23t".repeat(5000).as_bytes());
    assert_eq!(titles(&mut e).len(), 1);
}

// ---- A tab in a line that reflows copies as one tab

/// The selected text without the newlines of empty lines at its end.
fn copied(e: &Emulator) -> String {
    let text = e.selection_contents().unwrap_or_default();
    text.trim_end_matches('\n').to_owned()
}

#[test]
fn a_tab_copies_as_one_tab_after_reflow() {
    for compact in [false, true] {
        let setup = Setup {
            flood_rows: if compact { 1 } else { usize::MAX },
            page_size: 256,
            ..Setup::default()
        };
        let mut e = emu_with(setup, 10, 3);
        e.consume(b"aaaaaaaaaaaaa\tb");
        e.select_everything();
        assert_eq!(copied(&e), "aaaaaaaaaaaaa\tb");
        e.set_size(20, 3);
        e.select_everything();
        assert_eq!(copied(&e), "aaaaaaaaaaaaa\tb", "compacted: {compact}");
        // Through compacted history too, and back to the first width.
        e.consume(b"\r\n\r\n\r\n\r\n");
        while e.compact(usize::MAX) {}
        e.set_size(7, 3);
        e.select_everything();
        let text = e.selection_contents().unwrap_or_default();
        assert!(text.starts_with("aaaaaaaaaaaaa\tb\n"), "{text:?}");
    }
    // Spaces the program printed after a tab are kept.
    let mut e = emu(20, 3);
    e.consume(b"a\t  b");
    e.select_everything();
    assert_eq!(copied(&e), "a\t  b");
}

#[test]
fn a_row_of_tab_spaces_alone_adds_no_line_break() {
    let mut e = emu(10, 5);
    e.consume(b"x\ty");
    e.set_size(3, 5);
    e.select_everything();
    assert_eq!(copied(&e), "x\ty");
    let mut e = emu(20, 5);
    e.consume(b"a\tb\tc");
    e.set_size(3, 5);
    e.select_everything();
    assert_eq!(copied(&e), "a\tb\tc");
}

#[test]
fn copied_and_searched_text_with_tabs_is_the_same_at_every_width() {
    let mut seed = 0x0bad_5eed_1234_5678u64;
    let mut next = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    for round in 0..3000 {
        let cols = 2 + next(30) as usize;
        let mut text = String::new();
        for _ in 0..1 + next(4) {
            for _ in 0..next(30) {
                text.push(match next(6) {
                    0 => '\t',
                    1 => ' ',
                    _ => (b'a' + next(26) as u8) as char,
                });
            }
            text.push_str("\r\n");
        }
        let mut e = emu(cols, 60);
        e.consume(text.as_bytes());
        e.select_everything();
        let before = copied(&e);
        let queries = ["a", " ", "  ", "\t", "a b", "b  c", " a", "z "];
        let hits = |e: &Emulator| queries.map(|q| e.find_all(q).len());
        let found = hits(&e);
        let mut sizes = Vec::new();
        for _ in 0..1 + next(3) {
            let w = 2 + next(30) as usize;
            sizes.push(w);
            e.set_size(w, 60);
        }
        e.select_everything();
        assert_eq!(
            copied(&e),
            before,
            "round {round}: {text:?} at {cols}, then {sizes:?}"
        );
        assert_eq!(
            hits(&e),
            found,
            "search, round {round}: {text:?} at {cols}, then {sizes:?}"
        );
    }
}

// ---- Secondary Device Attributes (DA2) and XTVERSION

#[test]
fn secondary_attributes_and_xtversion_report_the_crate_version() {
    let version = env!("CARGO_PKG_VERSION");
    let mut nums = version
        .split(['.', '-', '+'])
        .take(3)
        .map(|s| s.parse::<u64>().unwrap());
    let pv = nums.next().unwrap() * 10_000 + nums.next().unwrap() * 100 + nums.next().unwrap();
    let da2 = format!("\x1b[>1;{pv};0c");

    let mut e = emu(10, 3);
    e.consume(b"\x1b[>c");
    assert_eq!(replies(&mut e), da2.as_bytes());
    e.consume(b"\x1b[>0c");
    assert_eq!(replies(&mut e), da2.as_bytes());
    e.consume(b"\x1b[>1c");
    assert!(replies(&mut e).is_empty());

    e.consume(b"\x1b[>0q");
    assert_eq!(
        replies(&mut e),
        format!("\x1bP>|Tern {version}\x1b\\").as_bytes()
    );
}

// ---- Multi-entry OSC 4 palette sequences

#[test]
fn osc_4_sets_many_palette_entries_at_once() {
    let mut e = emu(10, 3);
    let mut seq = String::from("\x1b]4");
    for i in 0..16u32 {
        let rgb = 0x10_20_30 + i * 0x01_02_03;
        seq.push_str(&format!(";{i};#{rgb:06x}"));
    }
    seq.push('\x07');
    e.consume(seq.as_bytes());
    for i in 0..16usize {
        let expected = 0x10_20_30 + i as u32 * 0x01_02_03;
        assert_eq!(e.color_override(i), Some(expected), "slot {i}");
    }
    assert_eq!(e.color_override(16), None);
}

// ---- Multi-line printable-ASCII + CR LF batching differential test

#[test]
fn ascii_line_bursts_match_one_byte_at_a_time() {
    let mut seed = 0xd1b5_4a32_d192_ed03u64;
    let mut next = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as usize
    };

    let full_state = |e: &mut Emulator| {
        let mut damage = vec![false; e.height() + 1];
        e.collect_damage(&mut damage);
        let mut s = format!(
            "{:?} {:?} view {} sel {:?} {:?} damage {damage:?}\n",
            e.cursor_place(),
            e.mode_set(),
            e.view_offset(),
            e.selection_span(),
            e.selection_contents(),
        );
        let oldest = -(e.history_len() as i32);
        for y in oldest..e.height() as i32 {
            if let Some(line) = e.term.line(y) {
                s.push_str(&format!("m{}:", line.marks()));
                for (cell, zw) in line.walk(e.width()) {
                    s.push_str(&format!("{cell:?}{zw}|"));
                }
                s.push('\n');
            }
        }
        s
    };

    const INTERLEAVED: &[&[u8]] = &[
        b"\x1b[r",
        b"\x1b[2;5r",
        b"\x1b[1;3r",
        b"\x1b[3;4r",
        b"\x1b[?1049h",
        b"\x1b[?1049l",
        b"\x1b[31;44;1m",
        b"\x1b[48;2;9;8;7;4:3m",
        b"\x1b[0m",
        b"\x1b[b",
        b"\x1b[5b",
        b"\x1b(0",
        b"\x1b(B",
        b"\x1b[4h",
        b"\x1b[4l",
        b"\x1b]8;;https://example.invalid/p\x07",
        b"\x1b]8;;\x07",
        b"\x1b]133;A\x07",
        b"\x1b]133;C\x07",
        "\u{4e2d}\u{6587}\u{1f600}".as_bytes(),
        "abc\u{4e2d}\r\n".as_bytes(),
        b"\x1b[99;1H",
        b"\x1b[1;1H",
        b"\r\n\r\n",
    ];

    for round in 0..160 {
        let setup = Setup {
            history_limit: [0, 1, 3, 12, 60, 400][next(6)],
            flood_rows: [1, 2, usize::MAX][next(3)],
            page_size: 256,
            ..Setup::default()
        };
        let (mut w, mut h) = (3 + next(14), 1 + next(9));
        let mut fast = Emulator::new(&setup, w, h);
        let mut slow = Emulator::new(&setup, w, h);

        for step in 0..14 {
            let mut chunk = Vec::new();
            for _ in 0..1 + next(3) {
                chunk.extend_from_slice(INTERLEAVED[next(INTERLEAVED.len())]);
            }
            // Feed a burst of 20..=300 short ASCII lines + CR LF (exercising
            // count < height, count >= height, and crossing MAX_LINES = 256),
            // followed optionally by REP to check `self.rep`.
            let lines = 20 + next(281);
            let max_len = (w + 1).max(2);
            for i in 0..lines {
                let len = if next(16) == 0 {
                    // Occasional wrapping-length line to test batch boundaries.
                    max_len
                } else {
                    1 + next((w - 1).max(1))
                };
                for k in 0..len {
                    chunk.push(b' ' + ((i * 7 + k * 3 + next(95)) % 95) as u8);
                }
                chunk.extend_from_slice(b"\r\n");
            }
            if next(2) == 0 {
                chunk.extend_from_slice(b"\x1b[4b");
            }

            fast.consume(&chunk);
            test_support::set_slow_paths(true);
            for b in &chunk {
                slow.consume(std::slice::from_ref(b));
            }
            test_support::set_slow_paths(false);

            match next(6) {
                0 => {
                    let from = point(next(h + 2) as i32 - 1, next(w), Half::LeftHalf);
                    let to = point(next(h + 2) as i32 - 1, next(w), Half::RightHalf);
                    let mode = [
                        SelectMode::Characters,
                        SelectMode::Rectangle,
                        SelectMode::WholeLines,
                        SelectMode::Words,
                    ][next(4)];
                    for e in [&mut fast, &mut slow] {
                        e.begin_selection(from, mode);
                        e.extend_selection(to);
                    }
                }
                1 => {
                    for e in [&mut fast, &mut slow] {
                        e.drop_selection();
                    }
                }
                2 => {
                    let delta = next(7) as i32 - 2;
                    for e in [&mut fast, &mut slow] {
                        e.move_view(ViewStep::ByLines(delta));
                    }
                }
                3 => {
                    for e in [&mut fast, &mut slow] {
                        while e.compact(usize::MAX) {}
                    }
                }
                4 => {
                    (w, h) = (3 + next(14), 1 + next(9));
                    for e in [&mut fast, &mut slow] {
                        e.set_size(w, h);
                    }
                }
                _ => {}
            }

            assert_eq!(
                full_state(&mut fast),
                full_state(&mut slow),
                "round {round}, step {step}"
            );
        }
    }
}
