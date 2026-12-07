# MTRgraph — Architecture

This is the implementation map for the requirements in `PURPOSE.md`. It is
descriptive, not aspirational: if the code and this document disagree, one of
them is a bug. File-format details live in `docs/FORMAT.md`; security analysis
lives in `docs/SECURITY.md`; test commands live in `docs/TESTING.md`.

## 1. Shape of the program

One process, one UI thread, and up to eight independent monitors (one per GUI
tab). The UI owns the tab strip, the host-entry field, and the active tab; each
tab owns a `MonitorSource` (a live `Monitor` or a replay session):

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
                                                        (no tab open)
```

Each monitor is an independent instance of the original one-target shape:

```
                    ┌──────────────────────────────┐
                    │ Monitor (shared state)       │
                    │ stats, route, packed ring    │
                    └──▲───────────▲───────────┬───┘
        results        │           │           │ bounded queue
                    ┌──┴───┐   ┌───┴────┐  ┌───▼──────────┐
                    │hop 1 │…  │hop N   │  │history writer│──▶ .mtrg
                    │probe │   │probe   │  │ (opt-in)     │
                    └──▲───┘   └───▲────┘  └──────────────┘
                       │ tick plan │
                    ┌──┴───────────┴───┐        ┌────────────┐
                    │ scheduler        │        │ collector  │
                    │ (cadence, route) │───────▶│ assemble   │
                    └──────────────────┘        └────────────┘
```

- **Scheduler** owns cadence for one target. It increments a tick id, publishes
  the active hop mask and target address, then waits on a condition variable
  until the next deadline (monotonic clock, no drift accumulation).
- **Hop workers** each own one transport endpoint and sleep until the next
  tick. A worker probes only if its TTL bit is set in the tick's active mask.
  Probes for different hops run concurrently, so one slow hop cannot delay the
  tick.
- **Collector** assembles exactly one `Tick` per tick id. It waits for all
  active hop results or the deadline, fills missing results as timeouts,
  updates statistics/route, appends to the packed ring, and—only when
  recording is enabled—hands the tick to the history writer. It never blocks
  on disk.
- **History writer** exists only after an explicit `--history`. It owns the
  file, drains a bounded queue, flushes each tick, fsyncs every 30 s, and
  finalizes on stop. If the queue is full or the file cap is reached,
  recording stops with an error while monitoring continues.
- **UI thread** owns the tabs and checks every tab's generation at 20–30 Hz. It
  clones a small `Snapshot` and computes a `ViewData` (per-pixel aggregates)
  only when that tab's visible range or data changed. Drawing is pure software
  into a reusable `Canvas`; platform code only blits the canvas and translates
  OS events. Switching tabs keeps each tab's snapshot, view window, span,
  follow state, and scroll offsets; it does not restart or re-read the other
  monitors. A tab opened from the GUI gets a `DeferredSource` so endpoint and
  worker creation happens on a named background thread while the window shows
  a resolving tab; headless, replay, and demo startup stay eager so failures
  and screenshots are deterministic. Closing a tab while that thread is still
  starting joins it and re-checks the published source, so a monitor published
  after the stop flag cannot escape shutdown.

No engine path waits on the UI, DNS, or disk. No UI path waits on a probe.

## 2. Module map

```
src/main.rs            argument parsing → optional initial tab, host factory,
                       headless loop or GUI loop, exit codes; #![deny(unsafe_code)]
src/lib.rs             module wiring; #![deny(unsafe_code)]
src/config.rs          constants, limits, MonitorConfig, 96 MiB ring budget
src/model.rs           Tick, Route, Snapshot, HopSnapshot, ViewData, RunState
src/cli.rs             manual, strict argument parser; usage text; host validation
src/probe/mod.rs       Probe trait, ProbeOutcome, ProbeStatus, open()
src/probe/linux.rs     unprivileged ICMP/ICMPv6 ping sockets (unsafe, allowlisted)
src/probe/windows.rs   IcmpSendEcho + Icmp6SendEcho2 (unsafe, allowlisted)
src/probe/demo.rs      synthetic per-hop probe for tests (not used by engine demo)
src/engine.rs          Monitor (one per tab), scheduler, workers, collector,
                       demo engine, replay, optional history setup
src/stats.rs           per-hop accumulators, loss/stddev/jitter, scale helper
src/timeline.rs        packed bounded ring + per-pixel aggregation + focus window stats
src/history.rs         .mtrg v3 writer/reader (v1/v2 backward-compatible)
src/resolve.rs         dual-stack target DNS thread, PTR + ASN caches and bounded workers
src/whois.rs           zero-dep bounded TCP:43 WHOIS lookup client (1 referral max)
src/state.rs           persisted UI settings and live tab targets (no measurements)
src/timefmt.rs         civil date math, UTC/local formatting
src/util.rs            poison-recovering locks, wall clock, RTT conversion, CRC-32
src/deferred.rs        background monitor startup for freshly opened GUI tabs
src/i18n.rs            one bilingual English/Portuguese string table + formatters
src/ui/mod.rs          UiApp: tabs, empty launcher, host input, state machine,
                       events, view window, layout
src/ui/tests.rs        UI unit tests
src/ui/tabs.rs         tab-strip geometry, hit testing, tab/add/input/launcher drawing
src/ui/canvas.rs       software framebuffer, clipping, primitives
src/ui/font.rs         embedded vector glyphs, hinted rasterizer, text drawing
src/ui/font_outlines.rs ASCII 32..=126 and Brazilian Portuguese accent outlines
src/ui/theme.rs        dark/light palettes and metrics
src/ui/graph.rs        axes, lanes, aggregation rendering, loss fills, markers
src/ui/table.rs        statistics table (split + MTR view), chrome, toast
src/ui/screenshot.rs   PPM writer (create-new; refuses to overwrite)
src/platform/mod.rs    run_gui dispatch, local time, randomness, Ctrl-C
src/platform/win32.rs  window, GDI blit, input (unsafe, allowlisted)
src/platform/x11.rs    Xlib window, XImage blit, input (unsafe, allowlisted)
src/platform/sys.rs    time/random/signal helpers (unsafe, allowlisted)
```

`unsafe` is allowed only in the files marked above. Everything else compiles
under `#![deny(unsafe_code)]`. Those modules use `unsafe` only for OS calls
that have no safe standard-library equivalent; safe wrappers are preferred
wherever one exists (for example, Linux randomness reads `/dev/urandom`
through safe `std::fs`/`std::io`). The remaining categories are:

- Linux ICMP: `socket`/`setsockopt`/`sendto`/`recvmsg`/`poll` and
  `OwnedFd::from_raw_fd`, which `std` does not expose for ping sockets.
- Windows ICMP: `IcmpCreateFile`/`IcmpSendEcho`/`Icmp6CreateFile`/
  `Icmp6SendEcho2`/`IcmpCloseHandle` and the single-owner `Send` declaration
  for the raw handles.
- Win32/X11: window creation, message/event dispatch, GDI/XImage blits, input,
  clipboard writes (`CF_UNICODETEXT` / X11 `CLIPBOARD`), and dynamic `libX11`
  loading.
- `sys.rs`: local-time conversion, signal/console handling, parent-console
  attachment, `BCryptGenRandom` on Windows, and `getnameinfo`.

No `unsafe` exists in the engine, timeline, history format, model, settings,
i18n, or UI drawing code.

## 3. Data model

```rust
pub const MAX_HOPS: usize = 64;
pub const NO_REPLY: u16 = u16::MAX;

pub struct Tick {
    pub unix_ms: u64,          // wall clock, monotonically clamped
    pub active_mask: u64,      // bit i => hop i+1 was probed
    pub rtt_tenths: [u16; MAX_HOPS], // 0.1 ms units; NO_REPLY = timeout/unreachable
}

pub struct Route { pub addr: [Option<IpAddr>; MAX_HOPS] }

pub struct HopStats { // engine-private accumulators
    sent: u64, recv: u64,
    last: Option<u16>, min: Option<u16>, max: Option<u16>,
    sum: u64, sum_sq: u128,
    prev: Option<u16>, jitter_ema: Option<f32>,
    route_changes: u32,
}

pub struct HopSnapshot { ttl, addr, name, sent, recv, loss_pct,
                         last_ms, min_ms, max_ms, avg_ms, stddev_ms,
                         jitter_ms, route_changes, alternates }

pub struct Snapshot { target, resolved, transport, state, interval_ms,
                      max_hops, started_unix_ms, now_unix_ms, ticks,
                      active_hops, route_len, hops, span, recent_loss_pct,
                      history_path, history_bytes, history_error,
                      resolution_error, generation }
```

Conventions:

- Every `Snapshot`, `Route`, and `ViewData` belongs to one monitor/tab. The UI
  never merges data across tabs; only the active tab is drawn, and each tab
  keeps its own view state.
- One tick corresponds to one interval for all hops in one monitor.
  `active_mask` is the authority on whether a missing sample is a loss or
  simply not probed.
- A live snapshot whose target is not resolved yet exposes zero active hops
  and zero route length, so the graph shows the resolving state instead of a
  fabricated lane. Replay always uses the recorded route.
- `NO_REPLY` means the hop was active but produced no RTT. Unreachable is
  recorded as no RTT; the UI labels loss, not zero latency.
- RTTs are stored in tenths of a millisecond (`u16` in `0..=65534`, covering
  `0.0..=6553.4 ms` with `NO_REPLY = 0xFFFF`). Both transports measure RTT
  with a monotonic `Instant` around the probe so sub-millisecond hops and
  fine latency jitter appear accurately in the graph, tooltips, and table.
- `unix_ms` is wall-clock for display and correlation. Cadence uses
  `Instant`; if the wall clock jumps backwards, timestamps are clamped to
  `last + 1` and a warning event is logged.
- A route change is an address change at a TTL, including unknown → known and
  known → unknown. Changes are durable events, not inferred from ticks.

### Loss and statistics

- `sent` increments for every active probe. `recv` increments only when an RTT
  is present. Loss = `(sent - recv) / sent`.
- `avg = sum / recv`; `stddev = sqrt(sum_sq/recv - avg²)` computed in `f64`
  after integer accumulation.
- Jitter is an exponentially weighted mean of `|rtt - previous_rtt|`
  (α = 1/16), shown as "jitter". The first sample has no jitter.
- The headless status line's `recent_loss_pct` uses the target hop over the
  last `min(60, available)` active ticks. Each hop keeps a 64-bit rolling
  result ring updated by push/pop, so this is O(1) even after a sparse replay
  week rather than a backward scan of the whole ring. The GUI does not display
  a persistent loss readout; recording/replay errors are transient toasts.
- A per-hop timeout does not imply end-to-end loss. The UI always shows the
  target lane and its recent loss separately; the help overlay explains ICMP
  deprioritization.

## 4. Transport contracts

```rust
pub enum ProbeStatus { Reply, TimeExceeded, Unreachable, Timeout }

pub struct ProbeOutcome {
    pub status: ProbeStatus,
    pub responder: Option<Ipv4Addr>,
    pub rtt_ms: Option<u16>,
}

pub trait Probe: Send {
    fn probe(&mut self, target: Ipv4Addr, ttl: u8, timeout: Duration) -> ProbeOutcome;
    fn name(&self) -> &'static str;
}
```

- `probe()` is blocking for at most `timeout` (plus a small bounded cleanup)
  and is called from one worker thread only; `Probe` need not be `Sync`.
- `open()` creates one endpoint per worker and fails fast with an actionable
  error. The engine creates all endpoints before starting threads.
- `Reply` must mean "the responder is the target" (echo reply from target).
  `TimeExceeded` means a router answered the TTL-expired probe.
  `Unreachable` may carry a responder (ICMP destination unreachable).
  `Timeout` has no responder.
- RTT is measured with a monotonic `Instant` from immediately before send
  (or `IcmpSendEcho`) to the matching receive, rounded to tenths of a
  millisecond (`0.1 ms`) and saturating at `u16::MAX - 1` (`6553.4 ms`).

### Linux (`SOCK_DGRAM`, `IPPROTO_ICMP`)

Requires `net.ipv4.ping_group_range` to include the user's group (usually the
default on modern distributions). No root, no `CAP_NET_RAW`, no raw socket.

Per worker (one socket per TTL):

1. `socket(AF_INET, SOCK_DGRAM, IPPROTO_ICMP)`.
2. Enable `IP_RECVERR` so ICMP errors (TTL exceeded, unreachable) can be read
   from the error queue with the router address.
3. Read the kernel-assigned ICMP identifier with `getsockname` once (the
   local "port" is the identifier used on the wire); it does not change for
   the life of the socket. The kernel rewrites the identifier in the echo
   request; do not assume the value written by user space survives.
4. For each probe: set `IP_TTL` only when this worker's fixed TTL changed,
   drain stale error-queue entries, send a 28+ byte echo request with a unique
   16-bit sequence and a token in the payload, then poll for
   readability/error with the remaining timeout.
5. Normal reads: accept only an echo reply with the socket's identifier, the
   expected sequence, and the token. The source address is the responder.
6. Error-queue reads (`MSG_ERRQUEUE`): parse the `IP_RECVERR` control message
   (`sock_extended_err` followed by `sockaddr_in`). The ICMP type/code in
   `sock_extended_err` distinguishes TTL exceeded from unreachable; the
   `sockaddr_in` address is the router that generated the error. Match the
   embedded sequence in the quoted original packet. Ignore stale entries.
7. Compute RTT from a monotonic `Instant`; round to tenths of a millisecond
   (`0.1 ms`), saturating at `u16::MAX - 1` (`6553.4 ms`).

Important implementation notes verified on Linux 6.x:

- The error queue is signalled through `POLLERR`; a normal `recvfrom` may
  return `EHOSTUNREACH` for an ICMP error. Always attempt `MSG_ERRQUEUE`
  before treating an error as a timeout.
- The outer source of an error-queue message is the original destination, not
  the router. The router is in the appended `sockaddr_in` inside the
  `IP_RECVERR` control data.
- The error queue can contain entries from earlier probes; the sequence match
  is mandatory.
- NAT and virtualized environments may deliver unusual ICMP errors; the parser
  must accept only well-formed AF_INET control data and otherwise fall through
  to a normal read or timeout.

### Windows (`IcmpSendEcho`)

No admin, no service, no raw socket. One `IcmpCreateFile` handle per worker.

1. `IP_OPTION_INFORMATION { Ttl, Tos: 0, Flags: 0, OptionsSize: 0,
   OptionsData: null }`.
2. `IcmpSendEcho(handle, target, payload, 32, &options, reply_buf,
   reply_len, timeout_ms)`.
3. `reply_buf` is owned, 8-byte aligned, zeroed, and sized at least
   `sizeof(ICMP_ECHO_REPLY) + payload + 8 + 8`; use 512 bytes.
4. Status mapping:
   - `IP_SUCCESS` (0) → `Reply`, responder = `Address`.
   - `IP_TTL_EXPIRED_TRANSIT` (11013) / `IP_TTL_EXPIRED_REASSEM` (11014) →
     `TimeExceeded`, responder = `Address` (the router), RTT from the reply.
   - `IP_REQ_TIMED_OUT` (11010) and `IcmpSendEcho` returning 0 with that
     `GetLastError` → `Timeout`.
   - destination unreachable family (11002–11005, 11018, etc.) →
     `Unreachable`, responder = `Address`; RTT if nonzero.
   - other errors → `Unreachable` with no RTT; log at most once per worker.
5. Validate `DataSize` and the returned payload token before trusting a
   reply; on mismatch treat as timeout.
6. `IcmpCloseHandle` on drop.

`IcmpSendEcho` is synchronous, so workers are parallel by thread. Do not
serialize probes through a shared handle. The API is IPv4-only, which matches
the v1 scope.

### Demo

`probe::demo` implements the trait for unit tests of worker logic. The GUI
demo mode does not use sockets at all: the engine's demo loop synthesizes
`Tick`s with a deterministic model (12 hops, sinusoidal jitter, scheduled loss
bursts, one route change) and feeds the same ingest path. This keeps visual
tests hermetic and fast.

## 5. Scheduling and route discovery

- `effective_timeout = clamp(min(config.timeout, interval * 0.9), 50 ms,
  config.timeout)`.
- The scheduler stores an absolute deadline and increments it by the interval;
  on wake it processes at most one tick, so a suspended machine produces a
  gap rather than a burst of probes. If more than one interval was missed,
  reset the deadline to now + interval.
- The engine does not tick until the target has resolved. The UI shows
  `Resolving…` and a retryable error. A hostname resolver runs per monitor
  with a cooperative `ResolverStop`: stop wakes retry sleeps and prevents new
  lookups, so closing and reopening tabs does not accumulate active resolver
  loops. A call already blocked inside the OS resolver can outlive stop until
  it returns.
- Discovery policy:
  1. Until the target replies, probe all `max_hops` (default 30).
  2. On the first target reply at hop N, set `route_len = N` and active hops
     to N. Hops > N stop probing.
  3. If the target has no RTT for 10 consecutive ticks, expand active hops to
     `min(max_hops, N + 8)` for up to 20 ticks to find a longer path.
  4. If still no target reply, probe all `max_hops` and keep `route_len`
     unknown. A later reply collapses the active set again.
  5. A hop's last known address is retained through timeouts so the label does
     not flicker; the UI dims it when there is no recent response.
- Multipath (ECMP) responders are not route changes. Each TTL keeps its current
  primary plus up to four fresh alternates. An alternate becomes primary only
  after it has been the sole responder for three seconds; a primary answer
  resets the timer. This keeps labels and history stable while a `+N` count
  exposes the other currently seen responders; hovering that marker in the
  split table lists the primary and every alternate in the standard tooltip. A DNS address change is still a
  real route reset and clears all candidates.
- The collector resolves and records route changes. When recording is enabled,
  the history file gets a ROUTE block on the first known route and on every
  durable primary change (rate-limited to at most one per tick), not on ECMP
  alternation.
- Pause stops tick generation; workers stay alive and idle. Resume schedules
  the next tick one interval after the resume.

## 6. Timeline and view aggregation

- `Timeline` packs each tick into three parallel `VecDeque`s: timestamps,
  active masks, and a flat RTT stride of `max_hops` slots. A retained tick
  costs `16 + 2 × max_hops` bytes: 76 B at 30 hops and 144 B at 64, not the
  144-byte `Tick` value. The hard per-host budget is 96 MiB
  (`RING_BUDGET_BYTES`) and time retention is `--retain-hours` (1–168).
  Capacity is `min(retain / interval, 96 MiB / tick_bytes)`, always at least
  one tick, and all three rings are allocated up front at that bounded
  capacity so a normal fill never reallocates or copies rows.
- At 1 s, 7 days is 604,800 ticks for both hop counts: 45,964,800 B (about
  43.8 MiB) at 30 hops and 87,091,200 B (about 83 MiB) at 64 hops. Faster
  cadences hit the byte cap first: at 30 hops, 500 ms still covers 7 days
  (about 91.9 MB), 250 ms covers about 3.8 days, and 100 ms about 1.5 days;
  at 64 hops, 500 ms covers about 4.0 days, 250 ms about 2.0 days, and 100 ms
  about 19.4 h. The UI must describe this as "up to 7 days, with a hard
  per-host memory cap", never as 7 days guaranteed at every cadence.
- `set_cadence` recomputes capacity after an interval change. A shorter
  interval may grow the rings once, still inside the 96 MiB budget; a longer
  interval shrinks only the live length and keeps the allocation.
- Replay calls `Timeline::adopt` with already-validated ticks. Adoption trims
  to the retention window and capacity first, then reserves only the rows it
  will keep; a short recording therefore does not reserve the full live ring.
- `view(t0, t1, width)` first binary-searches the sorted timestamps for
  `t0`, then uses one pass over ticks in `[t0, t1)`:
  `col = ((t - t0) as u128 * width as u128 / (t1 - t0)) as usize`, clamped.
  For each active hop, update `min`, `max`, `sum`, `replies`, `samples` in a
  `SampleAgg`. No per-pixel history search. Skipping the out-of-window prefix
  keeps a short live view cheap even when the ring holds a full week. The
  column boundary advances once per output pixel instead of dividing per tick,
  and a dense tick (every probed hop active) takes a branch-free row path.
- `view_reusing(previous, t0, t1, width)` shifts a cached view when the new
  window is the old one moved by a whole number of columns. The overlapping
  buckets are copied and only the newly exposed left or right strip is
  aggregated; unaligned windows fall back to `view` with identical output.
  Historical pans round their span to a whole number of columns (for spans of
  at least a minute, a sub-pixel change), so every pixel drag is aligned.
  Live follow still rebuilds short spans per tick; one-hour-plus spans already
  snap their end to the column grid.
- `y_max` is the maximum per-column max over all lanes, rounded up to a
  "nice" scale (10, 20, 25, 50, 100, 200, 250, 500, 1000, 2000, 5000 ms),
  minimum 10 ms. Values above the scale are clipped in drawing with a small
  top marker.
- `ViewData` owns `lanes[hop][column]`; each tab caches its own copy keyed by
  `(generation, t0, t1, width, hop_count)`. The cache is replaced, not
  appended, and never exceeds one or two views per tab; only the active tab's
  cache is refreshed on a redraw. A cache miss with a compatible window goes
  through `view_reusing`, except when the eviction epoch changed.
- Empty buckets (`samples == 0`) render as background, not as loss. A bucket
  with `samples > 0 && replies == 0` contributes to a red fill spanning from
  the previous successful reply through the next one, so loss is a band rather
  than a 1px mark.

## 7. History and replay

- The file is append-only, CRC-protected, and self-describing; format in
  `docs/FORMAT.md`. Writer and reader are streaming; no serialization crate.
- The writer reserves 64 bytes for the END block so a file never exceeds the
  configured cap by more than the header/END allowance. A cap smaller than the
  128-byte header plus that reservation is rejected before a file is created.
- History is opt-in. Only an explicit `--history <path>` starts a writer;
  `--no-save` and failure to create the file leave the session memory-only.
  Without a path the engine does not resolve a state directory, create one, or
  spawn a writer thread. With a writer, the collector sends ticks over a
  bounded `mpsc::sync_channel`; a missing writer simply drops the messages.
  Each block's 16-byte header and payload are assembled in one stack buffer and
  written with a single `write_all`; `sync_all` runs at most every 30 s, so a
  tick costs one write rather than two. Persisted UI settings and tab targets
  are a separate, measurement-free file handled by the UI (see §7.1), not by
  the engine or history writer.
- `HistoryWriter::create_with_cap(path, &meta, max_bytes)` creates the file
  with `create_new` at the user-supplied path. A missing parent, an existing
  path, or any other creation error is stored in shared state and surfaced in
  a status toast; monitoring continues in memory. GUI-created tabs always pass
  `history_path: None, no_save: true`, so `--history` covers only the initial
  CLI tab.
- The reader validates timestamps across block kinds, not just ticks. Ticks
  must strictly increase; a ROUTE, INTERVAL, or END block may match the
  high-water mark or trail it by at most 1 ms; anything further back is
  treated as a truncated tail at that block. Reads are bounded by the file
  length observed at open so a growing source cannot extend a replay
  indefinitely. This keeps a replay's tick and event timelines consistent
  without accepting arbitrary reordering.
- A header target containing control characters is rejected; non-ASCII names
  remain valid display data.
- Replay uses `Monitor::replay(path, retain_hours)`: `HistoryReader::open`
  validates the header, then `load` reserves the tick deque from the validated
  file length (capped by retention and the replay limit) and returns a bounded
  `LoadedHistory` with `ticks`, `events`, `truncated_at`, and
  `trailing_bytes`. The scanner reuses one 1 KiB payload scratch for the whole
  file and reads through a 256 KiB buffer; TICK slots are parsed with exact
  2-byte chunks. The final route is
  the last ROUTE event (with later interval events applied), and the current
  lanes come from that route rather than from a timeout-only final tick, so
  lane labels survive a trailing run of losses. `state = Replay`; no worker
  threads. A truncated tail is reported, not fatal. The source file is opened
  read-only.

### 7.1 Persisted UI state

- `state.rs` owns `ui-state.conf`, a small UTF-8 `key=value` file in the
  per-user roaming configuration directory: `%APPDATA%\MTRgraph` on Windows,
  `$XDG_CONFIG_HOME/mtrg` or `$HOME/.config/mtrg` on Unix. It stores theme,
  language, font pixel height, UI scale percentage, split fractions, the last
  integer timeframe, the client-area window size, the validated target of every
  live tab in tab-strip order, the active tab index, each tab's selected hop (a
  zero-based index or an explicit no-hop choice), each tab's sampling interval,
  and each tab's MTR-view choice. It never stores ticks, RTTs, loss, routes,
  history records, screenshots, or per-tab measurements.
- The first line is `mtrg-ui-state 1`; unknown keys, malformed lines, invalid
  hosts, and out-of-range values are ignored. Reads are capped at 64 KiB,
  tabs at `ui::MAX_TABS` (8), and every host must pass
  `cli::validate_target`. `tab_selected=<index|none>`,
  `tab_interval=<100..=10000 ms>`, and `tab_mtr=<0|1>` follow their `tab` line:
  `none` restores the multi-hop view, a valid index is clamped to the restored
  route, and an omitted line keeps the normal default (target/last hop, launch
  interval, or the legacy global `mtr_only`) so older files remain compatible.
  Missing, oversized, non-UTF-8, or wrong-version files fall back to defaults
  rather than failing startup.
- Saves go to a process-unique temporary file created with `create_new` in the
  destination directory and are atomically renamed over the previous file
  (retrying briefly on transient Windows sharing locks without deleting the
  existing file first). The parent directory is created if absent. A write
  failure leaves the previous file intact and is reported once after shutdown;
  monitoring is unaffected.
- Only an ordinary live GUI run loads or saves this file. Replay, demo,
  screenshot, and headless runs skip it so their output stays deterministic.
  An explicit CLI target opens only that tab; otherwise a no-argument GUI run
  restores the saved live tabs. Explicit `--theme`, `--lang`, and `--ui-scale`
  override the saved values. Changes are debounced for 600 ms and flushed on
  `UiApp::stop_all`, which also runs from `UiApp::drop`.
- Restored tabs are created through the same `HostFactory` as manual host
  entry, so their monitors start on background threads and failures stay
  isolated to that tab. View windows follow the live edge on restore; only the
  integer timeframe is reused, never stale timestamps.

## 8. UI architecture

### Canvas

`Canvas` is a `Vec<u32>` of `0x00RRGGBB` pixels plus width/height. It supports
clipped `fill_rect`, `hline`, `vline`, `line`, `pixel`, and `text`. All
coordinates are `i32`; clipping is unconditional so widgets can draw
off-screen. The canvas is resized only when the window size changes.

The renderer never allocates per frame: scratch buffers, the rasterized glyph
atlases, and the canvas are reused. Text measurement is arithmetic over the
embedded monospace advance; no font shaping. Alpha text blends use two
precomputed curve tables (`round(sqrt(lin))` and the light-ink alpha curve)
instead of per-pixel square roots, and a glyph is blitted by clipping its cell
once and blending whole rows through direct slice access. The overlay scrim
uses a two-lane SWAR darken for the common black scrim. Waveform segments one
pixel apart use the AA line's exact endpoint fast path instead of the general
Bresenham/fixed-point routine. The canvas clear supplies the panel background,
so graph panels do not repaint it.

### Fonts

The UI embeds vector outlines for printable ASCII 32–126 and the 26 accented
Latin letters used by Brazilian Portuguese. They are a development-time trace
of MonaspiceNe Nerd Font Mono (Monaspace Neon, Medium weight); the accented
letters come from Monaspace Neon 1.200 at weight 500. Provenance and license
are in `assets/fonts/`. Render at integer scale only (1× or 2×), never
fractional; the settings panel can also select an explicit pixel height in
`8..=32`. A 2× UI scale doubles text, row heights, and padding.

The renderer rasterizes each glyph once per pixel height into a thread-local
coverage atlas. A 6-slot LRU cache keeps recently used pixel heights resident,
so mixing the UI font with compact lane and axis labels does not rebuild the
alphabet on steady-state frames. Rasterization is analytic with a small auto-hinting pass that
aligns the baseline and straight strokes to the pixel grid; accented cells get
extra top rows so the accent is not clipped and the baseline of unaccented text
does not move. `draw_text` returns the advance; `fit_text` truncates with an
ellipsis. Unsupported characters display as `?`; control characters are never
drawn.

### Layout

- Tab strip at the top, always visible: 40 px at scale 1 and 80 px at scale 2.
  It holds one tab per host (up to `MAX_TABS` = 8), a close control inside each
  tab, the settings button, and the window controls. Geometry is computed from
  the current tab count in `ui::tabs::TabBarLayout`; tabs share the remaining
  width evenly and close controls stay inside their tab.
- Header 40 px at scale 1 and 80 px at scale 2 below the strip: transport
  controls (pause, span presets, help) on the left, wrapping to more rows at
  narrow widths, and an `MTR` view toggle plus the host-entry field on the
  right. The field disappears when the header is too narrow to give it at least
  60 scaled pixels; the toggle then disappears too.
- Body split by a draggable vertical divider: the main graph on the left and a
  right pane with the statistics table on top and the zoomed graph below. A
  draggable horizontal divider separates the right-pane table from the zoomed
  graph; `split_x_ratio` and `split_y_ratio` keep the user's positions and are
  clamped so both panes stay usable. The intersection moves both dividers.
  The main and zoomed graph crosshairs own their plot areas: near the divider,
  a pointer already over graph data never highlights or grabs the divider.
- The `MTR` toggle replaces the split body with a full-body classic MTR table
  (`Layout::mtr_only`). The table uses compact single-line rows and separate
  `#`, `IP`, `PTR`, and `ASN` columns before the numeric statistics. ECMP
  responders are stacked as continuation rows: the first row carries the hop
  number and statistics, and each alternate follows underneath with its own
  address, matching `mtr`. A selected ECMP hop is highlighted as one group
  with a single outer outline, so shared row boundaries are not drawn twice.
  Toggling the view off restores the previous split and per-tab view state.
- No persistent footer or left gutter: the full body is graph/table space. A
  transient status toast (5 s) appears over the bottom-left of the body for
  actions such as a rejected host and for a changed recording/replay error.
  Hop numbers, addresses, and names are drawn inside the graph lanes.
- Graph: plot area minus the time axis and margins; each lane's label strip is
  part of the plot. Every visible lane carries a maximum-value anchor; the
  selected hop shows the full adaptive 0..max millisecond scale. A cursor-height
  tag in the Y axis reports the horizontal crosshair's latency with one decimal
  of millisecond precision (at most `999.9`), and a matching tag under the
  vertical crosshair shows the exact clock time at that column. Short bands step
  down to compact digits so labels never overlap, and the `ms` unit sits once
  beside the time axis. The zoomed graph has its own header with the `ZOOM`
  badge, the visible range, and an always-visible Reset control that restores
  the live-tail window.
- Hop identity: selecting a hop shows a top-left badge with its number,
  responder address, PTR, and ASN. With no selected hop, every visible lane
  instead carries a compact one-line responder-address badge in that lane's
  color (the `* * *` placeholder when there is no responder). Dense bands
  shrink the label text to fit, and the badge is omitted only when even the
  minimum font cannot fit without crossing the next lane.
- Bands share the graph height; minimum band height 12 px. When bands would
  be smaller, the graph scrolls vertically with the wheel over the hop gutter,
  with a "hops i–j of n" indicator. The table scrolls independently with the
  wheel when the pointer is over it. The up/down arrow keys move the selected
  hop in the statistics table and scroll both the table and the graph so that
  it stays visible, regardless of host-entry focus.
- All metrics are constants multiplied by the UI scale; no fractional
  geometry. The default window is 1280×820 at scale 1, with the 40 px tab
  strip inside that height. The minimum at scale 1 is 900×640 (600 px content
  plus the strip); at scale 2 the minimum and effective default are 1280×900
  (820 px content plus the 80 px strip). `UiApp::minimum_window_size` supplies
  the minimum, resize events are clamped to it, and both backends
  advertise/enforce the same values. At 2× (and at the narrow 1× minimum) the
  nine-column statistics table spans the full width above the two graphs;
  wider 1× windows keep it in the right pane. Numeric header and body cells
  are centered horizontally and vertically; the identity (IP/PTR/ASN) column
  stays left-aligned.
- The empty launcher draws a centered panel in the body with the product
  heading, the host-entry instructions, and the 8-tab limit. It is shown when
  a normal GUI launch has no target and no saved live tabs, and again after
  the last tab is closed.

### Interaction

- `UiEvent` is platform-neutral: resize, mouse move/down/up, wheel, key,
  close, focus.
- Clicking a tab switches the active monitor without transferring view state.
  Dragging a tab left or right reorders the strip live: it swaps with an
  adjacent slot once the pointer crosses that slot's midpoint, stays active
  for the whole gesture, and the saved tab order follows the new strip order.
  Clicking a tab's close control removes it and stops its monitor on a
  background thread, so a blocked worker or fsync cannot freeze the window;
  closing the last tab shows the launcher and refocuses host entry. Completed
  stop threads are joined on the UI timer, and at most sixteen unfinished stop
  threads are retained, so a long session cannot accumulate one thread handle
  per tab ever closed. The host field focuses on click and blurs on any click
  outside it. Entry accepts ASCII letters,
  digits, `.`, `-`, and `_` only, rejects spaces/control characters, caps at
  253 bytes, and on Enter runs the same `cli::validate_target` as the command
  line before calling the host factory. `Backspace`/`Delete` edit the field,
  `Esc` clears it, and the eighth open tab refuses another with a status-toast
  error. New tabs are live and memory-only; they reuse the CLI's parsed
  interval, timeout, max-hops, retention, and `--no-rdns` defaults. The
  settings popover provides font height, UI scale, theme, and a language
  dropdown (English or Brazilian Portuguese); it dims the window behind the
  card, closes with a header `×`, and keeps **Restore defaults** beside the
  title. The default build starts in English with the dark theme; builds
  compiled with `--features default-ptbr` start in Brazilian Portuguese, and
  `--features default-light` starts in the light theme. `--lang`
  selects the startup language; otherwise the last saved language is restored
  on the next normal GUI run. The host field's
  placeholder reads "Add new host"; the `MTR` toggle left of it switches the
  body to the full-window table. `Reset`, `Help`, and the window controls keep
  a visible outline like the zoomed-graph reset; `Help` uses the same active
  fill as `MTR` and the settings button while its overlay is open. The Help
  overlay shows the release version left of its close control and sizes its
  note panel to the wrapped text. Clicking
  anywhere outside the settings card closes it; on Windows the empty
  top/control bars stop reporting `HTCAPTION` while an overlay or text field
  is active so those dismissing clicks reach the UI, and non-client mouse
  moves over caption regions are forwarded as client moves so button hover
  clears when the pointer leaves a control.
- A normal GUI launch loads `ui-state.conf` before constructing `UiApp` and
  applies saved theme, language, font, zoom, split positions, timeframe, window
  size, live tabs, and each tab's hop selection, sampling interval, and MTR
  view. Explicit
  `--theme`, `--lang`, and `--ui-scale` override saved display values; an
  explicit target opens only that tab. Settings, tab add/close/switch, timeframe
  changes, divider drags, window resizes, MTR toggles, table/arrow-key hop
  selection changes, and interval changes mark the state dirty. Saves are debounced
  for 600 ms and forced by `stop_all` (also called from `drop`). Replay, demo,
  screenshot, and headless runs pass `state_path: None` and never touch it.
- The settings popover's **Restore defaults** button resets theme, language,
  font, UI scale, splits, every tab's MTR view, timeframe/zoom state, and the
  window size to their compiled defaults (dark theme unless `default-light` is
  enabled). It leaves every
  monitor and tab running, emits a
  `WindowCommand::ResetSize`, and marks the state dirty so the reset persists.
- Every user-visible UI string is a `Text { en, ptbr }` in `i18n.rs`, declared
  in one `texts!` table so both languages are adjacent and reviewed together.
  Dynamic messages use `write_*`/format helpers in the same module. Headless
  and CLI machine output remains English.
- The view window is per tab and is `{ end_ms, span_ms, follow }`. Wheel over
  the main graph zooms by 1.25×. While following, only the span changes and
  the right edge stays at `now`, so the graph keeps advancing; in scrollback,
  the wheel keeps the cursor time fixed instead. Left-drag brushes a zoom
  range, right-drag pans, and a click without movement resets a custom zoom.
  Wheel over the zoomed graph resizes its live-tail window without freezing
  it; once a range is brushed, the wheel zooms that fixed range. Wheel over
  the table scrolls its rows. Presets (1m/5m/1h/6h/24h/7d) set
  spans and always return to the live edge; any of them also becomes the
  "last integer timeframe". `Reset` restores that timeframe and resumes
  follow; the zoomed graph's own always-visible `Reset` restores its default
  live-tail window; `R` does both and also clears a custom zoom range in the
  lower graph. When the user pans to the right edge, follow resumes. Every
  explicit
  timeframe, pan, or brush change drops the cached aggregation, so a reset can
  never paint a stale range over the new window.
- Hover computes the column and timestamp, draws a crosshair whose vertical
  and horizontal guides use the same muted accent, and shows a
  tooltip. If the exact 1-px column has no sample, a bounded eight-column
  scan selects the nearest sampled column and the timestamp is prefixed with
  `~`. Tooltip content is derived from the same `ViewData` as the graph, so
  the numbers agree by construction. Loss buckets draw a red wash plus the
  baseline tick; unmeasured buckets stay background. Short unmeasured gaps
  (at most 10% of the window and 60 s) are interpolated between the adjacent
  measured points so a brief scheduling stall does not look like a corrupt
  hole; longer gaps stay open, and loss is never interpolated.
- Buttons and hit rectangles are recomputed on resize and stored in `Layout`;
  events use the previous frame's layout, which is safe because layout only
  changes on resize.
- `Space` pauses; `W` closes the active tab; `R` resets both graphs (restores
  the last integer timeframe and clears the zoomed graph); `1`-`6` select the
  six timeframe buttons; `T` toggles theme; `+`/`-` adjust the interval within
  bounds; `F1` toggles help; `Esc` closes the window when the host field is
  not focused. `Enter` focuses
  the new-host field when it is unselected and starts a tab from the focused
  field.
  The interval readout sits left of the `MTR` toggle, with a stacked up/down
  pair to its left; steps use the pending request so repeated presses do not
  wait for the next probe tick.
- `--screenshot <path>` renders at least one frame after
  `--exit-after-ms` (default 1500), writes a P6 PPM with `create_new`, and
  asks the loop to exit. With no target or replay file the frame is the empty
  launcher. An existing path is never truncated, so a screenshot cannot alias
  a replay source or an existing history file. `after_draw` records the
  attempt in `screenshot_result()` (`Some(Ok)` or `Some(Err)`); when
  `--exit-after-ms` is explicit it is also the plain GUI auto-exit deadline.
  This is how platform smoke tests verify pixels without a compositor.

### Platform loops

Both backends request 1280×820 (the default), clamp up to the UI's
scale-aware minimum (so scale 2 starts at 1280×900), and run a 20 Hz update
timer. The Windows binary is a GUI-subsystem executable, so Explorer never
creates a console; `main` reattaches to a shell's parent console for text modes
before the first write. On each timer:

1. `app.update()` checks every tab's monitor generation and marks dirty on a
   new tick, tab change, or deadline.
2. If dirty: resize canvas if needed, `app.draw(&mut canvas)`, blit.
3. `app.after_draw(&canvas)` handles screenshot/exit timers.

Input events call `app.handle(event)`. Close sets `wants_quit`; after the loop,
`main` calls `app.stop_all()` (all tabs concurrently), stops the initial monitor
even if its tab was closed, and finalizes any history. `UiApp::drop` repeats
the stop for error paths. Each backend sets the initial title from
`target_name()` and then calls `take_title_update()` on its timer, touching
the OS window only when the active tab changed. The target component is
ASCII-safe: the CLI and host field accept ASCII targets only, and
`target_name()` removes control characters, trims, and bounds the string.
Each backend formats the title as `MTRgraph — <target>` with a literal em dash
(U+2014) as the separator, then its title sanitizer replaces any remaining
control or non-ASCII character in the target component with `?`; with no open
tab the title is just `MTRgraph`.

### Frozen shared interfaces

These signatures are the contract between the engine, UI, and platform code.
Change them only with a coordinated edit to all call sites.

```rust
// model.rs — implemented by the engine, consumed by the UI/tests.
pub trait MonitorSource: Send + Sync {
    fn snapshot(&self) -> Snapshot;
    fn view(&self, t0_ms: u64, t1_ms: u64, width: u32) -> ViewData;
    fn generation(&self) -> u64;
    fn set_paused(&self, paused: bool);
    fn set_interval(&self, interval_ms: u64) -> Result<(), String>;
    fn history_path(&self) -> Option<PathBuf>;
    fn stop(&self);
    fn is_replay(&self) -> bool;
}

// ui/mod.rs
pub const MAX_TABS: usize = 8;
pub type HostFactory =
    Arc<dyn Fn(&str) -> Result<Arc<dyn MonitorSource>, String> + Send + Sync>;

pub struct UiOptions {
    pub theme: ThemeChoice,          // Dark | Light
    pub lang: Lang,                  // En | PtBr
    pub scale: u32,                  // 1 or 2 when font_px is None
    pub font_px: Option<u32>,        // restored explicit font height
    pub zoom_pct: Option<u32>,       // restored layout zoom
    pub split_x_ratio: Option<f32>,  // restored divider positions
    pub split_y_ratio: Option<f32>,
    pub mtr_only: bool,              // restored full-window table state
    pub mtr_only_tabs: Vec<bool>,    // restored per-source MTR state
    pub timeframe_ms: Option<u64>,   // restored integer timeframe
    pub window_width: Option<u32>,   // restored client width
    pub window_height: Option<u32>,  // restored client height
    pub active_tab: usize,           // restored tab index (clamped)
    pub selected_hops: Vec<SavedSelection>, // restored selection per source
    pub state_path: Option<PathBuf>, // None disables saving (loading is in main)
    pub screenshot: Option<PathBuf>,
    pub exit_after: Option<Duration>,
}
pub enum UiEvent { Resize{width:u32,height:u32}, MouseMove{x:i32,y:i32},
    MouseDown{x:i32,y:i32,button:MouseButton}, MouseUp{x:i32,y:i32,button:MouseButton},
    Wheel{x:i32,y:i32,delta:i32}, Key{key:Key}, Close, Focus(bool) }
pub enum MouseButton { Left, Right, Middle }
pub enum Key { Escape, Space, Left, Right, Up, Down, Home, End, F1,
    Char(char), Plus, Minus, Enter, Tab, Backspace, Delete }
pub enum WindowCommand { Minimize, ToggleMaximize, ResetSize(u32, u32), Close }

// Crate-private, but frozen for span controls and tests.
pub(crate) enum SpanPreset {
    Minute1, Minute5, Hour1, Hour6, Hour24, Day7,
}

pub struct UiApp { /* private */ }
impl UiApp {
    pub fn new(source: Arc<dyn MonitorSource>, opts: UiOptions) -> Self;
    pub fn with_factory(initial: Option<Arc<dyn MonitorSource>>, opts: UiOptions,
                        factory: Option<HostFactory>) -> Self;
    pub fn with_sources(initial: Vec<Arc<dyn MonitorSource>>, opts: UiOptions,
                        factory: Option<HostFactory>) -> Self;
    pub fn empty(opts: UiOptions, factory: Option<HostFactory>) -> Self;
    pub fn handle(&mut self, ev: UiEvent) -> bool; // true => redraw
    pub fn update(&mut self) -> bool;             // true => redraw
    pub fn draw(&mut self, canvas: &mut Canvas);
    pub fn after_draw(&mut self, canvas: &Canvas);
    pub fn screenshot_result(&self) -> Option<Result<(), String>>;
    pub fn wants_quit(&self) -> bool;
    pub fn needs_redraw(&self) -> bool;
    pub fn minimum_window_size(&self) -> (u32, u32);
    pub fn window_size(&self) -> (u32, u32); // current client area
    pub fn target_name(&self) -> String; // ASCII-safe window-title component
    pub fn take_title_update(&mut self) -> Option<String>;
    pub fn tab_count(&self) -> usize;
    pub fn state_error(&self) -> Option<String>; // last ui-state.conf write error
    pub fn stop_all(&self); // saves state, stops every tab concurrently
}

// platform/mod.rs
pub fn run_gui(app: UiApp, width: u32, height: u32) -> std::io::Result<UiApp>;
pub fn local_civil(unix_ms: u64) -> CivilTime;
pub fn random_u64() -> u64;
pub fn install_stop_flag() -> &'static AtomicBool;
pub fn state_dir() -> std::io::Result<PathBuf>;
pub fn config_dir() -> std::io::Result<PathBuf>;
```

`HostFactory` is supplied by `main`; the UI never constructs a
`MonitorConfig`. `UiApp::with_factory(None, ...)` opens the empty launcher, and
`with_factory(Some(...), ...)` opens one initial tab (the CLI target or a
replay). `UiApp::with_sources` opens zero or more tabs, used to restore the
live hosts from `ui-state.conf`, applies the aligned `selected_hops` and
`mtr_only_tabs` entries, and clamps `active_tab` to the number of sources. `UiApp::new` is the no-launcher wrapper for a single source.
`UiApp::stop_all` first writes any pending settings/tab state, then runs one
scoped thread per tab so every `MonitorSource::stop` shares a single ~2 s
worker budget instead of N × 2 s; it also joins any background stop threads
left by closed tabs, is idempotent, and runs from `UiApp::drop`.
`SpanPreset::Day7` maps to 7 × 24 h (604,800,000 ms).

`CivilTime` is `{ year, month, day, hour, minute, second, weekday }` in local
time and is provided by `timefmt`. `platform::run_gui` owns the window loop and
must call `app.after_draw` after every successful blit. It returns the `UiApp`
after the loop so `main` can inspect `screenshot_result()`: a requested
screenshot that is absent or failed is a runtime error, never success.
`UiApp` owns the canvas size; `run_gui` only resizes the OS surface.
`platform::config_dir` supplies `ui-state.conf`'s parent directory: Windows
uses `%APPDATA%\MTRgraph` (roaming) and Unix uses the XDG config directory.
`platform::state_dir` still resolves the documented local state location, but
neither history nor UI state calls it: a history file exists only for an
explicit `--history` path, and that explicit parent must already exist.

## 9. Platform contracts

### Windows (`src/platform/win32.rs`)

- `RegisterClassExW`, `CreateWindowExW`, `ShowWindow`, `UpdateWindow`,
  `GetMessageW` loop with `SetTimer(…, 33, …)`.
- `WM_PAINT`: `app.draw` into the canvas, then `StretchDIBits` with a
  top-down 32-bpp `BITMAPINFO` (`biHeight = -h`) and `SRCCOPY`.
  `WM_ERASEBKGND` returns 1. Use `BeginPaint`/`EndPaint`.
- Input: `WM_MOUSEMOVE`, `WM_LBUTTONDOWN/UP`, `WM_MOUSEWHEEL`,
  `WM_KEYDOWN` (including `Backspace`/`Delete` for the host field),
  `WM_SIZE`, `WM_SETCURSOR` (crosshair over the graph), `WM_GETMINMAXINFO`
  (the scale-aware minimum: 900×640 at scale 1, 1280×900 at scale 2),
  `WM_CLOSE`, `WM_DESTROY`.
- `WindowCommand::ResetSize` restores a maximized window, then uses
  `SetWindowPos` with the default client size and forwards the matching
  `UiEvent::Resize` so the canvas/layout update before the next paint.
- Call `SetProcessDPIAware()` once; canvas coordinates are physical pixels.
  UI scale is an explicit option, not an automatic DPI guess, in v1.
- Load the embedded application icon resource (`assets/mtrg.rc`) when linked,
  falling back to the default system icon; no manifest.
- Randomness for probe tokens comes from `BCryptGenRandom`
  (`bcryptprimitives.dll`/`bcrypt.dll`); the GUI and ICMP APIs use
  `user32`/`gdi32` and `iphlpapi`. The release import table contains only
  system DLLs (see `docs/SECURITY.md` §7).
- Catch failures at each API step and return a descriptive `io::Error`.
  All pointers are to stack/heap objects that outlive the call; messages are
  copied out; no borrowed OS memory escapes.

### Linux/X11 (`src/platform/x11.rs`)

- `libX11` is a GUI-only, **dynamically loaded** system library. `--headless`
  is selected before any X11 code and the binary has no `DT_NEEDED` entry for
  libX11. `run_gui` calls `dlopen("libX11.so.6")`, resolves the fixed function
  table, and reports a clear `NotFound` error if the library is missing (with
  the `--headless` hint). The `dlopen` handle outlives the display/window/image
  handles.
- `XOpenDisplay`, `XCreateSimpleWindow`, `XStoreName`, `XSelectInput`,
  `XMapWindow`, `XInternAtom("WM_DELETE_WINDOW")`, `XSetWMProtocols`,
  `XCreateImage` (ZPixmap, 32 bpp) wrapping the canvas bytes, `XPutImage`.
- Event loop: `poll(ConnectionNumber(dpy), 33 ms)`; drain `XPending` with
  `XNextEvent`. Translate `Expose`, `ConfigureNotify`, `MotionNotify`,
  `ButtonPress/Release`, `KeyPress`, `ClientMessage` to `UiEvent`. Key text
  via `XLookupString`; special keysyms for arrows/Escape/F1.
- `WindowCommand::ResetSize` clamps to the current scale-aware minimum, calls
  `XResizeWindow`, flushes the request, and forwards the matching
  `UiEvent::Resize` so the canvas updates even without a window manager.
- The XImage's `data` points into the canvas; never resize the canvas while
  the image exists. Recreate the image on resize; clear `data` before
  `XDestroyImage` (or intentionally leak only on process exit) so Rust-owned
  memory is never freed by Xlib. Document which strategy is used.
- Set WM normal hints and the initial size from the scale-aware minimum
  (900×640 at scale 1, 1280×900 at scale 2); under Xvfb there may be no
  window manager to enforce hints, so `UiApp` still clamps resize events.
- Install a process-wide `XSetErrorHandler` that records the X protocol error
  code instead of letting Xlib's default handler exit the process. The loop
  finishes teardown after a close; `BadWindow`/`BadDrawable` are expected if
  another client destroys the window first, and any other code is returned as
  an error with context.
- Under Xvfb there is no window manager; do not depend on focus or decorations.

### Shared OS helpers (`src/platform/sys.rs`)

- `local_civil(unix_ms) -> CivilTime`: `localtime_r` on Linux (using
  `tm_gmtoff`-aware conversion), `SystemTimeToTzSpecificLocalTime` on Windows.
  Formats via `timefmt`.
- `random_u64()`: `/dev/urandom` through safe `std::fs`/`std::io` on Linux,
  `BCryptGenRandom` on Windows; fallback to a hashed clock/pid/address mix only
  if the OS call fails.
- `install_stop_flag() -> &'static AtomicBool`: SIGINT/SIGTERM on Linux,
  console control handler on Windows. Handlers only store to the static atomic.
- `state_dir()`: `%LOCALAPPDATA%\MTRgraph` or
  `$XDG_STATE_HOME/mtrg`/`$HOME/.local/state/mtrg`. It is retained as a
  helper but is not consulted by the default recording path: no directory is
  created without an explicit `--history`, and that path is used as given.
- `config_dir()`: `%APPDATA%\MTRgraph` (roaming) or
  `$XDG_CONFIG_HOME/mtrg`/`$HOME/.config/mtrg`. It parents `ui-state.conf`;
  `state::save` creates it on the first normal GUI run and `state::load` never
  creates anything.

## 10. CLI

```
mtrg [OPTIONS] [HOST]
mtrg --replay <FILE> [OPTIONS]

--interval-ms <100..10000>     default 1000
--timeout-ms <50..10000>       default min(1000, interval)
--max-hops <1..64>             default 30
--retain-hours <1..168>        default 168
--history <PATH>               explicit output file (default: memory-only)
--no-save                      do not record (the default; accepted explicitly)
--history-max-mb <16..4096>    default 512
--no-rdns                      disable reverse-DNS and ASN lookups
--headless                     no GUI; requires a target; status lines on stdout
--duration-secs <N>            clean exit after N seconds
--replay <FILE>                view a recorded session, send no packets
--demo                         synthetic 12-hop session
--theme <dark|light>           UI theme; default depends on the build (dark)
--lang <en|ptbr>               UI language; default depends on the build
--ui-scale <1|2>               default 1
--screenshot <PATH>            write one new PPM frame and exit (no overwrite)
--exit-after-ms <N>            GUI auto-exit deadline (default 1500 with --screenshot)
--help, --version
```

- With no target and no replay file, GUI mode opens the empty host launcher.
  `--headless` and `--history` still require a target (or `--demo`); without
  one they are usage errors (exit 2). `--screenshot` without a target captures
  the launcher.

- Manual parser only; no external crates. Unknown flags, missing values, and
  out-of-range values exit 2 with a one-line error and usage hint.
- A single positional path ending in `.mtrg` is treated as `--replay`.
- `--replay` conflicts with probe flags; `--screenshot` conflicts with
  `--headless`; `--no-save` conflicts with `--history`; `--demo` conflicts
  with `--replay`.
- Target validation: the CLI trims nothing, rejects empty, leading `-`,
  >253 bytes, control characters, whitespace, `/`, `\`, `:`, `?`, `#`, `@`,
  URLs. Allows letters, digits, `.`, `-`, `_`, and a `%` zone suffix only if
  IPv4 parsing accepts it (std does not, so reject). IPv4 is parsed directly;
  otherwise the string is a DNS name validated as above. The host field trims
  surrounding whitespace on Enter and then calls the same validator. New tabs
  are capped at `MAX_TABS` = 8; there is no CLI flag for the tab count.
- `--theme`, `--lang`, and `--ui-scale` carry explicit-given flags. A normal
  GUI run uses the saved value when the flag is absent and the command-line
  value when it is present; replay/demo/screenshot runs ignore saved state.
- Exit codes: 0 clean, 1 runtime error, 2 usage/validation error.

## 11. Error handling and shutdown

- `main` returns `ExitCode`; errors are printed as `error: <context>: <cause>`.
- GUI startup failures (window, transport, history) are shown in the UI state
  where possible; transport creation failure before the window is a fatal
  error with the OS message and remedy.
- Worker panics are caught with `catch_unwind`; the thread reports a degraded
  state and exits. The collector fills missing results with timeouts.
- Worker wake/stop uses one lock protocol: the wait helper checks the stop
  flag while holding `latest_plan`, then waits on `latest_condvar`. It does not
  poll: `signal_stop` takes the same mutex before storing stop and notifying,
  so a worker either sees stop before waiting or is already waiting for the
  notification. A 30 s fallback remains only as defense in depth against a
  future missed notification. `signal_stop` releases `latest_plan` before
  taking `plan`, matching `publish_plan`'s `plan -> latest_plan` order and
  avoiding lock inversion. The collector and scheduler use the same
  notification-driven waits; only an unresolved target keeps a 200 ms poll
  because the resolver has no waker.
- `Monitor::stop` is idempotent: set stop, notify the scheduler, drop the
  result sender, wait for the collector, send Finish, join the writer, join
  workers (bounded by one ~2 s worker budget), and publish final state.
- `main` calls `UiApp::stop_all()` so every tab is stopped concurrently; it
  then stops the initial CLI monitor even if its tab was closed, and
  `UiApp::drop` covers platform-loop error paths. Shutdown time therefore does
  not multiply by the open tab count.
- History `finish` writes END, flushes, and `sync_all`s only when a writer
  exists; failures are reported but do not block exit for more than the
  shutdown budget.
- On Linux, SIGINT sets the global stop flag; headless checks it every 100 ms;
  GUI checks it every frame. The normal shutdown path still runs.

## 12. Performance notes

- The packed ring stores three `VecDeque`s (times, masks, flat RTT stride);
  push/pop is O(1), no per-sample allocation, and the live capacity is
  preallocated; replay adoption reserves only the retained rows. A packed tick
  is 76 B at 30 hops and 144 B at 64. The
  144-byte `Tick` value exists only transiently in the engine, history, and
  replay decoder.
- Measured isolated timeline RSS for 7 days at 1 s is 48,328 KB at 30 hops and
  89,640 KB at 64 hops; UI/process overhead adds roughly 10 MB per host, so
  budget "about 50–60 MB" and "about 95–105 MB" respectively. A full 7-day
  replay peaks at 133,148 KB / 173,020 KB because the decoder holds 144-byte
  `Tick` values while packing; that is a replay peak, not live memory.
- Snapshot cloning is ~30 small structs plus a few strings; once per tick per
  tab at 20 Hz worst case, far below budget. Every tab's generation is polled;
  only the active tab is drawn, and a background tab refreshes its snapshot
  only when its generation changed. `Monitor::snapshot` copies route/stat rows
  under the state lock, then releases it before PTR/ASN lookups and timeline
  reads, so a slow resolver cache cannot block the collector.
- View aggregation is O(ticks in the window × active hops) after a binary
  search for the window start; it only runs when the active tab's window or
  data changes. Following views of one hour or more snap their end to the
  pixel-column grid, so a 7-day window re-aggregates only when a new column is
  due (about once every six minutes at 1600 columns) instead of on every tick.
  Frozen views reuse the cached result and only re-check eviction when the
  window can overlap the retention boundary. Historical pans round the span to
  whole columns and shift cached buckets with `view_reusing`; a 3-column
  7-day pan measured about 0.2 ms instead of 20–30 ms for a full rebuild. The
  live view at 1 s/10 min is 600 ticks, and a full 7-day/1600-column view
  measured 27–40 ms at 30 hops and 60–71 ms at 64 after the contiguous-row
  and dense-row aggregation passes (release build, opt-level 3).
- The optional history queue holds at most 2048 ticks (~0.3 MB); disk stalls
  cannot grow memory without bound. Without `--history` the queue and writer
  do not exist.
- The UI timer is 33 ms; with no changes it only checks each monitor's
  generation and sleeps. Redraws happen at most once per new tick while live,
  plus input and tab changes.
- `ui-state.conf` is capped at 64 KiB and eight tabs; a changed value is
  written once after 600 ms of quiet (or at shutdown), never per frame or per
  divider-drag event. Load and save failures are non-fatal.
- Each monitor runs one detached best-effort reverse-DNS worker and one ASN
  worker, each with a capacity-64 request queue and a 1024-entry cache; PTR and
  ASN lookups never spawn a thread per address. Workers are not joined at
  exit, so eight tabs mean eight bounded PTR workers and eight bounded ASN
  workers. Engine, resolver, and deferred-start threads all use explicit
  bounded stack sizes (256 KiB, or 512 KiB when the OS resolver may be called)
  instead of the platform default.
- Release profile: `opt-level = 3`, LTO, one codegen unit, `strip =
  "symbols"`, overflow checks on, debug assertions off, unwind panics (a
  long-running monitor must not abort on a worker panic). Speed is chosen over
  the last ~200 KiB because the renderer and aggregation are hot; the stripped
  Linux binary is about 1.0 MB and the Windows executable about 0.9 MB.

## 13. Deliberate limitations (v1)

- IPv4 only; ICMP echo only; up to eight independent tabs per process. Tabs
  are separate monitors, not a combined overview.
- No disk-backed graph beyond the in-memory retention; older ticks exist only
  in an explicitly recorded file (if one was requested).
- Memory retention is up to 7 days with a hard 96 MiB per-host cap, so faster
  cadences (250 ms and below) retain less than 7 days.
- Host entry is ASCII-only (no IME), capped at 253 bytes, and there is no
  window drag-and-drop; a `.mtrg` path still replays from the command line.
- RTT resolution is 0.1 ms (tenths of a millisecond), saturating at 6553.4 ms.
- Local time is computed per displayed timestamp.
- Reverse DNS may be unavailable; the UI falls back to IP addresses.

## 14. Open decisions

- Whether to add a Windows version-info resource (the application icon is
  already embedded optionally via `windres` in `scripts/build.sh`).
- Whether reverse DNS and ASN lookups should be on by default for
  privacy-sensitive users (currently on; `--no-rdns` exists).
