//! Memory and the costs other than interpreting, for output corpora, at
//! 120 x 40 with the standard 10,000-line history.
//!
//!     perfcheck CORPUS_DIR [CORPUS]
//!
//! CORPUS_DIR holds source.txt, colored.txt, long.txt, cjk.txt, dense.txt
//! and cursor.txt (CORPUS picks one). Per corpus it prints: compacted bytes
//! per history line; MiB of cells mapped for uncompacted lines after the
//! output ("hot"); the process's physical footprint after the output and
//! after settling (compacting the history); hot MiB and footprint after a
//! second flood, in a fresh engine, once the first was settled and dropped
//! (memory given back must count again once used again); the lines left
//! uncompacted; then milliseconds to settle, to reflow to 80 and back to 120
//! columns, to find "self", to copy the whole selection, and microseconds
//! to read every cell of 40 compacted rows.
//!
//! Run one corpus per process for footprint figures that are not muddied by
//! memory kept from the corpus before.

use std::time::Instant;

use tern_vt::{Emulator, Setup, ViewStep};

/// The process's physical footprint in bytes, as `footprint` reports it.
fn footprint() -> u64 {
    // SAFETY: `rusage_info_v2` is plain data for which all-zero bits are
    // valid; `proc_pid_rusage` writes at most one such record into it.
    unsafe {
        let mut info: libc::rusage_info_v2 = std::mem::zeroed();
        let ptr = (&mut info as *mut libc::rusage_info_v2).cast::<libc::rusage_info_t>();
        if libc::proc_pid_rusage(libc::getpid(), libc::RUSAGE_INFO_V2, ptr) != 0 {
            return 0;
        }
        info.ri_phys_footprint
    }
}

fn mib(b: u64) -> f64 {
    b as f64 / (1 << 20) as f64
}

fn load(path: &str) -> Vec<u8> {
    let raw = std::fs::read(path).unwrap_or_default();
    let mut out = Vec::with_capacity(raw.len() + raw.len() / 8);
    for &b in &raw {
        if b == b'\n' {
            out.push(b'\r');
        }
        out.push(b);
    }
    out
}

fn fed(bytes: &[u8]) -> Emulator {
    let mut emu = Emulator::new(&Setup::default(), 120, 40);
    for chunk in bytes.chunks(1024) {
        emu.consume(chunk);
    }
    emu
}

fn settle(emu: &mut Emulator) {
    while emu.compact(2000) {}
}

/// The best of `runs` timings of `f` (on a fresh setup each time), in ms.
fn best_ms(
    runs: usize,
    mut setup: impl FnMut() -> Emulator,
    mut f: impl FnMut(&mut Emulator),
) -> f64 {
    let mut best = f64::MAX;
    for _ in 0..runs {
        let mut emu = setup();
        let t = Instant::now();
        f(&mut emu);
        best = best.min(t.elapsed().as_secs_f64() * 1e3);
    }
    best
}

fn main() {
    let Some(dir) = std::env::args().nth(1) else {
        eprintln!("usage: perfcheck CORPUS_DIR [CORPUS]");
        std::process::exit(2);
    };
    let only = std::env::args().nth(2);
    println!(
        "{:8} {:>9} {:>10} {:>9} {:>9} {:>9} {:>9} {:>9} | {:>7} {:>8} {:>8} {:>7} {:>7} {:>9}",
        "corpus",
        "B/line",
        "hot MiB",
        "fp flood",
        "fp rest",
        "hot 2nd",
        "fp 2nd",
        "uncomp.",
        "settle",
        "rfl 80",
        "rfl 120",
        "search",
        "select",
        "40 rows"
    );
    for name in ["source", "colored", "long", "cjk", "dense", "cursor"] {
        if only.as_deref().is_some_and(|o| o != name) {
            continue;
        }
        let bytes = load(&format!("{dir}/{name}.txt"));
        let base = footprint();
        let mut emu = fed(&bytes);
        let hot = emu.uncompacted_bytes();
        let fp_flood = footprint().saturating_sub(base);
        settle(&mut emu);
        let fp_rest = footprint().saturating_sub(base);
        let f = emu.scrollback_figures();
        let per_line = f.compacted_bytes as f64 / f.compacted.max(1) as f64;
        assert!(
            f.compacted + 32 >= f.total,
            "{name}: settle left too many lines uncompacted"
        );
        let uncompacted = f.total - f.compacted;
        drop(emu);
        // A second flood after the first was settled and dropped: memory
        // given back must count again once it is used again.
        let again = fed(&bytes);
        let fp_again = footprint().saturating_sub(base);
        let hot_again = again.uncompacted_bytes();
        drop(again);

        let settled = || {
            let mut e = fed(&bytes);
            settle(&mut e);
            e
        };
        let t_settle = best_ms(10, || fed(&bytes), settle);
        let t_80 = best_ms(10, settled, |e| e.set_size(80, 40));
        let t_120 = best_ms(
            10,
            || {
                let mut e = settled();
                e.set_size(80, 40);
                settle(&mut e);
                e
            },
            |e| e.set_size(120, 40),
        );
        let t_search = best_ms(10, settled, |e| {
            std::hint::black_box(e.find_all("self"));
        });
        let t_select = best_ms(10, settled, |e| {
            e.select_everything();
            std::hint::black_box(e.selection_contents());
        });
        // Every cell of 40 compacted rows: scroll to the top of the history.
        let mut e = settled();
        e.move_view(ViewStep::Oldest);
        let mut best = f64::MAX;
        for _ in 0..20 {
            let t = Instant::now();
            let mut n = 0u64;
            for r in 0..e.height() {
                for c in e.view_row(r).walk() {
                    n += c.ch() as u64 + c.is_bold() as u64 + c.has_combining() as u64;
                    n += matches!(c.ink(), tern_vt::Paint::Palette(_)) as u64;
                }
            }
            std::hint::black_box(n);
            best = best.min(t.elapsed().as_secs_f64() * 1e6);
        }
        println!(
            "{name:8} {per_line:9.1} {:10.1} {:9.1} {:9.1} {:9.1} {:9.1} {uncompacted:9} | {t_settle:7.2} {t_80:8.2} {t_120:8.2} {t_search:7.2} {t_select:7.2} {best:8.1}us",
            mib(hot as u64),
            mib(fp_flood),
            mib(fp_rest),
            mib(hot_again as u64),
            mib(fp_again),
        );
    }

    if only.is_some() {
        return;
    }
    // Tern's own check: compacted bytes < compacted x cols x 16 / 2 for
    // plain lines, a color change every character on short lines, CJK and
    // tabs.
    let mut text = Vec::new();
    for i in 0..3000 {
        match i % 4 {
            0 => text
                .extend_from_slice(format!("plain line number {i} with some words\r\n").as_bytes()),
            1 => {
                for k in 0..20 {
                    text.extend_from_slice(
                        format!("\x1b[3{}m{}", k % 8, (b'a' + k as u8) as char).as_bytes(),
                    );
                }
                text.extend_from_slice(b"\x1b[m\r\n");
            }
            2 => text.extend_from_slice("中文字符和かなカナ漢字 mixed text\r\n".as_bytes()),
            _ => text.extend_from_slice(b"tab\there\tand\tthere\r\n"),
        }
    }
    let mut emu = fed(&text);
    settle(&mut emu);
    let f = emu.scrollback_figures();
    println!(
        "Tern check: {} compacted lines, {} bytes, limit {} ({})",
        f.compacted,
        f.compacted_bytes,
        f.compacted * 120 * 16 / 2,
        if f.compacted_bytes < f.compacted * 120 * 16 / 2 {
            "ok"
        } else {
            "FAIL"
        }
    );
}
