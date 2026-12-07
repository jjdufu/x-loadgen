//! Redacted per-run reports, HTML export, A/B comparison, and merged sample pagination.

pub mod breakdown;
pub mod callbacks;
pub mod compare;
pub mod html;
pub mod redact;

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result};
use rusqlite::Connection;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::db::DataPaths;
use crate::db::open_existing_worker;
use crate::db::profiles::MODEL_OPEN_LOOP;
use crate::db::runs::{
    RunRecord, latest_checkpoint_blobs, latest_checkpoint_timeseries, list_timeline, list_windows,
};
use crate::engine::RunSnapshot;
use crate::engine::{
    CounterSnapshot, LatencyStats, RING_CAPACITY, RingSlot, merge_latency_stats,
    merge_timeseries_slots,
};
use crate::report::breakdown::{BreakdownContext, PerSecondSampleStats};
use crate::report::redact::{apply_secrets, collect_secrets, redact_snapshot_json, scrub_text};
use crate::run_assert::{
    ActualMetrics, ActualParts, AssertSpec, Verdict, evaluate, status_is_running,
};

/// Inputs needed to assemble a report without loading sample rows.
pub struct ReportInput<'a> {
    pub paths: &'a DataPaths,
    pub conn: &'a Connection,
    pub record: &'a RunRecord,
    pub live_counters: Option<CounterSnapshot>,
    pub live_latency: Option<LatencyStats>,
    pub live_ring: Option<Vec<RingSlot>>,
}

/// Build a redacted report JSON for one run. Window rows, checkpoints, the
/// timeline, interrupt ranges, full latency percentiles, phase breakdowns, and
/// summary KPIs are included.
///
/// # Errors
///
/// Returns an error if window, timeline, or histogram data cannot be read.
#[allow(clippy::cast_precision_loss, clippy::too_many_lines)]
pub fn build_report(input: &ReportInput<'_>) -> Result<Value> {
    let raw_snapshot_val =
        serde_json::from_str::<Value>(&input.record.snapshot_json).unwrap_or(Value::Null);
    let secrets = collect_secrets(&raw_snapshot_val);
    let snapshot = redact_snapshot_json(&input.record.snapshot_json);
    let parsed_snap = serde_json::from_str::<RunSnapshot>(&input.record.snapshot_json).ok();
    let title = snapshot.get("title").cloned().unwrap_or(Value::Null);
    let source = snapshot.get("source").cloned().unwrap_or(Value::Null);
    let db_windows = list_windows(input.conn, &input.record.id)?;
    let windows = effective_windows(input, &db_windows);
    let timeline = list_timeline(input.conn, &input.record.id)?;
    let (counters, latency_stats) = counters_and_latency(input, &windows)?;
    let percentiles = latency_stats_to_json(latency_stats);

    let cb_spec = parsed_snap
        .as_ref()
        .and_then(|s| s.template.callbacks.as_ref())
        .filter(|c| !c.is_empty());

    let apdex_satisfied_ms = parsed_snap
        .as_ref()
        .and_then(|s| s.assert.as_ref())
        .and_then(|a| a.p95_ms.or_else(|| a.p99_ms.map(|v| v / 2.0)))
        .filter(|&v| v > 0.0)
        .unwrap_or(500.0);

    let effective_elapsed_ms_prelim = effective_elapsed_ms(
        input.record,
        &windows,
        parsed_snap
            .as_ref()
            .map_or_else(LoadShape::default, |s| LoadShape {
                warmup_ms: s.template.warmup_secs.saturating_mul(1000).max(0),
                ramp_ms: if s.template.model == MODEL_OPEN_LOOP {
                    s.template.ramp_secs.saturating_mul(1000).max(0)
                } else {
                    0
                },
            }),
    );
    let effective_elapsed_secs = effective_elapsed_ms_prelim
        .filter(|&ms| ms > 0)
        .map(|ms| (ms as f64) / 1000.0);

    let ring_slots = resolve_ring_slots(input);
    let per_sec_range = slot_sec_range(&ring_slots);

    let bd_out = breakdown::build_breakdown(
        input.paths,
        &input.record.id,
        &secrets,
        &BreakdownContext {
            effective_elapsed_secs,
            apdex_satisfied_ms,
            snapshot_redacted: &snapshot,
            per_sec_range,
        },
    )?;

    let timeseries = timeseries_points_from_slots(&ring_slots, &windows, &bd_out.per_second);
    let cb_report = if let Some(spec) = cb_spec {
        Some(callbacks::build_run_callbacks_report(
            input.paths,
            input.conn,
            input.record,
            spec,
            &timeline,
            &timeseries,
        )?)
    } else {
        None
    };

    let verdict = verdict_from_totals(
        input.record,
        &windows,
        &counters,
        &percentiles,
        cb_report.as_ref().map(|c| &c.verdict_metrics),
    );
    let summary = build_summary(
        input.record,
        parsed_snap.as_ref(),
        &counters,
        &verdict,
        &timeseries,
        &windows,
        &bd_out,
    );

    let mut report = json!({
        "id": input.record.id,
        "title": title,
        "source": source,
        "template_id": input.record.template_id,
        "target_id": input.record.target_id,
        "mode": input.record.mode,
        "status": input.record.status,
        "started_at": input.record.started_at,
        "ended_at": input.record.ended_at,
        "current_qps": input.record.current_qps,
        "current_concurrency": input.record.current_concurrency,
        "processes": input.record.processes,
        "interrupt_ranges": input.record.interrupt_ranges,
        "error": input.record.error,
        "created_at": input.record.created_at,
        "counters": counters,
        "percentiles": percentiles,
        "summary": summary,
        "breakdown": bd_out.breakdown_json,
        "windows": windows,
        "timeline": timeline,
        "timeseries": timeseries,
        "timeseries_capacity": RING_CAPACITY,
        "snapshot": snapshot,
    });
    if let Some(cb) = cb_report {
        report["callbacks"] = cb.json;
    }
    apply_secrets(&mut report, &secrets);
    report["verdict"] = serde_json::to_value(&verdict)?;
    Ok(report)
}

/// Evaluate the run's frozen `assert` against current counters and percentiles.
///
/// # Errors
///
/// Returns an error if window or histogram data cannot be read.
pub fn compute_verdict(input: &ReportInput<'_>) -> Result<Verdict> {
    let db_windows = list_windows(input.conn, &input.record.id)?;
    let windows = effective_windows(input, &db_windows);
    let (counters, latency_stats) = counters_and_latency(input, &windows)?;
    let percentiles = latency_stats_to_json(latency_stats);
    let parsed_snap = serde_json::from_str::<RunSnapshot>(&input.record.snapshot_json).ok();
    let needs_callback_checks = parsed_snap
        .as_ref()
        .and_then(|s| s.assert.as_ref())
        .is_some_and(AssertSpec::has_callback_checks);
    // Avoid expensive full-table callback reconciliation during high-frequency polling
    // on still-running runs (which always evaluate to `pending`) or when no callback
    // assertions are configured. Full callback details remain available in `build_report`
    // and terminal `compute_verdict`.
    let cb_metrics = if !status_is_running(&input.record.status)
        && needs_callback_checks
        && let Some(spec) = parsed_snap
            .as_ref()
            .and_then(|s| s.template.callbacks.as_ref())
            .filter(|c| !c.is_empty())
    {
        let timeline = list_timeline(input.conn, &input.record.id)?;
        callbacks::build_run_callbacks_report(
            input.paths,
            input.conn,
            input.record,
            spec,
            &timeline,
            &[],
        )
        .ok()
        .map(|r| r.verdict_metrics)
    } else {
        None
    };
    Ok(verdict_from_totals(
        input.record,
        &windows,
        &counters,
        &percentiles,
        cb_metrics.as_ref(),
    ))
}

fn latency_stats_to_json(s: LatencyStats) -> Value {
    json!({
        "min_us": s.min_us,
        "avg_us": s.avg_us,
        "stdev_us": s.stdev_us,
        "p50_us": s.p50_us,
        "p75_us": s.p75_us,
        "p90_us": s.p90_us,
        "p95_us": s.p95_us,
        "p99_us": s.p99_us,
        "p999_us": s.p999_us,
        "max_us": s.max_us,
    })
}

#[allow(clippy::cast_precision_loss)]
fn build_summary(
    record: &RunRecord,
    snapshot: Option<&RunSnapshot>,
    counters: &Value,
    verdict: &Verdict,
    timeseries: &[Value],
    windows: &[Value],
    bd: &breakdown::BreakdownOutput,
) -> Value {
    let samples = json_u64(&counters["samples"]);
    let success = json_u64(&counters["success"]);
    let failure = json_u64(&counters["failure"]);
    let expected = json_u64(&counters["expected"]);
    let bytes = json_u64(&counters["bytes"]);
    let dropped_details = json_u64(&counters["dropped_details"]);
    let missed_sends = json_u64(&counters["missed_sends"]);
    let peak_in_flight = json_u64(&counters["peak_in_flight"]);

    let wall_elapsed_ms = elapsed_ms(record);
    let effective_elapsed_ms = verdict.actual.as_ref().and_then(|a| a.elapsed_ms);
    let achieved_qps = verdict.actual.as_ref().and_then(|a| a.achieved_qps);
    let configured_qps = verdict.actual.as_ref().and_then(|a| a.configured_qps);
    let qps_ratio = verdict.actual.as_ref().and_then(|a| a.qps_ratio);

    let peak_qps = timeseries
        .iter()
        .filter(|p| p["warmup"].as_bool() != Some(true))
        .filter_map(|p| p["samples"].as_u64())
        .max();
    let max_in_flight = timeseries
        .iter()
        .filter_map(|p| p["in_flight_max"].as_u64())
        .max()
        .unwrap_or(0)
        .max(peak_in_flight);

    let success_rate = (samples > 0).then(|| (success as f64) / (samples as f64));
    let error_rate = (samples > 0).then(|| (failure as f64) / (samples as f64));
    let expected_rate = (samples > 0).then(|| (expected as f64) / (samples as f64));

    let effective_secs = effective_elapsed_ms
        .filter(|&ms| ms > 0)
        .map(|ms| (ms as f64) / 1000.0);
    let total_resp_bytes = bytes.max(bd.total_response_bytes);
    let avg_bandwidth_bps = effective_secs.map(|s| (total_resp_bytes as f64) / s);
    let avg_req_bandwidth_bps = effective_secs.map(|s| (bd.total_request_bytes as f64) / s);
    let avg_response_bytes = (samples > 0).then(|| total_resp_bytes / samples);

    let mut protocols: BTreeSet<String> = bd.protocols.iter().cloned().collect();
    if protocols.is_empty()
        && let Some(snap) = snapshot
    {
        for r in &snap.target.requests {
            protocols.insert(r.protocol.clone());
        }
    }
    let proto_list: Vec<String> = protocols.into_iter().collect();
    let has_http = proto_list.iter().any(|p| p == "http");
    let has_mazbri = proto_list.iter().any(|p| p == "mazbri");
    let endpoint_count = bd.breakdown_json["products"]
        .as_array()
        .map_or(0, Vec::len)
        .max(snapshot.map_or(0, |s| s.target.requests.len()));
    let tenant_count = bd.breakdown_json["tenants"].as_array().map_or(0, |arr| {
        arr.iter()
            .filter(|t| t["tenant"].as_str() != Some("(none)"))
            .count()
    });
    let shape = match (has_http, has_mazbri, endpoint_count > 1) {
        (true, true, _) => "mixed",
        (false, true, true) => "multi_mazbri",
        (false, true, false) => "single_mazbri",
        (_, false, true) => "multi_http",
        (_, false, false) => "single_http",
    };

    json!({
        "effective_elapsed_ms": effective_elapsed_ms,
        "wall_elapsed_ms": wall_elapsed_ms,
        "achieved_qps": achieved_qps,
        "peak_qps": peak_qps,
        "configured_qps": configured_qps,
        "qps_ratio": qps_ratio,
        "success_rate": success_rate,
        "error_rate": error_rate,
        "expected_rate": expected_rate,
        "total_request_bytes": bd.total_request_bytes,
        "total_response_bytes": total_resp_bytes,
        "avg_response_bytes": avg_response_bytes,
        "avg_bandwidth_bps": avg_bandwidth_bps,
        "avg_request_bandwidth_bps": avg_req_bandwidth_bps,
        "peak_in_flight": max_in_flight,
        "apdex": bd.apdex_json,
        "protocols": proto_list,
        "shape": shape,
        "has_http": has_http,
        "has_mazbri": has_mazbri,
        "has_multiple_endpoints": endpoint_count > 1,
        "has_multiple_tenants": tenant_count > 1,
        "has_multiple_windows": windows.len() > 1,
        "data_integrity": {
            "dropped_details": dropped_details,
            "missed_sends": missed_sends,
            "recorded_samples": bd.breakdown_json["samples"],
            "total_samples": samples,
        },
    })
}

/// Windows used to report and time the run. While a multiprocess run is active
/// (including after `resume`, when `run_windows` only holds pre-resume rows) or
/// before consolidation, read the workers' window files so every completed and
/// in-progress window is visible and loop/downtime gaps never count towards `achieved_qps`.
fn effective_windows(input: &ReportInput<'_>, db_windows: &[Value]) -> Vec<Value> {
    let processes = u32::try_from(input.record.processes).unwrap_or(1);
    if processes > 1 && (status_is_running(&input.record.status) || db_windows.is_empty()) {
        let merged = crate::engine::merge_worker_windows(
            input.paths,
            &input.record.id,
            processes,
            input.record.ended_at,
        );
        if !merged.is_empty() {
            return merged;
        }
    }
    db_windows.to_vec()
}

fn verdict_from_totals(
    record: &RunRecord,
    windows: &[Value],
    counters: &Value,
    percentiles: &Value,
    cb_metrics: Option<&callbacks::CallbackVerdictMetrics>,
) -> Verdict {
    let snapshot = serde_json::from_str::<RunSnapshot>(&record.snapshot_json).ok();
    let spec: Option<AssertSpec> = snapshot.as_ref().and_then(|s| s.assert.clone());
    let configured = record
        .current_qps
        .and_then(|v| u64::try_from(v).ok())
        .or_else(|| {
            snapshot
                .as_ref()
                .and_then(|s| s.template.effective_total_qps())
                .and_then(|v| u64::try_from(v).ok())
        });
    let shape = snapshot
        .as_ref()
        .map_or_else(LoadShape::default, |s| LoadShape {
            warmup_ms: s.template.warmup_secs.saturating_mul(1000).max(0),
            ramp_ms: if s.template.model == MODEL_OPEN_LOOP {
                s.template.ramp_secs.saturating_mul(1000).max(0)
            } else {
                0
            },
        });
    let elapsed_ms = effective_elapsed_ms(record, windows, shape);
    let actual = ActualMetrics::from_parts(&ActualParts {
        samples: json_u64(&counters["samples"]),
        success: json_u64(&counters["success"]),
        failure: json_u64(&counters["failure"]),
        p50_us: json_opt_u64(&percentiles["p50_us"]),
        p95_us: json_opt_u64(&percentiles["p95_us"]),
        p99_us: json_opt_u64(&percentiles["p99_us"]),
        max_us: json_opt_u64(&percentiles["max_us"]),
        configured_qps: configured,
        elapsed_ms,
        callback_delivery_rate: cb_metrics.and_then(|c| c.delivery_rate),
        callback_invalid_signatures: cb_metrics.and_then(|c| c.invalid_signatures),
        callback_p95_us: cb_metrics.and_then(|c| c.p95_us),
        callback_p99_us: cb_metrics.and_then(|c| c.p99_us),
    });
    evaluate(spec.as_ref(), &actual, status_is_running(&record.status))
}

/// Per-window load shape used to turn wall-clock time into "full-rate" time.
#[derive(Clone, Copy, Default)]
struct LoadShape {
    warmup_ms: i64,
    /// Linear ramp length; 0 for closed-loop runs (ramp does not pace them).
    ramp_ms: i64,
}

impl LoadShape {
    /// Full-rate-equivalent milliseconds contained in the first `t` ms of a
    /// window: during the ramp the target rate is `t / ramp` of full, so the
    /// ramp contributes `t² / (2·ramp)`.
    #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
    fn full_rate_ms(self, t: i64) -> i64 {
        let t = t.max(0);
        if self.ramp_ms <= 0 {
            return t;
        }
        if t <= self.ramp_ms {
            let tf = t as f64;
            return (tf * tf / (2.0 * self.ramp_ms as f64)).round() as i64;
        }
        self.ramp_ms / 2 + (t - self.ramp_ms)
    }

    /// Full-rate milliseconds of a window of `duration` ms that count towards
    /// `samples` (warmup samples are not counted, so warmup is excluded).
    fn counted_ms(self, duration: i64) -> i64 {
        let duration = duration.max(0);
        let warmup = self.warmup_ms.min(duration);
        self.full_rate_ms(duration) - self.full_rate_ms(warmup)
    }
}

/// Denominator for `achieved_qps`: sum of counted full-rate time over all
/// windows. Loop gaps between windows, warmup and the ramp deficit are
/// excluded so a perfect generator scores a ratio of ~1.0.
fn effective_elapsed_ms(record: &RunRecord, windows: &[Value], shape: LoadShape) -> Option<i64> {
    let now = i64::try_from(crate::db::unix_now_ms().unwrap_or(0)).unwrap_or(0);
    // An open window of a run that already ended (interrupted) closes at the
    // run's end, not at "now".
    let now = record.ended_at.unwrap_or(now);
    if windows.is_empty() {
        return elapsed_ms(record).map(|ms| shape.counted_ms(ms));
    }
    Some(windows_counted_ms(windows, shape, now))
}

/// Sum of counted full-rate time over window rows; open windows end at `now`.
///
/// Consecutive incomplete (`completed == false`) window segments produced by
/// mid-window stop/resume belong to the same logical round, so their active
/// durations are summed before subtracting per-round `warmup` / `ramp`.
fn windows_counted_ms(windows: &[Value], shape: LoadShape, now: i64) -> i64 {
    let mut total = 0_i64;
    let mut round_dur = 0_i64;
    let mut in_round = false;
    for w in windows {
        let Some(start) = w["started_at"].as_i64() else {
            continue;
        };
        let end = w["ended_at"].as_i64().unwrap_or(now);
        round_dur = round_dur.saturating_add(end.saturating_sub(start).max(0));
        in_round = true;
        let completed = w
            .get("completed")
            .and_then(Value::as_bool)
            .unwrap_or_else(|| w["ended_at"].is_number());
        if completed {
            total = total.saturating_add(shape.counted_ms(round_dur));
            round_dur = 0;
            in_round = false;
        }
    }
    if in_round {
        total = total.saturating_add(shape.counted_ms(round_dur));
    }
    total
}

fn elapsed_ms(record: &RunRecord) -> Option<i64> {
    let start = record.started_at?;
    let end = record
        .ended_at
        .unwrap_or_else(|| i64::try_from(crate::db::unix_now_ms().unwrap_or(0)).unwrap_or(0));
    Some(end.saturating_sub(start).max(0))
}

fn json_u64(value: &Value) -> u64 {
    value
        .as_u64()
        .or_else(|| value.as_i64().and_then(|n| u64::try_from(n).ok()))
        .unwrap_or(0)
}

fn json_opt_u64(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_i64().and_then(|n| u64::try_from(n).ok()))
}

fn counters_and_latency(
    input: &ReportInput<'_>,
    windows: &[Value],
) -> Result<(Value, LatencyStats)> {
    let worker_fallback = if windows.is_empty() && input.live_counters.is_none() {
        Some(load_worker_checkpoint_totals(input.paths, &input.record.id))
    } else {
        None
    };

    let counters = if let Some(live) = input.live_counters {
        json!({
            "samples": live.samples,
            "success": live.success,
            "failure": live.failure,
            "expected": live.expected,
            "bytes": live.bytes,
            "dropped_details": live.dropped_details,
            "missed_sends": live.missed_sends,
            "peak_in_flight": live.peak_in_flight,
        })
    } else if let Some((fallback_counters, _)) = worker_fallback.as_ref() {
        fallback_counters.clone()
    } else {
        sum_windows(windows)
    };

    let latency_stats = if let Some(live) = input.live_latency {
        live
    } else {
        let mut blobs = latest_checkpoint_blobs(input.conn, &input.record.id)?;
        if blobs.is_empty() {
            if let Some((_, fb_blobs)) = worker_fallback {
                blobs = fb_blobs;
            } else {
                let (_, fb_blobs) = load_worker_checkpoint_totals(input.paths, &input.record.id);
                blobs = fb_blobs;
            }
        }
        merge_latency_stats(&blobs, 60_000_000).unwrap_or_default()
    };
    Ok((counters, latency_stats))
}

/// Sum latest checkpoints across worker SQLite shards (`wNN.sqlite`).
#[must_use]
pub fn load_worker_checkpoint_totals(paths: &DataPaths, run_id: &str) -> (Value, Vec<Vec<u8>>) {
    let mut samples = 0_u64;
    let mut success = 0_u64;
    let mut failure = 0_u64;
    let mut expected = 0_u64;
    let mut bytes = 0_u64;
    let mut dropped = 0_u64;
    let mut missed = 0_u64;
    let mut blobs = Vec::new();
    for idx in paths.worker_indexes(run_id) {
        let Ok(Some(conn)) = open_existing_worker(paths, run_id, idx, true) else {
            continue;
        };
        if let Ok(Some(cp)) = crate::db::runs::latest_worker_checkpoint(&conn) {
            if let Ok(cnt) = serde_json::from_str::<CounterSnapshot>(&cp.counters_json) {
                samples = samples.saturating_add(cnt.samples);
                success = success.saturating_add(cnt.success);
                failure = failure.saturating_add(cnt.failure);
                expected = expected.saturating_add(cnt.expected);
                bytes = bytes.saturating_add(cnt.bytes);
                dropped = dropped.saturating_add(cnt.dropped_details);
                missed = missed.saturating_add(cnt.missed_sends);
            }
            if let Some(blob) = cp.histogram_blob.filter(|b| !b.is_empty()) {
                blobs.push(blob);
            }
        }
    }
    (
        json!({
            "samples": samples,
            "success": success,
            "failure": failure,
            "expected": expected,
            "bytes": bytes,
            "dropped_details": dropped,
            "missed_sends": missed,
        }),
        blobs,
    )
}

fn sum_windows(windows: &[Value]) -> Value {
    let mut samples = 0_u64;
    let mut success = 0;
    let mut failure = 0;
    let mut expected = 0;
    let mut bytes = 0;
    let mut dropped = 0;
    let mut missed = 0;
    for window in windows {
        samples += window["samples"].as_u64().unwrap_or(0);
        success += window["success"].as_u64().unwrap_or(0);
        failure += window["failure"].as_u64().unwrap_or(0);
        expected += window["expected"].as_u64().unwrap_or(0);
        bytes += window["bytes"].as_u64().unwrap_or(0);
        dropped += window["dropped_details"].as_u64().unwrap_or(0);
        missed += window["missed_sends"].as_u64().unwrap_or(0);
    }
    json!({
        "samples": samples,
        "success": success,
        "failure": failure,
        "expected": expected,
        "bytes": bytes,
        "dropped_details": dropped,
        "missed_sends": missed,
    })
}

/// Load and merge persisted second-level [`RingSlot`] buckets across workers
/// from `run_checkpoints`, falling back to `wNN.sqlite` `worker_checkpoints`.
#[must_use]
pub fn load_persisted_timeseries(
    paths: &DataPaths,
    conn: &Connection,
    run_id: &str,
) -> Vec<RingSlot> {
    let mut raw_series = latest_checkpoint_timeseries(conn, run_id).unwrap_or_default();
    if raw_series.is_empty() {
        for idx in paths.worker_indexes(run_id) {
            let Ok(Some(wconn)) = open_existing_worker(paths, run_id, idx, true) else {
                continue;
            };
            if let Ok(Some(cp)) = crate::db::runs::latest_worker_checkpoint(&wconn)
                && let Some(ts_json) = cp.timeseries_json.filter(|s| !s.is_empty())
            {
                raw_series.push(ts_json);
            }
        }
    }
    merge_timeseries_slots(
        raw_series
            .into_iter()
            .filter_map(|raw| serde_json::from_str::<Vec<RingSlot>>(&raw).ok())
            .flatten(),
    )
}

#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn ring_slots_to_json(slots: &[RingSlot]) -> Vec<Value> {
    ring_slots_to_json_with_samples(slots, &BTreeMap::new())
}

#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn ring_slots_to_json_with_samples(
    slots: &[RingSlot],
    per_sec: &BTreeMap<u64, PerSecondSampleStats>,
) -> Vec<Value> {
    slots
        .iter()
        .filter(|slot| slot.unix_sec != 0)
        .map(|slot| {
            let exact = per_sec.get(&slot.unix_sec);
            let avg_us = exact
                .and_then(|e| e.avg_us)
                .or_else(|| slot.avg_latency_us());
            let p50_us = exact
                .and_then(|e| e.p50_us)
                .or_else(|| slot.approx_quantile_us(0.50));
            let p90_us = exact
                .and_then(|e| e.p90_us)
                .or_else(|| slot.approx_quantile_us(0.90));
            let p95_us = exact
                .and_then(|e| e.p95_us)
                .or_else(|| slot.approx_quantile_us(0.95));
            let p99_us = exact
                .and_then(|e| e.p99_us)
                .or_else(|| slot.approx_quantile_us(0.99));
            let max_us = exact
                .and_then(|e| e.max_us)
                .or_else(|| (slot.latency_max_us > 0).then_some(slot.latency_max_us));
            let error_rate = if slot.samples > 0 {
                ((slot.failure as f64) / (slot.samples as f64) * 10000.0).round() / 10000.0
            } else {
                0.0
            };
            let error_classes = exact.map(|e| &e.error_classes);
            json!({
                "unix_sec": slot.unix_sec,
                "samples": slot.samples,
                "success": slot.success,
                "failure": slot.failure,
                "expected": slot.expected,
                "bytes": slot.bytes,
                "request_bytes": slot.request_bytes,
                "warmup": slot.warmup,
                "in_flight_max": slot.in_flight_max,
                "target_qps": slot.target_qps,
                "target_concurrency": slot.target_concurrency,
                "avg_latency_us": avg_us,
                "p50_us": p50_us,
                "p90_us": p90_us,
                "p95_us": p95_us,
                "p99_us": p99_us,
                "max_us": max_us,
                "error_rate": error_rate,
                "error_classes": error_classes,
            })
        })
        .collect()
}

/// Inclusive `(min_unix_sec, max_unix_sec)` covered by non-empty ring slots.
#[must_use]
pub fn slot_sec_range(slots: &[RingSlot]) -> Option<(u64, u64)> {
    let mut min_sec = u64::MAX;
    let mut max_sec = 0_u64;
    for slot in slots {
        if slot.unix_sec == 0 {
            continue;
        }
        min_sec = min_sec.min(slot.unix_sec);
        max_sec = max_sec.max(slot.unix_sec);
    }
    (max_sec > 0 && min_sec <= max_sec).then_some((min_sec, max_sec))
}

fn resolve_ring_slots(input: &ReportInput<'_>) -> Vec<RingSlot> {
    if let Some(slots) = input.live_ring.as_ref() {
        let sorted = merge_timeseries_slots(slots.iter().cloned());
        if !sorted.is_empty() {
            return sorted;
        }
    }
    load_persisted_timeseries(input.paths, input.conn, &input.record.id)
}

fn timeseries_points_from_slots(
    slots: &[RingSlot],
    windows: &[Value],
    per_sec: &BTreeMap<u64, PerSecondSampleStats>,
) -> Vec<Value> {
    if !slots.is_empty() {
        return ring_slots_to_json_with_samples(slots, per_sec);
    }
    windows
        .iter()
        .map(|window| {
            json!({
                "started_at": window["started_at"],
                "ended_at": window["ended_at"],
                "samples": window["samples"],
                "success": window["success"],
                "failure": window["failure"],
                "expected": window["expected"],
                "bytes": window["bytes"],
                "p50_us": window["p50_us"],
                "p95_us": window["p95_us"],
                "p99_us": window["p99_us"],
                "max_us": window["max_us"],
            })
        })
        .collect()
}

/// Query string for `GET /api/v1/runs/:id/samples`.
///
/// Unknown parameters are rejected so a client filter the server does not
/// implement fails loudly instead of being silently ignored.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SamplesQuery {
    pub product_id: Option<String>,
    /// Exact match on the tenant (`customer_name`).
    pub tenant: Option<String>,
    /// Exact match on the `X-Request-Id` recorded for the sample.
    pub request_id: Option<String>,
    /// Exact match on the trace-id of the `traceparent` sent.
    pub trace_id: Option<String>,
    pub success: Option<bool>,
    /// Exact match on `error_class` (e.g. `http`, `transport`, `assertion`).
    pub error_class: Option<String>,
    /// Only rows with `latency_us >= min_latency_us`.
    pub min_latency_us: Option<i64>,
    pub from_ms: Option<i64>,
    pub to_ms: Option<i64>,
    pub after_end_unix_ms: Option<i64>,
    pub after_worker: Option<u32>,
    pub after_seq: Option<i64>,
    pub limit: Option<u32>,
}

/// Keyset cursor `(end_unix_ms, worker, seq)`; all three parts or none.
#[derive(Debug, Clone, Copy)]
struct SampleCursor {
    end_unix_ms: i64,
    worker: u32,
    seq: i64,
}

impl SamplesQuery {
    /// Validate the cursor and filter values.
    ///
    /// # Errors
    ///
    /// Returns a human-readable message when the cursor is partial or a
    /// filter value is out of range.
    pub fn validate(&self) -> std::result::Result<(), String> {
        self.cursor()?;
        if self.min_latency_us.is_some_and(|v| v < 0) {
            return Err("min_latency_us must be >= 0".into());
        }
        Ok(())
    }

    fn cursor(&self) -> std::result::Result<Option<SampleCursor>, String> {
        match (self.after_end_unix_ms, self.after_worker, self.after_seq) {
            (None, None, None) => Ok(None),
            (Some(end_unix_ms), Some(worker), Some(seq)) => Ok(Some(SampleCursor {
                end_unix_ms,
                worker,
                seq,
            })),
            _ => {
                Err("cursor requires after_end_unix_ms, after_worker and after_seq together".into())
            }
        }
    }
}

/// One page of redacted sample rows plus an optional keyset cursor.
#[derive(Debug)]
pub struct SamplesPage {
    pub items: Vec<Value>,
    pub next: Option<Value>,
}

/// Merge-paginated sample rows from every worker database of a run.
///
/// # Errors
///
/// Returns an error if the query is invalid (see [`SamplesQuery::validate`])
/// or a worker database cannot be read.
pub fn query_samples(
    paths: &DataPaths,
    run_id: &str,
    snapshot_json: &str,
    query: &SamplesQuery,
) -> Result<SamplesPage> {
    let cursor = query.cursor().map_err(anyhow::Error::msg)?;
    let secrets =
        collect_secrets(&serde_json::from_str::<Value>(snapshot_json).unwrap_or(Value::Null));
    let limit = query.limit.unwrap_or(100).clamp(1, 1000) as usize;
    let indexes = paths.worker_indexes(run_id);
    let mut merged = Vec::new();
    for index in indexes {
        let mut rows = load_worker_samples(paths, run_id, index, query, cursor, limit)?;
        merged.append(&mut rows);
    }
    merged.sort_by(|a, b| {
        a.end_unix_ms
            .cmp(&b.end_unix_ms)
            .then(a.worker.cmp(&b.worker))
            .then(a.seq.cmp(&b.seq))
    });
    let more = merged.len() > limit;
    merged.truncate(limit);
    let next = if more {
        merged.last().map(|row| {
            json!({
                "after_end_unix_ms": row.end_unix_ms,
                "after_worker": row.worker,
                "after_seq": row.seq,
            })
        })
    } else {
        None
    };
    let items = merged
        .into_iter()
        .map(|row| row.into_json(&secrets))
        .collect();
    Ok(SamplesPage { items, next })
}

struct SampleRow {
    worker: u32,
    seq: i64,
    start_unix_ms: i64,
    end_unix_ms: i64,
    latency_us: i64,
    protocol: String,
    http_method: Option<String>,
    product_id: String,
    product_name: Option<String>,
    request_index: Option<i64>,
    http_status: Option<i64>,
    success: bool,
    expected: bool,
    reason: Option<String>,
    error_class: Option<String>,
    request_id: Option<String>,
    error: Option<String>,
    request_bytes: Option<i64>,
    response_bytes: Option<i64>,
    queue_us: Option<i64>,
    ttfb_us: Option<i64>,
    transfer_us: Option<i64>,
    crypto_seal_us: Option<i64>,
    crypto_unseal_us: Option<i64>,
    token_wait_us: Option<i64>,
    customer_name: Option<String>,
    trace_id: Option<String>,
    trace_echo: String,
    warmup: bool,
    captures: Option<String>,
    response_body: Option<String>,
}

impl SampleRow {
    fn into_json(self, secrets: &[String]) -> Value {
        json!({
            "worker": self.worker,
            "seq": self.seq,
            "start_unix_ms": self.start_unix_ms,
            "end_unix_ms": self.end_unix_ms,
            "latency_us": self.latency_us,
            "protocol": self.protocol,
            "http_method": self.http_method,
            "product_id": self.product_id,
            "product_name": self.product_name,
            "request_index": self.request_index,
            "http_status": self.http_status,
            "success": self.success,
            "expected": self.expected,
            "reason": self.reason,
            "error_class": self.error_class,
            "request_id": self.request_id,
            "error": self.error.map(|text| scrub_text(&text, secrets)),
            "request_bytes": self.request_bytes,
            "response_bytes": self.response_bytes,
            "queue_us": self.queue_us,
            "ttfb_us": self.ttfb_us,
            "transfer_us": self.transfer_us,
            "crypto_seal_us": self.crypto_seal_us,
            "crypto_unseal_us": self.crypto_unseal_us,
            "token_wait_us": self.token_wait_us,
            "customer_name": self.customer_name,
            "trace_id": self.trace_id,
            "trace_echo": self.trace_echo,
            "warmup": self.warmup,
            "captures": captures_json(self.captures.as_deref(), secrets),
            "response_body": self.response_body.map(|text| scrub_text(&text, secrets)),
        })
    }
}

/// Stored captures as a JSON object with secrets scrubbed (`{}` when none).
fn captures_json(raw: Option<&str>, secrets: &[String]) -> Value {
    let captured: BTreeMap<String, String> = raw
        .and_then(|text| serde_json::from_str(text).ok())
        .unwrap_or_default();
    Value::Object(
        captured
            .into_iter()
            .map(|(name, value)| (name, Value::String(scrub_text(&value, secrets))))
            .collect(),
    )
}

#[allow(clippy::too_many_lines)]
fn load_worker_samples(
    paths: &DataPaths,
    run_id: &str,
    worker: u32,
    query: &SamplesQuery,
    cursor: Option<SampleCursor>,
    limit: usize,
) -> Result<Vec<SampleRow>> {
    let Some(conn) = open_existing_worker(paths, run_id, worker, true)? else {
        return Ok(Vec::new());
    };
    // Global order is (end_unix_ms, worker, seq). Within one worker DB the
    // worker is fixed, so the keyset predicate reduces to
    // `end > E OR (end = E AND seq > tie_seq)` where tie_seq depends on how
    // this worker compares to the cursor's worker.
    let (after_end, tie_seq) = match cursor {
        None => (None, i64::MIN),
        Some(c) => {
            let tie = match worker.cmp(&c.worker) {
                std::cmp::Ordering::Greater => i64::MIN,
                std::cmp::Ordering::Equal => c.seq,
                std::cmp::Ordering::Less => i64::MAX,
            };
            (Some(c.end_unix_ms), tie)
        }
    };
    let exact = |value: Option<&String>| {
        value
            .map(|text| text.trim().to_string())
            .filter(|text| !text.is_empty())
    };
    let mut clauses: Vec<&'static str> = Vec::new();
    let mut values: Vec<rusqlite::types::Value> = Vec::new();
    if let Some(product_id) = query.product_id.as_deref() {
        clauses.push("product_id = ?");
        values.push(product_id.to_string().into());
    }
    if let Some(success) = query.success {
        clauses.push("success = ?");
        values.push(i64::from(success).into());
    }
    if let Some(from_ms) = query.from_ms {
        clauses.push("end_unix_ms >= ?");
        values.push(from_ms.into());
    }
    if let Some(to_ms) = query.to_ms {
        clauses.push("end_unix_ms <= ?");
        values.push(to_ms.into());
    }
    if let Some(error_class) = query
        .error_class
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        clauses.push("error_class = ?");
        values.push(error_class.to_string().into());
    }
    if let Some(min_latency_us) = query.min_latency_us {
        clauses.push("latency_us >= ?");
        values.push(min_latency_us.into());
    }
    if let Some(after_end) = after_end {
        // Explicit `end_unix_ms >= ?` lets SQLite seek `idx_samples_end` directly
        // instead of scanning from the start of the table on subsequent pages.
        clauses.push("end_unix_ms >= ? AND (end_unix_ms > ? OR seq > ?)");
        values.push(after_end.into());
        values.push(after_end.into());
        values.push(tie_seq.into());
    }
    if let Some(tenant) = exact(query.tenant.as_ref()) {
        clauses.push("customer_name = ?");
        values.push(tenant.into());
    }
    if let Some(request_id) = exact(query.request_id.as_ref()) {
        clauses.push("request_id = ?");
        values.push(request_id.into());
    }
    if let Some(trace_id) = exact(query.trace_id.as_ref()).map(|id| id.to_ascii_lowercase()) {
        clauses.push("trace_id = ?");
        values.push(trace_id.into());
    }
    let fetch = i64::try_from(limit + 1).unwrap_or(i64::MAX);
    values.push(fetch.into());
    let where_sql = if clauses.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", clauses.join(" AND "))
    };
    let sql = format!(
        "SELECT seq, start_unix_ms, end_unix_ms, latency_us, protocol, http_method,
                product_id, product_name, request_index, http_status, success, expected,
                reason, error_class, request_id, error, request_bytes, response_bytes,
                queue_us, ttfb_us, transfer_us, crypto_seal_us, crypto_unseal_us,
                token_wait_us, customer_name, trace_id, trace_echo,
                warmup, captures, response_body
         FROM samples
         {where_sql}
         ORDER BY end_unix_ms, seq
         LIMIT ?"
    );
    let mut stmt = conn.prepare(&sql).context("prepare samples query")?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(values.iter()), |row| {
            Ok(SampleRow {
                worker,
                seq: row.get(0)?,
                start_unix_ms: row.get(1)?,
                end_unix_ms: row.get(2)?,
                latency_us: row.get(3)?,
                protocol: row.get(4)?,
                http_method: row.get(5)?,
                product_id: row.get(6)?,
                product_name: row.get(7)?,
                request_index: row.get(8)?,
                http_status: row.get(9)?,
                success: row.get::<_, i64>(10)? != 0,
                expected: row.get::<_, i64>(11)? != 0,
                reason: row.get(12)?,
                error_class: row.get(13)?,
                request_id: row.get(14)?,
                error: row.get(15)?,
                request_bytes: row.get(16)?,
                response_bytes: row.get(17)?,
                queue_us: row.get(18)?,
                ttfb_us: row.get(19)?,
                transfer_us: row.get(20)?,
                crypto_seal_us: row.get(21)?,
                crypto_unseal_us: row.get(22)?,
                token_wait_us: row.get(23)?,
                customer_name: row.get(24)?,
                trace_id: row.get(25)?,
                trace_echo: row.get(26)?,
                warmup: row.get::<_, i64>(27)? != 0,
                captures: row.get(28)?,
                response_body: row.get(29)?,
            })
        })
        .context("query samples")?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .context("read samples")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::report::redact::{contains_any_secret, redact_value};

    #[test]
    fn effective_elapsed_excludes_warmup_ramp_deficit_and_loop_gaps() {
        let shape = LoadShape {
            warmup_ms: 5_000,
            ramp_ms: 10_000,
        };
        // 60s window, 10s ramp => 5s ramp-equivalent + 50s = 55s full-rate,
        // minus warmup (first 5s of the ramp = 5²/(2·10) = 1.25s) => 53.75s.
        assert_eq!(shape.counted_ms(60_000), 53_750);
        // Window shorter than warmup counts nothing.
        assert_eq!(shape.counted_ms(3_000), 0);
        let closed = LoadShape {
            warmup_ms: 2_000,
            ramp_ms: 0,
        };
        assert_eq!(closed.counted_ms(10_000), 8_000);
        // Two 10s windows separated by a long loop gap: only window time counts.
        let windows = vec![
            json!({"started_at": 1_000, "ended_at": 11_000}),
            json!({"started_at": 600_000, "ended_at": 610_000}),
        ];
        assert_eq!(windows_counted_ms(&windows, closed, 0), 16_000);
        // An open window is measured up to `now`.
        let open = vec![json!({"started_at": 1_000, "ended_at": null})];
        assert_eq!(windows_counted_ms(&open, closed, 6_000), 3_000);
    }

    #[test]
    fn report_json_and_html_do_not_contain_snapshot_secrets() {
        let snapshot = json!({
            "target": {
                "name": "gw",
                "client_key": "SECRET-CLIENT-KEY-ZZ11",
                "tenants": [{
                    "name": "t1",
                    "api_key": "SECRET-API-KEY-AAAA",
                    "tenant_key_base64": "SECRET-TENANT-KEY-BBBB"
                }]
            },
            "template": { "name": "once" }
        });
        let secrets = collect_secrets(&snapshot);
        assert_eq!(secrets.len(), 3);
        let redacted = redact_value(snapshot.clone());
        let html = html::render(&json!({
            "id": "run-1",
            "status": "finished",
            "snapshot": redacted,
            "counters": { "samples": 1, "success": 1, "failure": 0, "expected": 0 },
            "percentiles": {},
            "windows": [],
            "timeline": [],
            "interrupt_ranges": [],
            "timeseries": []
        }));
        let json_text = redacted.to_string();
        assert!(!contains_any_secret(&json_text, &secrets), "{json_text}");
        assert!(!contains_any_secret(&html, &secrets));
        assert!(!json_text.contains("api_key"));
        assert!(!json_text.contains("client_key"));
        assert!(!json_text.contains("tenant_key_base64"));
    }

    #[test]
    fn tenant_secret_is_redacted_while_suite_and_mode_stay() {
        let snapshot = json!({
            "target": {
                "name": "gw",
                "protocol": "mazbri",
                "tenants": [{
                    "name": "t1",
                    "api_key": "SECRET-API-KEY-EEEE",
                    "encryption_mode": "full",
                    "suite": "suite/gm-sm4-hmac-sm3",
                    "tenant_key_base64": "U0VDUkVULVRFTkFOVC1LRVktRkZGRg=="
                }]
            }
        });
        let secrets = collect_secrets(&snapshot);
        let redacted = redact_value(snapshot).to_string();
        assert!(!contains_any_secret(&redacted, &secrets), "{redacted}");
        assert!(!redacted.contains("SECRET-API-KEY-EEEE"));
        assert!(!redacted.contains("U0VDUkVULVRFTkFOVC1LRVktRkZGRg=="));
        assert!(redacted.contains("suite/gm-sm4-hmac-sm3"));
    }
}
