//! Streaming open-loop / closed-loop dispatcher.
//!
//! # Open-loop pacing
//!
//! Open-loop windows follow an *absolute* send schedule: the intended send
//! time of request `n + 1` is derived from the intended time of request `n`,
//! never from "now". A late timer wake-up therefore does not slow the run
//! down; the overdue sends are dispatched back to back until the schedule is
//! caught up. This keeps the achieved rate on target even when the target
//! interval is shorter than the runtime's timer resolution (~1 ms).
//!
//! When the concurrency cap or a slow target keeps the dispatcher behind
//! schedule, the time a request spent waiting past its intended send time is
//! added to the latency recorded in the histogram (coordinated-omission
//! correction). Sends that fall more than [`MAX_SCHEDULE_LAG`] behind are
//! dropped and counted as `missed_sends` instead of being fired in a burst.
//!
//! During a linear ramp the next send time is obtained by integrating the
//! ramped rate, so the very first sends of a ramp are spaced correctly instead
//! of being separated by one huge `1 / rate(≈0)` interval.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rand::RngExt;
use tokio::sync::Notify;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::db::profiles::{LoadConfig, MODEL_CLOSED_LOOP};

use super::cluster::apply_worker_split;
use super::execute::{ExecutePlan, execute_one};
use super::metrics::Metrics;
use super::transport::RequestExecutor;
use super::{EngineModel, SampleSink};

/// Longest a scheduled open-loop send may lag behind its intended time before
/// it is dropped and counted as missed.
pub const MAX_SCHEDULE_LAG: Duration = Duration::from_secs(1);

/// Timer lateness below this bound is treated as scheduling jitter of the
/// load generator itself and is not charged to the target's latency.
const TIMER_SLACK: Duration = Duration::from_millis(2);

/// Upper truncation cap on unit-mean exponential samples for Poisson arrival
/// (1 - e^{-8} ≈ 0.99966 preserves the mean while bounding pathological waits).
const POISSON_EXP_CAP: f64 = 8.0;

/// Live transition ramp applied by a runtime `PATCH /traffic` (with `ramp_secs > 0`)
/// or smooth unpause.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrafficTransition {
    pub started: Instant,
    pub duration: Duration,
    pub from_qps: f64,
    pub to_qps: f64,
    pub from_concurrency: u64,
    pub to_concurrency: u64,
}

impl TrafficTransition {
    fn as_curve(&self) -> RampCurve {
        let dur = self.duration.as_secs_f64();
        if dur <= 0.0 {
            return RampCurve::empty();
        }
        RampCurve::from_segments(vec![RampSegment {
            duration_secs: dur,
            start_qps: self.from_qps.max(0.0),
            end_qps: self.to_qps.max(0.0),
            start_concurrency: self.from_concurrency.max(1),
            end_concurrency: self.to_concurrency.max(1),
        }])
    }
}

/// Live knobs that [`EngineHandle`] and control pollers can change without interrupting in-flight requests.
pub struct LiveTraffic {
    pub qps: AtomicU64,
    pub concurrency: AtomicU64,
    pub paused: AtomicBool,
    epoch: AtomicU64,
    transition: Mutex<Option<TrafficTransition>>,
    notify: Notify,
}

impl LiveTraffic {
    /// Build a live traffic handle initialized at `(qps, concurrency)`.
    #[must_use]
    pub fn new(qps: u64, concurrency: u64) -> Self {
        Self {
            qps: AtomicU64::new(qps),
            concurrency: AtomicU64::new(concurrency.max(1)),
            paused: AtomicBool::new(false),
            epoch: AtomicU64::new(0),
            transition: Mutex::new(None),
            notify: Notify::new(),
        }
    }

    /// Current change epoch (incremented on every live traffic update).
    #[must_use]
    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    /// Whether request dispatch is currently paused (applies to both open-loop and closed-loop).
    #[must_use]
    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Relaxed)
    }

    /// Active runtime transition ramp, if any.
    #[must_use]
    pub fn transition(&self) -> Option<TrafficTransition> {
        *self
            .transition
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Wait future woken whenever QPS, concurrency, pause state, or transition changes.
    pub fn notified(&self) -> tokio::sync::futures::Notified<'_> {
        self.notify.notified()
    }

    /// Update target QPS immediately and wake any sleeping pacer.
    pub fn set_qps(&self, qps: u64) {
        *self
            .transition
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        self.qps.store(qps, Ordering::Relaxed);
        self.epoch.fetch_add(1, Ordering::Release);
        self.notify.notify_waiters();
    }

    /// Update concurrency cap immediately and wake any sleeping pacer.
    pub fn set_concurrency(&self, concurrency: u64) {
        *self
            .transition
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        self.concurrency
            .store(concurrency.max(1), Ordering::Relaxed);
        self.epoch.fetch_add(1, Ordering::Release);
        self.notify.notify_waiters();
    }

    /// Atomically apply `(qps, concurrency, paused)` immediately and wake sleeping dispatchers.
    pub fn apply_immediate(&self, qps: u64, concurrency: u64, paused: bool) {
        *self
            .transition
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        self.qps.store(qps, Ordering::Relaxed);
        self.concurrency
            .store(concurrency.max(1), Ordering::Relaxed);
        self.paused.store(paused, Ordering::Relaxed);
        self.epoch.fetch_add(1, Ordering::Release);
        self.notify.notify_waiters();
    }

    /// Apply `(qps, concurrency, paused)` with an optional smooth transition ramp from `(from_qps, from_conc)`.
    pub fn apply_with_ramp(
        &self,
        qps: u64,
        concurrency: u64,
        paused: bool,
        ramp: Duration,
        from_qps: f64,
        from_concurrency: u64,
    ) {
        let next_conc = concurrency.max(1);
        let transition = if !paused && !ramp.is_zero() {
            Some(TrafficTransition {
                started: Instant::now(),
                duration: ramp,
                from_qps: from_qps.max(0.0),
                to_qps: rate_of(qps),
                from_concurrency: from_concurrency.max(1),
                to_concurrency: next_conc,
            })
        } else {
            None
        };
        *self
            .transition
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = transition;
        self.qps.store(qps, Ordering::Relaxed);
        self.concurrency.store(next_conc, Ordering::Relaxed);
        self.paused.store(paused, Ordering::Relaxed);
        self.epoch.fetch_add(1, Ordering::Release);
        self.notify.notify_waiters();
    }
}

/// One piecewise-linear ramp segment on run-active elapsed time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RampSegment {
    /// Segment duration in seconds (`> 0.0`).
    pub duration_secs: f64,
    /// Starting open-loop QPS at the start of this segment (`>= 0.0`).
    pub start_qps: f64,
    /// Ending open-loop QPS at the end of this segment (`>= 0.0`).
    pub end_qps: f64,
    /// Starting concurrency cap at the start of this segment (`>= 1`).
    pub start_concurrency: u64,
    /// Ending concurrency cap at the end of this segment (`>= 1`).
    pub end_concurrency: u64,
}

/// Piecewise-linear run-level ramp curve supporting `0 -> Q`, non-zero start `Q0 -> Q`,
/// concurrency ramping (including closed-loop), and multi-stage startup plans.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RampCurve {
    segments: Vec<RampSegment>,
    total_secs: f64,
}

impl RampCurve {
    /// Empty curve (no ramp).
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            segments: Vec::new(),
            total_secs: 0.0,
        }
    }

    /// Construct from explicit segments, ignoring non-positive durations.
    #[must_use]
    pub fn from_segments(segments: Vec<RampSegment>) -> Self {
        let filtered: Vec<RampSegment> = segments
            .into_iter()
            .filter(|s| s.duration_secs.is_finite() && s.duration_secs > 0.0)
            .collect();
        let total_secs = filtered.iter().map(|s| s.duration_secs).sum();
        Self {
            segments: filtered,
            total_secs,
        }
    }

    /// Single linear ramp segment over `ramp`.
    #[must_use]
    pub fn linear(
        ramp: Duration,
        start_qps: f64,
        end_qps: f64,
        start_concurrency: u64,
        end_concurrency: u64,
    ) -> Self {
        let secs = ramp.as_secs_f64();
        if secs <= 0.0 {
            return Self::empty();
        }
        Self::from_segments(vec![RampSegment {
            duration_secs: secs,
            start_qps: start_qps.max(0.0),
            end_qps: end_qps.max(0.0),
            start_concurrency: start_concurrency.max(1),
            end_concurrency: end_concurrency.max(1),
        }])
    }

    /// Compile a worker-scoped (or run-wide when `worker_count == 1`) [`RampCurve`]
    /// from a frozen [`LoadConfig`].
    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn from_load_config(template: &LoadConfig, worker_index: u32, worker_count: u32) -> Self {
        let count = worker_count.max(1);
        let count_f = f64::from(count);
        let scale = template.process_scale();
        let split_conc = |total: i64| -> u64 {
            let total_u = u64::try_from(total.max(1)).unwrap_or(1);
            if count == 1 {
                total_u
            } else {
                apply_worker_split(total_u, worker_index, count).max(1)
            }
        };
        let split_qps = |total: i64| -> f64 { (total.max(0) as f64) / count_f };
        let base_conc_total = template.initial_total_concurrency();
        let base_conc = split_conc(base_conc_total);
        let closed_loop = template.model.trim() == MODEL_CLOSED_LOOP;

        if !template.ramp_stages.is_empty() {
            let mut segments = Vec::with_capacity(template.ramp_stages.len() * 2);
            let mut prev_qps = 0.0_f64;
            let mut prev_conc = 1_u64;
            for (idx, stage) in template.ramp_stages.iter().enumerate() {
                let target_q = stage
                    .qps
                    .map_or(0.0, |q| split_qps(q.saturating_mul(scale)));
                let target_c = stage
                    .concurrency
                    .map_or(base_conc, |c| split_conc(c.saturating_mul(scale)));
                if idx == 0 && stage.ramp_secs <= 0 {
                    prev_qps = target_q;
                    prev_conc = target_c;
                }
                if stage.ramp_secs > 0 {
                    segments.push(RampSegment {
                        duration_secs: stage.ramp_secs as f64,
                        start_qps: prev_qps,
                        end_qps: target_q,
                        start_concurrency: prev_conc.max(1),
                        end_concurrency: target_c.max(1),
                    });
                }
                let hold_secs = stage.duration_secs.saturating_sub(stage.ramp_secs);
                if hold_secs > 0 {
                    segments.push(RampSegment {
                        duration_secs: hold_secs as f64,
                        start_qps: target_q,
                        end_qps: target_q,
                        start_concurrency: target_c.max(1),
                        end_concurrency: target_c.max(1),
                    });
                }
                prev_qps = target_q;
                prev_conc = target_c;
            }
            return Self::from_segments(segments);
        }

        if template.ramp_secs <= 0 {
            return Self::empty();
        }
        let end_q = template.initial_total_qps().map_or(0.0, split_qps);
        let start_q = template
            .ramp_from_qps
            .map_or(0.0, |q| split_qps(q.saturating_mul(scale)));
        let start_c = template.ramp_from_concurrency.map_or_else(
            || if closed_loop { 1 } else { base_conc },
            |c| split_conc(c.saturating_mul(scale)),
        );
        Self::linear(
            Duration::from_secs(u64::try_from(template.ramp_secs).unwrap_or(0)),
            start_q,
            end_q,
            start_c,
            base_conc,
        )
    }

    /// True when no ramp segments are configured.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.total_secs <= 0.0 || self.segments.is_empty()
    }

    /// Total duration of all ramp segments in seconds.
    #[must_use]
    pub const fn total_secs(&self) -> f64 {
        self.total_secs
    }

    /// Instantaneous open-loop QPS at run-active time `t` seconds.
    #[must_use]
    pub fn rate_at(&self, t: f64, steady_rate: f64) -> f64 {
        if self.is_empty() || t >= self.total_secs {
            return steady_rate;
        }
        let mut cursor = 0.0;
        let clamped = t.max(0.0);
        for seg in &self.segments {
            let end = cursor + seg.duration_secs;
            if clamped < end {
                let frac = ((clamped - cursor) / seg.duration_secs).clamp(0.0, 1.0);
                return seg.start_qps + (seg.end_qps - seg.start_qps) * frac;
            }
            cursor = end;
        }
        steady_rate
    }

    /// Instantaneous concurrency cap at run-active time `t` seconds.
    #[must_use]
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_precision_loss,
        clippy::cast_sign_loss
    )]
    pub fn concurrency_at(&self, t: f64, steady_concurrency: u64) -> u64 {
        let steady = steady_concurrency.max(1);
        if self.is_empty() || t >= self.total_secs {
            return steady;
        }
        let mut cursor = 0.0;
        let clamped = t.max(0.0);
        for seg in &self.segments {
            let end = cursor + seg.duration_secs;
            if clamped < end {
                let frac = ((clamped - cursor) / seg.duration_secs).clamp(0.0, 1.0);
                let lo = seg.start_concurrency.max(1) as f64;
                let hi = seg.end_concurrency.max(1) as f64;
                let val = (lo + (hi - lo) * frac).round().max(1.0);
                return (val as u64).max(1);
            }
            cursor = end;
        }
        steady
    }

    /// Exact integral `∫_{t0}^{t1} rate(t) dt` (expected scheduled requests).
    #[must_use]
    pub fn integral_between(&self, t0: f64, t1: f64, steady_rate: f64) -> f64 {
        let a = t0.max(0.0);
        let b = t1.max(a);
        if b <= a {
            return 0.0;
        }
        if self.is_empty() || a >= self.total_secs {
            return (b - a) * steady_rate;
        }
        let mut area = 0.0;
        let mut cursor = 0.0;
        for seg in &self.segments {
            let seg_end = cursor + seg.duration_secs;
            if b <= cursor {
                break;
            }
            if a < seg_end {
                let lo = a.max(cursor) - cursor;
                let hi = b.min(seg_end) - cursor;
                let r_lo = seg.start_qps + (seg.end_qps - seg.start_qps) * (lo / seg.duration_secs);
                let r_hi = seg.start_qps + (seg.end_qps - seg.start_qps) * (hi / seg.duration_secs);
                area += f64::midpoint(r_lo, r_hi) * (hi - lo);
            }
            cursor = seg_end;
        }
        if b > self.total_secs {
            area += (b - a.max(self.total_secs)) * steady_rate;
        }
        area
    }

    /// Exact time `t1 >= t0` such that `integral_between(t0, t1, steady_rate) == budget`.
    #[must_use]
    pub fn advance_by_budget(&self, t0: f64, budget: f64, steady_rate: f64) -> f64 {
        let start = t0.max(0.0);
        if budget <= 0.0 {
            return start;
        }
        let steady = steady_rate.max(1e-9);
        if self.is_empty() || start >= self.total_secs {
            return start + budget / steady;
        }
        let mut rem_budget = budget;
        let mut cursor = 0.0;
        for seg in &self.segments {
            let seg_end = cursor + seg.duration_secs;
            if start >= seg_end {
                cursor = seg_end;
                continue;
            }
            let u0 = (start - cursor).max(0.0);
            let rem_dur = seg.duration_secs - u0;
            let k = (seg.end_qps - seg.start_qps) / seg.duration_secs;
            let r0 = seg.start_qps + k * u0;
            let seg_area = f64::midpoint(r0, seg.end_qps) * rem_dur;
            if rem_budget >= seg_area - 1e-12 {
                rem_budget = (rem_budget - seg_area).max(0.0);
                cursor = seg_end;
                if rem_budget <= 1e-12 {
                    return seg_end;
                }
                continue;
            }
            // Solve r0 * dt + 0.5 * k * dt^2 = rem_budget cleanly for k > 0, k < 0, and k == 0.
            let disc = (r0 * r0 + 2.0 * k * rem_budget).max(0.0);
            let denom = r0 + disc.sqrt();
            let dt = if denom > 1e-15 {
                (2.0 * rem_budget) / denom
            } else {
                rem_dur
            };
            return (cursor + u0 + dt.min(rem_dur)).min(seg_end);
        }
        self.total_secs + rem_budget / steady
    }
}

/// Inter-arrival spacing distribution for open-loop pacing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ArrivalMode {
    /// Constant `1 / rate` spacing.
    #[default]
    Uniform,
    /// Exponential (Poisson process) inter-arrival spacing with mean `1 / rate`.
    Poisson,
}

impl ArrivalMode {
    /// Parse from optional serialized name; defaults to `Uniform`.
    #[must_use]
    pub fn from_opt_str(raw: Option<&str>) -> Self {
        match raw.map(str::trim) {
            Some("poisson") => Self::Poisson,
            _ => Self::Uniform,
        }
    }
}

/// Configuration for a single window of load.
pub struct WindowPlan {
    pub model: EngineModel,
    pub requests: Option<u64>,
    pub duration: Option<Duration>,
    pub warmup: Duration,
    pub ramp: Duration,
    /// Optional run-level piecewise-linear ramp curve (overrides `ramp` when present).
    pub ramp_curve: Option<RampCurve>,
    /// Cumulative active elapsed time already spent by this run before this window opened.
    pub prior_active_elapsed: Duration,
    pub worker_index: u32,
    pub worker_count: u32,
    pub arrival: ArrivalMode,
    pub think_time_ms: Option<(u64, u64)>,
    pub execute: Arc<ExecutePlan>,
}

/// Dispatch requests until the window is cancelled or exhausted, then drain.
#[allow(clippy::too_many_lines)]
pub async fn run_window(
    plan: WindowPlan,
    traffic: Arc<LiveTraffic>,
    metrics: Arc<Metrics>,
    cancel: CancellationToken,
    executor: Arc<dyn RequestExecutor>,
    sink: Arc<dyn SampleSink>,
) {
    let started = Instant::now();
    let deadline = plan.duration.map(|d| started + d);
    let mut next_index = 0_u64;
    let init_qps = traffic.qps.load(Ordering::Relaxed);
    let init_conc = traffic.concurrency.load(Ordering::Relaxed).max(1);
    let curve = plan.ramp_curve.unwrap_or_else(|| {
        if plan.ramp.is_zero() {
            RampCurve::empty()
        } else {
            let start_c = if plan.model == EngineModel::ClosedLoop {
                1
            } else {
                init_conc
            };
            RampCurve::linear(plan.ramp, 0.0, rate_of(init_qps), start_c, init_conc)
        }
    });
    let mut pacer = Pacer::new(
        started,
        plan.prior_active_elapsed,
        curve,
        plan.arrival,
        plan.worker_index,
        plan.worker_count.max(1),
    );
    let mut last_epoch = traffic.epoch();
    if let Some(tr) = traffic.transition() {
        pacer.set_transition(tr);
    }
    let mut tasks: JoinSet<()> = JoinSet::new();

    'dispatch: loop {
        while tasks.try_join_next().is_some() {}

        if cancel.is_cancelled() {
            break;
        }
        if let Some(max) = plan.requests
            && next_index >= max
        {
            break;
        }
        if let Some(end) = deadline
            && Instant::now() >= end
        {
            break;
        }

        let cur_epoch = traffic.epoch();
        if cur_epoch != last_epoch {
            last_epoch = cur_epoch;
            pacer.on_traffic_update(Instant::now(), &traffic);
        }

        // Pause gate for both open-loop and closed-loop (guard pause or explicit qps=0).
        if traffic.is_paused()
            || (plan.model == EngineModel::OpenLoop && traffic.qps.load(Ordering::Relaxed) == 0)
        {
            pacer.reset();
            let notified = traffic.notified();
            tokio::pin!(notified);
            if traffic.epoch() != last_epoch {
                continue;
            }
            if !traffic.is_paused()
                && (plan.model != EngineModel::OpenLoop || traffic.qps.load(Ordering::Relaxed) > 0)
            {
                continue;
            }
            tokio::select! {
                () = cancel.cancelled() => break,
                () = &mut notified => continue,
                () = tokio::time::sleep(Duration::from_millis(100)) => continue,
            }
        }

        // 1. Open loop: wait for the next slot of the absolute schedule, waking immediately on live patches.
        let mut intended: Option<Instant> = None;
        let mut paced_lag = Duration::ZERO;
        let mut target_qps: Option<u64> = None;
        if plan.model == EngineModel::OpenLoop {
            loop {
                let epoch_now = traffic.epoch();
                if epoch_now != last_epoch {
                    last_epoch = epoch_now;
                    pacer.on_traffic_update(Instant::now(), &traffic);
                }
                if traffic.is_paused() || traffic.qps.load(Ordering::Relaxed) == 0 {
                    continue 'dispatch;
                }
                let qps = traffic.qps.load(Ordering::Relaxed);
                let now = Instant::now();
                let missed = pacer.skip_stale(now, qps);
                if missed > 0 {
                    metrics.add_missed_sends(missed);
                }
                let due = pacer.due(now, qps);
                if let Some(end) = deadline
                    && due >= end
                {
                    // Wait until either the window deadline, cancel, or a speedup patch pulls `due` earlier.
                    let notified = traffic.notified();
                    tokio::pin!(notified);
                    if traffic.epoch() != last_epoch {
                        continue;
                    }
                    tokio::select! {
                        () = cancel.cancelled() => break 'dispatch,
                        () = &mut notified => continue,
                        () = tokio::time::sleep_until(end.into()) => break 'dispatch,
                    }
                }
                if Instant::now() < due {
                    let notified = traffic.notified();
                    tokio::pin!(notified);
                    if traffic.epoch() != last_epoch {
                        continue;
                    }
                    tokio::select! {
                        () = cancel.cancelled() => break 'dispatch,
                        () = &mut notified => continue,
                        () = tokio::time::sleep_until(due.into()) => {}
                    }
                    if cancel.is_cancelled() {
                        break 'dispatch;
                    }
                    if traffic.epoch() != last_epoch {
                        continue;
                    }
                }
                // Always reload fresh QPS after sleeping so advance() never reuses a stale pre-sleep rate.
                if traffic.is_paused() {
                    continue 'dispatch;
                }
                let fresh_qps = traffic.qps.load(Ordering::Relaxed);
                if fresh_qps == 0 {
                    continue 'dispatch;
                }
                target_qps = Some(pacer.instantaneous_qps_share(due, fresh_qps));
                pacer.advance(fresh_qps);
                intended = Some(due);
                // Lag that already existed when the slot became due (catch-up
                // after back-pressure). Small timer lateness is ignored.
                let lag = Instant::now().saturating_duration_since(due);
                if lag >= TIMER_SLACK {
                    paced_lag = lag;
                }
                break;
            }
        }

        // 2. Respect the (possibly ramping) concurrency cap.
        let steady_conc = traffic.concurrency.load(Ordering::Relaxed).max(1);
        let concurrency = pacer.instantaneous_concurrency(Instant::now(), steady_conc);
        let slot_wait_started = Instant::now();
        if !wait_for_slot(&metrics, concurrency, &cancel, &traffic, &mut tasks).await {
            break;
        }
        // Re-check stop/pause conditions after waiting for a slot.
        if cancel.is_cancelled() {
            break;
        }
        if let Some(end) = deadline
            && Instant::now() >= end
        {
            break;
        }
        if traffic.is_paused() {
            continue;
        }
        let queue_delay = if intended.is_some() {
            paced_lag + Instant::now().saturating_duration_since(slot_wait_started)
        } else {
            Duration::ZERO
        };
        let queue_us = u64::try_from(queue_delay.as_micros()).unwrap_or(u64::MAX);

        let index = next_index;
        next_index = next_index.saturating_add(1);
        let warmup = intended
            .unwrap_or_else(Instant::now)
            .saturating_duration_since(started)
            < plan.warmup;
        metrics.begin_in_flight();
        let guard = InFlightGuard(Arc::clone(&metrics));
        let exec = Arc::clone(&executor);
        let exec_plan = Arc::clone(&plan.execute);
        let metrics_task = Arc::clone(&metrics);
        let sink_task = Arc::clone(&sink);
        let target_conc = Some(concurrency);
        let think_range = (plan.model == EngineModel::ClosedLoop)
            .then_some(plan.think_time_ms)
            .flatten()
            .filter(|(_, hi)| *hi > 0);
        let task_cancel = cancel.clone();
        tasks.spawn(async move {
            // Dropped on completion *and* on panic, so a panicking request
            // can never leave `in_flight` permanently elevated.
            let _guard = guard;
            let mut executed = execute_one(&exec_plan, exec.as_ref(), index).await;
            executed.sample.queue_us = i64::try_from(queue_us).ok();
            metrics_task.record_with_queue_and_targets(
                executed.sample,
                executed.class,
                warmup,
                queue_us.saturating_add(executed.pre_send_wait_us),
                target_qps,
                target_conc,
                sink_task.as_ref(),
            );
            if let Some((lo, hi)) = think_range {
                let ms = if hi <= lo {
                    lo
                } else {
                    rand::rng().random_range(lo..=hi)
                };
                if ms > 0 {
                    tokio::select! {
                        () = task_cancel.cancelled() => {}
                        () = tokio::time::sleep(Duration::from_millis(ms)) => {}
                    }
                }
            }
        });
        #[cfg(test)]
        metrics.observe_task_set_len(tasks.len());
    }

    while tasks.join_next().await.is_some() {}
}

/// Decrements `in_flight` when dropped.
struct InFlightGuard(Arc<Metrics>);

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.0.end_in_flight();
    }
}

async fn wait_for_slot(
    metrics: &Metrics,
    concurrency: u64,
    cancel: &CancellationToken,
    traffic: &LiveTraffic,
    tasks: &mut JoinSet<()>,
) -> bool {
    loop {
        if cancel.is_cancelled() {
            return false;
        }
        if traffic.is_paused() {
            return true;
        }
        if metrics.in_flight() < concurrency {
            return true;
        }
        let notified = traffic.notified();
        tokio::pin!(notified);
        tokio::select! {
            () = cancel.cancelled() => return false,
            () = &mut notified => return true,
            joined = tasks.join_next() => {
                if joined.is_none() {
                    // No tasks, but in_flight was high: yield and re-check.
                    tokio::task::yield_now().await;
                }
            }
        }
    }
}

/// Absolute open-loop send schedule supporting run-level piecewise-linear ramps,
/// live transition ramps, non-homogeneous Poisson arrivals, and multi-worker phase staggering.
struct Pacer {
    window_started: Instant,
    prior_active_elapsed: Duration,
    startup_curve: RampCurve,
    transition: Option<(Instant, RampCurve)>,
    startup_superseded: bool,
    arrival: ArrivalMode,
    worker_index: u32,
    worker_count: u32,
    /// Intended send time of the next request; `None` until the first send (or after a pause).
    next: Option<Instant>,
}

impl Pacer {
    fn new(
        window_started: Instant,
        prior_active_elapsed: Duration,
        startup_curve: RampCurve,
        arrival: ArrivalMode,
        worker_index: u32,
        worker_count: u32,
    ) -> Self {
        Self {
            window_started,
            prior_active_elapsed,
            startup_curve,
            transition: None,
            startup_superseded: false,
            arrival,
            worker_index,
            worker_count: worker_count.max(1),
            next: None,
        }
    }

    fn set_transition(&mut self, tr: TrafficTransition) {
        let curve = tr.as_curve();
        if !curve.is_empty() {
            self.transition = Some((tr.started, curve));
            self.startup_superseded = true;
        }
    }

    fn reset(&mut self) {
        self.next = None;
    }

    /// React to a live traffic update (`PATCH /traffic`, dynamic shaper, or unpause).
    fn on_traffic_update(&mut self, now: Instant, traffic: &LiveTraffic) {
        if let Some(tr) = traffic.transition() {
            self.set_transition(tr);
            // Re-anchor schedule from `now` so the smooth transition takes effect immediately.
            self.next = None;
            return;
        }
        self.transition = None;
        if !traffic.is_paused() {
            // An explicit live target change supersedes any remaining startup curve.
            self.startup_superseded = true;
        }
        if let Some(next) = self.next
            && next > now
        {
            // Do not keep sleeping on an old slow slot after a speedup patch.
            self.next = None;
        }
    }

    fn active_curve_and_offset(&self, at: Instant) -> (Option<&RampCurve>, f64) {
        if let Some((tr_start, ref curve)) = self.transition {
            let t = at.saturating_duration_since(tr_start).as_secs_f64();
            if t < curve.total_secs() {
                return (Some(curve), t);
            }
        }
        if !self.startup_superseded && !self.startup_curve.is_empty() {
            let t = (self.prior_active_elapsed + at.saturating_duration_since(self.window_started))
                .as_secs_f64();
            if t < self.startup_curve.total_secs() {
                return (Some(&self.startup_curve), t);
            }
        }
        (
            None,
            at.saturating_duration_since(self.window_started)
                .as_secs_f64(),
        )
    }

    fn instantaneous_qps(&self, at: Instant, steady_qps: u64) -> f64 {
        let steady = rate_of(steady_qps);
        let (curve_opt, t) = self.active_curve_and_offset(at);
        match curve_opt {
            Some(curve) => curve.rate_at(t, steady),
            None => steady,
        }
    }

    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_precision_loss,
        clippy::cast_sign_loss
    )]
    fn instantaneous_qps_share(&self, at: Instant, steady_qps: u64) -> u64 {
        let worker_rate = self.instantaneous_qps(at, steady_qps);
        if self.worker_count <= 1 {
            return worker_rate.round().max(0.0) as u64;
        }
        let est_total = (worker_rate * f64::from(self.worker_count))
            .round()
            .max(0.0) as u64;
        apply_worker_split(est_total, self.worker_index, self.worker_count)
    }

    fn instantaneous_concurrency(&self, at: Instant, steady_concurrency: u64) -> u64 {
        let (curve_opt, t) = self.active_curve_and_offset(at);
        match curve_opt {
            Some(curve) => curve.concurrency_at(t, steady_concurrency),
            None => steady_concurrency.max(1),
        }
    }

    /// Intended send time of the next request, initializing with multi-worker phase
    /// staggering and avoiding a `t = 0` burst when ramping from 0 or under Poisson.
    fn due(&mut self, now: Instant, qps: u64) -> Instant {
        if let Some(at) = self.next {
            return at;
        }
        let steady = rate_of(qps);
        let (curve_opt, t0) = self.active_curve_and_offset(now);
        let budget = match self.arrival {
            ArrivalMode::Poisson => sample_exp(),
            ArrivalMode::Uniform => {
                let p = f64::from(self.worker_count);
                let idx = f64::from(self.worker_index);
                let zero_start = curve_opt.is_some_and(|c| c.rate_at(t0, steady) <= 1e-9);
                if zero_start {
                    (idx + 0.5) / p
                } else if self.worker_count > 1 {
                    idx / p
                } else {
                    0.0
                }
            }
        };
        let first = if budget <= 0.0 {
            now
        } else {
            self.advance_from(now, qps, budget)
        };
        self.next = Some(first);
        first
    }

    /// Move the schedule one send forward.
    fn advance(&mut self, qps: u64) {
        if let Some(at) = self.next {
            let budget = match self.arrival {
                ArrivalMode::Uniform => 1.0,
                ArrivalMode::Poisson => sample_exp(),
            };
            self.next = Some(self.advance_from(at, qps, budget));
        }
    }

    /// Drop every scheduled send older than `now - MAX_SCHEDULE_LAG` using the
    /// deterministic rate integral (so Poisson ramps never distort `missed_sends`).
    fn skip_stale(&mut self, now: Instant, qps: u64) -> u64 {
        let Some(next) = self.next else {
            return 0;
        };
        let Some(horizon) = now.checked_sub(MAX_SCHEDULE_LAG) else {
            return 0;
        };
        if next >= horizon {
            return 0;
        }
        let steady = rate_of(qps);
        let expected_missed = self.integral_between_instants(next, horizon, steady);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let missed = expected_missed.ceil().max(1.0) as u64;
        self.next = Some(horizon);
        missed
    }

    fn integral_between_instants(&self, a: Instant, b: Instant, steady: f64) -> f64 {
        if b <= a {
            return 0.0;
        }
        if let Some((tr_start, ref curve)) = self.transition {
            let t0 = a.saturating_duration_since(tr_start).as_secs_f64();
            let t1 = b.saturating_duration_since(tr_start).as_secs_f64();
            return curve.integral_between(t0, t1, steady);
        }
        if !self.startup_superseded && !self.startup_curve.is_empty() {
            let t0 = (self.prior_active_elapsed + a.saturating_duration_since(self.window_started))
                .as_secs_f64();
            let t1 = (self.prior_active_elapsed + b.saturating_duration_since(self.window_started))
                .as_secs_f64();
            return self.startup_curve.integral_between(t0, t1, steady);
        }
        b.saturating_duration_since(a).as_secs_f64() * steady
    }

    fn advance_from(&self, at: Instant, qps: u64, budget: f64) -> Instant {
        let steady = rate_of(qps);
        if let Some((tr_start, ref curve)) = self.transition {
            let t0 = at.saturating_duration_since(tr_start).as_secs_f64();
            if t0 < curve.total_secs() {
                let t1 = curve.advance_by_budget(t0, budget, steady);
                return add_secs(tr_start, t1);
            }
        }
        if !self.startup_superseded && !self.startup_curve.is_empty() {
            let prior_s = self.prior_active_elapsed.as_secs_f64();
            let t0 = prior_s
                + at.saturating_duration_since(self.window_started)
                    .as_secs_f64();
            if t0 < self.startup_curve.total_secs() {
                let t1 = self.startup_curve.advance_by_budget(t0, budget, steady);
                return add_secs(self.window_started, (t1 - prior_s).max(0.0));
            }
        }
        add_secs(at, budget / steady)
    }
}

fn sample_exp() -> f64 {
    let u: f64 = rand::rng().random::<f64>().clamp(1e-9, 1.0 - 1e-9);
    (-(1.0 - u).ln()).min(POISSON_EXP_CAP)
}

/// Offset (seconds since window start) of the send following one at `t0` for a
/// `0 -> rate` linear ramp over `ramp` seconds.
#[cfg(test)]
fn next_send_offset(t0: f64, ramp: f64, rate: f64) -> f64 {
    if ramp <= 0.0 || t0 >= ramp {
        return t0 + 1.0 / rate;
    }
    let curve = RampCurve::linear(Duration::from_secs_f64(ramp), 0.0, rate, 1, 1);
    curve.advance_by_budget(t0, 1.0, rate)
}

fn rate_of(qps: u64) -> f64 {
    f64::from(u32::try_from(qps.clamp(1, u64::from(u32::MAX))).unwrap_or(u32::MAX))
}

fn add_secs(at: Instant, secs: f64) -> Instant {
    let secs = if secs.is_finite() { secs.max(0.0) } else { 0.0 };
    Duration::try_from_secs_f64(secs)
        .ok()
        .and_then(|d| at.checked_add(d))
        .unwrap_or(at + Duration::from_hours(24))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constant_rate_spacing() {
        let t = next_send_offset(1.0, 0.0, 1000.0);
        assert!((t - 1.001).abs() < 1e-12);
    }

    #[test]
    fn ramp_start_is_not_a_huge_gap() {
        // qps=100, ramp=60s: the old code waited ~120s after the 2nd send.
        let mut t = 0.0;
        let mut sends = 0;
        while t < 60.0 {
            t = next_send_offset(t, 60.0, 100.0);
            sends += 1;
        }
        // Expected integral over the ramp: 100 * 60 / 2 = 3000 sends.
        assert!((2995..=3005).contains(&sends), "sends during ramp: {sends}");
        // The first gap is sqrt(2 * 60 / 100) ≈ 1.095 s.
        let first = next_send_offset(0.0, 60.0, 100.0);
        assert!((first - 1.095_445).abs() < 1e-3, "first gap {first}");
    }

    #[test]
    fn ramp_crossing_is_continuous() {
        let t = next_send_offset(9.999, 10.0, 10.0);
        assert!(t > 9.999 && t < 10.2, "{t}");
        let after = next_send_offset(10.0, 10.0, 10.0);
        assert!((after - 10.1).abs() < 1e-9);
    }

    #[test]
    fn poisson_ramp_solves_integral_domain_not_time_scaling() {
        // ∫_0^t (100/60) * s ds = E => t = sqrt(2 * 60 * E / 100).
        let curve = RampCurve::linear(Duration::from_secs(60), 0.0, 100.0, 1, 1);
        for &e in &[0.25_f64, 1.0, 2.5, 5.0] {
            let t = curve.advance_by_budget(0.0, e, 100.0);
            let expected = (2.0 * 60.0 * e / 100.0).sqrt();
            assert!((t - expected).abs() < 1e-9, "e={e} got={t} exp={expected}");
            let area = curve.integral_between(0.0, t, 100.0);
            assert!((area - e).abs() < 1e-9, "integral={area} exp={e}");
        }
    }

    #[test]
    fn multi_stage_ramp_and_nonzero_start_and_ramp_down_are_exact() {
        // Non-zero start: 150 -> 450 over 10s (avg 300 => 3000 reqs),
        // then hold 450 for 5s (2250 reqs), then ramp down 450 -> 150 over 10s (3000 reqs).
        let curve = RampCurve::from_segments(vec![
            RampSegment {
                duration_secs: 10.0,
                start_qps: 150.0,
                end_qps: 450.0,
                start_concurrency: 50,
                end_concurrency: 150,
            },
            RampSegment {
                duration_secs: 5.0,
                start_qps: 450.0,
                end_qps: 450.0,
                start_concurrency: 150,
                end_concurrency: 150,
            },
            RampSegment {
                duration_secs: 10.0,
                start_qps: 450.0,
                end_qps: 150.0,
                start_concurrency: 150,
                end_concurrency: 50,
            },
        ]);
        assert!((curve.integral_between(0.0, 25.0, 150.0) - 8250.0).abs() < 1e-6);
        assert_eq!(curve.concurrency_at(0.0, 200), 50);
        assert_eq!(curve.concurrency_at(5.0, 200), 100);
        assert_eq!(curve.concurrency_at(12.0, 200), 150);
        assert_eq!(curve.concurrency_at(20.0, 200), 100);
        assert_eq!(curve.concurrency_at(25.0, 200), 200);

        let mut t = 0.0;
        let mut sends = 0_u64;
        while t < 25.0 {
            t = curve.advance_by_budget(t, 1.0, 150.0);
            if t <= 25.0 + 1e-9 {
                sends += 1;
            }
        }
        assert!((8248..=8252).contains(&sends), "sends={sends}");
    }

    #[test]
    fn multi_worker_ramp_staggers_first_send_without_burst() {
        let start = Instant::now();
        let mut first_offsets = Vec::new();
        for idx in 0..4_u32 {
            let curve = RampCurve::linear(Duration::from_secs(60), 0.0, 25.0, 1, 10);
            let mut pacer = Pacer::new(start, Duration::ZERO, curve, ArrivalMode::Uniform, idx, 4);
            let due = pacer.due(start, 25);
            first_offsets.push(due.saturating_duration_since(start).as_secs_f64());
        }
        // Each worker starts strictly after t=0 and strictly after the previous worker.
        assert!(first_offsets[0] > 0.5, "{first_offsets:?}");
        for pair in first_offsets.windows(2) {
            assert!(pair[1] > pair[0] + 0.1, "{first_offsets:?}");
        }
    }

    #[test]
    fn skip_stale_counts_missed_sends() {
        let start = Instant::now();
        let mut pacer = Pacer::new(
            start,
            Duration::ZERO,
            RampCurve::empty(),
            ArrivalMode::Uniform,
            0,
            1,
        );
        pacer.due(start, 100);
        // 3 s later at 100 qps: everything older than now-1s (≈200 sends) is dropped.
        let missed = pacer.skip_stale(start + Duration::from_secs(3), 100);
        assert!((199..=201).contains(&missed), "missed {missed}");
        let next = pacer.due(start, 100);
        let lag = (start + Duration::from_secs(3)).saturating_duration_since(next);
        assert!(lag <= MAX_SCHEDULE_LAG);
    }

    #[test]
    fn schedule_is_absolute() {
        let start = Instant::now();
        let mut pacer = Pacer::new(
            start,
            Duration::ZERO,
            RampCurve::empty(),
            ArrivalMode::Uniform,
            0,
            1,
        );
        pacer.due(start, 5000);
        for _ in 0..5000 {
            pacer.advance(5000);
        }
        let next = pacer.due(start, 5000);
        let offset = next.saturating_duration_since(start).as_secs_f64();
        assert!((offset - 1.0).abs() < 1e-6, "offset {offset}");
    }
}
