//! SQLite persistence and validation for reusable Load Profiles (decoupled from
//! specific requests/collections so any profile can stress-test any endpoint).

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::callbacks::CallbackRunSpec;
use super::error::StoreError;
use super::workspace::{new_id, non_empty_owned, now_ms};
use crate::run_assert::AssertSpec;

pub const MODEL_OPEN_LOOP: &str = "open_loop";
pub const MODEL_CLOSED_LOOP: &str = "closed_loop";
pub const MODE_TOTAL: &str = "total";
pub const MODE_PER_PROCESS: &str = "per_process";

pub const SELECTION_WEIGHTED_DETERMINISTIC: &str = "weighted_deterministic";
pub const SELECTION_WEIGHTED_RANDOM: &str = "weighted_random";
pub const SELECTION_UNIFORM_RANDOM: &str = "uniform_random";
pub const SELECTION_ROUND_ROBIN: &str = "round_robin";

pub const TRAFFIC_MODE_FIXED: &str = "fixed";
pub const TRAFFIC_MODE_RANDOM_STEP: &str = "random_step";
pub const TRAFFIC_MODE_RANDOM_WALK: &str = "random_walk";

pub const ARRIVAL_UNIFORM: &str = "uniform";
pub const ARRIVAL_POISSON: &str = "poisson";

pub const GUARD_ACTION_PAUSE: &str = "pause";
pub const GUARD_ACTION_STOP: &str = "stop";

fn default_traffic_mode() -> String {
    TRAFFIC_MODE_FIXED.to_string()
}
const fn default_adjust_interval_secs() -> i64 {
    15
}
const fn default_max_step_pct() -> i64 {
    25
}
fn default_arrival() -> String {
    ARRIVAL_UNIFORM.to_string()
}
const fn default_guard_window_secs() -> i64 {
    30
}
const fn default_guard_min_samples() -> i64 {
    20
}
const fn default_guard_status_threshold() -> i64 {
    10
}
fn default_guard_action() -> String {
    GUARD_ACTION_PAUSE.to_string()
}

/// Dynamic traffic-shaping specification (random QPS/concurrency ranges,
/// Poisson arrivals, and closed-loop random think time).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TrafficShapeSpec {
    /// `"fixed"`, `"random_step"`, or `"random_walk"`.
    #[serde(default = "default_traffic_mode")]
    pub mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qps_min: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qps_max: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub concurrency_min: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub concurrency_max: Option<i64>,
    #[serde(default = "default_adjust_interval_secs")]
    pub adjust_interval_secs: i64,
    #[serde(default = "default_max_step_pct")]
    pub max_step_pct: i64,
    #[serde(default)]
    pub spike_prob: f64,
    /// `"uniform"` (fixed spacing) or `"poisson"` (exponential inter-arrival).
    #[serde(default = "default_arrival")]
    pub arrival: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub think_time_min_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub think_time_max_ms: Option<i64>,
}

impl Default for TrafficShapeSpec {
    fn default() -> Self {
        Self {
            mode: default_traffic_mode(),
            qps_min: None,
            qps_max: None,
            concurrency_min: None,
            concurrency_max: None,
            adjust_interval_secs: default_adjust_interval_secs(),
            max_step_pct: default_max_step_pct(),
            spike_prob: 0.0,
            arrival: default_arrival(),
            think_time_min_ms: None,
            think_time_max_ms: None,
        }
    }
}

impl TrafficShapeSpec {
    /// Whether this spec dynamically varies QPS/concurrency over time.
    #[must_use]
    pub fn is_dynamic(&self) -> bool {
        matches!(
            self.mode.trim(),
            TRAFFIC_MODE_RANDOM_STEP | TRAFFIC_MODE_RANDOM_WALK
        )
    }

    /// Whether this spec carries any non-default shaping behavior.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        !self.is_dynamic()
            && self.arrival.trim() == ARRIVAL_UNIFORM
            && self.think_time_min_ms.is_none()
            && self.think_time_max_ms.is_none()
    }

    /// Validate traffic-shaping bounds against the run model.
    ///
    /// # Errors
    ///
    /// Returns validation error when bounds or modes are invalid.
    pub fn validate(&self, model: &str) -> Result<(), StoreError> {
        let mode = self.mode.trim();
        if !matches!(
            mode,
            TRAFFIC_MODE_FIXED | TRAFFIC_MODE_RANDOM_STEP | TRAFFIC_MODE_RANDOM_WALK
        ) {
            return Err(StoreError::invalid(format!(
                "traffic_shape.mode must be 'fixed', 'random_step', or 'random_walk', got {mode:?}"
            )));
        }
        let arrival = self.arrival.trim();
        if !matches!(arrival, ARRIVAL_UNIFORM | ARRIVAL_POISSON) {
            return Err(StoreError::invalid(format!(
                "traffic_shape.arrival must be 'uniform' or 'poisson', got {arrival:?}"
            )));
        }
        if !(1..=3_600).contains(&self.adjust_interval_secs) {
            return Err(StoreError::invalid(
                "traffic_shape.adjust_interval_secs must be between 1 and 3600",
            ));
        }
        if !(1..=100).contains(&self.max_step_pct) {
            return Err(StoreError::invalid(
                "traffic_shape.max_step_pct must be between 1 and 100",
            ));
        }
        if !self.spike_prob.is_finite() || !(0.0..=1.0).contains(&self.spike_prob) {
            return Err(StoreError::invalid(
                "traffic_shape.spike_prob must be between 0.0 and 1.0",
            ));
        }
        match (self.qps_min, self.qps_max) {
            (Some(lo), Some(hi)) => {
                if lo < 1 || hi < lo {
                    return Err(StoreError::invalid(
                        "traffic_shape.qps_min/qps_max must satisfy 1 <= qps_min <= qps_max",
                    ));
                }
            }
            (Some(_), None) | (None, Some(_)) => {
                return Err(StoreError::invalid(
                    "traffic_shape.qps_min and qps_max must both be set together",
                ));
            }
            (None, None) => {}
        }
        match (self.concurrency_min, self.concurrency_max) {
            (Some(lo), Some(hi)) => {
                if lo < 1 || hi < lo || hi > 65_536 {
                    return Err(StoreError::invalid(
                        "traffic_shape.concurrency_min/concurrency_max must satisfy 1 <= min <= max <= 65536",
                    ));
                }
            }
            (Some(_), None) | (None, Some(_)) => {
                return Err(StoreError::invalid(
                    "traffic_shape.concurrency_min and concurrency_max must both be set together",
                ));
            }
            (None, None) => {}
        }
        if self.is_dynamic() {
            let has_qps = self.qps_min.is_some() && self.qps_max.is_some();
            let has_conc = self.concurrency_min.is_some() && self.concurrency_max.is_some();
            if !has_qps && !has_conc {
                return Err(StoreError::invalid(
                    "dynamic traffic_shape requires qps_min/qps_max and/or concurrency_min/concurrency_max",
                ));
            }
            if model == MODEL_CLOSED_LOOP && has_qps && !has_conc {
                return Err(StoreError::invalid(
                    "closed_loop dynamic traffic_shape requires concurrency_min/concurrency_max",
                ));
            }
        }
        match (self.think_time_min_ms, self.think_time_max_ms) {
            (Some(lo), Some(hi)) => {
                if lo < 0 || hi < lo || hi > 60_000 {
                    return Err(StoreError::invalid(
                        "traffic_shape.think_time_min_ms/max_ms must satisfy 0 <= min <= max <= 60000",
                    ));
                }
            }
            (Some(lo), None) => {
                if !(0..=60_000).contains(&lo) {
                    return Err(StoreError::invalid(
                        "traffic_shape.think_time_min_ms must be between 0 and 60000",
                    ));
                }
            }
            (None, Some(hi)) => {
                if !(0..=60_000).contains(&hi) {
                    return Err(StoreError::invalid(
                        "traffic_shape.think_time_max_ms must be between 0 and 60000",
                    ));
                }
            }
            (None, None) => {}
        }
        Ok(())
    }
}

/// Optional circuit-breaker / stop-loss guard for unattended long-running tasks.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SafetyGuardSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_error_rate: Option<f64>,
    #[serde(default = "default_guard_window_secs")]
    pub window_secs: i64,
    #[serde(default = "default_guard_min_samples")]
    pub min_samples: i64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stop_on_statuses: Vec<u16>,
    #[serde(default = "default_guard_status_threshold")]
    pub status_threshold: i64,
    /// `"pause"` (drop QPS to 0) or `"stop"` (terminate run cleanly).
    #[serde(default = "default_guard_action")]
    pub action: String,
}

impl Default for SafetyGuardSpec {
    fn default() -> Self {
        Self {
            max_error_rate: None,
            window_secs: default_guard_window_secs(),
            min_samples: default_guard_min_samples(),
            stop_on_statuses: Vec::new(),
            status_threshold: default_guard_status_threshold(),
            action: default_guard_action(),
        }
    }
}

impl SafetyGuardSpec {
    /// Whether no guard triggers are configured.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.max_error_rate.is_none() && self.stop_on_statuses.is_empty()
    }

    /// Validate safety guard thresholds.
    ///
    /// # Errors
    ///
    /// Returns validation error when thresholds or actions are invalid.
    pub fn validate(&self) -> Result<(), StoreError> {
        if let Some(rate) = self.max_error_rate
            && (!rate.is_finite() || rate <= 0.0 || rate > 1.0)
        {
            return Err(StoreError::invalid(
                "guard.max_error_rate must be in (0.0, 1.0]",
            ));
        }
        if !(5..=3_600).contains(&self.window_secs) {
            return Err(StoreError::invalid(
                "guard.window_secs must be between 5 and 3600",
            ));
        }
        if !(1..=100_000).contains(&self.min_samples) {
            return Err(StoreError::invalid(
                "guard.min_samples must be between 1 and 100000",
            ));
        }
        for &code in &self.stop_on_statuses {
            if !(100..=599).contains(&code) {
                return Err(StoreError::invalid(format!(
                    "guard.stop_on_statuses contains invalid HTTP status {code}"
                )));
            }
        }
        if !(1..=100_000).contains(&self.status_threshold) {
            return Err(StoreError::invalid(
                "guard.status_threshold must be between 1 and 100000",
            ));
        }
        let action = self.action.trim();
        if !matches!(action, GUARD_ACTION_PAUSE | GUARD_ACTION_STOP) {
            return Err(StoreError::invalid(format!(
                "guard.action must be 'pause' or 'stop', got {action:?}"
            )));
        }
        Ok(())
    }
}

fn validate_selection_mode(field: &str, value: Option<&str>) -> Result<(), StoreError> {
    let Some(raw) = value.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    if matches!(
        raw,
        SELECTION_WEIGHTED_DETERMINISTIC
            | SELECTION_WEIGHTED_RANDOM
            | SELECTION_UNIFORM_RANDOM
            | SELECTION_ROUND_ROBIN
    ) {
        Ok(())
    } else {
        Err(StoreError::invalid(format!(
            "{field} must be 'weighted_deterministic', 'weighted_random', 'uniform_random', or 'round_robin', got {raw:?}"
        )))
    }
}

/// One step in a multi-stage startup ramp plan (e.g. cold-start warm-up
/// stepping QPS and concurrency together before steady-state or dynamic shaping).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RampStageSpec {
    /// Target QPS for this stage (required in `open_loop`, optional in `closed_loop`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qps: Option<i64>,
    /// Optional concurrency cap for this stage (defaults to base `concurrency`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub concurrency: Option<i64>,
    /// Total duration of this stage in seconds (`1..=86400`), including any leading `ramp_secs`.
    pub duration_secs: i64,
    /// Optional linear transition duration (seconds) from previous stage into this stage (`0..=duration_secs`).
    #[serde(default)]
    pub ramp_secs: i64,
}

impl RampStageSpec {
    /// Validate a single ramp stage against the run model.
    ///
    /// # Errors
    ///
    /// Returns a validation error when stage fields are out of range.
    pub fn validate(&self, model: &str, index: usize) -> Result<(), StoreError> {
        if !(1..=86_400).contains(&self.duration_secs) {
            return Err(StoreError::invalid(format!(
                "ramp_stages[{index}].duration_secs must be between 1 and 86400"
            )));
        }
        if self.ramp_secs < 0 || self.ramp_secs > self.duration_secs {
            return Err(StoreError::invalid(format!(
                "ramp_stages[{index}].ramp_secs must be between 0 and duration_secs ({})",
                self.duration_secs
            )));
        }
        if model == MODEL_OPEN_LOOP {
            let Some(qps) = self.qps else {
                return Err(StoreError::invalid(format!(
                    "ramp_stages[{index}].qps is required when model is 'open_loop'"
                )));
            };
            if qps <= 0 {
                return Err(StoreError::invalid(format!(
                    "ramp_stages[{index}].qps must be > 0"
                )));
            }
            if let Some(conc) = self.concurrency
                && !(1..=65_536).contains(&conc)
            {
                return Err(StoreError::invalid(format!(
                    "ramp_stages[{index}].concurrency must be between 1 and 65536"
                )));
            }
        } else {
            let Some(conc) = self.concurrency else {
                return Err(StoreError::invalid(format!(
                    "ramp_stages[{index}].concurrency is required when model is 'closed_loop'"
                )));
            };
            if !(1..=65_536).contains(&conc) {
                return Err(StoreError::invalid(format!(
                    "ramp_stages[{index}].concurrency must be between 1 and 65536"
                )));
            }
            if let Some(qps) = self.qps
                && qps <= 0
            {
                return Err(StoreError::invalid(format!(
                    "ramp_stages[{index}].qps must be > 0 when set"
                )));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct ProfileSimulationExt {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    request_selection: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tenant_selection: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    detail_sample_rate: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    traffic_shape: Option<TrafficShapeSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    guard: Option<SafetyGuardSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ramp_from_qps: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ramp_from_concurrency: Option<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    ramp_stages: Vec<RampStageSpec>,
}

impl ProfileSimulationExt {
    fn from_config(cfg: &LoadConfig) -> Option<String> {
        let ext = Self {
            request_selection: cfg.request_selection.clone(),
            tenant_selection: cfg.tenant_selection.clone(),
            detail_sample_rate: cfg.detail_sample_rate,
            traffic_shape: cfg.traffic_shape.clone().filter(|t| !t.is_empty()),
            guard: cfg.guard.clone().filter(|g| !g.is_empty()),
            ramp_from_qps: cfg.ramp_from_qps,
            ramp_from_concurrency: cfg.ramp_from_concurrency,
            ramp_stages: cfg.ramp_stages.clone(),
        };
        if ext.request_selection.is_none()
            && ext.tenant_selection.is_none()
            && ext.detail_sample_rate.is_none()
            && ext.traffic_shape.is_none()
            && ext.guard.is_none()
            && ext.ramp_from_qps.is_none()
            && ext.ramp_from_concurrency.is_none()
            && ext.ramp_stages.is_empty()
        {
            return None;
        }
        serde_json::to_string(&ext).ok()
    }
}

const fn default_concurrency() -> i64 {
    10
}
const fn default_timeout_secs() -> i64 {
    30
}
const fn default_connect_timeout_secs() -> i64 {
    5
}
const fn default_refresh_skew_secs() -> i64 {
    60
}
const fn default_true() -> bool {
    true
}
const fn default_processes() -> i64 {
    1
}
fn default_model() -> String {
    MODEL_OPEN_LOOP.to_string()
}
fn default_split_mode() -> String {
    MODE_TOTAL.to_string()
}

/// Core load-shaping parameters shared between saved [`LoadProfile`] rows,
/// ad-hoc run requests, and frozen [`crate::engine::RunSnapshot`]s.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoadConfig {
    #[serde(default = "default_model")]
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qps: Option<i64>,
    #[serde(default = "default_concurrency")]
    pub concurrency: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requests: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_secs: Option<i64>,
    #[serde(default)]
    pub warmup_secs: i64,
    #[serde(default)]
    pub ramp_secs: i64,
    /// Optional starting QPS for linear ramp (`0..=qps`, requires `ramp_secs > 0`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ramp_from_qps: Option<i64>,
    /// Optional starting concurrency for linear ramp (`1..=concurrency`, requires `ramp_secs > 0`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ramp_from_concurrency: Option<i64>,
    /// Optional multi-stage startup ramp plan (mutually exclusive with `ramp_secs > 0`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ramp_stages: Vec<RampStageSpec>,
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: i64,
    #[serde(default = "default_connect_timeout_secs")]
    pub connect_timeout_secs: i64,
    #[serde(default = "default_refresh_skew_secs")]
    pub token_refresh_skew_secs: i64,
    #[serde(default = "default_true")]
    pub include_request_id: bool,
    /// W3C `traceparent` sampled flag sent with every load request (`01` when
    /// true, `00` by default so a load run does not flood the tracing backend;
    /// log correlation by trace-id works either way).
    #[serde(default)]
    pub trace_sampled: bool,
    #[serde(default = "default_processes")]
    pub processes: i64,
    #[serde(default = "default_split_mode")]
    pub qps_mode: String,
    #[serde(default = "default_split_mode")]
    pub requests_mode: String,
    #[serde(default)]
    pub loop_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rounds: Option<i64>,
    #[serde(default)]
    pub loop_interval_secs: i64,
    #[serde(default)]
    pub expected_reasons: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail_retain_days: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail_retain_rows: Option<i64>,
    /// Optional detail sample rate in `(0.0, 1.0]`. Failures are always stored;
    /// successes are sampled to prevent SQLite growth during 24/7 loop runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail_sample_rate: Option<f64>,
    /// Request selection mode: `weighted_deterministic` (default), `weighted_random`,
    /// `uniform_random`, or `round_robin`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_selection: Option<String>,
    /// Tenant pool selection mode (same options as `request_selection`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant_selection: Option<String>,
    /// Optional dynamic traffic-shaping specification (random QPS/concurrency, Poisson arrivals).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub traffic_shape: Option<TrafficShapeSpec>,
    /// Optional unattended safety guard (pause/stop on high error rate or specific HTTP statuses).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guard: Option<SafetyGuardSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub callbacks: Option<CallbackRunSpec>,
}

impl Default for LoadConfig {
    fn default() -> Self {
        Self {
            model: default_model(),
            qps: Some(20),
            concurrency: default_concurrency(),
            requests: None,
            duration_secs: Some(10),
            warmup_secs: 0,
            ramp_secs: 0,
            ramp_from_qps: None,
            ramp_from_concurrency: None,
            ramp_stages: Vec::new(),
            timeout_secs: default_timeout_secs(),
            connect_timeout_secs: default_connect_timeout_secs(),
            token_refresh_skew_secs: default_refresh_skew_secs(),
            include_request_id: true,
            trace_sampled: false,
            processes: 1,
            qps_mode: default_split_mode(),
            requests_mode: default_split_mode(),
            loop_enabled: false,
            rounds: None,
            loop_interval_secs: 0,
            expected_reasons: Vec::new(),
            detail_retain_days: None,
            detail_retain_rows: None,
            detail_sample_rate: None,
            request_selection: None,
            tenant_selection: None,
            traffic_shape: None,
            guard: None,
            callbacks: None,
        }
    }
}

impl LoadConfig {
    /// Validate invariants and global server capacity caps (`max_qps`, `max_concurrency`).
    ///
    /// # Errors
    ///
    /// Returns validation error on out-of-range values or invalid combinations.
    pub fn validate(
        &self,
        max_qps: Option<u64>,
        max_concurrency: Option<u64>,
    ) -> Result<(), StoreError> {
        self.validate_for_mode(self.loop_enabled, max_qps, max_concurrency)
    }

    /// Validate invariants for a specific resolved run mode (`once` vs `loop`) and capacity caps.
    ///
    /// # Errors
    ///
    /// Returns validation error on out-of-range values or invalid combinations.
    #[allow(clippy::too_many_lines)]
    pub fn validate_for_mode(
        &self,
        is_loop: bool,
        max_qps: Option<u64>,
        max_concurrency: Option<u64>,
    ) -> Result<(), StoreError> {
        match self.model.trim() {
            MODEL_OPEN_LOOP => {
                let qps = self.qps.ok_or_else(|| {
                    StoreError::invalid("qps is required when model is 'open_loop'")
                })?;
                if qps <= 0 {
                    return Err(StoreError::invalid("qps must be > 0"));
                }
            }
            MODEL_CLOSED_LOOP => {
                if let Some(qps) = self.qps
                    && qps <= 0
                {
                    return Err(StoreError::invalid("qps must be > 0 when set"));
                }
            }
            other => {
                return Err(StoreError::invalid(format!(
                    "model must be 'open_loop' or 'closed_loop', got {other:?}"
                )));
            }
        }
        if !(1..=65_536).contains(&self.concurrency) {
            return Err(StoreError::invalid(
                "concurrency must be between 1 and 65536",
            ));
        }
        match (self.requests, self.duration_secs) {
            (Some(r), None) => {
                if r < 1 {
                    return Err(StoreError::invalid("requests must be >= 1"));
                }
            }
            (None, Some(d)) => {
                if !(1..=604_800).contains(&d) {
                    return Err(StoreError::invalid(
                        "duration_secs must be between 1 and 604800 (7 days)",
                    ));
                }
            }
            (None, None) => {
                return Err(StoreError::invalid(
                    "either requests or duration_secs must be set",
                ));
            }
            (Some(_), Some(_)) => {
                return Err(StoreError::invalid(
                    "requests and duration_secs are mutually exclusive (set one, not both)",
                ));
            }
        }
        if !(0..=3_600).contains(&self.warmup_secs) {
            return Err(StoreError::invalid(
                "warmup_secs must be between 0 and 3600",
            ));
        }
        if !(0..=86_400).contains(&self.ramp_secs) {
            return Err(StoreError::invalid("ramp_secs must be between 0 and 86400"));
        }
        self.validate_ramp(is_loop)?;
        if !(1..=3_600).contains(&self.timeout_secs) {
            return Err(StoreError::invalid(
                "timeout_secs must be between 1 and 3600",
            ));
        }
        if !(1..=300).contains(&self.connect_timeout_secs) {
            return Err(StoreError::invalid(
                "connect_timeout_secs must be between 1 and 300",
            ));
        }
        if !(0..=86_400).contains(&self.token_refresh_skew_secs) {
            return Err(StoreError::invalid(
                "token_refresh_skew_secs must be between 0 and 86400",
            ));
        }
        if !(1..=64).contains(&self.processes) {
            return Err(StoreError::invalid("processes must be between 1 and 64"));
        }
        if !matches!(self.qps_mode.trim(), MODE_TOTAL | MODE_PER_PROCESS) {
            return Err(StoreError::invalid(
                "qps_mode must be 'total' or 'per_process'",
            ));
        }
        if !matches!(self.requests_mode.trim(), MODE_TOTAL | MODE_PER_PROCESS) {
            return Err(StoreError::invalid(
                "requests_mode must be 'total' or 'per_process'",
            ));
        }
        if let Some(rounds) = self.rounds
            && !(1..=1_000_000).contains(&rounds)
        {
            return Err(StoreError::invalid(
                "rounds must be between 1 and 1000000 when set",
            ));
        }
        if !(0..=86_400).contains(&self.loop_interval_secs) {
            return Err(StoreError::invalid(
                "loop_interval_secs must be between 0 and 86400",
            ));
        }
        if let Some(cb) = self.callbacks.as_ref() {
            cb.validate()?;
        }
        validate_selection_mode("request_selection", self.request_selection.as_deref())?;
        validate_selection_mode("tenant_selection", self.tenant_selection.as_deref())?;
        if let Some(rate) = self.detail_sample_rate
            && (!rate.is_finite() || rate <= 0.0 || rate > 1.0)
        {
            return Err(StoreError::invalid(
                "detail_sample_rate must be in (0.0, 1.0]",
            ));
        }
        if let Some(shape) = self.traffic_shape.as_ref() {
            shape.validate(self.model.trim())?;
        }
        if let Some(guard) = self.guard.as_ref() {
            guard.validate()?;
        }
        self.validate_retention_and_caps(max_qps, max_concurrency)
    }

    fn validate_retention_and_caps(
        &self,
        max_qps: Option<u64>,
        max_concurrency: Option<u64>,
    ) -> Result<(), StoreError> {
        if let Some(days) = self.detail_retain_days
            && days < 1
        {
            return Err(StoreError::invalid("detail_retain_days must be >= 1"));
        }
        if let Some(rows) = self.detail_retain_rows
            && rows < 1
        {
            return Err(StoreError::invalid("detail_retain_rows must be >= 1"));
        }
        let eff_qps = self.effective_total_qps();
        if let (Some(cap), Some(total_qps)) = (max_qps, eff_qps)
            && u64::try_from(total_qps).unwrap_or(u64::MAX) > cap
        {
            return Err(StoreError::invalid(format!(
                "effective qps ({total_qps}) exceeds server max_qps ({cap})"
            )));
        }
        let eff_conc = self.effective_total_concurrency();
        if let Some(cap) = max_concurrency
            && u64::try_from(eff_conc).unwrap_or(u64::MAX) > cap
        {
            return Err(StoreError::invalid(format!(
                "effective concurrency ({eff_conc}) exceeds server max_concurrency ({cap})"
            )));
        }
        Ok(())
    }

    fn validate_ramp(&self, is_loop: bool) -> Result<(), StoreError> {
        let model = self.model.trim();
        if self.ramp_stages.is_empty() {
            if let Some(from_qps) = self.ramp_from_qps {
                if self.ramp_secs <= 0 {
                    return Err(StoreError::invalid("ramp_from_qps requires ramp_secs > 0"));
                }
                if model != MODEL_OPEN_LOOP {
                    return Err(StoreError::invalid(
                        "ramp_from_qps is only supported when model is 'open_loop'",
                    ));
                }
                if from_qps < 0 || self.qps.is_some_and(|q| from_qps > q) {
                    return Err(StoreError::invalid(
                        "ramp_from_qps must satisfy 0 <= ramp_from_qps <= qps",
                    ));
                }
            }
            if let Some(from_conc) = self.ramp_from_concurrency {
                if self.ramp_secs <= 0 {
                    return Err(StoreError::invalid(
                        "ramp_from_concurrency requires ramp_secs > 0",
                    ));
                }
                if from_conc < 1 || from_conc > self.concurrency {
                    return Err(StoreError::invalid(
                        "ramp_from_concurrency must satisfy 1 <= ramp_from_concurrency <= concurrency",
                    ));
                }
            }
        } else {
            if self.ramp_secs > 0
                || self.ramp_from_qps.is_some()
                || self.ramp_from_concurrency.is_some()
            {
                return Err(StoreError::invalid(
                    "ramp_stages cannot be combined with ramp_secs, ramp_from_qps, or ramp_from_concurrency",
                ));
            }
            if self.ramp_stages.len() > 64 {
                return Err(StoreError::invalid(
                    "ramp_stages supports at most 64 stages",
                ));
            }
            let mut total_secs = 0_i64;
            for (idx, stage) in self.ramp_stages.iter().enumerate() {
                stage.validate(model, idx)?;
                total_secs = total_secs.saturating_add(stage.duration_secs);
            }
            if total_secs > 86_400 {
                return Err(StoreError::invalid(
                    "sum of ramp_stages durations must be <= 86400 seconds",
                ));
            }
        }
        let total_ramp = self.total_ramp_secs();
        if total_ramp > 0
            && let Some(d) = self.duration_secs
        {
            if !is_loop && total_ramp > d {
                return Err(StoreError::invalid(format!(
                    "ramp duration ({total_ramp}s) must not exceed duration_secs ({d}s) in once mode"
                )));
            }
            if is_loop
                && let Some(rounds) = self.rounds
                && rounds > 0
                && total_ramp > d.saturating_mul(rounds)
            {
                return Err(StoreError::invalid(format!(
                    "ramp duration ({total_ramp}s) exceeds total loop budget ({}s)",
                    d.saturating_mul(rounds)
                )));
            }
        }
        Ok(())
    }

    /// Process multiplier for `qps_mode = "per_process"` (`1` for `"total"` or single process).
    #[must_use]
    pub fn process_scale(&self) -> i64 {
        if self.qps_mode.trim() == MODE_PER_PROCESS && self.processes > 1 {
            self.processes
        } else {
            1
        }
    }

    /// Total startup ramp duration in seconds (sum of `ramp_stages`, or `ramp_secs`).
    #[must_use]
    pub fn total_ramp_secs(&self) -> i64 {
        if self.ramp_stages.is_empty() {
            self.ramp_secs.max(0)
        } else {
            self.ramp_stages
                .iter()
                .map(|s| s.duration_secs.max(0))
                .fold(0_i64, i64::saturating_add)
        }
    }

    /// Initial run-wide target QPS at steady state (excluding dynamic `traffic_shape` ceiling).
    #[must_use]
    pub fn initial_total_qps(&self) -> Option<i64> {
        let scale = self.process_scale();
        self.qps.map(|q| q.saturating_mul(scale))
    }

    /// Initial run-wide target concurrency at steady state (excluding dynamic `traffic_shape` ceiling).
    #[must_use]
    pub fn initial_total_concurrency(&self) -> i64 {
        self.concurrency.saturating_mul(self.process_scale()).max(1)
    }

    /// Dynamic `traffic_shape` normalized to run-wide totals (multiplying bounds in `per_process` mode).
    #[must_use]
    pub fn normalized_traffic_shape(&self) -> Option<TrafficShapeSpec> {
        let mut shape = self.traffic_shape.clone()?;
        let scale = self.process_scale();
        if scale > 1 {
            shape.qps_min = shape.qps_min.map(|v| v.saturating_mul(scale));
            shape.qps_max = shape.qps_max.map(|v| v.saturating_mul(scale));
            shape.concurrency_min = shape.concurrency_min.map(|v| v.saturating_mul(scale));
            shape.concurrency_max = shape.concurrency_max.map(|v| v.saturating_mul(scale));
        }
        Some(shape)
    }

    /// Effective peak total QPS across all processes (used for capacity cap enforcement).
    /// Considers base `qps`, dynamic `traffic_shape.qps_max`, and any `ramp_stages` peak.
    #[must_use]
    pub fn effective_total_qps(&self) -> Option<i64> {
        let mut peak = self.qps;
        if let Some(shape_max) = self
            .traffic_shape
            .as_ref()
            .filter(|s| s.is_dynamic())
            .and_then(|s| s.qps_max)
        {
            peak = Some(peak.map_or(shape_max, |cur| cur.max(shape_max)));
        }
        for stage in &self.ramp_stages {
            if let Some(q) = stage.qps {
                peak = Some(peak.map_or(q, |cur| cur.max(q)));
            }
        }
        let qps = peak?;
        Some(qps.saturating_mul(self.process_scale()))
    }

    /// Effective peak total concurrency across all processes (used for capacity cap enforcement).
    #[must_use]
    pub fn effective_total_concurrency(&self) -> i64 {
        let mut conc = self.concurrency;
        if let Some(shape_max) = self
            .traffic_shape
            .as_ref()
            .filter(|s| s.is_dynamic())
            .and_then(|s| s.concurrency_max)
        {
            conc = conc.max(shape_max);
        }
        for stage in &self.ramp_stages {
            if let Some(c) = stage.concurrency {
                conc = conc.max(c);
            }
        }
        conc.saturating_mul(self.process_scale())
    }
}

/// Saved reusable Load Profile row.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoadProfile {
    pub id: String,
    pub name: String,
    #[serde(flatten)]
    pub config: LoadConfig,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assert: Option<AssertSpec>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Create/update payload for a [`LoadProfile`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoadProfileInput {
    pub name: String,
    #[serde(flatten)]
    pub config: LoadConfig,
    #[serde(default)]
    pub assert: Option<AssertSpec>,
    #[serde(default)]
    pub note: Option<String>,
}

/// List all saved load profiles.
///
/// # Errors
///
/// Returns storage error if the query fails.
pub fn list_load_profiles(conn: &Connection) -> Result<Vec<LoadProfile>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT id, name, model, qps, concurrency, requests, duration_secs,
                warmup_secs, ramp_secs, timeout_secs, connect_timeout_secs,
                token_refresh_skew_secs, include_request_id, processes,
                qps_mode, requests_mode, loop_enabled, rounds, loop_interval_secs,
                expected_reasons_json, detail_retain_days, detail_retain_rows,
                assert_json, note, created_at, updated_at, trace_sampled, callbacks_json, simulation_json
         FROM load_profiles ORDER BY created_at DESC, name ASC",
    )?;
    let rows = stmt.query_map([], profile_from_row)?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(StoreError::from)
}

/// Fetch a load profile by ID or unique name.
///
/// # Errors
///
/// Returns not-found if unknown.
pub fn get_load_profile_by_id_or_name(
    conn: &Connection,
    key: &str,
) -> Result<LoadProfile, StoreError> {
    conn.query_row(
        "SELECT id, name, model, qps, concurrency, requests, duration_secs,
                warmup_secs, ramp_secs, timeout_secs, connect_timeout_secs,
                token_refresh_skew_secs, include_request_id, processes,
                qps_mode, requests_mode, loop_enabled, rounds, loop_interval_secs,
                expected_reasons_json, detail_retain_days, detail_retain_rows,
                assert_json, note, created_at, updated_at, trace_sampled, callbacks_json, simulation_json
         FROM load_profiles WHERE id = ?1 OR name = ?1 LIMIT 1",
        params![key],
        profile_from_row,
    )
    .optional()?
    .ok_or_else(|| StoreError::not_found(format!("load profile {key} not found")))
}

/// Fetch a load profile by ID.
///
/// # Errors
///
/// Returns not-found if unknown.
pub fn get_load_profile(conn: &Connection, id: &str) -> Result<LoadProfile, StoreError> {
    conn.query_row(
        "SELECT id, name, model, qps, concurrency, requests, duration_secs,
                warmup_secs, ramp_secs, timeout_secs, connect_timeout_secs,
                token_refresh_skew_secs, include_request_id, processes,
                qps_mode, requests_mode, loop_enabled, rounds, loop_interval_secs,
                expected_reasons_json, detail_retain_days, detail_retain_rows,
                assert_json, note, created_at, updated_at, trace_sampled, callbacks_json, simulation_json
         FROM load_profiles WHERE id = ?1",
        params![id],
        profile_from_row,
    )
    .optional()?
    .ok_or_else(|| StoreError::not_found(format!("load profile {id} not found")))
}

/// Create a load profile.
///
/// # Errors
///
/// Returns validation/conflict/storage error.
pub fn create_load_profile(
    conn: &Connection,
    input: &LoadProfileInput,
    max_qps: Option<u64>,
    max_concurrency: Option<u64>,
) -> Result<LoadProfile, StoreError> {
    let name = input.name.trim();
    if name.is_empty() {
        return Err(StoreError::invalid("load profile name must not be empty"));
    }
    input.config.validate(max_qps, max_concurrency)?;
    if let Some(spec) = input.assert.as_ref() {
        spec.validate()?;
        if spec.min_qps_ratio.is_some() && input.config.qps.is_none() {
            return Err(StoreError::invalid(
                "assert.min_qps_ratio requires qps to be configured",
            ));
        }
    }
    let id = new_id();
    let now = now_ms()?;
    let assert_json = input
        .assert
        .as_ref()
        .and_then(|s| serde_json::to_string(s).ok());
    let callbacks_json = input
        .config
        .callbacks
        .as_ref()
        .filter(|c| !c.is_empty())
        .and_then(|c| serde_json::to_string(c).ok());
    let simulation_json = ProfileSimulationExt::from_config(&input.config);
    conn.execute(
        "INSERT INTO load_profiles (
            id, name, model, qps, concurrency, requests, duration_secs,
            warmup_secs, ramp_secs, timeout_secs, connect_timeout_secs,
            token_refresh_skew_secs, include_request_id, processes,
            qps_mode, requests_mode, loop_enabled, rounds, loop_interval_secs,
            expected_reasons_json, detail_retain_days, detail_retain_rows,
            assert_json, note, created_at, updated_at, trace_sampled, callbacks_json, simulation_json
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6, ?7,
            ?8, ?9, ?10, ?11,
            ?12, ?13, ?14,
            ?15, ?16, ?17, ?18, ?19,
            ?20, ?21, ?22,
            ?23, ?24, ?25, ?25, ?26, ?27, ?28
         )",
        params![
            id,
            name,
            input.config.model.trim(),
            input.config.qps,
            input.config.concurrency,
            input.config.requests,
            input.config.duration_secs,
            input.config.warmup_secs,
            input.config.ramp_secs,
            input.config.timeout_secs,
            input.config.connect_timeout_secs,
            input.config.token_refresh_skew_secs,
            i64::from(input.config.include_request_id),
            input.config.processes,
            input.config.qps_mode.trim(),
            input.config.requests_mode.trim(),
            i64::from(input.config.loop_enabled),
            input.config.rounds,
            input.config.loop_interval_secs,
            serde_json::to_string(&input.config.expected_reasons).unwrap_or_else(|_| "[]".into()),
            input.config.detail_retain_days,
            input.config.detail_retain_rows,
            assert_json,
            non_empty_owned(input.note.as_deref()),
            now,
            i64::from(input.config.trace_sampled),
            callbacks_json,
            simulation_json
        ],
    )
    .map_err(|err| map_unique_err(err, name))?;
    get_load_profile(conn, &id)
}

/// Update an existing load profile.
///
/// # Errors
///
/// Returns validation/not-found/conflict/storage error.
pub fn update_load_profile(
    conn: &Connection,
    id: &str,
    input: &LoadProfileInput,
    max_qps: Option<u64>,
    max_concurrency: Option<u64>,
) -> Result<LoadProfile, StoreError> {
    let _ = get_load_profile(conn, id)?;
    let name = input.name.trim();
    if name.is_empty() {
        return Err(StoreError::invalid("load profile name must not be empty"));
    }
    input.config.validate(max_qps, max_concurrency)?;
    if let Some(spec) = input.assert.as_ref() {
        spec.validate()?;
        if spec.min_qps_ratio.is_some() && input.config.qps.is_none() {
            return Err(StoreError::invalid(
                "assert.min_qps_ratio requires qps to be configured",
            ));
        }
    }
    let now = now_ms()?;
    let assert_json = input
        .assert
        .as_ref()
        .and_then(|s| serde_json::to_string(s).ok());
    let callbacks_json = input
        .config
        .callbacks
        .as_ref()
        .filter(|c| !c.is_empty())
        .and_then(|c| serde_json::to_string(c).ok());
    let simulation_json = ProfileSimulationExt::from_config(&input.config);
    conn.execute(
        "UPDATE load_profiles SET
            name = ?1, model = ?2, qps = ?3, concurrency = ?4, requests = ?5,
            duration_secs = ?6, warmup_secs = ?7, ramp_secs = ?8, timeout_secs = ?9,
            connect_timeout_secs = ?10, token_refresh_skew_secs = ?11,
            include_request_id = ?12, processes = ?13, qps_mode = ?14,
            requests_mode = ?15, loop_enabled = ?16, rounds = ?17,
            loop_interval_secs = ?18, expected_reasons_json = ?19,
            detail_retain_days = ?20, detail_retain_rows = ?21,
            assert_json = ?22, note = ?23, updated_at = ?24,
            trace_sampled = ?26, callbacks_json = ?27, simulation_json = ?28
         WHERE id = ?25",
        params![
            name,
            input.config.model.trim(),
            input.config.qps,
            input.config.concurrency,
            input.config.requests,
            input.config.duration_secs,
            input.config.warmup_secs,
            input.config.ramp_secs,
            input.config.timeout_secs,
            input.config.connect_timeout_secs,
            input.config.token_refresh_skew_secs,
            i64::from(input.config.include_request_id),
            input.config.processes,
            input.config.qps_mode.trim(),
            input.config.requests_mode.trim(),
            i64::from(input.config.loop_enabled),
            input.config.rounds,
            input.config.loop_interval_secs,
            serde_json::to_string(&input.config.expected_reasons).unwrap_or_else(|_| "[]".into()),
            input.config.detail_retain_days,
            input.config.detail_retain_rows,
            assert_json,
            non_empty_owned(input.note.as_deref()),
            now,
            id,
            i64::from(input.config.trace_sampled),
            callbacks_json,
            simulation_json
        ],
    )
    .map_err(|err| map_unique_err(err, name))?;
    get_load_profile(conn, id)
}

/// Delete a load profile (rejects if an active run currently references it).
///
/// # Errors
///
/// Returns conflict if referenced by an active run, or not-found if missing.
pub fn delete_load_profile(conn: &Connection, id: &str) -> Result<(), StoreError> {
    let active: i64 = conn.query_row(
        "SELECT COUNT(*) FROM runs
         WHERE template_id = ?1 AND status IN ('running', 'stopping', 'interrupted')",
        params![id],
        |row| row.get(0),
    )?;
    if active > 0 {
        return Err(StoreError::conflict(
            "cannot delete load profile while referenced by an active or interrupted run",
        ));
    }
    let changed = conn.execute("DELETE FROM load_profiles WHERE id = ?1", params![id])?;
    if changed == 0 {
        return Err(StoreError::not_found(format!(
            "load profile {id} not found"
        )));
    }
    Ok(())
}

fn profile_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<LoadProfile> {
    let reasons_raw: String = row.get(19)?;
    let assert_raw: Option<String> = row.get(22)?;
    let callbacks_raw: Option<String> = row.get(27)?;
    let sim_raw: Option<String> = row.get(28)?;
    let sim: ProfileSimulationExt = sim_raw
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    Ok(LoadProfile {
        id: row.get(0)?,
        name: row.get(1)?,
        config: LoadConfig {
            model: row.get(2)?,
            qps: row.get(3)?,
            concurrency: row.get(4)?,
            requests: row.get(5)?,
            duration_secs: row.get(6)?,
            warmup_secs: row.get(7)?,
            ramp_secs: row.get(8)?,
            ramp_from_qps: sim.ramp_from_qps,
            ramp_from_concurrency: sim.ramp_from_concurrency,
            ramp_stages: sim.ramp_stages,
            timeout_secs: row.get(9)?,
            connect_timeout_secs: row.get(10)?,
            token_refresh_skew_secs: row.get(11)?,
            include_request_id: row.get::<_, i64>(12)? != 0,
            trace_sampled: row.get::<_, i64>(26)? != 0,
            processes: row.get(13)?,
            qps_mode: row.get(14)?,
            requests_mode: row.get(15)?,
            loop_enabled: row.get::<_, i64>(16)? != 0,
            rounds: row.get(17)?,
            loop_interval_secs: row.get(18)?,
            expected_reasons: serde_json::from_str(&reasons_raw).unwrap_or_default(),
            detail_retain_days: row.get(20)?,
            detail_retain_rows: row.get(21)?,
            detail_sample_rate: sim.detail_sample_rate,
            request_selection: sim.request_selection,
            tenant_selection: sim.tenant_selection,
            traffic_shape: sim.traffic_shape,
            guard: sim.guard,
            callbacks: callbacks_raw.and_then(|s| serde_json::from_str(&s).ok()),
        },
        assert: assert_raw.and_then(|s| serde_json::from_str(&s).ok()),
        note: row.get(23)?,
        created_at: row.get(24)?,
        updated_at: row.get(25)?,
    })
}

fn map_unique_err(err: rusqlite::Error, name: &str) -> StoreError {
    if let rusqlite::Error::SqliteFailure(inner, _) = &err
        && inner.code == rusqlite::ErrorCode::ConstraintViolation
    {
        return StoreError::conflict(format!("load profile '{name}' already exists"));
    }
    StoreError::from(err)
}

#[cfg(test)]
mod tests {
    use super::LoadConfig;

    #[test]
    fn validate_rejects_excessive_processes_concurrency_and_durations() {
        let cfg = LoadConfig {
            duration_secs: Some(10),
            ..LoadConfig::default()
        };
        cfg.validate(None, None).expect("baseline valid");

        let mut bad_procs = cfg.clone();
        bad_procs.processes = 65;
        assert!(bad_procs.validate(None, None).is_err());

        let mut bad_conc = cfg.clone();
        bad_conc.concurrency = 100_000;
        assert!(bad_conc.validate(None, None).is_err());

        let mut bad_timeout = cfg.clone();
        bad_timeout.timeout_secs = 7_200;
        assert!(bad_timeout.validate(None, None).is_err());

        let mut bad_dur = cfg;
        bad_dur.duration_secs = Some(604_801);
        assert!(bad_dur.validate(None, None).is_err());
    }

    #[test]
    fn validate_traffic_shape_selection_guard_and_caps() {
        use super::{SafetyGuardSpec, TrafficShapeSpec};
        let mut cfg = LoadConfig {
            duration_secs: Some(30),
            qps: Some(50),
            concurrency: 10,
            request_selection: Some("weighted_random".into()),
            tenant_selection: Some("uniform_random".into()),
            detail_sample_rate: Some(0.1),
            traffic_shape: Some(TrafficShapeSpec {
                mode: "random_walk".into(),
                qps_min: Some(20),
                qps_max: Some(120),
                concurrency_min: Some(4),
                concurrency_max: Some(40),
                adjust_interval_secs: 10,
                max_step_pct: 30,
                spike_prob: 0.1,
                arrival: "poisson".into(),
                think_time_min_ms: Some(10),
                think_time_max_ms: Some(100),
            }),
            guard: Some(SafetyGuardSpec {
                max_error_rate: Some(0.2),
                window_secs: 30,
                min_samples: 20,
                stop_on_statuses: vec![402, 503],
                status_threshold: 5,
                action: "pause".into(),
            }),
            ..LoadConfig::default()
        };
        cfg.validate(Some(150), Some(50))
            .expect("valid shape + guard");
        assert_eq!(cfg.effective_total_qps(), Some(120));
        assert_eq!(cfg.effective_total_concurrency(), 40);
        // Server cap below traffic_shape.qps_max must be rejected.
        assert!(cfg.validate(Some(100), Some(50)).is_err());
        assert!(cfg.validate(Some(150), Some(30)).is_err());
        // Invalid selection mode / sample rate rejected.
        cfg.request_selection = Some("bogus".into());
        assert!(cfg.validate(None, None).is_err());
    }

    #[test]
    fn validate_ramp_from_stages_once_vs_loop_and_per_process_shape() {
        use super::{MODE_PER_PROCESS, RampStageSpec, TrafficShapeSpec};
        // Once mode rejects ramp_secs > duration_secs, whereas infinite loop accepts it.
        let linear = LoadConfig {
            duration_secs: Some(10),
            qps: Some(100),
            concurrency: 20,
            ramp_secs: 30,
            ramp_from_qps: Some(20),
            ramp_from_concurrency: Some(5),
            ..LoadConfig::default()
        };
        assert!(linear.validate_for_mode(false, None, None).is_err());
        linear
            .validate_for_mode(true, None, None)
            .expect("infinite loop accepts run-level ramp > window duration");

        // Finite loop rejects total ramp > duration * rounds.
        let mut finite_loop = linear.clone();
        finite_loop.rounds = Some(2);
        assert!(finite_loop.validate_for_mode(true, None, None).is_err());
        finite_loop.rounds = Some(3);
        finite_loop
            .validate_for_mode(true, None, None)
            .expect("3 * 10s == 30s passes");

        // Multi-stage ramp validates mutual exclusion with ramp_secs and checks caps.
        let mut staged = LoadConfig {
            duration_secs: Some(10),
            qps: Some(2850),
            concurrency: 741,
            processes: 4,
            loop_enabled: true,
            ramp_stages: vec![
                RampStageSpec {
                    qps: Some(150),
                    concurrency: Some(60),
                    duration_secs: 8,
                    ramp_secs: 0,
                },
                RampStageSpec {
                    qps: Some(2850),
                    concurrency: Some(741),
                    duration_secs: 5,
                    ramp_secs: 2,
                },
            ],
            traffic_shape: Some(TrafficShapeSpec {
                mode: "random_walk".into(),
                qps_min: Some(2700),
                qps_max: Some(3200),
                concurrency_min: Some(700),
                concurrency_max: Some(850),
                ..TrafficShapeSpec::default()
            }),
            ..LoadConfig::default()
        };
        staged
            .validate_for_mode(true, Some(4000), Some(1000))
            .expect("staged loop + random_walk valid");
        assert_eq!(staged.total_ramp_secs(), 13);
        assert_eq!(staged.initial_total_qps(), Some(2850));
        assert_eq!(staged.initial_total_concurrency(), 741);
        assert_eq!(staged.effective_total_qps(), Some(3200));
        assert_eq!(staged.effective_total_concurrency(), 850);
        // Combining ramp_stages with ramp_secs > 0 is rejected.
        staged.ramp_secs = 5;
        assert!(staged.validate_for_mode(true, None, None).is_err());

        // per_process normalizes traffic_shape bounds to run-wide totals.
        let pp = LoadConfig {
            duration_secs: Some(10),
            qps: Some(50),
            concurrency: 10,
            processes: 4,
            qps_mode: MODE_PER_PROCESS.into(),
            traffic_shape: Some(TrafficShapeSpec {
                mode: "random_walk".into(),
                qps_min: Some(30),
                qps_max: Some(80),
                concurrency_min: Some(5),
                concurrency_max: Some(20),
                ..TrafficShapeSpec::default()
            }),
            ..LoadConfig::default()
        };
        assert_eq!(pp.initial_total_qps(), Some(200));
        assert_eq!(pp.effective_total_qps(), Some(320));
        let norm = pp.normalized_traffic_shape().expect("normalized shape");
        assert_eq!(norm.qps_min, Some(120));
        assert_eq!(norm.qps_max, Some(320));
        assert_eq!(norm.concurrency_min, Some(20));
        assert_eq!(norm.concurrency_max, Some(80));
    }
}
