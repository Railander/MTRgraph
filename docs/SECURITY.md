# MTRgraph — Security notes

This file is the working security model behind `PURPOSE.md` §9–10. It is
review material, not a marketing claim. Every item has a corresponding test or
review checklist item where practical.

## 1. Boundaries

| Boundary | Trust | Controls |
|---|---|---|
| ICMP replies from the network | untrusted | strict type/length/id/seq/token checks; bounded reads; no payload interpretation beyond the echo token |
| DNS answers (A/AAAA/PTR/TXT) | untrusted data | validate addresses; PTR/ASN output stripped of control characters; never used for authorization |
| WHOIS responses (TCP:43, explicit user click only) | untrusted | 5 s deadline, 64 KiB / 400 lines / 200 chars-per-line caps, at most one validated `refer:` hop, control/bidi stripped |
| `.mtrg` files | untrusted | magic/version/length/CRC and timestamp validation; bounded allocations; read-only replay |
| Screenshot output path | user-controlled | `create_new`; cannot alias a replay/history file; failed writes are surfaced |
| Win32 / X11 API surface | trusted OS | validated pointers/lengths, owned buffers, `#[repr(C)]` types |
| Kernel ICMP sockets | trusted OS | no raw sockets, no elevation, capability-free |
| History file path | user-controlled, explicit only | no default history path; `create_new`; missing parent or existing path degrades to memory-only |
| UI state file | automatic, user-owned | fixed roaming-config path; 64 KiB and eight-tab caps; hosts revalidated; no measurements; temp-file replace |

Out of scope: compromised kernel, admin/root attacker, physical access,
malicious Rust toolchain, and ICMP being used to attack someone else (the
target is user-chosen; the tool does not scan).

## 2. Privilege and attack surface

- **Windows**: `IcmpSendEcho` (IPv4) and `Icmp6CreateFile`/`Icmp6SendEcho2`
  (IPv6) from `iphlpapi.dll` require no administrator rights and create no
  listening socket. The GUI uses `user32`/`gdi32` (including `CF_UNICODETEXT`
  clipboard writes on explicit click/menu copy). No service, driver, firewall
  rule, registry write, or UAC prompt.
- **Linux**: `SOCK_DGRAM` `IPPROTO_ICMP` / `IPPROTO_ICMPV6` ping sockets require
  the user's group to be inside `net.ipv4.ping_group_range`. The program never
  invokes `setuid`, `setcap`, `sudo`, raw sockets, or `AF_PACKET`. If the kernel
  refuses, the error names the sysctl and exits; no privilege escalation path
  exists.
- **No dynamic code**: the only dynamic library load permitted is the fixed
  `libX11.so.6` in Linux GUI mode; it is resolved by symbol table, never by a
  user-controlled path. Do not add a general plugin loader or `Command`.
- **No inbound network**: the tool opens no listening sockets. Outbound traffic
  is limited to ICMP/ICMPv6 echo datagrams to the user's probe targets,
  standard forward/reverse/ASN DNS queries (unless `--no-rdns`), and on-demand
  TCP port 43 WHOIS queries triggered explicitly by right-clicking a hop.
- **No implicit monitoring data.** Without an explicit `--history` or
  `--screenshot`, no monitoring data file is created. There is no default
  history path or writer thread. A normal GUI run writes only
  `ui-state.conf` (settings including preferred IP protocol, window size,
  validated tab targets, and each tab's selected hop, sampling interval,
  packet size, DSCP, and MTR view) in the roaming configuration directory; it
  contains no ticks, RTTs, routes, loss, or history. GUI host entry is
  ASCII-only (including `:` for IPv6 literals) and capped at eight tabs; each
  tab's resources are bounded independently.

## 3. ICMP input validation

Linux path (see `ARCHITECTURE.md` §4):

- Receive buffer is fixed (4096 bytes to accommodate up to 1472-byte ICMP
  payloads); `recvmsg` truncation is detected via `MSG_TRUNC` and the packet is
  ignored.
- Echo reply: type 0 (ICMPv4) or 129 (ICMPv6), code 0, length ≥ 8 + token
  length, identifier equals the socket's kernel-assigned id, sequence equals
  the expected sequence, token equals the per-probe token. Source address is
  recorded only after these checks.
- Error queue: require an `IP_RECVERR` (`IPPROTO_IP`) or `IPV6_RECVERR`
  (`IPPROTO_IPV6`) control message; parse `sock_extended_err` and the following
  `sockaddr_in` / `sockaddr_in6`; match the quoted packet's sequence; ignore
  stale or malformed entries. The router address comes from the control data,
  not from the outer source.
- Unexpected packets and errors are dropped without logging per packet (no
  log flooding).
- Sequence wrap is handled by only accepting the current expected value;
  stale entries are drained before each send.

Windows path:

- `IcmpSendEcho` owns reply parsing; still validate the returned `DataSize`
  and payload token before accepting a reply. Check `Status` against the
  documented set; unknown statuses are unreachable with no RTT.
- Elapsed RTT is measured with a monotonic `Instant` around `IcmpSendEcho` in
  tenths of a millisecond (`0.1 ms`) and saturated at `u16::MAX - 1`
  (`6553.4 ms`).
- Handles are closed with `IcmpCloseHandle`; no handle is shared across
  threads.

## 4. File parsing

The reader is the larger attack surface. Rules:

- Open read-only. Reject files >4 GiB before mapping/allocating. Reject paths
  that are not regular files (FIFOs, sockets, devices, directories) before
  opening them, so a hostile path cannot block replay.
- Validate the 128-byte header completely, including reserved bytes. Reject a
  header target containing control characters; non-ASCII display names remain
  valid data.
- For each block: magic, kind, hop count, exact payload length for the kind,
  payload length ≤2048, CRC. Compute CRC over the same bytes the writer used.
- Validate timestamps across block kinds: ticks must strictly increase; ROUTE,
  INTERVAL, and END blocks may match the high-water mark or trail it by at
  most 1 ms. A violation is treated as a truncated tail at that block.
- All allocations are based on validated counts (`max_hops ≤ 64`, ticks
  capped by retention/interval and a hard 1,000,000-tick ceiling), never on a
  raw file length.
- Stop at the first invalid block; keep prior data. Report the offset but
  never include raw file contents in UI/error text (only sizes and offsets).
- Replay never writes to the source.
- Screenshots use `create_new`, so they cannot truncate or alias a replay
  source, history file, or any other existing path. The failure is recorded
  in `screenshot_result()` and makes the run fail; it is never treated as a
  successful capture.
- Route addresses and target strings are display data; control characters are
  replaced before drawing. The target is not used in a path.
- User-supplied history and screenshot paths are displayed in status and
  error output with control characters replaced and the field bounded, so a
  path containing a newline cannot split or forge a machine-greppable line.
  The operating system still receives the exact path the user supplied.
- Host entry is a text field, not a shell or URL parser: it accepts ASCII
  letters, digits, `.`, `-`, `_`, and `:` (for IPv6 literals) only, rejects
  spaces/control characters, caps at 253 bytes, and calls the same
  `cli::validate_target` as the command line. IME and non-ASCII composition are
  unsupported, so there is no hidden Unicode input path. GUI tabs are capped at
  eight.
- The UI state file is untrusted input. The loader requires a regular file,
  a 64 KiB maximum, UTF-8 text, and the exact `mtrg-ui-state 1` header. It
  parses bounded integers/floats, clamps ranges, ignores unknown keys, and
  revalidates every stored host with `cli::validate_target` before use.
  At most eight tabs are accepted and `active_tab` is clamped. The writer
  revalidates hosts, caps the file, and replaces it atomically. The file is
  never fed to the engine, history parser, or replay loader.
- A fuzz test mutates valid files at every offset/length and asserts no panic
  and bounded runtime; a synthetic corrupt-header test covers each field.

## 5. Memory and arithmetic safety

- Both crate roots (`src/lib.rs` and `src/main.rs`) deny `unsafe_code`; the
  library re-allows it only in the allowlisted OS modules.
  `scripts/check-unsafe.sh` fails if an unsafe block lacks a `SAFETY:` comment
  or appears elsewhere.
- No `mem::transmute` of untrusted bytes. Parsing is explicit integer reads.
- Bounds-checked slices; no `get_unchecked`.
- Checked/saturating arithmetic for timestamps, bucket indices, file offsets,
  and counters. Release builds keep `overflow-checks = true`.
- Ring, history queue, DNS cache, PTR queue, file size, and replay ticks all
  have hard caps. The packed timeline is capped at 96 MiB per host (76 B/tick
  at 30 hops, 144 B/tick at 64) and the GUI at eight tabs, so the worst-case
  live set is bounded at eight independent rings. A disk stall stops recording
  instead of growing memory.
- Each monitor's reverse DNS and ASN lookup each use one worker with a bounded
  request queue (64) and cache (1024); a blocked resolver cannot grow a thread
  per lookup.
- No `unwrap`/`expect` on I/O, DNS, locks, or parsed data. Lock poisoning is
  recovered. Worker panics are caught and reported.
- UI event storms (mouse, keys, resize) cannot allocate unbounded state; the
  tooltip/help/scroll state is fixed-size.

## 6. Process and data hygiene

- No shell, no `Command`, no temp executables, no environment dumping.
- The process reads no configuration files other than its own `ui-state.conf`
  and requires no secrets. It writes the settings/tab state file on normal GUI
  runs, plus an explicitly chosen history file and screenshot. Headless,
  replay, demo, and screenshot runs write neither state nor history unless
  history was explicitly requested.
- Explicit paths are honored only for the user's own invocation; files inherit
  the user's permissions. The automatic state file lives under the roaming
  per-user configuration directory and contains only interface settings, the
  window size, host targets, hop selections, per-tab intervals, and MTR views, never session measurements. On a domain
  profile, roaming AppData may sync that file between machines; it is not
  session data and can be deleted at any time. There is no automatic per-user
  data location for sessions because recording is opt-in.
- No telemetry, update check, crash upload, or cloud sync.
- `--no-rdns` disables PTR and ASN lookups; `--no-save` remains accepted and
  forces memory-only mode (the default). The help text states that traceroute
  inherently reveals hop addresses to the destination network.
- Logs and UI errors include target, addresses, sizes, and OS error numbers —
  never packet payloads or file contents.

## 7. Supply chain and build

- `[dependencies]`, `[dev-dependencies]`, `[build-dependencies]` are empty.
  `cargo tree` must print only `mtrg`.
- No `build.rs`, no procedural macros, no generated code at build time, no
  network access during the build.
- `Cargo.lock` is committed. Builds use `--locked`.
- The root `NOTICE` records the absence of third-party code dependencies and
  the embedded Monaspace-derived vector glyph outlines; no other third-party
  assets are shipped. Font provenance and the full license text live in
  `assets/fonts/`.
- Windows import table is checked for system DLLs only. The release binary is
  expected to import exactly: `bcryptprimitives.dll`, `bcrypt.dll`,
  `GDI32.dll`, `IPHLPAPI.DLL`, `KERNEL32.dll`, `msvcrt.dll`, `ntdll.dll`,
  `api-ms-win-core-synch-l1-2-0.dll`, `USER32.dll`, `WS2_32.dll`. No bundled
  MinGW DLLs such as `libgcc_s_seh-1.dll`; the GNU target must use the static
  runtime.
- Linux `ldd` must not list libX11; GUI mode loads it with `dlopen` and
  headless mode never touches it.
- CI (`.github/workflows/ci.yml`) runs the documented gates: format, clippy,
  tests, release build, the unsafe audit, `cargo tree` and `build.rs` checks on
  Linux, plus the clippy/build and import-table checks for the Windows GNU
  cross-build. CI jobs use read-only repository permissions and no secrets.
  Tag pushes (`v*`) trigger `.github/workflows/release.yml`, which reruns the
  same gates before publishing the portable Windows `.exe` assets and
  `SHA256SUMS.txt` using the job-scoped `GITHUB_TOKEN` (`contents: write`).

## 8. Review checklist (every PR touching OS/file/UI code)

1. Does the change add `unsafe`? Is it in an allowlisted module, with a
   `SAFETY:` comment naming all invariants (pointer validity, length, lifetime,
   alignment, thread ownership)?
2. Can any length, offset, count, or timestamp from the network/file reach an
   allocation, index, or arithmetic operation without a bound check?
3. Can a malformed reply/file make the UI draw out of bounds, allocate
   unbounded memory, or panic?
4. Can a worker panic, lock poison, DNS hang, disk stall, or full channel
   block the scheduler, collector, or UI? What is the degraded state?
5. Does a new file write (history, screenshot) use `create_new` and require an
   explicit user path? Is recording off by default? Is replay read-only? Is a
   failed screenshot surfaced as an error?
6. Does the change introduce a new dynamic library, subprocess, network
   listener, or privilege request? (It must not, without a PURPOSE.md change.)
7. Are error messages free of raw untrusted bytes and secrets?
8. Are performance caps still respected (packet rate, redraw rate, queue
   sizes, 96 MiB per-host ring, eight-tab limit, history size)?
9. Does tab shutdown stop every monitor concurrently under one bounded budget
   instead of multiplying the wait by the tab count?
10. Do tests cover the new boundary (fuzz/corruption/oversize/permission
    failure), not just the happy path?

## 9. Known residual risks

- ICMP error semantics vary by router and NAT. A hostile path can spoof
  replies; the sequence/token checks make blind spoofing harder but a
  man-in-the-middle can still lie. Traceroute data is diagnostic, not
  authenticated.
- Reverse DNS and ASN lookups can reveal the monitored addresses to the
  resolver and to Team Cymru. Users who care can pass `--no-rdns`, which
  disables both. Each monitor has one bounded PTR worker and one bounded ASN
  worker; a hostile resolver can stall names but not grow threads, and
  monitoring/UI continue. Private, loopback, link-local, CGNAT, documentation,
  benchmark, multicast, and reserved IPv4 responders are never sent to Team
  Cymru; monitoring and PTR lookups still cover those hops.
- Multiple tabs multiply resource use: each host can hold up to 96 MiB of
  packed tick data, and eight 64-hop/7-day tabs are projected at roughly
  700–780 MB of process memory. Eight is the hard safety bound; closing tabs
  releases their rings and stopping them is bounded by one shared ~2 s worker
  budget.
- Target DNS resolution is one thread per monitor with no portable OS timeout.
  Closing a tab signals cooperative stop and wakes retry sleeps, so repeated
  add/close cycles do not accumulate active resolver loops; a lookup already
  blocked in the OS resolver can outlive the closed tab until it returns. A
  blackholed resolver still leaves that monitor in `RESOLVING`; process exit
  and the headless duration error path still work, and no automatic retry
  starts while a lookup is blocked.
- ICMP error-queue messages quote only the 8-byte ICMP header, so the random
  echo token cannot be validated for TTL-exceeded/unreachable replies;
  identifier and sequence checks remain the defense there.
- Automated CI runs on Linux (with Windows cross-compilation and clippy);
  native Windows runtime behavior (live ICMP tracing, DPI/resize, close) is
  verified manually on Windows rather than in CI, since Wine is only a UI smoke
  environment.
- X11 has no isolation between clients; the GUI trusts the display server.
  This is inherent to X11 and outside the tool's boundary.
- Windows GUI runs in the user's session; a compromised user account can read
  any explicitly recorded session files. Full-disk encryption is the
  appropriate mitigation. With no `--history`, there is no session file.
- The 0.1 ms RTT format stores tenths of a millisecond in `u16` (saturating
  at 6553.4 ms); this is a precision/range choice, not a security issue.
