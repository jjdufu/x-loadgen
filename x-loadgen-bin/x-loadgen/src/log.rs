//! Rotating, gzip-compressed process logs under `<data-dir>/logs/`.

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use flate2::Compression;
use flate2::write::GzEncoder;
use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt;
use tracing_subscriber::prelude::*;

use crate::db::{DEFAULT_LOG_RETAIN_HOURS, DEFAULT_LOG_ROTATE_HOURS, DataPaths};

const LOG_BUF_BYTES: usize = 64 * 1024;
const COPY_BUF_BYTES: usize = 64 * 1024;
const SECS_PER_HOUR: u64 = 3_600;
const SECS_PER_DAY: u64 = 86_400;
const TEMP_GZ_SUFFIX: &str = ".gz.tmp";
const BATCH_ROTATE_CHECK_LIMIT: usize = 256;

#[derive(Debug)]
struct LogPolicyState {
    rotate_secs: AtomicU64,
    retain_hours: AtomicU64,
}

impl LogPolicyState {
    fn new(rotate_secs: u64, retain_hours: u64) -> Self {
        Self {
            rotate_secs: AtomicU64::new(rotate_secs.max(1)),
            retain_hours: AtomicU64::new(retain_hours.max(1)),
        }
    }

    fn rotate_duration(&self) -> Duration {
        Duration::from_secs(self.rotate_secs.load(Ordering::Relaxed).max(1))
    }

    fn retain_hours(&self) -> u64 {
        self.retain_hours.load(Ordering::Relaxed).max(1)
    }

    fn update_hours(&self, rotate_hours: u64, retain_hours: u64) {
        let secs = rotate_hours.max(1).saturating_mul(SECS_PER_HOUR);
        self.rotate_secs.store(secs, Ordering::Relaxed);
        self.retain_hours
            .store(retain_hours.max(1), Ordering::Relaxed);
    }
}

enum WriterCmd {
    Bytes(Vec<u8>),
    PolicyUpdated,
    Shutdown,
}

enum CompressCmd {
    Archive(PathBuf),
    Sweep,
    Shutdown,
}

struct ActiveLogControl {
    policy: Arc<LogPolicyState>,
    tx: Sender<WriterCmd>,
}

static ACTIVE_CONTROL: OnceLock<Mutex<Option<ActiveLogControl>>> = OnceLock::new();

fn active_control_slot() -> &'static Mutex<Option<ActiveLogControl>> {
    ACTIVE_CONTROL.get_or_init(|| Mutex::new(None))
}

/// Guard keeping the non-blocking tracing worker and rotating gzip threads alive.
///
/// Dropping this guard flushes queued log bytes and waits for active gzip compression to finish.
pub struct LogGuard {
    non_blocking_guard: Option<WorkerGuard>,
    writer_tx: Option<Sender<WriterCmd>>,
    writer_handle: Option<JoinHandle<()>>,
    compress_handle: Option<JoinHandle<()>>,
}

impl Drop for LogGuard {
    fn drop(&mut self) {
        // Drop tracing_appender's non-blocking guard first so all buffered log events
        // are flushed into our channel before sending Shutdown.
        drop(self.non_blocking_guard.take());
        if let Some(tx) = self.writer_tx.take() {
            let _ = tx.send(WriterCmd::Shutdown);
        }
        if let Some(handle) = self.writer_handle.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.compress_handle.take() {
            let _ = handle.join();
        }
    }
}

struct ChannelWriter {
    tx: Sender<WriterCmd>,
}

impl Write for ChannelWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if !buf.is_empty() {
            let _ = self.tx.send(WriterCmd::Bytes(buf.to_vec()));
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Start a rotating+gzip file appender and a tracing subscriber with default policy (`1h` / `3h`).
///
/// # Errors
///
/// Returns an error if the logs directory cannot be created or log threads cannot start.
pub fn init(paths: &DataPaths, prefix: &str) -> Result<LogGuard> {
    init_with_policy(
        paths,
        prefix,
        DEFAULT_LOG_ROTATE_HOURS,
        DEFAULT_LOG_RETAIN_HOURS,
    )
}

/// Start a rotating+gzip file appender and a tracing subscriber with explicit hours policy.
///
/// # Errors
///
/// Returns an error if the logs directory cannot be created or log threads cannot start.
pub fn init_with_policy(
    paths: &DataPaths,
    prefix: &str,
    rotate_hours: u64,
    retain_hours: u64,
) -> Result<LogGuard> {
    let rotate_secs = rotate_hours.max(1).saturating_mul(SECS_PER_HOUR);
    init_with_interval_secs(paths, prefix, rotate_secs, retain_hours, true)
}

fn init_with_interval_secs(
    paths: &DataPaths,
    prefix: &str,
    rotate_secs: u64,
    retain_hours: u64,
    install_subscriber: bool,
) -> Result<LogGuard> {
    let dir = paths.logs_dir();
    fs::create_dir_all(&dir).with_context(|| format!("create logs directory {}", dir.display()))?;
    chmod_dir(&dir);

    let active_name = format!("{prefix}.log");
    let active_path = dir.join(&active_name);
    let file = open_append_file(&active_path)
        .with_context(|| format!("open log file {}", active_path.display()))?;
    let has_initial_data = file.metadata().is_ok_and(|m| m.len() > 0);

    let policy = Arc::new(LogPolicyState::new(rotate_secs, retain_hours));
    let (compress_tx, compress_rx) = mpsc::channel::<CompressCmd>();
    let compress_dir = dir.clone();
    let compress_prefix = prefix.to_string();
    let compress_policy = Arc::clone(&policy);
    let compress_handle = std::thread::Builder::new()
        .name(format!("xlg-gz-{prefix}"))
        .spawn(move || {
            run_compress_worker(
                &compress_dir,
                &compress_prefix,
                &compress_policy,
                &compress_rx,
            );
        })
        .context("spawn log compressor thread")?;

    let (writer_tx, writer_rx) = mpsc::channel::<WriterCmd>();
    let writer_policy = Arc::clone(&policy);
    let writer_prefix = prefix.to_string();
    let writer_handle = std::thread::Builder::new()
        .name(format!("xlg-log-{prefix}"))
        .spawn(move || {
            let mut ctx = WriterLoopCtx {
                logs_dir: dir,
                prefix: writer_prefix,
                active_path,
                writer: Some(BufWriter::with_capacity(LOG_BUF_BYTES, file)),
                has_written: has_initial_data,
                window_start: Instant::now(),
                policy: writer_policy,
                compress_tx,
            };
            ctx.run(&writer_rx);
        })
        .context("spawn log writer thread")?;

    if install_subscriber {
        let mut slot = active_control_slot()
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *slot = Some(ActiveLogControl {
            policy: Arc::clone(&policy),
            tx: writer_tx.clone(),
        });
    }

    let channel_writer = ChannelWriter {
        tx: writer_tx.clone(),
    };
    let (non_blocking_writer, nb_guard) = tracing_appender::non_blocking(channel_writer);
    if install_subscriber {
        let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
        let subscriber = tracing_subscriber::registry().with(filter).with(
            fmt::layer()
                .with_ansi(false)
                .with_writer(non_blocking_writer),
        );
        // Tests and a second init (should not happen) must not panic.
        let _ = tracing::subscriber::set_global_default(subscriber);
    }

    Ok(LogGuard {
        non_blocking_guard: Some(nb_guard),
        writer_tx: Some(writer_tx),
        writer_handle: Some(writer_handle),
        compress_handle: Some(compress_handle),
    })
}

/// Dynamically update the active process's log rotation interval and retention hours.
pub fn update_policy(rotate_hours: u64, retain_hours: u64) {
    let slot = active_control_slot()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if let Some(ctrl) = slot.as_ref() {
        ctrl.policy.update_hours(rotate_hours, retain_hours);
        let _ = ctrl.tx.send(WriterCmd::PolicyUpdated);
    }
}

/// Sweep `<data-dir>/logs/`:
/// - Remove leftover `.gz.tmp` files.
/// - Compress finished worker logs (`run-<id>-wNN.spawn.log` and `run-<id>-wNN.log`)
///   for runs NOT in `active_run_ids`.
/// - Remove `*.log.gz` archives older than `retain_hours`.
pub fn sweep_logs<S: std::hash::BuildHasher>(
    paths: &DataPaths,
    retain_hours: u64,
    active_run_ids: &HashSet<String, S>,
) {
    let logs_dir = paths.logs_dir();
    let Ok(entries) = fs::read_dir(&logs_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.ends_with(TEMP_GZ_SUFFIX) {
            let _ = fs::remove_file(&path);
            continue;
        }
        if let Some(run_id) = extract_run_id_from_log_name(name)
            && !active_run_ids.contains(run_id)
            && (name.ends_with(".spawn.log")
                || Path::new(name)
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("log")))
        {
            let _ = compress_file_to_gz(&path);
        }
    }
    cleanup_expired_gz_all(&logs_dir, retain_hours);
}

/// Log file prefix for a worker process (`run-<id>-wNN`).
#[must_use]
pub fn worker_prefix(run_id: &str, worker_index: u32) -> String {
    format!("run-{run_id}-w{worker_index:02}")
}

/// Log file prefix for the `serve` process.
#[must_use]
pub fn serve_prefix() -> &'static str {
    "serve"
}

fn extract_run_id_from_log_name(name: &str) -> Option<&str> {
    let rest = name.strip_prefix("run-")?;
    let idx = rest.rfind("-w")?;
    let run_id = rest.get(..idx)?;
    if run_id.is_empty() {
        return None;
    }
    Some(run_id)
}

fn open_append_file(path: &Path) -> io::Result<File> {
    OpenOptions::new().create(true).append(true).open(path)
}

struct WriterLoopCtx {
    logs_dir: PathBuf,
    prefix: String,
    active_path: PathBuf,
    writer: Option<BufWriter<File>>,
    has_written: bool,
    window_start: Instant,
    policy: Arc<LogPolicyState>,
    compress_tx: Sender<CompressCmd>,
}

impl WriterLoopCtx {
    fn run(&mut self, rx: &Receiver<WriterCmd>) {
        loop {
            let rotate_dur = self.policy.rotate_duration();
            let elapsed = self.window_start.elapsed();
            if elapsed >= rotate_dur {
                self.maybe_rotate();
                continue;
            }
            let remaining = rotate_dur.saturating_sub(elapsed);
            match rx.recv_timeout(remaining) {
                Ok(WriterCmd::Bytes(first)) => {
                    if self.handle_bytes_batch(&first, rx) {
                        break;
                    }
                }
                Ok(WriterCmd::PolicyUpdated) => {
                    let _ = self.compress_tx.send(CompressCmd::Sweep);
                    if self.window_start.elapsed() >= self.policy.rotate_duration() {
                        self.maybe_rotate();
                    }
                }
                Ok(WriterCmd::Shutdown) | Err(RecvTimeoutError::Disconnected) => {
                    self.drain_remaining(rx);
                    break;
                }
                Err(RecvTimeoutError::Timeout) => {
                    self.maybe_rotate();
                }
            }
        }
        self.flush_active();
        let _ = self.compress_tx.send(CompressCmd::Shutdown);
    }

    fn handle_bytes_batch(&mut self, first: &[u8], rx: &Receiver<WriterCmd>) -> bool {
        self.write_bytes(first);
        let mut count = 1_usize;
        let mut shutdown = false;
        while count < BATCH_ROTATE_CHECK_LIMIT {
            match rx.try_recv() {
                Ok(WriterCmd::Bytes(chunk)) => {
                    self.write_bytes(&chunk);
                    count = count.saturating_add(1);
                }
                Ok(WriterCmd::PolicyUpdated) => {
                    let _ = self.compress_tx.send(CompressCmd::Sweep);
                }
                Ok(WriterCmd::Shutdown) => {
                    shutdown = true;
                    break;
                }
                Err(_) => break,
            }
        }
        self.flush_active();
        if shutdown {
            self.drain_remaining(rx);
            return true;
        }
        if self.window_start.elapsed() >= self.policy.rotate_duration() {
            self.maybe_rotate();
        }
        false
    }

    fn drain_remaining(&mut self, rx: &Receiver<WriterCmd>) {
        while let Ok(cmd) = rx.try_recv() {
            if let WriterCmd::Bytes(chunk) = cmd {
                self.write_bytes(&chunk);
            }
        }
        self.flush_active();
    }

    fn write_bytes(&mut self, bytes: &[u8]) {
        if let Some(writer) = &mut self.writer {
            let _ = writer.write_all(bytes);
            self.has_written = true;
        }
    }

    fn flush_active(&mut self) {
        if let Some(writer) = &mut self.writer {
            let _ = writer.flush();
        }
    }

    fn maybe_rotate(&mut self) {
        self.window_start = Instant::now();
        if !self.has_written {
            let _ = self.compress_tx.send(CompressCmd::Sweep);
            return;
        }
        self.flush_active();
        let has_bytes = fs::metadata(&self.active_path).is_ok_and(|m| m.len() > 0);
        if !has_bytes {
            self.has_written = false;
            let _ = self.compress_tx.send(CompressCmd::Sweep);
            return;
        }

        drop(self.writer.take());
        let archive_path = next_archive_path(&self.logs_dir, &self.prefix);
        let renamed = fs::rename(&self.active_path, &archive_path).is_ok();
        if let Ok(fresh) = open_append_file(&self.active_path) {
            self.writer = Some(BufWriter::with_capacity(LOG_BUF_BYTES, fresh));
        }
        if renamed {
            self.has_written = false;
            let _ = self.compress_tx.send(CompressCmd::Archive(archive_path));
        } else {
            let _ = self.compress_tx.send(CompressCmd::Sweep);
        }
    }
}

fn run_compress_worker(
    logs_dir: &Path,
    prefix: &str,
    policy: &Arc<LogPolicyState>,
    rx: &Receiver<CompressCmd>,
) {
    recover_prefix_archives(logs_dir, prefix);
    cleanup_expired_gz_prefix(logs_dir, prefix, policy.retain_hours());
    while let Ok(cmd) = rx.recv() {
        match cmd {
            CompressCmd::Archive(path) => {
                let _ = compress_file_to_gz(&path);
                cleanup_expired_gz_prefix(logs_dir, prefix, policy.retain_hours());
            }
            CompressCmd::Sweep => {
                cleanup_expired_gz_prefix(logs_dir, prefix, policy.retain_hours());
            }
            CompressCmd::Shutdown => break,
        }
    }
}

fn recover_prefix_archives(logs_dir: &Path, prefix: &str) {
    let active_name = format!("{prefix}.log");
    let dot_prefix = format!("{prefix}.");
    let Ok(entries) = fs::read_dir(logs_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !name.starts_with(&dot_prefix) {
            continue;
        }
        if name.ends_with(TEMP_GZ_SUFFIX) {
            let _ = fs::remove_file(&path);
        } else if name != active_name
            && Path::new(name)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("log"))
            && !name.ends_with(".spawn.log")
        {
            let _ = compress_file_to_gz(&path);
        }
    }
}

fn cleanup_expired_gz_prefix(logs_dir: &Path, prefix: &str, retain_hours: u64) {
    let dot_prefix = format!("{prefix}.");
    cleanup_expired_gz_matching(logs_dir, retain_hours, |name| {
        name.starts_with(&dot_prefix) && name.ends_with(".log.gz")
    });
}

fn cleanup_expired_gz_all(logs_dir: &Path, retain_hours: u64) {
    cleanup_expired_gz_matching(logs_dir, retain_hours, |name| name.ends_with(".log.gz"));
}

fn cleanup_expired_gz_matching<F>(logs_dir: &Path, retain_hours: u64, predicate: F)
where
    F: Fn(&str) -> bool,
{
    let cutoff_secs = retain_hours.max(1).saturating_mul(SECS_PER_HOUR);
    let Some(cutoff) = SystemTime::now().checked_sub(Duration::from_secs(cutoff_secs)) else {
        return;
    };
    let Ok(entries) = fs::read_dir(logs_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !predicate(name) {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let Ok(modified) = meta.modified() else {
            continue;
        };
        if modified < cutoff {
            let _ = fs::remove_file(&path);
        }
    }
}

fn compress_file_to_gz(src_path: &Path) -> io::Result<PathBuf> {
    let meta = fs::metadata(src_path)?;
    if meta.len() == 0 {
        let _ = fs::remove_file(src_path);
        return Ok(PathBuf::new());
    }
    let gz_path = with_appended_ext(src_path, ".gz");
    let tmp_path = with_appended_ext(src_path, TEMP_GZ_SUFFIX);

    let res = stream_gzip(src_path, &tmp_path);
    if let Err(err) = res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    fs::rename(&tmp_path, &gz_path)?;
    let _ = fs::remove_file(src_path);
    Ok(gz_path)
}

fn stream_gzip(src_path: &Path, tmp_path: &Path) -> io::Result<()> {
    let mut reader = BufReader::with_capacity(COPY_BUF_BYTES, File::open(src_path)?);
    let tmp_file = File::create(tmp_path)?;
    let mut encoder = GzEncoder::new(
        BufWriter::with_capacity(COPY_BUF_BYTES, tmp_file),
        Compression::default(),
    );
    let mut buf = vec![0_u8; COPY_BUF_BYTES];
    loop {
        let read_n = reader.read(&mut buf)?;
        if read_n == 0 {
            break;
        }
        encoder.write_all(&buf[..read_n])?;
    }
    let mut inner = encoder.finish()?;
    inner.flush()?;
    inner.get_ref().sync_all()
}

fn with_appended_ext(path: &Path, suffix: &str) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

fn next_archive_path(logs_dir: &Path, prefix: &str) -> PathBuf {
    let stamp = format_utc_stamp(SystemTime::now());
    let base = logs_dir.join(format!("{prefix}.{stamp}.log"));
    if !base.exists() {
        return base;
    }
    for seq in 1_u32..=9_999 {
        let candidate = logs_dir.join(format!("{prefix}.{stamp}.{seq}.log"));
        if !candidate.exists() {
            return candidate;
        }
    }
    base
}

fn format_utc_stamp(now: SystemTime) -> String {
    let secs = now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let days = i64::try_from(secs / SECS_PER_DAY).unwrap_or(0);
    let rem = secs % SECS_PER_DAY;
    let hour = rem / 3_600;
    let min = (rem % 3_600) / 60;
    let sec = rem % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}{month:02}{day:02}-{hour:02}{min:02}{sec:02}")
}

/// Howard Hinnant's civil-from-days algorithm (UTC, days since 1970-01-01).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = u64::try_from(z - era * 146_097).unwrap_or(0);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = i64::try_from(yoe).unwrap_or(0) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    (
        year,
        u32::try_from(m).unwrap_or(1),
        u32::try_from(d).unwrap_or(1),
    )
}

fn chmod_dir(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = fs::metadata(path) {
            let mut perms = meta.permissions();
            perms.set_mode(0o700);
            let _ = fs::set_permissions(path, perms);
        }
    }
}

#[cfg(test)]
mod tests {
    use flate2::read::GzDecoder;

    use super::*;

    fn temp_paths(tag: &str) -> DataPaths {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("x-loadgen-log-{}-{n}-{tag}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        DataPaths::new(dir)
    }

    #[test]
    fn rotates_and_compresses_without_losing_lines() {
        let paths = temp_paths("rotate");
        let guard = init_with_interval_secs(&paths, "serve", 1, 15, false).expect("init");
        let tx = guard.writer_tx.as_ref().expect("tx").clone();
        for i in 0..50 {
            let _ = tx.send(WriterCmd::Bytes(format!("line-{i:03}\n").into_bytes()));
        }
        std::thread::sleep(Duration::from_millis(1_300));
        for i in 50..80 {
            let _ = tx.send(WriterCmd::Bytes(format!("line-{i:03}\n").into_bytes()));
        }
        drop(tx);
        drop(guard);

        let logs_dir = paths.logs_dir();
        let mut gz_count = 0_usize;
        let mut total_lines = 0_usize;
        for entry in fs::read_dir(&logs_dir).expect("read_dir") {
            let path = entry.expect("entry").path();
            if path.extension().and_then(|e| e.to_str()) == Some("gz") {
                gz_count += 1;
                let mut dec = GzDecoder::new(File::open(&path).expect("open gz"));
                let mut text = String::new();
                dec.read_to_string(&mut text).expect("decode");
                total_lines += text.lines().count();
            }
        }
        assert!(gz_count >= 1, "expected at least one .gz archive");
        let active = fs::read_to_string(logs_dir.join("serve.log")).unwrap_or_default();
        total_lines += active.lines().count();
        assert_eq!(total_lines, 80);
        let _ = fs::remove_dir_all(paths.root());
    }

    #[test]
    fn skips_empty_rotation_window() {
        let paths = temp_paths("empty");
        let guard = init_with_interval_secs(&paths, "serve", 1, 15, false).expect("init");
        std::thread::sleep(Duration::from_millis(1_300));
        drop(guard);

        let logs_dir = paths.logs_dir();
        let gz_count = fs::read_dir(&logs_dir)
            .expect("read_dir")
            .filter_map(Result::ok)
            .filter(|e| e.path().extension().and_then(|x| x.to_str()) == Some("gz"))
            .count();
        assert_eq!(gz_count, 0);
        let _ = fs::remove_dir_all(paths.root());
    }
}
