//! Unit tests for the streaming engine.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use futures::future::BoxFuture;

use super::{
    CachedToken, EngineConfig, EngineHandle, EngineModel, ExecOutcome, ExecutePlan, Metrics,
    ProductChoice, RING_CAPACITY, RequestCtx, RequestExecutor, SampleSink, TenantChoice,
    TokenBroker, TokenError, Weighted, box_refresh, mix_request_seed,
};
use crate::db::Sample;
use crate::engine::metrics::{OutcomeClass, unix_now_ms};

struct NullSink;

impl SampleSink for NullSink {
    fn try_send(&self, _sample: Sample) -> bool {
        true
    }
}

struct DropAllSink;

impl SampleSink for DropAllSink {
    fn try_send(&self, _sample: Sample) -> bool {
        false
    }
}

struct CollectingSink {
    samples: std::sync::Mutex<Vec<Sample>>,
}

impl CollectingSink {
    fn new() -> Self {
        Self {
            samples: std::sync::Mutex::new(Vec::new()),
        }
    }
}

impl SampleSink for CollectingSink {
    fn try_send(&self, sample: Sample) -> bool {
        self.samples
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(sample);
        true
    }
}

struct MockExecutor {
    delay: Duration,
    live: AtomicU64,
    peak: AtomicU64,
    started: AtomicU64,
    status: u16,
}

impl MockExecutor {
    fn new(delay: Duration) -> Self {
        Self {
            delay,
            live: AtomicU64::new(0),
            peak: AtomicU64::new(0),
            started: AtomicU64::new(0),
            status: 200,
        }
    }

    fn started(&self) -> u64 {
        self.started.load(Ordering::Relaxed)
    }

    fn peak(&self) -> u64 {
        self.peak.load(Ordering::Relaxed)
    }
}

impl RequestExecutor for MockExecutor {
    fn execute(&self, ctx: &RequestCtx) -> BoxFuture<'_, ExecOutcome> {
        let delay = self.delay;
        let status = self.status;
        let index = ctx.index;
        Box::pin(async move {
            let live = self.live.fetch_add(1, Ordering::Relaxed) + 1;
            self.peak.fetch_max(live, Ordering::Relaxed);
            self.started.fetch_add(1, Ordering::Relaxed);
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            self.live.fetch_sub(1, Ordering::Relaxed);
            let start = unix_now_ms();
            let latency = i64::try_from(delay.as_micros()).unwrap_or(1).max(1);
            ExecOutcome {
                start_unix_ms: start,
                end_unix_ms: start + latency / 1000,
                latency_us: latency,
                http_status: Some(i64::from(status)),
                transport_ok: status < 500,
                expected: false,
                reason: None,
                error_class: None,
                error: None,
                response_bytes: Some(8),
                request_id: Some(format!("r{index}")),
                customer_name: None,
                body: None,
                pre_send_wait_us: 0,
                ..ExecOutcome::default()
            }
        })
    }
}

fn plan() -> Arc<ExecutePlan> {
    Arc::new(ExecutePlan::new(
        vec![Weighted {
            weight: 1,
            value: ProductChoice {
                request_key: "req-1".into(),
                product_id: "P1".into(),
                product_name: Some("pay".into()),
            },
        }],
        vec![Weighted {
            weight: 1,
            value: TenantChoice { name: "t".into() },
        }],
        Vec::new(),
        super::SelectionMode::WeightedDeterministic,
        super::SelectionMode::WeightedDeterministic,
    ))
}

fn config(requests: u64, concurrency: u64, delay_unused: Duration) -> EngineConfig {
    let _ = delay_unused;
    EngineConfig {
        model: EngineModel::ClosedLoop,
        qps: None,
        concurrency,
        requests: Some(requests),
        duration: None,
        warmup: Duration::ZERO,
        ramp: Duration::ZERO,
        ramp_curve: None,
        prior_active_elapsed: Duration::ZERO,
        worker_index: 0,
        worker_count: 1,
        timeout: Duration::from_secs(10),
        arrival: super::ArrivalMode::Uniform,
        think_time_ms: None,
        plan: plan(),
    }
}

#[tokio::test]
async fn in_flight_never_exceeds_concurrency_and_does_not_precreate_all_tasks() {
    let executor = Arc::new(MockExecutor::new(Duration::from_millis(20)));
    let handle = EngineHandle::start(
        config(200, 16, Duration::ZERO),
        executor.clone(),
        Arc::new(NullSink),
    )
    .expect("start");
    tokio::time::sleep(Duration::from_millis(5)).await;
    let started_early = executor.started();
    assert!(
        started_early <= 24,
        "started {started_early} tasks immediately, expected around the concurrency cap"
    );
    let snapshot = handle.join().await.expect("join");
    assert!(
        snapshot.peak_in_flight <= 16,
        "peak in_flight {} exceeded concurrency",
        snapshot.peak_in_flight
    );
    assert!(executor.peak() <= 16, "executor peak {}", executor.peak());
    assert_eq!(snapshot.samples, 200);
    assert_eq!(
        snapshot.samples,
        snapshot.success + snapshot.failure + snapshot.expected
    );
}

#[tokio::test]
async fn duration_window_stops_issuing_and_drains_without_string_deadlines() {
    let executor = Arc::new(MockExecutor::new(Duration::from_millis(5)));
    let mut cfg = config(10_000, 8, Duration::ZERO);
    cfg.requests = None;
    cfg.duration = Some(Duration::from_millis(80));
    let started = Instant::now();
    let handle = EngineHandle::start(cfg, executor, Arc::new(NullSink)).expect("start");
    let snapshot = handle.join().await.expect("join");
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_millis(500),
        "window took too long to drain: {elapsed:?}"
    );
    assert!(snapshot.samples > 0);
    assert_eq!(snapshot.in_flight, 0);
    assert_eq!(
        snapshot.samples,
        snapshot.success + snapshot.failure + snapshot.expected
    );
}

#[test]
fn source_does_not_identify_deadlines_by_error_string() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/engine");
    let mut files = Vec::new();
    visit_rs(&root, &mut files);
    for path in files {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if name.contains("tests") {
            continue;
        }
        let text = fs::read_to_string(&path).expect("read");
        assert!(
            !text.contains("duration deadline reached"),
            "{} identifies deadlines by error string",
            path.display()
        );
    }
}

fn visit_rs(dir: &std::path::Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).expect("readdir") {
        let entry = entry.expect("entry");
        let path = entry.path();
        if path.is_dir() {
            visit_rs(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

#[tokio::test]
async fn histogram_and_ring_stay_fixed_size_after_many_samples() {
    let metrics = Metrics::new(1_000_000).expect("metrics");
    let sink = NullSink;
    for i in 0..5_000 {
        let sample = Sample {
            seq: None,
            start_unix_ms: 1_700_000_000_000 + i,
            end_unix_ms: 1_700_000_000_000 + i + 1,
            latency_us: 100 + (i % 50),
            product_id: "P1".into(),
            product_name: None,
            request_index: Some(i),
            http_status: Some(200),
            success: true,
            expected: false,
            reason: None,
            error_class: None,
            request_id: None,
            error: None,
            response_bytes: Some(4),
            customer_name: None,
            ..Sample::default()
        };
        metrics.record(sample, OutcomeClass::Success, false, &sink);
    }
    let counters = metrics.counters();
    assert_eq!(counters.samples, 5_000);
    assert_eq!(
        counters.samples,
        counters.success + counters.failure + counters.expected
    );
    assert_eq!(metrics.ring_len(), RING_CAPACITY);
    let blob = metrics.histogram_blob().expect("blob");
    assert_ne!(blob.len(), 0);
}

#[test]
fn run_histogram_survives_window_reset_and_restores_from_blob() {
    let metrics = Metrics::new(1_000_000).expect("metrics");
    let sink = NullSink;
    for i in 0..20 {
        let sample = Sample {
            seq: None,
            start_unix_ms: 1_700_000_000_000 + i,
            end_unix_ms: 1_700_000_000_001 + i,
            latency_us: 200 + i,
            product_id: "P1".into(),
            product_name: None,
            request_index: Some(i),
            http_status: Some(200),
            success: true,
            expected: false,
            reason: None,
            error_class: None,
            request_id: None,
            error: None,
            response_bytes: None,
            customer_name: None,
            ..Sample::default()
        };
        metrics.record(sample, OutcomeClass::Success, false, &sink);
    }
    let run_pct = metrics.percentiles_us();
    assert_eq!(run_pct, metrics.window_percentiles_us());
    assert!(run_pct.2.is_some(), "p99 should be present");
    metrics.reset_window_histogram();
    assert_eq!(
        metrics.window_percentiles_us(),
        (None, None, None, None),
        "window histogram is cleared"
    );
    assert_eq!(
        metrics.percentiles_us(),
        run_pct,
        "run-wide histogram survives the window reset"
    );
    let blob = metrics.histogram_blob().expect("blob");
    let restored = Metrics::new(1_000_000).expect("restored");
    restored.restore_histogram(&blob).expect("restore");
    assert_eq!(restored.percentiles_us(), run_pct);
    assert_eq!(restored.window_percentiles_us(), (None, None, None, None));
}

#[tokio::test]
async fn dropped_details_increment_when_try_send_fails() {
    let metrics = Metrics::new(1_000_000).expect("metrics");
    let sample = Sample {
        seq: None,
        start_unix_ms: 1,
        end_unix_ms: 2,
        latency_us: 10,
        product_id: "P1".into(),
        product_name: None,
        request_index: Some(0),
        http_status: Some(200),
        success: true,
        expected: false,
        reason: None,
        error_class: None,
        request_id: None,
        error: None,
        response_bytes: None,
        customer_name: None,
        ..Sample::default()
    };
    metrics.record(sample, OutcomeClass::Success, false, &DropAllSink);
    assert_eq!(metrics.counters().dropped_details, 1);
    assert_eq!(metrics.counters().samples, 1);
}

#[tokio::test]
async fn two_engines_do_not_share_metrics_or_queues() {
    let left_exec = Arc::new(MockExecutor::new(Duration::from_millis(1)));
    let right_exec = Arc::new(MockExecutor::new(Duration::from_millis(1)));
    let left_sink = Arc::new(CollectingSink::new());
    let right_sink = Arc::new(CollectingSink::new());
    let left = EngineHandle::start(config(40, 4, Duration::ZERO), left_exec, left_sink.clone())
        .expect("left");
    let mut right_cfg = config(15, 4, Duration::ZERO);
    right_cfg.plan = Arc::new(ExecutePlan::new(
        vec![Weighted {
            weight: 1,
            value: ProductChoice {
                request_key: "req-right".into(),
                product_id: "RIGHT".into(),
                product_name: None,
            },
        }],
        vec![],
        Vec::new(),
        super::SelectionMode::WeightedDeterministic,
        super::SelectionMode::WeightedDeterministic,
    ));
    let right = EngineHandle::start(right_cfg, right_exec, right_sink.clone()).expect("right");
    let left_snap = left.join().await.expect("left join");
    let right_snap = right.join().await.expect("right join");
    assert_eq!(left_snap.samples, 40);
    assert_eq!(right_snap.samples, 15);
    let left_n = left_sink
        .samples
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .len();
    let right_n = right_sink
        .samples
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .len();
    assert_eq!(left_n, 40);
    assert_eq!(right_n, 15);
    assert!(
        right_sink
            .samples
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .all(|s| s.product_id == "RIGHT")
    );
}

#[tokio::test]
async fn token_broker_single_flights_and_backs_off_after_failure() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_cb = Arc::clone(&attempts);
    let broker = Arc::new(TokenBroker::with_backoff(
        box_refresh(move || {
            let attempts_cb = Arc::clone(&attempts_cb);
            async move {
                let n = attempts_cb.fetch_add(1, Ordering::SeqCst) + 1;
                tokio::time::sleep(Duration::from_millis(30)).await;
                let now = Instant::now();
                Ok(CachedToken {
                    value: format!("tok-{n}"),
                    refresh_at: now + Duration::from_secs(60),
                    hard_expires_at: now + Duration::from_secs(120),
                })
            }
        }),
        Duration::from_millis(80),
    ));

    let mut joins = Vec::new();
    for _ in 0..8 {
        let broker = Arc::clone(&broker);
        joins.push(tokio::spawn(async move { broker.get().await }));
    }
    for join in joins {
        assert_eq!(join.await.expect("join").expect("token"), "tok-1");
    }
    assert_eq!(
        broker.refresh_count(),
        1,
        "concurrent get must single-flight"
    );
    broker.invalidate("tok-other");
    assert_eq!(broker.get().await.expect("cached"), "tok-1");
    broker.invalidate("tok-1");
    assert_eq!(broker.get().await.expect("refreshed"), "tok-2");

    let failing = TokenBroker::with_backoff(
        box_refresh(|| async { Err(TokenError("down".into())) }),
        Duration::from_millis(40),
    );
    assert!(failing.get().await.is_err());
    assert!(failing.get().await.is_err());
    assert_eq!(
        failing.refresh_count(),
        1,
        "a get inside the backoff window must not call refresh again"
    );
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert!(failing.get().await.is_err());
    assert_eq!(failing.refresh_count(), 2);
}

#[test]
fn mix_request_seed_is_deterministic_and_respects_weights() {
    let weights = [1_u64, 3, 1];
    let first = mix_request_seed(7, &weights);
    assert_eq!(first, mix_request_seed(7, &weights));
    let mut counts = [0_u32; 3];
    for seed in 0..1_000 {
        counts[mix_request_seed(seed, &weights)] += 1;
    }
    // The middle bucket has 3/5 of the weight, so it should win clearly.
    assert!(counts[1] > counts[0] && counts[1] > counts[2], "{counts:?}");
}

fn latency_sample(latency_us: i64) -> Sample {
    Sample {
        seq: None,
        start_unix_ms: 1_700_000_000_000,
        end_unix_ms: 1_700_000_000_001,
        latency_us,
        product_id: "P1".into(),
        product_name: None,
        request_index: Some(0),
        http_status: Some(200),
        success: true,
        expected: false,
        reason: None,
        error_class: None,
        request_id: None,
        error: None,
        response_bytes: None,
        customer_name: None,
        ..Sample::default()
    }
}

#[test]
fn histogram_keeps_samples_above_initial_ceiling() {
    // Ceiling 1s; a 90s outlier used to be dropped silently.
    let metrics = Metrics::new(1_000_000).expect("metrics");
    metrics.record(
        latency_sample(1_000),
        OutcomeClass::Success,
        false,
        &NullSink,
    );
    metrics.record(
        latency_sample(90_000_000),
        OutcomeClass::Failure,
        false,
        &NullSink,
    );
    let (_, _, _, max) = metrics.percentiles_us();
    let max = max.expect("max");
    assert!(max >= 89_000_000, "max {max} lost the outlier");
    // And the blob still merges (cluster merge used a fixed 60s ceiling).
    let blob = metrics.histogram_blob().expect("blob");
    let merged = super::merge_percentiles(&[blob], 60_000_000).expect("merge");
    assert!(merged.3.unwrap_or(0) >= 89_000_000, "{merged:?}");
}

#[test]
fn zero_latency_failures_stay_out_of_histogram() {
    let metrics = Metrics::new(1_000_000).expect("metrics");
    metrics.record(latency_sample(0), OutcomeClass::Failure, false, &NullSink);
    assert_eq!(metrics.counters().failure, 1);
    assert_eq!(metrics.percentiles_us().3, None);
    metrics.record(
        latency_sample(5_000),
        OutcomeClass::Success,
        false,
        &NullSink,
    );
    let (p50, ..) = metrics.percentiles_us();
    assert!(
        p50.unwrap_or(0) >= 4_990,
        "p50 {p50:?} dragged down by 0us failure"
    );
}

#[test]
fn queue_time_is_charged_to_histogram_not_sample() {
    let metrics = Metrics::new(1_000_000).expect("metrics");
    let sink = CollectingSink::new();
    metrics.record_with_queue(
        latency_sample(1_000),
        OutcomeClass::Success,
        false,
        50_000,
        &sink,
    );
    let (p50, ..) = metrics.percentiles_us();
    let p50 = p50.expect("p50");
    assert!((50_900..=51_100).contains(&p50), "p50 {p50}");
    let stored = sink.samples.lock().expect("lock");
    assert_eq!(
        stored[0].latency_us, 1_000,
        "stored sample keeps raw latency"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn open_loop_reaches_qps_well_above_one_thousand() {
    let executor = Arc::new(MockExecutor::new(Duration::from_millis(2)));
    let mut cfg = config(0, 200, Duration::ZERO);
    cfg.model = EngineModel::OpenLoop;
    cfg.qps = Some(5_000);
    cfg.requests = None;
    cfg.duration = Some(Duration::from_secs(1));
    let handle = EngineHandle::start(cfg, executor, Arc::new(NullSink)).expect("start");
    let snapshot = handle.join().await.expect("join");
    // The old relative scheduler capped at ~1000/s (1ms timer granularity).
    assert!(
        (4_500..=5_050).contains(&snapshot.samples),
        "dispatched {} at qps=5000 for 1s",
        snapshot.samples
    );
}

#[test]
fn failure_body_is_truncated_on_a_char_boundary() {
    use super::transport::{MAX_FAILURE_BODY_BYTES, failure_body_text};
    assert_eq!(failure_body_text("short"), "short");
    let long = "错".repeat(MAX_FAILURE_BODY_BYTES);
    let cut = failure_body_text(&long);
    assert!(cut.len() <= MAX_FAILURE_BODY_BYTES);
    assert!(cut.len() > MAX_FAILURE_BODY_BYTES - 3);
    assert!(cut.chars().all(|c| c == '错'));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn joinset_reaps_completed_tasks_when_below_concurrency_cap() {
    // Keep in_flight well below concurrency (64) so wait_for_slot never blocks;
    // without non-blocking reaping at the top of run_window, JoinSet::len()
    // would grow linearly to 1_200.
    let executor = Arc::new(MockExecutor::new(Duration::from_micros(200)));
    let mut cfg = config(1_200, 64, Duration::ZERO);
    cfg.model = EngineModel::OpenLoop;
    cfg.qps = Some(2_000);
    let handle = EngineHandle::start(cfg, executor, Arc::new(NullSink)).expect("start");
    let metrics = handle.metrics();
    let snapshot = handle.join().await.expect("join");
    assert_eq!(snapshot.samples, 1_200);
    let peak_cells = metrics.peak_task_set_len();
    assert!(
        peak_cells <= 64,
        "JoinSet retained completed task cells: peak_task_set_len={peak_cells} (peak_in_flight={})",
        snapshot.peak_in_flight
    );
}

#[test]
fn compute_token_windows_respects_jitter_bounds_zero_skew_and_short_ttl() {
    use super::mazbri::compute_token_windows;
    use std::collections::BTreeSet;

    // skew = 60s on 1800s JWT -> jitter in [0, 60s], refresh_after in [28m, 29m], hard = 1795s.
    let mut seen = BTreeSet::new();
    for _ in 0..32 {
        let (refresh, hard) = compute_token_windows(1800, Duration::from_secs(60));
        assert!(refresh >= Duration::from_mins(28) && refresh <= Duration::from_mins(29));
        assert_eq!(hard, Duration::from_secs(1795));
        seen.insert(refresh);
    }
    assert!(seen.len() > 1, "expected randomized refresh jitter");

    // Small skew (< 30s) caps jitter by skew.
    for _ in 0..32 {
        let (refresh, hard) = compute_token_windows(1800, Duration::from_secs(10));
        assert!(refresh >= Duration::from_secs(1780) && refresh <= Duration::from_secs(1790));
        assert_eq!(hard, Duration::from_secs(1795));
    }

    // skew = 0 -> zero jitter.
    for _ in 0..8 {
        let (refresh, hard) = compute_token_windows(1800, Duration::ZERO);
        assert_eq!(refresh, Duration::from_mins(30));
        assert_eq!(hard, Duration::from_mins(30));
    }

    // Short-lived token (expires_in <= skew) stays clamped at >= 1s without underflow.
    for _ in 0..8 {
        let (refresh, hard) = compute_token_windows(10, Duration::from_secs(30));
        assert_eq!(refresh, Duration::from_secs(1));
        assert_eq!(hard, Duration::from_secs(5));
    }
}

#[tokio::test]
async fn token_refresher_retries_503_once_and_does_not_retry_401() {
    use super::mazbri::token_refresher;
    use axum::{Router, http::StatusCode, routing::post};

    let hits_503 = Arc::new(AtomicUsize::new(0));
    let hits_503_srv = Arc::clone(&hits_503);
    let hits_401 = Arc::new(AtomicUsize::new(0));
    let hits_401_srv = Arc::clone(&hits_401);

    let app = Router::new()
        .route(
            "/retry-503",
            post(move || {
                let hits = Arc::clone(&hits_503_srv);
                async move {
                    let n = hits.fetch_add(1, Ordering::SeqCst);
                    if n == 0 {
                        (StatusCode::SERVICE_UNAVAILABLE, r#"{"error":"busy"}"#)
                    } else {
                        (
                            StatusCode::OK,
                            r#"{"success":true,"access_token":"tok-ok","expires_in":1800}"#,
                        )
                    }
                }
            }),
        )
        .route(
            "/fail-401",
            post(move || {
                let hits = Arc::clone(&hits_401_srv);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    (StatusCode::UNAUTHORIZED, r#"{"error":"bad key"}"#)
                }
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = reqwest::Client::new();
    let broker_503 = TokenBroker::new(token_refresher(
        client.clone(),
        format!("http://{addr}/retry-503"),
        "k1".into(),
        Duration::from_secs(60),
    ));
    let tok = broker_503.get().await.expect("503 retry succeeds");
    assert_eq!(tok, "tok-ok");
    assert_eq!(hits_503.load(Ordering::SeqCst), 2);

    let broker_401 = TokenBroker::new(token_refresher(
        client,
        format!("http://{addr}/fail-401"),
        "k1".into(),
        Duration::from_secs(60),
    ));
    assert!(broker_401.get().await.is_err());
    assert_eq!(
        hits_401.load(Ordering::SeqCst),
        1,
        "401 must not be retried"
    );

    srv.abort();
}

#[tokio::test]
async fn token_broker_soft_expiry_is_nonblocking_resilient_and_generation_guarded() {
    use tokio::sync::Notify;

    // 1. Soft-expiry concurrent callers do not block while refresher runs; transient failure
    //    preserves the still-valid token instead of clearing cache.
    let step = Arc::new(AtomicUsize::new(0));
    let refresh_started = Arc::new(Notify::new());
    let release_refresh = Arc::new(Notify::new());

    let step_cb = Arc::clone(&step);
    let started_cb = Arc::clone(&refresh_started);
    let release_cb = Arc::clone(&release_refresh);
    let broker = Arc::new(TokenBroker::with_backoff(
        box_refresh(move || {
            let step = Arc::clone(&step_cb);
            let started = Arc::clone(&started_cb);
            let release = Arc::clone(&release_cb);
            async move {
                let n = step.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    let now = Instant::now();
                    Ok(CachedToken {
                        value: "tok-v1".into(),
                        // Already soft-expired, still well within hard expiry.
                        refresh_at: now,
                        hard_expires_at: now + Duration::from_secs(60),
                    })
                } else {
                    started.notify_one();
                    release.notified().await;
                    Err(TokenError("transient 503".into()))
                }
            }
        }),
        Duration::from_millis(50),
    ));

    assert_eq!(broker.get().await.expect("initial token"), "tok-v1");

    // Trigger soft refresh in background.
    let b_ref = Arc::clone(&broker);
    let soft_refresher = tokio::spawn(async move { b_ref.get().await });
    refresh_started.notified().await;

    // Concurrent caller must immediately receive tok-v1 without blocking on the in-flight refresh.
    let t0 = Instant::now();
    assert_eq!(broker.get().await.expect("non-blocking reuse"), "tok-v1");
    assert!(t0.elapsed() < Duration::from_millis(20));

    // Fail the soft refresh; old token remains usable.
    release_refresh.notify_one();
    assert_eq!(
        soft_refresher
            .await
            .expect("join")
            .expect("fallback to still-valid token"),
        "tok-v1"
    );
    assert_eq!(
        broker.get().await.expect("still cached during backoff"),
        "tok-v1"
    );

    // 2. Generation guard: invalidate() during in-flight soft refresh prevents stale overwrite.
    let gen_step = Arc::new(AtomicUsize::new(0));
    let gen_started = Arc::new(Notify::new());
    let gen_release = Arc::new(Notify::new());

    let gen_step_cb = Arc::clone(&gen_step);
    let gen_started_cb = Arc::clone(&gen_started);
    let gen_release_cb = Arc::clone(&gen_release);
    let gen_broker = Arc::new(TokenBroker::new(box_refresh(move || {
        let step = Arc::clone(&gen_step_cb);
        let started = Arc::clone(&gen_started_cb);
        let release = Arc::clone(&gen_release_cb);
        async move {
            let n = step.fetch_add(1, Ordering::SeqCst);
            let now = Instant::now();
            match n {
                0 => Ok(CachedToken {
                    value: "tok-old".into(),
                    refresh_at: now,
                    hard_expires_at: now + Duration::from_secs(60),
                }),
                1 => {
                    started.notify_one();
                    release.notified().await;
                    Ok(CachedToken {
                        value: "tok-stale-from-soft".into(),
                        refresh_at: now + Duration::from_secs(60),
                        hard_expires_at: now + Duration::from_secs(120),
                    })
                }
                _ => Ok(CachedToken {
                    value: "tok-fresh-after-invalidate".into(),
                    refresh_at: now + Duration::from_secs(60),
                    hard_expires_at: now + Duration::from_secs(120),
                }),
            }
        }
    })));

    assert_eq!(gen_broker.get().await.expect("initial"), "tok-old");
    let gb = Arc::clone(&gen_broker);
    let inflight = tokio::spawn(async move { gb.get().await });
    gen_started.notified().await;

    // 401 arrives while soft refresh is in flight.
    gen_broker.invalidate("tok-old");
    gen_release.notify_one();
    let _ = inflight.await.expect("join");

    // Next get() must NOT see tok-stale-from-soft; it must fetch tok-fresh-after-invalidate.
    assert_eq!(
        gen_broker.get().await.expect("post-invalidate fetch"),
        "tok-fresh-after-invalidate"
    );
}

#[test]
fn payload_pool_validation_enforces_exclusivity_limits_and_size() {
    use crate::db::workspace::{MAX_PAYLOAD_POOL_BYTES, MAX_PAYLOAD_POOL_ITEMS, PayloadPoolSpec};
    use std::collections::BTreeMap;

    // Empty pool rejected.
    let empty = PayloadPoolSpec {
        selection: "random".into(),
        rows: Vec::new(),
        bodies: Vec::new(),
    };
    assert!(empty.validate().is_err());

    // Mutually exclusive rows + bodies rejected.
    let mut r = BTreeMap::new();
    r.insert("k".into(), "v".into());
    let both = PayloadPoolSpec {
        selection: "random".into(),
        rows: vec![r.clone()],
        bodies: vec![r#"{"a":1}"#.into()],
    };
    assert!(both.validate().is_err());

    // Bad selection rejected.
    let bad_sel = PayloadPoolSpec {
        selection: "weighted".into(),
        rows: vec![r.clone()],
        bodies: Vec::new(),
    };
    assert!(bad_sel.validate().is_err());

    // Over 100 items rejected.
    let too_many = PayloadPoolSpec {
        selection: "round_robin".into(),
        rows: Vec::new(),
        bodies: (0..=MAX_PAYLOAD_POOL_ITEMS)
            .map(|i| format!(r#"{{"i":{i}}}"#))
            .collect(),
    };
    assert!(too_many.validate().is_err());

    // Over 512 KiB rejected.
    let huge = PayloadPoolSpec {
        selection: "random".into(),
        rows: Vec::new(),
        bodies: vec!["x".repeat(MAX_PAYLOAD_POOL_BYTES + 64)],
    };
    assert!(huge.validate().is_err());

    // Valid rows and valid bodies pass.
    let ok_rows = PayloadPoolSpec {
        selection: "round_robin".into(),
        rows: vec![r],
        bodies: Vec::new(),
    };
    assert!(ok_rows.validate().is_ok());
    let ok_bodies = PayloadPoolSpec {
        selection: "random".into(),
        rows: Vec::new(),
        bodies: vec![r#"{"a":1}"#.into(), r#"{"a":2}"#.into()],
    };
    assert!(ok_bodies.validate().is_ok());
}

#[test]
fn prepared_request_payload_pool_precompiles_static_mazbri_pool_and_round_robins() {
    use super::transport::{CachedGatewayBody, PreparedPayloadPool, PreparedRequest};
    use crate::db::workspace::{HttpAuthSpec, PayloadPoolSpec, RequestBodySpec};
    use crate::expect::TransportExpect;
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::atomic::AtomicU64;

    let static_pool = PayloadPoolSpec {
        selection: "round_robin".into(),
        rows: Vec::new(),
        bodies: vec![r#"{"img":"a"}"#.into(), r#"{"img":"b"}"#.into()],
    };
    let mut prep_static = PreparedRequest {
        product_id_template: "30000137".into(),
        method: reqwest::Method::POST,
        endpoint_template: "/v1/identity/30000137".into(),
        params: Vec::new(),
        headers: Vec::new(),
        body: RequestBodySpec {
            content_type: Some("application/json".into()),
            body: Some("{}".into()),
            form: Vec::new(),
        },
        auth: HttpAuthSpec::none(),
        variables: BTreeMap::new(),
        timeout: None,
        transport: TransportExpect::Ok,
        checks: Vec::new(),
        captures: Vec::new(),
        custom_client: None,
        mazbri_mode: None,
        payload_pool: Some(PreparedPayloadPool::from_spec(&static_pool)),
        rr_counter: AtomicU64::new(0),
        static_gateway_body: CachedGatewayBody::Dynamic,
        static_gateway_plaintext: None,
        static_gateway_plaintext_pool: None,
    };
    prep_static.init_mazbri_cache();
    assert!(prep_static.static_gateway_plaintext.is_none());
    let precompiled = prep_static
        .static_gateway_plaintext_pool
        .as_ref()
        .expect("static bodies pool precompiled");
    assert_eq!(precompiled.len(), 2);
    assert!(String::from_utf8_lossy(&precompiled[0]).contains(r#""img":"a""#));
    assert!(String::from_utf8_lossy(&precompiled[1]).contains(r#""img":"b""#));
    assert_eq!(prep_static.draw_pool_slot(), Some(0));
    assert_eq!(prep_static.draw_pool_slot(), Some(1));
    assert_eq!(prep_static.draw_pool_slot(), Some(0));

    // Bodies containing runtime tokens (e.g. {{$randomUUID}}) must NOT populate static pool.
    let dynamic_pool = PayloadPoolSpec {
        selection: "random".into(),
        rows: Vec::new(),
        bodies: vec![
            r#"{"accessId":"{{$randomUUID}}","k":"1"}"#.into(),
            r#"{"accessId":"{{$randomUUID}}","k":"2"}"#.into(),
        ],
    };
    prep_static.payload_pool = Some(PreparedPayloadPool::from_spec(&dynamic_pool));
    prep_static.init_mazbri_cache();
    assert!(prep_static.static_gateway_plaintext.is_none());
    assert!(prep_static.static_gateway_plaintext_pool.is_none());

    // Random draw visits both slots across draws.
    let mut drawn = BTreeSet::new();
    for _ in 0..32 {
        if let Some(i) = prep_static.draw_pool_slot() {
            drawn.insert(i);
        }
    }
    assert_eq!(drawn.len(), 2);
}

async fn spawn_echo_server() -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
    use axum::{Json, Router, routing::post};
    let app = Router::new().route(
        "/echo",
        post(|Json(body): Json<serde_json::Value>| async move { Json(body) }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (addr, srv)
}

#[tokio::test]
async fn probe_executes_with_payload_pool_rows() {
    use crate::capture::Captures;
    use crate::db::workspace::{
        AssertionsSpec, HttpAuthSpec, MazbriRequestSpec, PROTOCOL_HTTP, PayloadPoolSpec,
        RequestBodySpec, TlsSpec,
    };
    use crate::engine::snapshot::{ExecutionRequest, ExecutionTarget};
    use crate::probe::run_probe;
    use std::collections::BTreeMap;

    let (addr, srv) = spawn_echo_server().await;
    let mut row0 = BTreeMap::new();
    row0.insert("plate".into(), "浙A11111".into());
    row0.insert("vin".into(), "VIN0001".into());
    let mut row1 = BTreeMap::new();
    row1.insert("plate".into(), "沪B22222".into());
    row1.insert("vin".into(), "VIN0002".into());

    let req_rows = ExecutionRequest {
        id: "r1".into(),
        name: "rows-probe".into(),
        protocol: PROTOCOL_HTTP.into(),
        method: "POST".into(),
        endpoint: format!("http://{addr}/echo"),
        params: Vec::new(),
        headers: Vec::new(),
        body: RequestBodySpec {
            content_type: Some("application/json".into()),
            body: Some(
                r#"{"accessId":"{{$randomUUID}}","plate":"{{row.plate}}","vin":"{{row.vin}}"}"#
                    .into(),
            ),
            form: Vec::new(),
        },
        auth: HttpAuthSpec::none(),
        mazbri: MazbriRequestSpec::default(),
        tls: TlsSpec::default(),
        assertions: AssertionsSpec::default(),
        captures: Vec::new(),
        payload_pool: Some(PayloadPoolSpec {
            selection: "round_robin".into(),
            rows: vec![row0, row1],
            bodies: Vec::new(),
        }),
        weight: 1,
        timeout_secs: Some(10),
        variables: BTreeMap::new(),
        secret_variables: Vec::new(),
    };
    let target_rows = ExecutionTarget {
        id: "t1".into(),
        name: "t1".into(),
        environment_id: None,
        environment_name: None,
        gateway_base_url: None,
        tls: TlsSpec::default(),
        tenants: Vec::new(),
        requests: vec![req_rows],
    };
    let resp0 = run_probe(target_rows.clone(), 0, false, Arc::new(Captures::new()))
        .await
        .expect("probe rows 0");
    assert!(resp0.transport_ok);
    assert_eq!(
        resp0.request_preview.unresolved_variables,
        Vec::<String>::new()
    );
    let body0 = resp0.body_json.expect("json");
    assert_eq!(body0["plate"], "浙A11111");
    assert_eq!(body0["vin"], "VIN0001");
    assert_eq!(body0["accessId"].as_str().map(str::len), Some(36));

    let resp1 = run_probe(target_rows, 1, false, Arc::new(Captures::new()))
        .await
        .expect("probe rows 1");
    let body1 = resp1.body_json.expect("json");
    assert_eq!(body1["plate"], "沪B22222");
    assert_eq!(body1["vin"], "VIN0002");
    srv.abort();
}

#[tokio::test]
async fn probe_executes_with_payload_pool_bodies() {
    use crate::capture::Captures;
    use crate::db::workspace::{
        AssertionsSpec, HttpAuthSpec, MazbriRequestSpec, PROTOCOL_HTTP, PayloadPoolSpec,
        RequestBodySpec, TlsSpec,
    };
    use crate::engine::snapshot::{ExecutionRequest, ExecutionTarget};
    use crate::probe::run_probe;
    use std::collections::BTreeMap;

    let (addr, srv) = spawn_echo_server().await;
    let req_bodies = ExecutionRequest {
        id: "r2".into(),
        name: "bodies-probe".into(),
        protocol: PROTOCOL_HTTP.into(),
        method: "POST".into(),
        endpoint: format!("http://{addr}/echo"),
        params: Vec::new(),
        headers: Vec::new(),
        body: RequestBodySpec {
            content_type: Some("application/json".into()),
            body: Some(r#"{"fallback":true}"#.into()),
            form: Vec::new(),
        },
        auth: HttpAuthSpec::none(),
        mazbri: MazbriRequestSpec::default(),
        tls: TlsSpec::default(),
        assertions: AssertionsSpec::default(),
        captures: Vec::new(),
        payload_pool: Some(PayloadPoolSpec {
            selection: "round_robin".into(),
            rows: Vec::new(),
            bodies: vec![
                r#"{"accessId":"{{$randomUUID}}","sample":1}"#.into(),
                r#"{"accessId":"{{$randomUUID}}","sample":2}"#.into(),
            ],
        }),
        weight: 1,
        timeout_secs: Some(10),
        variables: BTreeMap::new(),
        secret_variables: Vec::new(),
    };
    let target_bodies = ExecutionTarget {
        id: "t2".into(),
        name: "t2".into(),
        environment_id: None,
        environment_name: None,
        gateway_base_url: None,
        tls: TlsSpec::default(),
        tenants: Vec::new(),
        requests: vec![req_bodies],
    };
    let rb0 = run_probe(target_bodies.clone(), 0, false, Arc::new(Captures::new()))
        .await
        .expect("probe bodies 0");
    assert!(rb0.transport_ok);
    assert_eq!(rb0.body_json.expect("json")["sample"], 1);
    let rb1 = run_probe(target_bodies, 1, false, Arc::new(Captures::new()))
        .await
        .expect("probe bodies 1");
    assert_eq!(rb1.body_json.expect("json")["sample"], 2);
    srv.abort();
}

#[tokio::test]
async fn live_traffic_notify_wakes_slow_pacer_immediately() {
    let executor = Arc::new(MockExecutor::new(Duration::from_millis(1)));
    let mut cfg = config(20, 16, Duration::ZERO);
    cfg.model = EngineModel::OpenLoop;
    cfg.qps = Some(1);
    cfg.requests = Some(20);
    let started = Instant::now();
    let handle = EngineHandle::start(cfg, executor, Arc::new(NullSink)).expect("start");
    // Let the first request fire and the pacer go to sleep waiting ~1s for request #2.
    tokio::time::sleep(Duration::from_millis(40)).await;
    handle.set_qps(500);
    let snap = handle.join().await.expect("join");
    let elapsed = started.elapsed();
    assert_eq!(snap.samples, 20);
    assert!(
        elapsed < Duration::from_millis(500),
        "expected Notify wake to finish rapidly, took {elapsed:?}"
    );
}

#[tokio::test]
async fn closed_loop_pause_stops_dispatch_and_unpause_resumes() {
    let executor = Arc::new(MockExecutor::new(Duration::from_millis(5)));
    let metrics = Arc::new(Metrics::new(10_000_000).expect("metrics"));
    let traffic = Arc::new(super::LiveTraffic::new(0, 4));
    let cancel = tokio_util::sync::CancellationToken::new();
    let mut cfg = config(10_000, 4, Duration::ZERO);
    cfg.requests = None;
    cfg.duration = Some(Duration::from_secs(5));
    let handle = EngineHandle::start_with(
        cfg,
        executor.clone(),
        Arc::new(NullSink),
        Arc::clone(&traffic),
        Arc::clone(&metrics),
        cancel.clone(),
    );
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert!(executor.started() > 0);
    traffic.apply_immediate(0, 4, true);
    tokio::time::sleep(Duration::from_millis(40)).await;
    let paused_count = executor.started();
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(
        executor.started(),
        paused_count,
        "closed_loop must stop dispatching while paused"
    );
    traffic.apply_immediate(0, 4, false);
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(
        executor.started() > paused_count,
        "closed_loop must resume dispatching after unpause"
    );
    cancel.cancel();
    let _ = handle.join().await.expect("join");
}

#[tokio::test]
async fn closed_loop_ramp_gradually_raises_concurrency() {
    let executor = Arc::new(MockExecutor::new(Duration::from_millis(40)));
    let mut cfg = config(10_000, 12, Duration::ZERO);
    cfg.requests = None;
    cfg.duration = Some(Duration::from_millis(300));
    cfg.ramp = Duration::from_millis(1200);
    let handle = EngineHandle::start(cfg, executor.clone(), Arc::new(NullSink)).expect("start");
    let _ = handle.join().await.expect("join");
    // Over 300ms of a 1200ms ramp from 1 -> 12, concurrency stays around 1..=4, well below 12.
    assert!(
        executor.peak() <= 6,
        "closed_loop ramp should cap early concurrency, saw peak {}",
        executor.peak()
    );
}
