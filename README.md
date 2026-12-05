# Tern

**A fast, memory-efficient terminal emulator for macOS.**

Tern is a 1.6 MB native macOS terminal written from scratch in Rust (~26k production SLOC), built directly on AppKit, Core Text, and Metal with zero cross-platform UI, GPU, or VT-parser frameworks. Against seven other macOS terminals (`Rio`, `Alacritty`, `Ghostty`, `kitty`, `WezTerm`, `iTerm2`, and Apple `Terminal`) on one Mac mini, Tern placed first on launch time, output throughput across all five workloads, processor time and energy under load, memory footprint, and median `vtebench` time on all 10 benchmarks (7 outright wins and 3 statistical ties at the macOS PTY floor).

![Tern split panes and instant scrollback search](resources/screenshot.png)

| Metric | Tern | Best Competitor | Advantage |
| --- | ---: | ---: | --- |
| **Launch to shell** | **56 ms** | 168 ms (WezTerm) | **3.0x faster** |
| **Launch to visible window** | **177 ms** | 221 ms (Rio) | **1.25x faster** |
| **Throughput — plain source** | **302.8 MB/s** | 296.1 MB/s (Rio) | **+2% (1.8x vs. Ghostty)** |
| **Throughput — dense / long lines** | **391.3 / 394.7 MB/s** | 245.5 / 290.7 MB/s (Rio) | **1.59x / 1.36x faster** |
| **Throughput — CJK & emoji** | **377.2 MB/s** | 230.8 MB/s (Ghostty) | **1.63x faster** |
| **Throughput — SGR colored** | **266.4 MB/s** | 179.3 MB/s (Rio) | **1.49x faster** |
| **RAM at rest (after launch)** | **30.7 MB** | 33.9 MB (Rio) | **9% lower** |
| **RAM at rest (full scrollback)** | **41.3 MB** | 60.0 MB (Terminal) | **31% lower** |
| **CPU & energy (150 MB output)** | **0.56 s / 2.5 J** | 0.72 s / 4.0 J (Rio) | **22% less CPU, 39% less energy** |
| **App bundle size** | **1.6 MB** | 42–254 MB (other apps) | Zero-framework native binary |

## Quick Start

### Download (Apple Silicon, macOS 14+)

Download the signed, Apple-notarized DMG from the [latest GitHub Release](https://github.com/kaiwencui/tern/releases/latest) (`Tern-0.0.1-arm64.dmg`, 1.4 MB), open it, and drag **Tern.app** to **Applications**.

### Build from Source

Requires macOS 14+ and Rust 1.95+ with Xcode Command Line Tools.

```sh
./scripts/build-app.sh
open build/Tern.app
```

---

## Benchmarks

All eight terminals below were measured in a five-round alternating pass on an unlocked Mac mini (Apple M6, macOS 27.0, 3840x2160 @ 120 Hz) using `Menlo 13`, a `120x40` cell grid, and a `10,000`-line scrollback limit via `./scripts/bench.sh 5`. Ghostty is the exception on scrollback: it limits it by memory in bytes, not by lines, and ran with its default `scrollback-limit` of 10,000,000 bytes (which includes the visible screen).

`termbench` writes five 30 MB workloads (150 MB total) through the PTY and blocks on a `DSR` (`CSI 6 n`) cursor-position query after each payload so timing ends only when the terminal has parsed every preceding byte. Memory is physical footprint reported by `vmmap`. (Warp is omitted because it provides no CLI flag to execute a benchmark command at launch.)

### Output Throughput & Startup

Medians across 5 alternating rounds (`n = 10` launches per terminal across idle and flood passes; MB/s higher is better, ms lower is better):

| Terminal | Source (MB/s) | Dense (MB/s) | CJK / Emoji (MB/s) | Colored (MB/s) | Long Lines (MB/s) | Shell (ms) | Window (ms) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **Tern** | **302.8** | **391.3** | **377.2** | **266.4** | **394.7** | **56** | **177** |
| Rio 0.5.29 | 296.1 | 245.5 | 167.3 | 179.3 | 290.7 | 190 | 221 |
| Ghostty 1.4.0 | 166.7 | 227.2 | 230.8 | 149.9 | 250.7 | 184 | 248 |
| Alacritty 0.17.0 | 146.3 | 166.2 | 152.8 | 166.4 | 189.8 | 202 | 227 |
| kitty 0.50.0 | 134.6 | 195.9 | 128.4 | 131.6 | 202.4 | 358 | 384 |
| iTerm2 3.7.7 | 93.2 | 104.3 | 21.2 | 17.0 | 122.3 | 654 | 728 |
| WezTerm 20240203 | 51.2 | 53.0 | 24.9 | 61.6 | 50.0 | 168 | 231 |
| Terminal 2.15 | 41.5 | 49.2 | 38.8 | 23.2 | 50.7 | 738 | 363 |

On plain source code Tern's lead over Rio is small (`302.8` vs. `296.1 MB/s`), as both approach the macOS PTY turnaround ceiling.

### Physical Memory Footprint (MB)

Sampled immediately after launch, 5 s later at rest, immediately after 150 MB of output, and 5 s later at rest with the scrollback full (10,000 lines; for Ghostty, 10,000,000 bytes):

| Terminal | After Launch | Launch at Rest | After 150 MB | At Rest (Full Scrollback) |
| --- | ---: | ---: | ---: | ---: |
| **Tern** | **30.8** | **30.7** | **69.4** | **41.3** |
| Terminal 2.15 | 43.3 | 40.9 | 86.3 | 60.0 |
| Rio 0.5.29 | 34.0 | 33.9 | 96.2 | 65.9 |
| Alacritty 0.17.0 | 46.5 | 46.3 | 119.0 | 85.7 |
| Ghostty 1.4.0 | 82.0 | 71.8 | 99.4 | 90.7 |
| WezTerm 20240203 | 48.7 | 48.7 | 142.9 | 117.9 |
| kitty 0.50.0 | 101.4 | 95.4 | 164.0 | 147.5 |
| iTerm2 3.7.7 | 171.5 | 161.1 | 397.3 | 393.5 |

### CPU Time, Energy & Idle Efficiency

Kernel `rusage_info_v6` CPU time and package energy for the 150 MB workload, plus idle cost per second:

| Terminal | 150 MB CPU (s) | 150 MB Energy (J) | Idle (ms/s) | Idle, Cursor Hidden (ms/s) |
| --- | ---: | ---: | ---: | ---: |
| **Tern** | **0.56** | **2.46** | **0.31** | 0.07 |
| Rio 0.5.29 | 0.72 | 4.02 | 0.38 | 0.07 |
| Alacritty 0.17.0 | 1.07 | 6.16 | 0.40 | **0.02** |
| kitty 0.50.0 | 1.12 | 6.62 | 5.01 | 6.28 |
| Ghostty 1.4.0 | 1.74 | 9.22 | 3.32 | 2.38 |
| Terminal 2.15 | 4.12 | 22.7 | 0.50 | 0.31 |
| WezTerm 20240203 | 6.59 | 41.2 | 0.44 | 0.04 |
| iTerm2 3.7.7 | 8.10 | 43.7 | 18.6 | 23.8 |

Tern ships with a steady cursor by default (`cursor-style-blink = false`). With blinking enabled, it toggles a Core Animation cover layer over empty cells instead of redrawing Metal frames.

### Key-to-Screen Latency

On the current `main` engine at **120 Hz** (`3840x2160 @ 120 Hz`, `8.33 ms` refresh period), Tern's built-in `NSEvent` → PTY `cat` echo → Metal `MTLDrawable.presentedTime` probe measures **`14.6 ms` median** (`14.6 ms` mean, `9.0 ms` min, `17.6 ms` p90, `25.3 ms` p99 across `n = 200` randomized keystrokes) — matching the macOS compositor scanout floor (`0–8.3 ms` refresh phase wait + `8.3 ms` scanout + `~1 ms` PTY/render).

Cross-terminal end-to-end latency from synthetic `CGEvent` key press to `ScreenCaptureKit` frame presentation timestamp across `n = 200` randomized presses per terminal on a 60 Hz display (`16.7 ms` refresh period; `TERN_BENCH_KEYS=200 ./scripts/bench.sh 0`, measured on an earlier build before the 120 Hz run above):

| Terminal | Median (ms) | Mean (ms) | p90 (ms) | p99 (ms) |
| --- | ---: | ---: | ---: | ---: |
| **Tern** | **14.7** | **14.3** | **18.2** | **19.7** |
| Alacritty 0.17.0 | 14.9 | 14.7 | 18.7 | 19.7 |
| kitty 0.50.0 | 15.3 | 15.3 | 19.8 | 24.5 |
| WezTerm 20240203 | 15.8 | 15.6 | 19.9 | 21.3 |
| iTerm2 3.7.7 | 18.1 | 17.3 | 22.9 | 26.1 |
| Rio 0.5.29 | 20.6 | 20.2 | 25.2 | 31.3 |
| Ghostty 1.3.1 | 20.8 | 20.3 | 25.7 | 29.8 |
| Terminal 2.15 | 22.1 | 21.5 | 25.6 | 31.7 |

Uniformly distributed key arrivals wait half a refresh period on average for vsync alone plus scanout, making `~14–15 ms` (where Tern and Alacritty tie within `0.2 ms`) the physical single-frame floor at 60 Hz.

### `vtebench`

Median across 7 alternating rounds of each run's mean milliseconds per sample (lower is better; `TERN_BENCH_VTEBENCH=<dir> TERN_BENCH_VTEBENCH_ROUNDS=7 TERN_BENCH_VTEBENCH_SECS=3 ./scripts/bench.sh 0`) on the same Mac mini and 4K 120 Hz display:

| Benchmark | Tern | Rio | Alacritty | Ghostty | kitty | WezTerm | Terminal | iTerm2 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `dense_cells` | **4.40** | 5.03 | 4.74 | 5.80 | 6.49 | 7.64 | 22.32 | 111.74 |
| `medium_cells` | **3.30** | 5.89 | 7.28 | 6.51 | 6.78 | 30.93 | 39.67 | 244.15 |
| `scrolling` | **7.82** | 9.49 | 15.14 | 11.47 | 71.43 | 56.51 | 134.47 | 21.03 |
| `scrolling_bottom_region` | **7.51** | 8.40 | 9.68 | 12.03 | 32.90 | 52.72 | 114.52 | 472.29 |
| `scrolling_bottom_small_region` | **7.71** | 8.20 | 10.32 | 12.27 | 33.00 | 52.60 | 114.07 | 475.86 |
| `scrolling_fullscreen` | **8.64** | 10.11 | 21.43 | 14.29 | 132.15 | 74.66 | 140.00 | 31.60 |
| `scrolling_top_region` | **7.04** | 27.67 | 21.90 | 11.99 | 25.08 | 72.74 | 116.58 | 2565.00 |
| `scrolling_top_small_region` | **7.36** | 8.12 | 9.11 | 12.34 | 32.92 | 48.92 | 113.59 | 481.86 |
| `sync_medium_cells` | **3.43** | 4.33 | 9.10 | 5.99 | 13.53 | 42.69 | 39.85 | 255.58 |
| `unicode` | **2.51** | 6.09 | 6.01 | 3.91 | 12.11 | 38.53 | 46.78 | 113.52 |

Tern holds the lowest median on all 10 benchmarks: 7 outright wins with non-overlapping middle-half spreads (`medium_cells`, `scrolling`, `scrolling_fullscreen`, `scrolling_top_region`, `scrolling_top_small_region`, `sync_medium_cells`, `unicode`) and 3 statistical ties with overlapping round spreads near the macOS PTY floor (`dense_cells` with Alacritty at `4.2–4.5` vs. `4.4–6.4 ms`, and `scrolling_bottom_region` / `scrolling_bottom_small_region` with Rio at `6.9–9.8` vs. `8.0–11.0 ms` and `6.9–8.5` vs. `7.5–8.7 ms`). On macOS some of `vtebench`'s setup scripts cannot find the terminal's size, so `scrolling_fullscreen` in particular measures bare line feeds; this is the same for every terminal.

---

## Architecture

Tern is engineered around macOS kernel, CPU cache, and GPU constraints rather than cross-platform abstraction layers:

1. **Terminal engine and scrollback (`crates/tern-vt`):**
   - **16-byte cells in a slot pool:** the screen and the newest history share one pool of fixed-width rows, so scrolling permutes row indices and a line that leaves the screen changes owner without being copied. Combining characters and `OSC 8` link targets live beside their line, so ordinary cells never allocate.
   - **Compaction after the flood:** output never waits for compression. Once output goes idle, a background thread packs older lines into 64 KB pages of UTF-8 and style changes, which the view, selection, search and reflow read in place. The uncompacted rows are in memory Tern maps itself and unmaps afterwards, so the reported footprint matches what is in use.

2. **Adaptive macOS PTY pipeline (`crates/tern-core`):**
   - macOS delivers PTY output in 1 KB chunks, blocking the child whenever the kernel buffer fills. Tern's reader thread sleeps directly inside `read()`, switches to spin-polling above `80 MB/s`, and continuously benchmarks kernel turnaround against parse cost—interpreting inline on the reader thread when parsing beats the child's next write (zero cross-thread handoff, overlapping child + terminal across two cores) and handing off to a dedicated parser thread with a second turn lock that lets the other threads queue between pieces of output when heavy escape sequences arrive.

3. **One definition per sequence (`crates/tern-vt`):**
   - A decoder recognizes the structure of the byte stream, including sequences and UTF-8 split across reads, and has fast paths for plain text, multi-line ASCII scrolling bursts, and common sequences; each sequence is given its meaning in one place.
   - Synchronized updates (`?2026`) are interpreted as bytes arrive while the previous frame stays on screen.

4. **Direct Metal + Core Text renderer (`crates/tern-render`, `crates/tern-app`):**
   - One `CAMetalLayer` view draws all split panes in a window. Glyphs are rasterized once via Core Text into shelf-packed textures (keyed per `(size_pt, scale)` so windows zoom independently), box-drawing/braille/powerline sprites are synthesized pixel-exact on CPU, and only dirty rows rebuild instance ranges.
   - `CADisplayLink` pauses after `64 ms` of idle so interactive keystrokes render immediately on wakeup instead of waiting an extra display refresh cycle.

### Workspace Layout

| Crate | Prod SLOC | Responsibility |
| --- | ---: | --- |
| `tern-app` | ~12.1k | AppKit windows, native tabs, split-pane UX, Find bar, Services, session restore, JSON automation socket |
| `tern-vt` | ~5.2k | VT decoder and terminal state, 16 B cell pool, compacted scrollback, reflow, selection, search |
| `tern-core` | ~3.0k | PTY management, adaptive reader / parser / writer threads, shell integration |
| `tern-layout` | ~1.1k | Pure binary split-pane tree, proportional resize math, drop zones |
| `tern-config` | ~1.6k | Zero-dependency config & Ghostty-compatible theme loader, keybindings |
| `tern-render` | ~1.5k | Core Text rasterizer, shelf packer, Metal pipeline & offscreen renderer |
| `tern-input` | ~0.8k | Legacy xterm & Kitty keyboard protocol, mouse reporting, bracketed paste |
| `tern-bench` | ~0.8k | `termbench` cross-terminal throughput, `rusage_info_v6`, and `vtebench` harness |
| `tern-types` | ~0.4k | Shared plain-data frame, cell, key, and theme types |

External dependency footprint: **29 crates total** (`objc2*` Apple bindings, `libc`, `parking_lot`, `memchr`, `unicode-width`, `bitflags`, `base64`).

---

## Features & Controls

- **Native Tabs & Split Panes:** `Cmd+T` new tab, `Cmd+Shift+T` show/hide tab bar, `Cmd+D` / `Cmd+Shift+D` split right/down, `Cmd+[` / `Cmd+]` or `Cmd+Opt+Arrow` focus, `Cmd+Ctrl+Arrow` resize, `Cmd+Shift+Enter` zoom, double-click tab (or right-click / **Window → Rename Tab…**) to rename.
- **Context Menus & Live Docking:** Right-click any pane (`Shift+right-click` inside mouse-aware TUIs) for link/file actions, copy/paste, split/zoom/find/clear, and right-click any tab for rename, new tab, move to new window, merge, or close others. `Cmd+Opt`-drag any pane across splits, tabs, or separate windows; drag a tab onto another window's titlebar or tab bar to merge as a tab, or onto a pane edge to dock its split tree.
- **Instant Scrollback Search & Indicator:** `Cmd+F` searches live screen and packed scrollback (`Enter` / `Cmd+G` next, `Shift+Enter` / `Cmd+Shift+G` previous, `Escape` close), with a translucent right-edge scrollback thumb whenever scrolled into history.
- **Shell Integration & Tab Activity:** zsh gets Tern's integration automatically (`shell-integration = false` turns it off), so a tab shows a spinner while a command runs and a dot, red if the command failed, when one ends in a tab you aren't looking at. Without integration Tern guesses more cautiously from output. `OSC 133` also drives prompt jumping (`Cmd+Up` / `Cmd+Down`) and command-output selection (`Cmd+Shift+A`); `OSC 7` tracks directories, `OSC 9;4` shows progress rings, and `OSC 9` / `OSC 777` raise Notification Center alerts and a Dock bounce.
- **Smart `Cmd`-Click:** Opens `OSC 8` hyperlinks, plain `http`/`https` URLs, and local compiler/grep/git paths (`src/lib.rs:42:9`, `path(17,3)`, `~/...`). With `open-command` set (e.g. `zed {file}:{line}:{col}`) paths go to it. Otherwise folders and common document, source, image and media files open in their default app, and everything else, including scripts, executables and app bundles, is only shown in Finder.
- **Per-Window Zoom, Services & Session Restore:** `Cmd++` / `Cmd+-` / `Cmd+0` independent window font sizing; `tern <dir>`, Dock drop, and Finder Services (*New Tern Window/Tab Here*). Windows, tabs, splits and directories are saved to `~/.local/state/tern/session` as they change; a folder opened at launch is added to the restored windows. A second running instance, or one started with `-e`, leaves the saved session alone.

### Configuration

`Cmd+,` opens `~/.config/tern/config` (creating a documented template on first use) and `Cmd+Shift+,` live-reloads open windows:

```ini
font-family = Berkeley Mono
font-size = 14
theme = Catppuccin Mocha
window-padding-x = 16
option-as-alt = left
open-command = zed {file}:{line}:{col}
keybind = cmd+shift+enter=toggle_zoom
```

Ghostty theme names work out of the box when Ghostty is installed or placed in `~/.config/tern/themes/`.

### Shell Integration for bash and fish

zsh needs nothing: Tern starts it with the integration script and your own `ZDOTDIR` and startup files load as usual. For bash, add this at the end of `~/.bashrc`:

```sh
[[ -n $TERN_SHELL_INTEGRATION_DIR ]] && source "$TERN_SHELL_INTEGRATION_DIR/tern.bash"
```

For fish, add this to `~/.config/fish/config.fish` (not yet tested against a real fish):

```fish
if set -q TERN_SHELL_INTEGRATION_DIR
    source "$TERN_SHELL_INTEGRATION_DIR/tern.fish"
end
```

`tern --print-shell-integration zsh|bash|fish` prints each script.

### Deliberate Non-Goals

- macOS 14+ only (no cross-platform windowing or GPU abstraction layer).
- No programming font ligatures and no inline terminal image protocols (Sixel / Kitty graphics).
- Programs may write to the clipboard (`OSC 52`) but cannot read it.

---

## Verification & Development

```sh
cargo test --workspace                            # unit, property & digest tests (headless)
TERN_TEST_WAY=awake-own cargo test -p tern-core   # force specific PTY reader scheduling mode
cargo test -p tern-app -- --include-ignored --test-threads=1   # live AppKit/Metal socket tests
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
./scripts/build-app.sh                            # LTO release build -> build/Tern.app
./scripts/build-app.sh --next fast                # Preview build -> build/Tern Next.app
./scripts/notarize.sh                             # Developer ID sign, notarize & staple dist/Tern.zip
./scripts/notarize.sh dmg                         # Developer ID sign, notarize & staple a DMG in dist/
./scripts/notarize.sh --next dmg                  # Developer ID sign, notarize & staple Tern Next DMG in dist/
./scripts/bench.sh 5                              # reproducible multi-terminal benchmark suite
```

CI ([`.github/workflows/ci.yml`](.github/workflows/ci.yml)) runs the format check, clippy and the tests on every push to `main` and every pull request, and checks that the workspace still builds with Rust 1.95. The window tests run there too, without failing the run.

Tern Next is the preview app with an amber Dock icon. It has its own macOS bundle ID and
saves its windows and panes in `~/.local/state/tern-next/session` (or
`$XDG_STATE_HOME/tern-next/session`).
Build Next from `main` to try changes before tagging a stable release.

Set `TERN_SIGNING_IDENTITY` to the Developer ID Application identity in your
Mac's keychain so macOS can remember permissions across builds of each app.
Either signature carries `resources/Tern.entitlements`, which lets programs
running in Tern ask for the camera, microphone, Apple events, contacts,
calendars, location and photos under the hardened runtime.
To notarize a release, also set `TERN_NOTARY_PROFILE` to a profile saved with
`xcrun notarytool store-credentials`.

## License

[MIT](LICENSE)
