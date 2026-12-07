# MTRgraph — build and test guide

Commands below assume the repository root. Run everything from there. Rust
1.85+ (edition 2024) is required; the current stable toolchain is fine. There
are no third-party crates, so no network access is needed after the toolchain
and the Windows target are installed.

## 1. One-time prerequisites

```sh
rustup target add x86_64-pc-windows-gnu
# Debian/Ubuntu:
sudo apt install mingw-w64 wine xvfb xdotool imagemagick
```

`x86_64-w64-mingw32-gcc` is the linker for the Windows GNU target. Wine is
only a smoke-test environment, not proof of native Windows behavior.

## 2. Everyday checks

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo test --test cli_e2e       # binary-level dispatch/history checks
cargo build --release --locked

# dependency and unsafe audits
cargo tree                       # must print only mtrg
test ! -e build.rs
scripts/check-unsafe.sh
```

Expected: zero warnings, all tests pass, `cargo tree` has one line. CI runs
the same Linux gates plus the Windows cross-build and import-table check; run
them locally before a release claim.

## 3. Network-dependent tests (opt-in)

The default suite is hermetic: it uses the demo transport, synthetic ticks,
and temporary files. Real ICMP tests are opt-in:

```sh
MTRG_NET_TESTS=1 cargo test -- --nocapture net_
```

They probe `127.0.0.1` (always answers) and `1.1.1.1` (may be blocked by the
local network/NAT; the test reports skip rather than failing when the first
probe times out). Do not add a test that depends on a public host responding.

## 4. Headless smoke tests

```sh
rm -f /tmp/mtrg-demo.mtrg
./target/release/mtrg --demo --headless --duration-secs 3
./target/release/mtrg --demo --headless --duration-secs 3 --history /tmp/mtrg-demo.mtrg
./target/release/mtrg --headless 127.0.0.1 --duration-secs 3 --no-save
./target/release/mtrg --replay /tmp/mtrg-demo.mtrg --headless
```

The first run must print `history=not recording` and leave no history or
settings file. The history path is printed only when `--history` is explicit.
`--no-save` remains accepted and forces the memory-only default. Headless
status lines appear at most once per second (or once per interval when
slower), so a short run does not flood the terminal. `--replay` in headless
mode prints the loaded summary and exits; `--duration-secs` is a wall-clock
deadline, not a replay loop control. A deadline run whose target never
resolved exits 1 with `resolution_error=...`; a SIGINT/SIGTERM interrupt still
exits 0. `--exit-after-ms` is a GUI option and is ignored by headless mode.

No-target usage checks (all exit 2, no window, no file):

```sh
./target/release/mtrg --headless
./target/release/mtrg --history /tmp/no-target.mtrg
```

## 5. GUI smoke tests on a private display

Run GUI smoke tests on a private Xvfb display rather than an active desktop
session:

```sh
Xvfb :99 -screen 0 1400x1000x24 >/tmp/mtrg-xvfb.log 2>&1 &
XVFB_PID=$!
export DISPLAY=:99

# headless render, no window manager required
rm -f /tmp/mtrg-demo.ppm /tmp/mtrg-launcher.ppm
./target/release/mtrg --demo --screenshot /tmp/mtrg-demo.ppm \
    --exit-after-ms 1500
identify /tmp/mtrg-demo.ppm        # valid PPM, 1280x820
convert /tmp/mtrg-demo.ppm /tmp/mtrg-demo.png

# no target: the frame must be the non-blank empty launcher
./target/release/mtrg --screenshot /tmp/mtrg-launcher.ppm \
    --exit-after-ms 1500
identify /tmp/mtrg-launcher.ppm    # valid PPM, 1280x820

# window actually exists while running
./target/release/mtrg --demo --duration-secs 5 &
APP_PID=$!
sleep 1
xdotool search --name MTRgraph
kill $APP_PID 2>/dev/null || true
kill $XVFB_PID
```

Screenshots are created with create-new semantics: an existing path is never
overwritten, so remove `/tmp/mtrg-demo.ppm` and `/tmp/mtrg-launcher.ppm` (or
use fresh names) before each run. A failed write makes the process exit
non-zero; it is not a silent success. A plain `--exit-after-ms 500` run
without `--screenshot` also exits after that GUI deadline. A normal run
without either option stays open until the window is closed.

Pixel acceptance: the demo screenshot must not be a single flat color; it must
contain the background, panel background, text color, and loss-red color
within expected tolerances. The launcher must contain background, panel, text,
and accent pixels, and no data lane. `tests/render.rs` performs these checks
without a display; the PPM smoke test verifies the platform loop and blit
path. Render tests cover 1280×820 at scales 1 and 2, 900×640 at scale 1, and
1280×900 at scale 2, including tab switching/reorder/close and the empty
launcher.
Screenshot runs never read or write `ui-state.conf`, so the no-target frame is
deterministic even when a previous GUI run saved tabs.

Settings/tab persistence check (private config directory, no real user state):

```sh
export XDG_CONFIG_HOME=/tmp/mtrg-config
rm -rf "$XDG_CONFIG_HOME"
./target/release/mtrg --demo --duration-secs 1   # demo never writes state
test ! -e "$XDG_CONFIG_HOME/mtrg/ui-state.conf"
# A normal live run writes the file on exit; use a host the local machine can
# reach without public DNS, then launch normally to confirm tab restoration.
./target/release/mtrg 127.0.0.1 --exit-after-ms 1500
grep -E '^(theme|lang|font_px|zoom_pct|window_w|window_h|timeframe_ms|tab|tab_selected|tab_interval|tab_mtr)=' \
    "$XDG_CONFIG_HOME/mtrg/ui-state.conf"
./target/release/mtrg --exit-after-ms 1500   # restores the 127.0.0.1 tab
rm -rf "$XDG_CONFIG_HOME"
```

The state file must contain only `mtrg-ui-state 1`, the documented setting
keys, and `tab=`/`tab_selected=`/`tab_interval=`/`tab_mtr=` lines. It must not
contain RTT, loss, tick, route, or history data. Clicking a hop row (or using
the arrow keys) and then closing the window must leave `tab_selected=<index>`;
clicking the selected row again must leave `tab_selected=none`. Changing a
tab's interval with `+`/`-` must leave that tab's own `tab_interval=<ms>` while
other tabs keep theirs. Toggling MTR on one tab must leave `tab_mtr=1` for that
tab and `tab_mtr=0` for tabs left in the graph split. Dragging a tab left or
right must reorder its `tab=` block and update `active_tab=` to the dragged
tab's new index.

Multi-tab shutdown smoke: start `--demo --no-save --timeout-ms 10000
--interval-ms 10000`, add seven tabs to a blackholed target (for example
`240.0.0.1`), wait for probes to block, then close the window. The reference
run stopped all eight tabs in **2.07 s** total; the P-10 budget is under 3 s.
Do not serialize per-tab stops into N × 2 s.

To inspect the actual window composition (rather than the canvas PPM):

```sh
import -display :99 -window root /tmp/mtrg-x11.png
```

## 6. Windows packaging and Wine smoke test

The build script produces the native binary and both portable Windows
executables (English default and PT-BR default), verifying each PE import table:

```sh
scripts/build.sh
# native:           target/release/mtrg
# Windows (EN):     target/x86_64-pc-windows-gnu/release/mtrg.exe
# Windows (PT-BR):  target/ptbr/x86_64-pc-windows-gnu/release/mtrg.exe
```

The default Windows build starts in English with the dark theme; the PT-BR
variant enables `--features default-ptbr` and starts in Brazilian Portuguese.
`--lang`/`--theme` override either default. `scripts/build.sh --windows-only`
skips the native build. CI uses `--windows-only`, builds both variants, and
uploads them as `mtrg-windows-x86_64` and `mtrg-windows-x86_64-ptbr`. Each
executable is a single file with no installer or third-party runtime DLLs.

```sh
WIN_EXE=target/x86_64-pc-windows-gnu/release/mtrg.exe
x86_64-w64-mingw32-objdump -p "$WIN_EXE" \
    | grep 'DLL Name'
```

Acceptance: imports are system DLLs only. The current release build imports
`bcryptprimitives.dll`, `bcrypt.dll`, `GDI32.dll`, `IPHLPAPI.DLL`,
`KERNEL32.dll`, `msvcrt.dll`, `ntdll.dll`, `api-ms-win-core-synch-l1-2-0.dll`,
`USER32.dll`, and `WS2_32.dll`. `libgcc_s_*.dll` or other MinGW runtime DLLs
are a failure; the GNU target must use the static runtime. Both variants must
also report the Windows GUI subsystem, so Explorer never opens a console
window; `scripts/build.sh` fails the build otherwise:

```sh
x86_64-w64-mingw32-objdump -p "$WIN_EXE" | grep '^Subsystem'
# Subsystem		00000002	(Windows GUI)
```

Run Wine only on a private Xvfb display rather than an active desktop session.
Start the display, verify it, and reuse one initialized prefix so the Wine
configuration dialog does not reappear:

```sh
Xvfb :98 -screen 0 1400x1000x24 &
export DISPLAY=:98
xdpyinfo -display :98 >/dev/null   # must succeed before any wine command
export WINEPREFIX=/tmp/mtrg-wine   # reuse; do not delete per run
export WINEDLLOVERRIDES='mscoree,mshtml='
wineboot -i
```

If `xdpyinfo` fails, stop: never run Wine with `DISPLAY` unset or `:0`, and
never delete the prefix inside a test loop.

```sh
WINEDEBUG=-all wine "$WIN_EXE" --version

WINEDEBUG=-all wine "$WIN_EXE" \
    --demo --headless --duration-secs 3 --no-save

rm -f /tmp/mtrg-win.ppm /tmp/mtrg-win-launcher.ppm
SCREENSHOT=$(winepath -w /tmp/mtrg-win.ppm)
WINEDEBUG=-all wine "$WIN_EXE" \
    --demo --screenshot "$SCREENSHOT" --exit-after-ms 1500
identify /tmp/mtrg-win.ppm

# No target: exercise the launcher path and the tab-strip/input drawing.
LAUNCHER=$(winepath -w /tmp/mtrg-win-launcher.ppm)
WINEDEBUG=-all wine "$WIN_EXE" \
    --screenshot "$LAUNCHER" --exit-after-ms 1500
identify /tmp/mtrg-win-launcher.ppm
```

Both screenshot paths are create-new, so remove `/tmp/mtrg-win.ppm` and
`/tmp/mtrg-win-launcher.ppm` before a rerun or the process will report an
error. Verify the demo image is not a flat color and the launcher contains the
host-field/panel text; Wine can render the window without a window manager,
but the PPM is the acceptance artifact.

Wine's ICMP implementation is incomplete. A real trace under Wine may show
timeouts; that does not fail the UI smoke test. Native Windows validation is a
release gate listed in `PURPOSE.md`.

## 7. Test suites and what they cover

| Suite | Location | Covers |
|---|---|---|
| Format unit | `src/history.rs` | header/block round-trip, CRC, every corruption boundary, cap, END, replay |
| Format integration | `tests/history.rs` | whole-file round-trip, truncation, duplicate/monotonic timestamps |
| Timeline | `src/timeline.rs`, `tests/timeline.rs` | packed-ring eviction, active mask, 7-day aggregation, capacity at 1 s/250 ms/100 ms, bucket math |
| Stats | `src/stats.rs` | loss, min/max/avg/stddev/jitter, empty/one-sample series |
| ICMP parsing | `src/probe/*` (test modules) | echo/reply/time-exceeded/unreachable, truncated/wrong id/seq/token, fuzz loop |
| CLI | `src/cli.rs` | every flag, conflicts, bounds, host validation, no-target launcher rules, `.mtrg` positional |
| CLI end-to-end | `tests/cli_e2e.rs` | binary exit codes/text, headless demo, headless leaves no state/history, history/replay, no-target usage errors, closed stdout pipe |
| State | `src/state.rs`, `src/ui/tests.rs` | ui-state.conf round-trip, window/settings/tab restore, per-tab hop selection (index/cleared/default), deferred-route selection, per-tab sampling intervals, per-tab MTR view, tab reorder order/active index, legacy global MTR fallback, caps, invalid values/hosts, temp-file replace, reset-to-defaults, no measured data written |
| Time | `src/timefmt.rs` | leap years, UTC/local, backward clock, formatting |
| Render | `src/ui/*`, `tests/render.rs` | 1280×820 frames at scale 1 and 2, 900×640 at scale 1, 1280×900 at scale 2, empty launcher/host entry, tab add/switch/reorder/close, `W` close hotkey, restored settings/tabs/window size, reset-to-defaults, dimmed settings/help overlays, compact help note box with version, history/replay error toast, MTR full-window table with separate IP/PTR/ASN columns and ECMP grouping, per-tab MTR switching, divider/crosshair precedence, matching vertical/horizontal crosshair guides, input blur, settings click-away, Enter host-focus, always-visible zoom Reset, reset/timeframe hotkeys, arrow-key hop focus with scrolling, interval stepping, parallel stop, colors, loss fills, table alignment, resize/key storms |
| Demo engine | `src/engine.rs` | deterministic ticks, route change, multipath primary/alternate handling, loss bursts, replay parity, memory-only default vs explicit history |
| Network | `tests/net_linux.rs` | loopback ICMP, TTL behavior, permissions error path |
| Perf | `tests/perf_core.rs`, `src/ui/tests.rs` + `tests/render.rs` (ignored render tests) | 30-hop/7-day frame p95 at 1x and 2x text in dark and light themes, 12-hop smoke frame, 30/64-lane frame, 7-day aggregation (30/64 hops), column-aligned pan reuse at 1600 and 602 pixels, late-window aggregation, history append throughput/size, packed-ring capacity at 1 s/250 ms/100 ms (release-only, generous) |

`MTRG_NET_TESTS` gates only the network tests. Everything else must run in a
container with no external network.

The security corpus is the set of crafted-file tests in `tests/history.rs`:
header-field corruption, block-boundary mutation, oversized lengths, duplicate
or backwards timestamps, malformed ROUTE payloads, and the offset-mutation
loop. If that grows, keep reusable seeds in a checked-in `tests/corpus/`
directory with one file per validator boundary so failures stay reproducible.

## 8. Performance measurement

Budgets live in `PURPOSE.md` §8. Measure in release, on a quiet machine:

```sh
cargo test --release --test perf_core -- --nocapture
cargo test --release --lib perf_frame_p95_30hop_7day -- --ignored --nocapture
cargo test --release --lib perf_frame_p95_30hop_7day_scale2 -- --ignored --nocapture
cargo test --release --test render perf_frame_p95_release -- --ignored --nocapture
/usr/bin/time -v ./target/release/mtrg --demo --headless --duration-secs 60 --no-save
```

The lib test is the P-4 measurement: 1280×820, 30 hops, 7-day span, no
selected hop, and a forced view refresh every frame. The integration render
test measures both themes at 12 hops and 30/64 lanes; it is kept for
comparison and for its light-theme text-blend path.
`tests/perf_core.rs` covers history append throughput and bytes per tick for
30 and 64 hops, packed timeline capacity at 1 s / 250 ms / 100 ms, 7-day
aggregation at 1600 columns, column-aligned pan reuse (1600 and the reference
602-pixel width), and ingest/eviction cost. The 7-day capacity
checks assert 604,800 ticks at 1 s, 76 B/tick at 30 hops, 144 B/tick at 64
hops, and that a full 7d/1s set stays within the 96 MiB ring budget.

The reference 7-day RSS figures are measured, not budgets: 48,328 KB at
30 hops and 89,640 KB at 64 hops for the isolated packed timeline, with UI/
process overhead adding roughly 10 MB (about 50–60 MB and 95–105 MB per host).
A full 7d/1s replay peaks at 133,148 KB / 173,020 KB because the decoder holds
144-byte `Tick` values while packing; measure and report it separately as a
replay peak. Eight 30-hop tabs use about 368 MB of tick data (roughly
380–450 MB process); eight 64-hop tabs about 697 MB (roughly 700–780 MB).
Re-measure with `/usr/bin/time -v` on a release build and record live and
replay numbers separately. Do not claim 7 days at 100 ms: the 96 MiB cap
retains about 1.5 days at 30 hops and 19.4 h at 64 hops at that cadence.

For GUI CPU, run Xvfb and sample the process:

```sh
DISPLAY=:99 ./target/release/mtrg --demo --duration-secs 60 --no-save &
pid=$!
sleep 5
top -b -n 2 -d 5 -p "$pid" | tail -5
wait "$pid"
```

For idle engine wakeups, use an unreachable TEST-NET target so all 30 hops stay
active, and compare voluntary context switches:

```sh
/usr/bin/time -v ./target/release/mtrg --headless 192.0.2.1 \
    --duration-secs 20 --no-save --no-rdns --interval-ms 1000 --max-hops 30
```

The engine waits on condition variables, so a 20 s run should stay near the
per-tick worker/collector wakes (about 2,000 voluntary switches at 1 s, down
from the old 50 ms polling's ~6,000). The unresolved-target 200 ms poll is the
only remaining engine poll.

Record the numbers in the PR/commit message when a change touches the engine,
renderer, or storage. A regression beyond a budget needs either a fix or an
explicit `PURPOSE.md` update.

## 9. Cleanup

Tests and smoke runs must remove their temporary artifacts. The standard
locations are `/tmp/mtrg-*`; kill any Xvfb/Wine process you started and remove
the prefix, screenshots, and generated history files when finished.
