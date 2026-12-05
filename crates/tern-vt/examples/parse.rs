//! How fast the engine interprets output.
//!
//!     parse <file> [cols] [rows] [piece]
//!
//! Turns every LF into CR LF, then five times: a fresh engine with the
//! default setup (200 x 60 unless given), the bytes fed in pieces of 1024
//! (unless given) through `consume`; prints the bytes divided by the best
//! time, in MB/s.

use std::time::Instant;

use tern_vt::{Emulator, Setup};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let Some(path) = args.get(1) else {
        eprintln!("usage: parse <file> [cols] [rows] [piece]");
        std::process::exit(2);
    };
    let arg =
        |i: usize, default: usize| args.get(i).and_then(|a| a.parse().ok()).unwrap_or(default);
    let (cols, rows, piece) = (arg(2, 200), arg(3, 60), arg(4, 1024).max(1));
    let raw = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("cannot read {path}: {e}");
            std::process::exit(2);
        }
    };
    let mut bytes = Vec::with_capacity(raw.len() + raw.len() / 8);
    for &b in &raw {
        if b == b'\n' {
            bytes.push(b'\r');
        }
        bytes.push(b);
    }
    // SAFETY: setting the calling thread's own quality of service has no
    // memory-safety preconditions.
    unsafe {
        libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_USER_INITIATED, 0);
    }
    let mut best = f64::MAX;
    for _ in 0..5 {
        let mut emu = Emulator::new(&Setup::default(), cols, rows);
        let start = Instant::now();
        for chunk in bytes.chunks(piece) {
            emu.consume(chunk);
        }
        best = best.min(start.elapsed().as_secs_f64());
        std::hint::black_box(&emu);
    }
    println!(
        "{path}: {:.1} MB/s at best of 5, {cols}x{rows}, engine",
        bytes.len() as f64 / best / 1e6
    );
}
