//! Callback reconciliation, `HdrHistogram` latency quantiles/CDF, tenant×product
//! breakdowns, aligned forward-vs-callback timeseries, and standalone endpoint reports.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use anyhow::Result;
use hdrhistogram::Histogram;
use rusqlite::Connection;
use serde_json::{Value, json};

use crate::db::callbacks::{
    CallbackRunSpec, SIG_STATUS_MISSING_HEADERS, SIG_STATUS_TIMESTAMP_EXPIRED, SIG_STATUS_VALID,
    get_endpoint_record, query_deliveries_for_endpoints,
};
use crate::db::runs::{RunRecord, TimelineEvent};
use crate::db::{DataPaths, open_existing_worker};

const HIST_MAX_US: u64 = 600_000_000; // 10 minutes
const MAX_MISSING_LIST: usize = 200;
const MAX_ANOMALY_LIST: usize = 100;

/// Summary callback metrics fed into [`crate::run_assert::ActualParts`].
#[derive(Debug, Clone, Default)]
pub struct CallbackVerdictMetrics {
    pub delivery_rate: Option<f64>,
    pub invalid_signatures: Option<u64>,
    pub p95_us: Option<u64>,
    pub p99_us: Option<u64>,
}

/// Output of run-level callback reconciliation.
pub struct RunCallbacksReport {
    pub json: Value,
    pub verdict_metrics: CallbackVerdictMetrics,
}

/// Expected forward sample row extracted from worker SQLite shards.
#[derive(Debug, Clone)]
pub struct ExpectedSample {
    pub request_id: String,
    pub tenant: String,
    pub product_id: String,
    pub start_unix_ms: i64,
    pub end_unix_ms: i64,
}

/// Collect expected forward samples (non-warmup, 2xx HTTP status, with `request_id`)
/// from worker SQLite databases, optionally filtered by `product_ids`.
#[must_use]
pub fn load_expected_samples(
    paths: &DataPaths,
    run_id: &str,
    product_ids: &[String],
) -> Vec<ExpectedSample> {
    let filter: HashSet<&str> = product_ids
        .iter()
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let mut out = Vec::new();
    for idx in paths.worker_indexes(run_id) {
        let Ok(Some(wconn)) = open_existing_worker(paths, run_id, idx, true) else {
            continue;
        };
        let Ok(mut stmt) = wconn.prepare(
            "SELECT request_id, COALESCE(customer_name, '(none)'), product_id, start_unix_ms, end_unix_ms
             FROM samples
             WHERE warmup = 0
               AND http_status >= 200
               AND http_status < 300
               AND request_id IS NOT NULL
               AND request_id != ''",
        ) else {
            continue;
        };
        let Ok(rows) = stmt.query_map([], |row| {
            Ok(ExpectedSample {
                request_id: row.get(0)?,
                tenant: row.get(1)?,
                product_id: row.get(2)?,
                start_unix_ms: row.get(3)?,
                end_unix_ms: row.get(4)?,
            })
        }) else {
            continue;
        };
        for row in rows.flatten() {
            if !filter.is_empty() && !filter.contains(row.product_id.as_str()) {
                continue;
            }
            out.push(row);
        }
    }
    out
}

/// Build the full `report.callbacks` section and SLA verdict metrics for a run.
///
/// # Errors
///
/// Returns an error if callback deliveries cannot be queried.
#[allow(
    clippy::too_many_lines,
    clippy::cast_precision_loss,
    clippy::similar_names,
    clippy::items_after_statements
)]
pub fn build_run_callbacks_report(
    paths: &DataPaths,
    conn: &Connection,
    record: &RunRecord,
    spec: &CallbackRunSpec,
    timeline: &[TimelineEvent],
    forward_timeseries: &[Value],
) -> Result<RunCallbacksReport> {
    let mut endpoints_meta = Vec::new();
    for ep_id in &spec.endpoint_ids {
        if let Ok(rec) = get_endpoint_record(conn, ep_id) {
            endpoints_meta.push(json!({
                "id": rec.id,
                "slug": rec.slug,
                "name": rec.name,
                "protocol": rec.protocol,
                "ack_preset": rec.ack_preset,
                "ingest_path": format!("/api/v1/callbacks/ingest/{}", rec.slug),
            }));
        }
    }

    let drain_start = timeline
        .iter()
        .rev()
        .find(|e| e.event == "callback_drain_start");
    let drain_done = timeline
        .iter()
        .rev()
        .find(|e| e.event == "callback_drain_done");

    let window_start_ms = record
        .started_at
        .unwrap_or(record.created_at)
        .saturating_sub(1_000);
    let drain_end_ms = drain_done
        .and_then(|e| e.payload.as_ref()?.get("drain_end_ms")?.as_i64())
        .or_else(|| drain_done.map(|e| e.ts))
        .or(record.ended_at);
    let drain_elapsed_ms = drain_done
        .and_then(|e| e.payload.as_ref()?.get("drain_elapsed_ms")?.as_i64())
        .or_else(|| match (drain_start, drain_done) {
            (Some(s), Some(d)) => Some(d.ts.saturating_sub(s.ts).max(0)),
            _ => None,
        });
    let drain_timed_out = drain_done
        .and_then(|e| e.payload.as_ref()?.get("timed_out")?.as_bool())
        .unwrap_or(false);

    let expected_samples = load_expected_samples(paths, &record.id, &spec.product_ids);
    let mut expected_by_id: HashMap<String, ExpectedSample> =
        HashMap::with_capacity(expected_samples.len());
    for s in expected_samples {
        expected_by_id.entry(s.request_id.clone()).or_insert(s);
    }

    let deliveries = query_deliveries_for_endpoints(
        conn,
        &spec.endpoint_ids,
        Some(window_start_ms),
        drain_end_ms,
    )?;

    let mut sig_valid: u64 = 0;
    let mut sig_invalid: u64 = 0;
    let mut missing_headers: u64 = 0;
    let mut timestamp_expired: u64 = 0;
    let mut schema_valid_cnt: u64 = 0;
    let mut schema_invalid_cnt: u64 = 0;
    let mut schema_errors: BTreeMap<String, u64> = BTreeMap::new();
    let mut skews: Vec<i64> = Vec::new();

    let mut lag_hist = new_hist();
    let mut turnaround_hist = new_hist();
    let mut wire_hist = new_hist();

    // Per expected event_id tracking.
    struct EventTrack {
        attempts: u64,
        acked: bool,
        first_acked_ms: Option<i64>,
        acked_attempt_seq: Option<i64>,
    }
    let mut tracked: HashMap<String, EventTrack> = HashMap::new();
    let mut unmatched_events: BTreeSet<String> = BTreeSet::new();
    let mut duplicate_deliveries: u64 = 0;
    let mut anomalies: Vec<Value> = Vec::new();

    // Per (tenant, product_id) aggregation.
    struct GroupAgg {
        expected: u64,
        total_deliveries: u64,
        retried: u64,
        sig_valid: u64,
        acked_events: HashSet<String>,
        lag_hist: Histogram<u64>,
    }
    let mut groups: BTreeMap<(String, String), GroupAgg> = BTreeMap::new();
    for s in expected_by_id.values() {
        groups
            .entry((s.tenant.clone(), s.product_id.clone()))
            .or_insert_with(|| GroupAgg {
                expected: 0,
                total_deliveries: 0,
                retried: 0,
                sig_valid: 0,
                acked_events: HashSet::new(),
                lag_hist: new_hist(),
            })
            .expected += 1;
    }

    // Per-second callback bucket aligned with forward timeseries.
    struct CbSecBucket {
        deliveries: u64,
        acked: u64,
        lag_hist: Histogram<u64>,
    }
    let mut cb_by_sec: BTreeMap<u64, CbSecBucket> = BTreeMap::new();

    for d in &deliveries {
        match d.sig_status.as_str() {
            SIG_STATUS_VALID => sig_valid += 1,
            SIG_STATUS_MISSING_HEADERS => missing_headers += 1,
            SIG_STATUS_TIMESTAMP_EXPIRED => timestamp_expired += 1,
            _ => sig_invalid += 1,
        }
        if d.schema_valid {
            schema_valid_cnt += 1;
        } else {
            schema_invalid_cnt += 1;
            let err_key = d
                .schema_error
                .as_deref()
                .unwrap_or("schema_invalid")
                .to_string();
            *schema_errors.entry(err_key).or_insert(0) += 1;
        }
        if let Some(sk) = d.skew_ms {
            skews.push(sk);
        }
        if let Some(ts_str) = d.timestamp_header.as_deref()
            && let Ok(ts_secs) = ts_str.trim().parse::<i64>()
        {
            let wire_ms = d
                .received_at_ms
                .saturating_sub(ts_secs.saturating_mul(1000))
                .max(0);
            record_us(
                &mut wire_hist,
                u64::try_from(wire_ms).unwrap_or(0).saturating_mul(1000),
            );
        }

        let sec = u64::try_from(d.received_at_ms.max(0) / 1000).unwrap_or(0);
        let sec_bucket = cb_by_sec.entry(sec).or_insert_with(|| CbSecBucket {
            deliveries: 0,
            acked: 0,
            lag_hist: new_hist(),
        });
        sec_bucket.deliveries += 1;

        let is_valid_ack =
            d.sig_status == SIG_STATUS_VALID && (200..300).contains(&d.response_status);
        if is_valid_ack {
            sec_bucket.acked += 1;
        }

        let matched_sample = d
            .event_id
            .as_deref()
            .and_then(|eid| expected_by_id.get(eid));

        if let Some(sample) = matched_sample {
            let lag_ms = d.received_at_ms.saturating_sub(sample.end_unix_ms).max(0);
            let lag_us = u64::try_from(lag_ms).unwrap_or(0).saturating_mul(1000);
            record_us(&mut lag_hist, lag_us);
            record_us(&mut sec_bucket.lag_hist, lag_us);

            let entry = tracked
                .entry(sample.request_id.clone())
                .or_insert(EventTrack {
                    attempts: 0,
                    acked: false,
                    first_acked_ms: None,
                    acked_attempt_seq: None,
                });
            entry.attempts += 1;
            if entry.acked {
                duplicate_deliveries += 1;
            }
            if is_valid_ack && !entry.acked {
                entry.acked = true;
                entry.first_acked_ms = Some(d.received_at_ms);
                entry.acked_attempt_seq = Some(d.attempt_seq);
                let turn_ms = d.received_at_ms.saturating_sub(sample.start_unix_ms).max(0);
                let turn_us = u64::try_from(turn_ms).unwrap_or(0).saturating_mul(1000);
                record_us(&mut turnaround_hist, turn_us);
            }

            let g = groups
                .entry((sample.tenant.clone(), sample.product_id.clone()))
                .or_insert_with(|| GroupAgg {
                    expected: 0,
                    total_deliveries: 0,
                    retried: 0,
                    sig_valid: 0,
                    acked_events: HashSet::new(),
                    lag_hist: new_hist(),
                });
            g.total_deliveries += 1;
            if d.attempt_seq > 1 {
                g.retried += 1;
            }
            if d.sig_status == SIG_STATUS_VALID {
                g.sig_valid += 1;
            }
            if is_valid_ack {
                g.acked_events.insert(sample.request_id.clone());
            }
            record_us(&mut g.lag_hist, lag_us);
        } else if let Some(eid) = d.event_id.as_deref().filter(|s| !s.is_empty()) {
            unmatched_events.insert(eid.to_string());
        }

        if (!is_valid_ack || !d.schema_valid || matched_sample.is_none())
            && anomalies.len() < MAX_ANOMALY_LIST
        {
            anomalies.push(json!({
                "delivery_id": d.id,
                "endpoint_id": d.endpoint_id,
                "received_at_ms": d.received_at_ms,
                "event_id": d.event_id,
                "tenant_id": d.tenant_id,
                "product_id": d.product_id,
                "sig_status": d.sig_status,
                "schema_valid": d.schema_valid,
                "schema_error": d.schema_error,
                "attempt_seq": d.attempt_seq,
                "response_status": d.response_status,
                "matched": matched_sample.is_some(),
            }));
        }
    }

    let expected_events = expected_by_id.len() as u64;
    let unique_received = tracked.len() as u64;
    let unique_acked = tracked.values().filter(|t| t.acked).count() as u64;
    let delivery_rate = if expected_events > 0 {
        Some((unique_acked as f64) / (expected_events as f64))
    } else {
        None
    };

    let mut missing_events: Vec<String> = expected_by_id
        .keys()
        .filter(|eid| !tracked.get(*eid).is_some_and(|t| t.acked))
        .cloned()
        .collect();
    missing_events.sort();
    let missing_count = missing_events.len() as u64;
    missing_events.truncate(MAX_MISSING_LIST);

    let mut first_try: u64 = 0;
    let mut second_try: u64 = 0;
    let mut third_plus_try: u64 = 0;
    let mut unrecovered: u64 = 0;
    let mut retried_events: u64 = 0;
    for t in tracked.values() {
        if t.attempts > 1 {
            retried_events += 1;
        }
        if t.acked {
            match t.acked_attempt_seq.unwrap_or(1) {
                1 => first_try += 1,
                2 => second_try += 1,
                _ => third_plus_try += 1,
            }
        } else {
            unrecovered += 1;
        }
    }
    // Missing events that never even arrived count as unrecovered.
    let never_arrived = expected_events.saturating_sub(unique_received);
    unrecovered = unrecovered.saturating_add(never_arrived);

    let by_tenant_product: Vec<Value> = groups
        .into_iter()
        .map(|((tenant, product_id), g)| {
            let acked = g.acked_events.len() as u64;
            let rate = if g.expected > 0 {
                Some(round4((acked as f64) / (g.expected as f64)))
            } else {
                None
            };
            let retry_rate = if g.total_deliveries > 0 {
                Some(round4((g.retried as f64) / (g.total_deliveries as f64)))
            } else {
                None
            };
            let sig_rate = if g.total_deliveries > 0 {
                Some(round4((g.sig_valid as f64) / (g.total_deliveries as f64)))
            } else {
                None
            };
            json!({
                "tenant": tenant,
                "product_id": product_id,
                "expected": g.expected,
                "unique_acked": acked,
                "delivery_rate": rate,
                "total_deliveries": g.total_deliveries,
                "retried": g.retried,
                "retry_rate": retry_rate,
                "sig_valid": g.sig_valid,
                "sig_valid_rate": sig_rate,
                "p50_us": hist_quantile(&g.lag_hist, 0.50),
                "p95_us": hist_quantile(&g.lag_hist, 0.95),
                "p99_us": hist_quantile(&g.lag_hist, 0.99),
            })
        })
        .collect();

    // Aligned forward + callback timeseries.
    let mut all_secs: BTreeSet<u64> = cb_by_sec.keys().copied().collect();
    let mut fwd_by_sec: BTreeMap<u64, u64> = BTreeMap::new();
    for pt in forward_timeseries {
        if let Some(sec) = pt.get("unix_sec").and_then(Value::as_u64) {
            all_secs.insert(sec);
            fwd_by_sec.insert(sec, pt.get("samples").and_then(Value::as_u64).unwrap_or(0));
        }
    }
    let timeseries: Vec<Value> = all_secs
        .into_iter()
        .map(|sec| {
            let fwd_qps = fwd_by_sec.get(&sec).copied().unwrap_or(0);
            let cb = cb_by_sec.get(&sec);
            json!({
                "unix_sec": sec,
                "forward_qps": fwd_qps,
                "callback_qps": cb.map_or(0, |b| b.deliveries),
                "callback_acked_qps": cb.map_or(0, |b| b.acked),
                "callback_p95_us": cb.and_then(|b| hist_quantile(&b.lag_hist, 0.95)),
            })
        })
        .collect();

    let invalid_sigs_total = sig_invalid
        .saturating_add(missing_headers)
        .saturating_add(timestamp_expired);
    let lag_p95_us = hist_quantile(&lag_hist, 0.95);
    let lag_p99_us = hist_quantile(&lag_hist, 0.99);

    let report_json = json!({
        "endpoints": endpoints_meta,
        "product_ids": spec.product_ids,
        "drain": {
            "timeout_secs": spec.drain_timeout_secs,
            "elapsed_ms": drain_elapsed_ms,
            "timed_out": drain_timed_out,
            "start_ms": drain_start.map(|e| e.ts),
            "end_ms": drain_end_ms,
        },
        "reconciliation": {
            "expected_events": expected_events,
            "total_deliveries": deliveries.len() as u64,
            "unique_received": unique_received,
            "unique_acked": unique_acked,
            "delivery_rate": delivery_rate.map(round4),
            "missing_count": missing_count,
            "missing_events": missing_events,
            "unmatched_events": unmatched_events.len() as u64,
            "duplicate_deliveries": duplicate_deliveries,
            "retried_events": retried_events,
            "attempt_distribution": {
                "first_try": first_try,
                "second_try": second_try,
                "third_plus_try": third_plus_try,
                "unrecovered": unrecovered,
            },
        },
        "security": {
            "sig_valid": sig_valid,
            "sig_invalid": sig_invalid,
            "missing_headers": missing_headers,
            "timestamp_expired": timestamp_expired,
            "clock_skew_ms": skew_stats(&mut skews),
            "schema_valid": schema_valid_cnt,
            "schema_invalid": schema_invalid_cnt,
            "schema_errors": schema_errors,
        },
        "latency": {
            "delivery_lag_us": hist_summary(&lag_hist),
            "turnaround_us": hist_summary(&turnaround_hist),
            "wire_dispatch_us": hist_summary(&wire_hist),
        },
        "by_tenant_product": by_tenant_product,
        "timeseries": timeseries,
        "anomalies": anomalies,
    });

    Ok(RunCallbacksReport {
        json: report_json,
        verdict_metrics: CallbackVerdictMetrics {
            delivery_rate,
            invalid_signatures: Some(invalid_sigs_total),
            p95_us: lag_p95_us,
            p99_us: lag_p99_us,
        },
    })
}

/// Standalone structured acceptance report for a single callback endpoint over `[from_ms, to_ms]`.
///
/// # Errors
///
/// Returns an error if the endpoint does not exist or queries fail.
#[allow(clippy::cast_precision_loss, clippy::too_many_lines)]
pub fn build_endpoint_report(
    conn: &Connection,
    endpoint_id: &str,
    from_ms: Option<i64>,
    to_ms: Option<i64>,
) -> Result<Value> {
    let ep = get_endpoint_record(conn, endpoint_id)?;
    let rows = query_deliveries_for_endpoints(conn, std::slice::from_ref(&ep.id), from_ms, to_ms)?;

    let mut sig_valid: u64 = 0;
    let mut sig_invalid: u64 = 0;
    let mut missing_headers: u64 = 0;
    let mut timestamp_expired: u64 = 0;
    let mut schema_valid: u64 = 0;
    let mut schema_invalid: u64 = 0;
    let mut schema_errors: BTreeMap<String, u64> = BTreeMap::new();
    let mut response_statuses: BTreeMap<String, u64> = BTreeMap::new();
    let mut skews: Vec<i64> = Vec::new();
    let mut wire_hist = new_hist();
    let mut events_seen: HashSet<String> = HashSet::new();
    let mut events_acked: HashSet<String> = HashSet::new();
    let mut retried_deliveries: u64 = 0;
    let mut by_product: BTreeMap<String, (u64, u64, u64)> = BTreeMap::new();
    let mut by_sec: BTreeMap<u64, (u64, u64)> = BTreeMap::new();

    for d in &rows {
        match d.sig_status.as_str() {
            SIG_STATUS_VALID => sig_valid += 1,
            SIG_STATUS_MISSING_HEADERS => missing_headers += 1,
            SIG_STATUS_TIMESTAMP_EXPIRED => timestamp_expired += 1,
            _ => sig_invalid += 1,
        }
        if d.schema_valid {
            schema_valid += 1;
        } else {
            schema_invalid += 1;
            let k = d
                .schema_error
                .as_deref()
                .unwrap_or("schema_invalid")
                .to_string();
            *schema_errors.entry(k).or_insert(0) += 1;
        }
        *response_statuses
            .entry(d.response_status.to_string())
            .or_insert(0) += 1;
        if let Some(sk) = d.skew_ms {
            skews.push(sk);
        }
        if let Some(ts_str) = d.timestamp_header.as_deref()
            && let Ok(ts_secs) = ts_str.trim().parse::<i64>()
        {
            let wire_ms = d
                .received_at_ms
                .saturating_sub(ts_secs.saturating_mul(1000))
                .max(0);
            record_us(
                &mut wire_hist,
                u64::try_from(wire_ms).unwrap_or(0).saturating_mul(1000),
            );
        }
        if d.attempt_seq > 1 {
            retried_deliveries += 1;
        }
        let acked = d.sig_status == SIG_STATUS_VALID && (200..300).contains(&d.response_status);
        if let Some(eid) = d.event_id.as_deref().filter(|s| !s.is_empty()) {
            events_seen.insert(eid.to_string());
            if acked {
                events_acked.insert(eid.to_string());
            }
        }
        let prod = d.product_id.as_deref().unwrap_or("(unknown)").to_string();
        let p_entry = by_product.entry(prod).or_insert((0, 0, 0));
        p_entry.0 += 1;
        if d.sig_status == SIG_STATUS_VALID {
            p_entry.1 += 1;
        }
        if acked {
            p_entry.2 += 1;
        }
        let sec = u64::try_from(d.received_at_ms.max(0) / 1000).unwrap_or(0);
        let s_entry = by_sec.entry(sec).or_insert((0, 0));
        s_entry.0 += 1;
        if acked {
            s_entry.1 += 1;
        }
    }

    let total = rows.len() as u64;
    let acked_rate = if events_seen.is_empty() {
        None
    } else {
        Some(round4(
            (events_acked.len() as f64) / (events_seen.len() as f64),
        ))
    };

    Ok(json!({
        "endpoint": {
            "id": ep.id,
            "slug": ep.slug,
            "name": ep.name,
            "enabled": ep.enabled,
            "protocol": ep.protocol,
            "ack_preset": ep.ack_preset,
            "fault_policy": ep.fault_policy,
            "ingest_path": format!("/api/v1/callbacks/ingest/{}", ep.slug),
        },
        "window": {
            "from_ms": from_ms,
            "to_ms": to_ms,
        },
        "summary": {
            "total_deliveries": total,
            "unique_events": events_seen.len() as u64,
            "unique_acked": events_acked.len() as u64,
            "event_ack_rate": acked_rate,
            "retried_deliveries": retried_deliveries,
            "response_statuses": response_statuses,
        },
        "security": {
            "sig_valid": sig_valid,
            "sig_invalid": sig_invalid,
            "missing_headers": missing_headers,
            "timestamp_expired": timestamp_expired,
            "clock_skew_ms": skew_stats(&mut skews),
            "schema_valid": schema_valid,
            "schema_invalid": schema_invalid,
            "schema_errors": schema_errors,
        },
        "wire_dispatch_us": hist_summary(&wire_hist),
        "by_product": by_product.into_iter().map(|(product_id, (t, v, a))| json!({
            "product_id": product_id,
            "total_deliveries": t,
            "sig_valid": v,
            "acked": a,
        })).collect::<Vec<_>>(),
        "timeseries": by_sec.into_iter().map(|(unix_sec, (t, a))| json!({
            "unix_sec": unix_sec,
            "deliveries": t,
            "acked": a,
        })).collect::<Vec<_>>(),
    }))
}

fn new_hist() -> Histogram<u64> {
    Histogram::<u64>::new_with_bounds(1, HIST_MAX_US, 3).expect("valid histogram bounds")
}

fn record_us(hist: &mut Histogram<u64>, val_us: u64) {
    let clamped = val_us.clamp(1, HIST_MAX_US);
    let _ = hist.record(clamped);
}

fn hist_quantile(hist: &Histogram<u64>, q: f64) -> Option<u64> {
    if hist.is_empty() {
        None
    } else {
        Some(hist.value_at_quantile(q))
    }
}

#[allow(clippy::cast_precision_loss)]
fn hist_summary(hist: &Histogram<u64>) -> Value {
    if hist.is_empty() {
        return json!({
            "count": 0,
            "min_us": null,
            "avg_us": null,
            "stdev_us": null,
            "p50_us": null,
            "p75_us": null,
            "p90_us": null,
            "p95_us": null,
            "p99_us": null,
            "p999_us": null,
            "max_us": null,
            "cdf": [],
        });
    }
    let bounds_ms: &[(f64, Option<f64>, &str)] = &[
        (0.0, Some(50.0), "0-50ms"),
        (50.0, Some(100.0), "50-100ms"),
        (100.0, Some(250.0), "100-250ms"),
        (250.0, Some(500.0), "250-500ms"),
        (500.0, Some(1000.0), "0.5-1s"),
        (1000.0, Some(2000.0), "1-2s"),
        (2000.0, Some(5000.0), "2-5s"),
        (5000.0, None, ">5s"),
    ];
    let total = hist.len() as f64;
    let mut cdf = Vec::with_capacity(bounds_ms.len());
    let mut cumulative: u64 = 0;
    for &(lo_ms, hi_ms, label) in bounds_ms {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let lo_us = (lo_ms * 1000.0) as u64;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let hi_us = hi_ms.map_or(HIST_MAX_US, |h| ((h * 1000.0) as u64).saturating_sub(1));
        let count = if lo_us > hi_us {
            0
        } else {
            hist.count_between(lo_us.max(1), hi_us.max(1))
        };
        cumulative = cumulative.saturating_add(count);
        let pct = round2((count as f64 / total) * 100.0);
        let cum_pct = round2((cumulative as f64 / total) * 100.0);
        cdf.push(json!({
            "label": label,
            "from_ms": lo_ms,
            "to_ms": hi_ms,
            "count": count,
            "pct": pct,
            "cumulative_pct": cum_pct,
        }));
    }
    json!({
        "count": hist.len(),
        "min_us": hist.min(),
        "avg_us": round2(hist.mean()),
        "stdev_us": round2(hist.stdev()),
        "p50_us": hist.value_at_quantile(0.50),
        "p75_us": hist.value_at_quantile(0.75),
        "p90_us": hist.value_at_quantile(0.90),
        "p95_us": hist.value_at_quantile(0.95),
        "p99_us": hist.value_at_quantile(0.99),
        "p999_us": hist.value_at_quantile(0.999),
        "max_us": hist.max(),
        "cdf": cdf,
    })
}

#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
fn skew_stats(skews: &mut [i64]) -> Value {
    if skews.is_empty() {
        return json!({
            "min_skew_ms": null,
            "avg_skew_ms": null,
            "p99_skew_ms": null,
            "max_skew_ms": null,
        });
    }
    skews.sort_unstable();
    let min_v = skews[0];
    let max_v = skews[skews.len() - 1];
    let sum: f64 = skews.iter().map(|&v| v as f64).sum();
    let avg_v = round2(sum / (skews.len() as f64));
    let p99_idx = ((skews.len() as f64 * 0.99).ceil() as usize)
        .saturating_sub(1)
        .min(skews.len() - 1);
    let p99_v = skews[p99_idx];
    json!({
        "min_skew_ms": min_v,
        "avg_skew_ms": avg_v,
        "p99_skew_ms": p99_v,
        "max_skew_ms": max_v,
    })
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn round4(v: f64) -> f64 {
    (v * 10000.0).round() / 10000.0
}
