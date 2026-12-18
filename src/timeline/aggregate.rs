//! Per-pixel timeline aggregation, column-shifted view reuse, and focus-window
//! statistics.

use crate::config::MAX_HOPS;
use crate::model::{SampleAgg, ViewData, WindowHopStats};
use crate::stats::{HopStats, nice_ceiling_tenths};

use super::{MAX_VIEW_WIDTH, Timeline};

impl Timeline {
    /// Aggregate `[t0_ms, t1_ms)` into `width` columns.
    pub fn view(&self, t0_ms: u64, t1_ms: u64, width: u32) -> ViewData {
        let width = width.min(MAX_VIEW_WIDTH);
        if width == 0 || t1_ms <= t0_ms {
            return ViewData::empty(t0_ms, t1_ms, width);
        }
        let mut lanes: Vec<Vec<SampleAgg>> = Vec::new();
        let mut max_rtt = 0_u16;
        self.aggregate_into(t0_ms, t1_ms, width, t0_ms, t1_ms, &mut lanes, &mut max_rtt);
        ViewData {
            t0_ms,
            t1_ms,
            width,
            y_max_ms: nice_ceiling_tenths(max_rtt),
            lanes,
        }
    }

    /// Compute exact per-hop statistics strictly over ticks in `[t0_ms, t1_ms]`.
    pub fn window_stats(&self, t0_ms: u64, t1_ms: u64) -> Vec<WindowHopStats> {
        if t1_ms < t0_ms || self.len == 0 {
            return Vec::new();
        }
        let start = self.first_at_or_after(t0_ms);
        let stride = self.max_hops;
        let mut accumulators: Vec<HopStats> = Vec::new();

        for (times, masks, rtts) in self.chunks_from(start) {
            for (idx, (&unix_ms, &active_mask)) in times.iter().zip(masks.iter()).enumerate() {
                if unix_ms > t1_ms {
                    return accumulators
                        .iter()
                        .enumerate()
                        .map(|(i, acc)| acc.window_snapshot((i + 1) as u8))
                        .collect();
                }
                if active_mask == 0 {
                    continue;
                }
                let needed = ((u64::BITS - active_mask.leading_zeros()) as usize).min(stride);
                if accumulators.len() < needed {
                    accumulators.resize_with(needed, HopStats::new);
                }
                let row = &rtts[idx * stride..idx * stride + needed];
                let full_mask = if needed == u64::BITS as usize {
                    u64::MAX
                } else {
                    (1_u64 << needed) - 1
                };
                if active_mask == full_mask {
                    for (acc, &rtt) in accumulators[..needed].iter_mut().zip(row.iter()) {
                        acc.record_raw(rtt);
                    }
                } else {
                    let mut bits = active_mask;
                    while bits != 0 {
                        let slot = bits.trailing_zeros() as usize;
                        bits &= bits - 1;
                        accumulators[slot].record_raw(row[slot]);
                    }
                }
            }
        }

        accumulators
            .iter()
            .enumerate()
            .map(|(idx, acc)| acc.window_snapshot((idx + 1) as u8))
            .collect()
    }

    /// Aggregate a view that moved by whole output columns, reusing `previous`.
    pub fn view_reusing(
        &self,
        previous: &ViewData,
        t0_ms: u64,
        t1_ms: u64,
        width: u32,
    ) -> ViewData {
        let width = width.min(MAX_VIEW_WIDTH);
        if width == 0 || t1_ms <= t0_ms {
            return ViewData::empty(t0_ms, t1_ms, width);
        }
        let Some(shift) = reusable_column_shift(previous, t0_ms, t1_ms, width) else {
            return self.view(t0_ms, t1_ms, width);
        };
        let columns = width as usize;
        let shift_columns = shift.unsigned_abs() as usize;
        let old_width = previous.width as usize;
        debug_assert_eq!(old_width, columns);

        // Guard against stale empty overlap when ticks were pushed or evicted
        // inside the overlapping region since `previous` was captured.
        if previous.lanes.is_empty() {
            let start = self.first_at_or_after(t0_ms);
            if start < self.len && self.times[self.phys_index(start)] < t1_ms {
                return self.view(t0_ms, t1_ms, width);
            }
        }

        let (overlap_start, overlap_end) = if shift >= 0 {
            (0, columns.saturating_sub(shift_columns).min(old_width))
        } else {
            (
                shift_columns.min(columns),
                columns.min(old_width + shift_columns),
            )
        };
        let overlap_len = overlap_end.saturating_sub(overlap_start);
        let mut lanes: Vec<Vec<SampleAgg>> = Vec::with_capacity(previous.lanes.len());
        let mut max_rtt = 0_u16;
        for old_lane in &previous.lanes {
            let mut lane = vec![SampleAgg::default(); columns];
            if overlap_len > 0 && old_lane.len() == old_width {
                let old_start = (overlap_start as i64 + shift) as usize;
                let old_end = old_start + overlap_len;
                let dst = &mut lane[overlap_start..overlap_end];
                let src = &old_lane[old_start..old_end];
                dst.copy_from_slice(src);
                for bucket in src {
                    max_rtt = max_rtt.max(bucket.max_tenths);
                }
            }
            lanes.push(lane);
        }

        if shift > 0 {
            let from = previous.t1_ms.min(t1_ms);
            self.aggregate_into(t0_ms, t1_ms, width, from, t1_ms, &mut lanes, &mut max_rtt);
        } else if shift < 0 {
            self.aggregate_into(
                t0_ms,
                t1_ms,
                width,
                t0_ms,
                previous.t0_ms.min(t1_ms),
                &mut lanes,
                &mut max_rtt,
            );
        }

        while lanes
            .last()
            .is_some_and(|lane| lane.iter().all(|bucket| bucket.samples == 0))
        {
            lanes.pop();
        }

        ViewData {
            t0_ms,
            t1_ms,
            width,
            y_max_ms: nice_ceiling_tenths(max_rtt),
            lanes,
        }
    }

    /// Aggregate ticks inside `[from_ms, to_ms)` into `lanes` for the global
    /// window `[t0_ms, t1_ms)` and `width` columns.
    ///
    /// Accumulates each output column into a stack-local `[SampleAgg; MAX_HOPS]`
    /// buffer (24 contiguous cache lines) and flushes to `lanes[slot][column]`
    /// only when the column advances, eliminating strided multi-megabyte write
    /// misses and folding `max_rtt` once per bucket instead of once per tick.
    #[allow(clippy::too_many_arguments)]
    fn aggregate_into(
        &self,
        t0_ms: u64,
        t1_ms: u64,
        width: u32,
        from_ms: u64,
        to_ms: u64,
        lanes: &mut Vec<Vec<SampleAgg>>,
        max_rtt: &mut u16,
    ) {
        let span = t1_ms - t0_ms;
        let column_count = width as usize;
        let from_ms = from_ms.max(t0_ms);
        let to_ms = to_ms.min(t1_ms);
        if span == 0 || column_count == 0 || to_ms <= from_ms || self.len == 0 {
            return;
        }

        let start = self.first_at_or_after(from_ms);
        if start >= self.len {
            return;
        }
        let stride = self.max_hops;
        let mut column = column_for_ms(t0_ms, span, width, from_ms);
        let mut boundary = column_boundary_ms(t0_ms, span, width, column + 1);

        // Short tail/pan windows have ~1 tick per column: write directly into
        // `lanes` without paying the 1.5 KiB stack-accumulator init + flush.
        let approx_end = self.first_at_or_after(to_ms);
        let approx_ticks = approx_end.saturating_sub(start);
        if approx_ticks <= column_count {
            'direct: for (times, masks, rtts) in self.chunks_from(start) {
                for (idx, (&unix_ms, &active_mask)) in times.iter().zip(masks.iter()).enumerate() {
                    if unix_ms >= to_ms {
                        break 'direct;
                    }
                    while column + 1 < column_count && unix_ms >= boundary {
                        column += 1;
                        boundary = column_boundary_ms(t0_ms, span, width, column + 1);
                    }
                    if active_mask == 0 {
                        continue;
                    }
                    let needed = (u64::BITS - active_mask.leading_zeros()) as usize;
                    while lanes.len() < needed {
                        lanes.push(vec![SampleAgg::default(); column_count]);
                    }
                    let row = &rtts[idx * stride..idx * stride + needed];
                    let full_mask = if needed == u64::BITS as usize {
                        u64::MAX
                    } else {
                        (1_u64 << needed) - 1
                    };
                    if active_mask == full_mask {
                        for (lane, &rtt) in lanes[..needed].iter_mut().zip(row.iter()) {
                            let bucket = &mut lane[column];
                            bucket.push_raw(rtt);
                            *max_rtt = (*max_rtt).max(bucket.max_tenths);
                        }
                    } else {
                        let mut bits = active_mask;
                        while bits != 0 {
                            let slot = bits.trailing_zeros() as usize;
                            bits &= bits - 1;
                            let bucket = &mut lanes[slot][column];
                            bucket.push_raw(row[slot]);
                            *max_rtt = (*max_rtt).max(bucket.max_tenths);
                        }
                    }
                }
            }
            return;
        }

        // Multi-tick-per-column fast path: accumulate the active column in a
        // stack-local buffer using `min_tenths = u16::MAX` so every reply update
        // is completely branch-free (`cmov`/SIMD) with zero strided writes.
        #[derive(Clone, Copy)]
        struct ColAgg {
            min_tenths: u16,
            max_tenths: u16,
            replies: u32,
            samples: u32,
            sum_tenths: u64,
        }
        const EMPTY_COL: ColAgg = ColAgg {
            min_tenths: u16::MAX,
            max_tenths: 0,
            replies: 0,
            samples: 0,
            sum_tenths: 0,
        };
        impl ColAgg {
            #[inline(always)]
            fn push_raw(&mut self, rtt: u16) {
                self.samples += 1;
                if rtt != crate::model::NO_REPLY {
                    self.min_tenths = self.min_tenths.min(rtt);
                    self.max_tenths = self.max_tenths.max(rtt);
                    self.replies += 1;
                    self.sum_tenths += u64::from(rtt);
                }
            }
            #[inline(always)]
            fn into_sample(self) -> SampleAgg {
                SampleAgg {
                    min_tenths: if self.replies == 0 {
                        0
                    } else {
                        self.min_tenths
                    },
                    max_tenths: self.max_tenths,
                    sum_tenths: self.sum_tenths,
                    replies: self.replies,
                    samples: self.samples,
                }
            }
        }

        let mut col_acc = [EMPTY_COL; MAX_HOPS];
        let mut col_touched: u64 = 0;

        #[inline]
        fn flush_column(
            col_acc: &mut [ColAgg; MAX_HOPS],
            col_touched: &mut u64,
            column: usize,
            column_count: usize,
            lanes: &mut Vec<Vec<SampleAgg>>,
            max_rtt: &mut u16,
        ) {
            let bits = *col_touched;
            if bits == 0 {
                return;
            }
            let needed = (u64::BITS - bits.leading_zeros()) as usize;
            while lanes.len() < needed {
                lanes.push(vec![SampleAgg::default(); column_count]);
            }
            let full_mask = if needed == u64::BITS as usize {
                u64::MAX
            } else {
                (1_u64 << needed) - 1
            };
            let mut flush_slot = |slot: usize, acc: ColAgg| {
                let sample = acc.into_sample();
                let dst = &mut lanes[slot][column];
                if dst.samples == 0 {
                    *dst = sample;
                } else {
                    if sample.replies > 0 {
                        if dst.replies == 0 {
                            dst.min_tenths = sample.min_tenths;
                            dst.max_tenths = sample.max_tenths;
                        } else {
                            dst.min_tenths = dst.min_tenths.min(sample.min_tenths);
                            dst.max_tenths = dst.max_tenths.max(sample.max_tenths);
                        }
                        dst.sum_tenths += sample.sum_tenths;
                        dst.replies += sample.replies;
                    }
                    dst.samples += sample.samples;
                }
                *max_rtt = (*max_rtt).max(dst.max_tenths);
            };
            if bits == full_mask {
                for (slot, acc) in col_acc[..needed].iter_mut().enumerate() {
                    let v = *acc;
                    *acc = EMPTY_COL;
                    flush_slot(slot, v);
                }
            } else {
                let mut rem = bits;
                while rem != 0 {
                    let slot = rem.trailing_zeros() as usize;
                    rem &= rem - 1;
                    let v = col_acc[slot];
                    col_acc[slot] = EMPTY_COL;
                    flush_slot(slot, v);
                }
            }
            *col_touched = 0;
        }

        'chunks: for (times, masks, rtts) in self.chunks_from(start) {
            for (idx, (&unix_ms, &active_mask)) in times.iter().zip(masks.iter()).enumerate() {
                if unix_ms >= to_ms {
                    break 'chunks;
                }
                if column + 1 < column_count && unix_ms >= boundary {
                    flush_column(
                        &mut col_acc,
                        &mut col_touched,
                        column,
                        column_count,
                        lanes,
                        max_rtt,
                    );
                    while column + 1 < column_count && unix_ms >= boundary {
                        column += 1;
                        boundary = column_boundary_ms(t0_ms, span, width, column + 1);
                    }
                }
                if active_mask == 0 {
                    continue;
                }
                col_touched |= active_mask;
                let needed = (u64::BITS - active_mask.leading_zeros()) as usize;
                let row = &rtts[idx * stride..idx * stride + needed];
                let full_mask = if needed == u64::BITS as usize {
                    u64::MAX
                } else {
                    (1_u64 << needed) - 1
                };
                if active_mask == full_mask {
                    for (acc, &rtt) in col_acc[..needed].iter_mut().zip(row.iter()) {
                        acc.push_raw(rtt);
                    }
                } else {
                    let mut bits = active_mask;
                    while bits != 0 {
                        let slot = bits.trailing_zeros() as usize;
                        bits &= bits - 1;
                        col_acc[slot].push_raw(row[slot]);
                    }
                }
            }
        }

        flush_column(
            &mut col_acc,
            &mut col_touched,
            column,
            column_count,
            lanes,
            max_rtt,
        );
    }
}

/// Signed column shift that maps `previous` onto the new window exactly, or
/// `None` when the windows are not column-aligned.
fn reusable_column_shift(previous: &ViewData, t0_ms: u64, t1_ms: u64, width: u32) -> Option<i64> {
    if previous.width != width
        || previous.lanes.len() > MAX_HOPS
        || previous
            .lanes
            .iter()
            .any(|lane| lane.len() != previous.width as usize)
    {
        return None;
    }
    let old_span = previous.t1_ms.checked_sub(previous.t0_ms)?;
    let span = t1_ms.checked_sub(t0_ms)?;
    if old_span != span || span == 0 {
        return None;
    }
    let delta = i128::from(t0_ms) - i128::from(previous.t0_ms);
    let scaled = delta * i128::from(width);
    if scaled % i128::from(span) != 0 {
        return None;
    }
    let shift = scaled / i128::from(span);
    if shift == 0 || shift <= -i128::from(width) || shift >= i128::from(width) {
        return None;
    }
    i64::try_from(shift).ok()
}

/// Output column containing `unix_ms` for the global window.
fn column_for_ms(t0_ms: u64, span: u64, width: u32, unix_ms: u64) -> usize {
    let offset = u128::from(unix_ms.saturating_sub(t0_ms));
    let column = offset * u128::from(width) / u128::from(span);
    usize::try_from(column.min(u128::from(width.saturating_sub(1)))).unwrap_or(0)
}

/// First timestamp (relative to `t0_ms`, rounded up) that lands in output
/// column `column`.
#[inline]
fn column_boundary_ms(t0_ms: u64, span: u64, width: u32, column: usize) -> u64 {
    let numerator = u128::from(span) * column as u128;
    let denominator = u128::from(width);
    let offset = numerator.div_ceil(denominator);
    let offset = offset.min(u128::from(u64::MAX)) as u64;
    t0_ms.saturating_add(offset)
}
