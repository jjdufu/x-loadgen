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
                Ok(CachedToken {
                    value: format!("tok-{n}"),
                    expires_at: Instant::now() + Duration::from_secs(60),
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
        broker.refresh_count().await,
        1,
        "concurrent get must single-flight"
    );
    broker.invalidate("tok-other").await;
    assert_eq!(broker.get().await.expect("cached"), "tok-1");
    broker.invalidate("tok-1").await;
    assert_eq!(broker.get().await.expect("refreshed"), "tok-2");

    let failing = TokenBroker::with_backoff(
        box_refresh(|| async { Err(TokenError("down".into())) }),
        Duration::from_millis(40),
    );
    assert!(failing.get().await.is_err());
    assert!(failing.get().await.is_err());
    assert_eq!(
        failing.refresh_count().await,
        1,
        "a get inside the backoff window must not call refresh again"
    );
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert!(failing.get().await.is_err());
    assert_eq!(failing.refresh_count().await, 2);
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
