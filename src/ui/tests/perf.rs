use super::*;
use crate::ui::canvas::Canvas;

struct PerfSource {
    snapshot: Snapshot,
    view: ViewData,
    generation: std::sync::atomic::AtomicU64,
}

impl PerfSource {
    fn bump(&self) {
        self.generation
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

impl MonitorSource for PerfSource {
    fn snapshot(&self) -> Snapshot {
        self.snapshot.clone()
    }

    fn view(&self, t0_ms: u64, t1_ms: u64, width: u32) -> ViewData {
        let mut view = self.view.clone();
        view.t0_ms = t0_ms;
        view.t1_ms = t1_ms;
        view.width = width;
        view
    }

    fn generation(&self) -> u64 {
        self.generation.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn set_paused(&self, _paused: bool) {}

    fn set_interval(&self, _interval_ms: u64) -> Result<(), String> {
        Ok(())
    }

    fn stop(&self) {}
}

fn perf_source(width: u32) -> PerfSource {
    use crate::model::{HopSnapshot, SampleAgg};
    let now = 1_700_000_000_000_u64;
    let span = SpanPreset::Day7.span_ms();
    let mut snapshot = Snapshot::empty();
    snapshot.target = "perf.example".to_string();
    snapshot.resolved = Some(std::net::IpAddr::V4(std::net::Ipv4Addr::new(192, 0, 2, 1)));
    snapshot.transport = "ICMP";
    snapshot.state = RunState::Live;
    snapshot.interval_ms = 1_000;
    snapshot.max_hops = 30;
    snapshot.started_unix_ms = now.saturating_sub(span);
    snapshot.now_unix_ms = now;
    snapshot.ticks = 604_800;
    snapshot.active_hops = 30;
    snapshot.route_len = 30;
    snapshot.span = span;
    snapshot.hops = (1..=30)
        .map(|ttl| {
            let mut hop = HopSnapshot::empty(ttl);
            hop.addr = Some(std::net::IpAddr::V4(std::net::Ipv4Addr::new(
                192, 0, 2, ttl,
            )));
            hop.name = Some(format!("hop{ttl}.perf.example"));
            hop.sent = 604_800;
            hop.recv = 600_000;
            hop.last_ms = Some(10.0 + f32::from(ttl));
            hop.min_ms = Some(8.0 + f32::from(ttl));
            hop.max_ms = Some(30.0 + f32::from(ttl));
            hop.avg_ms = Some(15.5 + f32::from(ttl));
            hop.stddev_ms = Some(3.5);
            hop.jitter_ms = Some(1.5);
            hop.route_changes = 0;
            hop
        })
        .collect();

    let mut lanes = Vec::with_capacity(30);
    let mut highest = 0_u16;
    for hop in 0..30_u64 {
        let mut lane = vec![SampleAgg::default(); width as usize];
        for (column, agg) in lane.iter_mut().enumerate() {
            if (column as u64 + hop * 11) % 211 == 0 {
                agg.push(None);
                continue;
            }
            let value = (100 + ((column as u64 * 7 + hop * 13) % 470)) as u16;
            agg.push(Some(value));
            agg.push(Some(value.saturating_add(30)));
            highest = highest.max(value.saturating_add(30));
        }
        lanes.push(lane);
    }

    PerfSource {
        snapshot,
        view: ViewData {
            t0_ms: now.saturating_sub(span),
            t1_ms: now,
            width,
            y_max_ms: crate::stats::nice_ceiling_tenths(highest),
            lanes,
        },
        generation: std::sync::atomic::AtomicU64::new(0),
    }
}

#[test]
#[ignore = "release-only frame-time measurement"]
fn perf_frame_p95_30hop_7day_scale2() {
    if cfg!(debug_assertions) {
        eprintln!("perf_frame_p95_30hop_7day_scale2: skipped in debug (use --release)");
        return;
    }
    let layout = Layout::compute(
        1280,
        820,
        28,
        Metrics::for_zoom(100, 28),
        DEFAULT_SPLIT_X,
        DEFAULT_SPLIT_Y,
    );
    let width = layout.data.width.max(1) as u32;
    let source = Arc::new(perf_source(width));
    let monitor: Arc<dyn MonitorSource> = Arc::clone(&source) as Arc<dyn MonitorSource>;
    let mut app = UiApp::new(
        monitor,
        UiOptions {
            font_px: Some(28),
            ..UiOptions::default()
        },
    );
    let mut canvas = Canvas::new(1, 1);
    app.handle(UiEvent::Resize {
        width: 1280,
        height: 820,
    });
    {
        let tab = &mut app.tabs[0];
        tab.view_span_ms = SpanPreset::Day7.span_ms();
        tab.selected_preset = Some(SpanPreset::Day7);
        tab.last_preset = SpanPreset::Day7;
        tab.follow = true;
        tab.view_end_ms = tab.snapshot.now_unix_ms;
        tab.auto_select_last = false;
        tab.selected_hop = None;
        tab.selected_row = None;
    }
    app.update();
    app.draw(&mut canvas);

    let mut samples = Vec::with_capacity(120);
    for _ in 0..120 {
        source.bump();
        app.update();
        app.tabs[0].view_cache = None;
        app.tabs[0].zoom_view_cache = None;
        let start = Instant::now();
        app.draw(&mut canvas);
        samples.push(start.elapsed());
    }
    samples.sort_unstable();
    let p50 = samples[samples.len() / 2];
    let p95 = samples[samples.len() * 95 / 100];
    eprintln!(
        "render 1280x820, 30 hops, 7-day span, 2x text, forced view refresh: p50={p50:?} p95={p95:?}"
    );
    assert!(p95 < Duration::from_millis(8), "P-4 budget: {p95:?}");
}

#[test]
#[ignore = "release-only frame-time measurement"]
fn perf_frame_p95_30hop_7day() {
    if cfg!(debug_assertions) {
        eprintln!("perf_frame_p95_30hop_7day: skipped in debug (use --release)");
        return;
    }
    let layout = Layout::compute(
        1280,
        820,
        14,
        Metrics::for_zoom(100, 14),
        DEFAULT_SPLIT_X,
        DEFAULT_SPLIT_Y,
    );
    let width = layout.data.width.max(1) as u32;
    let source = Arc::new(perf_source(width));
    let monitor: Arc<dyn MonitorSource> = Arc::clone(&source) as Arc<dyn MonitorSource>;
    let mut app = UiApp::new(monitor, UiOptions::default());
    let mut canvas = Canvas::new(1, 1);
    app.handle(UiEvent::Resize {
        width: 1280,
        height: 820,
    });
    {
        let tab = &mut app.tabs[0];
        tab.view_span_ms = SpanPreset::Day7.span_ms();
        tab.selected_preset = Some(SpanPreset::Day7);
        tab.last_preset = SpanPreset::Day7;
        tab.follow = true;
        tab.view_end_ms = tab.snapshot.now_unix_ms;
        tab.auto_select_last = false;
        tab.selected_hop = None;
        tab.selected_row = None;
    }
    app.update();
    app.draw(&mut canvas);
    assert_eq!(
        app.tabs[0]
            .view_cache
            .as_ref()
            .map(|cache| cache.data.lanes.len()),
        Some(30),
        "the perf frame must render the full 30-lane graph"
    );
    assert_eq!(app.tabs[0].selected_hop, None);

    let mut samples = Vec::with_capacity(120);
    for _ in 0..120 {
        source.bump();
        app.update();
        // A 7-day following view is column-quantized, so a generation bump
        // alone would keep the cached aggregation. Clear both caches so
        // every timed frame re-renders a fresh 30-lane view.
        app.tabs[0].view_cache = None;
        app.tabs[0].zoom_view_cache = None;
        let start = Instant::now();
        app.draw(&mut canvas);
        samples.push(start.elapsed());
    }
    samples.sort_unstable();
    let p50 = samples[samples.len() / 2];
    let p95 = samples[samples.len() * 95 / 100];
    let max = samples[samples.len() - 1];
    eprintln!(
        "render 1280x820, 30 hops, 7-day span, forced view refresh: p50={p50:?} p95={p95:?} max={max:?}"
    );
    assert!(p95 < Duration::from_millis(8), "P-4 budget: {p95:?}");
}
