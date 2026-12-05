//! Measures a terminal emulator from the inside, the same way for any
//! terminal, so two of them can be compared.
//!
//!   termbench inside --out FILE --label NAME [--t0 NS] [--iters N] [--settle-ms MS] [--hold-ms MS]
//!                    [--usage-of APP] [--rest-ms MS] FILES...
//!       Run as the terminal's command. Writes each file to the terminal, then
//!       asks for a cursor position report and waits for the answer, so the
//!       time covers everything the terminal had to process and not only what
//!       it had buffered. Appends one JSON line per run to FILE. It first
//!       waits --settle-ms, so that no terminal is measured while it is still
//!       starting up; launch time is measured separately.
//!       With --usage-of, it also records what the terminal's own processes
//!       (every one whose program is inside the folder APP) used meanwhile:
//!       processor time and energy for the whole of the output; or, with no
//!       files, per second while the terminal is left alone for --rest-ms,
//!       once as it is and once with its cursor hidden.
//!       An argument @FILE stands for the lines of FILE, one argument a line.
//!   termbench now
//!       Prints the time in nanoseconds; pass it as --t0 to get the time from
//!       launch to the moment the terminal's child runs.
//!   termbench window PID T0 LABEL FILE
//!       Waits for the first window of process PID to be on screen and appends
//!       the time since T0 to FILE.
//!   termbench pids PATH
//!       Prints, a line each, the processes whose program is PATH or, when
//!       PATH is a folder, lies inside it: the program the kernel started,
//!       not what a command line mentions.
//!   termbench gen DIR [--mb N]
//!       Writes the five payloads (ascii, dense, unicode, sgr, long).
//!   termbench summarize FILE...
//!       Prints the medians from result files, side by side. Key presses, which
//!       scripts/keylat.swift times, are shown by their median and their mean.
//!   termbench vtebench FILE...
//!       Prints, side by side, each benchmark in vtebench's .dat files: the
//!       median over rounds of each run's mean, with the middle half of the
//!       rounds, and where Tern stands. A file named vtebench-NAME.dat or
//!       vtebench-NAME-rROUND.dat is shown under NAME. With --max-load L,
//!       first, a run whose load average (from its .dat.load file) passed L
//!       as it began or ended is left out, whichever terminal it was.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::Write;
use std::path::Path;
use std::process::ExitCode;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

fn now_ns() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

fn since_ms_json(t0: Option<u128>, now: u128) -> String {
    match t0 {
        Some(t) => format!("{:.1}", now.saturating_sub(t) as f64 / 1e6),
        None => "null".to_string(),
    }
}

struct JsonLog(std::fs::File);

impl JsonLog {
    fn open(path: &str) -> Result<JsonLog, String> {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .map(JsonLog)
            .map_err(|e| format!("{path}: {e}"))
    }

    fn emit(&mut self, line: std::fmt::Arguments<'_>) -> Result<(), String> {
        writeln!(self.0, "{line}").map_err(|e| e.to_string())?;
        let _ = self.0.sync_all();
        Ok(())
    }
}

struct Args(std::iter::Peekable<std::vec::IntoIter<String>>);

impl Args {
    fn next_if(&mut self, want: &str) -> bool {
        self.0.next_if(|a| a == want).is_some()
    }

    fn need(&mut self, msg: &str) -> Result<String, String> {
        self.next().ok_or_else(|| msg.to_string())
    }

    fn val(&mut self, flag: &str) -> Result<String, String> {
        self.next().ok_or_else(|| format!("{flag} needs a value"))
    }

    fn num<T: std::str::FromStr>(&mut self, flag: &str) -> Result<T, String> {
        self.val(flag)?
            .parse()
            .map_err(|_| format!("{flag}: not a number"))
    }
}

impl Iterator for Args {
    type Item = String;

    fn next(&mut self) -> Option<String> {
        self.0.next()
    }
}

/// The arguments, with one that starts with `@` replaced by the lines of the
/// file it names: some terminals take their command as one string of limited
/// length, which the paths of five payloads go past.
fn arguments() -> Result<Args, String> {
    let mut all = Vec::new();
    for arg in std::env::args().skip(1) {
        match arg.strip_prefix('@') {
            Some(path) => {
                let text = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
                all.extend(
                    text.lines()
                        .filter(|line| !line.is_empty())
                        .map(String::from),
                );
            }
            None => all.push(arg),
        }
    }
    Ok(Args(all.into_iter().peekable()))
}

fn main() -> ExitCode {
    let now = now_ns();
    let mut args = match arguments() {
        Ok(args) => args,
        Err(e) => {
            eprintln!("termbench: {e}");
            return ExitCode::from(2);
        }
    };
    let result = match args.next().as_deref() {
        Some("now") => {
            println!("{now}");
            Ok(())
        }
        Some("inside") => inside(now, args),
        Some("window") => window(args),
        Some("pids") => pids(args),
        Some("gen") => generate(args),
        Some("summarize") => summarize(args),
        Some("vtebench") => vtebench(args),
        _ => Err(
            "usage: termbench inside|now|window|pids|gen|summarize|vtebench ... (see the top of src/main.rs)"
                .to_string(),
        ),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("termbench: {e}");
            ExitCode::from(2)
        }
    }
}

// ---- inside: the part that runs in the terminal under test ----

fn write_all(fd: i32, mut bytes: &[u8]) -> Result<(), String> {
    while !bytes.is_empty() {
        // SAFETY: the pointer and length describe the live slice.
        let n = unsafe { libc::write(fd, bytes.as_ptr().cast(), bytes.len().min(1 << 16)) };
        if n < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(format!("write to the terminal: {e}"));
        }
        bytes = &bytes[n as usize..];
    }
    Ok(())
}

/// Asks where the cursor is and waits for the reply. The terminal answers only
/// after it has processed everything written before the question.
fn wait_until_processed() -> Result<bool, String> {
    write_all(1, b"\x1b[6n")?;
    let mut buf = [0u8; 64];
    // A reply can arrive in pieces, after other bytes.
    let mut got = Vec::new();
    let mut pfd = libc::pollfd {
        fd: 0,
        events: libc::POLLIN,
        revents: 0,
    };
    loop {
        // SAFETY: one valid pollfd.
        let r = unsafe { libc::poll(&mut pfd, 1, 120_000) };
        if r <= 0 {
            return Ok(false);
        }
        // SAFETY: the buffer is live and its length is passed.
        let n = unsafe { libc::read(0, buf.as_mut_ptr().cast(), buf.len()) };
        if n <= 0 {
            return Ok(false);
        }
        got.extend_from_slice(&buf[..n as usize]);
        if has_cursor_report(&got) {
            return Ok(true);
        }
    }
}

/// Whether the bytes hold a cursor position report: ESC [ row ; column R.
fn has_cursor_report(bytes: &[u8]) -> bool {
    bytes.windows(2).enumerate().any(|(i, w)| {
        if w != b"\x1b[" {
            return false;
        }
        let rest = &bytes[i + 2..];
        let row = rest.iter().take_while(|b| b.is_ascii_digit()).count();
        let rest = &rest[row..];
        let Some(rest) = rest.strip_prefix(b";") else {
            return false;
        };
        let col = rest.iter().take_while(|b| b.is_ascii_digit()).count();
        row > 0 && col > 0 && rest.get(col) == Some(&b'R')
    })
}

/// Puts stdin into character-at-a-time, no-echo mode and restores its
/// previous `termios` when dropped.
struct RawStdin(libc::termios);

impl RawStdin {
    fn enter() -> RawStdin {
        // Leave output processing as a shell's cat would have it; only stop
        // echo and line buffering so the reply can be read.
        // SAFETY: termios is plain data filled by tcgetattr.
        let mut old: libc::termios = unsafe { std::mem::zeroed() };
        unsafe {
            libc::tcgetattr(0, &mut old);
            let mut raw = old;
            raw.c_lflag &= !(libc::ICANON | libc::ECHO | libc::ISIG);
            raw.c_cc[libc::VMIN] = 1;
            raw.c_cc[libc::VTIME] = 0;
            libc::tcsetattr(0, libc::TCSANOW, &raw);
        }
        RawStdin(old)
    }
}

impl Drop for RawStdin {
    fn drop(&mut self) {
        // SAFETY: restores the settings read in `enter`.
        unsafe {
            libc::tcsetattr(0, libc::TCSANOW, &self.0);
        }
    }
}

fn inside(started: u128, mut args: Args) -> Result<(), String> {
    let mut out = None;
    let mut t0: Option<u128> = None;
    let mut label = String::from("terminal");
    let mut iters = 3usize;
    let mut hold_ms = 1500u64;
    let mut settle_ms = 0u64;
    let mut rest_ms = 3000u64;
    let mut usage_of: Option<String> = None;
    let mut files = Vec::new();
    while let Some(a) = args.next() {
        match a.as_str() {
            "--out" => out = Some(args.val("--out")?),
            "--t0" => t0 = args.val("--t0")?.parse().ok(),
            "--label" => label = args.val("--label")?,
            "--iters" => iters = args.num("--iters")?,
            "--hold-ms" => hold_ms = args.num("--hold-ms")?,
            "--settle-ms" => settle_ms = args.num("--settle-ms")?,
            "--rest-ms" => rest_ms = args.num("--rest-ms")?,
            "--usage-of" => usage_of = Some(system_path(&args.val("--usage-of")?)?),
            _ => files.push(a),
        }
    }
    let out = out.ok_or("--out is required")?;
    let mut log = JsonLog::open(&out)?;

    // SAFETY: winsize is plain data; the ioctl fills it.
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    unsafe { libc::ioctl(1, libc::TIOCGWINSZ, &mut ws) };
    let _ = log.emit(format_args!(
        "{{\"label\":\"{label}\",\"event\":\"start\",\"startup_ms\":{},\"cols\":{},\"rows\":{},\"term\":\"{}\"}}",
        since_ms_json(t0, started),
        ws.ws_col,
        ws.ws_row,
        std::env::var("TERM").unwrap_or_default()
    ));

    let raw_stdin = RawStdin::enter();
    let answered = wait_until_processed()?;
    let _ = log.emit(format_args!(
        "{{\"label\":\"{label}\",\"event\":\"ready\",\"ok\":{answered},\"ready_ms\":{}}}",
        since_ms_json(t0, now_ns())
    ));
    if !files.is_empty() {
        std::thread::sleep(std::time::Duration::from_millis(settle_ms));
    }
    // What the terminal's processes have used before the output, to take
    // from what they have used after it.
    let before = usage_of
        .as_deref()
        .map(|app| (usage::of(app), Instant::now()));
    for path in &files {
        let data = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
        let name = Path::new(path)
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        for i in 0..iters {
            // The grid at the time of the run, so two terminals can be shown
            // to have been measured at the same size.
            // SAFETY: winsize is plain data; the ioctl fills it.
            unsafe { libc::ioctl(1, libc::TIOCGWINSZ, &mut ws) };
            let t = Instant::now();
            write_all(1, &data)?;
            let ok = wait_until_processed()?;
            let secs = t.elapsed().as_secs_f64();
            let _ = log.emit(format_args!(
                "{{\"label\":\"{label}\",\"event\":\"run\",\"file\":\"{name}\",\"iter\":{i},\"bytes\":{},\"secs\":{secs:.4},\"mbps\":{:.1},\"cols\":{},\"rows\":{},\"ok\":{ok}}}",
                data.len(),
                data.len() as f64 / 1e6 / secs,
                ws.ws_col,
                ws.ws_row
            ));
        }
    }
    if let (Some((before, began)), Some(app), false) =
        (before, usage_of.as_deref(), files.is_empty())
    {
        let secs = began.elapsed().as_secs_f64();
        let used = usage::of(app).since(&before);
        let _ = log.emit(format_args!(
            "{{\"label\":\"{label}\",\"event\":\"usage\",\"when\":\"output\",\"secs\":{secs:.4},\"cpu_s\":{:.4},\"energy_j\":{:.4},\"processes\":{}}}",
            used.cpu_ns as f64 / 1e9,
            used.energy_nj as f64 / 1e9,
            used.processes
        ));
    }
    drop(raw_stdin);
    let _ = log.emit(format_args!("{{\"label\":\"{label}\",\"event\":\"done\"}}"));
    // A terminal left alone: what it uses per second with nothing to do but
    // show its cursor, as it shows one out of the box; and then with the
    // cursor hidden, since some terminals blink theirs and some do not. Each
    // time it is given a while first: to finish what starting up and the
    // caller's first look at its memory set off, and then for the caller's
    // second look, which comes [SECOND_LOOK_MS] after the first.
    let began = Instant::now();
    if let (Some(app), true) = (usage_of.as_deref(), files.is_empty()) {
        let mut rest = |from_ms: u64, when: &str| {
            let from = std::time::Duration::from_millis(from_ms);
            std::thread::sleep(from.saturating_sub(began.elapsed()));
            let (before, from) = (usage::of(app), Instant::now());
            std::thread::sleep(std::time::Duration::from_millis(rest_ms));
            let secs = from.elapsed().as_secs_f64();
            let used = usage::of(app).since(&before);
            let _ = log.emit(format_args!(
                "{{\"label\":\"{label}\",\"event\":\"usage\",\"when\":\"{when}\",\"secs\":{secs:.4},\"cpu_ms_per_s\":{:.3},\"power_mw\":{:.3},\"wakeups_per_s\":{:.2},\"processes\":{}}}",
                used.cpu_ns as f64 / 1e6 / secs,
                used.energy_nj as f64 / 1e6 / secs,
                used.wakeups as f64 / secs,
                used.processes
            ));
        };
        rest(REST_AFTER_MS, "rest");
        // Hidden only after the caller's second look, which a frame drawn
        // for this would show in the memory it reads; and then left a
        // moment for that frame to be over with.
        let second_look =
            std::time::Duration::from_millis(REST_AFTER_MS + rest_ms + SECOND_LOOK_MS);
        std::thread::sleep(second_look.saturating_sub(began.elapsed()));
        let _ = write_all(1, b"\x1b[?25l");
        rest(
            REST_AFTER_MS + rest_ms + SECOND_LOOK_MS + HIDDEN_SETTLE_MS,
            "rest hidden",
        );
        let _ = write_all(1, b"\x1b[?25h");
    }
    // Stay alive so the caller can read the terminal's memory use.
    let hold = std::time::Duration::from_millis(hold_ms);
    std::thread::sleep(hold.saturating_sub(began.elapsed()));
    Ok(())
}

/// How long a terminal is left alone before what it uses at rest is
/// measured.
const REST_AFTER_MS: u64 = 3500;

/// How long is left for the caller's second look at the terminal's memory,
/// between the two measurements of what it uses at rest.
const SECOND_LOOK_MS: u64 = 2500;

/// How long a terminal is given after its cursor was hidden before it is
/// measured at rest again: a frame was drawn for that, and what drawing
/// set off takes a moment to die down.
const HIDDEN_SETTLE_MS: u64 = 2500;

// ---- usage: what a terminal's processes have used ----

mod usage {
    use std::ffi::c_void;

    /// How many nanoseconds a tick of the kernel's clock is: `numer / denom`.
    #[repr(C)]
    struct Timebase {
        numer: u32,
        denom: u32,
    }

    unsafe extern "C" {
        fn mach_timebase_info(info: *mut Timebase) -> libc::c_int;
    }

    /// `rusage_info_v6` of `<sys/resource.h>`: its number, its size in
    /// 64-bit words, and where in it the counters read here are.
    const RUSAGE_INFO_V6: libc::c_int = 6;
    const V6_WORDS: usize = 464 / 8;
    const USER_TIME: usize = 16 / 8;
    const SYSTEM_TIME: usize = 24 / 8;
    const INTERRUPT_WAKEUPS: usize = 40 / 8;
    const ENERGY_NJ: usize = 336 / 8;

    /// Processor time, energy and the times a timer or another interrupt woke
    /// a thread, summed over some processes.
    #[derive(Clone, Copy, Default)]
    pub struct Used {
        pub cpu_ns: u64,
        pub energy_nj: u64,
        pub wakeups: u64,
        pub processes: usize,
    }

    impl Used {
        /// What was used since `earlier`. A process that has gone since takes
        /// its share with it, so nothing goes below nought.
        pub fn since(&self, earlier: &Used) -> Used {
            Used {
                cpu_ns: self.cpu_ns.saturating_sub(earlier.cpu_ns),
                energy_nj: self.energy_nj.saturating_sub(earlier.energy_nj),
                wakeups: self.wakeups.saturating_sub(earlier.wakeups),
                processes: self.processes,
            }
        }
    }

    /// The processes whose program, as the kernel has it (not as their
    /// arguments say), is `target`, or lies under it when `target` ends in
    /// a slash. The path must be spelled as the system spells it, with
    /// symbolic links resolved.
    pub fn running(target: &str) -> Vec<libc::pid_t> {
        let mut pids = vec![0 as libc::pid_t; 8192];
        let size = std::mem::size_of_val(&pids[..]) as libc::c_int;
        // SAFETY: the buffer is live and its size in bytes is passed.
        let count = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast::<c_void>(), size) };
        pids.truncate(count.max(0) as usize);
        let mut path = [0u8; 4096];
        pids.retain(|&pid| {
            // SAFETY: the buffer is live and its length is passed.
            let len = unsafe {
                libc::proc_pidpath(pid, path.as_mut_ptr().cast::<c_void>(), path.len() as u32)
            };
            let program = &path[..len.max(0) as usize];
            if len <= 0 {
                false
            } else if target.ends_with('/') {
                program.starts_with(target.as_bytes())
            } else {
                program == target.as_bytes()
            }
        });
        pids
    }

    /// What every process whose program lies under `app` (a folder's path,
    /// ending in a slash) has used since it started: the terminal itself and
    /// whatever helpers it runs from its own bundle, but not the programs
    /// running in it. scripts/bench.sh runs each terminal from a private copy
    /// and opens it only when nothing runs from that copy yet, so these are
    /// the processes it opened and no others.
    pub fn of(app: &str) -> Used {
        // The kernel counts processor time in ticks of its own.
        let mut timebase = Timebase { numer: 1, denom: 1 };
        // SAFETY: the struct is plain data the call fills.
        unsafe { mach_timebase_info(&mut timebase) };
        let ticks_to_ns =
            |ticks: u64| ticks as u128 * timebase.numer as u128 / timebase.denom.max(1) as u128;

        let mut used = Used::default();
        for pid in running(app) {
            // The sixth version of the record, the first with the energy the
            // processor itself counted: 464 bytes, all but the first sixteen
            // of them 64-bit counters.
            let mut info = [0u64; V6_WORDS];
            let buffer = info.as_mut_ptr().cast::<libc::rusage_info_t>();
            // SAFETY: the buffer is as large as the record of this version.
            if unsafe { libc::proc_pid_rusage(pid, RUSAGE_INFO_V6, buffer) } != 0 {
                continue;
            }
            used.cpu_ns += ticks_to_ns(info[USER_TIME] + info[SYSTEM_TIME]) as u64;
            used.energy_nj += info[ENERGY_NJ];
            used.wakeups += info[INTERRUPT_WAKEUPS];
            used.processes += 1;
        }
        used
    }
}

// ---- window: when a process's first window reaches the screen ----

mod screen {
    use std::ffi::c_void;

    type Ref = *const c_void;

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGWindowListCopyWindowInfo(option: u32, relative_to: u32) -> Ref;
        static kCGWindowOwnerPID: Ref;
        static kCGWindowLayer: Ref;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFArrayGetCount(array: Ref) -> isize;
        fn CFArrayGetValueAtIndex(array: Ref, index: isize) -> Ref;
        fn CFDictionaryGetValue(dict: Ref, key: Ref) -> Ref;
        fn CFNumberGetValue(number: Ref, kind: isize, out: *mut c_void) -> bool;
        fn CFRelease(object: Ref);
    }

    const ON_SCREEN_ONLY: u32 = 1;
    const SINT64: isize = 4;

    /// Reads one integer entry of a window's description.
    ///
    /// SAFETY: dict must be a live CFDictionary and key a CFString.
    unsafe fn number(dict: Ref, key: Ref) -> Option<i64> {
        let value = unsafe { CFDictionaryGetValue(dict, key) };
        let mut out = 0i64;
        (!value.is_null()
            && unsafe { CFNumberGetValue(value, SINT64, (&mut out as *mut i64).cast()) })
        .then_some(out)
    }

    /// Whether the process has an ordinary window on screen right now. The
    /// window server answers this for any process without special permission.
    pub fn has_window(pid: i64) -> bool {
        // SAFETY: the list is owned by this call and released below; the
        // entries are dictionaries that live as long as the list.
        unsafe {
            let list = CGWindowListCopyWindowInfo(ON_SCREEN_ONLY, 0);
            if list.is_null() {
                return false;
            }
            let found = (0..CFArrayGetCount(list)).any(|i| {
                let window = CFArrayGetValueAtIndex(list, i);
                number(window, kCGWindowOwnerPID) == Some(pid)
                    && number(window, kCGWindowLayer) == Some(0)
            });
            CFRelease(list);
            found
        }
    }
}

fn window(mut args: Args) -> Result<(), String> {
    let pid: i64 = args
        .need("window needs a process id")?
        .parse()
        .map_err(|_| "window: the process id is not a number")?;
    let t0: u128 = args
        .need("window needs a start time")?
        .parse()
        .map_err(|_| "window: the start time is not a number")?;
    let label = args.need("window needs a label")?;
    let out = args.need("window needs a result file")?;
    let deadline = Instant::now() + std::time::Duration::from_secs(20);
    while !screen::has_window(pid) {
        if Instant::now() > deadline {
            return Err(format!("process {pid} showed no window within 20 s"));
        }
        std::thread::sleep(std::time::Duration::from_millis(4));
    }
    let window_ms = since_ms_json(Some(t0), now_ns());
    JsonLog::open(&out)?.emit(format_args!(
        "{{\"label\":\"{label}\",\"event\":\"window\",\"window_ms\":{window_ms}}}"
    ))
}

// ---- pids: the processes running a program ----

/// A path as the kernel reports programs' paths, symbolic links resolved
/// (`/var` is `/private/var`), ending in a slash when it is a folder.
fn system_path(path: &str) -> Result<String, String> {
    let real = std::fs::canonicalize(path).map_err(|e| format!("{path}: {e}"))?;
    let slash = if real.is_dir() { "/" } else { "" };
    Ok(format!("{}{slash}", real.display()))
}

fn pids(mut args: Args) -> Result<(), String> {
    let path = args.need("pids needs a program or a folder")?;
    for pid in usage::running(&system_path(&path)?) {
        println!("{pid}");
    }
    Ok(())
}

// ---- gen: the payloads ----

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

/// Repeats a block of generated text until the file reaches the size asked.
fn write_repeated(path: &Path, block: &str, bytes: usize) -> Result<(), String> {
    let mut f = std::io::BufWriter::new(
        std::fs::File::create(path).map_err(|e| format!("{}: {e}", path.display()))?,
    );
    let mut written = 0;
    while written < bytes {
        f.write_all(block.as_bytes()).map_err(|e| e.to_string())?;
        written += block.len();
    }
    f.flush().map_err(|e| e.to_string())
}

fn generate(mut args: Args) -> Result<(), String> {
    let dir = args.need("gen needs a directory")?;
    let mut mb = 30usize;
    while let Some(a) = args.next() {
        if a == "--mb" {
            mb = args
                .need("--mb needs a number")?
                .parse()
                .map_err(|_| "--mb needs a number")?;
        }
    }
    let dir = Path::new(&dir);
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let bytes = mb << 20;
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);

    // Source code: short lines, indentation, punctuation. The common case.
    const WORDS: &[&str] = &[
        "static", "const", "struct", "return", "if", "else", "for", "while", "void", "int",
        "size_t", "uint32_t", "buffer", "length", "index", "result", "error", "context", "handle",
        "state", "value", "count", "NULL", "#include", "#define", "typedef", "enum", "char",
        "unsigned", "callback", "options", "flags", "offset",
    ];
    const PUNCT: &[&str] = &[
        " = ", "(", ")", ", ", ";", " {", "}", " -> ", " * ", "[", "]", " == ", " && ", " /* ",
        " */",
    ];
    let mut ascii = String::new();
    while ascii.len() < 2 << 20 {
        let indent = rng.below(4) * 4;
        ascii.extend(std::iter::repeat_n(' ', indent));
        for _ in 0..1 + rng.below(9) {
            ascii.push_str(rng.pick::<&str>(WORDS));
            ascii.push_str(rng.pick::<&str>(PUNCT));
        }
        ascii.push('\n');
        if rng.below(12) == 0 {
            ascii.push('\n');
        }
    }
    write_repeated(&dir.join("ascii.txt"), &ascii, bytes)?;

    // Dense: every cell of a 100-column line filled.
    let printable: Vec<char> = (33u8..127).map(char::from).collect();
    let mut dense = String::new();
    while dense.len() < 1 << 20 {
        for _ in 0..100 {
            dense.push(*rng.pick(&printable));
        }
        dense.push('\n');
    }
    write_repeated(&dir.join("dense.txt"), &dense, bytes)?;

    // Unicode: CJK, kana, accented Latin, emoji, box drawing, Greek.
    let pools: Vec<Vec<char>> = vec![
        (0x4e00u32..0x4e00 + 2000)
            .filter_map(char::from_u32)
            .collect(),
        (0x3041u32..0x3096).filter_map(char::from_u32).collect(),
        "àáâãäåæçèéêëìíîïñòóôõöùúûüýÿœßĄĆĘŁŃŚŹŻ".chars().collect(),
        "😀😁😂🤣😃😄😅😆😉😊🚀🔥✨🎉👍🙏💯🧠🐙🦀".chars().collect(),
        "─│┌┐└┘├┤┬┴┼═║╔╗╚╝█▓▒░▀▄".chars().collect(),
        (0x391u32..0x3c9)
            .filter_map(char::from_u32)
            .filter(|c| c.is_alphabetic())
            .collect(),
        "abcdefghijklmnopqrstuvwxyz ".chars().collect(),
    ];
    let mut unicode = String::new();
    while unicode.len() < 1 << 20 {
        let pool = &pools[rng.below(pools.len())];
        for _ in 0..20 + rng.below(40) {
            unicode.push(*rng.pick(pool));
        }
        unicode.push('\n');
    }
    write_repeated(&dir.join("unicode.txt"), &unicode, bytes)?;

    // SGR: colored words, as compilers and ls --color print them.
    const SHORT: &[&str] = &[
        "fn",
        "let",
        "mut",
        "struct",
        "impl",
        "return",
        "match",
        "error",
        "warning",
        "note",
        "src/main.rs",
        "Compiling",
        "Finished",
        "0x7ffee",
        "=>",
        "{",
        "}",
        "foo_bar",
        "String::from",
        "\"text\"",
    ];
    let mut sgr = String::new();
    while sgr.len() < 1 << 20 {
        for _ in 0..4 + rng.below(10) {
            let w = rng.pick(SHORT);
            match rng.below(10) {
                0..=2 => write!(
                    sgr,
                    "\x1b[{};{}m{w}\x1b[0m",
                    [1, 3, 4, 7][rng.below(4)],
                    30 + rng.below(8)
                )
                .unwrap(),
                3..=4 => write!(sgr, "\x1b[38;5;{}m{w}\x1b[39m", rng.below(256)).unwrap(),
                5..=7 => write!(
                    sgr,
                    "\x1b[38;2;{};{};{}m{w}\x1b[m",
                    rng.below(256),
                    rng.below(256),
                    rng.below(256)
                )
                .unwrap(),
                8 => write!(sgr, "\x1b[48;5;{}m{w}\x1b[49m", rng.below(256)).unwrap(),
                _ => sgr.push_str(w),
            }
            sgr.push(' ');
        }
        sgr.push('\n');
    }
    write_repeated(&dir.join("sgr.txt"), &sgr, bytes)?;

    // Long lines: thousands of columns each, so every line wraps many times.
    let mut long = String::new();
    while long.len() < 2 << 20 {
        for _ in 0..2000 + rng.below(10000) {
            long.push(if rng.below(6) == 0 {
                ' '
            } else {
                *rng.pick(&printable)
            });
        }
        long.push('\n');
    }
    write_repeated(&dir.join("long.txt"), &long, bytes)?;
    Ok(())
}

// ---- summarize ----

/// Pulls one field out of a flat JSON line written by this program.
fn field<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let start = line.find(&format!("\"{key}\":"))? + key.len() + 3;
    let rest = &line[start..];
    let end = rest.find([',', '}']).unwrap_or(rest.len());
    Some(rest[..end].trim_matches('"'))
}

fn median(values: &mut [f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(|a, b| a.total_cmp(b));
    let mid = values.len() / 2;
    Some(if values.len() % 2 == 1 {
        values[mid]
    } else {
        (values[mid - 1] + values[mid]) / 2.0
    })
}

fn median_of(values: &[f64]) -> Option<f64> {
    let mut copy = values.to_vec();
    median(&mut copy)
}

/// Samples grouped by terminal label and metric name, preserving the order
/// metrics first appear in.
#[derive(Default)]
struct SampleTable {
    by_label: BTreeMap<String, BTreeMap<Cow<'static, str>, Vec<f64>>>,
    metrics: Vec<Cow<'static, str>>,
}

impl SampleTable {
    fn push(&mut self, label: &str, metric: impl Into<Cow<'static, str>>, value: f64) {
        let metric = metric.into();
        if !self.metrics.contains(&metric) {
            self.metrics.push(metric.clone());
        }
        let per_metric = match self.by_label.get_mut(label) {
            Some(m) => m,
            None => self.by_label.entry(label.to_string()).or_default(),
        };
        per_metric.entry(metric).or_default().push(value);
    }

    fn labels(&self) -> Vec<&str> {
        self.by_label.keys().map(String::as_str).collect()
    }

    fn samples(&self, label: &str, metric: &str) -> Option<&[f64]> {
        self.by_label.get(label)?.get(metric).map(Vec::as_slice)
    }

    fn max_samples(&self, label: &str) -> usize {
        self.by_label
            .get(label)
            .and_then(|m| m.values().map(Vec::len).max())
            .unwrap_or(0)
    }
}

fn summarize(args: Args) -> Result<(), String> {
    let mut table = SampleTable::default();
    for path in args {
        let text = std::fs::read_to_string(&path).map_err(|e| format!("{path}: {e}"))?;
        for line in text.lines() {
            let (Some(label), Some(event)) = (field(line, "label"), field(line, "event")) else {
                continue;
            };
            let sample: Option<(Cow<'static, str>, &str)> = match event {
                "window" => field(line, "window_ms").map(|v| ("launch to window, ms".into(), v)),
                "start" => field(line, "startup_ms").map(|v| ("launch to child, ms".into(), v)),
                "run" if field(line, "ok") == Some("true") => field(line, "file")
                    .zip(field(line, "mbps"))
                    .map(|(f, v)| (format!("{f}, MB/s").into(), v)),
                "memory" => field(line, "when")
                    .zip(field(line, "footprint_mb"))
                    .map(|(when, v)| (format!("memory {when}, MB").into(), v)),
                _ => None,
            };
            // What the terminal's processes used: several figures to a line.
            let mut samples: Vec<(Cow<'static, str>, &str)> = sample.into_iter().collect();
            // A key press: its time counts toward the middle one and the mean.
            if event == "key"
                && let Some(v) = field(line, "ms")
            {
                samples.push(("key press to screen, ms".into(), v));
                samples.push(("mean key press to screen, ms".into(), v));
            }
            if event == "usage" {
                let figures: &[(&str, &'static str)] = match field(line, "when") {
                    Some("output") => &[
                        ("cpu_s", "processor time for the output, s"),
                        ("energy_j", "energy for the output, J"),
                    ],
                    Some("rest") => &[
                        ("cpu_ms_per_s", "processor time at rest, ms/s"),
                        ("power_mw", "power at rest, mW"),
                        ("wakeups_per_s", "wake-ups at rest, /s"),
                    ],
                    Some("rest hidden") => &[
                        ("cpu_ms_per_s", "at rest, cursor hidden, ms/s"),
                        ("power_mw", "at rest, cursor hidden, mW"),
                        ("wakeups_per_s", "at rest, cursor hidden, wake-ups/s"),
                    ],
                    _ => &[],
                };
                for &(key, metric) in figures {
                    if let Some(v) = field(line, key) {
                        samples.push((Cow::Borrowed(metric), v));
                    }
                }
            }
            for (metric, value) in samples {
                if let Ok(value) = value.parse::<f64>() {
                    table.push(label, metric, value);
                }
            }
        }
    }
    let labels = table.labels();
    print!("{:<38}", "median");
    for l in &labels {
        print!("{l:>14}");
    }
    println!();
    for metric in &table.metrics {
        print!("{metric:<38}");
        for l in &labels {
            // The middle value, but for the figures that say they are a mean.
            let cell = table.samples(l, metric).and_then(|v| {
                let middle = if metric.starts_with("mean ") {
                    (!v.is_empty()).then(|| v.iter().sum::<f64>() / v.len() as f64)
                } else {
                    median_of(v)
                };
                middle.map(|m| (m, v.len()))
            });
            match cell {
                Some((m, n)) if m.abs() < 10.0 => print!("{:>14}", format!("{m:.2} (n={n})")),
                Some((m, n)) => print!("{:>14}", format!("{m:.1} (n={n})")),
                None => print!("{:>14}", "-"),
            }
        }
        println!();
    }
    Ok(())
}

// ---- vtebench: the samples another benchmark wrote ----

/// The mean of each column of a vtebench .dat file: a line of benchmark
/// names, then one line per sample in milliseconds. A benchmark that ran
/// fewer samples than the others leaves a placeholder, which is skipped.
fn dat_means(text: &str) -> Vec<(String, f64)> {
    let mut lines = text.lines();
    let names: Vec<&str> = lines.next().unwrap_or("").split_whitespace().collect();
    let mut sums = vec![(0.0f64, 0usize); names.len()];
    for line in lines {
        for (cell, sum) in line.split_whitespace().zip(sums.iter_mut()) {
            if let Ok(ms) = cell.parse::<f64>() {
                sum.0 += ms;
                sum.1 += 1;
            }
        }
    }
    names
        .iter()
        .zip(sums)
        .filter(|(_, (_, n))| *n > 0)
        .map(|(name, (total, n))| (name.to_string(), total / n as f64))
        .collect()
}

fn file_stem(path: &str) -> Cow<'_, str> {
    Path::new(path)
        .file_stem()
        .map_or(Cow::Borrowed(""), |n| n.to_string_lossy())
}

/// A run's file stem, vtebench-NAME-rROUND or vtebench-NAME: the terminal's
/// name.
fn stem_label(stem: &str) -> &str {
    let stem = stem.strip_prefix("vtebench-").unwrap_or(stem);
    match stem.rsplit_once("-r") {
        Some((name, round)) if !round.is_empty() && round.bytes().all(|b| b.is_ascii_digit()) => {
            name
        }
        _ => stem,
    }
}

#[cfg(test)]
fn vtebench_label(path: &str) -> String {
    stem_label(&file_stem(path)).to_string()
}

/// The median of a terminal's runs and the middle half of them: from the
/// value a quarter of the way up to the one a quarter of the way down,
/// leaving out the highest and lowest of seven runs and of five.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Rounds {
    median: f64,
    low: f64,
    high: f64,
    n: usize,
}

impl Rounds {
    fn of(values: &[f64]) -> Option<Rounds> {
        let mut sorted = values.to_vec();
        let median = median(&mut sorted)?;
        let quarter = (sorted.len() - 1) / 4;
        Some(Rounds {
            median,
            low: sorted[quarter],
            high: sorted[sorted.len() - 1 - quarter],
            n: sorted.len(),
        })
    }
}

/// Where a terminal stands on one test against the best of the others: tied
/// when either median lies within the other's middle half ("tie, ahead" when
/// its own median is the lower); otherwise first when its median is no
/// higher than any of theirs, and behind by the difference when it is.
fn standing(own: Rounds, others: &[(&str, Rounds)]) -> String {
    let Some((leader, best)) = others
        .iter()
        .min_by(|a, b| a.1.median.total_cmp(&b.1.median))
    else {
        return "-".to_string();
    };
    let within =
        (best.low..=best.high).contains(&own.median) || (own.low..=own.high).contains(&best.median);
    if within && own.median <= best.median {
        format!("tie {leader}, ahead")
    } else if within {
        format!("tie {leader}")
    } else if own.median <= best.median {
        "first".to_string()
    } else {
        format!("+{:.2} {leader}", own.median - best.median)
    }
}

/// Prints, for each test, the median over rounds of each run's mean, with
/// the middle half of the rounds, and where each build of Tern stands
/// against the other terminals (stand-ins named floor are shown and not
/// ranked). Beside a .dat file, a .dat.load file holds the load average as
/// the run began and ended and what else was busy (see scripts/bench.sh).
fn vtebench(mut args: Args) -> Result<(), String> {
    let mut table = SampleTable::default();
    let mut loads: BTreeMap<String, Vec<f64>> = BTreeMap::new();
    let mut suspect: Vec<String> = Vec::new();
    let mut left_out: Vec<String> = Vec::new();
    let max_load = if args.next_if("--max-load") {
        let value = args.need("--max-load needs a number")?;
        Some(
            value
                .parse::<f64>()
                .map_err(|_| format!("--max-load: not a number: {value}"))?,
        )
    } else {
        None
    };
    for path in args {
        let text = std::fs::read_to_string(&path).map_err(|e| format!("{path}: {e}"))?;
        let run = file_stem(&path);
        let label = stem_label(&run);
        let load = std::fs::read_to_string(format!("{path}.load")).unwrap_or_default();
        let mut words = load.split_whitespace();
        let start = words.next().and_then(|w| w.parse::<f64>().ok());
        let end = words.next().and_then(|w| w.parse::<f64>().ok());
        let busy: Vec<&str> = words.collect();
        // The rule is set before the runs and is the same for every
        // terminal: a run the machine was too busy for is left out, and so
        // is one whose load was not recorded.
        if let Some(limit) = max_load {
            match (start, end) {
                (Some(start), Some(end)) if start <= limit && end <= limit => {}
                _ => {
                    left_out.push(format!(
                        "{run} (load {} to {})",
                        start.map_or("?".to_string(), |l| l.to_string()),
                        end.map_or("?".to_string(), |l| l.to_string())
                    ));
                    continue;
                }
            }
        }
        for (name, mean) in dat_means(&text) {
            table.push(label, name, mean);
        }
        if let (Some(start), Some(end)) = (start, end) {
            loads
                .entry(label.to_string())
                .or_default()
                .push((start + end) / 2.0);
        }
        if !busy.is_empty() {
            suspect.push(format!("{run}: {}", busy.join(" ")));
        }
    }
    // The other terminals first, then Tern's builds, then the stand-ins.
    let rank = |l: &str| (l.starts_with("floor") as u8) * 2 + (l.starts_with("tern") as u8);
    let mut labels = table.labels();
    labels.sort_by_key(|&l| (rank(l), l));
    let terns: Vec<&str> = labels
        .iter()
        .copied()
        .filter(|l| l.starts_with("tern"))
        .collect();
    // Each test's cells first, so every column can be as wide as its widest.
    let mut rows: Vec<(&str, Vec<String>, Vec<String>)> = Vec::new();
    for name in &table.metrics {
        let stats: Vec<(&str, Option<Rounds>)> = labels
            .iter()
            .map(|&l| (l, Rounds::of(table.samples(l, name).unwrap_or(&[]))))
            .collect();
        let cells = stats
            .iter()
            .map(|(_, s)| match s {
                Some(r) if r.n > 1 => format!("{:.2} {:.1}-{:.1}", r.median, r.low, r.high),
                Some(r) => format!("{:.2}", r.median),
                None => "-".to_string(),
            })
            .collect();
        let others: Vec<(&str, Rounds)> = stats
            .iter()
            .filter(|(l, _)| !l.starts_with("tern") && !l.starts_with("floor"))
            .filter_map(|(l, s)| s.map(|s| (*l, s)))
            .collect();
        let verdicts = terns
            .iter()
            .map(|t| {
                let own = stats.iter().find(|(l, _)| l == t).and_then(|(_, s)| *s);
                own.map_or("-".to_string(), |own| standing(own, &others))
            })
            .collect();
        rows.push((name, cells, verdicts));
    }
    let heads: Vec<String> = labels
        .iter()
        .map(|l| format!("{l} (n={})", table.max_samples(l)))
        .collect();
    let widths: Vec<usize> = heads
        .iter()
        .enumerate()
        .map(|(i, h)| {
            let widest = rows.iter().map(|r| r.1[i].len()).max().unwrap_or(0);
            h.len().max(widest) + 2
        })
        .collect();
    println!(
        "vtebench, ms per sample: the median over rounds of each run's mean, and the middle half of the rounds (lower is better)"
    );
    print!("{:<30}", "");
    for (h, w) in heads.iter().zip(&widths) {
        print!("{h:>w$}");
    }
    for t in &terns {
        print!("  {t:<12}");
    }
    println!();
    for (name, cells, verdicts) in &rows {
        print!("{name:<30}");
        for (c, w) in cells.iter().zip(&widths) {
            print!("{c:>w$}");
        }
        for v in verdicts {
            print!("  {v:<12}");
        }
        println!();
    }
    if !loads.is_empty() {
        print!("{:<30}", "load average, median");
        for (l, w) in labels.iter().zip(&widths) {
            match loads.get(*l).and_then(|v| median_of(v)) {
                Some(load) => print!("{load:>w$.2}"),
                None => print!("{:>w$}", "-"),
            }
        }
        println!();
    }
    for line in &suspect {
        println!("busy elsewhere during {line}");
    }
    if let Some(limit) = max_load {
        println!(
            "left out, load above {limit}: {}",
            if left_out.is_empty() {
                "none".to_string()
            } else {
                left_out.join(", ")
            }
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_cursor_position_report_ends_the_wait() {
        assert!(has_cursor_report(b"\x1b[12;40R"));
        assert!(has_cursor_report(b"noise\x1b[1;1R"));
        // Arrived in pieces, and gathered.
        assert!(!has_cursor_report(b"\x1b[12"));
        // Other bytes with an R in them are not the report.
        assert!(!has_cursor_report(b"R"));
        assert!(!has_cursor_report(b"\x1b[R"));
        assert!(!has_cursor_report(b"\x1b[12R"));
        assert!(!has_cursor_report(b"\x1b[;5R"));
        assert!(!has_cursor_report(b"\x1b[?1;2c"));
        assert!(!has_cursor_report(b"\x1b]11;rgb:0000/0000/0000\x1b\\R"));
    }

    #[test]
    fn reads_fields_from_its_own_lines() {
        let line = r#"{"label":"tern","event":"run","file":"ascii.txt","iter":0,"bytes":10,"secs":0.5,"mbps":20.0,"ok":true}"#;
        assert_eq!(field(line, "label"), Some("tern"));
        assert_eq!(field(line, "mbps"), Some("20.0"));
        assert_eq!(field(line, "ok"), Some("true"));
        assert_eq!(field(line, "missing"), None);
    }

    #[test]
    fn median_of_odd_and_even_counts() {
        assert_eq!(median(&mut [3.0, 1.0, 2.0]), Some(2.0));
        assert_eq!(median(&mut [4.0, 1.0, 2.0, 3.0]), Some(2.5));
        assert_eq!(median(&mut []), None);
    }

    #[test]
    fn dat_means_skip_missing_samples() {
        let means = dat_means("a b\n2 10\n4 _\n");
        assert_eq!(means, vec![("a".to_string(), 3.0), ("b".to_string(), 10.0)]);
    }

    #[test]
    fn vtebench_files_name_terminal_and_round() {
        assert_eq!(vtebench_label("/x/vtebench-rio-r3.dat"), "rio");
        assert_eq!(
            vtebench_label("/x/vtebench-floor-spin-r12.dat"),
            "floor-spin"
        );
        assert_eq!(vtebench_label("/x/vtebench-tern.dat"), "tern");
        assert_eq!(vtebench_label("/x/vtebench-floor-r.dat"), "floor-r");
    }

    #[test]
    fn rounds_keep_their_middle_half() {
        let r = Rounds::of(&[9.0, 1.0, 5.0, 4.0, 6.0, 3.0, 7.0]).unwrap();
        assert_eq!((r.median, r.low, r.high, r.n), (5.0, 3.0, 7.0, 7));
        assert_eq!(Rounds::of(&[]), None);
    }

    #[test]
    fn standing_is_first_tied_or_behind() {
        let r = |median, low, high| Rounds {
            median,
            low,
            high,
            n: 7,
        };
        let rio = r(8.0, 7.8, 8.4);
        assert_eq!(standing(r(7.0, 6.9, 7.1), &[("rio", rio)]), "first");
        assert_eq!(
            standing(r(7.9, 7.0, 8.1), &[("rio", rio)]),
            "tie rio, ahead"
        );
        assert_eq!(standing(r(8.3, 8.2, 8.5), &[("rio", rio)]), "tie rio");
        assert_eq!(standing(r(9.0, 7.9, 9.5), &[("rio", rio)]), "tie rio");
        assert_eq!(standing(r(9.0, 8.9, 9.2), &[("rio", rio)]), "+1.00 rio");
        assert_eq!(standing(rio, &[]), "-");
    }

    #[test]
    fn the_generator_is_deterministic() {
        let (mut a, mut b) = (Rng(7), Rng(7));
        assert!((0..100).all(|_| a.next() == b.next()));
    }
}
