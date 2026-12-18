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

Use the single verification wrapper:

```sh
./scripts/verify.sh --fast   # inner loop: fmt, Linux clippy, lib tests, unsafe audit
./scripts/verify.sh          # default: + Windows clippy, all-features tests, cargo tree, shellcheck
./scripts/verify.sh --ci     # CI parity: + release build, ELF DT_NEEDED, release tests, package list, actionlint
```

Expected: zero warnings, all tests pass, `cargo tree --locked` prints only
`mtrg`, and no internal docs leak into `cargo package --list`.

## 3. Network-dependent tests (opt-in)

The default suite is hermetic: it uses the demo transport, synthetic ticks,
and temporary files. Real ICMP/ICMPv6 tests are opt-in:

```sh
MTRG_NET_TESTS=1 cargo test -- --nocapture net_
```

They probe IPv4 loopback (`127.0.0.1`), IPv6 loopback (`::1`, skipped if IPv6
is unavailable), and TTL=1 toward `1.1.1.1` (reports skip rather than failing
if local network policy drops TTL expiry). Do not add a test that depends on a
public host responding.

## 4. Headless smoke tests

```sh
./target/release/mtrg --demo --headless --duration-secs 3
./target/release/mtrg --headless 127.0.0.1 --duration-secs 3
```

Headless runs leave no settings or probe data files on disk. Headless status
lines appear at most once per second (or once per interval when slower), so a
short run does not flood the terminal. A deadline run whose target never
resolved exits 1 with `resolution_error=...`; a SIGINT/SIGTERM interrupt still
exits 0. `--exit-after-ms` is a GUI option and is ignored by headless mode.

No-target usage check (exits 2, no window, no file):

```sh
./target/release/mtrg --headless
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
grep -E '^(theme|ip_version|lang|font_px|zoom_pct|window_w|window_h|timeframe_ms|tab|tab_selected|tab_interval|tab_packet_size|tab_dscp|tab_mtr)=' \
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

Multi-tab shutdown smoke: start `--demo --timeout-ms 10000
--interval-ms 10000`, add seven tabs to a blackholed target (for example
`240.0.0.1`), wait for probes to block, then close the window. The reference
run stopped all eight tabs in **2.07 s** total; the P-10 budget is under 3 s.
Do not serialize per-tab stops into N × 2 s.

To inspect the actual window composition (rather than the canvas PPM):

```sh
import -display :99 -window root /tmp/mtrg-x11.png
```

## 6. Windows packaging and Wine smoke test

The build script produces the native binary and the portable Windows
executable, verifying its PE subsystem and import table:

```sh
scripts/build.sh
# native:   target/release/mtrg
# Windows:  target/x86_64-pc-windows-gnu/release/mtrg.exe
```

The default build starts in English with the dark theme; `--lang`/`--theme`
(or Settings) switch language and theme at runtime. `scripts/build.sh
--windows-only` skips the native build. CI uses `--windows-only` and uploads
the executable as `mtrg-windows-x86_64`. The executable is a single file with
no installer or third-party runtime DLLs.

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
    --demo --headless --duration-secs 3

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
timeouts; that does not fail the UI smoke test. Live Windows ICMP tracing and
desktop interaction are verified directly on native Windows.

## 7. Test suites and what they cover

| Suite | Location | Covers |
|---|---|---|
| Timeline | `src/timeline/*`, `tests/timeline.rs` | packed-ring eviction, active mask, 7-day aggregation, capacity at 1 s/250 ms/100 ms (≥ 24 h at 64 hops/100 ms), bucket math, focus window stats |
| Stats | `src/stats.rs` | loss, min/max/avg/stddev/jitter, O(1) recent-loss ring, empty/one-sample series |
| ICMP parsing | `src/probe/{linux_wire,windows_status}.rs` | echo/reply/time-exceeded/unreachable (IPv4 & IPv6), truncated/wrong id/seq/token, status mapping, fuzz loop |
| Resolve / ASN | `src/resolve/*` | dual-stack resolution, `AsyncIpCache`, IPv4/IPv6 Team Cymru TXT parsing & non-global filtering |
| CLI | `src/cli/*` | every flag (`--stdio-ui`, `--headless`, etc.), conflicts, bounds, ASCII/IPv4/IPv6 target validation |
| CLI & stdio-ui E2E | `tests/cli_e2e.rs` | binary exit codes/text, headless demo, closed stdout pipe, `--stdio-ui` RLE/title/close wire protocol contract |
| State | `src/state/*`, `src/ui/tests/state_persistence.rs` | `ui-state.conf` round-trip, window/settings/tab restore, per-tab selection/interval/size/DSCP/MTR, tab order, caps, atomic replace, no measured data written |
| Time | `src/timefmt.rs`, `tests/platform_sys.rs` | leap years, UTC/local, backward clock, formatting |
| Platform common & stdio | `src/platform/{common,stdio_ui}.rs` | title sanitization, dirty-rect bounds, RLE codec, bounded stdin parser, X11/Win32 key & time decoders |
| UI & Render | `src/ui/tests/*`, `src/ui/{graph,table}/tests.rs`, `tests/render.rs` | 1280×820 (1×/2×), 900×640 (1× min), 1280×900 (2× min), launcher, caret & numeric pill editing, tabs (drag/middle-click/W/parallel stop), settings/help overlays, collapsible zoom/focus pane, IPv6 + FOCUS badge, right-click copy popup, split & full MTR tables + scrollbar, hover snap & redraw skip, `CursorShape`, `MouseLeave`, event storms |
| Engine | `src/engine/tests.rs`, `tests/engine.rs` | deterministic demo ticks, route discovery, ECMP hysteresis, loss bursts, memory-only operation |
| Network | `tests/net_linux.rs` | IPv4 & IPv6 loopback ICMP, TTL=1 behavior, permissions error path (`MTRG_NET_TESTS=1`) |
| Perf | `tests/perf_core.rs`, `src/ui/tests/perf.rs`, `tests/render.rs` | 30-hop/7d frame p95 (1×/2×), 12-hop dark/light, 30/64 active all-hops lanes, 7d aggregation (30/64 hops), pan reuse (1600/602 px), packed-ring capacity (release-only) |

`MTRG_NET_TESTS` gates only the network tests. Everything else must run in a
container with no external network.

## 8. Performance measurement

Budgets live in `PURPOSE.md` §8. Measure in release, on a quiet machine:

```sh
cargo test --release --test perf_core -- --nocapture
cargo test --release --lib perf_frame_p95_30hop_7day -- --ignored --nocapture
cargo test --release --lib perf_frame_p95_30hop_7day_scale2 -- --ignored --nocapture
cargo test --release --test render perf_frame_p95_release -- --ignored --nocapture
/usr/bin/time -v ./target/release/mtrg --demo --headless --duration-secs 60
```

The lib test is the P-4 measurement: 1280×820, 30 hops, 7-day span, no
selected hop, and a forced view refresh every frame. The integration render
test measures both themes at 12 hops and 30/64 lanes; it is kept for
comparison and for its light-theme text-blend path.
`tests/perf_core.rs` covers packed timeline capacity at 1 s / 250 ms / 100 ms,
7-day aggregation at 1600 columns, column-aligned pan reuse (1600 and the
reference 602-pixel width), and ingest/eviction cost. The capacity checks
assert 604,800 ticks at 1 s, 76 B/tick at 30 hops, 144 B/tick at 64 hops,
that a full 7d/1s set stays within the 128 MiB ring budget, and that worst-case
64 hops at 100 ms still retains at least 24 hours (864,000 ticks).

The reference 7-day RSS figures are measured, not budgets: 48,328 KB at
30 hops and 89,640 KB at 64 hops for the isolated packed timeline, with UI/
process overhead adding roughly 10 MB (about 50–60 MB and 95–105 MB per host).
Eight 30-hop tabs use about 368 MB of tick data (roughly 380–450 MB process);
eight 64-hop tabs about 697 MB (roughly 700–780 MB). Re-measure with
`/usr/bin/time -v` on a release build. Do not claim 7 days at 100 ms: the
128 MiB cap retains about 49.1 h at 30 hops and 25.9 h at 64 hops at that
cadence.

For GUI CPU, run Xvfb and sample the process:

```sh
DISPLAY=:99 ./target/release/mtrg --demo --duration-secs 60 &
pid=$!
sleep 5
top -b -n 2 -d 5 -p "$pid" | tail -5
wait "$pid"
```

For idle engine wakeups, use an unreachable TEST-NET target so all 30 hops stay
active, and compare voluntary context switches:

```sh
/usr/bin/time -v ./target/release/mtrg --headless 192.0.2.1 \
    --duration-secs 20 --no-rdns --interval-ms 1000 --max-hops 30
```

The engine and DNS resolver use condition-variable notifications, so a 20 s run
stays near the per-tick worker/collector wakes (about 2,000 voluntary switches
at 1 s, down from the old 50 ms polling's ~6,000).

Record the numbers in the PR/commit message when a change touches the engine,
renderer, or storage. A regression beyond a budget needs either a fix or an
explicit `PURPOSE.md` update.

## 9. Cleanup

Tests and smoke runs must remove their temporary artifacts. The standard
locations are `/tmp/mtrg-*`; kill any Xvfb/Wine process you started and remove
the prefix and screenshots when finished.
