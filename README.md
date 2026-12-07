<div align="center">

<img src="assets/icon.svg" alt="MTRgraph icon" width="72" height="72" />

# MTRgraph

**A fast, zero-dependency, native per-hop latency and packet-loss monitor.**

[![CI](https://img.shields.io/badge/Rust-1.85%2B-informational)](rust-toolchain.toml)
[![Dependencies](https://img.shields.io/badge/dependencies-0-brightgreen)](Cargo.toml)
[![Platforms](https://img.shields.io/badge/platforms-Windows%20%7C%20Linux-blue)](#build)
[![License: GPL v2](https://img.shields.io/badge/license-GPLv2-blue.svg)](LICENSE)

Continuously probe every hop to up to eight hosts and inspect latency, packet loss, and route changes over time — in a single ~1 MB portable binary with no runtime, no installer, no elevation, and no telemetry.

<br />

![MTRgraph dark mode — demo session at 1280×820](docs/screenshot.png)

</div>

---

## Highlights

- **Per-hop timeline graphs & focus-window stats** — Live latency waveforms, red loss bands spanning between replies, dashed route-change markers, and an on-demand focus zoom pane (`ZOOM`) that opens when you drag-select a region on the main graph and recalculates the MTR table strictly over that brushed window (`FOCUS`). When no focus region is selected, the zoom pane collapses completely so the mini-MTR table gets the full height.
- **Classic MTR table, ECMP, click-to-copy & WHOIS** — Live statistics (`Sent`, `LostP`, `Lost%`, `Avg`, `Min`, `Max`, `StDev`, `Jitter`) with reverse DNS and origin ASN lookup. Click any IP, PTR, or ASN in either the mini-MTR or full-MTR view to copy it to the clipboard with a brief highlight pulse; right-click any hop row for copy/export actions or an inline WHOIS lookup. Multipath (ECMP) hops keep a stable primary address with a hoverable `+N` alternate counter, and the full-window **MTR** view stacks every responder on its own row like `mtr`.
- **Dual-stack IPv4 & IPv6 + configurable probe payload & DSCP** — Full unprivileged IPv4 and IPv6 probing (`Auto`, `IPv4`, or `IPv6` in Settings or `--ip-version`), inline header controls for ICMP payload size (`16–1472 B`) and DSCP/ToS (`0–63`) alongside the sampling interval.
- **Multi-host tabs** — Run up to eight independent targets in one process with drag-to-reorder tabs, per-tab sampling intervals, packet size, DSCP, MTR toggle, and zoom/scrollback state.
- **Up to 7 days in RAM, zero disk writes by default** — Packed in-memory ring (`16 + 2 × max_hops` bytes per tick, hard-capped at 96 MiB per host). Scroll back and zoom from 1 minute to 7 days with exact hover readouts.
- **Opt-in append-only `.mtrg` recordings** — Pass `--history <path>` to record CRC-32–protected blocks that survive crashes and reopen read-only via `--replay` without sending a single packet.
- **Unprivileged on Windows & Linux** — Uses Win32 `IcmpSendEcho` / `Icmp6SendEcho2` on Windows (no admin, no UAC, no driver, no service, no raw sockets) and unprivileged `SOCK_DGRAM` ICMP/ICMPv6 ping sockets on Linux.
- **Zero third-party crates** — Empty `[dependencies]`, no `build.rs`, no proc macros, and a pure software renderer with embedded vector glyph outlines (ASCII + Brazilian Portuguese).
- **Dark & light themes, EN & PT-BR** — Dark mode by default, first-class light mode, English and Brazilian Portuguese UI, integer UI scaling (`1×` / `2×`), and headless CLI mode for servers and automation.

---

## Quick Start

```sh
mtrg                                                      # Open host launcher (or restore saved tabs)
mtrg example.com                                          # Monitor a single host
mtrg 192.0.2.10 --interval-ms 500 --max-hops 20           # Custom cadence and hop limit
mtrg example.com --history session.mtrg                   # Record an append-only .mtrg capture
mtrg --replay session.mtrg                                # Inspect a capture offline (read-only)
mtrg example.com --headless --duration-secs 60            # Headless terminal mode
mtrg --demo                                               # Deterministic 12-hop synthetic demo
```

**Windows:** Download `MTRgraph-windows-x86_64.exe` from [GitHub Releases](https://github.com/Railander/MTRgraph/releases) and double-click it — no installer, no runtime DLLs, and no console window flash (it is linked as a Windows GUI-subsystem binary). Language (English / Brazilian Portuguese) and theme (dark / light) can be switched at any time in Settings. Launching from a terminal still attaches to the parent console for `--headless`, `--help`, and `--version`. Passing or dropping a `.mtrg` file onto the executable opens it in replay mode.

**Linux:** Runs under X11 or XWayland (`libX11.so.6` is loaded dynamically only in GUI mode; `--headless` requires no X11 libraries at all).

---

## Controls

### Keyboard

| Key | Action |
|---|---|
| `Space` | Pause / resume probing |
| `1` – `6` | Select timeframe (`1m` / `5m` / `1h` / `6h` / `24h` / `7d`) |
| `R` | Reset both graphs to the last selected timeframe at the live edge |
| `T` | Toggle dark / light theme |
| `+` / `-` | Step the active tab's sampling interval |
| `↑` / `↓` | Move selected hop in the table and focus its graph |
| `Enter` | Focus the new-host field, or start monitoring when focused |
| `W` | Close the current tab |
| `F1` | Toggle help overlay |
| `Esc` | Clear the host field when focused, dismiss overlays, or close window |

### Mouse

| Input | Action |
|---|---|
| **Wheel (main graph)** | Zoom timeline (`1.25×`); live views stay pinned to now, panned views zoom around the cursor |
| **Wheel (zoomed graph)** | Zoom around the cursor inside the active focus window |
| **Left-drag (main graph)** | Brush-select a focus region (opens the zoom pane and updates table stats to that window); plain click or `Reset` collapses it back out |
| **Right-drag (main graph)** | Pan through scrollback history (panning back to the right edge resumes live follow) |
| **Click IP / PTR / ASN** | Copy that cell's value to the clipboard with a brief highlight halo (works in both mini-MTR and full-MTR views) |
| **Click table row** | Focus a single hop's full latency scale; click again to return to all hops |
| **Right-click table row** | Open hop context menu (Copy IP/PTR/ASN/row/full table, WHOIS lookup, Focus/Show all hops) |
| **Packet size & DSCP pills** | Click to type or scroll the mouse wheel over `[16 B]` / `[DSCP 0]` left of the interval arrows |
| **Drag pane dividers** | Resize graph/table splits (intersection drags both axes at once) |
| **Drag tab** | Reorder tabs in the strip |
| **MTR button** | Toggle full-window classic MTR table for the active tab |
| **Sliders icon** | Open settings (font size `8–32 px`, UI scale, dark/light theme, IP protocol `Auto/IPv4/IPv6`, language, restore defaults) |

---

## CLI Options

| Option | Meaning |
|---|---|
| `--interval-ms <100..10000>` | Sampling interval in ms (default `1000`) |
| `--timeout-ms <50..10000>` | Probe timeout in ms (default `min(1000, interval)`) |
| `--max-hops <1..64>` | Maximum TTL to probe (default `30`) |
| `--packet-size <16..1472>` | ICMP echo payload size in bytes (default `16`) |
| `--dscp <0..63>` | IP DSCP value encoded into `IP_TOS` / `IPV6_TCLASS` (default `0`) |
| `--ip-version <auto\|ipv4\|ipv6>` | Preferred IP protocol family (default `auto`) |
| `--retain-hours <1..168>` | In-memory scrollback retention in hours (default `168` / 7 days) |
| `--history <PATH>` | Record the initial tab to a new `.mtrg` file (create-new; never overwrites) |
| `--no-save` | Explicitly force memory-only mode (the default) |
| `--history-max-mb <16..4096>` | Maximum history file size in MiB (default `512`) |
| `--no-rdns` | Disable reverse-DNS (PTR) and origin-ASN lookups |
| `--headless` | Run without a GUI window and print compact status lines to stdout |
| `--duration-secs <N>` | Exit cleanly after `N` seconds |
| `--replay <FILE>` | Open a recorded `.mtrg` session read-only (no packets sent) |
| `--demo` | Run a deterministic synthetic 12-hop session |
| `--theme <dark\|light>` | UI theme (default: saved setting, else `dark`, or `light` with `default-light`) |
| `--lang <en\|ptbr>` | UI language (default: saved setting, else `en`, or `ptbr` with `default-ptbr`) |
| `--ui-scale <1\|2>` | Integer UI scale (default: saved setting, else `1`) |
| `--screenshot <PATH>` | Render one binary P6 PPM frame after `--exit-after-ms` and exit (create-new) |
| `--exit-after-ms <N>` | GUI auto-exit / screenshot deadline in ms (default `1500` with `--screenshot`) |
| `--help`, `--version` | Print usage or version and exit |

**Exit codes:** `0` clean completion · `1` runtime error · `2` usage or validation error.

### Headless Output

`--headless` prints one startup line, compact periodic status lines (at most once per second), and a final summary on `SIGINT`/`SIGTERM` or `--duration-secs`:

```text
mtrg: target=demo resolved=192.0.2.12 transport=DEMO state=LIVE interval_ms=1000 max_hops=30 history=not recording
state=LIVE ticks=600 active=12 target_loss=20.0% last=26.4ms avg=27.0ms history=off resolution_error=none
final: state=STOPPED ticks=600 active=12 span=00:09:59 target_loss=20.0% last=26.4ms avg=27.0ms history=off path=not recording resolution_error=none
```

---

## Build

Requires **Rust 1.85+** (edition 2024). There are no crate dependencies, so offline builds work out of the box once the toolchain is installed.

### Native build

```sh
cargo build --release --locked
./target/release/mtrg --help
```

### Cross-compile for Windows (from Linux)

Requires MinGW-w64 (`x86_64-w64-mingw32-gcc`) and the GNU Rust target:

```sh
rustup target add x86_64-pc-windows-gnu
cargo build --release --locked --target x86_64-pc-windows-gnu
# Output: target/x86_64-pc-windows-gnu/release/mtrg.exe
```

### Full release script (Linux + Windows)

```sh
./scripts/build.sh
# Linux:    target/release/mtrg
# Windows:  target/x86_64-pc-windows-gnu/release/mtrg.exe
```

Pass `--windows-only` to skip the native Linux build. The script links the static GNU runtime, embeds the application icon when `windres` is available, and verifies that the Windows binary uses the **Windows GUI** subsystem and imports **Windows system DLLs only** (no bundled MinGW DLLs). Default builds start in English with dark mode; optional `--features default-ptbr` and `--features default-light` are available for custom builds.

GitHub Actions (`.github/workflows/ci.yml`) runs formatting, Clippy, tests, the unsafe audit, dependency checks, and uploads the portable Windows executable as a build artifact on every push. Pushing a version tag (`v*`) triggers `.github/workflows/release.yml` to publish a GitHub Release with `MTRgraph-windows-x86_64.exe` and `SHA256SUMS.txt`.

---

## Memory, Retention & Files

### In-memory ring budget

Each retained tick uses `16 + 2 × max_hops` bytes (`76 B` at 30 hops, `144 B` at 64 hops). Every host tab has a hard **96 MiB** ring cap; effective retention is the smaller of `--retain-hours` and the byte cap:

| Max hops | 1000 ms (default) | 500 ms | 250 ms | 100 ms |
|---:|---|---|---|---|
| **30 hops** | 7 days (~43.8 MiB) | 7 days (~91.9 MiB) | ~3.8 days | ~1.5 days |
| **64 hops** | 7 days (~83.0 MiB) | ~4.0 days | ~2.0 days | ~19.4 h |

*Measured on x86-64 Linux: isolated ring RSS at 7d/1s is ~48 MB (30 hops) and ~90 MB (64 hops), plus ~10 MB process/UI overhead. Up to 8 tabs can run concurrently (~380–450 MB at 30 hops/7d, ~700–780 MB at 64 hops/7d).*

### What gets written to disk

| File | When created | Contents |
|---|---|---|
| `ui-state.conf` | Normal interactive GUI runs only | UI preferences, window size, and open tab hostnames/intervals/MTR view (`%APPDATA%\MTRgraph\ui-state.conf` on Windows; `$XDG_CONFIG_HOME/mtrg/ui-state.conf` or `~/.config/mtrg/ui-state.conf` on Linux). **Never** contains ticks, RTTs, loss, or routes. Skipped in `--demo`, `--replay`, `--screenshot`, and `--headless`. Delete to reset. |
| `<path>.mtrg` | Only with explicit `--history <path>` | Append-only, CRC-32–protected ticks, route events, and interval changes for the initial CLI tab. Opened with `create_new` (never overwrites). GUI-added tabs are always memory-only. |
| `<path>.ppm` | Only with explicit `--screenshot <path>` | Single P6 PPM frame. Opened with `create_new` (never overwrites). |

---

## Privacy & Safety

- **Minimal network footprint** — Sends only ICMP/ICMPv6 echo requests to your chosen targets, standard forward/reverse DNS queries, origin-ASN DNS TXT queries to Team Cymru (`origin.asn.cymru.com` / `origin6.asn.cymru.com`) for public router IPs only, and on-demand TCP:43 WHOIS lookups only when explicitly clicked. Pass `--no-rdns` to disable both PTR and ASN lookups. No listening sockets, no telemetry, no update checks, no cloud sync.
- **Unprivileged by design** — Windows uses `iphlpapi.dll` (`IcmpSendEcho` / `Icmp6SendEcho2`); Linux uses unprivileged `SOCK_DGRAM` ICMP/ICMPv6 sockets (`net.ipv4.ping_group_range`). Never uses raw sockets, `setuid`, capabilities, or UAC.
- **Quarantined `unsafe`** — `#![deny(unsafe_code)]` at both crate roots. `unsafe` is permitted only in five OS-boundary modules (`src/probe/{linux,windows}.rs`, `src/platform/{win32,x11,sys}.rs`), each with `SAFETY:` invariants enforced by `scripts/check-unsafe.sh`.

---

## Limitations

- **ICMP/ICMPv6 echo only** (no TCP or UDP probes).
- **0.1 ms RTT granularity** (values are tracked in tenths of a millisecond, saturating at `6553.4 ms`).
- **Up to 8 tabs per process**; launch multiple instances if you need more hosts.
- **ASCII hostnames/IPs only** in the GUI host entry field (max 253 bytes; no IME or window drag-and-drop).
- **Intermediate router ICMP rate-limiting** can show loss on a hop while the destination is unaffected; always read the target row/lane for end-to-end reachability.

---

## Development & Documentation

```sh
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test
cargo test --all-features
scripts/check-unsafe.sh
cargo tree --locked          # must list only mtrg
```

| Document | Contents |
|---|---|
| [PURPOSE.md](PURPOSE.md) | Product contract, budgets, safety & security requirements |
| [ARCHITECTURE.md](ARCHITECTURE.md) | Threading model, module map, algorithms, platform loops |
| [docs/FORMAT.md](docs/FORMAT.md) | Binary `.mtrg` v1 file specification and `ui-state.conf` format |
| [docs/SECURITY.md](docs/SECURITY.md) | Trust boundaries, threat model, import-table & fuzz invariants |
| [docs/TESTING.md](docs/TESTING.md) | Test matrix, private-display Xvfb/Wine smoke tests, benchmarks |

---

## License

MTRgraph is licensed under the **GNU General Public License, Version 2 (`GPL-2.0-only`)** — see [LICENSE](LICENSE).

Embedded vector glyph outlines (`MTRgraph Mono`, derived from Monaspace Neon) are distributed under the **SIL Open Font License, Version 1.1** — see [NOTICE](NOTICE), [assets/fonts/NOTICE.md](assets/fonts/NOTICE.md), and [assets/fonts/LICENSE-Monaspace.txt](assets/fonts/LICENSE-Monaspace.txt).
