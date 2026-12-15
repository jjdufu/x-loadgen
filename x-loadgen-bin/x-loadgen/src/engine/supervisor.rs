//! Coordinates concurrent runs, caps, windows, stop/resume, and checkpoints.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use rand::RngExt;
use rusqlite::Connection;
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};

use crate::db::profiles::{
    GUARD_ACTION_STOP, MODEL_OPEN_LOOP, SafetyGuardSpec, TRAFFIC_MODE_RANDOM_WALK, TrafficShapeSpec,
};
use crate::db::runs::{
    NewRun, RunRecord, STATUS_FAILED, STATUS_FINISHED, STATUS_INTERRUPTED, STATUS_RUNNING,
    STATUS_STOPPED, STATUS_STOPPING, TrafficPatch, append_interrupt_range, append_timeline,
    get_run, insert_run, latest_worker_checkpoint, list_runs, list_windows, reopen_for_resume,
    set_control_paused, set_current_traffic, set_current_traffic_with_ramp, set_status,
    set_stop_flag,
};
use crate::db::{
    CheckpointUpdate, DataPaths, DetailWriter, StoreError, WriterConfig, import_pending_dir,
    open_existing_worker, open_worker_connection,
};
use crate::engine::cluster::{ClusterResumePlan, seal_worker_windows};
use crate::engine::limits::{self, TrafficShare};
use crate::engine::metrics::{CounterSnapshot, Metrics, unix_now_ms};
use crate::engine::snapshot::{RunSnapshot, compile_run_snapshot};
use crate::engine::windows::{WindowRecord, open_window, seal_open_db_windows, write_window};
use crate::engine::{
    ArrivalMode, EngineConfig, EngineHandle, EngineModel, ExecutePlan, HttpExecutor, LiveTraffic,
    ProductChoice, RampCurve, SamplingSink, SelectionMode, TenantChoice, Weighted,
};

enum WindowOutcome {
    Completed,
    Interrupted,
}

struct WindowLoop<'a> {
    run_id: &'a str,
    snapshot: &'a RunSnapshot,
    plan: &'a Arc<ExecutePlan>,
    task: &'a RunningTask,
    writer: &'a Arc<Mutex<Option<DetailWriter>>>,
    executor: Arc<dyn crate::engine::RequestExecutor>,
    sink: Arc<dyn crate::engine::SampleSink>,
}

/// Persist `timeseries_json` to SQLite every N 1-second checkpoint ticks
/// (plus at window boundaries and run exit).
const TIMESERIES_CHECKPOINT_TICKS: u64 = 15;

/// Kind of stop requested against a running task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopKind {
    /// No stop requested; the window may finish on its own.
    None,
    /// `POST /stop` from a user or API client.
    User,
    /// SIGINT / SIGTERM / process shutdown.
    Signal,
}

/// In-memory handle for a run the supervisor is currently driving.
pub struct RunningTask {
    /// Cancellation token covering every window of this run.
    pub cancel: CancellationToken,
    /// Live QPS / concurrency knobs shared with the engine.
    pub traffic: Arc<LiveTraffic>,
    /// Isolated metrics for this run.
    pub metrics: Arc<Metrics>,
    current_qps: AtomicU64,
    current_concurrency: AtomicU64,
    peak_qps: AtomicU64,
    peak_concurrency: AtomicU64,
    window_index: AtomicI64,
    stop_kind: Mutex<StopKind>,
    cluster_status: Mutex<Option<String>>,
    traffic_shape: Mutex<Option<TrafficShapeSpec>>,
    guard_paused: AtomicBool,
    ramp_superseded: AtomicBool,
    startup_ramp_secs: u64,
    prior_active_elapsed_secs: u64,
    processes: u32,
}

impl RunningTask {
    /// Configured QPS currently applied to this run.
    #[must_use]
    pub fn current_qps(&self) -> u64 {
        self.current_qps.load(Ordering::Relaxed)
    }

    /// Configured concurrency currently applied to this run.
    #[must_use]
    pub fn current_concurrency(&self) -> u64 {
        self.current_concurrency.load(Ordering::Relaxed)
    }

    /// Whether dispatch is currently paused (by safety guard or manual traffic patch).
    #[must_use]
    pub fn is_paused(&self) -> bool {
        self.guard_paused.load(Ordering::Relaxed)
    }

    /// Zero-based index of the window now in progress (or just finished).
    #[must_use]
    pub fn window_index(&self) -> i64 {
        self.window_index.load(Ordering::Relaxed)
    }

    /// Number of worker processes configured for this run.
    #[must_use]
    pub fn processes(&self) -> u32 {
        self.processes
    }

    /// Why this run was asked to stop, if at all.
    #[must_use]
    pub fn stop_kind(&self) -> StopKind {
        *self
            .stop_kind
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Persist the terminal status chosen by a multi-process driver.
    pub fn set_cluster_status(&self, status: &str) {
        *self
            .cluster_status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(status.to_string());
    }

    /// Terminal status recorded by a multi-process driver, if any.
    #[must_use]
    pub fn cluster_status(&self) -> Option<String> {
        self.cluster_status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

/// Owns all in-process runs and the central database lock they share for metadata.
#[derive(Clone)]
pub struct Supervisor {
    paths: DataPaths,
    db: Arc<Mutex<Connection>>,
    max_qps: Option<u64>,
    max_concurrency: Option<u64>,
    tasks: Arc<Mutex<HashMap<String, Arc<RunningTask>>>>,
}

impl Supervisor {
    /// Bind the supervisor to a data directory and the already-open central database.
    #[must_use]
    pub fn new(
        paths: DataPaths,
        db: Arc<Mutex<Connection>>,
        max_qps: Option<u64>,
        max_concurrency: Option<u64>,
    ) -> Self {
        Self {
            paths,
            db,
            max_qps,
            max_concurrency,
            tasks: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Data directory used by this supervisor.
    #[must_use]
    pub fn paths(&self) -> &DataPaths {
        &self.paths
    }

    /// Append a cluster-related timeline event.
    pub fn append_cluster_event(&self, run_id: &str, event: &str, value: u32) {
        let conn = self.lock_db();
        if let Err(err) = append_timeline(
            &conn,
            run_id,
            event,
            Some(serde_json::json!({ "value": value })),
        ) {
            tracing::warn!(run_id, error = %err, "failed to append cluster timeline event");
        }
    }

    fn lock_db(&self) -> MutexGuard<'_, Connection> {
        self.db
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn lock_tasks(&self) -> MutexGuard<'_, HashMap<String, Arc<RunningTask>>> {
        self.tasks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Live task, if this process is currently driving `id`.
    #[must_use]
    pub fn get(&self, id: &str) -> Option<Arc<RunningTask>> {
        self.lock_tasks().get(id).cloned()
    }

    /// Configured QPS and concurrency sums of every task this process is driving.
    #[must_use]
    pub fn running_totals(&self) -> TrafficShare {
        limits::sum_traffic(&self.running_shares(None))
    }

    fn running_shares(&self, exclude: Option<&str>) -> Vec<TrafficShare> {
        self.lock_tasks()
            .iter()
            .filter(|(id, _)| exclude.is_none_or(|skip| *id != skip))
            .map(|(_, task)| {
                let shape = task
                    .traffic_shape
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone();
                let shape_qps = shape
                    .as_ref()
                    .filter(|s| s.is_dynamic())
                    .and_then(|s| s.qps_max)
                    .map_or(0, as_u64);
                let shape_conc = shape
                    .as_ref()
                    .filter(|s| s.is_dynamic())
                    .and_then(|s| s.concurrency_max)
                    .map_or(0, as_u64);
                TrafficShare {
                    qps: task
                        .current_qps()
                        .max(shape_qps)
                        .max(task.peak_qps.load(Ordering::Relaxed)),
                    concurrency: task
                        .current_concurrency()
                        .max(shape_conc)
                        .max(task.peak_concurrency.load(Ordering::Relaxed)),
                }
            })
            .collect()
    }

    /// Start a new run from a saved request, collection, or ad-hoc draft and spawn its driver.
    ///
    /// # Errors
    ///
    /// Returns a validation, conflict, or storage error.
    pub fn start_new(
        &self,
        request: &crate::db::runs::CreateRunRequest,
    ) -> Result<RunRecord, StoreError> {
        let (record, snapshot) = {
            let conn = self.lock_db();
            let snapshot =
                compile_run_snapshot(&conn, request, self.max_qps, self.max_concurrency)?;
            // Pre-validate that HttpExecutor can construct TLS/Mazbri sessions cleanly before inserting.
            let _ = HttpExecutor::from_snapshot(&snapshot.target, &snapshot.template).map_err(
                |err| StoreError::invalid(format!("invalid request/tenant config: {err}")),
            )?;

            let mode = resolve_mode(request.mode.as_deref(), snapshot.template.loop_enabled)?;
            let eff_qps = opt_u64(snapshot.template.effective_total_qps());
            let eff_conc = as_u64(snapshot.template.effective_total_concurrency()).max(1);
            limits::check_caps(
                &self.running_shares(None),
                TrafficShare {
                    qps: eff_qps,
                    concurrency: eff_conc,
                },
                self.max_qps,
                self.max_concurrency,
            )?;

            let profile_id = snapshot
                .source
                .load_profile_id
                .clone()
                .unwrap_or_else(|| "adhoc".to_string());
            let snapshot_json = serde_json::to_string(&snapshot)?;
            // Persist initial run-wide steady targets (with `per_process` multiplied out),
            // NOT the dynamic `traffic_shape` ceiling, so runs start at configured `qps` /
            // `concurrency` while caps above still enforce peak capacity.
            let qps_i = snapshot.template.initial_total_qps();
            let concurrency_i = snapshot.template.initial_total_concurrency().max(1);
            let processes = snapshot.template.processes.max(1);
            let record = insert_run(
                &conn,
                &NewRun {
                    template_id: &profile_id,
                    target_id: &snapshot.target.id,
                    mode,
                    processes,
                    current_qps: qps_i,
                    current_concurrency: concurrency_i,
                    snapshot_json: &snapshot_json,
                },
            )?;
            (record, snapshot)
        };
        self.spawn_for(&record, snapshot, None);
        Ok(record)
    }

    /// Resume a `stopped` or `interrupted` run.
    ///
    /// # Errors
    ///
    /// Returns conflict when the run is `finished` or `failed`, or a
    /// validation error when the caps would be exceeded.
    pub fn resume(&self, id: &str) -> Result<RunRecord, StoreError> {
        let (record, snapshot, ended_at) = {
            let conn = self.lock_db();
            let record = get_run(&conn, id)?;
            match record.status.as_str() {
                STATUS_FINISHED | STATUS_FAILED => {
                    return Err(StoreError::conflict(format!(
                        "run {id} is {} and cannot be resumed",
                        record.status
                    )));
                }
                STATUS_RUNNING | STATUS_STOPPING => {
                    return Err(StoreError::conflict(format!(
                        "run {id} is already {}",
                        record.status
                    )));
                }
                STATUS_STOPPED | STATUS_INTERRUPTED => {}
                other => {
                    return Err(StoreError::conflict(format!(
                        "run {id} has status {other} and cannot be resumed"
                    )));
                }
            }
            let snapshot: RunSnapshot = serde_json::from_str(&record.snapshot_json)
                .map_err(|err| StoreError::invalid(format!("run snapshot is unreadable: {err}")))?;
            let qps =
                opt_u64(record.current_qps).max(opt_u64(snapshot.template.effective_total_qps()));
            let concurrency = as_u64(record.current_concurrency.unwrap_or(1))
                .max(as_u64(snapshot.template.effective_total_concurrency()))
                .max(1);
            limits::check_caps(
                &self.running_shares(Some(id)),
                TrafficShare { qps, concurrency },
                self.max_qps,
                self.max_concurrency,
            )?;
            let ended_at = record.ended_at;
            reopen_for_resume(&conn, id)?;
            let record = get_run(&conn, id)?;
            (record, snapshot, ended_at)
        };
        let now_ms = i64::try_from(crate::db::unix_now_ms().unwrap_or(0)).unwrap_or(0);
        if let Some(start_ms) = ended_at {
            let conn = self.lock_db();
            append_interrupt_range(&conn, id, start_ms, now_ms.max(start_ms))?;
        }
        self.spawn_for(&record, snapshot, Some(ended_at.unwrap_or(now_ms)));
        let conn = self.lock_db();
        get_run(&conn, id)
    }

    /// Request a graceful stop. The driver records `stopped` or `interrupted`.
    ///
    /// # Errors
    ///
    /// Returns not-found when the id is unknown.
    pub fn request_stop(&self, id: &str, kind: StopKind) -> Result<RunRecord, StoreError> {
        if let Some(task) = self.get(id) {
            *task
                .stop_kind
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = kind;
            task.cancel.cancel();
        }
        let conn = self.lock_db();
        let record = get_run(&conn, id)?;
        if record.status == STATUS_RUNNING {
            set_status(&conn, id, STATUS_STOPPING, None, false)?;
            set_stop_flag(&conn, id, true)?;
            append_timeline(
                &conn,
                id,
                "stop",
                Some(serde_json::json!({ "kind": stop_kind_name(kind) })),
            )?;
        }
        get_run(&conn, id)
    }

    /// Apply a live traffic change (immediate or ramped, including pause/unpause)
    /// if the new values still fit the server caps.
    ///
    /// # Errors
    ///
    /// Returns conflict when the run is not `running`, or a validation error
    /// when the caps or fields are invalid.
    #[allow(clippy::cast_precision_loss, clippy::too_many_lines)]
    pub fn patch_traffic(&self, id: &str, patch: &TrafficPatch) -> Result<RunRecord, StoreError> {
        let qps = patch.qps;
        let concurrency = patch.concurrency;
        let traffic_shape = patch.traffic_shape.as_ref();
        let paused_req = patch.paused;
        let ramp_secs = patch.ramp_secs.unwrap_or(0);
        if ramp_secs > 86_400 {
            return Err(StoreError::invalid("ramp_secs must be between 0 and 86400"));
        }
        if qps.is_none() && concurrency.is_none() && traffic_shape.is_none() && paused_req.is_none()
        {
            return Err(StoreError::invalid(
                "traffic patch must include qps, concurrency, paused, and/or traffic_shape",
            ));
        }
        let task = self
            .get(id)
            .ok_or_else(|| StoreError::conflict(format!("run {id} is not running")))?;
        let conn = self.lock_db();
        let record = get_run(&conn, id)?;
        if record.status != STATUS_RUNNING {
            return Err(StoreError::conflict(
                "traffic can only be changed while the run is running",
            ));
        }
        let old_qps = task.current_qps();
        let old_conc = task.current_concurrency();
        let was_paused = task.guard_paused.load(Ordering::Relaxed);

        // Pause/unpause-only patch: preserve configured QPS, concurrency, and dynamic `traffic_shape`.
        if let Some(pause_val) = paused_req
            && qps.is_none()
            && concurrency.is_none()
            && traffic_shape.is_none()
        {
            task.guard_paused.store(pause_val, Ordering::Relaxed);
            if pause_val {
                task.traffic.apply_immediate(old_qps, old_conc, true);
                set_control_paused(&conn, id, true, 0)?;
                append_timeline(&conn, id, "paused", None)?;
            } else {
                let from_qps = if was_paused { 0.0 } else { old_qps as f64 };
                let from_conc = if was_paused { 1 } else { old_conc };
                task.traffic.apply_with_ramp(
                    old_qps,
                    old_conc,
                    false,
                    Duration::from_secs(ramp_secs),
                    from_qps,
                    from_conc,
                );
                let ramp_i = i64::try_from(ramp_secs).unwrap_or(i64::MAX);
                set_control_paused(&conn, id, false, ramp_i)?;
                append_timeline(
                    &conn,
                    id,
                    "resumed",
                    Some(serde_json::json!({ "ramp_secs": ramp_secs })),
                )?;
            }
            return get_run(&conn, id);
        }

        let run_model = serde_json::from_str::<RunSnapshot>(&record.snapshot_json)
            .map_or_else(|_| MODEL_OPEN_LOOP.to_string(), |s| s.template.model);
        if let Some(shape) = traffic_shape {
            shape.validate(&run_model)?;
        }
        let mut new_qps = qps.unwrap_or(old_qps);
        let mut new_conc = concurrency.unwrap_or(old_conc).max(1);
        let mut cap_qps = new_qps;
        let mut cap_conc = new_conc;
        if let Some(shape) = traffic_shape.filter(|s| s.is_dynamic()) {
            if let (Some(lo), Some(hi)) = (shape.qps_min, shape.qps_max) {
                let lo_u = as_u64(lo);
                let hi_u = as_u64(hi);
                cap_qps = cap_qps.max(hi_u);
                if qps.is_none() {
                    new_qps = new_qps.clamp(lo_u, hi_u);
                }
            }
            if let (Some(lo), Some(hi)) = (shape.concurrency_min, shape.concurrency_max) {
                let lo_u = as_u64(lo).max(1);
                let hi_u = as_u64(hi).max(lo_u);
                cap_conc = cap_conc.max(hi_u);
                if concurrency.is_none() {
                    new_conc = new_conc.clamp(lo_u, hi_u);
                }
            }
        }
        limits::check_caps(
            &self.running_shares(Some(id)),
            TrafficShare {
                qps: cap_qps,
                concurrency: cap_conc,
            },
            self.max_qps,
            self.max_concurrency,
        )?;
        {
            let mut guard = task
                .traffic_shape
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(shape) = traffic_shape.cloned() {
                *guard = if shape.is_dynamic() {
                    Some(shape)
                } else {
                    None
                };
            } else {
                // Explicit fixed qps/concurrency patch disables dynamic shaping.
                *guard = None;
            }
        }
        let next_paused = paused_req.unwrap_or(false);
        let from_qps = if was_paused { 0.0 } else { old_qps as f64 };
        let from_conc = if was_paused { 1 } else { old_conc };
        task.guard_paused.store(next_paused, Ordering::Relaxed);
        task.ramp_superseded.store(true, Ordering::Relaxed);
        task.traffic.apply_with_ramp(
            new_qps,
            new_conc,
            next_paused,
            Duration::from_secs(ramp_secs),
            from_qps,
            from_conc,
        );
        task.current_qps.store(new_qps, Ordering::Relaxed);
        task.current_concurrency.store(new_conc, Ordering::Relaxed);
        task.peak_qps.store(cap_qps, Ordering::Relaxed);
        task.peak_concurrency.store(cap_conc, Ordering::Relaxed);
        let qps_i = i64::try_from(new_qps).ok();
        let conc_i = i64::try_from(new_conc).unwrap_or(i64::MAX);
        let ramp_i = i64::try_from(ramp_secs).unwrap_or(i64::MAX);
        set_current_traffic_with_ramp(&conn, id, qps_i, conc_i, ramp_i, next_paused)?;
        append_timeline(
            &conn,
            id,
            "traffic",
            Some(serde_json::json!({
                "old_qps": old_qps,
                "old_concurrency": old_conc,
                "qps": new_qps,
                "concurrency": new_conc,
                "ramp_secs": ramp_secs,
                "paused": next_paused,
                "traffic_shape": traffic_shape,
            })),
        )?;
        get_run(&conn, id)
    }

    /// Cancel every running task and wait for their drivers to finish.
    pub async fn stop_all(&self, kind: StopKind) {
        let ids: Vec<String> = self.lock_tasks().keys().cloned().collect();
        for id in &ids {
            if let Err(err) = self.request_stop(id, kind) {
                warn!(run_id = %id, error = %err, "failed to request stop");
            }
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            if self.lock_tasks().is_empty() {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                warn!("timed out waiting for running tasks to stop");
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// List runs from the central database.
    ///
    /// # Errors
    ///
    /// Returns a storage error if the query fails.
    pub fn list(&self, statuses: &[&str]) -> Result<Vec<RunRecord>, StoreError> {
        let conn = self.lock_db();
        list_runs(&conn, statuses)
    }

    /// Load one run.
    ///
    /// # Errors
    ///
    /// Returns not-found when the id is unknown.
    pub fn get_run(&self, id: &str) -> Result<RunRecord, StoreError> {
        let conn = self.lock_db();
        get_run(&conn, id)
    }

    fn spawn_for(&self, record: &RunRecord, snapshot: RunSnapshot, resume_end_ms: Option<i64>) {
        if record.processes > 1 {
            self.spawn_cluster(record, snapshot, resume_end_ms);
        } else {
            self.spawn_driver(record.id.clone(), snapshot, resume_end_ms);
        }
    }

    fn spawn_cluster(&self, record: &RunRecord, snapshot: RunSnapshot, resume_end_ms: Option<i64>) {
        let run_id = record.id.clone();
        let processes = u32::try_from(record.processes.max(1)).unwrap_or(1);
        let resume_plan = if let Some(fallback_end_ms) = resume_end_ms {
            seal_worker_windows(&self.paths, &run_id, processes, fallback_end_ms);
            let mut merged = crate::engine::cluster::merge_worker_windows(
                &self.paths,
                &run_id,
                processes,
                Some(fallback_end_ms),
            );
            if merged.is_empty() {
                let conn = self.lock_db();
                merged = list_windows(&conn, &run_id).unwrap_or_default();
            }
            ClusterResumePlan::from_windows(&merged, fallback_end_ms)
        } else {
            ClusterResumePlan::default()
        };
        let timeout_us = u64::try_from(snapshot.template.timeout_secs.max(0))
            .unwrap_or(0)
            .saturating_mul(1_000_000)
            .max(2);
        let metrics = Arc::new(
            Metrics::new(timeout_us)
                .unwrap_or_else(|_| Metrics::new(2).expect("fallback histogram")),
        );
        let cancel = CancellationToken::new();
        let qps = record
            .current_qps
            .map_or_else(|| opt_u64(snapshot.template.initial_total_qps()), as_u64);
        let concurrency = record
            .current_concurrency
            .map_or_else(
                || as_u64(snapshot.template.initial_total_concurrency()),
                as_u64,
            )
            .max(1);
        let peak_qps = opt_u64(snapshot.template.effective_total_qps()).max(qps);
        let peak_conc = as_u64(snapshot.template.effective_total_concurrency()).max(concurrency);
        let traffic = Arc::new(LiveTraffic::new(qps, concurrency));
        let init_shape = snapshot
            .template
            .normalized_traffic_shape()
            .filter(TrafficShapeSpec::is_dynamic);
        let task = Arc::new(RunningTask {
            cancel: cancel.clone(),
            traffic,
            metrics,
            current_qps: AtomicU64::new(qps),
            current_concurrency: AtomicU64::new(concurrency),
            peak_qps: AtomicU64::new(peak_qps),
            peak_concurrency: AtomicU64::new(peak_conc),
            window_index: AtomicI64::new(resume_plan.start_window),
            stop_kind: Mutex::new(StopKind::None),
            cluster_status: Mutex::new(None),
            traffic_shape: Mutex::new(init_shape),
            guard_paused: AtomicBool::new(false),
            ramp_superseded: AtomicBool::new(false),
            startup_ramp_secs: as_u64(snapshot.template.total_ramp_secs()),
            prior_active_elapsed_secs: resume_plan.prior_active_elapsed_ms / 1000,
            processes,
        });
        self.lock_tasks().insert(run_id.clone(), Arc::clone(&task));
        let shaper_handle = self.spawn_shaper_and_guard(
            run_id.clone(),
            Arc::clone(&task),
            snapshot.template.guard.clone(),
            processes,
        );
        let supervisor = self.clone();
        tokio::spawn(async move {
            let result = crate::engine::cluster::drive_cluster(
                supervisor.clone(),
                run_id.clone(),
                snapshot.clone(),
                Arc::clone(&task),
                resume_plan,
            )
            .await;
            task.cancel.cancel();
            let _ = shaper_handle.await;
            supervisor.consolidate_cluster_checkpoints(&run_id, processes);
            let status = task
                .cluster_status()
                .unwrap_or_else(|| STATUS_FINISHED.to_string());
            if status == STATUS_FINISHED {
                supervisor
                    .drain_callbacks(&run_id, &snapshot, &task.cancel)
                    .await;
            }
            let error = result.err().map(|err| err.to_string());
            supervisor
                .finish_run(&run_id, &status, error.as_deref())
                .await;
        });
    }

    /// Copy latest worker checkpoints from `wNN.sqlite` into central
    /// `run_checkpoints`, and write one `run_windows` row per loop window
    /// merged from every worker's `wNN-windows.json`, so multiprocess reports,
    /// verdicts (including the effective-duration denominator) and stats match
    /// single-process runs.
    fn consolidate_cluster_checkpoints(&self, run_id: &str, processes: u32) {
        let now = unix_now_ms();
        seal_worker_windows(&self.paths, run_id, processes, now);
        let mut checkpoints = Vec::new();
        for idx in 0..processes {
            let Ok(Some(wconn)) = open_existing_worker(&self.paths, run_id, idx, true) else {
                continue;
            };
            if let Ok(Some(cp)) = latest_worker_checkpoint(&wconn) {
                checkpoints.push((idx, cp));
            }
        }
        let windows =
            crate::engine::cluster::merge_worker_windows(&self.paths, run_id, processes, Some(now));

        let conn = self.lock_db();
        for (idx, cp) in checkpoints {
            let _ = conn.execute(
                "INSERT INTO run_checkpoints (run_id, worker_index, ts, window_index, counters_json, histogram_blob, timeseries_json)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(run_id, worker_index) DO UPDATE SET
                    ts = excluded.ts,
                    window_index = excluded.window_index,
                    counters_json = excluded.counters_json,
                    histogram_blob = excluded.histogram_blob,
                    timeseries_json = COALESCE(excluded.timeseries_json, run_checkpoints.timeseries_json)",
                rusqlite::params![
                    run_id,
                    i64::from(idx),
                    cp.ts,
                    cp.window_index,
                    cp.counters_json,
                    cp.histogram_blob,
                    cp.timeseries_json
                ],
            );
        }
        for window in &windows {
            let int = |key: &str| window[key].as_i64();
            let completed = i64::from(window["completed"].as_bool().unwrap_or(false));
            let _ = conn.execute(
                "INSERT INTO run_windows (
                    run_id, window_index, started_at, ended_at, samples, success, failure,
                    expected, dropped_details, p50_us, p95_us, p99_us, max_us, bytes, missed_sends,
                    completed
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
                 ON CONFLICT(run_id, window_index) DO UPDATE SET
                    started_at = excluded.started_at,
                    ended_at = excluded.ended_at,
                    samples = excluded.samples,
                    success = excluded.success,
                    failure = excluded.failure,
                    expected = excluded.expected,
                    dropped_details = excluded.dropped_details,
                    p50_us = excluded.p50_us,
                    p95_us = excluded.p95_us,
                    p99_us = excluded.p99_us,
                    max_us = excluded.max_us,
                    bytes = excluded.bytes,
                    missed_sends = excluded.missed_sends,
                    completed = excluded.completed",
                rusqlite::params![
                    run_id,
                    int("window_index"),
                    int("started_at"),
                    int("ended_at"),
                    int("samples"),
                    int("success"),
                    int("failure"),
                    int("expected"),
                    int("dropped_details"),
                    int("p50_us"),
                    int("p95_us"),
                    int("p99_us"),
                    int("max_us"),
                    int("bytes"),
                    int("missed_sends"),
                    completed,
                ],
            );
        }
    }

    fn spawn_driver(&self, run_id: String, snapshot: RunSnapshot, resume_end_ms: Option<i64>) {
        let supervisor = self.clone();
        tokio::spawn(async move {
            if let Err(err) = supervisor
                .drive(run_id.clone(), snapshot, resume_end_ms)
                .await
            {
                error!(run_id = %run_id, error = %err, "run driver failed");
            }
        });
    }

    async fn drive(
        &self,
        run_id: String,
        snapshot: RunSnapshot,
        resume_end_ms: Option<i64>,
    ) -> Result<(), StoreError> {
        match self.drive_inner(&run_id, &snapshot, resume_end_ms).await {
            Ok(status) => {
                self.finish_run(&run_id, &status, None).await;
                Ok(())
            }
            Err(err) => {
                let in_map = self.get(&run_id).is_some();
                let status = if in_map {
                    STATUS_INTERRUPTED
                } else {
                    STATUS_FAILED
                };
                self.finish_run(&run_id, status, Some(&err.to_string()))
                    .await;
                Err(err)
            }
        }
    }

    #[allow(clippy::too_many_lines)]
    async fn drive_inner(
        &self,
        run_id: &str,
        snapshot: &RunSnapshot,
        resume_end_ms: Option<i64>,
    ) -> Result<String, StoreError> {
        let executor = HttpExecutor::from_snapshot(&snapshot.target, &snapshot.template)
            .map_err(|err| StoreError::invalid(format!("cannot build HTTP executor: {err}")))?;
        let plan = Arc::new(build_plan_from_snapshot(snapshot));
        let timeout_us = secs_to_micros(snapshot.template.timeout_secs);
        let metrics = Arc::new(
            Metrics::new(timeout_us)
                .map_err(|err| StoreError::Other(err.context("create metrics")))?,
        );
        let (resume_plan, partial_samples) =
            self.prepare_single_resume(run_id, &metrics, resume_end_ms)?;
        let writer = DetailWriter::start(
            &self.paths,
            run_id,
            0,
            WriterConfig {
                detail_retain_days: snapshot.template.detail_retain_days,
                detail_retain_rows: snapshot.template.detail_retain_rows,
                worker_count: 1,
                ..WriterConfig::default()
            },
        )
        .map_err(|err| StoreError::Other(err.context("start detail writer")))?;
        let raw_sink: Arc<dyn crate::engine::SampleSink> = Arc::new(writer.handle());
        let sink: Arc<dyn crate::engine::SampleSink> = if let Some(rate) =
            snapshot.template.detail_sample_rate
            && rate < 1.0
        {
            Arc::new(SamplingSink::new(raw_sink, rate))
        } else {
            raw_sink
        };

        let (qps, concurrency) = {
            let conn = self.lock_db();
            let record = get_run(&conn, run_id)?;
            let qps = record
                .current_qps
                .map_or_else(|| opt_u64(snapshot.template.initial_total_qps()), as_u64);
            let concurrency = record
                .current_concurrency
                .map_or_else(
                    || as_u64(snapshot.template.initial_total_concurrency()),
                    as_u64,
                )
                .max(1);
            (qps, concurrency)
        };
        let peak_qps = opt_u64(snapshot.template.effective_total_qps()).max(qps);
        let peak_conc = as_u64(snapshot.template.effective_total_concurrency()).max(concurrency);
        let cancel = CancellationToken::new();
        let traffic = Arc::new(LiveTraffic::new(qps, concurrency));
        let init_shape = snapshot
            .template
            .normalized_traffic_shape()
            .filter(TrafficShapeSpec::is_dynamic);
        let task = Arc::new(RunningTask {
            cancel: cancel.clone(),
            traffic: Arc::clone(&traffic),
            metrics: Arc::clone(&metrics),
            current_qps: AtomicU64::new(qps),
            current_concurrency: AtomicU64::new(concurrency),
            peak_qps: AtomicU64::new(peak_qps),
            peak_concurrency: AtomicU64::new(peak_conc),
            window_index: AtomicI64::new(resume_plan.start_window),
            stop_kind: Mutex::new(StopKind::None),
            cluster_status: Mutex::new(None),
            traffic_shape: Mutex::new(init_shape),
            guard_paused: AtomicBool::new(false),
            ramp_superseded: AtomicBool::new(false),
            startup_ramp_secs: as_u64(snapshot.template.total_ramp_secs()),
            prior_active_elapsed_secs: resume_plan.prior_active_elapsed_ms / 1000,
            processes: 1,
        });
        self.lock_tasks()
            .insert(run_id.to_string(), Arc::clone(&task));
        let shaper_handle = self.spawn_shaper_and_guard(
            run_id.to_string(),
            Arc::clone(&task),
            snapshot.template.guard.clone(),
            1,
        );

        let checkpoint_cancel = cancel.clone();
        let checkpoint_metrics = Arc::clone(&metrics);
        let checkpoint_task = Arc::clone(&task);
        let writer = Arc::new(Mutex::new(Some(writer)));
        let writer_for_cp = Arc::clone(&writer);
        let run_id_cp = run_id.to_string();
        let db_cp = Arc::clone(&self.db);
        let cp_handle = tokio::spawn(async move {
            let mut tick: u64 = 0;
            loop {
                tokio::select! {
                    () = checkpoint_cancel.cancelled() => break,
                    () = tokio::time::sleep(Duration::from_secs(1)) => {}
                }
                let include_timeseries = tick.is_multiple_of(TIMESERIES_CHECKPOINT_TICKS);
                tick = tick.saturating_add(1);
                let writer = Arc::clone(&writer_for_cp);
                let metrics = Arc::clone(&checkpoint_metrics);
                let window_index = checkpoint_task.window_index();
                let db = Arc::clone(&db_cp);
                let run_id = run_id_cp.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    publish_checkpoint(
                        &writer,
                        &metrics,
                        window_index,
                        &db,
                        &run_id,
                        include_timeseries,
                    );
                })
                .await;
                if checkpoint_cancel.is_cancelled() {
                    break;
                }
            }
        });

        let executor: Arc<dyn crate::engine::RequestExecutor> = Arc::new(executor);
        let terminal = self
            .run_window_loop(
                WindowLoop {
                    run_id,
                    snapshot,
                    plan: &plan,
                    task: &task,
                    writer: &writer,
                    executor,
                    sink,
                },
                resume_plan,
                partial_samples,
            )
            .await?;

        cancel.cancel();
        let _ = shaper_handle.await;
        let _ = cp_handle.await;
        {
            let writer_final = Arc::clone(&writer);
            let metrics_final = Arc::clone(&metrics);
            let window_index = task.window_index();
            let db_final = Arc::clone(&self.db);
            let run_id_final = run_id.to_string();
            let _ = tokio::task::spawn_blocking(move || {
                publish_checkpoint(
                    &writer_final,
                    &metrics_final,
                    window_index,
                    &db_final,
                    &run_id_final,
                    true,
                );
            })
            .await;
        }
        close_writer(&writer);
        if terminal == STATUS_FINISHED {
            let drain_cancel = CancellationToken::new();
            self.drain_callbacks(run_id, snapshot, &drain_cancel).await;
        }
        self.lock_tasks().remove(run_id);
        Ok(terminal)
    }

    async fn drain_callbacks(
        &self,
        run_id: &str,
        snapshot: &RunSnapshot,
        cancel: &CancellationToken,
    ) {
        let Some(spec) = snapshot
            .template
            .callbacks
            .as_ref()
            .filter(|c| !c.is_empty())
        else {
            return;
        };
        let expected_samples =
            crate::report::callbacks::load_expected_samples(&self.paths, run_id, &spec.product_ids);
        let expected_ids: std::collections::HashSet<String> =
            expected_samples.into_iter().map(|s| s.request_id).collect();
        let expected_count = expected_ids.len();
        let start_ms = unix_now_ms();
        let since_ms = {
            let conn = self.lock_db();
            let run_started = get_run(&conn, run_id)
                .ok()
                .and_then(|r| r.started_at)
                .unwrap_or(start_ms)
                .saturating_sub(1_000);
            let _ = append_timeline(
                &conn,
                run_id,
                "callback_drain_start",
                Some(serde_json::json!({
                    "endpoint_ids": spec.endpoint_ids,
                    "product_ids": spec.product_ids,
                    "drain_timeout_secs": spec.drain_timeout_secs,
                    "expected_events": expected_count,
                })),
            );
            run_started
        };

        let deadline = tokio::time::Instant::now()
            + Duration::from_secs(spec.drain_timeout_secs.clamp(1, 300));
        let mut unique_acked;
        let mut timed_out = false;

        loop {
            unique_acked = {
                let conn = self.lock_db();
                crate::db::callbacks::count_acked_events(
                    &conn,
                    &spec.endpoint_ids,
                    since_ms,
                    &expected_ids,
                )
                .unwrap_or(0)
            };
            if expected_count == 0 || unique_acked >= expected_count {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                timed_out = true;
                break;
            }
            tokio::select! {
                () = cancel.cancelled() => {
                    timed_out = true;
                    break;
                }
                () = tokio::time::sleep(Duration::from_millis(200)) => {}
            }
        }

        let end_ms = unix_now_ms();
        let elapsed_ms = end_ms.saturating_sub(start_ms).max(0);
        let conn = self.lock_db();
        let _ = append_timeline(
            &conn,
            run_id,
            "callback_drain_done",
            Some(serde_json::json!({
                "expected_events": expected_count,
                "unique_acked": unique_acked,
                "drain_elapsed_ms": elapsed_ms,
                "timed_out": timed_out,
                "drain_end_ms": end_ms,
            })),
        );
    }

    fn prepare_single_resume(
        &self,
        run_id: &str,
        metrics: &Metrics,
        resume_end_ms: Option<i64>,
    ) -> Result<(ClusterResumePlan, u64), StoreError> {
        let Some(fallback_end_ms) = resume_end_ms else {
            return Ok((ClusterResumePlan::default(), 0));
        };
        let restored = restore_resume(&self.paths, run_id, metrics)?;
        let cp_ts = restored.as_ref().map(|(ts, _)| *ts);
        let cp_cnt = restored.as_ref().map(|(_, cnt)| cnt);
        let conn = self.lock_db();
        seal_open_db_windows(&conn, run_id, cp_ts, cp_cnt, fallback_end_ms)?;
        let windows = list_windows(&conn, run_id)?;
        let plan = ClusterResumePlan::from_windows(&windows, fallback_end_ms);
        let samples = windows
            .iter()
            .filter(|w| {
                w["window_index"]
                    .as_i64()
                    .is_some_and(|idx| idx > plan.last_completed_window)
            })
            .filter_map(|w| w["samples"].as_i64())
            .map(as_u64)
            .fold(0_u64, u64::saturating_add);
        Ok((plan, samples))
    }

    async fn run_window_loop(
        &self,
        ctx: WindowLoop<'_>,
        resume_plan: ClusterResumePlan,
        partial_samples: u64,
    ) -> Result<String, StoreError> {
        let mode = {
            let conn = self.lock_db();
            get_run(&conn, ctx.run_id)?.mode == "loop"
        };
        let total_rounds = if mode {
            ctx.snapshot.template.rounds.map(as_u64)
        } else {
            Some(1)
        };
        let remaining_rounds = total_rounds.map(|r| r.saturating_sub(resume_plan.completed_rounds));
        let interval = Duration::from_secs(as_u64(ctx.snapshot.template.loop_interval_secs));
        let startup_curve = RampCurve::from_load_config(&ctx.snapshot.template, 0, 1);
        let mut window_index = resume_plan.start_window;
        let mut session_round = 0_u64;
        let mut run_active_elapsed_ms = resume_plan.prior_active_elapsed_ms;
        let mut terminal = STATUS_FINISHED.to_string();
        loop {
            if ctx.task.cancel.is_cancelled() {
                terminal = terminal_status(ctx.task);
                break;
            }
            if let Some(limit) = remaining_rounds
                && session_round >= limit
            {
                break;
            }
            ctx.task.window_index.store(window_index, Ordering::Relaxed);
            let (round_partial_samples, round_partial_elapsed) = if session_round == 0 {
                (
                    partial_samples,
                    Duration::from_millis(resume_plan.partial_elapsed_ms),
                )
            } else {
                (0, Duration::ZERO)
            };
            let (outcome, window_elapsed_ms) = self
                .run_one_window(
                    &ctx,
                    window_index,
                    round_partial_samples,
                    round_partial_elapsed,
                    &startup_curve,
                    Duration::from_millis(run_active_elapsed_ms),
                )
                .await?;
            run_active_elapsed_ms = run_active_elapsed_ms.saturating_add(window_elapsed_ms);
            match outcome {
                WindowOutcome::Interrupted => {
                    terminal = STATUS_INTERRUPTED.to_string();
                    break;
                }
                WindowOutcome::Completed => {}
            }
            window_index = window_index.saturating_add(1);
            session_round = session_round.saturating_add(1);
            if ctx.task.cancel.is_cancelled() {
                terminal = terminal_status(ctx.task);
                break;
            }
            if let Some(limit) = remaining_rounds
                && session_round >= limit
            {
                break;
            }
            if !interval.is_zero() {
                tokio::select! {
                    () = ctx.task.cancel.cancelled() => {
                        terminal = terminal_status(ctx.task);
                        break;
                    }
                    () = tokio::time::sleep(interval) => {}
                }
            }
        }
        Ok(terminal)
    }

    async fn run_one_window(
        &self,
        ctx: &WindowLoop<'_>,
        window_index: i64,
        partial_samples: u64,
        partial_elapsed: Duration,
        startup_curve: &RampCurve,
        prior_active_elapsed: Duration,
    ) -> Result<(WindowOutcome, u64), StoreError> {
        let started_at = unix_now_ms();
        let before = ctx.task.metrics.counters();
        open_window(&self.lock_db(), ctx.run_id, window_index, started_at)?;
        let config = window_config(
            ctx.snapshot,
            ctx.plan,
            ctx.task,
            partial_samples,
            partial_elapsed,
            startup_curve,
            prior_active_elapsed,
        );
        let handle = EngineHandle::start_with(
            config,
            Arc::clone(&ctx.executor),
            Arc::clone(&ctx.sink),
            Arc::clone(&ctx.task.traffic),
            Arc::clone(&ctx.task.metrics),
            ctx.task.cancel.child_token(),
        );
        let join_res = handle.join().await;
        let completed = join_res.is_ok() && !ctx.task.cancel.is_cancelled();
        let after = ctx.task.metrics.counters();
        let ended_at = unix_now_ms();
        let window_elapsed_ms =
            u64::try_from(ended_at.saturating_sub(started_at).max(0)).unwrap_or(0);
        {
            let conn = self.lock_db();
            write_window(
                &conn,
                &WindowRecord {
                    run_id: ctx.run_id,
                    window_index,
                    started_at,
                    ended_at,
                    samples: delta(after.samples, before.samples),
                    success: delta(after.success, before.success),
                    failure: delta(after.failure, before.failure),
                    expected: delta(after.expected, before.expected),
                    dropped: delta(after.dropped_details, before.dropped_details),
                    bytes: delta(after.bytes, before.bytes),
                    missed_sends: delta(after.missed_sends, before.missed_sends),
                    completed,
                },
                &ctx.task.metrics,
            )?;
            append_timeline(
                &conn,
                ctx.run_id,
                "window",
                Some(serde_json::json!({
                    "window_index": window_index,
                    "missed_sends": delta(after.missed_sends, before.missed_sends),
                })),
            )?;
        }
        {
            let writer = Arc::clone(ctx.writer);
            let metrics = Arc::clone(&ctx.task.metrics);
            let db = Arc::clone(&self.db);
            let run_id = ctx.run_id.to_string();
            let _ = tokio::task::spawn_blocking(move || {
                publish_checkpoint(&writer, &metrics, window_index, &db, &run_id, true);
            })
            .await;
        }
        ctx.task.metrics.reset_window_histogram();
        if let Err(err) = join_res {
            warn!(run_id = ctx.run_id, error = %err, "engine window join failed");
            return Ok((WindowOutcome::Interrupted, window_elapsed_ms));
        }
        Ok((WindowOutcome::Completed, window_elapsed_ms))
    }

    #[allow(clippy::too_many_lines)]
    fn spawn_shaper_and_guard(
        &self,
        run_id: String,
        task: Arc<RunningTask>,
        guard: Option<SafetyGuardSpec>,
        processes: u32,
    ) -> tokio::task::JoinHandle<()> {
        let supervisor = self.clone();
        let active_guard = guard.filter(|g| !g.is_empty());
        tokio::spawn(async move {
            let mut last_adjust = tokio::time::Instant::now();
            let mut tick_count: u64 = 0;
            let mut active_elapsed_secs: u64 = task.prior_active_elapsed_secs;
            let mut ramp_handed_off =
                task.startup_ramp_secs == 0 || active_elapsed_secs >= task.startup_ramp_secs;
            loop {
                tokio::select! {
                    () = task.cancel.cancelled() => break,
                    () = tokio::time::sleep(Duration::from_secs(1)) => {}
                }
                if task.cancel.is_cancelled() {
                    break;
                }
                tick_count = tick_count.saturating_add(1);

                // 1. Dynamic traffic shaper (random_step / random_walk):
                // Wait until run-level startup ramp finishes (or is superseded by a manual patch).
                if !task.guard_paused.load(Ordering::Relaxed) {
                    active_elapsed_secs = active_elapsed_secs.saturating_add(1);
                    let ramp_done = task.ramp_superseded.load(Ordering::Relaxed)
                        || active_elapsed_secs >= task.startup_ramp_secs;
                    if ramp_done {
                        if !ramp_handed_off {
                            ramp_handed_off = true;
                            last_adjust = tokio::time::Instant::now();
                        }
                        let shape = task
                            .traffic_shape
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .clone();
                        if let Some(shape) = shape.filter(TrafficShapeSpec::is_dynamic) {
                            let interval =
                                Duration::from_secs(as_u64(shape.adjust_interval_secs).max(1));
                            if last_adjust.elapsed() >= interval {
                                last_adjust = tokio::time::Instant::now();
                                let cur_qps = task.current_qps();
                                let cur_conc = task.current_concurrency();
                                let (next_qps, next_conc) =
                                    draw_next_traffic(&shape, cur_qps, cur_conc);
                                if next_qps != cur_qps || next_conc != cur_conc {
                                    task.traffic.apply_immediate(next_qps, next_conc, false);
                                    task.current_qps.store(next_qps, Ordering::Relaxed);
                                    task.current_concurrency.store(next_conc, Ordering::Relaxed);
                                    let conn = supervisor.lock_db();
                                    let qps_i = i64::try_from(next_qps).ok();
                                    let conc_i = i64::try_from(next_conc).unwrap_or(i64::MAX);
                                    let _ = set_current_traffic(&conn, &run_id, qps_i, conc_i);
                                }
                            }
                        }
                    }
                }

                // 2. Safety guard check every 2 seconds (covers both warmup/ramp and measured traffic).
                if tick_count.is_multiple_of(2)
                    && !task.guard_paused.load(Ordering::Relaxed)
                    && let Some(spec) = active_guard.as_ref()
                {
                    let slots = if processes > 1 {
                        let snaps = crate::engine::load_live_snapshots(
                            &supervisor.paths,
                            &run_id,
                            processes,
                        );
                        crate::engine::merge_live(&snaps, 60_000_000)
                            .map_or_else(|_| Vec::new(), |m| m.timeseries)
                    } else {
                        task.metrics.timeseries_slots()
                    };
                    if let Some(reason) = evaluate_safety_guard(spec, &slots) {
                        warn!(run_id = %run_id, reason = %reason, action = %spec.action, "safety guard triggered");
                        if spec.action.trim() == GUARD_ACTION_STOP {
                            {
                                let conn = supervisor.lock_db();
                                let _ = append_timeline(
                                    &conn,
                                    &run_id,
                                    "guard_stopped",
                                    Some(serde_json::json!({ "reason": reason })),
                                );
                            }
                            let _ = supervisor.request_stop(&run_id, StopKind::User);
                            break;
                        }
                        task.guard_paused.store(true, Ordering::Relaxed);
                        task.traffic.apply_immediate(
                            task.current_qps(),
                            task.current_concurrency(),
                            true,
                        );
                        let conn = supervisor.lock_db();
                        let _ = set_control_paused(&conn, &run_id, true, 0);
                        let _ = append_timeline(
                            &conn,
                            &run_id,
                            "guard_paused",
                            Some(serde_json::json!({ "reason": reason })),
                        );
                    }
                }
            }
        })
    }

    async fn finish_run(&self, run_id: &str, status: &str, error: Option<&str>) {
        self.lock_tasks().remove(run_id);
        let record = {
            let conn = self.lock_db();
            if let Err(err) = set_status(&conn, run_id, status, error, true) {
                error!(run_id, error = %err, "failed to persist final run status");
            }
            if let Err(err) = append_timeline(
                &conn,
                run_id,
                "end",
                Some(serde_json::json!({ "status": status, "error": error })),
            ) {
                error!(run_id, error = %err, "failed to append end timeline event");
            }
            info!(run_id, status, "run finished");
            get_run(&conn, run_id).ok()
        };
        if let Some(record) = record {
            let paths = self.paths.clone();
            let run_id_owned = run_id.to_string();
            let _ = tokio::task::spawn_blocking(move || {
                if let Err(err) = crate::db::janitor::apply_for_run(&paths, &record) {
                    warn!(run_id = %run_id_owned, error = %err, "detail retention at end of run failed");
                }
            })
            .await;
        }
    }
}

fn terminal_status(task: &RunningTask) -> String {
    match *task
        .stop_kind
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
    {
        StopKind::User => STATUS_STOPPED.to_string(),
        StopKind::Signal | StopKind::None => STATUS_INTERRUPTED.to_string(),
    }
}

fn resolve_mode(mode: Option<&str>, loop_enabled: bool) -> Result<&'static str, StoreError> {
    match mode.map(str::trim) {
        None => Ok(if loop_enabled { "loop" } else { "once" }),
        Some("once") => Ok("once"),
        Some("loop") => Ok("loop"),
        Some(other) => Err(StoreError::invalid(format!(
            "mode must be once or loop, got {other}"
        ))),
    }
}

fn stop_kind_name(kind: StopKind) -> &'static str {
    match kind {
        StopKind::None => "none",
        StopKind::User => "user",
        StopKind::Signal => "signal",
    }
}

fn opt_u64(value: Option<i64>) -> u64 {
    value
        .and_then(|v| u64::try_from(v.max(0)).ok())
        .unwrap_or(0)
}

fn as_u64(value: i64) -> u64 {
    u64::try_from(value.max(0)).unwrap_or(0)
}

fn secs_to_micros(secs: i64) -> u64 {
    as_u64(secs).saturating_mul(1_000_000).max(2)
}

fn delta(after: u64, before: u64) -> i64 {
    i64::try_from(after.saturating_sub(before)).unwrap_or(i64::MAX)
}

/// Build an [`ExecutePlan`] from a [`RunSnapshot`] (shared by single-process and worker processes).
#[must_use]
pub fn build_plan_from_snapshot(snapshot: &RunSnapshot) -> ExecutePlan {
    let products = snapshot
        .target
        .requests
        .iter()
        .map(|req| Weighted {
            weight: as_u64(req.weight).max(1),
            value: ProductChoice {
                request_key: req.id.clone(),
                product_id: req.sample_product_id(),
                product_name: Some(req.name.clone()),
            },
        })
        .collect();
    let tenants = snapshot
        .target
        .tenants
        .iter()
        .map(|tenant| Weighted {
            weight: as_u64(tenant.weight).max(1),
            value: TenantChoice {
                name: tenant.name.trim().to_string(),
            },
        })
        .collect();
    ExecutePlan::new(
        products,
        tenants,
        snapshot.template.expected_reasons.clone(),
        SelectionMode::from_opt_str(snapshot.template.request_selection.as_deref()),
        SelectionMode::from_opt_str(snapshot.template.tenant_selection.as_deref()),
    )
}

fn draw_value(
    lo: u64,
    hi: u64,
    current: u64,
    walk: bool,
    max_step_pct: i64,
    spike_prob: f64,
) -> u64 {
    if hi <= lo {
        return lo;
    }
    let mut rng = rand::rng();
    let span = hi - lo;
    if spike_prob > 0.0 && rng.random::<f64>() < spike_prob {
        let spike_lo = hi.saturating_sub((span / 5).max(1));
        return rng.random_range(spike_lo..=hi);
    }
    if walk {
        let pct = as_u64(max_step_pct).clamp(1, 100);
        let step = ((span.saturating_mul(pct)) / 100).max(1);
        let win_lo = current.saturating_sub(step).max(lo);
        let win_hi = current.saturating_add(step).min(hi);
        rng.random_range(win_lo..=win_hi)
    } else {
        rng.random_range(lo..=hi)
    }
}

fn draw_next_traffic(shape: &TrafficShapeSpec, cur_qps: u64, cur_conc: u64) -> (u64, u64) {
    let walk = shape.mode.trim() == TRAFFIC_MODE_RANDOM_WALK;
    let next_qps = match (shape.qps_min, shape.qps_max) {
        (Some(lo), Some(hi)) => draw_value(
            as_u64(lo).max(1),
            as_u64(hi).max(1),
            cur_qps.max(1),
            walk,
            shape.max_step_pct,
            shape.spike_prob,
        ),
        _ => cur_qps,
    };
    let next_conc = match (shape.concurrency_min, shape.concurrency_max) {
        (Some(lo), Some(hi)) => draw_value(
            as_u64(lo).max(1),
            as_u64(hi).max(1),
            cur_conc.max(1),
            walk,
            shape.max_step_pct,
            shape.spike_prob,
        ),
        _ => cur_conc,
    };
    (next_qps, next_conc.max(1))
}

#[allow(clippy::cast_precision_loss)]
fn evaluate_safety_guard(
    spec: &SafetyGuardSpec,
    slots: &[crate::engine::RingSlot],
) -> Option<String> {
    let now_sec = u64::try_from((unix_now_ms() / 1000).max(0)).unwrap_or(0);
    let cutoff = now_sec.saturating_sub(as_u64(spec.window_secs));
    let mut samples: u64 = 0;
    let mut failures: u64 = 0;
    let mut matched_status: u64 = 0;
    for slot in slots {
        if slot.unix_sec < cutoff {
            continue;
        }
        samples = samples
            .saturating_add(slot.samples)
            .saturating_add(slot.warmup_samples);
        failures = failures
            .saturating_add(slot.failure)
            .saturating_add(slot.warmup_failure);
        if !spec.stop_on_statuses.is_empty() {
            for &code in &spec.stop_on_statuses {
                if let Some(&cnt) = slot.status_counts.get(&code) {
                    matched_status = matched_status.saturating_add(cnt);
                }
            }
        }
    }
    if !spec.stop_on_statuses.is_empty() && matched_status >= as_u64(spec.status_threshold) {
        return Some(format!(
            "matched HTTP statuses {:?} count {} >= threshold {} in last {}s",
            spec.stop_on_statuses, matched_status, spec.status_threshold, spec.window_secs
        ));
    }
    if let Some(max_err) = spec.max_error_rate
        && samples >= as_u64(spec.min_samples)
        && samples > 0
    {
        let err_rate = (failures as f64) / (samples as f64);
        if err_rate > max_err {
            return Some(format!(
                "rolling error rate {:.2}% ({failures}/{samples}) > {:.2}% in last {}s",
                err_rate * 100.0,
                max_err * 100.0,
                spec.window_secs
            ));
        }
    }
    None
}

fn think_time_range(template: &crate::db::profiles::LoadConfig) -> Option<(u64, u64)> {
    let shape = template.traffic_shape.as_ref()?;
    match (shape.think_time_min_ms, shape.think_time_max_ms) {
        (Some(lo), Some(hi)) => Some((as_u64(lo), as_u64(hi))),
        (Some(lo), None) => Some((as_u64(lo), as_u64(lo))),
        (None, Some(hi)) => Some((0, as_u64(hi))),
        (None, None) => None,
    }
}

fn window_config(
    snapshot: &RunSnapshot,
    plan: &Arc<ExecutePlan>,
    task: &RunningTask,
    partial_samples: u64,
    partial_elapsed: Duration,
    startup_curve: &RampCurve,
    prior_active_elapsed: Duration,
) -> EngineConfig {
    let template = &snapshot.template;
    let model = if template.model == "closed_loop" {
        EngineModel::ClosedLoop
    } else {
        EngineModel::OpenLoop
    };
    let arrival =
        ArrivalMode::from_opt_str(template.traffic_shape.as_ref().map(|s| s.arrival.as_str()));
    EngineConfig {
        model,
        qps: Some(task.current_qps()),
        concurrency: task.current_concurrency(),
        requests: template
            .requests
            .map(|r| as_u64(r).saturating_sub(partial_samples)),
        duration: template
            .duration_secs
            .filter(|secs| *secs > 0)
            .map(|secs| Duration::from_secs(as_u64(secs)).saturating_sub(partial_elapsed)),
        warmup: Duration::from_secs(as_u64(template.warmup_secs)).saturating_sub(partial_elapsed),
        ramp: Duration::ZERO,
        ramp_curve: (!startup_curve.is_empty()).then(|| startup_curve.clone()),
        prior_active_elapsed,
        worker_index: 0,
        worker_count: 1,
        timeout: Duration::from_secs(as_u64(template.timeout_secs).max(1)),
        arrival,
        think_time_ms: think_time_range(template),
        plan: Arc::clone(plan),
    }
}

fn restore_resume(
    paths: &DataPaths,
    run_id: &str,
    metrics: &Metrics,
) -> Result<Option<(i64, CounterSnapshot)>, StoreError> {
    let conn = open_worker_connection(paths, run_id, 0).map_err(StoreError::Other)?;
    let imported = import_pending_dir(&conn, paths, run_id, 0).map_err(StoreError::Other)?;
    if imported > 0 {
        info!(run_id, imported, "imported pending dump samples");
    }
    let mut restored = None;
    if let Some(checkpoint) = latest_worker_checkpoint(&conn)? {
        if let Ok(mut snapshot) = serde_json::from_str::<CounterSnapshot>(&checkpoint.counters_json)
        {
            snapshot.in_flight = 0;
            metrics.restore_counters(snapshot);
            restored = Some((checkpoint.ts, snapshot));
        }
        if let Some(blob) = checkpoint.histogram_blob.as_deref()
            && !blob.is_empty()
        {
            metrics
                .restore_histogram(blob)
                .map_err(|err| StoreError::Other(err.context("restore histogram")))?;
        }
        if let Some(raw_ts) = checkpoint.timeseries_json.as_deref()
            && let Ok(slots) = serde_json::from_str::<Vec<crate::engine::RingSlot>>(raw_ts)
        {
            metrics.restore_timeseries(&slots);
        }
    }
    drop(conn);
    Ok(restored)
}

fn publish_checkpoint(
    writer: &Mutex<Option<DetailWriter>>,
    metrics: &Metrics,
    window_index: i64,
    db: &Mutex<Connection>,
    run_id: &str,
    include_timeseries: bool,
) {
    let blob = metrics.histogram_blob().ok();
    let counters = metrics.counters();
    let counters_json = serde_json::to_string(&counters).unwrap_or_else(|_| "{}".into());
    let timeseries_json = if include_timeseries {
        serde_json::to_string(&metrics.timeseries_slots()).ok()
    } else {
        None
    };
    if let Some(writer) = writer
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
    {
        writer.publish_checkpoint(CheckpointUpdate {
            window_index: Some(window_index),
            counters_json: counters_json.clone(),
            histogram_blob: blob.clone(),
            timeseries_json: timeseries_json.clone(),
        });
    }
    let ts = unix_now_ms();
    let conn = db.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _ = conn.execute(
        "INSERT INTO run_checkpoints (run_id, worker_index, ts, window_index, counters_json, histogram_blob, timeseries_json)
         VALUES (?1, 0, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(run_id, worker_index) DO UPDATE SET
            ts = excluded.ts,
            window_index = excluded.window_index,
            counters_json = excluded.counters_json,
            histogram_blob = excluded.histogram_blob,
            timeseries_json = COALESCE(excluded.timeseries_json, run_checkpoints.timeseries_json)",
        rusqlite::params![run_id, ts, window_index, counters_json, blob, timeseries_json],
    );
}

fn close_writer(writer: &Mutex<Option<DetailWriter>>) {
    if let Some(writer) = writer
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take()
        && let Err(err) = writer.close()
    {
        warn!(error = %err, "detail writer close reported an error");
    }
}
