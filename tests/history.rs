//! Whole-file `.mtrg` integration tests: round-trip, corruption boundaries,
//! caps, truncation, read-only access, and a mutation fuzz loop.

use std::fs;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use mtrg::history::{
    BLOCK_HEADER_LEN, BlockKind, END_PAYLOAD_LEN, HEADER_LEN, HistoryError, HistoryEvent,
    HistoryMeta, HistoryReader, HistoryWriter, INTERVAL_PAYLOAD_LEN, MAX_BLOCK_PAYLOAD,
    ROUTE_FIXED_LEN, TICK_FIXED_LEN, VERSION,
};
use mtrg::model::{NO_REPLY, Route, Tick};
use mtrg::util::Crc32;

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        for _ in 0..100 {
            let serial = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "mtrg-history-test-{}-{tag}-{serial}",
                std::process::id()
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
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

fn meta(max_hops: u8) -> HistoryMeta {
    HistoryMeta::new(max_hops, false, 1000, 1_700_000_000_000, "example.com")
}

fn tick(unix_ms: u64, mask: u64, rtts: &[u16]) -> Tick {
    let mut tick = Tick {
        unix_ms,
        active_mask: mask,
        ..Tick::default()
    };
    for (slot, rtt) in rtts.iter().copied().enumerate().take(64) {
        if mask & (1_u64 << slot) != 0 {
            tick.rtt_tenths[slot] = rtt;
        }
    }
    tick
}

fn write_sample(path: &Path, max_hops: u8, cap: u64) -> (Vec<Tick>, Route) {
    let mut writer = HistoryWriter::create_with_cap(path, &meta(max_hops), cap).expect("writer");
    let mut route = Route::default();
    for ttl in 1..=max_hops {
        let octet = ttl % 250;
        route.set(
            ttl,
            Some(std::net::IpAddr::V4(Ipv4Addr::new(10, 0, 0, octet.max(1)))),
        );
    }
    writer
        .write_route(1_700_000_000_500, max_hops, &route)
        .expect("route");
    let mut ticks = Vec::new();
    for index in 0..3_u64 {
        let mask = if index % 2 == 0 {
            if max_hops == 64 {
                u64::MAX
            } else {
                (1_u64 << max_hops) - 1
            }
        } else if max_hops == 1 {
            1
        } else {
            (1_u64 << (max_hops / 2)) - 1
        };
        let mut rtts = vec![NO_REPLY; usize::from(max_hops)];
        for (slot, rtt) in rtts.iter_mut().enumerate() {
            if mask & (1_u64 << slot) != 0 {
                *rtt = if slot % 4 == 3 {
                    NO_REPLY
                } else {
                    (index as u16 + slot as u16) * 2 + 1
                };
            }
        }
        let value = tick(1_700_000_001_000 + index * 1000, mask, &rtts);
        writer.write_tick(&value).expect("tick");
        ticks.push(value);
    }
    writer
        .write_interval(1_700_000_010_000, 500)
        .expect("interval");
    writer.finish(1_700_000_020_000).expect("finish");
    (ticks, route)
}

fn read_bytes(path: &Path) -> Vec<u8> {
    fs::read(path).expect("read bytes")
}

fn write_bytes(path: &Path, bytes: &[u8]) {
    fs::write(path, bytes).expect("write bytes");
}

fn fix_crc(bytes: &mut [u8], block_offset: usize) {
    let payload_len = usize::from(u16::from_le_bytes([
        bytes[block_offset + 6],
        bytes[block_offset + 7],
    ]));
    let mut crc = Crc32::new();
    crc.update(&bytes[block_offset + 4..block_offset + 12]);
    crc.update(
        &bytes[block_offset + BLOCK_HEADER_LEN..block_offset + BLOCK_HEADER_LEN + payload_len],
    );
    bytes[block_offset + 12..block_offset + 16].copy_from_slice(&crc.finalize().to_le_bytes());
}

/// Write a valid file with one tick before and after a ROUTE block, then
/// replace the ROUTE block's `active_hops` with `active_hops` and re-sign it.
fn write_crafted_route(path: &Path, max_hops: u8, active_hops: u8) -> usize {
    let mut writer = HistoryWriter::create(path, &meta(max_hops)).expect("writer");
    let mask = (1_u64 << max_hops) - 1;
    let rtts = vec![1_u16; usize::from(max_hops)];
    writer
        .write_tick(&tick(1_700_000_000_000, mask, &rtts))
        .expect("tick before route");
    let mut route = Route::default();
    for ttl in 1..=max_hops {
        route.set(
            ttl,
            Some(std::net::IpAddr::V4(Ipv4Addr::new(10, 0, 0, ttl.max(1)))),
        );
    }
    writer
        .write_route(1_700_000_000_500, max_hops, &route)
        .expect("route");
    writer
        .write_tick(&tick(1_700_000_001_000, mask, &rtts))
        .expect("tick after route");
    writer.finish(1_700_000_002_000).expect("finish");

    let mut bytes = read_bytes(path);
    let route_offset = HEADER_LEN + BLOCK_HEADER_LEN + TICK_FIXED_LEN + 2 * usize::from(max_hops);
    assert_eq!(bytes[route_offset + 4], BlockKind::Route.as_u8());
    assert_eq!(bytes[route_offset + 5], max_hops);
    assert_eq!(
        usize::from(u16::from_le_bytes([
            bytes[route_offset + 6],
            bytes[route_offset + 7],
        ])),
        ROUTE_FIXED_LEN + 4 * usize::from(max_hops)
    );
    bytes[route_offset + BLOCK_HEADER_LEN + 8] = active_hops;
    fix_crc(&mut bytes, route_offset);
    write_bytes(path, &bytes);
    route_offset
}

#[test]
fn round_trip_works_for_every_hop_count() {
    let dir = TempDir::new("hop-counts");
    for max_hops in [1_u8, 2, 3, 7, 30, 64] {
        let path = dir.0.join(format!("hops-{max_hops}.mtrg"));
        let (ticks, route) = write_sample(&path, max_hops, 1 << 20);
        let mut reader = HistoryReader::open(&path).expect("open");
        assert_eq!(reader.meta().max_hops, max_hops);
        let loaded = reader.load(24).expect("load");
        assert_eq!(loaded.meta.max_hops, max_hops);
        assert_eq!(loaded.ticks.len(), 3);
        assert_eq!(loaded.events.len(), 2);
        for (actual, expected) in loaded.ticks.iter().zip(ticks.iter()) {
            assert_eq!(actual.unix_ms, expected.unix_ms);
            assert_eq!(actual.active_mask, expected.active_mask);
            assert_eq!(actual.rtt_tenths, expected.rtt_tenths);
        }
        match &loaded.events[0] {
            HistoryEvent::Route {
                active_hops,
                route: loaded_route,
                ..
            } => {
                assert_eq!(*active_hops, max_hops);
                for ttl in 1..=max_hops {
                    assert_eq!(loaded_route.get(ttl), route.get(ttl));
                }
            }
            _ => panic!("expected a route event"),
        }
        match &loaded.events[1] {
            HistoryEvent::Interval { interval_ms, .. } => assert_eq!(*interval_ms, 500),
            _ => panic!("expected an interval event"),
        }
        assert_eq!(loaded.truncated_at, None);
        assert_eq!(loaded.trailing_bytes, 0);
    }
}

#[test]
fn every_validated_header_field_is_rejected_when_corrupt() {
    let dir = TempDir::new("headers");
    let path = dir.0.join("session.mtrg");
    write_sample(&path, 3, 1 << 20);
    let original = read_bytes(&path);

    let corruptions: &[(usize, &[u8])] = &[
        (0, &[0]),
        (7, &[1]),
        (8, &[0]),
        (8, &[4]),
        (10, &[0x7F]),
        (12, &[0]),
        (12, &[65]),
        (13, &[2]),
        (14, &[0, 0, 0, 0]),
        (26, &[64]),
        (38, &[1]),
        (0x5A, &[1]),
        (0x7A, &[1]),
        (0x7F, &[1]),
    ];
    for (offset, replacement) in corruptions {
        let mut bytes = original.clone();
        bytes[*offset..*offset + replacement.len()].copy_from_slice(replacement);
        write_bytes(&path, &bytes);
        assert!(
            HistoryReader::open(&path).is_err(),
            "corruption at header offset {offset} was accepted"
        );
    }

    // A supported version and a valid target are data, not corruption.
    let mut bytes = original.clone();
    bytes[8..10].copy_from_slice(&VERSION.to_le_bytes());
    write_bytes(&path, &bytes);
    HistoryReader::open(&path).expect("valid version");
}

#[test]
fn block_boundary_corruption_keeps_the_valid_prefix() {
    let dir = TempDir::new("blocks");
    let path = dir.0.join("session.mtrg");
    let (_, _) = write_sample(&path, 3, 1 << 20);
    let original = read_bytes(&path);
    let route_offset = HEADER_LEN;
    let route_len = BLOCK_HEADER_LEN + ROUTE_FIXED_LEN + 4 * 3;
    let first_tick = route_offset + route_len;
    let tick_len = BLOCK_HEADER_LEN + TICK_FIXED_LEN + 2 * 3;

    let second_tick = first_tick + tick_len;
    let mutations: &[(usize, &[u8], usize)] = &[
        (route_offset, &[0, 0, 0, 0], 0),                      // magic
        (route_offset + 4, &[0], 0),                           // kind
        (route_offset + 4, &[9], 0),                           // unknown kind
        (route_offset + 5, &[0], 0),                           // route hop_count
        (route_offset + 6, &[0xFF, 0xFF], 0),                  // oversized length
        (first_tick, &[0], 0),                                 // first tick magic
        (first_tick + 4, &[2], 0),                             // tick kind rewritten to route
        (first_tick + 5, &[1], 0),                             // hop_count mismatch
        (first_tick + 6, &[MAX_BLOCK_PAYLOAD as u8, 0x04], 0), // too large
        (first_tick + 12, &[0, 0, 0, 0], 0),                   // CRC
        (first_tick + BLOCK_HEADER_LEN + 3, &[0xFF], 0),       // payload timestamp
        (second_tick, &[0], 1),                                // second tick magic
    ];
    for (offset, replacement, expected_ticks) in mutations {
        let mut bytes = original.clone();
        bytes[*offset..*offset + replacement.len()].copy_from_slice(replacement);
        write_bytes(&path, &bytes);
        let loaded = HistoryReader::open(&path)
            .expect("open")
            .load(24)
            .expect("load");
        assert_eq!(loaded.ticks.len(), *expected_ticks, "offset {offset}");
        assert!(loaded.truncated_at.is_some(), "offset {offset}");
    }

    // CRC must cover the payload and the header fields.
    let mut bytes = original.clone();
    bytes[first_tick + BLOCK_HEADER_LEN + TICK_FIXED_LEN] ^= 1;
    write_bytes(&path, &bytes);
    let loaded = HistoryReader::open(&path)
        .expect("open")
        .load(24)
        .expect("load");
    assert_eq!(loaded.ticks.len(), 0);

    let mut bytes = original.clone();
    bytes[first_tick + 12] ^= 1;
    write_bytes(&path, &bytes);
    let loaded = HistoryReader::open(&path)
        .expect("open")
        .load(24)
        .expect("load");
    assert_eq!(loaded.ticks.len(), 0);

    // Recompute the CRC after a payload change: the block becomes valid again.
    let mut bytes = original.clone();
    bytes[first_tick + BLOCK_HEADER_LEN + TICK_FIXED_LEN] ^= 1;
    fix_crc(&mut bytes, first_tick);
    write_bytes(&path, &bytes);
    let loaded = HistoryReader::open(&path)
        .expect("open")
        .load(24)
        .expect("load");
    assert_eq!(loaded.ticks.len(), 3);
    assert_eq!(loaded.truncated_at, None);
    assert_eq!(tick_len, BLOCK_HEADER_LEN + TICK_FIXED_LEN + 6);
}

#[test]
fn target_control_characters_are_rejected_by_reader_and_writer() {
    let dir = TempDir::new("target-control");
    let path = dir.0.join("session.mtrg");
    write_sample(&path, 1, 1 << 20);
    let original = read_bytes(&path);
    for byte in [0_u8, b'\n', b'\r', 0x1b, 0x7f] {
        let mut bytes = original.clone();
        bytes[27] = byte;
        write_bytes(&path, &bytes);
        assert!(
            HistoryReader::open(&path).is_err(),
            "control byte {byte:#04x} was accepted"
        );
    }

    for (index, target) in ["bad\0name", "bad\nname", "bad\x1bname"]
        .into_iter()
        .enumerate()
    {
        let bad_path = dir.0.join(format!("bad-{index}.mtrg"));
        let meta = HistoryMeta::new(1, false, 1000, 0, target);
        assert!(
            HistoryWriter::create(&bad_path, &meta).is_err(),
            "writer accepted {target:?}"
        );
    }
}

#[test]
fn target_bidi_and_separator_characters_are_rejected() {
    let dir = TempDir::new("target-bidi");
    let path = dir.0.join("session.mtrg");
    write_sample(&path, 1, 1 << 20);
    let original = read_bytes(&path);
    let forbidden = [
        '\u{061C}', '\u{200E}', '\u{200F}', '\u{2028}', '\u{2029}', '\u{202A}', '\u{202B}',
        '\u{202C}', '\u{202D}', '\u{202E}', '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}',
    ];
    for (index, ch) in forbidden.into_iter().enumerate() {
        let mut target = String::from("ok");
        target.push(ch);
        target.push_str("example");
        let bad_path = dir.0.join(format!("bad-bidi-{index}.mtrg"));
        let meta = HistoryMeta::new(1, false, 1000, 0, &target);
        assert!(
            HistoryWriter::create(&bad_path, &meta).is_err(),
            "writer accepted {ch:?}"
        );

        let bytes = target.as_bytes();
        assert!(bytes.len() <= 63);
        let mut altered = original.clone();
        altered[26] = bytes.len() as u8;
        altered[27..27 + bytes.len()].copy_from_slice(bytes);
        altered[27 + bytes.len()..0x5A].fill(0);
        write_bytes(&path, &altered);
        assert!(
            HistoryReader::open(&path).is_err(),
            "reader accepted {ch:?}"
        );
    }

    for (index, target) in ["café.example", "例え.テスト", "münchen.example"]
        .into_iter()
        .enumerate()
    {
        let valid_path = dir.0.join(format!("valid-{index}.mtrg"));
        let meta = HistoryMeta::new(1, false, 1000, 0, target);
        let writer = HistoryWriter::create(&valid_path, &meta).expect("printable target");
        drop(writer);
        let loaded = HistoryReader::open(&valid_path)
            .expect("open")
            .load(1)
            .expect("load");
        assert_eq!(loaded.meta.target, target);
    }
}

#[test]
fn truncated_tail_is_reported_and_prior_blocks_survive() {
    let dir = TempDir::new("truncation");
    let path = dir.0.join("session.mtrg");
    write_sample(&path, 3, 1 << 20);
    let original = read_bytes(&path);
    let route_len = BLOCK_HEADER_LEN + ROUTE_FIXED_LEN + 12;
    let tick_len = BLOCK_HEADER_LEN + TICK_FIXED_LEN + 6;
    let start = HEADER_LEN + route_len;

    for cut in 1..(tick_len + END_PAYLOAD_LEN + BLOCK_HEADER_LEN) {
        let mut bytes = original.clone();
        bytes.truncate(original.len() - cut);
        write_bytes(&path, &bytes);
        let loaded = HistoryReader::open(&path)
            .expect("open")
            .load(24)
            .expect("load");
        assert!(loaded.ticks.len() <= 3);
        if loaded.truncated_at.is_none() {
            // A clean cut exactly at a block boundary is not an error.
            assert_eq!(loaded.ticks.len(), 3);
        }
    }

    // Cutting into the first tick keeps the route event and no ticks.
    let mut bytes = original.clone();
    bytes.truncate(start + 4);
    write_bytes(&path, &bytes);
    let loaded = HistoryReader::open(&path)
        .expect("open")
        .load(24)
        .expect("load");
    assert_eq!(loaded.ticks.len(), 0);
    assert_eq!(loaded.events.len(), 1);
    assert_eq!(loaded.truncated_at, Some(start as u64));
}

#[test]
fn replay_retention_keeps_only_the_recent_window() {
    let dir = TempDir::new("retention");
    let path = dir.0.join("retention.mtrg");
    let mut writer =
        HistoryWriter::create(&path, &HistoryMeta::new(1, false, 1000, 0, "example.com"))
            .expect("writer");
    for hour in 0..3_u64 {
        writer
            .write_tick(&tick(hour * 3_600_000, 0b1, &[1]))
            .expect("tick");
    }
    writer.finish(10_800_000).expect("finish");

    let loaded = HistoryReader::open(&path)
        .expect("open")
        .load(1)
        .expect("load");
    assert_eq!(loaded.ticks.len(), 2);
    assert_eq!(loaded.ticks[0].unix_ms, 3_600_000);
    assert_eq!(loaded.ticks[1].unix_ms, 7_200_000);
}

#[test]
fn writer_cap_reserves_end_and_finishes_cleanly() {
    let dir = TempDir::new("cap");
    let path = dir.0.join("cap.mtrg");
    let cap = 600;
    let mut writer = HistoryWriter::create_with_cap(&path, &meta(3), cap).expect("writer");
    let mut route = Route::default();
    for ttl in 1..=3 {
        route.set(
            ttl,
            Some(std::net::IpAddr::V4(Ipv4Addr::new(10, 0, 0, ttl))),
        );
    }
    writer
        .write_route(1_700_000_000_500, 3, &route)
        .expect("route");
    let mut written = 0;
    for index in 0..100_u64 {
        match writer.write_tick(&tick(1_700_000_001_000 + index * 1000, 0b111, &[1, 2, 3])) {
            Ok(()) => written += 1,
            Err(HistoryError::Full) => break,
            Err(error) => panic!("unexpected error: {error}"),
        }
    }
    assert!(written > 0 && written < 100);
    writer.finish(1_700_000_100_000).expect("finish");
    assert!(writer.bytes_written() <= cap);
    assert!(path.metadata().expect("metadata").len() <= cap);

    let loaded = HistoryReader::open(&path)
        .expect("open")
        .load(24)
        .expect("load");
    assert_eq!(loaded.ticks.len() as u64, written);
    assert_eq!(loaded.truncated_at, None);
    assert!(
        loaded
            .events
            .iter()
            .any(|event| matches!(event, HistoryEvent::Route { .. }))
    );
}

#[test]
fn oversized_declared_lengths_are_rejected_without_reading() {
    let dir = TempDir::new("oversized");
    let path = dir.0.join("oversized.mtrg");
    write_sample(&path, 3, 1 << 20);
    let original = read_bytes(&path);
    let offset = HEADER_LEN + BLOCK_HEADER_LEN + ROUTE_FIXED_LEN + 12;

    for length in [0xFFFF_u16, 1025, MAX_BLOCK_PAYLOAD as u16 + 1] {
        let mut bytes = original.clone();
        bytes[offset + 6..offset + 8].copy_from_slice(&length.to_le_bytes());
        write_bytes(&path, &bytes);
        let loaded = HistoryReader::open(&path)
            .expect("open")
            .load(24)
            .expect("load");
        assert!(loaded.ticks.is_empty());
        assert_eq!(loaded.truncated_at, Some(offset as u64));
    }
}

#[test]
fn duplicate_and_backwards_ticks_are_rejected() {
    let dir = TempDir::new("monotonic");
    let path = dir.0.join("monotonic.mtrg");
    write_sample(&path, 3, 1 << 20);
    let original = read_bytes(&path);
    let route_len = BLOCK_HEADER_LEN + ROUTE_FIXED_LEN + 12;
    let tick_len = BLOCK_HEADER_LEN + TICK_FIXED_LEN + 6;
    let second = HEADER_LEN + route_len + tick_len;

    for replacement in [1_700_000_001_000_u64, 1_700_000_000_000] {
        let mut bytes = original.clone();
        bytes[second + BLOCK_HEADER_LEN..second + BLOCK_HEADER_LEN + 8]
            .copy_from_slice(&replacement.to_le_bytes());
        fix_crc(&mut bytes, second);
        write_bytes(&path, &bytes);
        let loaded = HistoryReader::open(&path)
            .expect("open")
            .load(24)
            .expect("load");
        assert_eq!(loaded.ticks.len(), 1);
        assert_eq!(loaded.truncated_at, Some(second as u64));
    }
}

#[test]
fn crafted_route_payload_is_rejected_without_panicking() {
    let dir = TempDir::new("crafted-route");
    for (max_hops, active_hops) in [(1_u8, 64_u8), (3, 0), (3, 2), (3, 4), (3, 64)] {
        let path = dir.0.join(format!("crafted-{max_hops}-{active_hops}.mtrg"));
        let route_offset = write_crafted_route(&path, max_hops, active_hops);

        let mut reader = HistoryReader::open(&path).expect("open");
        let loaded = reader.load(24).expect("load must tolerate the bad route");
        assert_eq!(loaded.ticks.len(), 1, "max_hops {max_hops}");
        assert!(loaded.events.is_empty());
        assert_eq!(loaded.truncated_at, Some(route_offset as u64));
        assert_eq!(loaded.trailing_bytes, 0);
    }
}

#[test]
fn route_payload_mutations_with_valid_crc_never_panic() {
    let dir = TempDir::new("route-mutations");
    let path = dir.0.join("session.mtrg");
    write_sample(&path, 3, 1 << 20);
    let original = read_bytes(&path);
    let route_offset = HEADER_LEN;
    let payload_len = usize::from(u16::from_le_bytes([
        original[route_offset + 6],
        original[route_offset + 7],
    ]));
    assert_eq!(payload_len, ROUTE_FIXED_LEN + 12);

    for index in 0..payload_len {
        for value in [0x00_u8, 0x7F, 0xFF] {
            let mut bytes = original.clone();
            bytes[route_offset + BLOCK_HEADER_LEN + index] = value;
            fix_crc(&mut bytes, route_offset);
            write_bytes(&path, &bytes);

            let mut reader = HistoryReader::open(&path).expect("open");
            let loaded = reader.load(24).expect("load must not panic");
            assert!(loaded.ticks.len() <= 3);
            assert!(loaded.events.len() <= 2);
        }
    }
}

fn block_offsets(bytes: &[u8]) -> Vec<(usize, BlockKind)> {
    let mut offset = HEADER_LEN;
    let mut blocks = Vec::new();
    while offset + BLOCK_HEADER_LEN <= bytes.len() {
        if bytes[offset..offset + 4] != *b"MB01" {
            break;
        }
        let kind = BlockKind::from_u8(bytes[offset + 4]).expect("block kind");
        let payload_len = usize::from(u16::from_le_bytes([bytes[offset + 6], bytes[offset + 7]]));
        blocks.push((offset, kind));
        offset += BLOCK_HEADER_LEN + payload_len;
    }
    blocks
}

fn set_block_timestamp(bytes: &mut [u8], offset: usize, unix_ms: u64) {
    bytes[offset + BLOCK_HEADER_LEN..offset + BLOCK_HEADER_LEN + 8]
        .copy_from_slice(&unix_ms.to_le_bytes());
    fix_crc(bytes, offset);
}

#[test]
fn non_tick_event_timestamps_must_not_move_backwards() {
    let dir = TempDir::new("event-monotonic");
    let path = dir.0.join("events.mtrg");
    let start = 1_700_000_000_000_u64;
    let mut writer = HistoryWriter::create(
        &path,
        &HistoryMeta::new(1, false, 1000, start, "example.com"),
    )
    .expect("writer");
    let mut route = Route::default();
    route.set(1, Some(std::net::IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1))));
    writer
        .write_tick(&tick(start + 1_000, 0b1, &[5]))
        .expect("tick1");
    writer.write_route(start + 2_000, 1, &route).expect("route");
    writer
        .write_tick(&tick(start + 3_000, 0b1, &[6]))
        .expect("tick2");
    writer.write_interval(start + 4_000, 500).expect("interval");
    writer.finish(start + 5_000).expect("finish");
    drop(writer);
    let original = read_bytes(&path);
    let blocks = block_offsets(&original);

    // (kind, expected ticks, expected events)
    let cases = [
        (BlockKind::Route, 1, 0),
        (BlockKind::Interval, 2, 1),
        (BlockKind::End, 2, 2),
    ];
    for (kind, ticks, events) in cases {
        let offset = blocks
            .iter()
            .find_map(|(offset, candidate)| (*candidate == kind).then_some(*offset))
            .expect("block");
        let mut bytes = original.clone();
        set_block_timestamp(&mut bytes, offset, start);
        write_bytes(&path, &bytes);

        let mut reader = HistoryReader::open(&path).expect("open");
        let loaded = reader.load(24).expect("load");
        assert_eq!(loaded.ticks.len(), ticks, "{kind:?}");
        assert_eq!(loaded.events.len(), events, "{kind:?}");
        assert_eq!(loaded.truncated_at, Some(offset as u64), "{kind:?}");
    }
}

#[test]
fn equal_non_tick_timestamps_are_allowed() {
    let dir = TempDir::new("event-equal");
    let path = dir.0.join("equal.mtrg");
    let start = 1_700_000_000_000_u64;
    let mut writer = HistoryWriter::create(
        &path,
        &HistoryMeta::new(1, false, 1000, start, "example.com"),
    )
    .expect("writer");
    let mut route = Route::default();
    route.set(1, Some(std::net::IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1))));
    writer
        .write_tick(&tick(start + 1_000, 0b1, &[5]))
        .expect("tick");
    writer.write_route(start + 1_000, 1, &route).expect("route");
    writer.write_interval(start + 1_000, 500).expect("interval");
    writer.finish(start + 1_000).expect("finish");
    drop(writer);

    let loaded = HistoryReader::open(&path)
        .expect("open")
        .load(24)
        .expect("load");
    assert_eq!(loaded.ticks.len(), 1);
    assert_eq!(loaded.events.len(), 2);
    assert_eq!(loaded.truncated_at, None);
}

#[test]
fn read_only_sources_load_without_writing_to_them() {
    let dir = TempDir::new("readonly");
    let path = dir.0.join("session.mtrg");
    write_sample(&path, 3, 1 << 20);
    let mut permissions = fs::metadata(&path).expect("metadata").permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&path, permissions).expect("chmod");
    let before = read_bytes(&path);

    let mut reader = HistoryReader::open(&path).expect("open");
    let loaded = reader.load(24).expect("load");
    assert_eq!(loaded.ticks.len(), 3);
    assert_eq!(read_bytes(&path), before);
}

#[test]
fn offset_mutation_fuzz_stays_bounded_and_never_panics() {
    let dir = TempDir::new("fuzz");
    let path = dir.0.join("session.mtrg");
    write_sample(&path, 2, 1 << 20);
    let original = read_bytes(&path);
    for offset in 0..original.len() {
        for mask in [0x01_u8, 0x80] {
            let mut bytes = original.clone();
            bytes[offset] ^= mask;
            write_bytes(&path, &bytes);
            if let Ok(mut reader) = HistoryReader::open(&path) {
                let loaded = reader.load(1).expect("mutation must not panic");
                assert!(loaded.ticks.len() <= 3);
                assert!(loaded.events.len() <= 2);
            }
        }
    }
}

#[test]
fn end_block_length_constant_matches_the_format() {
    assert_eq!(END_PAYLOAD_LEN, 24);
    assert_eq!(INTERVAL_PAYLOAD_LEN, 12);
    assert_eq!(BLOCK_HEADER_LEN, 16);
    assert_eq!(TICK_FIXED_LEN, 16);
    assert_eq!(ROUTE_FIXED_LEN, 10);
    assert_eq!(BlockKind::End.as_u8(), 4);
}
