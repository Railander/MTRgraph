# MTRgraph — Architecture

Implementation map for `PURPOSE.md`. This document is descriptive, not
aspirational: if the code and this document disagree, one of them is a bug.
Security model: `docs/SECURITY.md`. Test commands and smoke runs: `docs/TESTING.md`.

## 1. Shape of the program

One process, one UI thread, and up to eight independent monitors (one per GUI
tab). The UI owns the tab strip, host-entry field, and active tab; each tab
owns an `Arc<dyn MonitorSource>` (`Monitor`, `DeferredSource`, or demo source):

```
                    ┌──────────────────────────────────────────────┐
  user / OS ───────▶│ UI thread                                    │
                    │ tab strip · host field · active tab          │
                    │ snapshot + view + canvas                     │
                    └───────┬───────────────────────────┬──────────┘
                            │ Arc<dyn MonitorSource>    │ HostFactory
             ┌──────────────┴──────────────┐            │ (new tabs)
             ▼                             ▼            ▼
      ┌──────────────┐   ...   ┌──────────────┐   ┌──────────────┐
      │ Monitor tab 1│         │ Monitor tab N│   │ empty        │
      │              │         │              │   │ launcher     │
      └──────────────┘         └──────────────┘   └──────────────┘
```

Each monitor has one scheduler, `max_hops` hop workers, one collector, one
forward-DNS thread (for hostnames), and one bounded PTR + one bounded ASN
worker:

```
                    ┌──────────────────────────────┐
                    │ Monitor (shared state)       │
                    │ stats, route, packed ring    │
                    └──▲───────────▲───────────────┘
        results        │           │
                    ┌──┴───┐   ┌───┴────┐
                    │hop 1 │…  │hop N   │
                    │probe │   │probe   │
                    └──▲───┘   └───▲────┘
                       │ tick plan │
                    ┌──┴───────────┴───┐        ┌────────────┐
                    │ scheduler        │        │ collector  │
                    │ (cadence, route) │───────▶│ assemble   │
                    └──────────────────┘        └────────────┘
```

- **Scheduler** owns cadence (monotonic clock, no drift accumulation). It
  publishes a tick plan (tick id, target address, active hop mask, timeout,
  payload size, DSCP) and sleeps on a condvar until the next deadline, stop, or
  DNS wakeup.
- **Hop workers** each own one OS ICMP/ICMPv6 endpoint and block on the plan
  condvar until the next tick. A worker probes only if its TTL bit is set.
  Probes run concurrently across hops so one timeout never delays another.
- **Collector** assembles exactly one `Tick` per tick id, fills missing active
  hops as timeouts, updates per-hop statistics and ECMP/route state, and pushes
  into the bounded in-memory packed ring.
- **UI thread** polls tab generations on an adaptive timer (`~16 ms` during
  active animations/fades, `~50 ms` while live, `~250 ms` idle). It clones a
  small `Snapshot` and computes `ViewData` only when the active tab's data or
  visible window changed. Rendering is pure software into a reusable `Canvas`;
  platform backends only blit dirty regions and translate OS events.
- **Deferred GUI start**: tabs created from the GUI wrap startup in
  `DeferredSource` (`OnceLock`-backed) so endpoint creation happens on a named
  background thread while the tab appears immediately as `Resolving…`. Headless
  and demo startup stay eager for deterministic exit codes and screenshots.

No engine path waits on the UI, DNS, or disk. No UI path waits on a probe.

## 2. Module map

```
src/main.rs                    CLI dispatch, parent-console attach, headless/stdio/GUI entry; #![deny(unsafe_code)]
src/lib.rs                     crate wiring; #![deny(unsafe_code)]
src/config.rs                  constants, limits, validators, MonitorConfig, 128 MiB ring budget
src/model.rs                   Tick, Route, Snapshot, HopSnapshot, ViewData, MonitorSource, RunState
src/stats.rs                   per-hop accumulators, loss/stddev/jitter, O(1) recent-loss ring, y-scale
src/timefmt.rs                 civil date math, UTC/local formatting
src/util.rs                    poison-recovering Mutex/RwLock helpers, wall clock, RTT tenths, target chars
src/deferred.rs                background monitor startup (OnceLock) for GUI tabs
src/i18n.rs                    bilingual EN / PT-BR string table and dynamic formatters

src/cli/
  mod.rs                       manual strict CLI parser, usage text, exit actions
  target.rs                    ASCII hostname, IPv4, and IPv6 target validation
  tests.rs                     CLI unit tests

src/state/
  mod.rs                       ui-state.conf atomic save/load, bounds, tab restoration
  codec.rs                     key=value serialization/deserialization (64 KiB cap, version 1)
  tests.rs                     persistence unit tests

src/timeline/
  mod.rs                       packed flat ring (16 + 2 * max_hops B/tick, 128 MiB cap) + focus stats
  aggregate.rs                 binary-searched single-pass & column-reusing view aggregation
  tests.rs                     timeline unit tests

src/resolve/
  mod.rs                       dual-stack target DNS thread (with zero-packet route check & engine wakeup)
  cache.rs                     AsyncIpCache (RwLock + bounded 64-entry queue + 1024-entry cache)
  cymru.rs                     Team Cymru IPv4 + IPv6 origin-ASN TXT lookup (public responders only)
  tests.rs                     resolver & Cymru unit tests

src/probe/
  mod.rs                       Probe trait, ProbeRequest, ProbeOutcome, ProbeStatus, open()
  linux.rs                     unprivileged SOCK_DGRAM ICMP/ICMPv6 ping sockets (unsafe, allowlisted)
  linux_wire.rs                pure-safe ICMPv4/ICMPv6 packet build, reply parse, RECVERR parse + tests
  windows.rs                   IcmpSendEcho + Icmp6SendEcho2 (unsafe, allowlisted)
  windows_status.rs            pure-safe Windows IP status mapping & reply validation + tests

src/engine/
  mod.rs                       Monitor handle, MonitorSource impl, shared state & condvars
  live.rs                      scheduler, hop workers, collector, runtime param updates
  path.rs                      route discovery & ECMP primary/alternate hysteresis
  demo.rs                      deterministic 12-hop synthetic engine (no sockets)
  tests.rs                     engine unit tests

src/ui/
  mod.rs                       UiApp state struct, public API, lifecycle, update/draw orchestration
  layout.rs                    scale-aware Layout metrics, hit rects, divider bounds
  tab_state.rs                 per-tab state, ViewCache, FocusStatsCache, column-snapped windows
  actions.rs                   tab add/close/reorder, parallel stop_all, state persistence, probe params
  input.rs                     keyboard shortcuts, caret editing, inline numeric pills, clipboard paste
  pointer.rs                   mouse/drag/brush/pan/wheel/scrollbar handlers, HoverTarget, CursorShape
  render.rs                    frame paint orchestration, animation alpha curves, TabBarLayout cache
  header.rs                    control bar buttons, packet-size/DSCP/interval pills, host entry box
  tabs.rs                      tab-strip geometry, hit testing, titlebar & window control rendering
  settings.rs                  settings popover geometry, IP protocol & language dropdowns
  launcher.rs                  centered empty-state host launcher
  overlays.rs                  help modal (localized keycaps), toast notifications, copy popup
  theme.rs                     DARK / LIGHT palettes, hop color wheel, Metrics, SWAR blend
  canvas.rs                    software framebuffer, pre-clamped clip_rect, exact SWAR blending, AA lines
  font.rs                      vector glyph LRU atlas (6 heights), ASCII fast paths, TextBuf
  font_outlines.rs             embedded Monaspace-derived outlines (ASCII 32..=126 + PT-BR accents)
  screenshot.rs                buffered P6 PPM writer (create_new, never overwrites)
  graph/{mod,axes,waveform,hover,tests}.rs  per-hop lanes, Y/X axes, waveforms, loss fills, crosshair/tooltip
  table/{mod,mini,full,tests}.rs            split mini-MTR & full-window MTR tables, ECMP rows, scrollbar
  tests/{mod,layout,state_persistence,tabs,input_clipboard,view_zoom,settings_overlays,perf}.rs

src/platform/
  mod.rs                       run_gui / run_stdio_ui dispatch, OS helper re-exports
  common.rs                    pure-safe shared window title, dirty_bounds, RLE/copy helpers, key decoders
  stdio_ui.rs                  --stdio-ui framebuffer RLE & ASCII stdin backend (no X11/Win32)
  x11.rs                       dlopen libX11.so.6 window, partial XPutImage blit, cursors, clipboard (unsafe, allowlisted)
  win32.rs                     Win32 window, StretchDIBits, cursors, clipboard, TrackMouseEvent (unsafe, allowlisted)
  sys.rs                       localtime_r/TZ, getrandom/BCryptGenRandom, signals, console attach, PTR (unsafe, allowlisted)
```

`unsafe` is allowed **only** in `src/probe/{linux,windows}.rs` and
`src/platform/{win32,x11,sys}.rs`; everything else compiles under
`#![deny(unsafe_code)]`, audited by `scripts/check-unsafe.sh`:

- **Linux ICMP**: `socket`/`setsockopt`/`getsockname`/`sendto`/`recvmsg`/`poll`
  and `OwnedFd::from_raw_fd`.
- **Windows ICMP**: `IcmpCreateFile`/`IcmpSendEcho`/`Icmp6CreateFile`/
  `Icmp6SendEcho2`/`IcmpCloseHandle` and single-owner `Send` impl.
- **Win32 / X11**: window lifecycle, event loops, GDI/XImage blits, cursors,
  clipboard (`CF_UNICODETEXT` / X11 `CLIPBOARD`), and fixed `dlopen("libX11.so.6")`.
- **`sys.rs`**: `localtime_r` / `SystemTimeToTzSpecificLocalTime`, `getrandom(2)`
  (with safe `/dev/urandom` fallback) / `BCryptGenRandom`, signal/console
  handlers, `AttachConsole`, and `getnameinfo`.

## 3. Data model & statistics

```rust
pub const MAX_HOPS: usize = 64;
pub const NO_REPLY: u16 = u16::MAX;

pub struct Tick {
    pub unix_ms: u64,                // wall clock, monotonically clamped
    pub active_mask: u64,            // bit i => hop i+1 was probed
    pub rtt_tenths: [u16; MAX_HOPS], // 0.1 ms units; NO_REPLY = timeout/unreachable
}
```

- Every `Snapshot`, `Route`, and `ViewData` belongs to one tab/monitor.
- `active_mask` distinguishes unprobed slots from timeouts (`NO_REPLY`).
- RTTs use tenths of a millisecond (`0..=65534` → `0.0..=6553.4 ms`,
  `NO_REPLY = 0xFFFF`), measured with a monotonic `Instant` around each probe.
- `unix_ms` is wall-clock for display; backward jumps clamp to `last + 1` with
  a rate-limited warning.
- Statistics: `sent` counts active probes, `recv` counts replies with RTT;
  `avg = sum / recv`, `stddev = sqrt(sum_sq/recv - avg²)` in `f64`, jitter is
  an EWMA (`α = 1/16`) of `|rtt - prev_rtt|`. `recent_loss_pct` uses a 64-bit
  rolling bitset (O(1) over the last `min(60, available)` active ticks).

## 4. Transport contracts

```rust
pub enum ProbeStatus { Reply, TimeExceeded, Unreachable, Timeout }

pub struct ProbeRequest {
    pub target: IpAddr,
    pub ttl: u8,
    pub timeout: Duration,
    pub payload_len: u16, // 16..=1472
    pub dscp: u8,         // 0..=63
}

pub struct ProbeOutcome {
    pub status: ProbeStatus,
    pub responder: Option<IpAddr>,
    pub rtt_tenths: Option<u16>,
}

pub trait Probe: Send {
    fn probe(&mut self, request: ProbeRequest) -> ProbeOutcome;
    fn name(&self) -> &'static str;
}
```

- **Linux (`src/probe/linux.rs`, `linux_wire.rs`)**: per-worker unprivileged
  `SOCK_DGRAM` `IPPROTO_ICMP` (IPv4) and `IPPROTO_ICMPV6` (IPv6) sockets with
  `IP_RECVERR` / `IPV6_RECVERR`, `IP_TTL` / `IPV6_UNICAST_HOPS`, and `IP_TOS` /
  `IPV6_TCLASS` (`dscp << 2`). Sockets are opened lazily per address family and
  cache the last-applied TTL/DSCP to avoid redundant `setsockopt` syscalls.
  Replies require matching kernel-assigned identifier, sequence, and per-probe
  random token; error-queue entries (`MSG_ERRQUEUE`) parse `sock_extended_err`
  + router `sockaddr_in`/`sockaddr_in6` and match the quoted sequence.
- **Windows (`src/probe/windows.rs`, `windows_status.rs`)**: per-worker
  `IcmpCreateFile` + `IcmpSendEcho` (IPv4) and `Icmp6CreateFile` +
  `Icmp6SendEcho2` (IPv6), with `IP_OPTION_INFORMATION { Ttl, Tos: dscp << 2 }`
  and owned 8-byte-aligned reply buffers. Validates `DataSize` and echoed token
  before accepting `IP_SUCCESS`; maps TTL expiry and unreachable status codes in
  pure-safe `windows_status.rs`.
- **Demo (`src/engine/demo.rs`)**: synthesizes deterministic 12-hop ticks with
  sinusoidal jitter, loss bursts, and a hop-7 route change with no sockets.

## 5. Scheduling, DNS, and route discovery

- `effective_timeout = clamp(min(config.timeout, interval * 0.9), 50 ms, config.timeout)`.
- Absolute monotonic deadline advances by `interval` (skipping missed intervals
  after suspend rather than bursting).
- Forward DNS (`src/resolve/mod.rs`) runs per hostname monitor with cooperative
  `ResolverStop`, local-route reachability probing in `Auto` mode (so IPv4-only
  hosts do not stall on unroutable AAAA), and a wakeup callback that notifies
  the engine scheduler immediately when resolution completes.
- Reverse DNS (PTR) and Team Cymru origin-ASN (`origin.asn.cymru.com` /
  `origin6.asn.cymru.com`) share a generic `AsyncIpCache` (`RwLock` + 64-item
  channel + 1024-entry cache) so lookups never block the collector or UI.
  Non-global IPv4/IPv6 addresses are never queried at Team Cymru. `--no-rdns`
  disables both.
- **Route discovery (`src/engine/path.rs`)**: probes `max_hops` until target
  replies at hop `N`, collapses to `N`, re-expands to `min(max_hops, N + 8)`
  after 10 consecutive target timeouts, and falls back to `max_hops` after 20
  expansion ticks.
- **ECMP hysteresis**: each TTL tracks one primary plus up to four fresh
  alternates; an alternate promotes only after being the sole responder for 3 s
  and ≥ 2 hits. Only durable primary changes emit `RouteEvent`s.

## 6. Timeline and view aggregation

- `Timeline` (`src/timeline/mod.rs`) stores three parallel flat rings
  (`times`, `masks`, flat `rtts` with stride `max_hops`) indexed by a single
  `(head, len, capacity)` ring cursor — `16 + 2 * max_hops` bytes per tick
  (`76 B` at 30 hops, `144 B` at 64), hard-capped at 128 MiB (`RING_BUDGET_BYTES`):
  - 1 s cadence: full 7 days (604,800 ticks) at both 30 hops (~43.8 MiB) and
    64 hops (~83.1 MiB).
  - 100 ms cadence: ~49.1 h at 30 hops, ~25.9 h (> 24 h) at 64 hops.
- `view(t0, t1, width)` (`src/timeline/aggregate.rs`) binary-searches `t0`,
  then aggregates `[t0, t1)` in one pass using incremental column boundaries
  (no per-tick division) and a dense-row fast path.
- `view_reusing(previous, t0, t1, width)` shifts overlapping buckets when the
  window moves by a whole number of columns and aggregates only the newly
  exposed left/right strip.
- `window_stats(t0, t1)` computes per-hop statistics strictly over a brushed
  `FOCUS` range, cached in `Tab::focus_stats_cache` while frozen.

## 7. Persisted UI state (`src/state/`)

Monitoring data is strictly memory-only. Only normal interactive GUI runs read
or write `ui-state.conf` (`%APPDATA%\MTRgraph\ui-state.conf` on Windows;
`$XDG_CONFIG_HOME/mtrg/ui-state.conf` or `~/.config/mtrg/ui-state.conf` on
Unix). `--demo`, `--screenshot`, `--stdio-ui`, and `--headless` skip it.

- Format: `mtrg-ui-state 1`, UTF-8 `key=value`, capped at 64 KiB and `MAX_TABS`
  (8). Stores theme, IP protocol, language, font size, UI zoom, split ratios,
  timeframe, window size, and per-tab target (revalidated via
  `cli::validate_target`), selected hop, interval, packet size, DSCP, and MTR
  toggle. Never stores measurements.
- Writes use a process-unique `create_new` temp file + atomic rename, debounced
  for 600 ms and flushed on `UiApp::stop_all` / `Drop`.

## 8. UI architecture

### Software renderer & vector font (`canvas.rs`, `font.rs`, `font_outlines.rs`)

- `Canvas` holds `Vec<u32>` (`0x00RRGGBB`) with a pre-clamped `clip_rect`, exact
  SWAR `/ 255` alpha blending, 1-quadrant mirrored rounded rectangles, inline
  `sqrt` coverage mapping, and zero per-frame heap allocations.
- `font.rs` embeds Monaspace-derived outlines (printable ASCII + PT-BR accents;
  provenance in `assets/fonts/`), caches up to 6 pixel heights in a thread-local
  LRU atlas with per-glyph `y_bounds` trimming and ASCII fast paths, and formats
  all numbers via stack-allocated `TextBuf`.

### Layout, interaction & UX polish

- **Chrome**: top tab strip (40 px × scale) with drag-to-reorder tabs, per-tab
  close, middle-click close, settings button, and custom window controls;
  control header below with Pause, 6 timeframe presets (`1m`..`7d`), Reset,
  Help, inline packet-size & DSCP pills, interval steppers, `MTR` toggle, and
  host input box.
- **Body**: split between main graph (left) and stats table + on-demand `ZOOM`
  focus pane (right), separated by offset-preserving draggable dividers (the
  graph crosshair owns its plot rect near dividers). `MTR` toggles a full-body
  classic table with separate `#`, `IP`, `PTR`, `ASN` columns and grouped ECMP
  rows.
- **Editing & focus**: full host-input caret editing (`Left`/`Right`/`Home`/
  `End`, click-to-place, mid-string insert, `Backspace`, forward `Delete`,
  `Ctrl+A/C/X/V`); unified inline numeric pills (`size`, `dscp`, `font`) with
  select-all on focus, non-wiping re-click, `Esc` cancel without commit, and
  commit on `Enter`/blur.
- **Timeline interaction**: timestamp-anchored `ZoomBrush` (stable across
  side-by-side → stacked layout transition), right-drag pan reusing cached
  columns, right-click on either graph acting as that graph's Reset button
  (main graph restores `last_preset` + live follow and clears the dragged focus
  region on non-dragged right-click; zoomed graph restores the dragged focus
  region `zoom_anchor_range` without collapsing it), wheel zoom (live pinned to
  right edge; scrollback anchored to cursor;
  multi-day `MM-DD HH:MM` X-axis labels), interactive table scrollbar,
  single-hop nearest-sample hover snap, right-click IP/PTR/ASN copy with
  anchored 1 s hold + 1 s fade popup, and `HoverTarget` diffing + `Cell`-cached
  `TabBarLayout` to eliminate redundant redraws.

### Frozen shared interfaces

```rust
// src/model.rs
pub trait MonitorSource: Send + Sync {
    fn snapshot(&self) -> Snapshot;
    fn view(&self, t0_ms: u64, t1_ms: u64, width: u32) -> ViewData;
    fn view_reusing(&self, previous: &ViewData, t0_ms: u64, t1_ms: u64, width: u32) -> ViewData;
    fn generation(&self) -> u64;
    fn set_paused(&self, paused: bool);
    fn set_interval(&self, interval_ms: u64) -> Result<(), String>;
    fn set_packet_size(&self, packet_size: u16) -> Result<(), String>;
    fn set_dscp(&self, dscp: u8) -> Result<(), String>;
    fn set_ip_version(&self, ip_version: IpVersion);
    fn window_stats(&self, t0_ms: u64, t1_ms: u64) -> Option<Vec<WindowHopStats>>;
    fn stop(&self);
}

// src/ui/mod.rs
pub const MAX_TABS: usize = 8;
pub type HostFactory =
    Arc<dyn Fn(&str) -> Result<Arc<dyn MonitorSource>, String> + Send + Sync>;

pub enum CursorShape { Default, Pointer, Text, ResizeEw, ResizeNs, ResizeAll, Crosshair, Grabbing }
pub enum MouseButton { Left, Right, Middle }
pub enum Key {
    Escape, Space, Left, Right, Up, Down, Home, End, F1,
    Char(char), Plus, Minus, Enter, Tab, Backspace, Delete, Copy, Cut, SelectAll,
}
pub enum UiEvent {
    Resize { width: u32, height: u32 }, MouseMove { x: i32, y: i32 }, MouseLeave,
    MouseDown { x: i32, y: i32, button: MouseButton },
    MouseUp { x: i32, y: i32, button: MouseButton },
    Wheel { x: i32, y: i32, delta: i32 }, Key { key: Key }, Close, Focus(bool),
}
pub enum WindowCommand { Minimize, ToggleMaximize, ResetSize(u32, u32), Close }
```

Key `UiApp` methods used by platform backends: `handle`, `update`, `draw`,
`after_draw`, `needs_redraw`, `has_active_animation`, `cursor_shape`,
`is_draggable_caption`, `minimum_window_size`, `window_size`, `target_name`,
`take_title_update`, `take_clipboard_text`, `take_window_command`,
`accepts_paste`, `paste`, `screenshot_result`, `wants_quit`, `stop_all`.

## 9. Platform backends

- **Shared (`src/platform/common.rs`)**: pure-safe window title formatting/
  sanitization, dirty-rect scanning (`dirty_bounds`) & partial pixel copy,
  adaptive poll interval (`16 ms` animating / `50 ms` live / `250 ms` idle),
  X11 & Win32 key/time decoders.
- **Windows (`src/platform/win32.rs`)**: GUI subsystem (`#![windows_subsystem = "windows"]`),
  `SetProcessDPIAware`, unwind-safe `WindowGuard`, borderless custom chrome with
  auto-hide taskbar inset in `WM_NCCALCSIZE`, dynamic `WM_SETCURSOR`,
  `TrackMouseEvent(TME_LEAVE)`/`WM_MOUSELEAVE`, `WM_MBUTTONDOWN/UP`, per-button
  capture mask, `StretchDIBits` top-down 32-bpp blit, 3× clipboard retry,
  adaptive timer, system DLLs only.
- **Linux X11 (`src/platform/x11.rs`)**: runtime `dlopen("libX11.so.6")` (zero
  `DT_NEEDED` on `libX11`), `WM_CLASS` (`mtrg` / `MTRgraph`), UTF-8
  `_NET_WM_NAME`, EWMH minimize/maximize, dynamic X11 cursor cache, `MAP_NOTIFY`
  deferred focus, `LEAVE_NOTIFY` → `MouseLeave`, grab-noise filtering,
  `MotionNotify`/`ConfigureNotify` coalescing, partial dirty-rect `XPutImage`
  blit, `CLIPBOARD` + `SELECTION_CLEAR`, `XSetErrorHandler`, skip `poll()` when
  `XPending > 0`, adaptive poll timeout.
- **Stdio UI (`src/platform/stdio_ui.rs`)**: embeds the software UI over stdin/
  stdout without X11 or Win32 (for remote/web hosts):
  - **Stdin** (bounded 256 B ASCII lines): `R <w> <h>`, `M <x> <y>`,
    `D <x> <y> <btn>`, `U <x> <y> <btn>`, `W <x> <y> <delta>`, `K <name>`
    (`Esc`, `Space`, `Left`, `Right`, `Up`, `Down`, `Home`, `End`, `F1`, `Plus`,
    `Minus`, `Enter`, `Tab`, `Backspace`, `Delete`, `Copy`, `Cut`, `SelectAll`,
    `C:<char>`), `F <0|1>`, `Q`. Coalesces `M`/`R` bursts.
  - **Stdout** (`[u8 kind][u32 le payload_len][payload]`):
    - `1` (Pixels): `[u16 le w, h, rx, ry, rw, rh]` + RGB RLE stream (`b < 128`
      repeats next RGB pixel `b + 1` times; `b >= 128` emits `(b & 0x7f) + 1`
      literal RGB pixels).
    - `2` (Title): UTF-8 active target name.
    - `3` (Clipboard): UTF-8 text copied to clipboard.
    - `4` (Close): empty payload; emitted at most once on exit.
- **OS helpers (`src/platform/sys.rs`)**: `local_civil` (`localtime_r` /
  `SystemTimeToTzSpecificLocalTime`), `random_u64` (`getrandom(2)` w/
  `/dev/urandom` fallback; `BCryptGenRandom` on Windows), `install_stop_flag`,
  `attach_parent_console`, `config_dir`, and `reverse_dns` (`getnameinfo`).

## 10. CLI

```
mtrg [OPTIONS] [HOST]

--interval-ms <100..10000>     default 1000
--timeout-ms <50..10000>       default min(1000, interval)
--max-hops <1..64>             default 30
--packet-size <16..1472>       default 16
--dscp <0..63>                 default 0
--ip-version <auto|ipv4|ipv6>  default auto
--retain-hours <1..168>        default 168
--no-rdns                      disable reverse-DNS and ASN lookups
--headless                     no GUI; requires HOST or --demo; status lines on stdout
--stdio-ui                     stream software UI framebuffer/events on stdio
--duration-secs <N>            clean exit after N seconds
--demo                         synthetic 12-hop session
--theme <dark|light>           UI theme override
--lang <en|ptbr>               UI language override
--ui-scale <1|2>               integer UI scale override
--screenshot <PATH>            write one new P6 PPM frame and exit (no overwrite)
--exit-after-ms <N>            GUI auto-exit deadline (default 1500 with --screenshot)
-h, --help · -V, --version
```

- Conflicts: `--screenshot` conflicts with `--headless` and `--stdio-ui`;
  `--stdio-ui` conflicts with `--headless`.
- Target validation (`src/cli/target.rs`): ASCII ≤ 253 bytes, accepts IPv4,
  IPv6 literals (with `:`, rejecting zone IDs `%`), and hostnames (`A-Z`,
  `a-z`, `0-9`, `.`, `-`, `_`, no leading `-`, no URLs/whitespace/controls).
- Exit codes: `0` clean, `1` runtime error, `2` usage/validation error.

## 11. Error handling & shutdown

- `main` returns `ExitCode`; errors print `error: <context>: <cause>`.
- Worker panics are caught with `catch_unwind` and surfaced as degraded state;
  lock poisoning is recovered everywhere via `util::{lock,read,write}_or_recover`.
- Shutdown uses one condvar protocol (no polling loops) and strict lock order
  (`plan -> latest_plan`); `UiApp::stop_all` joins closed-tab stop threads and
  stops all open tabs concurrently under one ~2 s worker budget. `UiApp::drop`
  guards error-return paths.

## 12. Performance reference (release, x86-64 Linux)

Measured with `cargo test --release --test perf_core -- --nocapture`,
`cargo test --release --lib perf_frame -- --ignored --nocapture`, and
`cargo test --release --test render perf_frame -- --ignored --nocapture`:

- **Timeline ingest/eviction**: 704,800 ticks in ~31 ms.
- **7-day 1600-column aggregation (P-5 / P-5b)**:
  - 30 hops (46.0 MB ring): slowest **~17 ms** (budget < 100 ms).
  - 64 hops (87.1 MB ring): slowest **~36 ms** (budget < 250 ms).
  - 3-column 7d pan reuse: ~75 µs/view at 1600 px (~249× faster than full scan),
    ~107 µs/view at 602 px (~110× faster).
- **Software frame render at 1280×820 (P-4 budget p95 < 8 ms)**:
  - 30 hops, 7d span, 1× (forced view refresh): p50 **~0.61 ms**, p95 **~0.98 ms**, max **~1.12 ms**.
  - 30 hops, 7d span, 2×: p50 **~0.33 ms**, p95 **~0.56 ms**.
  - 30 / 64 active all-hops lanes: p95 **~0.88 ms** (30 lanes), **~1.14 ms** (64 lanes).
  - 12 hops dark / light: p95 **~0.48 ms** (dark), **~0.53 ms** (light).
- **Release profile**: `opt-level = 3`, `lto = true`, `codegen-units = 1`,
  `strip = "symbols"`, `overflow-checks = true`, `panic = "unwind"`.
