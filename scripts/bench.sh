#!/bin/zsh
# Compares Tern with the other terminals on this Mac: how fast each takes
# output, how long each takes to launch, and how much memory each holds.
#
# Usage: scripts/bench.sh [rounds]      (default 3; needs build/Tern.app)
#
# It measures Tern and every one of these that is installed: Ghostty,
# Alacritty, kitty, WezTerm, iTerm2, Rio and Apple's Terminal. To choose, set
# TERN_BENCH_TERMINALS, for example TERN_BENCH_TERMINALS="ghostty alacritty".
# An app that is not in /Applications is found through GHOSTTY_APP,
# ALACRITTY_APP, KITTY_APP, WEZTERM_APP, ITERM_APP, RIO_APP or TERMINAL_APP.
#
# All terminals are opened the same way (open -n), with the same font, the
# same 120x40 grid, 10,000 lines of history (Ghostty counts its history in
# bytes, not lines, and is given its default of 10,000,000 bytes, which
# includes the screen), and the same command: termbench, which writes each
# payload to the terminal and waits for the terminal to answer a cursor
# position request. It waits a second and a half first, so no terminal is
# timed while it is still starting up. Every round runs each terminal once,
# and each round starts with a different one. Each launch takes the keyboard
# focus for a few seconds, so leave the machine alone while it runs, and keep
# its screen unlocked: several terminals open no window behind the lock
# screen.
#
# Memory is read twice each time: at once, and again after the terminal has
# been left alone for five seconds (TERN_BENCH_REST to change that), which is
# the state a terminal spends most of its life in.
#
# With TERN_BENCH_KEYS=N it also times N key presses in each terminal, from
# the key going down to the frame that shows the letter (see run_keys below
# for the permission that needs).
#
# termbench also records what each terminal's own processes used: processor
# time and energy for the whole of the output, and per second while the
# terminal is left alone with nothing to do but show its cursor, and again
# with the cursor hidden (some terminals blink theirs out of the box and
# some do not).
#
# Every terminal runs from a private copy in the temporary folder, and all
# but Tern under a bundle identifier of its own, so the ones you have open,
# their saved windows and their settings are not touched, and this can run
# inside any of them. A terminal is opened only when nothing runs from its
# copy yet, and processes are found by the program the kernel started, never
# by a command line, so what runs from the copy afterwards is what this
# opened: that alone is measured, and stopped if it does not quit by itself.
# Nothing here signals this script or the terminal it runs in.
#
# Everything the terminals read lives in a temporary folder, not in the
# project: macOS asks for permission before an app may read Desktop, Documents
# or Downloads, and a terminal waiting on that question never starts.
#
# With TERN_BENCH_VTEBENCH=<vtebench checkout> it also runs vtebench in each
# terminal, TERN_BENCH_VTEBENCH_ROUNDS times (default 1), each round in a
# different order, and reports for each test the median over the rounds of
# each run's mean, with its spread and the machine's load (see run_vtebench).
# Rounds add up across runs of this script: TERN_BENCH_VTEBENCH_FIRST=N
# numbers the first round N and keeps the rounds before it, so a long series
# can be run in pieces; with TERN_BENCH_VTEBENCH_ROUNDS=0 it only reports.
# TERN_BENCH_VTEBENCH_MAX_LOAD=L leaves out of the report every run, of any
# terminal, during which the one-minute load average passed L.
# TERN_BENCH_FLOORS adds stand-ins that read and discard the output
# (scripts/discard.c), the floor any terminal could reach: "floor" alone, or
# "name=options" with the options separated by commas, as in
# TERN_BENCH_FLOORS="floor floor-spin=-n floor-1k=-r,1024".
#
# TERN_BENCH_TERN_APP measures another build of Tern than build/Tern.app, and
# TERN_BENCH_TERN_B adds a second build, shown as ternb, to every rotation, so
# two builds are compared under the same conditions.
set -euo pipefail
cd "$(dirname "$0")/.."
ROOT="$PWD"
ROUNDS="${1:-3}"
FONT="${TERN_BENCH_FONT:-Menlo}"
# The font's PostScript name, which iTerm2 and Terminal ask for.
FONT_PS="${TERN_BENCH_FONT_PS:-$FONT-Regular}"
TERN_SOURCE="${TERN_BENCH_TERN_APP:-$ROOT/build/Tern.app}"
TERN_B_SOURCE="${TERN_BENCH_TERN_B:-}"
TMP="${TMPDIR:-/tmp}"
WORK="${TERN_BENCH_DIR:-${TMP%/}/tern-bench}"
OUT="$WORK/results"
TERN_APP="$WORK/Tern.app"

typeset -A APP BIN
APP[ghostty]="${GHOSTTY_APP:-/Applications/Ghostty.app}"
APP[alacritty]="${ALACRITTY_APP:-/Applications/Alacritty.app}"
APP[kitty]="${KITTY_APP:-/Applications/kitty.app}"
APP[wezterm]="${WEZTERM_APP:-/Applications/WezTerm.app}"
APP[iterm]="${ITERM_APP:-/Applications/iTerm.app}"
APP[rio]="${RIO_APP:-/Applications/rio.app}"
APP[terminal]="${TERMINAL_APP:-/System/Applications/Utilities/Terminal.app}"
KNOWN=(ghostty alacritty kitty wezterm iterm rio terminal)

[[ -d "$TERN_SOURCE" ]] || { echo "$TERN_SOURCE is missing; run scripts/build-app.sh first" >&2; exit 1 }
[[ -z "$TERN_B_SOURCE" || -d "$TERN_B_SOURCE" ]] || { echo "$TERN_B_SOURCE is missing" >&2; exit 1 }

OTHERS=()
if [[ -n "${TERN_BENCH_TERMINALS:-}" ]]; then
    for name in ${=TERN_BENCH_TERMINALS}; do
        [[ "$name" == tern ]] && continue
        (( ${KNOWN[(Ie)$name]} )) || { echo "unknown terminal '$name'; the choices are: $KNOWN" >&2; exit 1 }
        [[ -d "${APP[$name]}" ]] || { echo "${APP[$name]} is missing" >&2; exit 1 }
        OTHERS+=("$name")
    done
else
    for name in $KNOWN; do
        [[ -d "${APP[$name]}" ]] && OTHERS+=("$name")
    done
fi
(( ${#OTHERS} )) || { echo "no other terminal is installed to compare with" >&2; exit 1 }
TERMINALS=("${OTHERS[@]}" tern)
[[ -n "$TERN_B_SOURCE" ]] && TERMINALS+=(ternb)

cargo build --release -p tern-bench
mkdir -p "$WORK" "$OUT"
cp "$ROOT/target/release/termbench" "$WORK/termbench"
BENCH="$WORK/termbench"

# This script and the processes it runs inside, its terminal among them:
# nothing here signals them, whatever program they run.
HOST=()
ancestor=$$
while [[ -n "$ancestor" ]] && (( ancestor > 1 )); do
    HOST+=("$ancestor")
    ancestor="$(ps -o ppid= -p "$ancestor" 2>/dev/null | tr -d ' ')" || ancestor=""
done

# The processes running a program, or anything inside an app's folder, as
# the kernel has them: by the program it started, not by a command line,
# which any process can mention. all_from includes this script and what it
# runs inside; running_from leaves them out.
#   all_from <program or folder>
#   running_from <program or folder>
all_from() {
    [[ -e "$1" ]] || return 0
    "$BENCH" pids "$1" || true
}
running_from() {
    local -a found
    found=($(all_from "$1"))
    (( ${#found} )) && print -rl -- ${found:|HOST}
    return 0
}

# Stops whatever still runs from a terminal's private copy, all of which
# this script opened: asked to quit first, then made to.
#   stop_terminal <name>
stop_terminal() {
    local -a left
    local try
    for try in {1..20}; do
        left=($(running_from "${APP[$1]}"))
        (( ${#left} )) || return 0
        if (( try == 1 )); then kill -TERM $left 2>/dev/null || true; fi
        sleep 0.1
    done
    kill -KILL $left 2>/dev/null || true
}

# Refuses a copy that something runs from already: a terminal left from an
# earlier run, or the one this script runs in.
#   check_idle <folder> <what to do when it is not>
check_idle() {
    local -a found
    found=($(all_from "$1"))
    (( ${#found} )) || return 0
    if (( ${#${found:*HOST}} )); then
        echo "this script is running inside $1, which it measures; run it from another terminal" >&2
    else
        echo "$1 is already running (process ${found[*]}), perhaps left from an earlier run; $2" >&2
    fi
    return 1
}

check_idle "$TERN_APP" "quit it and run this again" || exit 1
# The bundle holds a fixed set of files, so copying over an older copy is enough.
mkdir -p "$TERN_APP"
cp -R "$TERN_SOURCE/" "$TERN_APP/"
if [[ -n "$TERN_B_SOURCE" ]]; then
    check_idle "$WORK/TernB.app" "quit it and run this again" || exit 1
    rm -rf "$WORK/TernB.app"
    cp -R "$TERN_B_SOURCE" "$WORK/TernB.app"
fi
[[ -f "$WORK/payloads/long.txt" ]] || "$BENCH" gen "$WORK/payloads" --mb 30
PAYLOADS=("$WORK"/payloads/{ascii,dense,unicode,sgr,long}.txt)

# A private copy of an app under its own bundle identifier, so the real one,
# its settings and its saved windows are left alone, and whatever runs from
# the copy was opened here. It is made again when the app has been updated.
#   private_copy <name> <copy's file name> <identifier>
private_copy() {
    local copy="$WORK/$2"
    # Remade when the app has updated, and when the copy is no longer whole:
    # macOS clears old files out of the temporary folder and leaves the folders.
    if [[ -d "$copy" ]] && { [[ "${APP[$1]}/Contents/Info.plist" -nt "$copy/Contents/Info.plist" ]] \
        || ! codesign --verify "$copy" >/dev/null 2>&1; }; then
        check_idle "$copy" "quit it and run this again" || exit 1
        rm -rf "$copy"
    fi
    if [[ ! -d "$copy" ]]; then
        cp -R "${APP[$1]}" "$copy"
        /usr/libexec/PlistBuddy -c "Set :CFBundleIdentifier $3" "$copy/Contents/Info.plist"
        xattr -cr "$copy"
        if ! codesign --force --deep --sign - "$copy" >/dev/null 2>&1; then
            rm -rf "$copy"
            echo "could not sign the copy of ${APP[$1]}; it would not open" >&2
            exit 1
        fi
        defaults write "$3" SUEnableAutomaticChecks -bool false
        defaults write "$3" SUHasLaunchedBefore -bool true
    fi
    APP[$1]="$copy"
}

ITERM_ID=com.kaicui.tern.bench.iterm
TERMINAL_ID=com.kaicui.tern.bench.terminal
APP[tern]="$TERN_APP"
BIN[tern]="$TERN_APP/Contents/MacOS/tern"
APP[ternb]="$WORK/TernB.app"
BIN[ternb]="$WORK/TernB.app/Contents/MacOS/tern"
for name in $OTHERS; do
    case "$name" in
        ghostty) private_copy ghostty GhosttyBench.app com.kaicui.tern.bench.ghostty; BIN[ghostty]="${APP[ghostty]}/Contents/MacOS/ghostty" ;;
        iterm) private_copy iterm ITermBench.app "$ITERM_ID"; BIN[iterm]="${APP[iterm]}/Contents/MacOS/iTerm2" ;;
        terminal) private_copy terminal TerminalBench.app "$TERMINAL_ID"; BIN[terminal]="${APP[terminal]}/Contents/MacOS/Terminal" ;;
        alacritty) private_copy alacritty AlacrittyBench.app com.kaicui.tern.bench.alacritty; BIN[alacritty]="${APP[alacritty]}/Contents/MacOS/alacritty" ;;
        kitty) private_copy kitty KittyBench.app com.kaicui.tern.bench.kitty; BIN[kitty]="${APP[kitty]}/Contents/MacOS/kitty" ;;
        wezterm) private_copy wezterm WezTermBench.app com.kaicui.tern.bench.wezterm; BIN[wezterm]="${APP[wezterm]}/Contents/MacOS/wezterm-gui" ;;
        rio) private_copy rio RioBench.app com.kaicui.tern.bench.rio; BIN[rio]="${APP[rio]}/Contents/MacOS/rio" ;;
    esac
done
for name in $TERMINALS; do
    check_idle "${APP[$name]}" "quit it and run this again" || exit 1
done

# Opens a terminal from its private copy, running the command given, when
# nothing runs from the copy yet.
#   open_terminal <name> <command...>
open_terminal() {
    local name="$1"
    shift
    check_idle "${APP[$name]}" "$name is not run this time" || return 1
    "start_$name" "$@"
}

# Waits for the terminal just opened to start and prints its process id.
# A process started by another one running the same program is left out: a
# terminal forks to start its shell, and the fork runs the terminal's
# program until it execs the shell, which is no process with a window.
#   started_pid <name> <seconds>
started_pid() {
    local name="$1" deadline=$(( SECONDS + $2 )) pid parent
    local -a found
    while (( SECONDS <= deadline )); do
        found=($(running_from "${BIN[$name]}"))
        for pid in $found; do
            parent="$(ps -o ppid= -p "$pid" 2>/dev/null | tr -d ' ')"
            [[ -n "$parent" ]] && (( ! ${found[(Ie)$parent]} )) && { print -r -- "$pid"; return 0 }
        done
        sleep 0.01
    done
    return 1
}

# Terminal keeps its font as an archived object; make that once.
if (( ${OTHERS[(Ie)terminal]} )) && [[ ! -f "$WORK/terminal-font.b64" ]]; then
    print -r -- 'import AppKit
let font = NSFont(name: CommandLine.arguments[1], size: 13) ?? NSFont.userFixedPitchFont(ofSize: 13)!
let data = try! NSKeyedArchiver.archivedData(withRootObject: font, requiringSecureCoding: true)
print(data.base64EncodedString())' > "$WORK/terminal-font.swift"
    swift "$WORK/terminal-font.swift" "$FONT_PS" > "$WORK/terminal-font.b64"
fi

# Seconds a terminal is left alone before its memory is read a second time.
REST="${TERN_BENCH_REST:-5}"

# Adds a process's memory to a result file: its physical footprint, which is
# what Activity Monitor shows.
#   footprint <pid> <label> <result file> <when>
footprint() {
    local mb
    mb="$(vmmap --summary "$1" 2>/dev/null | awk '/Physical footprint:/ { v=$3; if (v ~ /G$/) { sub(/G/,"",v); v*=1024 } else if (v ~ /K$/) { sub(/K/,"",v); v/=1024 } else { sub(/M/,"",v) } printf "%.1f", v; exit }')"
    [[ -n "$mb" ]] && echo "{\"label\":\"$2\",\"event\":\"memory\",\"when\":\"$4\",\"footprint_mb\":$mb}" >> "$3"
    return 0
}

# Follows one launch to its end: records when the window reached the screen,
# waits for termbench to finish, records the terminal's memory at once and
# again after a rest, then waits for the terminal to exit by itself (most quit
# when termbench ends) and stops it if it does not.
#   follow <name> <result file> <launch time> <when, for the memory line>
follow() {
    local name="$1" file="$2" t0="$3" when="$4" pid waited=0
    if ! pid="$(started_pid "$name" 10)"; then
        echo "$name: did not start" >&2
        stop_terminal "$name"
        return 1
    fi
    "$BENCH" window "$pid" "$t0" "$name" "$file" || true
    while ! grep -q '"event":"done"' "$file" 2>/dev/null; do
        sleep 0.2
        waited=$((waited + 1))
        if (( waited > 600 )); then
            echo "$name: no result after 2 minutes; is the screen locked, or a permission question or another dialog waiting on it?" >&2
            stop_terminal "$name"
            return 1
        fi
    done
    # An idle launch settles for a moment first, so start-up work is not counted.
    [[ "$when" == "after launch" ]] && sleep 1.5
    footprint "$pid" "$name" "$file" "$when"
    # And once more after the terminal has been left alone for a while, which
    # is the state a terminal spends most of its life in.
    sleep "$REST"
    footprint "$pid" "$name" "$file" "at rest $when"
    waited=0
    while [[ -n "$(running_from "${APP[$name]}")" ]]; do
        sleep 0.2
        waited=$((waited + 1))
        if (( waited > 5 * (REST + 6) )); then stop_terminal "$name"; break; fi
    done
}

# Each start_<name> opens that terminal running the command given as its
# arguments, at 120x40 in the bench font.

start_tern() {
    tern_with "${APP[tern]}" "$@"
}
start_ternb() {
    tern_with "${APP[ternb]}" "$@"
}
tern_with() {
    local app="$1" conf="$WORK/tern.conf"
    shift
    print -r -- "font-family = $FONT
font-size = 13
window-width = 120
window-height = 40
scrollback-lines = 10000
confirm-close = false
quit-after-last-window-closed = true" > "$conf"
    open -n "$app" --args --config-file "$conf" -e "$@"
}

# Ghostty limits its history by memory, in bytes, screen included, and not
# by lines; how many lines fit depends on what they hold. It is given its
# own default, written out so the run does not depend on it.
start_ghostty() {
    local conf="$WORK/ghostty.conf"
    print -r -- "font-family = $FONT
font-size = 13
window-width = 120
window-height = 40
scrollback-limit = 10000000
window-save-state = never
auto-update = off
confirm-close-surface = false
quit-after-last-window-closed = true
shell-integration = none
initial-command = direct:$*" > "$conf"
    open -n "${APP[ghostty]}" --args --config-default-files=false "--config-file=$conf"
}

start_alacritty() {
    local conf="$WORK/alacritty.toml"
    print -r -- "[font]
size = 13
normal = { family = \"$FONT\" }

[window]
dimensions = { columns = 120, lines = 40 }

[scrolling]
history = 10000" > "$conf"
    open -n "${APP[alacritty]}" --args --config-file "$conf" -e "$@"
}

start_kitty() {
    local conf="$WORK/kitty.conf"
    print -r -- "font_family $FONT
font_size 13
remember_window_size no
initial_window_width 120c
initial_window_height 40c
scrollback_lines 10000
confirm_os_window_close 0
update_check_interval 0
shell_integration disabled
macos_quit_when_last_window_closed yes" > "$conf"
    open -n "${APP[kitty]}" --args --config "$conf" "$@"
}

start_wezterm() {
    local conf="$WORK/wezterm.lua"
    print -r -- "local wezterm = require 'wezterm'
return {
  font = wezterm.font('$FONT'),
  font_size = 13,
  initial_cols = 120,
  initial_rows = 40,
  scrollback_lines = 10000,
  check_for_updates = false,
  window_close_confirmation = 'NeverPrompt',
  exit_behavior = 'Close',
}" > "$conf"
    open -n "${APP[wezterm]}" --args --config-file "$conf" start --always-new-process -- "$@"
}

# Rio sizes its window in points, not cells; these make 120x40 in Menlo 13.
# Its settings outside a [section] are read only before the first one.
RIO_WIDTH="${TERN_BENCH_RIO_WIDTH:-968}"
RIO_HEIGHT="${TERN_BENCH_RIO_HEIGHT:-652}"
start_rio() {
    mkdir -p "$WORK/rio"
    print -r -- "confirm-before-quit = false
scrollback-history-limit = 10000

[fonts]
size = 13
family = \"$FONT\"

[window]
width = $RIO_WIDTH
height = $RIO_HEIGHT" > "$WORK/rio/config.toml"
    open -n "${APP[rio]}" --env "RIO_CONFIG_HOME=$WORK/rio" --args -e "$@"
}

# iTerm2 and Terminal take their command from their settings, so each launch
# writes the settings of the private copy first.
start_iterm() {
    local plist="$WORK/iterm.plist"
    print -r -- "<?xml version=\"1.0\" encoding=\"UTF-8\"?>
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">
<plist version=\"1.0\"><dict>
<key>Default Bookmark Guid</key><string>tern-bench</string>
<key>New Bookmarks</key><array><dict>
  <key>Guid</key><string>tern-bench</string>
  <key>Name</key><string>bench</string>
  <key>Custom Command</key><string>Yes</string>
  <key>Command</key><string>$*</string>
  <key>Columns</key><integer>120</integer>
  <key>Rows</key><integer>40</integer>
  <key>Normal Font</key><string>$FONT_PS 13</string>
  <key>Scrollback Lines</key><integer>10000</integer>
  <key>Terminal Type</key><string>xterm-256color</string>
  <key>Close Sessions On End</key><true/>
  <key>Prompt Before Closing 2</key><integer>0</integer>
</dict></array>
<key>QuitWhenAllWindowsClosed</key><true/>
<key>PromptOnQuit</key><false/>
<key>OnlyWhenMoreTabs</key><false/>
<key>NoSyncTipsDisabled</key><true/>
<key>NoSyncNeverRemindPrefsChangesLostForFile</key><true/>
<key>OpenArrangementAtStartup</key><false/>
<key>OpenNoWindowsAtStartup</key><false/>
<key>moveToApplicationsFolderAlertSuppress</key><true/>
<key>SUEnableAutomaticChecks</key><false/>
<key>SUHasLaunchedBefore</key><true/>
</dict></plist>" > "$plist"
    defaults import "$ITERM_ID" "$plist"
    open -n "${APP[iterm]}"
}

start_terminal() {
    local plist="$WORK/terminal.plist"
    print -r -- "<?xml version=\"1.0\" encoding=\"UTF-8\"?>
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">
<plist version=\"1.0\"><dict>
<key>Default Window Settings</key><string>Bench</string>
<key>Startup Window Settings</key><string>Bench</string>
<key>NSQuitAlwaysKeepsWindows</key><false/>
<key>Window Settings</key><dict><key>Bench</key><dict>
  <key>name</key><string>Bench</string>
  <key>type</key><string>Window Settings</string>
  <key>ProfileCurrentVersion</key><real>2.07</real>
  <key>CommandString</key><string>$*</string>
  <key>RunCommandAsShell</key><false/>
  <key>columnCount</key><integer>120</integer>
  <key>rowCount</key><integer>40</integer>
  <key>Font</key><data>$(<"$WORK/terminal-font.b64")</data>
  <key>ShouldLimitScrollback</key><integer>1</integer>
  <key>ScrollbackLines</key><integer>10000</integer>
  <key>shellExitAction</key><integer>0</integer>
  <key>warnOnShellCloseAction</key><integer>0</integer>
</dict></dict>
</dict></plist>" > "$plist"
    defaults import "$TERMINAL_ID" "$plist"
    open -n "${APP[terminal]}"
}

#   run <terminal> <round> <idle|flood>
# With no payloads termbench only reports that it started and stays alive for
# a few seconds.
run() {
    local name="$1" file="$OUT/$1-$3-$2.jsonl" when="after launch" t0
    local -a files
    [[ "$3" == flood ]] && { files=("${PAYLOADS[@]}"); when="after the flood" }
    rm -f "$file"
    t0="$("$BENCH" now)"
    # An idle launch stays longer: what the terminal uses at rest is measured
    # twice, around the second look at its memory.
    local hold=$(( (REST + 7) * 1000 ))
    [[ "$3" == idle ]] && hold=$(( (2 * REST + 8) * 1000 ))
    # What termbench is told goes into a file, a line each: iTerm2 and Terminal
    # take their command as one string, and Terminal starts nothing when the
    # string is longer than about a thousand characters.
    print -rl -- inside --out "$file" --label "$name" --t0 "$t0" --iters 1 --settle-ms 1500 --hold-ms "$hold" --usage-of "${APP[$name]}" --rest-ms $(( (REST - 2) * 1000 )) "${files[@]}" > "$WORK/args-$name"
    open_terminal "$name" "$BENCH" "@$WORK/args-$name" || return 0
    follow "$name" "$file" "$t0" "$when" || true
}

# Runs vtebench, the benchmark Alacritty's authors wrote, in one terminal and
# leaves its samples in a file. It is a second opinion from a tool that was
# not written for Tern. Beside the samples, vtebench-NAME-rROUND.dat.load
# holds the machine's load average (one minute) as the run began and as it
# ended, and what else was using a processor at the end: the processes
# outside the run that used more than a fifth of one, which make the round
# suspect.
#   run_vtebench <terminal or floor> <round>
VTEBENCH="${TERN_BENCH_VTEBENCH:-}"
VTE_SECS="${TERN_BENCH_VTEBENCH_SECS:-5}"
VTE_ROUNDS="${TERN_BENCH_VTEBENCH_ROUNDS:-1}"
VTE_FIRST="${TERN_BENCH_VTEBENCH_FIRST:-1}"
VTE_MAX_LOAD="${TERN_BENCH_VTEBENCH_MAX_LOAD:-}"
typeset -A FLOOR
for spec in ${=TERN_BENCH_FLOORS:-}; do
    FLOOR[${spec%%=*}]="${${spec#*=}//,/ }"
    [[ "$spec" == *=* ]] || FLOOR[$spec]=""
    [[ "${spec%%=*}" == floor* ]] || { echo "a floor's name starts with floor: $spec" >&2; exit 1 }
done
load1() {
    sysctl -n vm.loadavg | awk '{ print $2 }'
}
# Processes using more than a fifth of a processor, but for the terminal
# measured, vtebench and what it runs, and the window server, which draws.
busy_elsewhere() {
    ps -Ao %cpu=,comm= | awk -v app="${APP[$1]:-none}" '
        $1 >= 20 {
            cpu = $1; $1 = ""; sub(/^ /, "")
            if (index($0, app) == 1 || $0 ~ /(vtebench|discard|WindowServer|kernel_task)$/ || $0 ~ /^(\/bin\/)?(sh|zsh|bash|cat|ps|awk)$/) next
            n = split($0, part, "/"); printf "%s%s(%d%%)", sep, part[n], cpu; sep = ","
        }'
}
run_vtebench() {
    local name="$1" dat="$OUT/vtebench-$1-r$2.dat" script="$WORK/vtebench-$1.sh" waited=0 start
    rm -f "$dat" "$dat.done" "$dat.load"
    print -r -- "#!/bin/sh
sleep 1.5
cd '$VTEBENCH' && ./target/release/vtebench -s -b benchmarks --max-secs $VTE_SECS --dat '$dat'
stty size > '$dat.done'" > "$script"
    chmod +x "$script"
    start="$(load1)"
    if [[ "$name" == floor* ]]; then
        # A stand-in runs here and now, not opened as an app.
        "$WORK/discard" ${=FLOOR[$name]} /bin/sh "$script" > /dev/null 2>&1 || true
    else
        open_terminal "$name" /bin/sh "$script" || return 0
        while [[ ! -f "$dat.done" ]]; do
            sleep 0.5
            waited=$((waited + 1))
            if (( waited > 600 )); then echo "$name: vtebench did not finish in 5 minutes" >&2; break; fi
        done
    fi
    print -r -- "$start $(load1) $(busy_elsewhere "$name")" > "$dat.load"
    [[ "$name" == floor* ]] && return 0
    waited=0
    while [[ -n "$(running_from "${APP[$name]}")" ]]; do
        sleep 0.2
        waited=$((waited + 1))
        if (( waited > 15 )); then stop_terminal "$name"; break; fi
    done
}

# Times key presses in one terminal: how long from a key going down to the
# frame that shows the letter (scripts/keylat.swift). The terminal runs cat
# with its cursor hidden, so that a key press changes the screen and nothing
# else does. Watching the screen and pressing keys need permission, which
# macOS gives to an app: build/KeyLatency.app, which runs the tool. It has to
# be given Screen Recording and Accessibility once, under Privacy & Security
# in System Settings; it keeps them for as long as the app is not built anew,
# which is why it is kept beside Tern.app and not with the temporary files.
#   run_keys <terminal>
KEYS="${TERN_BENCH_KEYS:-0}"
KEYLAT_APP="$ROOT/build/KeyLatency.app"
KEYLAT="$WORK/keylat"
build_keylat() {
    # The app is built once and then left alone: permission is given to the
    # program as it was built.
    if [[ ! -x "$KEYLAT_APP/Contents/MacOS/KeyLatency" ]]; then
        mkdir -p "$KEYLAT_APP/Contents/MacOS"
        cc -O -o "$KEYLAT_APP/Contents/MacOS/KeyLatency" "$ROOT/scripts/keylat-launcher.c" -framework ApplicationServices
        print -r -- '<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>com.kaicui.tern.bench.keylatency</string>
<key>CFBundleName</key><string>KeyLatency</string>
<key>CFBundleExecutable</key><string>KeyLatency</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleVersion</key><string>1</string>
<key>LSBackgroundOnly</key><true/>
<key>NSScreenCaptureUsageDescription</key><string>Times how long a key press takes to reach the screen in a terminal.</string>
</dict></plist>' > "$KEYLAT_APP/Contents/Info.plist"
        codesign --force --sign - "$KEYLAT_APP" >/dev/null 2>&1
    fi
    if [[ ! -x "$KEYLAT" || "$ROOT/scripts/keylat.swift" -nt "$KEYLAT" ]]; then
        swiftc -O -o "$KEYLAT" "$ROOT/scripts/keylat.swift"
    fi
}
run_keys() {
    local name="$1" file="$OUT/keys-$1.jsonl" script="$WORK/keys.sh" pid waited=0
    rm -f "$file"
    print -r -- "#!/bin/sh
printf '\\033[?25l'
exec cat > /dev/null" > "$script"
    chmod +x "$script"
    open_terminal "$name" /bin/sh "$script" || return 0
    if ! pid="$(started_pid "$name" 10)"; then
        echo "$name: did not start" >&2
        stop_terminal "$name"
        return 0
    fi
    # Its window up and at rest.
    sleep 3
    open -g -n "$KEYLAT_APP" --args "$KEYLAT" "$pid" "$KEYS" "$file" "$name" || true
    # Until the tool says it is done or says what stopped it: a press takes a
    # third of a second or so.
    waited=0
    while ! grep -qE '"event":"(keys|error)"' "$file" 2>/dev/null; do
        sleep 0.5
        waited=$((waited + 1))
        if (( waited > KEYS + 60 )); then echo "$name: the key presses were not all timed" >&2; break; fi
    done
    grep -h '"event":"error"' "$file" 2>/dev/null | sed -E 's/.*"label":"([^"]*)".*"message":"([^"]*)".*/\1: \2/' >&2 || true
    stop_terminal "$name"
    sleep 0.5
}

rm -f "$OUT"/*.jsonl(N)
# Earlier rounds of vtebench stay when this run adds to them.
if [[ -n "$VTEBENCH" ]] && (( VTE_FIRST == 1 && VTE_ROUNDS > 0 )); then
    rm -f "$OUT"/vtebench-*(N)
fi
COUNT=${#TERMINALS}
if (( ROUNDS > 0 )); then
    for round in $(seq 1 "$ROUNDS"); do
        echo "round $round of $ROUNDS"
        for mode in idle flood; do
            for i in $(seq 0 $((COUNT - 1))); do
                run "${TERMINALS[$(( (i + round - 1) % COUNT + 1 ))]}" "$round" "$mode"
                sleep 1
            done
        done
    done
fi
if [[ -n "$VTEBENCH" ]]; then
    [[ -x "$VTEBENCH/target/release/vtebench" ]] || { echo "$VTEBENCH/target/release/vtebench is missing; build vtebench there with cargo build --release" >&2; exit 1 }
    if (( ${#FLOOR} )) && [[ ! -x "$WORK/discard" || "$ROOT/scripts/discard.c" -nt "$WORK/discard" ]]; then
        cc -O2 -o "$WORK/discard" "$ROOT/scripts/discard.c"
    fi
    # Every round starts with a different one, as above.
    VTE_ALL=("${TERMINALS[@]}" ${(ok)FLOOR})
    # Not seq, which counts down when its end is before its start.
    for (( round = VTE_FIRST; round < VTE_FIRST + VTE_ROUNDS; round++ )); do
        for i in $(seq 0 $(( ${#VTE_ALL} - 1 ))); do
            name="${VTE_ALL[$(( (i + round - 1) % ${#VTE_ALL} + 1 ))]}"
            echo "vtebench round $round in $name (load $(load1))"
            run_vtebench "$name" "$round"
            sleep 1
        done
    done
fi
if (( KEYS > 0 )); then
    build_keylat
    # Whether the app may watch the screen and press keys; if not, it asks,
    # which is what puts it in the lists to be switched on.
    rm -f "$WORK/keylat-permission"
    open -g -n "$KEYLAT_APP" --args "$KEYLAT" --check "$WORK/keylat-permission" || true
    for _ in {1..50}; do [[ -s "$WORK/keylat-permission" ]] && break; sleep 0.1; done
    if ! grep -q '"screen":true,"keys":true' "$WORK/keylat-permission" 2>/dev/null; then
        open -g -n "$KEYLAT_APP" || true
        echo "key presses were not timed: KeyLatency ($KEYLAT_APP) needs Screen Recording and Accessibility, under Privacy & Security in System Settings ($(sed -E 's/.*"screen":([a-z]+),"keys":([a-z]+).*/screen recording: \1, accessibility: \2/' "$WORK/keylat-permission" 2>/dev/null)); switch both on for it and run this again" >&2
        KEYS=0
    fi
    if (( KEYS > 0 )); then
        for name in $TERMINALS; do
            echo "$KEYS key presses in $name"
            run_keys "$name"
            sleep 1
        done
    fi
fi

echo
echo "font: $FONT 13    grid: 120x40    Tern: $("${BIN[tern]}" --version)"
for name in $OTHERS; do
    echo "$name: $(defaults read "${APP[$name]}/Contents/Info" CFBundleShortVersionString 2>/dev/null)"
done
if (( ROUNDS > 0 || KEYS > 0 )); then
    # A terminal measured at another size was given a different amount of work.
    # The size is read as each payload starts: some terminals start the
    # command before their window has its final size.
    grep -h '"event":"run"' "$OUT"/*.jsonl | grep -v '"cols":120,"rows":40' | sed -E 's/.*"label":"([^"]*)".*"cols":([0-9]+),"rows":([0-9]+).*/warning: \1 ran at \2x\3, not 120x40/' | sort -u || true
    "$BENCH" summarize "$OUT"/*.jsonl
fi
if [[ -n "$VTEBENCH" ]]; then
    echo
    for dat in "$OUT"/vtebench-*.dat(N); do
        [[ "$(cat "$dat.done" 2>/dev/null)" == "40 120" ]] || echo "warning: ${${dat:t:r}#vtebench-} ran vtebench at '$(cat "$dat.done" 2>/dev/null)' (rows columns), not 40 120"
    done
    # Two arguments: zsh does not split an expansion into words by itself.
    limit=()
    [[ -n "$VTE_MAX_LOAD" ]] && limit=(--max-load "$VTE_MAX_LOAD")
    "$BENCH" vtebench $limit "$OUT"/vtebench-*.dat(N)
fi
