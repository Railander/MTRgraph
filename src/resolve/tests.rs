use std::net::{IpAddr, Ipv4Addr};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use crate::config::IpVersion;
use crate::util::lock_recover;

use super::cache::sanitize_name;
use super::cymru::{DnsTxtOutcome, encode_cymru_query, parse_cymru_asn, parse_dns_txt_outcome};
use super::*;

#[test]
fn literal_family_checks_reject_mismatched_ip_versions() {
    let v4: IpAddr = "192.0.2.7".parse().expect("v4");
    let v6: IpAddr = "2001:db8::7".parse().expect("v6");
    assert_eq!(check_literal_family(v4, IpVersion::Auto).expect("auto"), v4);
    assert_eq!(check_literal_family(v4, IpVersion::V4).expect("v4"), v4);
    assert!(check_literal_family(v4, IpVersion::V6).is_err());
    assert_eq!(check_literal_family(v6, IpVersion::Auto).expect("auto"), v6);
    assert_eq!(check_literal_family(v6, IpVersion::V6).expect("v6"), v6);
    assert!(check_literal_family(v6, IpVersion::V4).is_err());
}

#[test]
fn cymru_ipv6_query_encodes_all_32_reversed_nibbles_and_filters_special_ranges() {
    let ip: IpAddr = "2001:4860:4860::8888".parse().expect("v6");
    let mut packet = [0_u8; 128];
    let len = encode_cymru_query(ip, 0xabcd, &mut packet).expect("encode");
    // Reconstruct dotted qname from wire labels at offset 12.
    let mut qname = String::new();
    let mut pos = 12;
    while packet[pos] != 0 {
        let label_len = usize::from(packet[pos]);
        pos += 1;
        if !qname.is_empty() {
            qname.push('.');
        }
        qname.push_str(std::str::from_utf8(&packet[pos..pos + label_len]).expect("ascii"));
        pos += label_len;
    }
    assert_eq!(pos + 5, len);
    assert_eq!(
        qname,
        "8.8.8.8.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.0.6.8.4.0.6.8.4.1.0.0.2.origin6.asn.cymru.com"
    );
    assert!(is_public_ipv6("2001:4860:4860::8888".parse().expect("v6")));
    for non_public in [
        "::",
        "::1",
        "ff02::1",
        "fe80::1",
        "fd00::1",
        "2001:db8::1",
        "3fff::1",
        "2001::1",
        "2001:2::1",
        "2001:10::1",
        "2001:20::1",
        "::ffff:192.168.1.1",
    ] {
        assert!(
            !is_public_ipv6(non_public.parse().expect("v6")),
            "{non_public} must skip ASN"
        );
    }
}

#[test]
fn disabled_ptr_resolver_never_looks_up() {
    let resolver = PtrResolver::new(false, None);
    resolver.request(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)));
    assert_eq!(
        resolver.lookup(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1))),
        None
    );
}

#[test]
fn ptr_cache_is_bounded_and_requests_are_idempotent() {
    let resolver = PtrResolver::new(true, None);
    for value in 0..(PTR_CACHE_CAPACITY * 2) {
        let address = Ipv4Addr::new(
            10,
            (value / 65_536) as u8,
            (value / 256 % 256) as u8,
            (value % 256) as u8,
        );
        resolver.request(IpAddr::V4(address));
    }
    assert!(resolver.cache_len() <= PTR_CACHE_CAPACITY);
    let _ = resolver.lookup(IpAddr::V4(Ipv4Addr::LOCALHOST));
}

#[test]
fn sanitize_name_strips_controls_and_bounds_length() {
    assert_eq!(
        sanitize_name("host.example\n").as_deref(),
        Some("host.example")
    );
    assert_eq!(sanitize_name("\u{7}\u{1b}"), None);
    assert_eq!(
        sanitize_name(&"a".repeat(300)).map(|name| name.len()),
        Some(128)
    );
    assert_eq!(sanitize_name("   "), None);
    assert_eq!(sanitize_name("192.0.2.1"), None);
}

#[test]
fn resolution_updates_bump_generation_and_clear_incompatible_family_on_error() {
    let state = Mutex::new(TargetResolution::default());
    let generation = AtomicU64::new(7);
    let v4 = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 9));
    let failed = || io::Error::new(io::ErrorKind::NotFound, "no such host");

    assert_eq!(
        publish_resolution(&state, &generation, "example.com", IpVersion::Auto, Ok(v4)),
        (true, true)
    );
    assert_eq!(generation.load(Ordering::SeqCst), 8);

    // Periodic refresh of unchanged address does not bump generation.
    assert_eq!(
        publish_resolution(&state, &generation, "example.com", IpVersion::Auto, Ok(v4)),
        (false, false)
    );
    assert_eq!(generation.load(Ordering::SeqCst), 8);

    // Transient failure in compatible mode keeps last address.
    assert_eq!(
        publish_resolution(
            &state,
            &generation,
            "example.com",
            IpVersion::Auto,
            Err(failed())
        ),
        (true, false)
    );
    assert_eq!(lock_recover(&state).address, Some(v4));
    assert_eq!(generation.load(Ordering::SeqCst), 9);

    // Repeating same error does not redraw UI.
    assert_eq!(
        publish_resolution(
            &state,
            &generation,
            "example.com",
            IpVersion::Auto,
            Err(failed())
        ),
        (false, false)
    );

    // Switching to V6 when V6 fails clears the incompatible V4 address!
    assert_eq!(
        publish_resolution(
            &state,
            &generation,
            "example.com",
            IpVersion::V6,
            Err(io::Error::new(io::ErrorKind::NotFound, "no IPv6"))
        ),
        (true, true)
    );
    assert_eq!(lock_recover(&state).address, None);
}

#[test]
fn target_resolver_publishes_literal_and_notifies_callback() {
    let state = Arc::new(Mutex::new(TargetResolution::default()));
    let generation = Arc::new(AtomicU64::new(0));
    let stop = Arc::new(ResolverStop::new());
    let ip_version = Arc::new(AtomicU8::new(encode_ip_version(IpVersion::Auto)));
    let woken = Arc::new(AtomicBool::new(false));
    let woken_cb = Arc::clone(&woken);
    start_target_resolver(
        "192.0.2.9".to_string(),
        ip_version,
        Arc::clone(&state),
        Arc::clone(&generation),
        Arc::clone(&stop),
        Some(Arc::new(move || woken_cb.store(true, Ordering::SeqCst))),
    )
    .expect("spawn");
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        if lock_recover(&state).address.is_some() && woken.load(Ordering::SeqCst) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the resolver thread never published the literal"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    stop.stop();
    let shared = lock_recover(&state);
    assert_eq!(
        shared.address,
        Some(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 9)))
    );
    assert_eq!(shared.error, None);
    drop(shared);
    assert_eq!(generation.load(Ordering::SeqCst), 1);
}

#[test]
fn resolver_stop_does_not_lose_wake_issued_during_lookup() {
    let stop = Arc::new(ResolverStop::new());
    let (_, seq_before) = stop.snapshot_seq();
    // Simulate a wake arriving while a blocking lookup is running.
    stop.wake();
    // wait_since must return immediately (not sleep 60s) and report stopped=false.
    let start = std::time::Instant::now();
    assert!(!stop.wait_since(seq_before, Duration::from_secs(60)));
    assert!(start.elapsed() < Duration::from_secs(1));

    // Normal sleeping wait wakes immediately on stop().
    let (_, seq_sleep) = stop.snapshot_seq();
    let (sender, receiver) = mpsc::channel();
    let worker_stop = Arc::clone(&stop);
    let worker = std::thread::spawn(move || {
        let _ = sender.send(worker_stop.wait_since(seq_sleep, Duration::from_secs(60)));
    });
    std::thread::sleep(Duration::from_millis(10));
    assert!(!stop.is_stopped());
    stop.stop();
    assert_eq!(receiver.recv_timeout(Duration::from_secs(2)), Ok(true));
    worker.join().expect("resolver stop worker");
    assert!(stop.is_stopped());
}

#[test]
fn public_ipv4_filter_skips_private_and_doc_ranges() {
    for private in [
        Ipv4Addr::new(0, 0, 0, 0),
        Ipv4Addr::new(10, 0, 0, 1),
        Ipv4Addr::new(100, 64, 0, 1),
        Ipv4Addr::new(100, 127, 255, 255),
        Ipv4Addr::new(127, 0, 0, 1),
        Ipv4Addr::new(169, 254, 1, 1),
        Ipv4Addr::new(172, 16, 0, 1),
        Ipv4Addr::new(172, 31, 255, 255),
        Ipv4Addr::new(192, 0, 0, 1),
        Ipv4Addr::new(192, 0, 2, 1),
        Ipv4Addr::new(192, 88, 99, 1),
        Ipv4Addr::new(192, 168, 1, 1),
        Ipv4Addr::new(198, 18, 0, 1),
        Ipv4Addr::new(198, 19, 255, 255),
        Ipv4Addr::new(198, 51, 100, 9),
        Ipv4Addr::new(203, 0, 113, 12),
        Ipv4Addr::new(224, 0, 0, 1),
        Ipv4Addr::new(239, 255, 255, 255),
        Ipv4Addr::new(255, 255, 255, 255),
    ] {
        assert!(!is_public_ipv4(private), "{private} must skip ASN");
    }
    for public in [
        Ipv4Addr::new(1, 1, 1, 1),
        Ipv4Addr::new(8, 8, 8, 8),
        Ipv4Addr::new(172, 32, 0, 1),
        Ipv4Addr::new(192, 0, 1, 1),
        Ipv4Addr::new(198, 20, 0, 1),
    ] {
        assert!(is_public_ipv4(public), "{public} must keep ASN lookups");
    }
}

#[test]
fn private_responders_are_never_queued_for_asn() {
    let resolver = AsnResolver::new(true, None);
    for private in [
        Ipv4Addr::new(10, 1, 2, 3),
        Ipv4Addr::new(172, 20, 0, 1),
        Ipv4Addr::new(192, 168, 1, 1),
    ] {
        resolver.request(IpAddr::V4(private));
    }
    assert_eq!(resolver.cache_len(), 0);
}

#[test]
fn dns_txt_query_and_response_parser_handle_valid_errors_and_malformed_packets() {
    let mut query = [0_u8; 128];
    let qlen = encode_cymru_query(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)), 0x1234, &mut query)
        .expect("query");
    assert_eq!(&query[..2], &[0x12, 0x34]);

    let txt = b"15169 | 8.8.8.0/24 | US | arin | 2023-12-28";
    let mut resp = query[..qlen].to_vec();
    resp[2] = 0x81; // QR=1, RD=1
    resp[3] = 0x80; // RA=1, NOERROR
    resp[7] = 1; // ANCOUNT=1
    resp.extend_from_slice(&[0xC0, 0x0C]); // pointer to QNAME
    resp.extend_from_slice(&16_u16.to_be_bytes()); // TXT
    resp.extend_from_slice(&1_u16.to_be_bytes()); // IN
    resp.extend_from_slice(&300_u32.to_be_bytes()); // TTL
    resp.extend_from_slice(&((txt.len() + 1) as u16).to_be_bytes());
    resp.push(txt.len() as u8);
    resp.extend_from_slice(txt);

    assert_eq!(
        parse_dns_txt_outcome(&resp, 0x1234),
        DnsTxtOutcome::Asn(15169)
    );
    assert_eq!(
        parse_dns_txt_outcome(&resp, 0x9999),
        DnsTxtOutcome::Mismatched
    );
    assert_eq!(
        parse_dns_txt_outcome(&[], 0x1234),
        DnsTxtOutcome::Mismatched
    );
    assert_eq!(
        parse_dns_txt_outcome(&resp[..14], 0x1234),
        DnsTxtOutcome::Mismatched
    );

    // SERVFAIL must produce ServerError (immediate failover), NXDOMAIN -> NoRecord.
    let mut servfail = resp.clone();
    servfail[3] = 0x82;
    assert_eq!(
        parse_dns_txt_outcome(&servfail, 0x1234),
        DnsTxtOutcome::ServerError
    );
    let mut nxdomain = resp.clone();
    nxdomain[3] = 0x83;
    assert_eq!(
        parse_dns_txt_outcome(&nxdomain, 0x1234),
        DnsTxtOutcome::NoRecord
    );

    // Non-IN rclass is skipped cleanly.
    let mut wrong_class = resp.clone();
    wrong_class[qlen + 4] = 0;
    wrong_class[qlen + 5] = 3; // CH
    assert_eq!(
        parse_dns_txt_outcome(&wrong_class, 0x1234),
        DnsTxtOutcome::NoRecord
    );

    assert_eq!(
        parse_cymru_asn("15169 36040 | 8.8.8.0/24 | US"),
        Some(15169)
    );
    assert_eq!(parse_cymru_asn("AS13335 | 1.1.1.0/24"), Some(13335));
    assert_eq!(parse_cymru_asn("NA | 0.0.0.0/0"), None);
}
