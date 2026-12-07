# MTRgraph — Purpose

MTRgraph is a small, native, single-purpose network monitor: it continuously
traceroutes hosts (one per tab, up to eight) and draws the latency and packet
loss of every hop over time, so an operator can see *where* and *when* a
connection degraded. It is a focused diagnostic tool, not a dashboard
platform. Monitoring data is memory-only by default; an append-only history
file is written only when the user explicitly asks for one. The only automatic
file is a small settings/tab-state file that contains no measurements.

This document is the product-intent and acceptance contract: what the tool must
do and which constraints a change must preserve. Implementation, module
boundaries, algorithms, and platform mechanics live in `ARCHITECTURE.md`; the
file format is in `docs/FORMAT.md`, the security model in `docs/SECURITY.md`,
and the test matrix in `docs/TESTING.md`. A change that contradicts a
requirement here needs an explicit decision recorded here first.

## 1. What it does

- A native window opens with an empty host launcher when no target is given.
  Typing an ASCII hostname, IPv4, or IPv6 address and pressing Enter starts a
  live tab; up to eight independent host tabs can stay open.
- Each tab resolves its target (IPv4 or IPv6 according to the IP protocol
  preference) and runs a continuous ICMP/ICMPv6 traceroute: one echo per active
  hop per interval, with configurable payload size (`16..=1472 B`), DSCP
  (`0..=63`), and per-hop RTT, loss, responder, timeout, and route-change
  history.
- The window shows a scrolling per-hop latency graph and a live statistics
  table, with scrollback from one minute to seven days. An explicit history
  file can be reopened later without sending a packet.
- Headless mode provides the same monitoring for scripts, servers, and tests.

The graph is the product. A user must be able to answer three questions in
seconds:

1. **Is the target losing packets or slow right now?**
2. **Which hop is responsible, or is the loss only at routers that deprioritize
   ICMP?**
3. **When did it start and what did the path look like before and after?**

## 2. Users and jobs

- **Home / small-office operator** diagnosing a flaky WAN, VPN, or Wi-Fi link.
- **Network engineer** proving to an ISP that loss appears at a specific hop,
  with timestamps and a saved capture.
- **Support engineer** collecting evidence from a customer machine without
  installing a service, driver, or admin-level agent.
- **Automation / CI** checking that a host is reachable and a trace looks sane
  through headless mode and an explicit history file.

The tool must be trustworthy enough to leave running for a week and small
enough to hand someone as a single executable.

## 3. Product principles

1. **Diagnosis over decoration.** Every pixel either explains the network or
   helps navigate the timeline. No accounts, no cloud, no telemetry.
2. **Lookback is a first-class feature.** Live and recorded data use the same
   rendering and statistics. "What happened at 03:12?" must be as easy to
   answer as "what is happening now?".
3. **Honest data.** Never invent a sample, never silently drop a timeout, and
   never present a router's ICMP deprioritization as end-to-end packet loss.
   Losses and gaps are visible as losses and gaps.
4. **Unprivileged by default.** Windows: no admin, UAC, service, or raw
   sockets. Linux: unprivileged ICMP only. Explain the problem instead of
   asking for elevation.
5. **Boring, auditable engineering.** Zero third-party crates, a tiny unsafe
   surface with documented invariants, deterministic file formats, and tests
   for every promise in this document.
6. **Native and fast.** One process, a bounded set of monitor threads, a
   software-rendered UI, no runtime, no installer, no browser engine.
7. **Memory safety by default.** Rust code is safe Rust. `unsafe` is used only
   where an OS interface genuinely requires it, never for convenience or a
   marginal optimization, and it stays confined to documented boundary
   modules.

## 4. Required capabilities

### Monitoring

- One IPv4/IPv6 address or DNS hostname per tab, up to eight independent GUI
  tabs. Headless and replay run one target or session per invocation. Preferred
  IP protocol (`auto`, `ipv4`, `ipv6`) is configurable via `--ip-version` and
  Settings (default `auto`, with zero-packet local-route probing so IPv4-only
  hosts never stall on unroutable AAAA records).
- Continuous ICMP/ICMPv6 traceroute: one echo per active hop per interval. Hops
  are independent, so one timeout never delays another. Discover the route
  length, stop probing well beyond the target, re-expand when the target stops
  answering, and never show duplicate bands.
- Defaults: interval 1000 ms, max hops 30, timeout `min(1000 ms, interval)`,
  packet size 16 B, DSCP 0, retention 168 h (7 days). Bounds: interval
  100..10000 ms, max hops 1..=64, timeout 50..10000 ms, packet size 16..=1472 B,
  DSCP 0..=63, retention 1..=168 h.
- Record per hop per tick: timestamp, RTT in tenths of a millisecond (0.1 ms),
  responder IPv4/IPv6, timeout, unreachable, active state, and route changes.
- Reverse DNS and origin-ASN lookups for public responders are display-only,
  cached, and never block monitoring or the UI; `--no-rdns` disables them. DNS
  failure keeps the last known address, marks it stale, and retries; an address
  change is a route event, not a silent swap.
- `--demo` is a deterministic synthetic transport for UI development and tests,
  clearly labelled in the UI and history metadata.
- ECMP paths keep a stable primary responder, expose current alternates, and
  record only durable primary changes as route events.

### Graph and UI

- One horizontal band per hop on a shared auto-scaled latency axis. Plot every
  sample; where samples exceed pixels, aggregate each column (min, max, average,
  count). Loss is a red fill between the surrounding successful replies, never a
  zero-latency point or a 1 px tick; a router that never answers is "no
  response", not "0 ms". Durable route changes get a marker at the correct time.
- Scrollback with wheel zoom (live stays pinned to the newest data, a panned
  view zooms around the cursor), drag to pan, presets 1 m / 5 m / 1 h / 6 h /
  24 h / 7 d, and Reset to the last integer timeframe at the live edge. The
  focus/zoom pane is collapsed by default so the mini-MTR table takes full
  height; left-dragging on the main graph opens the zoom pane and recalculates
  the table strictly over the brushed range (`FOCUS`). Clicking the zoom pane's
  Reset button, plain-clicking the main graph, or pressing `R` clears focus and
  collapses the zoom pane back out. Wheel zoom must never freeze a live view;
  panning back stops auto-follow and returning to the right edge resumes it.
- Hover shows a crosshair and a tooltip with timestamp, RTT, and loss per visible
  hop. If the exact column has no sample, use the nearest sampled column within
  a small bounded scan and mark the timestamp approximate.
- Statistics table per hop: address/name, sent, received, loss %, last, min,
  max, average, standard deviation, jitter. Stable hop order is required;
  sorting is not. Clicking an IP, PTR, or ASN value in either mini-MTR or
  full-MTR copies it to the clipboard with a brief visual highlight halo without
  toggling hop selection; right-clicking any hop row opens a context menu with
  copy actions, full-table export, inline TCP:43 WHOIS lookup, and hop focus.
- Tab strip with each host and elapsed timer; header with pause/resume, inline
  packet-size and DSCP pills to the left of the sampling interval controls, and
  MTR toggle. Tabs can be reordered by dragging them left or right; the new
  order is restored next launch. Empty titlebar space stays draggable on the
  first click even when the fresh launcher auto-focuses the host input field.
  No separate run-state badge or persistent loss readout; headless status still
  reports ticks, active hops, target loss, last and average RTT, and history
  state.
- Pause/resume without losing history; interval, packet-size, and DSCP changes
  take effect on the next tick (intervals are recorded as metadata).
- Complete keyboard control: pause, close tab, reset, presets, theme, interval,
  help, host-field focus and submit. Every control has a visible label or help
  entry; color is never the only carrier of meaning.
- Settings offer font size, UI scale, dark/light theme, IP protocol (`Auto`,
  `IPv4`, `IPv6`), and English/Brazilian Portuguese, with a dimmed backdrop,
  header `×`, and Restore defaults beside the title. The default build starts
  in English with the dark theme; builds compiled with `--features default-ptbr`
  start in Brazilian Portuguese, and `--features default-light` starts in the
  light theme. `--lang`/`--theme` select either default. All user-visible
  strings share one bilingual table; headless output remains English.
- The MTR toggle replaces the split with a full-body classic MTR table: compact
  rows with separate `#`, `IP`, `PTR`, and `ASN` columns plus numeric
  statistics. A multipath hop keeps its number/statistics on the first responder
  row and stacks alternates beneath it. Each tab keeps its own choice; toggling
  off restores its previous graph split and view state.
- Host entry accepts ASCII hostnames, IPv4, and IPv6 literals up to 253 bytes,
  uses CLI validation, and Enter starts a live memory-only tab; clicking outside
  blurs it. Closing the last tab returns to the launcher. A no-argument GUI
  launch opens the launcher or restores the previous normal run's saved live
  tabs.
- On Windows, Explorer launch opens only the window with no console flash;
  text modes still print to the parent console.
- Integer UI scale 1 or 2 (`--ui-scale`). Default window 1280×820 at scale 1;
  minimum 900×640 at scale 1 and 1280×900 at scale 2. The statistics table spans
  the full width when narrow; resizing never loses state or crashes.
- `--exit-after-ms` is an explicit deadline (the default 1500 ms alone never
  closes an interactive window); `--screenshot` uses it.
- A GUI tab appears immediately; monitor startup failures appear in the tab
  instead of blocking creation. Headless, replay, and demo runs start eagerly.
- A normal GUI run saves changed display settings and the current live tab
  targets and restores them next launch. Only preferences, window geometry, tab
  order, and each tab's target, selected hop, interval, and MTR choice are
  stored; never measurements. Invalid values fall back to defaults; explicit
  flags/target override saved state; replay, demo, screenshot, and headless
  skip the file.
  Restore defaults resets display/timeframe/zoom/window/MTR state, keeps
  monitors running, persists the reset, and leaves per-tab intervals unchanged.

### History and replay

- History is opt-in and append-only with checksummed blocks. Only an explicit
  `--history <path>` creates a file; `--no-save` forces memory-only, an existing
  path is an error, and GUI-added tabs are always memory-only. Never overwrite.
- A crash may lose at most a few seconds and the file remains readable through
  its last valid block; normal shutdown finishes cleanly. Default cap 512 MiB
  (16..4096 MiB); at the cap, stop recording, finish the file, show a persistent
  banner, and keep monitoring in memory.
- Replay opens with `--replay`, a `.mtrg` first argument, or by dropping a file
  on the executable/shortcut. It sends no packets and never writes the source.
- In-memory scrollback retains up to 7 days or 96 MiB per host, whichever comes
  first; faster cadences retain less. Older samples need an explicit recording.
  A torn tail loads all complete blocks, reports "history truncated at …", and
  never panics.
- Recording failures degrade to memory-only with an actionable toast/indicator;
  monitoring never stops. Screenshots happen only on explicit request.

### Headless and automation

- `--headless` needs no display and prints a compact status line at most once per
  second (or once per interval when slower). A target or `--demo` is required;
  no target is a usage error (exit 2).
- `--duration-secs` exits cleanly after N seconds, finalizing history. Exit
  codes: 0 clean, 1 fatal, 2 usage. A never-resolved target at the deadline is a
  runtime error; SIGINT/SIGTERM still exits 0.
- `--screenshot` writes one valid, non-blank PPM with create-new semantics,
  never overwrites, and works without a window manager.
- `--version`, `--help`, machine-greppable errors, no interactive prompts, and
  a closed stdout is a clean stop rather than a panic.

### Platforms

- Windows 10/11 x86-64 is primary: OS ICMP facility and native GUI, with no
  admin, driver, service, UAC prompt, firewall rule, or installer.
- Linux x86-64 is supported for development and operations: unprivileged ICMP
  and X11 (XWayland included). If ping sockets are not permitted, fail with a
  clear message and the sysctl to inspect; never fall back to raw sockets or
  root.
- Headless works on both platforms with no GUI libraries loaded on Linux. All
  capabilities are compiled in; no downloads, sidecars, or runtime plugins.

## 5. Look and feel

The default view is a split window: per-hop graph on the left, statistics table
and zoomed graph on the right, tab strip above and a control header below it.
The light theme is first-class; the MTR toggle replaces the body with a
full-window classic MTR table. The selected hop band shows the full
millisecond scale; when all hops are visible each band carries its maximum as
an anchor and its responder address in the lane color. The horizontal cursor
line has a latency tag with one decimal of millisecond precision, and the
vertical line has a matching clock-time tag.
An empty launch shows a centered host launcher.
Loss is a red fill between successful replies, route changes are dashed
markers, hover exposes exact values, and status or recording errors are
transient toasts, never modal dialogs. Detailed layout and interaction rules
are in `ARCHITECTURE.md` §8 and `README.md`.

## 6. Platform support

| Platform | Status | Notes |
|---|---|---|
| Windows 10/11 x86-64 | Primary | Native GUI, no admin/UAC/service/raw sockets |
| Linux x86-64 (glibc) | Supported for test/ops | X11 GUI, unprivileged ICMP only |
| macOS | Out of scope v1 | |
| IPv6 | Out of scope v1 | |

Automated visual tests render on a private Xvfb display rather than an active
desktop session.

## 7. Engineering constraints

- **Zero third-party dependencies.** No crates, `build.rs`, proc macros,
  generated code, build-time network access, or `cc`/`cmake`/`pkg-config`;
  `cargo tree` contains only `mtrg`. System interfaces are used directly.
  Embedded fonts/constants carry provenance and licenses in `assets/`/`NOTICE`.
  Stable Rust only; no nightly features or unstable APIs.
- **One binary, up to eight independent tabs.** One process, one monitor per
  GUI tab, no shared monitoring state; the cap is a safety bound. Headless and
  replay run one target/session. No daemon, database, service, or lock files.
- **ICMP only.** Echo requests plus DNS/PTR/ASN lookups; no TCP/UDP probes,
  capture, ARP scanning, SNMP, or speed tests. Windows uses the OS ICMP helper;
  Linux uses unprivileged ping sockets. Neither uses raw sockets.

## 8. Performance budgets

Measured on x86-64 Linux in release mode; the Windows
build must meet the same budgets within 20%. Reference measurements,
methodology, and implementation rules are in `ARCHITECTURE.md` §12 and
`docs/TESTING.md` §8. The budgets include headroom for Windows and slower
machines.

| ID | Metric | Budget |
|---|---|---|
| P-1 | Idle CPU, headless, 1 s interval, 30 hops | < 0.5% of one core over 60 s |
| P-2 | Idle CPU, GUI visible, 1 s interval, 30 hops | < 2% of one core over 60 s |
| P-3 | Tick scheduling | ≥ 99% of ticks within ±50 ms of the ideal schedule over 5 min |
| P-4 | Software render, 1280×820, 30 hops, 7-day view | p95 < 8 ms per full frame |
| P-5 | View aggregation, 7 days at 1 s, 30 hops → 1600 columns | p95 < 100 ms |
| P-5b | View aggregation, 7 days at 1 s, 64 hops → 1600 columns | p95 < 250 ms |
| P-6 | Process memory, 7 days at 1 s, 30 hops | < 96 MiB RSS |
| P-7 | Process memory, 7 days at 1 s, 64 hops | < 144 MiB RSS |
| P-7a | Eight tabs, 7 days at 1 s, 30 hops | < 512 MiB RSS |
| P-7b | Eight tabs, 7 days at 1 s, 64 hops | < 896 MiB RSS |
| P-8 | History growth | ≤ 200 bytes per tick |
| P-9 | Startup to window (excluding DNS) | < 1.5 s |
| P-10 | Clean shutdown, all tabs concurrent | < 3 s total |
| P-11 | Packet load | Exactly one echo per active hop per interval per monitored tab; no retries within a tick |
| P-12 | UI input to repaint | < 50 ms at 1280×820 |

## 9. Safety requirements

Safety means memory safety, arithmetic safety, and freedom from hangs and
resource exhaustion.

- **S-1 Unsafe only when required.** `#![deny(unsafe_code)]` at the crate root.
  Safe Rust is the default; `unsafe` is allowed only where an OS boundary
  genuinely requires it, each such module has a justification, and every block
  carries a `SAFETY:` comment naming its invariants.
- **S-2 Validated boundaries.** No mutable statics; shutdown/signal state uses
  atomics. FFI types, pointers, lengths, and lifetimes are validated at every
  call.
- **S-3 Hostile input is data.** Network and file input is parsed with checked
  slicing and length/range checks. Malformed input is ignored or truncated,
  never a panic, allocation blow-up, or out-of-bounds read.
- **S-4 Overflow-safe arithmetic.** Timestamps, counts, and offsets use
  checked/saturating operations; release builds keep overflow checks.
- **S-5 Everything is bounded.** Queues, rings, caches, tabs, history files,
  resolver state, and replay allocations all have hard caps derived from
  validated limits.
- **S-6 Failures are contained.** Worker panics are caught, logged, and surfaced
  as degraded state; lock poisoning is recovered. No `unwrap`/`expect` on
  external input, I/O, or locks. Panics are reserved for proven internal
  invariants, and the UI never blocks on an unbounded operation.
- **S-7 Shutdown is deterministic.** Stop flag, wake workers, join within the
  probe timeout, finish requested history. All tabs stop concurrently under one
  worker budget, and best-effort DNS may be abandoned.

## 10. Security requirements

Assets: the user's machine, network metadata, and recorded-session integrity.
Adversaries: a malicious or broken network path (crafted ICMP, spoofed replies,
DNS answers), a malicious `.mtrg` file, and a local unprivileged attacker on the
same account. Out of scope: kernel compromise, root/admin attackers, physical
access, and running untrusted code with elevated privileges.

- **SEC-1 No elevation.** Windows never requests admin/UAC or uses raw sockets;
  Linux never uses setuid, capabilities, root, or raw sockets. Permission
  problems are errors with a remedy, not escalation.
- **SEC-2 No ambient authority.** No shell-outs, external programs, dynamic
  code loading (except the fixed X11 library on Linux), listeners, remote
  control, or telemetry.
- **SEC-3 Validate ICMP.** Check source, type/code, minimum lengths,
  identifier/sequence, and the per-probe token. Ignore unexpected packets;
  never trust payload size or embedded headers; cap receive buffers.
- **SEC-4 DNS is data, not authority.** Validate target names (ASCII, ≤253
  bytes, no controls, no URLs, no leading `-`). Resolved addresses are recorded
  and displayed; a DNS change grants no privileges. PTR text is display-only
  with control characters stripped.
- **SEC-5 File safety.** History and screenshots use explicit paths and
  create-new semantics; there is no automatic history path. The settings/tab
  file is the only automatic disk output, contains no measurements, is bounded
  and validated, and is replaced without clobbering a good copy. Replay is
  read-only. Validate magic, version, lengths, checksums, hop counts, and
  timestamps; cap loaded ticks.
- **SEC-6 No secrets.** No credentials, environment dumps, or payload contents.
  Logs contain only target, addresses, errors, and paths.
- **SEC-7 Local-only.** Session data is written only on explicit request, stays
  where the user puts it, and is never uploaded, synced, or reported.
- **SEC-8 Supply chain.** Empty dependency graph, committed lockfile, locked
  builds, no build scripts, no vendored binaries; CI verifies the dependency
  tree and the Windows import table.
- **SEC-9 Least surprise.** No automatic overwrite, delete, or system
  configuration change; history is append-only while recording.
- **SEC-10 Resource DoS.** Enforce interval, hop, tab, memory, disk, DNS-cache,
  and file-block bounds before allocating or parsing.

## 11. Reliability and data integrity

- History is append-only, self-describing, and checksummed; a torn tail is
  discarded on load.
- Wall-clock time is for display; cadence follows a monotonic clock. Backward
  jumps are clamped forward and recorded so the graph stays monotonic.
- Recording failure degrades to memory-only with an actionable banner.
- DNS failure keeps the last known address, exposes stale state, and retries
  periodically.
- Probe failures are data: timeout, unreachable, and no-response are recorded
  and displayed exactly as observed.
- One failed worker never exits the app. Fatal errors are reserved for invalid
  CLI input, inability to create the UI/transport, or an unrecoverable
  main-thread failure.

## 12. Privacy

MTRgraph reveals the target and intermediate hop addresses to the destination
network; that is inherent to traceroute. The UI and docs must make this
obvious. The tool contacts only the target's DNS resolver, the reverse-DNS
resolver, Team Cymru's origin-ASN DNS service (public responders only, while
reverse lookups are enabled), and the monitored address. Session files contain
those addresses, timings, and the target name; they are written only on explicit
`--history`, use the user's default permissions, and never leave the machine
automatically. `--no-rdns` removes reverse and ASN lookups; `--no-save` forces
memory-only. The settings/tab file contains no measurements. See
`docs/SECURITY.md` for the full model.

## 13. Testing and acceptance

The authoritative test matrix is `docs/TESTING.md`. Acceptance requires the
relevant checks to pass with raw output reported, never summary-only claims.

- **Unit and integration (Linux, no external network):** history
  round-trip/corruption, ICMP parsing/fuzz, statistics, timeline aggregation and
  eviction, CLI validation, time formatting, headless end-to-end, and headless
  canvas rendering at the reference sizes with non-blank/theme/loss assertions
  and event-storm safety.
- **Performance (release):** frame p95, 7-day aggregation, pan reuse, history
  throughput, ring accounting, and replay peak.
- **Platform verification:** Linux native/headless/Xvfb screenshots; Windows
  cross-build, no-console subsystem and system-DLL-only import checks, Wine UI
  smoke checks on Linux, and manual runtime verification on native Windows for
  releases.
- **Quality gates:** formatting, clippy with warnings denied on both targets,
  debug and release tests, release build with the committed lockfile, unsafe
  audit, empty dependency tree, and no build script.

## 14. Non-goals (v1)

- IPv6, ICMP extensions, MPLS, AS-path or geo-IP enrichment.
- TCP/UDP/HTTP probes, speed tests, jitter buffers, DNS monitoring, SNMP.
- Alerting, system tray, background service, autostart.
- Packet capture, payload inspection, PCAP files.
- Installer, code signing, auto-update, cloud sync, mobile/web UI.
- Plugins, scripting, configuration database.
- macOS, BSD, 32-bit Windows, or ARM builds (the design should not preclude
  them).

## 15. Success criteria

A release is successful when:

1. On Windows, a non-admin user double-clicks the executable, sees the empty
   launcher without a console flash, types a hostname/IPv4, presses Enter, and
   sees a live per-hop graph within two seconds. Eight independent tabs work,
   and a 7-day/1-second session stays within budget. No monitoring file or
   screenshot is created unless requested; settings/tab state is the only
   automatic output.
2. On Linux, the same binary (rebuilt natively) does the same under X11, and
   `--headless` works with no display.
3. A file recorded with explicit `--history` reopens later with the same loss
   window at the same timestamp, and graph and table agree.
4. The tool never requires elevation, installs nothing, phones home, and keeps
   an empty dependency graph.
5. All quality gates and platform smoke tests pass inside the budgets in
   Section 8.

## 16. Future (explicitly not v1)

- A combined multi-host overview that overlays data from several tabs.
- More than eight tabs (the v1 cap is a safety bound).
- IME/non-ASCII host entry and window drag-and-drop for `.mtrg` files.
- Disk-backed scrollback beyond the in-memory window.
- IPv6 via the platform ICMPv6 facilities.
- Alert rules with desktop notifications and threshold markers.
- TCP SYN / UDP probes for paths that filter ICMP.
- Signed Windows builds, version-info resource, and an installer.
- PNG/SVG snapshots and session merging.

Any of these must preserve the constraints above: zero crates, no elevation,
bounded resources, and an auditable unsafe surface.
