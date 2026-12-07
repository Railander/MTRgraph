# MTRgraph history format (`.mtrg`), version 3

The history file is a small append-only binary log designed to be written by
one process, read by the same process later, and recovered after a crash. It
is deliberately boring: fixed little-endian fields, a magic marker, a length,
a sequence number, and a CRC-32 per block. There is no compression and no
frame that depends on a later frame.

The format is independent of the in-memory retention window. `--retain-hours`
(1–168, default 168) controls only the packed RAM ring used for the live graph;
a history file contains every tick written until the file cap or shutdown.
There is no default history file or history state directory: a `.mtrg` file
exists only when the user passes an explicit `--history` path. The separate
UI state file (§7) stores settings and tab targets, never ticks.

All integers are little-endian. All offsets are in bytes. "u16/u32/u64" mean
unsigned integers; `NO_REPLY = 0xFFFF`.

## 1. File header (128 bytes)

| Offset | Size | Field | Value / meaning |
|---:|---:|---|---|
| 0x00 | 8 | magic | `4D 54 52 47 76 31 00 00` (`MTRGv1\0\0`) |
| 0x08 | 2 | version | `3` (0.1 ms RTT tenths + dual-stack IPv4/IPv6 routes; readers also accept legacy `1` whole-ms and `2` IPv4-only files) |
| 0x0A | 2 | header_len | `128` |
| 0x0C | 1 | max_hops | 1..=64 |
| 0x0D | 1 | flags | bit 0: demo session; all other bits 0 |
| 0x0E | 4 | initial_interval_ms | 100..=10000 |
| 0x12 | 8 | created_unix_ms | wall clock at file creation |
| 0x1A | 1 | target_len | 0..=63 |
| 0x1B | 63 | target | UTF-8 hostname/IP, NUL padded |
| 0x5A | 32 | reserved | all zero |
| 0x7A | 6 | padding | all zero |

A reader must reject a file whose magic, version, header length, `max_hops`,
`initial_interval_ms`, `target_len`, or reserved/padding bytes are invalid.
`target` must be valid UTF-8 and free of control characters, Unicode bidi
controls, and line/paragraph separators; a non-ASCII target is legal to display
but MTRgraph itself only writes validated hostnames.

## 2. Block header (16 bytes)

| Offset | Size | Field | Value / meaning |
|---:|---:|---|---|
| 0x00 | 4 | magic | `4D 42 30 31` (`MB01`) |
| 0x04 | 1 | kind | 1 tick, 2 route, 3 interval, 4 end |
| 0x05 | 1 | hop_count | depends on kind |
| 0x06 | 2 | payload_len | 0..=2048 (covers 64 IPv6 hops in a v3 ROUTE block) |
| 0x08 | 4 | seq | starts at 1, +1 per block (wrapping accepted) |
| 0x0C | 4 | crc32 | see below |

The CRC is the standard IEEE CRC-32 (reflected polynomial `0xEDB88320`,
initial value `0xFFFFFFFF`, final XOR `0xFFFFFFFF`). It covers the 8 bytes
from offset `0x04` through `0x0B` (kind, hop_count, payload_len, seq),
followed by the payload bytes. It does **not** cover the block magic.
Check value: CRC-32 of ASCII `123456789` is `0xCBF43926`.

A reader validates, in order: magic, `kind`, `payload_len` against the
kind's exact expected size, `hop_count` against the file header, and CRC. Any
failure stops reading at that block's start offset; all preceding valid blocks
are kept. No partial block is ever used.

## 3. Block payloads

### 3.1 TICK (`kind = 1`)

Sent once per sampling interval.

| Offset | Size | Field |
|---:|---:|---|
| 0 | 8 | `unix_ms` |
| 8 | 8 | `active_mask` (bit *i* = hop *i+1* was probed) |
| 16 | 2 × `hop_count` | `rtt_tenths[0..hop_count]` (0.1 ms units in v2; whole ms in v1, scaled ×10 on read) |

Rules:

- `hop_count` must equal the file header's `max_hops` (fixed-width ticks).
- `payload_len` must equal `16 + 2 * hop_count`, therefore ≤ 144.
- `active_mask` bits at or above `max_hops` must be zero.
- A hop whose active bit is 0 is not sampled this tick; its RTT slot should be
  `NO_REPLY`, but readers ignore it regardless.
- A hop whose active bit is 1 and whose RTT is `NO_REPLY` is a timeout or
  unreachable (a loss), not a missing sample.
- Timestamps must be strictly increasing. The writer clamps a backwards wall
  clock to `previous + 1`; a reader treats a non-monotonic tick as corruption.
  Duplicate timestamps are not written; they are advanced by 1 ms.

### 3.2 ROUTE (`kind = 2`)

Sent when the route is first known and whenever a hop's primary responder
changes durably. At most one per tick. ECMP/multipath alternation is not a
route change: a TTL may answer from several routers, but only the stable
primary is recorded. Alternates are display-only in the live UI and are not
part of the v1 file format.

| Offset | Size | Field |
|---:|---:|---|
| 0 | 8 | `unix_ms` |
| 8 | 1 | `active_hops` (1..=max_hops) |
| 9 | 1 | `flags` (`0` = compact 4-byte IPv4 records; `1` = tagged 17-byte IPv4/IPv6 records) |
| 10 | `4 × hop_count` or `17 × hop_count` | responder addresses (network byte order) |

Rules:

- `hop_count` must equal `active_hops`.
- When `flags = 0` (v1, v2, and IPv4-only v3 routes): `payload_len` must equal
  `10 + 4 * hop_count`. Each entry is a 4-byte IPv4 address (`0.0.0.0` = no
  responder).
- When `flags = 1` (v3 routes containing any IPv6 responder): `payload_len` must
  equal `10 + 17 * hop_count`. Each 17-byte entry is `(tag: u8, addr: [u8; 16])`
  where `tag = 0` means no responder (all 16 bytes zero), `tag = 4` means IPv4
  in bytes `0..4` (bytes `4..16` zero), and `tag = 6` means IPv6 in bytes
  `0..16`. Unknown tags or non-zero padding bytes are rejected.
- `active_hops` is the route length in use at that moment (the highest TTL
  worth probing). It can grow after a route change or shrink when the target
  is reached sooner.

### 3.3 INTERVAL (`kind = 3`)

Sent when the user changes the sampling interval.

| Offset | Size | Field |
|---:|---:|---|
| 0 | 8 | `unix_ms` |
| 8 | 4 | `interval_ms` (100..=10000) |

`hop_count = 0`, `payload_len = 12`.

### 3.4 END (`kind = 4`)

Written on clean shutdown after the last tick. A missing END is not an error;
it means the process was killed or crashed.

| Offset | Size | Field |
|---:|---:|---|
| 0 | 8 | `unix_ms` |
| 8 | 8 | `tick_count` (number of TICK blocks written) |
| 16 | 4 | flags (bit 0: clean shutdown) |
| 20 | 4 | reserved, 0 |

`hop_count = 0`, `payload_len = 24`.

## 4. Writer invariants

1. The file is created with `create_new`; an existing path is never
   overwritten. Recording is opt-in: there is no automatic default history
   file or history state directory, and parent directories are not created. A
   missing parent or an existing path is reported as an error and the session
   stays memory-only. A cap smaller than the 128-byte header plus the 64-byte
   END reservation is rejected before a file is created.
2. Exactly one file header is written, then zero or more blocks, then an END
   block on clean shutdown. No seeking backwards, ever.
3. A ROUTE block precedes or accompanies the first TICK that uses that route.
   Readers may assume a TICK references the most recent ROUTE.
4. `seq` starts at 1 and increments for every block. It is informational; the
   reader does not require consecutiveness but logs gaps.
5. The writer reserves 64 bytes for the END block. If the next block would
   exceed `max_bytes`, recording stops before writing it, END is written, and
   `HistoryError::Full` is reported. The final file is at most
   `max_bytes + 16` bytes (the reservation makes this hold in practice).
6. Every TICK is flushed to the OS after it is written. `sync_all` runs at
   most every 30 s and on shutdown; a crash can lose recent ticks but cannot
   corrupt earlier blocks.
7. Timestamps in TICK, ROUTE, INTERVAL, and END are the same wall clock,
   clamped monotonically across the file.
8. `active_mask` and route-length changes are recorded exactly as used for
   probing, not reconstructed later.

## 5. Reader invariants and limits

- Open the file read-only. Never write to a file being replayed.
- The path must be a regular file. FIFOs, sockets, devices, and directories are
  rejected before reading so a hostile path cannot block replay.
- The file header must be at least 128 bytes; a shorter file is invalid.
- Reject `max_hops` outside 1..=64, `interval_ms` outside 100..=10000,
  `target_len > 63`, `header_len != 128`, unknown version, non-zero reserved
  bits, and a target containing control characters, Unicode bidi controls, or
  line/paragraph separators. Non-ASCII display names are valid.
- Block magic must be `MB01`, `kind` in 1..=4, `payload_len <= 1024`, CRC must
  match, and the block's exact expected payload length must match. A mismatch
  is corruption.
- Stop at the first invalid block or truncated tail. Report the byte offset
  and a short reason. Keep all prior ticks.
- Stop at END. Ignore trailing bytes after END but report them as suspicious.
- Cap the loaded tick count by the replay retention window and a hard cap
  derived from the format limits. Never allocate based on a declared length
  without checking it against the remaining file size and the 1024-byte
  block cap.
- Reject a file larger than 4 GiB. Reads are bounded by the file length
  observed when it is opened, so a source that grows during replay cannot
  turn into an unbounded read. TICK timestamps must strictly increase.
  ROUTE, INTERVAL, and END timestamps may match the high-water mark or trail
  it by at most 1 ms; anything further back is corruption. The high-water mark
  prevents small backwards steps from accumulating.
- Apply ROUTE and INTERVAL blocks in order. A TICK before any ROUTE is legal
  (the route is simply unknown).
- A TICK's `unix_ms` is the display timestamp; interval changes affect only
  subsequent ticks.

## 6. Worked example

A three-hop, two-tick file with one route block and one END block:

```
MTRGv1\0\0 01 00 80 00 03 00 e8 03 00 00 ...   (header, 128 B)
MB01 02 03 16 00 01 00 00 00 <crc>            (ROUTE, 3 hops, 22 B payload)
MB01 01 03 16 00 02 00 00 00 <crc>            (TICK, 3 hops, 22 B payload)
MB01 01 03 16 00 03 00 00 00 <crc>            (TICK)
MB01 04 00 18 00 04 00 00 00 <crc>            (END, 24 B payload)
```

(The payload bytes are abbreviated; `crc` is a placeholder for the four
little-endian CRC bytes.)

## 7. UI state file (`ui-state.conf`)

This is not a history format and contains no measurements. It is a small
UTF-8 text file at `%APPDATA%\MTRgraph\ui-state.conf` on Windows, or
`$XDG_CONFIG_HOME/mtrg/ui-state.conf` / `$HOME/.config/mtrg/ui-state.conf` on
Unix. Only normal live GUI runs read or write it; replay, demo, screenshot,
and headless modes do not.

```
mtrg-ui-state 1
# UI settings and open host tabs only; no monitoring data.
theme=dark
lang=en
font_px=14
zoom_pct=100
split_x=0.5000
split_y=0.5000
mtr_only=0
timeframe_ms=300000
window_w=1280
window_h=820
active_tab=0
tab=example.com
tab_selected=3
tab_interval=1000
tab_mtr=1
tab=192.0.2.1
tab_selected=none
tab_interval=250
tab_mtr=0
```

Rules:

- The first line must be exactly `mtrg-ui-state 1`. A missing header, a
  different version, non-UTF-8 content, a non-regular file, or a file larger
  than 64 KiB makes the loader use defaults.
- One `key=value` per line; surrounding whitespace is trimmed; lines starting
  with `#` and unknown keys are ignored. Malformed or out-of-range values keep
  their previous/default value.
- Known keys: `theme` (`dark`/`light`), `lang` (`en`/`ptbr`), `font_px`
  (8..=32), `zoom_pct` (75..=200), `split_x`/`split_y` (0.20..=0.80),
  `mtr_only` (0/1; legacy fallback for tabs without `tab_mtr`),
  `timeframe_ms` (a documented integer preset),
  `window_w`/`window_h` (client pixels, clamped to the UI minimum and
  pixel-budget cap), `active_tab` (clamped to the tab count), and repeated
  `tab=<host>` lines, each optionally followed by `tab_selected=<index|none>`,
  `tab_interval=<ms>`, and `tab_mtr=<0|1>`.
- Every `tab` value must pass `cli::validate_target`; invalid hosts are
  dropped. At most eight tabs are read or written.
- `tab_selected` applies to the preceding `tab` line. A zero-based index
  selects that hop and `none` records that the user explicitly showed the
  multi-hop view. An omitted line keeps the normal default (the target hop when
  present, otherwise the last hop), so older files load unchanged. Malformed
  or negative values and indices beyond the 64-hop protocol cap are ignored; a
  valid index larger than the restored route is clamped to its last hop.
- `tab_interval` also applies to the preceding `tab` line and may appear in
  any order with the other per-tab keys: it is that tab's sampling interval in
  milliseconds (`100..=10000`). An omitted line uses the launch/default
  interval, so older files load unchanged; malformed or out-of-range values are
  ignored.
- `tab_mtr` applies to the preceding `tab` line: `0` uses the graph/table
  split and `1` uses the full-window MTR table. An omitted line falls back to
  the legacy global `mtr_only` value, so a file written before per-tab MTR
  views keeps the previous all-tab behavior; malformed values are ignored.
- The file is written through a process-unique temporary file created with
  `create_new` in the same directory and atomically renamed into place
  (retrying briefly on transient Windows sharing locks without deleting the
  existing file first). It is capped at 64 KiB on read and write. It
  never contains ticks, timestamps, RTTs, loss, routes, statistics, or history
  blocks.
- Deleting the file resets the UI to its compiled defaults and opens the empty
  launcher on the next normal GUI run.
