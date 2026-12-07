//! The append-only `.mtrg` format: writer and validating reader.
//!
//! The binary layout is specified in `docs/FORMAT.md`. This module owns the
//! format constants so the engine and replay paths cannot drift on sizes.
//! Every block is CRC-32 protected; the reader stops at the first invalid or
//! truncated block and keeps the valid prefix.

use std::collections::VecDeque;
use std::error::Error;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::mem::size_of;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::config::{
    HISTORY_SYNC_INTERVAL_MS, MAX_INTERVAL_MS, MIN_INTERVAL_MS, RING_BUDGET_BYTES,
};
use crate::model::{MAX_HOPS, Route, Tick};
use crate::timefmt;
use crate::util::Crc32;

/// File magic (`MTRGv1\0\0`).
pub const FILE_MAGIC: [u8; 8] = *b"MTRGv1\0\0";

/// Format version written in the file header (v3 adds IPv6 ROUTE blocks; 0.1 ms RTTs).
pub const VERSION: u16 = 3;

/// Legacy v2 format version still accepted on read (0.1 ms RTTs, IPv4-only routes).
pub const LEGACY_VERSION_V2: u16 = 2;

/// Legacy v1 format version still accepted on read (whole-ms RTTs, IPv4-only routes).
pub const LEGACY_VERSION: u16 = 1;

/// Exact file-header size in bytes.
pub const HEADER_LEN: usize = 128;

/// Block magic (`MB01`).
pub const BLOCK_MAGIC: [u8; 4] = *b"MB01";

/// Exact block-header size in bytes.
pub const BLOCK_HEADER_LEN: usize = 16;

/// Largest allowed declared block payload (supports 64 IPv6 hops in a v3 ROUTE block).
pub const MAX_BLOCK_PAYLOAD: usize = 2048;

/// Stride per hop in a v3 tagged IPv4/IPv6 ROUTE block (`1`-byte family + `16`-byte addr).
const ROUTE_V3_ENTRY_LEN: usize = 17;

/// ROUTE flags byte selecting legacy 4-byte IPv4 slots.
const ROUTE_FLAG_IPV4: u8 = 0;

/// ROUTE flags byte selecting v3 tagged 17-byte IPv4/IPv6 slots.
const ROUTE_FLAG_TAGGED: u8 = 1;

/// Fixed target field in the file header.
pub const MAX_TARGET_FIELD_LEN: usize = 63;

/// Fixed prefix of a TICK payload (`unix_ms`, `active_mask`).
pub const TICK_FIXED_LEN: usize = 16;

/// Fixed prefix of a ROUTE payload (`unix_ms`, `active_hops`, flags).
pub const ROUTE_FIXED_LEN: usize = 10;

/// Exact INTERVAL payload length.
pub const INTERVAL_PAYLOAD_LEN: usize = 12;

/// Exact END payload length.
pub const END_PAYLOAD_LEN: usize = 24;

/// Bytes reserved at the end of a capped file for the END block.
pub const END_RESERVED_BYTES: u64 = 64;

/// Largest file a reader will accept (4 GiB).
pub const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024 * 1024;

/// Hard ceiling on ticks loaded by replay.
pub const MAX_REPLAY_TICKS: u64 = 1_000_000;

/// Read-ahead used by the replay scanner (bounded, fixed allocation).
const REPLAY_READ_BUFFER_BYTES: usize = 256 * 1024;

/// Memory-derived tick ceiling for replay, matching the timeline ring budget.
fn replay_tick_limit() -> usize {
    MAX_REPLAY_TICKS
        .min((RING_BUDGET_BYTES / size_of::<Tick>()) as u64)
        .min(usize::MAX as u64) as usize
}

/// Tick rows to pre-reserve when loading a replay file.
///
/// Every TICK block is `BLOCK_HEADER_LEN + TICK_FIXED_LEN + 2 * max_hops`
/// bytes, so the validated file length bounds how many ticks the file can
/// hold. Reserving that estimate up front keeps a 7-day replay from doubling
/// with repeated reallocations. The estimate is also capped by what the
/// retention window can keep and by [`replay_tick_limit`]; callers pass a
/// length already bounded by [`MAX_FILE_BYTES`], so this can never reserve an
/// unbounded amount.
fn replay_reserve_ticks(file_len: u64, max_hops: u8, retain_ms: u64) -> usize {
    let tick_block = (BLOCK_HEADER_LEN + TICK_FIXED_LEN + 2 * usize::from(max_hops)) as u64;
    let by_file = file_len.saturating_sub(HEADER_LEN as u64) / tick_block.max(1);
    // A retained tick is at least `MIN_INTERVAL_MS` apart, so this is the most
    // rows the retention window can keep. A file whose ticks are closer than
    // that only grows the deque later; the file-derived bound still caps it.
    let by_retain = if retain_ms == u64::MAX {
        u64::MAX
    } else {
        (retain_ms / MIN_INTERVAL_MS).saturating_add(1)
    };
    usize::try_from(by_file.min(by_retain))
        .unwrap_or(usize::MAX)
        .min(replay_tick_limit())
}

/// Hard ceiling on route/interval events retained by replay.
pub const MAX_REPLAY_EVENTS: usize = 4096;

/// Block kinds from `docs/FORMAT.md` §2.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum BlockKind {
    /// One sampling tick.
    Tick = 1,
    /// A route snapshot.
    Route = 2,
    /// An interval change.
    Interval = 3,
    /// Clean-shutdown marker.
    End = 4,
}

impl BlockKind {
    /// Decode a byte from a block header.
    pub const fn from_u8(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::Tick),
            2 => Some(Self::Route),
            3 => Some(Self::Interval),
            4 => Some(Self::End),
            _ => None,
        }
    }

    /// Wire value of this kind.
    pub const fn as_u8(self) -> u8 {
        self as u8
    }
}

/// Validated metadata from the 128-byte file header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryMeta {
    /// Format version.
    pub version: u16,
    /// Fixed number of hops in every TICK block.
    pub max_hops: u8,
    /// Whether this is a synthetic demo session.
    pub demo: bool,
    /// Sampling interval at file creation.
    pub initial_interval_ms: u32,
    /// Wall-clock creation time.
    pub created_unix_ms: u64,
    /// Target hostname or address, at most 63 bytes.
    pub target: String,
}

impl HistoryMeta {
    /// Build metadata for a new file with the current format version.
    pub fn new(
        max_hops: u8,
        demo: bool,
        initial_interval_ms: u32,
        created_unix_ms: u64,
        target: impl Into<String>,
    ) -> Self {
        Self {
            version: VERSION,
            max_hops,
            demo,
            initial_interval_ms,
            created_unix_ms,
            target: target.into(),
        }
    }
}

/// A route or interval event encountered while reading or writing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HistoryEvent {
    /// A route snapshot at `unix_ms`.
    Route {
        /// Wall-clock time of the snapshot.
        unix_ms: u64,
        /// Highest probed TTL at that moment.
        active_hops: u8,
        /// Known responders.
        route: Box<Route>,
    },
    /// A sampling-interval change at `unix_ms`.
    Interval {
        /// Wall-clock time of the change.
        unix_ms: u64,
        /// New interval in milliseconds.
        interval_ms: u32,
    },
}

/// Errors produced by history I/O and validation.
#[derive(Debug)]
pub enum HistoryError {
    /// Underlying file or stream error.
    Io(io::Error),
    /// The 128-byte header failed validation.
    InvalidHeader(&'static str),
    /// A block at `offset` failed validation.
    InvalidBlock {
        /// Byte offset of the block start.
        offset: u64,
        /// Short reason safe to display.
        reason: &'static str,
    },
    /// The file ended in the middle of a block.
    Truncated {
        /// Byte offset where reading stopped.
        offset: u64,
    },
    /// The configured file cap would be exceeded.
    Full,
    /// A hard format limit was exceeded.
    Limit(&'static str),
}

impl fmt::Display for HistoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "history I/O error: {error}"),
            Self::InvalidHeader(reason) => write!(f, "invalid history header: {reason}"),
            Self::InvalidBlock { offset, reason } => {
                write!(f, "invalid history block at byte {offset}: {reason}")
            }
            Self::Truncated { offset } => write!(f, "history truncated at byte {offset}"),
            Self::Full => f.write_str("history file cap reached"),
            Self::Limit(what) => write!(f, "history limit exceeded: {what}"),
        }
    }
}

impl Error for HistoryError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for HistoryError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Append-only history writer.
#[derive(Debug)]
pub struct HistoryWriter {
    file: File,
    path: PathBuf,
    max_bytes: u64,
    bytes_written: u64,
    seq: u32,
    max_hops: u8,
    created_unix_ms: u64,
    last_any_ms: u64,
    last_tick_ms: Option<u64>,
    ticks_written: u64,
    finished: bool,
    last_sync: Instant,
    sync_interval: Duration,
}

impl HistoryWriter {
    /// Create a new history file with `create_new` semantics and no byte cap.
    pub fn create(path: &Path, meta: &HistoryMeta) -> Result<Self, HistoryError> {
        Self::create_with_cap(path, meta, u64::MAX)
    }

    /// Create a new history file capped at `max_bytes`.
    ///
    /// The cap includes the file header and reserves space for the END block.
    /// An existing path is never overwritten.
    pub fn create_with_cap(
        path: &Path,
        meta: &HistoryMeta,
        max_bytes: u64,
    ) -> Result<Self, HistoryError> {
        validate_meta(meta)?;
        // A cap that cannot hold the header and the reserved END block would
        // create a file that immediately exceeds its own limit and could end
        // with no room for the shutdown marker. Reject it before creating
        // anything, so a failed request never leaves a file behind.
        if max_bytes < HEADER_LEN as u64 + END_RESERVED_BYTES {
            return Err(HistoryError::Limit(
                "history cap is smaller than the header and END reservation",
            ));
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .map_err(HistoryError::Io)?;

        let created = meta.created_unix_ms;
        let result =
            write_header(&mut file, meta).and_then(|()| file.flush().map_err(HistoryError::Io));
        if let Err(error) = result {
            drop(file);
            let _ = fs::remove_file(path);
            return Err(error);
        }

        Ok(Self {
            file,
            path: path.to_path_buf(),
            max_bytes,
            bytes_written: HEADER_LEN as u64,
            seq: 1,
            max_hops: meta.max_hops,
            created_unix_ms: created,
            last_any_ms: created,
            last_tick_ms: None,
            ticks_written: 0,
            finished: false,
            last_sync: Instant::now(),
            sync_interval: Duration::from_millis(HISTORY_SYNC_INTERVAL_MS),
        })
    }

    /// Path of this history file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Bytes written so far, including the header and END when finished.
    pub fn bytes_written(&self) -> u64 {
        self.bytes_written
    }

    /// Number of TICK blocks written.
    pub fn ticks_written(&self) -> u64 {
        self.ticks_written
    }

    /// Whether [`Self::finish`] has completed.
    pub fn is_finished(&self) -> bool {
        self.finished
    }

    /// Largest data length that still leaves room for the reserved END block.
    fn data_limit(&self) -> u64 {
        self.max_bytes.saturating_sub(END_RESERVED_BYTES)
    }

    fn preview_ts(&self, unix_ms: u64, tick: bool) -> Result<u64, HistoryError> {
        if tick {
            let candidate = unix_ms.max(self.last_any_ms).max(self.created_unix_ms);
            match self.last_tick_ms {
                Some(previous) => {
                    let min_next = previous
                        .checked_add(1)
                        .ok_or(HistoryError::Limit("timestamp overflow"))?;
                    Ok(candidate.max(min_next))
                }
                None => Ok(candidate),
            }
        } else {
            Ok(unix_ms.max(self.last_any_ms))
        }
    }

    fn commit_ts(&mut self, ts: u64, tick: bool) {
        if tick {
            self.last_tick_ms = Some(ts);
        }
        self.last_any_ms = ts;
    }

    fn write_block(
        &mut self,
        kind: BlockKind,
        hop_count: u8,
        payload: &[u8],
    ) -> Result<(), HistoryError> {
        if self.finished {
            return Err(HistoryError::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                "history writer is already finished",
            )));
        }
        if payload.len() > MAX_BLOCK_PAYLOAD {
            return Err(HistoryError::Limit("block payload exceeds 1024 bytes"));
        }
        let block_len = (BLOCK_HEADER_LEN + payload.len()) as u64;
        if self.bytes_written.saturating_add(block_len) > self.data_limit() {
            return Err(HistoryError::Full);
        }

        let seq = self.seq;
        write_block_to(&mut self.file, kind, hop_count, payload, seq)?;
        self.seq = self.seq.wrapping_add(1);
        self.bytes_written = self.bytes_written.saturating_add(block_len);
        Ok(())
    }

    /// Append one TICK block and flush it to the OS.
    pub fn write_tick(&mut self, tick: &Tick) -> Result<(), HistoryError> {
        if self.max_hops < MAX_HOPS as u8 && tick.active_mask >> self.max_hops != 0 {
            return Err(HistoryError::Limit("tick active mask exceeds max_hops"));
        }
        let ts = self.preview_ts(tick.unix_ms, true)?;

        let mut payload = [0_u8; TICK_FIXED_LEN + 2 * MAX_HOPS];
        let payload_len = TICK_FIXED_LEN + 2 * usize::from(self.max_hops);
        payload[0..8].copy_from_slice(&ts.to_le_bytes());
        payload[8..16].copy_from_slice(&tick.active_mask.to_le_bytes());
        for (slot, rtt) in tick
            .rtt_tenths
            .iter()
            .take(usize::from(self.max_hops))
            .enumerate()
        {
            let offset = TICK_FIXED_LEN + slot * 2;
            payload[offset..offset + 2].copy_from_slice(&rtt.to_le_bytes());
        }

        self.write_block(BlockKind::Tick, self.max_hops, &payload[..payload_len])?;
        self.commit_ts(ts, true);
        // `File` writes go straight to the OS, so there is no userspace buffer
        // to flush here; `write_block` already issued the full block. The
        // periodic `sync_all` bounds what a crash can lose.
        self.ticks_written = self.ticks_written.saturating_add(1);

        if self.last_sync.elapsed() >= self.sync_interval {
            self.file.sync_all().map_err(HistoryError::Io)?;
            self.last_sync = Instant::now();
        }
        Ok(())
    }

    /// Append one ROUTE block for `route`, limited to `active_hops`.
    pub fn write_route(
        &mut self,
        unix_ms: u64,
        active_hops: u8,
        route: &Route,
    ) -> Result<(), HistoryError> {
        if active_hops == 0 || active_hops > self.max_hops {
            return Err(HistoryError::Limit(
                "route active_hops outside 1..=max_hops",
            ));
        }
        let ts = self.preview_ts(unix_ms, false)?;
        let hop_count = usize::from(active_hops);
        let has_ipv6 =
            (0..hop_count).any(|slot| matches!(route.get(slot as u8 + 1), Some(IpAddr::V6(_))));
        if has_ipv6 {
            let mut payload = [0_u8; ROUTE_FIXED_LEN + ROUTE_V3_ENTRY_LEN * MAX_HOPS];
            payload[0..8].copy_from_slice(&ts.to_le_bytes());
            payload[8] = active_hops;
            payload[9] = ROUTE_FLAG_TAGGED;
            for slot in 0..hop_count {
                let offset = ROUTE_FIXED_LEN + slot * ROUTE_V3_ENTRY_LEN;
                match route.get(slot as u8 + 1) {
                    None => {
                        payload[offset] = 0;
                    }
                    Some(IpAddr::V4(v4)) => {
                        payload[offset] = 4;
                        payload[offset + 1..offset + 5].copy_from_slice(&v4.octets());
                    }
                    Some(IpAddr::V6(v6)) => {
                        payload[offset] = 6;
                        payload[offset + 1..offset + 17].copy_from_slice(&v6.octets());
                    }
                }
            }
            self.write_block(
                BlockKind::Route,
                active_hops,
                &payload[..ROUTE_FIXED_LEN + ROUTE_V3_ENTRY_LEN * hop_count],
            )?;
        } else {
            let mut payload = [0_u8; ROUTE_FIXED_LEN + 4 * MAX_HOPS];
            payload[0..8].copy_from_slice(&ts.to_le_bytes());
            payload[8] = active_hops;
            payload[9] = ROUTE_FLAG_IPV4;
            for slot in 0..hop_count {
                let offset = ROUTE_FIXED_LEN + slot * 4;
                let octets = match route.get(slot as u8 + 1) {
                    Some(IpAddr::V4(v4)) => v4.octets(),
                    _ => [0_u8; 4],
                };
                payload[offset..offset + 4].copy_from_slice(&octets);
            }
            self.write_block(
                BlockKind::Route,
                active_hops,
                &payload[..ROUTE_FIXED_LEN + 4 * hop_count],
            )?;
        }
        self.commit_ts(ts, false);
        Ok(())
    }

    /// Append one INTERVAL block.
    pub fn write_interval(&mut self, unix_ms: u64, interval_ms: u32) -> Result<(), HistoryError> {
        if !(MIN_INTERVAL_MS..=MAX_INTERVAL_MS).contains(&u64::from(interval_ms)) {
            return Err(HistoryError::Limit("interval outside 100..=10000 ms"));
        }
        let ts = self.preview_ts(unix_ms, false)?;
        let mut payload = [0_u8; INTERVAL_PAYLOAD_LEN];
        payload[0..8].copy_from_slice(&ts.to_le_bytes());
        payload[8..12].copy_from_slice(&interval_ms.to_le_bytes());
        self.write_block(BlockKind::Interval, 0, &payload)?;
        self.commit_ts(ts, false);
        Ok(())
    }

    /// Append the END block and sync the file.
    pub fn finish(&mut self, unix_ms: u64) -> Result<(), HistoryError> {
        if self.finished {
            return Ok(());
        }
        let ts = self.preview_ts(unix_ms, false)?;
        self.commit_ts(ts, false);
        let mut payload = [0_u8; END_PAYLOAD_LEN];
        payload[0..8].copy_from_slice(&ts.to_le_bytes());
        payload[8..16].copy_from_slice(&self.ticks_written.to_le_bytes());
        payload[16..20].copy_from_slice(&1_u32.to_le_bytes());
        payload[20..24].copy_from_slice(&0_u32.to_le_bytes());

        write_block_to(&mut self.file, BlockKind::End, 0, &payload, self.seq)?;
        self.seq = self.seq.wrapping_add(1);
        self.bytes_written = self
            .bytes_written
            .saturating_add((BLOCK_HEADER_LEN + END_PAYLOAD_LEN) as u64);
        self.file.flush().map_err(HistoryError::Io)?;
        self.finished = true;
        self.file.sync_all().map_err(HistoryError::Io)
    }
}

/// Characters that cannot appear in a recorded target.
///
/// Besides terminal controls, reject Unicode bidi embedding/override/isolate
/// controls and line/paragraph separators: replay prints the target into a
/// headless terminal, where those can reorder or forge surrounding output.
/// Printable Unicode (including non-ASCII host names) remains valid.
pub fn is_disallowed_target_char(ch: char) -> bool {
    ch.is_control()
        || matches!(
            ch,
            '\u{061C}'
                | '\u{200E}'
                | '\u{200F}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2066}'..='\u{2069}'
        )
}

fn is_supported_version(version: u16) -> bool {
    matches!(version, LEGACY_VERSION | LEGACY_VERSION_V2 | VERSION)
}

fn validate_meta(meta: &HistoryMeta) -> Result<(), HistoryError> {
    if !is_supported_version(meta.version) {
        return Err(HistoryError::InvalidHeader("unsupported version"));
    }
    if meta.max_hops == 0 || usize::from(meta.max_hops) > MAX_HOPS {
        return Err(HistoryError::InvalidHeader("max_hops outside 1..=64"));
    }
    if !(100..=10_000).contains(&meta.initial_interval_ms) {
        return Err(HistoryError::InvalidHeader(
            "initial_interval_ms outside 100..=10000",
        ));
    }
    if meta.target.len() > MAX_TARGET_FIELD_LEN {
        return Err(HistoryError::InvalidHeader("target longer than 63 bytes"));
    }
    if meta.target.chars().any(is_disallowed_target_char) {
        return Err(HistoryError::InvalidHeader(
            "target contains control or bidi characters",
        ));
    }
    Ok(())
}

fn write_header<W: Write>(writer: &mut W, meta: &HistoryMeta) -> Result<(), HistoryError> {
    let mut header = [0_u8; HEADER_LEN];
    header[0..8].copy_from_slice(&FILE_MAGIC);
    header[8..10].copy_from_slice(&VERSION.to_le_bytes());
    header[10..12].copy_from_slice(&(HEADER_LEN as u16).to_le_bytes());
    header[12] = meta.max_hops;
    header[13] = u8::from(meta.demo);
    header[14..18].copy_from_slice(&meta.initial_interval_ms.to_le_bytes());
    header[18..26].copy_from_slice(&meta.created_unix_ms.to_le_bytes());
    let target = meta.target.as_bytes();
    header[26] = target.len() as u8;
    header[27..27 + target.len()].copy_from_slice(target);
    writer.write_all(&header).map_err(HistoryError::Io)
}

fn write_block_to<W: Write>(
    writer: &mut W,
    kind: BlockKind,
    hop_count: u8,
    payload: &[u8],
    seq: u32,
) -> Result<(), HistoryError> {
    // Build the 16-byte header and the payload contiguously so one block is
    // one `write_all` call, then write the whole block in a single call. The
    // encoded bytes are exactly header followed by payload; the CRC covers
    // header bytes 4..12 plus the payload, as documented in `docs/FORMAT.md`.
    if payload.len() > MAX_BLOCK_PAYLOAD {
        return Err(HistoryError::Limit("block payload exceeds 2048 bytes"));
    }
    let mut block = [0_u8; BLOCK_HEADER_LEN + MAX_BLOCK_PAYLOAD];
    block[0..4].copy_from_slice(&BLOCK_MAGIC);
    block[4] = kind.as_u8();
    block[5] = hop_count;
    block[6..8].copy_from_slice(&(payload.len() as u16).to_le_bytes());
    block[8..12].copy_from_slice(&seq.to_le_bytes());
    let block_len = BLOCK_HEADER_LEN + payload.len();
    block[BLOCK_HEADER_LEN..block_len].copy_from_slice(payload);

    let mut crc = Crc32::new();
    crc.update(&block[4..12]);
    crc.update(&block[BLOCK_HEADER_LEN..block_len]);
    block[12..16].copy_from_slice(&crc.finalize().to_le_bytes());

    writer
        .write_all(&block[..block_len])
        .map_err(HistoryError::Io)
}

/// Everything a replay needs from one history file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadedHistory {
    /// Validated file header.
    pub meta: HistoryMeta,
    /// Ticks in file order, bounded by retention and format limits.
    pub ticks: VecDeque<Tick>,
    /// Route and interval events in file order.
    pub events: Vec<HistoryEvent>,
    /// Byte offset of the first invalid block, when the tail was truncated.
    pub truncated_at: Option<u64>,
    /// Bytes after a valid END block, which are ignored but suspicious.
    pub trailing_bytes: u64,
}

/// Read-only history file handle restricted to regular files.
///
/// Opening a FIFO, socket, or device can block before the first header byte is
/// available (or read unrelated data), so replay rejects anything that is not
/// a regular file before opening it. The second metadata check narrows the
/// window if the path is swapped between the two calls.
fn open_regular(path: &Path) -> Result<File, HistoryError> {
    let metadata = fs::metadata(path).map_err(HistoryError::Io)?;
    if !metadata.is_file() {
        return Err(HistoryError::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            "history path is not a regular file",
        )));
    }
    let file = File::open(path).map_err(HistoryError::Io)?;
    let opened = file.metadata().map_err(HistoryError::Io)?;
    if !opened.is_file() {
        return Err(HistoryError::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            "history path is not a regular file",
        )));
    }
    Ok(file)
}

/// Read-only history reader.
///
/// Keeps the opened [`File`] handle from [`Self::open`] so [`Self::load`]
/// always reads the exact inode whose header and length were validated, with
/// no reopen TOCTOU window.
#[derive(Debug)]
pub struct HistoryReader {
    path: PathBuf,
    file: File,
    meta: HistoryMeta,
    file_len: u64,
}

impl HistoryReader {
    /// Open a history file read-only and validate its header.
    pub fn open(path: &Path) -> Result<Self, HistoryError> {
        let mut file = open_regular(path)?;
        let metadata = file.metadata().map_err(HistoryError::Io)?;
        let file_len = metadata.len();
        if file_len < HEADER_LEN as u64 {
            return Err(HistoryError::InvalidHeader(
                "file shorter than the 128-byte header",
            ));
        }
        if file_len > MAX_FILE_BYTES {
            return Err(HistoryError::Limit("file larger than 4 GiB"));
        }
        let meta = read_header(&mut file)?;
        Ok(Self {
            path: path.to_path_buf(),
            file,
            meta,
            file_len,
        })
    }

    /// Validated header metadata.
    pub fn meta(&self) -> &HistoryMeta {
        &self.meta
    }

    /// Size of the source file at open time.
    pub fn file_len(&self) -> u64 {
        self.file_len
    }

    /// Source path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Load valid blocks up to the retention window and the hard tick cap.
    pub fn load(&mut self, retain_hours: u32) -> Result<LoadedHistory, HistoryError> {
        self.file
            .seek(SeekFrom::Start(HEADER_LEN as u64))
            .map_err(HistoryError::Io)?;
        // Replay is a bounded sequential scan; a larger read buffer cuts the
        // syscall count on full-week files without changing the take() bound.
        let reader = BufReader::with_capacity(REPLAY_READ_BUFFER_BYTES, &mut self.file);
        let meta = self.meta.clone();
        // Bound reads by the size validated at open. A file that grows while
        // replay is running must not turn into an unbounded read.
        let mut reader = reader.take(self.file_len.saturating_sub(HEADER_LEN as u64));

        let retain_ms = if retain_hours == 0 {
            u64::MAX
        } else {
            u64::from(retain_hours)
                .saturating_mul(timefmt::MS_PER_HOUR)
                .max(1)
        };
        let mut ticks: VecDeque<Tick> = VecDeque::with_capacity(replay_reserve_ticks(
            self.file_len,
            self.meta.max_hops,
            retain_ms,
        ));
        let mut events: VecDeque<HistoryEvent> = VecDeque::new();
        let mut last_any: Option<u64> = None;
        let mut last_tick: Option<u64> = None;
        let mut offset = HEADER_LEN as u64;
        let mut truncated_at = None;
        let mut trailing_bytes = 0;
        // One payload scratch for the whole scan; zeroing a fresh 1 KiB buffer
        // per block would touch ~600 MiB on a full-week replay.
        let mut payload = [0_u8; MAX_BLOCK_PAYLOAD];

        loop {
            match read_block_with(&mut reader, offset, &self.meta, &mut payload) {
                Ok(Some(block)) => {
                    let block_len = block_wire_len(&block, &self.meta);
                    if !accept_block_timeline(&block, &mut last_any, &mut last_tick) {
                        truncated_at = Some(offset);
                        break;
                    }
                    match block {
                        ParsedBlock::Tick(tick) => {
                            push_bounded_tick(&mut ticks, tick, retain_ms);
                        }
                        ParsedBlock::Route {
                            unix_ms,
                            active_hops,
                            route,
                            ..
                        } => {
                            push_bounded_event(
                                &mut events,
                                HistoryEvent::Route {
                                    unix_ms,
                                    active_hops,
                                    route,
                                },
                            );
                        }
                        ParsedBlock::Interval {
                            unix_ms,
                            interval_ms,
                        } => {
                            push_bounded_event(
                                &mut events,
                                HistoryEvent::Interval {
                                    unix_ms,
                                    interval_ms,
                                },
                            );
                        }
                        ParsedBlock::End { .. } => {
                            offset = offset.saturating_add(block_len);
                            trailing_bytes = self.file_len.saturating_sub(offset);
                            break;
                        }
                    }
                    offset = offset.saturating_add(block_len);
                }
                Ok(None) => break,
                Err(error @ HistoryError::Truncated { .. })
                | Err(error @ HistoryError::InvalidBlock { .. }) => {
                    truncated_at = Some(match &error {
                        HistoryError::Truncated { offset } => *offset,
                        HistoryError::InvalidBlock { offset, .. } => *offset,
                        _ => offset,
                    });
                    break;
                }
                Err(error) => return Err(error),
            }
        }

        Ok(LoadedHistory {
            meta,
            ticks,
            events: events.into(),
            truncated_at,
            trailing_bytes,
        })
    }
}

fn read_header<R: Read>(reader: &mut R) -> Result<HistoryMeta, HistoryError> {
    let mut header = [0_u8; HEADER_LEN];
    reader
        .read_exact(&mut header)
        .map_err(|error| match error.kind() {
            io::ErrorKind::UnexpectedEof => {
                HistoryError::InvalidHeader("file shorter than the 128-byte header")
            }
            _ => HistoryError::Io(error),
        })?;

    if header[0..8] != FILE_MAGIC {
        return Err(HistoryError::InvalidHeader("bad magic"));
    }
    let version = u16::from_le_bytes([header[8], header[9]]);
    if !is_supported_version(version) {
        return Err(HistoryError::InvalidHeader("unsupported version"));
    }
    let header_len = u16::from_le_bytes([header[10], header[11]]);
    if header_len != HEADER_LEN as u16 {
        return Err(HistoryError::InvalidHeader("bad header length"));
    }
    let max_hops = header[12];
    if max_hops == 0 || usize::from(max_hops) > MAX_HOPS {
        return Err(HistoryError::InvalidHeader("max_hops outside 1..=64"));
    }
    let flags = header[13];
    if flags & !1 != 0 {
        return Err(HistoryError::InvalidHeader("unknown header flags"));
    }
    let initial_interval_ms = u32::from_le_bytes([header[14], header[15], header[16], header[17]]);
    if !(MIN_INTERVAL_MS..=MAX_INTERVAL_MS).contains(&u64::from(initial_interval_ms)) {
        return Err(HistoryError::InvalidHeader(
            "initial_interval_ms outside 100..=10000",
        ));
    }
    let created_unix_ms = u64::from_le_bytes([
        header[18], header[19], header[20], header[21], header[22], header[23], header[24],
        header[25],
    ]);
    let target_len = usize::from(header[26]);
    if target_len > MAX_TARGET_FIELD_LEN {
        return Err(HistoryError::InvalidHeader("target_len larger than 63"));
    }
    let target_bytes = &header[27..27 + target_len];
    if header[27 + target_len..0x5A].iter().any(|byte| *byte != 0) {
        return Err(HistoryError::InvalidHeader(
            "target field is not NUL padded",
        ));
    }
    if header[0x5A..0x7A].iter().any(|byte| *byte != 0) {
        return Err(HistoryError::InvalidHeader(
            "reserved header bytes are non-zero",
        ));
    }
    if header[0x7A..0x80].iter().any(|byte| *byte != 0) {
        return Err(HistoryError::InvalidHeader("padding bytes are non-zero"));
    }
    let target = std::str::from_utf8(target_bytes)
        .map_err(|_| HistoryError::InvalidHeader("target is not valid UTF-8"))?
        .to_string();
    if target.chars().any(is_disallowed_target_char) {
        return Err(HistoryError::InvalidHeader(
            "target contains control or bidi characters",
        ));
    }

    Ok(HistoryMeta {
        version,
        max_hops,
        demo: flags & 1 != 0,
        initial_interval_ms,
        created_unix_ms,
        target,
    })
}

enum ParsedBlock {
    Tick(Tick),
    Route {
        unix_ms: u64,
        active_hops: u8,
        route: Box<Route>,
        wire_payload_len: usize,
    },
    Interval {
        unix_ms: u64,
        interval_ms: u32,
    },
    End {
        unix_ms: u64,
    },
}

fn block_wire_len(block: &ParsedBlock, meta: &HistoryMeta) -> u64 {
    let payload = match block {
        ParsedBlock::Tick(_) => TICK_FIXED_LEN + 2 * usize::from(meta.max_hops),
        ParsedBlock::Route {
            wire_payload_len, ..
        } => *wire_payload_len,
        ParsedBlock::Interval { .. } => INTERVAL_PAYLOAD_LEN,
        ParsedBlock::End { .. } => END_PAYLOAD_LEN,
    };
    (BLOCK_HEADER_LEN + payload) as u64
}

fn block_unix_ms(block: &ParsedBlock) -> u64 {
    match block {
        ParsedBlock::Tick(tick) => tick.unix_ms,
        ParsedBlock::Route { unix_ms, .. }
        | ParsedBlock::Interval { unix_ms, .. }
        | ParsedBlock::End { unix_ms } => *unix_ms,
    }
}

/// Validate block ordering across all block kinds.
///
/// Ticks are strictly increasing. Non-tick events may share a timestamp with a
/// tick or be at most 1 ms behind the high-water mark; anything further back is
/// corruption. The high-water mark keeps a series of small backwards steps
/// from accumulating.
fn accept_block_timeline(
    block: &ParsedBlock,
    last_any_ms: &mut Option<u64>,
    last_tick_ms: &mut Option<u64>,
) -> bool {
    let unix_ms = block_unix_ms(block);
    if last_any_ms.is_some_and(|previous| previous > unix_ms.saturating_add(1)) {
        return false;
    }
    if let ParsedBlock::Tick(tick) = block {
        if last_tick_ms.is_some_and(|previous| tick.unix_ms <= previous) {
            return false;
        }
        *last_tick_ms = Some(tick.unix_ms);
    }
    *last_any_ms = Some(last_any_ms.map_or(unix_ms, |previous| previous.max(unix_ms)));
    true
}

#[cfg(test)]
fn read_block<R: Read>(
    reader: &mut R,
    offset: u64,
    meta: &HistoryMeta,
) -> Result<Option<ParsedBlock>, HistoryError> {
    let mut payload = [0_u8; MAX_BLOCK_PAYLOAD];
    read_block_with(reader, offset, meta, &mut payload)
}

fn read_block_with<R: Read>(
    reader: &mut R,
    offset: u64,
    meta: &HistoryMeta,
    payload: &mut [u8; MAX_BLOCK_PAYLOAD],
) -> Result<Option<ParsedBlock>, HistoryError> {
    let mut header = [0_u8; BLOCK_HEADER_LEN];
    let read = read_up_to(reader, &mut header).map_err(HistoryError::Io)?;
    if read == 0 {
        return Ok(None);
    }
    if read < BLOCK_HEADER_LEN {
        return Err(HistoryError::Truncated { offset });
    }
    if header[0..4] != BLOCK_MAGIC {
        return Err(HistoryError::InvalidBlock {
            offset,
            reason: "bad block magic",
        });
    }
    let kind = BlockKind::from_u8(header[4]).ok_or(HistoryError::InvalidBlock {
        offset,
        reason: "unknown block kind",
    })?;
    let hop_count = header[5];
    let payload_len = usize::from(u16::from_le_bytes([header[6], header[7]]));
    if payload_len > MAX_BLOCK_PAYLOAD {
        return Err(HistoryError::InvalidBlock {
            offset,
            reason: "payload longer than 2048 bytes",
        });
    }
    let expected_crc = u32::from_le_bytes([header[12], header[13], header[14], header[15]]);

    let payload_len_ok = match kind {
        BlockKind::Tick => {
            if hop_count != meta.max_hops {
                return Err(HistoryError::InvalidBlock {
                    offset,
                    reason: "tick hop_count differs from max_hops",
                });
            }
            payload_len == TICK_FIXED_LEN + 2 * usize::from(meta.max_hops)
        }
        BlockKind::Route => {
            if hop_count == 0 || hop_count > meta.max_hops {
                return Err(HistoryError::InvalidBlock {
                    offset,
                    reason: "route hop_count outside 1..=max_hops",
                });
            }
            let ipv4_len = ROUTE_FIXED_LEN + 4 * usize::from(hop_count);
            let tagged_len = ROUTE_FIXED_LEN + ROUTE_V3_ENTRY_LEN * usize::from(hop_count);
            payload_len == ipv4_len || (meta.version >= VERSION && payload_len == tagged_len)
        }
        BlockKind::Interval => {
            if hop_count != 0 {
                return Err(HistoryError::InvalidBlock {
                    offset,
                    reason: "interval hop_count must be zero",
                });
            }
            payload_len == INTERVAL_PAYLOAD_LEN
        }
        BlockKind::End => {
            if hop_count != 0 {
                return Err(HistoryError::InvalidBlock {
                    offset,
                    reason: "end hop_count must be zero",
                });
            }
            payload_len == END_PAYLOAD_LEN
        }
    };
    if !payload_len_ok {
        return Err(HistoryError::InvalidBlock {
            offset,
            reason: "payload length does not match kind",
        });
    }

    let read = read_up_to(reader, &mut payload[..payload_len]).map_err(HistoryError::Io)?;
    if read < payload_len {
        return Err(HistoryError::Truncated { offset });
    }

    let mut crc = Crc32::new();
    crc.update(&header[4..12]);
    crc.update(&payload[..payload_len]);
    if crc.finalize() != expected_crc {
        return Err(HistoryError::InvalidBlock {
            offset,
            reason: "crc mismatch",
        });
    }

    let payload = &payload[..payload_len];
    match kind {
        BlockKind::Tick => {
            let unix_ms = read_u64(payload, 0, offset)?;
            let active_mask = read_u64(payload, 8, offset)?;
            if meta.max_hops < MAX_HOPS as u8 && active_mask >> meta.max_hops != 0 {
                return Err(HistoryError::InvalidBlock {
                    offset,
                    reason: "active mask exceeds max_hops",
                });
            }
            let mut tick = Tick {
                unix_ms,
                active_mask,
                ..Tick::default()
            };
            // The validated payload length is exactly `TICK_FIXED_LEN + 2 *
            // max_hops`, so fixed-size chunks avoid a bounds-checked Result
            // per slot on the replay hot path.
            for (slot, chunk) in payload[TICK_FIXED_LEN..]
                .chunks_exact(2)
                .take(usize::from(meta.max_hops))
                .enumerate()
            {
                let raw = u16::from_le_bytes([chunk[0], chunk[1]]);
                tick.rtt_tenths[slot] =
                    if meta.version == LEGACY_VERSION && raw != crate::model::NO_REPLY {
                        raw.saturating_mul(10).min(crate::model::NO_REPLY - 1)
                    } else {
                        raw
                    };
            }
            Ok(Some(ParsedBlock::Tick(tick)))
        }
        BlockKind::Route => {
            let unix_ms = read_u64(payload, 0, offset)?;
            let active_hops = payload[8];
            if active_hops == 0 || active_hops > meta.max_hops {
                return Err(HistoryError::InvalidBlock {
                    offset,
                    reason: "route active_hops outside 1..=max_hops",
                });
            }
            if active_hops != hop_count {
                return Err(HistoryError::InvalidBlock {
                    offset,
                    reason: "route active_hops differs from hop_count",
                });
            }
            let mut route = Route::default();
            match payload[9] {
                ROUTE_FLAG_IPV4 => {
                    if payload_len != ROUTE_FIXED_LEN + 4 * usize::from(active_hops) {
                        return Err(HistoryError::InvalidBlock {
                            offset,
                            reason: "route payload length does not match ipv4 flags",
                        });
                    }
                    for slot in 0..usize::from(active_hops) {
                        let base = ROUTE_FIXED_LEN + slot * 4;
                        let addr = Ipv4Addr::new(
                            payload[base],
                            payload[base + 1],
                            payload[base + 2],
                            payload[base + 3],
                        );
                        if !addr.is_unspecified() {
                            route.set(slot as u8 + 1, Some(IpAddr::V4(addr)));
                        }
                    }
                }
                ROUTE_FLAG_TAGGED if meta.version >= VERSION => {
                    if payload_len
                        != ROUTE_FIXED_LEN + ROUTE_V3_ENTRY_LEN * usize::from(active_hops)
                    {
                        return Err(HistoryError::InvalidBlock {
                            offset,
                            reason: "route payload length does not match tagged flags",
                        });
                    }
                    for slot in 0..usize::from(active_hops) {
                        let base = ROUTE_FIXED_LEN + slot * ROUTE_V3_ENTRY_LEN;
                        match payload[base] {
                            0 => {}
                            4 => {
                                let addr = Ipv4Addr::new(
                                    payload[base + 1],
                                    payload[base + 2],
                                    payload[base + 3],
                                    payload[base + 4],
                                );
                                if !addr.is_unspecified() {
                                    route.set(slot as u8 + 1, Some(IpAddr::V4(addr)));
                                }
                            }
                            6 => {
                                let mut octets = [0_u8; 16];
                                octets.copy_from_slice(&payload[base + 1..base + 17]);
                                let addr = Ipv6Addr::from(octets);
                                if !addr.is_unspecified() {
                                    route.set(slot as u8 + 1, Some(IpAddr::V6(addr)));
                                }
                            }
                            _ => {
                                return Err(HistoryError::InvalidBlock {
                                    offset,
                                    reason: "unknown route address family",
                                });
                            }
                        }
                    }
                }
                _ => {
                    return Err(HistoryError::InvalidBlock {
                        offset,
                        reason: "route flags are invalid",
                    });
                }
            }
            Ok(Some(ParsedBlock::Route {
                unix_ms,
                active_hops,
                route: Box::new(route),
                wire_payload_len: payload_len,
            }))
        }
        BlockKind::Interval => {
            let unix_ms = read_u64(payload, 0, offset)?;
            let interval_ms =
                u32::from_le_bytes([payload[8], payload[9], payload[10], payload[11]]);
            if !(100..=10_000).contains(&interval_ms) {
                return Err(HistoryError::InvalidBlock {
                    offset,
                    reason: "interval outside 100..=10000",
                });
            }
            Ok(Some(ParsedBlock::Interval {
                unix_ms,
                interval_ms,
            }))
        }
        BlockKind::End => {
            let unix_ms = read_u64(payload, 0, offset)?;
            let tick_count = read_u64(payload, 8, offset)?;
            let flags = u32::from_le_bytes([payload[16], payload[17], payload[18], payload[19]]);
            let reserved = u32::from_le_bytes([payload[20], payload[21], payload[22], payload[23]]);
            if flags & !1 != 0 || reserved != 0 {
                return Err(HistoryError::InvalidBlock {
                    offset,
                    reason: "end flags or reserved bytes are non-zero",
                });
            }
            let _ = tick_count;
            Ok(Some(ParsedBlock::End { unix_ms }))
        }
    }
}

fn read_u64(payload: &[u8], offset: usize, block_offset: u64) -> Result<u64, HistoryError> {
    let bytes = payload
        .get(offset..offset + 8)
        .ok_or(HistoryError::InvalidBlock {
            offset: block_offset,
            reason: "truncated payload field",
        })?;
    let mut array = [0_u8; 8];
    array.copy_from_slice(bytes);
    Ok(u64::from_le_bytes(array))
}

/// Read until `buffer` is full or EOF; returns the number of bytes read.
fn read_up_to<R: Read>(reader: &mut R, buffer: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buffer.len() {
        match reader.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(count) => filled += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(filled)
}

fn push_bounded_tick(ticks: &mut VecDeque<Tick>, tick: Tick, retain_ms: u64) {
    if retain_ms != u64::MAX {
        let cutoff = tick.unix_ms.saturating_sub(retain_ms);
        while ticks.front().is_some_and(|front| front.unix_ms < cutoff) {
            ticks.pop_front();
        }
    }
    ticks.push_back(tick);
    while ticks.len() > replay_tick_limit() {
        ticks.pop_front();
    }
}

fn push_bounded_event(events: &mut VecDeque<HistoryEvent>, event: HistoryEvent) {
    events.push_back(event);
    while events.len() > MAX_REPLAY_EVENTS {
        events.pop_front();
    }
}

/// Responder array used by a ROUTE payload, exposing only known addresses.
pub fn route_addresses(route: &Route, active_hops: u8) -> [Option<IpAddr>; MAX_HOPS] {
    let mut addresses = [None; MAX_HOPS];
    for (index, slot) in addresses.iter_mut().enumerate() {
        let ttl = index as u8 + 1;
        if ttl <= active_hops {
            *slot = route.get(ttl);
        }
    }
    addresses
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::crc32;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            for _ in 0..100 {
                let serial = NEXT.fetch_add(1, Ordering::Relaxed);
                let path = std::env::temp_dir().join(format!(
                    "mtrg-history-unit-{}-{tag}-{serial}",
                    std::process::id()
                ));
                match fs::create_dir(&path) {
                    Ok(()) => return Self(path),
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(error) => panic!("cannot create temp dir: {error}"),
                }
            }
            panic!("cannot find a unique temp dir");
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn meta() -> HistoryMeta {
        HistoryMeta::new(4, false, 1000, 1_700_000_000_000, "example.com")
    }

    fn tick(unix_ms: u64, rtts: &[Option<u16>]) -> Tick {
        let mut tick = Tick {
            unix_ms,
            ..Tick::default()
        };
        for (index, rtt) in rtts.iter().enumerate() {
            let ttl = index as u8 + 1;
            tick.set_active(ttl, true);
            tick.set_rtt(ttl, *rtt);
        }
        tick
    }

    fn read_bytes(path: &Path) -> Vec<u8> {
        fs::read(path).expect("read file")
    }

    #[derive(Default)]
    struct CountingWrite {
        calls: usize,
        bytes: Vec<u8>,
    }

    impl Write for CountingWrite {
        fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
            self.calls += 1;
            self.bytes.extend_from_slice(buffer);
            Ok(buffer.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn block_is_written_in_one_call_with_the_documented_layout() {
        // A valid one-hop ROUTE payload: the reader must accept the bytes that
        // the single-buffer writer produced.
        let mut payload = [0_u8; ROUTE_FIXED_LEN + 4];
        payload[0..8].copy_from_slice(&1_700_000_000_000_u64.to_le_bytes());
        payload[8] = 1;
        payload[9] = 0;
        payload[10..14].copy_from_slice(&[10, 0, 0, 1]);

        let mut sink = CountingWrite::default();
        write_block_to(&mut sink, BlockKind::Route, 1, &payload, 0xA1B2_C3D4).expect("write");
        assert_eq!(sink.calls, 1, "a block must reach the file in one write");

        // The encoding is exactly header then payload, with CRC over
        // header[4..12] plus the payload, matching the documented wire format.
        let mut expected = Vec::new();
        expected.extend_from_slice(&BLOCK_MAGIC);
        expected.push(BlockKind::Route.as_u8());
        expected.push(1);
        expected.extend_from_slice(&(payload.len() as u16).to_le_bytes());
        expected.extend_from_slice(&0xA1B2_C3D4_u32.to_le_bytes());
        expected.extend_from_slice(&[0_u8; 4]);
        expected.extend_from_slice(&payload);
        let mut crc = Crc32::new();
        crc.update(&expected[4..12]);
        crc.update(&expected[BLOCK_HEADER_LEN..]);
        expected[12..16].copy_from_slice(&crc.finalize().to_le_bytes());
        assert_eq!(sink.bytes, expected, "block bytes changed");

        let mut cursor = io::Cursor::new(sink.bytes);
        match read_block(&mut cursor, 0, &meta()) {
            Ok(Some(ParsedBlock::Route {
                unix_ms,
                active_hops,
                route,
                ..
            })) => {
                assert_eq!(unix_ms, 1_700_000_000_000);
                assert_eq!(active_hops, 1);
                assert_eq!(route.get(1), Some(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1))));
            }
            Ok(Some(_)) => panic!("round trip decoded the wrong block kind"),
            Ok(None) => panic!("round trip ended before the block"),
            Err(error) => panic!("round trip failed: {error}"),
        }
    }

    #[test]
    fn replay_reserve_is_derived_from_the_file_length_and_capped() {
        let header = HEADER_LEN as u64;
        assert_eq!(replay_reserve_ticks(header, 30, u64::MAX), 0);
        let tick_block = (BLOCK_HEADER_LEN + TICK_FIXED_LEN + 2 * 30) as u64;
        assert_eq!(
            replay_reserve_ticks(header + 10 * tick_block, 30, u64::MAX),
            10
        );
        // A 4 GiB file claims far more ticks than replay may hold; the
        // reservation is capped by the same limit the loader enforces.
        assert_eq!(
            replay_reserve_ticks(MAX_FILE_BYTES, 64, u64::MAX),
            replay_tick_limit()
        );
        assert_eq!(
            replay_reserve_ticks(u64::MAX, 64, u64::MAX),
            replay_tick_limit()
        );
        // A short retention window never reserves a week-sized deque, even
        // when the file is large enough to hold one.
        assert_eq!(
            replay_reserve_ticks(MAX_FILE_BYTES, 64, timefmt::MS_PER_HOUR),
            (timefmt::MS_PER_HOUR / MIN_INTERVAL_MS) as usize + 1
        );
        assert!(replay_tick_limit() <= MAX_REPLAY_TICKS as usize);
    }

    #[test]
    fn small_replay_file_loads_with_a_small_reservation() {
        let dir = TempDir::new("small-reserve");
        let path = dir.0.join("small.mtrg");
        let mut writer = HistoryWriter::create(&path, &meta()).expect("writer");
        for index in 0..3_u64 {
            writer
                .write_tick(&tick(
                    1_700_000_000_000 + index * 1000,
                    &[Some(index as u16 + 1)],
                ))
                .expect("tick");
        }
        writer.finish(1_700_000_003_000).expect("finish");

        let mut reader = HistoryReader::open(&path).expect("open");
        let reserve = replay_reserve_ticks(
            reader.file_len(),
            reader.meta().max_hops,
            24 * timefmt::MS_PER_HOUR,
        );
        let loaded = reader.load(24).expect("load");
        assert_eq!(loaded.ticks.len(), 3);
        assert_eq!(loaded.ticks[0].rtt(1), Some(1));
        assert_eq!(loaded.ticks[2].rtt(1), Some(3));
        assert!(reserve < 1024, "small file reserved {reserve} rows");
        assert!(
            loaded.ticks.capacity() < 1024,
            "small file reserved {} rows at load",
            loaded.ticks.capacity()
        );
        assert!(loaded.ticks.capacity() >= loaded.ticks.len());
    }

    fn write_bytes(path: &Path, bytes: &[u8]) {
        fs::write(path, bytes).expect("write file");
    }

    fn fix_block_crc(bytes: &mut [u8]) {
        let payload_len = usize::from(u16::from_le_bytes([bytes[6], bytes[7]]));
        let mut crc = Crc32::new();
        crc.update(&bytes[4..12]);
        crc.update(&bytes[BLOCK_HEADER_LEN..BLOCK_HEADER_LEN + payload_len]);
        bytes[12..16].copy_from_slice(&crc.finalize().to_le_bytes());
    }

    #[test]
    fn route_payload_is_validated_before_addresses_are_indexed() {
        let dir = TempDir::new("route-active-hops");
        let path = dir.0.join("route.mtrg");
        let mut writer = HistoryWriter::create(&path, &meta()).expect("writer");
        let mut route = Route::default();
        route.set(1, Some(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1))));
        writer
            .write_route(1_700_000_000_000, 1, &route)
            .expect("route");
        writer.finish(1_700_000_001_000).expect("finish");
        let original = read_bytes(&path);
        let route_offset = HEADER_LEN;
        let route_len = BLOCK_HEADER_LEN + ROUTE_FIXED_LEN + 4;
        assert_eq!(original[route_offset + 4], BlockKind::Route.as_u8());
        assert_eq!(original[route_offset + 5], 1);
        assert_eq!(
            usize::from(u16::from_le_bytes([
                original[route_offset + 6],
                original[route_offset + 7],
            ])),
            ROUTE_FIXED_LEN + 4
        );

        // 0 and > max_hops are out of range; 2 and 4 differ from hop_count.
        for active_hops in [0_u8, 2, 4, 5, 64] {
            let mut block = original[route_offset..route_offset + route_len].to_vec();
            block[BLOCK_HEADER_LEN + 8] = active_hops;
            fix_block_crc(&mut block);
            let mut cursor = io::Cursor::new(block);
            match read_block(&mut cursor, route_offset as u64, &meta()) {
                Err(HistoryError::InvalidBlock { offset, .. }) => {
                    assert_eq!(offset, route_offset as u64);
                }
                Ok(Some(_)) => panic!("active_hops {active_hops} was accepted"),
                Ok(None) => panic!("active_hops {active_hops} ended the block early"),
                Err(error) => panic!("active_hops {active_hops} gave {error}"),
            }
        }
    }

    #[test]
    fn format_sizes_match_the_documentation() {
        assert_eq!(FILE_MAGIC, *b"MTRGv1\0\0");
        assert_eq!(VERSION, 3);
        assert_eq!(HEADER_LEN, 128);
        assert_eq!(BLOCK_MAGIC, *b"MB01");
        assert_eq!(BLOCK_HEADER_LEN, 16);
        assert_eq!(MAX_BLOCK_PAYLOAD, 2048);
        assert_eq!(MAX_TARGET_FIELD_LEN, 63);
        assert_eq!(TICK_FIXED_LEN, 16);
        assert_eq!(ROUTE_FIXED_LEN, 10);
        assert_eq!(INTERVAL_PAYLOAD_LEN, 12);
        assert_eq!(END_PAYLOAD_LEN, 24);
        assert_eq!(END_RESERVED_BYTES, 64);
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn replay_ignores_bytes_appended_after_open() {
        let dir = TempDir::new("growing-source");
        let path = dir.0.join("growing.mtrg");
        let mut writer = HistoryWriter::create(&path, &meta()).expect("writer");
        writer
            .write_tick(&tick(1_700_000_001_000, &[Some(1)]))
            .expect("first tick");
        drop(writer);

        let other = dir.0.join("later.mtrg");
        let mut writer = HistoryWriter::create(&other, &meta()).expect("other writer");
        writer
            .write_tick(&tick(1_700_000_002_000, &[Some(2)]))
            .expect("later tick");
        drop(writer);

        let mut reader = HistoryReader::open(&path).expect("open");
        let appended = read_bytes(&other)[HEADER_LEN..].to_vec();
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .expect("append source");
        file.write_all(&appended).expect("append");
        file.flush().expect("flush append");

        let loaded = reader.load(24).expect("load");
        assert_eq!(loaded.ticks.len(), 1, "appended tick was read");
        assert_eq!(loaded.ticks[0].unix_ms, 1_700_000_001_000);
        assert_eq!(loaded.truncated_at, None);
    }

    #[test]
    fn non_regular_history_paths_are_rejected() {
        let dir = TempDir::new("non-regular");
        let error = HistoryReader::open(&dir.0).expect_err("directory must be rejected");
        match error {
            HistoryError::Io(error) => assert_eq!(error.kind(), io::ErrorKind::InvalidInput),
            other => panic!("unexpected error: {other}"),
        }
    }

    #[test]
    fn block_kind_round_trips() {
        for kind in [
            BlockKind::Tick,
            BlockKind::Route,
            BlockKind::Interval,
            BlockKind::End,
        ] {
            assert_eq!(BlockKind::from_u8(kind.as_u8()), Some(kind));
        }
        assert_eq!(BlockKind::from_u8(0), None);
        assert_eq!(BlockKind::from_u8(5), None);
    }

    #[test]
    fn writer_round_trips_blocks_and_reader_preserves_them() {
        let dir = TempDir::new("roundtrip");
        let path = dir.0.join("session.mtrg");
        let mut writer = HistoryWriter::create_with_cap(&path, &meta(), 1 << 20).expect("writer");
        let mut route = Route::default();
        route.set(1, Some(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1))));
        route.set(2, Some(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2))));
        writer
            .write_route(1_700_000_000_001, 2, &route)
            .expect("route");
        writer
            .write_tick(&tick(1_700_000_000_001, &[Some(1), Some(8)]))
            .expect("tick");
        writer
            .write_interval(1_700_000_000_500, 500)
            .expect("interval");
        writer.finish(1_700_000_001_000).expect("finish");
        assert!(writer.is_finished());
        assert_eq!(writer.ticks_written(), 1);

        let mut reader = HistoryReader::open(&path).expect("reader");
        assert_eq!(reader.meta(), &meta());
        assert_eq!(reader.file_len(), writer.bytes_written());
        let loaded = reader.load(24).expect("load");
        assert_eq!(loaded.meta, meta());
        assert_eq!(loaded.ticks.len(), 1);
        assert_eq!(loaded.ticks[0].rtt(1), Some(1));
        assert_eq!(loaded.ticks[0].rtt(2), Some(8));
        assert_eq!(loaded.events.len(), 2);
        match &loaded.events[0] {
            HistoryEvent::Route { route, .. } => {
                assert_eq!(route.get(1), Some(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1))));
            }
            _ => panic!("expected route event"),
        }
        match &loaded.events[1] {
            HistoryEvent::Interval { interval_ms, .. } => assert_eq!(*interval_ms, 500),
            _ => panic!("expected interval event"),
        }
        assert_eq!(loaded.truncated_at, None);
        assert_eq!(loaded.trailing_bytes, 0);
    }

    #[test]
    fn v3_ipv6_route_round_trips_cleanly() {
        let dir = TempDir::new("ipv6-roundtrip");
        let path = dir.0.join("session.mtrg");
        let mut writer = HistoryWriter::create(&path, &meta()).expect("create");
        let mut route = Route::default();
        let hop1 = IpAddr::V6("2001:db8::1".parse().expect("v6"));
        let hop2 = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 2));
        let hop3 = IpAddr::V6("2001:db8::3".parse().expect("v6"));
        route.set(1, Some(hop1));
        route.set(2, Some(hop2));
        route.set(3, Some(hop3));
        writer
            .write_route(1_700_000_000_001, 3, &route)
            .expect("route");
        writer.finish(1_700_000_000_002).expect("finish");

        let mut reader = HistoryReader::open(&path).expect("reader");
        let loaded = reader.load(24).expect("load");
        assert_eq!(loaded.truncated_at, None);
        match &loaded.events[0] {
            HistoryEvent::Route {
                active_hops, route, ..
            } => {
                assert_eq!(*active_hops, 3);
                assert_eq!(route.get(1), Some(hop1));
                assert_eq!(route.get(2), Some(hop2));
                assert_eq!(route.get(3), Some(hop3));
            }
            _ => panic!("expected route event"),
        }
    }

    #[test]
    fn writer_clamps_backwards_and_duplicate_timestamps() {
        let dir = TempDir::new("clamp");
        let path = dir.0.join("clamp.mtrg");
        let mut writer = HistoryWriter::create(&path, &meta()).expect("writer");
        writer
            .write_tick(&tick(1_700_000_000_000, &[Some(5)]))
            .expect("t1");
        writer
            .write_tick(&tick(1_699_999_999_000, &[Some(6)]))
            .expect("t2");
        writer
            .write_tick(&tick(1_699_999_999_000, &[Some(7)]))
            .expect("t3");
        writer.finish(1_699_999_000_000).expect("finish");
        let loaded = HistoryReader::open(&path)
            .expect("open")
            .load(24)
            .expect("load");
        let times: Vec<u64> = loaded.ticks.iter().map(|tick| tick.unix_ms).collect();
        assert!(times[0] < times[1]);
        assert!(times[1] < times[2]);
        assert_eq!(times[1], times[0] + 1);
        assert_eq!(times[2], times[1] + 1);
    }

    #[test]
    fn cap_stops_before_end_reservation_and_finishes_cleanly() {
        let dir = TempDir::new("cap");
        let path = dir.0.join("cap.mtrg");
        let cap = 512;
        let mut writer = HistoryWriter::create_with_cap(&path, &meta(), cap).expect("writer");
        let mut full_at = None;
        for index in 0..100 {
            match writer.write_tick(&tick(1_700_000_000_000 + index, &[Some(1)])) {
                Ok(()) => {}
                Err(HistoryError::Full) => {
                    full_at = Some(index);
                    break;
                }
                Err(error) => panic!("unexpected error: {error}"),
            }
        }
        assert!(full_at.is_some(), "writer never hit the cap");
        writer.finish(1_700_000_002_000).expect("finish");
        assert!(writer.bytes_written() <= cap);
        let loaded = HistoryReader::open(&path)
            .expect("open")
            .load(24)
            .expect("load");
        assert!(!loaded.ticks.is_empty());
        assert_eq!(loaded.truncated_at, None);
    }

    #[test]
    fn cap_below_header_and_end_reservation_is_rejected_without_a_file() {
        let dir = TempDir::new("tiny-cap");
        let path = dir.0.join("tiny.mtrg");
        for cap in [0_u64, 1, HEADER_LEN as u64 + END_RESERVED_BYTES - 1] {
            match HistoryWriter::create_with_cap(&path, &meta(), cap) {
                Err(HistoryError::Limit(_)) => {}
                other => panic!("cap {cap} was not rejected: {other:?}"),
            }
            assert!(!path.exists(), "cap {cap} left a file behind");
        }
        let writer =
            HistoryWriter::create_with_cap(&path, &meta(), HEADER_LEN as u64 + END_RESERVED_BYTES);
        assert!(
            writer.is_ok(),
            "the minimum representable cap must be usable"
        );
        writer
            .expect("writer")
            .finish(1_700_000_001_000)
            .expect("finish");
    }

    #[test]
    fn oversized_declared_length_is_rejected_without_allocation() {
        let dir = TempDir::new("oversized");
        let path = dir.0.join("oversized.mtrg");
        let mut writer = HistoryWriter::create(&path, &meta()).expect("writer");
        writer
            .write_tick(&tick(1_700_000_000_000, &[Some(1)]))
            .expect("tick");
        writer.finish(1_700_000_001_000).expect("finish");
        drop(writer);

        let mut bytes = read_bytes(&path);
        // Block header starts at 128; payload_len is at 0x06.
        bytes[HEADER_LEN + 6] = 0xFF;
        bytes[HEADER_LEN + 7] = 0xFF;
        write_bytes(&path, &bytes);

        let loaded = HistoryReader::open(&path)
            .expect("open")
            .load(24)
            .expect("load");
        assert!(loaded.ticks.is_empty());
        assert_eq!(loaded.truncated_at, Some(HEADER_LEN as u64));
    }

    #[test]
    fn truncated_tail_keeps_the_valid_prefix() {
        let dir = TempDir::new("truncated");
        let path = dir.0.join("truncated.mtrg");
        let mut writer = HistoryWriter::create(&path, &meta()).expect("writer");
        writer
            .write_tick(&tick(1_700_000_000_000, &[Some(1)]))
            .expect("tick");
        writer
            .write_tick(&tick(1_700_000_001_000, &[Some(2)]))
            .expect("tick");
        writer.finish(1_700_000_002_000).expect("finish");
        let original = read_bytes(&path);

        let mut truncated = original.clone();
        truncated.truncate(truncated.len() - 10);
        write_bytes(&path, &truncated);
        let loaded = HistoryReader::open(&path)
            .expect("open")
            .load(24)
            .expect("load");
        assert_eq!(loaded.ticks.len(), 2);
        assert!(loaded.truncated_at.is_some());
    }

    #[test]
    fn header_corruption_is_rejected_field_by_field() {
        let dir = TempDir::new("header");
        let path = dir.0.join("header.mtrg");
        let mut writer = HistoryWriter::create(&path, &meta()).expect("writer");
        writer
            .write_tick(&tick(1_700_000_000_000, &[Some(1)]))
            .expect("tick");
        writer.finish(1_700_000_001_000).expect("finish");
        let original = read_bytes(&path);

        let mutations: [(usize, &[u8]); 8] = [
            (0, &[0x00]),         // magic
            (8, &[0x04]),         // version
            (10, &[0x7f]),        // header length
            (12, &[0x00]),        // max_hops
            (13, &[0x02]),        // unknown flags
            (14, &[50, 0, 0, 0]), // interval below the minimum
            (26, &[64]),          // target_len larger than 63
            (38, &[1]),           // target field leaves non-zero padding
        ];
        for (offset, replacement) in mutations {
            let mut bytes = original.clone();
            bytes[offset..offset + replacement.len()].copy_from_slice(replacement);
            write_bytes(&path, &bytes);
            let result = HistoryReader::open(&path);
            assert!(result.is_err(), "header offset {offset} was accepted");
        }
        // Reserved and padding bytes must be zero.
        for offset in [0x5a, 0x7a, 0x7f] {
            let mut bytes = original.clone();
            bytes[offset] = 1;
            write_bytes(&path, &bytes);
            assert!(HistoryReader::open(&path).is_err(), "offset {offset}");
        }
        // The created timestamp and a valid target are data, not corruption.
        let mut bytes = original.clone();
        bytes[18..26].copy_from_slice(&42_u64.to_le_bytes());
        bytes[27] = b'E';
        write_bytes(&path, &bytes);
        let loaded = HistoryReader::open(&path)
            .expect("valid header")
            .load(24)
            .expect("load");
        assert_eq!(loaded.meta.created_unix_ms, 42);
        assert_eq!(loaded.meta.target, "Example.com");
    }

    #[test]
    fn legacy_v1_whole_ms_files_scale_to_tenths_on_load() {
        let dir = TempDir::new("legacy-v1");
        let path = dir.0.join("v1.mtrg");
        let mut writer = HistoryWriter::create(&path, &meta()).expect("writer");
        writer
            .write_tick(&tick(1_700_000_000_000, &[Some(12), None, Some(7000)]))
            .expect("tick");
        writer.finish(1_700_000_001_000).expect("finish");

        // Rewrite header version from v2 to legacy v1 (whole-ms slots).
        let mut bytes = read_bytes(&path);
        bytes[8..10].copy_from_slice(&LEGACY_VERSION.to_le_bytes());
        write_bytes(&path, &bytes);

        let loaded = HistoryReader::open(&path)
            .expect("v1 header accepted")
            .load(24)
            .expect("v1 load");
        assert_eq!(loaded.meta.version, LEGACY_VERSION);
        assert_eq!(loaded.ticks.len(), 1);
        assert_eq!(loaded.ticks[0].rtt(1), Some(120));
        assert_eq!(loaded.ticks[0].rtt(2), None);
        assert_eq!(loaded.ticks[0].rtt(3), Some(crate::model::NO_REPLY - 1));
    }

    #[test]
    fn block_corruption_keeps_prior_ticks_and_reports_offset() {
        let dir = TempDir::new("block");
        let path = dir.0.join("block.mtrg");
        let mut writer = HistoryWriter::create(&path, &meta()).expect("writer");
        writer
            .write_tick(&tick(1_700_000_000_000, &[Some(1)]))
            .expect("tick1");
        writer
            .write_tick(&tick(1_700_000_001_000, &[Some(2)]))
            .expect("tick2");
        writer.finish(1_700_000_002_000).expect("finish");
        let original = read_bytes(&path);
        let second_block = HEADER_LEN + (BLOCK_HEADER_LEN + TICK_FIXED_LEN + 8);

        for (offset, value) in [
            (second_block, 0x00),      // magic
            (second_block + 4, 0x09),  // kind
            (second_block + 5, 0x03),  // hop count
            (second_block + 6, 0xFF),  // payload length low byte
            (second_block + 12, 0x00), // crc
            (second_block + 24, 0xEE), // payload timestamp
        ] {
            let mut bytes = original.clone();
            bytes[offset] = value;
            write_bytes(&path, &bytes);
            let loaded = HistoryReader::open(&path)
                .expect("open")
                .load(24)
                .expect("load");
            assert_eq!(loaded.ticks.len(), 1, "offset {offset}");
            assert_eq!(loaded.truncated_at, Some(second_block as u64));
        }
    }

    #[test]
    fn duplicate_and_backwards_timestamps_are_corruption() {
        let dir = TempDir::new("nonmonotonic");
        let path = dir.0.join("nonmonotonic.mtrg");
        let mut writer = HistoryWriter::create(&path, &meta()).expect("writer");
        writer
            .write_tick(&tick(1_700_000_000_000, &[Some(1)]))
            .expect("t1");
        writer
            .write_tick(&tick(1_700_000_001_000, &[Some(2)]))
            .expect("t2");
        writer.finish(1_700_000_002_000).expect("finish");
        let original = read_bytes(&path);
        let second_block = HEADER_LEN + (BLOCK_HEADER_LEN + TICK_FIXED_LEN + 8);
        let second_payload = second_block + BLOCK_HEADER_LEN;

        for (offset, replace) in [
            (second_payload, 1_700_000_000_000_u64),
            (second_payload, 1_699_999_999_000_u64),
        ] {
            let mut bytes = original.clone();
            bytes[offset..offset + 8].copy_from_slice(&replace.to_le_bytes());
            let payload_len = usize::from(u16::from_le_bytes([
                bytes[second_block + 6],
                bytes[second_block + 7],
            ]));
            let mut crc = Crc32::new();
            crc.update(&bytes[second_block + 4..second_block + 12]);
            crc.update(&bytes[second_block + 16..second_block + 16 + payload_len]);
            bytes[second_block + 12..second_block + 16]
                .copy_from_slice(&crc.finalize().to_le_bytes());
            write_bytes(&path, &bytes);
            let loaded = HistoryReader::open(&path)
                .expect("open")
                .load(24)
                .expect("load");
            assert_eq!(loaded.ticks.len(), 1);
            assert_eq!(loaded.truncated_at, Some(second_block as u64));
        }
    }

    #[test]
    fn read_only_source_can_be_loaded() {
        let dir = TempDir::new("readonly");
        let path = dir.0.join("readonly.mtrg");
        let mut writer = HistoryWriter::create(&path, &meta()).expect("writer");
        writer
            .write_tick(&tick(1_700_000_000_000, &[Some(1)]))
            .expect("tick");
        writer.finish(1_700_000_001_000).expect("finish");
        drop(writer);
        let mut permissions = fs::metadata(&path).expect("metadata").permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&path, permissions).expect("chmod");

        let mut reader = HistoryReader::open(&path).expect("open");
        let loaded = reader.load(24).expect("load");
        assert_eq!(loaded.ticks.len(), 1);
    }

    #[test]
    fn replaced_path_still_reads_original_opened_inode() {
        let dir = TempDir::new("replaced");
        let path = dir.0.join("session.mtrg");
        let replacement = dir.0.join("replacement.mtrg");
        let mut writer = HistoryWriter::create(&path, &meta()).expect("writer");
        writer
            .write_tick(&tick(1_700_000_000_000, &[Some(1)]))
            .expect("tick");
        writer.finish(1_700_000_001_000).expect("finish");
        drop(writer);

        let mut reader = HistoryReader::open(&path).expect("open");
        fs::remove_file(&path).expect("remove original");
        let mut other = HistoryWriter::create(
            &replacement,
            &HistoryMeta::new(4, false, 1000, 1, "other.example"),
        )
        .expect("replacement writer");
        other
            .write_tick(&tick(1_700_000_000_500, &[Some(2)]))
            .expect("replacement tick");
        other.finish(1_700_000_002_000).expect("replacement finish");
        drop(other);
        fs::rename(&replacement, &path).expect("swap");

        let loaded = reader.load(24).expect("loads original opened file");
        assert_eq!(loaded.meta.target, "example.com");
        assert_eq!(loaded.ticks.len(), 1);
        assert_eq!(loaded.ticks[0].rtt(1), Some(1));
    }

    #[test]
    fn trailing_bytes_after_end_are_reported_but_ignored() {
        let dir = TempDir::new("trailing");
        let path = dir.0.join("trailing.mtrg");
        let mut writer = HistoryWriter::create(&path, &meta()).expect("writer");
        writer
            .write_tick(&tick(1_700_000_000_000, &[Some(1)]))
            .expect("tick");
        writer.finish(1_700_000_001_000).expect("finish");
        let mut bytes = read_bytes(&path);
        bytes.extend_from_slice(b"garbage!");
        write_bytes(&path, &bytes);
        let loaded = HistoryReader::open(&path)
            .expect("open")
            .load(24)
            .expect("load");
        assert_eq!(loaded.ticks.len(), 1);
        assert_eq!(loaded.trailing_bytes, 8);
        assert_eq!(loaded.truncated_at, None);
    }

    #[test]
    fn offset_mutation_fuzz_never_panics_and_stays_bounded() {
        let dir = TempDir::new("fuzz");
        let path = dir.0.join("fuzz.mtrg");
        let mut writer = HistoryWriter::create(&path, &meta()).expect("writer");
        let mut route = Route::default();
        route.set(1, Some(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1))));
        writer
            .write_route(1_700_000_000_000, 1, &route)
            .expect("route");
        writer
            .write_tick(&tick(1_700_000_001_000, &[Some(4)]))
            .expect("tick");
        writer.finish(1_700_000_002_000).expect("finish");
        let original = read_bytes(&path);

        for offset in 0..original.len() {
            let mut bytes = original.clone();
            bytes[offset] ^= 0x5A;
            write_bytes(&path, &bytes);
            if let Ok(mut reader) = HistoryReader::open(&path) {
                let loaded = reader.load(24).expect("mutation must not panic");
                assert!(loaded.ticks.len() <= MAX_REPLAY_TICKS as usize);
                assert!(loaded.events.len() <= MAX_REPLAY_EVENTS);
            }
        }
    }
}
