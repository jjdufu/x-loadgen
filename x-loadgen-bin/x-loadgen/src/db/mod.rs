//! Data directory, SQLite databases, Hoppscotch workspace stores, and the bounded detail writer.

pub mod callbacks;
pub mod collections;
mod dump;
pub mod environments;
pub mod error;
pub mod janitor;
mod paths;
pub mod probes;
pub mod profiles;
pub mod runs;
mod schema;
pub mod workspace;
mod writer;

#[cfg(test)]
pub(crate) use dump::insert_samples;
pub use dump::{
    MAGIC, VERSION, import_pending_dir, import_pending_file, list_pending, write_pending,
};
pub use error::StoreError;
pub use paths::DataPaths;
pub use schema::{USER_VERSION, WORKER_USER_VERSION};
pub use writer::{
    CheckpointUpdate, DEFAULT_BATCH_SIZE, DEFAULT_CAPACITY, DEFAULT_CHECKPOINT_INTERVAL,
    DEFAULT_FLUSH_INTERVAL, DetailWriter, Sample, TraceEcho, WriterConfig, WriterHandle,
};

use std::time::{SystemTime, SystemTimeError, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};

/// Default log rotation interval in hours.
pub const DEFAULT_LOG_ROTATE_HOURS: u64 = 1;
/// Default compressed log retention period in hours.
pub const DEFAULT_LOG_RETAIN_HOURS: u64 = 3;

const META_LOG_ROTATE_HOURS: &str = "log_rotate_hours";
const META_LOG_RETAIN_HOURS: &str = "log_retain_hours";

/// Process log rotation and archive retention settings stored in central `meta`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LogSettings {
    /// Rotation & gzip compression interval in hours (`1..=168`).
    pub rotate_hours: u64,
    /// Compressed archive retention period in hours (`1..=8760`).
    pub retain_hours: u64,
}

impl Default for LogSettings {
    fn default() -> Self {
        Self {
            rotate_hours: DEFAULT_LOG_ROTATE_HOURS,
            retain_hours: DEFAULT_LOG_RETAIN_HOURS,
        }
    }
}

/// Read log rotation and retention settings from central `meta` (falling back to defaults).
#[must_use]
pub fn load_log_settings(conn: &Connection) -> LogSettings {
    let rotate_hours = read_meta_u64(conn, META_LOG_ROTATE_HOURS)
        .filter(|v| (1..=168).contains(v))
        .unwrap_or(DEFAULT_LOG_ROTATE_HOURS);
    let retain_hours = read_meta_u64(conn, META_LOG_RETAIN_HOURS)
        .filter(|v| (1..=8760).contains(v))
        .unwrap_or(DEFAULT_LOG_RETAIN_HOURS);
    LogSettings {
        rotate_hours,
        retain_hours,
    }
}

/// Persist validated log rotation and retention settings into central `meta`.
///
/// # Errors
///
/// Returns an error if values are out of range or `SQLite` write fails.
pub fn save_log_settings(conn: &Connection, settings: LogSettings) -> Result<LogSettings> {
    if !(1..=168).contains(&settings.rotate_hours) {
        bail!("rotate_hours must be between 1 and 168");
    }
    if !(1..=8760).contains(&settings.retain_hours) {
        bail!("retain_hours must be between 1 and 8760");
    }
    conn.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![META_LOG_ROTATE_HOURS, settings.rotate_hours.to_string()],
    )
    .context("save log_rotate_hours")?;
    conn.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![META_LOG_RETAIN_HOURS, settings.retain_hours.to_string()],
    )
    .context("save log_retain_hours")?;
    Ok(settings)
}

fn read_meta_u64(conn: &Connection, key: &str) -> Option<u64> {
    conn.query_row(
        "SELECT value FROM meta WHERE key = ?1",
        params![key],
        |row| row.get::<_, String>(0),
    )
    .optional()
    .ok()
    .flatten()
    .and_then(|s| s.trim().parse::<u64>().ok())
}

use crate::db::schema::{CENTRAL_MIGRATION_V5_TO_V6, CENTRAL_SCHEMA, WORKER_SCHEMA};

/// Open (or create) the central database, apply PRAGMAs, and create the schema.
///
/// # Errors
///
/// Returns an error if the data directory cannot be created, the file cannot
/// be opened, a PRAGMA cannot be applied, or the file was written by another
/// schema version (there is no migration; the data directory must be cleared).
pub fn open_central(paths: &DataPaths) -> Result<Connection> {
    paths.ensure().context("create data directory")?;
    let path = paths.central_db();
    let conn = Connection::open(&path)
        .with_context(|| format!("open central database {}", path.display()))?;
    apply_pragmas(&conn)?;
    ensure_schema(
        &conn,
        "central",
        CENTRAL_SCHEMA,
        USER_VERSION,
        &paths.root().display().to_string(),
    )?;
    let _ = environments::ensure_global_environment(&conn)
        .map_err(|err| anyhow::anyhow!("ensure global environment: {err}"))?;
    Ok(conn)
}

/// Open an existing central database in read-only autocommit mode (used by
/// worker processes so they never take write/schema locks on `loadgen.sqlite`).
///
/// # Errors
///
/// Returns an error if the central database does not exist or cannot be opened.
pub fn open_central_readonly(paths: &DataPaths) -> Result<Connection> {
    let path = paths.central_db();
    let conn = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("open central database read-only {}", path.display()))?;
    conn.busy_timeout(std::time::Duration::from_millis(5000))
        .context("busy_timeout")?;
    Ok(conn)
}

/// Open (or create) a worker database, apply PRAGMAs, create the schema, and
/// record `worker_meta` when the table is empty.
///
/// # Errors
///
/// Returns an error if the run directory cannot be created, the file cannot
/// be opened, or it was written by another schema version.
pub fn open_worker_connection(
    paths: &DataPaths,
    run_id: &str,
    worker_index: u32,
) -> Result<Connection> {
    paths.ensure_run(run_id).context("create run directory")?;
    let path = paths.worker_db(run_id, worker_index);
    let conn = Connection::open(&path)
        .with_context(|| format!("open worker database {}", path.display()))?;
    apply_pragmas(&conn)?;
    ensure_schema(
        &conn,
        "worker",
        WORKER_SCHEMA,
        WORKER_USER_VERSION,
        &paths.root().display().to_string(),
    )?;
    ensure_worker_meta(&conn, run_id, worker_index)?;
    Ok(conn)
}

/// Open an existing worker database without creating a new file or writing
/// `worker_meta`. Used by report queries (read-only) and retention cleanup.
///
/// # Errors
///
/// Returns an error if an existing file cannot be opened.
pub fn open_existing_worker(
    paths: &DataPaths,
    run_id: &str,
    worker_index: u32,
    read_only: bool,
) -> Result<Option<Connection>> {
    let path = paths.worker_db(run_id, worker_index);
    if !path.exists() {
        return Ok(None);
    }
    let flags = if read_only {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    } else {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    };
    let conn = Connection::open_with_flags(&path, flags)
        .with_context(|| format!("open worker database {}", path.display()))?;
    if read_only {
        conn.busy_timeout(std::time::Duration::from_millis(5000))
            .context("busy_timeout")?;
    } else {
        apply_pragmas(&conn)?;
    }
    Ok(Some(conn))
}

/// WAL, 64 MiB `journal_size_limit`, `synchronous=NORMAL`, foreign keys, and a 5 second busy timeout.
///
/// # Errors
///
/// Returns an error if SQLite rejects a PRAGMA.
pub fn apply_pragmas(conn: &Connection) -> Result<()> {
    conn.pragma_update(None, "journal_mode", "WAL")
        .context("PRAGMA journal_mode=WAL")?;
    conn.pragma_update(None, "journal_size_limit", 67_108_864_i64)
        .context("PRAGMA journal_size_limit=67108864")?;
    conn.pragma_update(None, "synchronous", "NORMAL")
        .context("PRAGMA synchronous=NORMAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")
        .context("PRAGMA foreign_keys=ON")?;
    conn.pragma_update(None, "busy_timeout", 5000)
        .context("PRAGMA busy_timeout=5000")?;
    Ok(())
}

/// Current journal mode of an open connection (`wal`, `delete`, …).
///
/// # Errors
///
/// Returns an error if the PRAGMA cannot be read.
pub fn journal_mode(conn: &Connection) -> Result<String> {
    conn.pragma_query_value(None, "journal_mode", |row| row.get(0))
        .context("read PRAGMA journal_mode")
}

/// Current `synchronous` setting as an integer (1 is `NORMAL`).
///
/// # Errors
///
/// Returns an error if the PRAGMA cannot be read.
pub fn synchronous(conn: &Connection) -> Result<i64> {
    conn.pragma_query_value(None, "synchronous", |row| row.get(0))
        .context("read PRAGMA synchronous")
}

/// Unix time in milliseconds.
///
/// # Errors
///
/// Returns an error if the system clock is before the Unix epoch.
pub fn unix_now_ms() -> Result<u64, SystemTimeError> {
    Ok(
        u64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis())
            .unwrap_or(u64::MAX),
    )
}

/// Create the schema on an empty file, accept the current version, apply
/// supported lossless incremental upgrades (`central v5 -> v6 -> v7 -> v8 -> v9`), and refuse
/// unsupported versions with instructions.
fn ensure_schema(
    conn: &Connection,
    kind: &str,
    ddl: &str,
    expected: i32,
    data_dir: &str,
) -> Result<()> {
    let mut version = user_version(conn)?;
    if version == 0 {
        conn.execute_batch(ddl)
            .with_context(|| format!("apply {kind} schema v{expected}"))?;
        conn.pragma_update(None, "user_version", expected)
            .with_context(|| format!("set {kind} user_version"))?;
        return Ok(());
    }
    if version == expected {
        return Ok(());
    }
    if kind == "central" && version == 5 && expected >= 6 {
        migrate_central_v5_to_v6(conn).context("migrate central database schema v5 -> v6")?;
        version = 6;
    }
    if kind == "central" && version == 6 && expected >= 7 {
        migrate_central_v6_to_v7(conn).context("migrate central database schema v6 -> v7")?;
        version = 7;
    }
    if kind == "central" && version == 7 && expected >= 8 {
        migrate_central_v7_to_v8(conn).context("migrate central database schema v7 -> v8")?;
        version = 8;
    }
    if kind == "central" && version == 8 && expected >= 9 {
        migrate_central_v8_to_v9(conn).context("migrate central database schema v8 -> v9")?;
        version = 9;
    }
    if version == expected {
        return Ok(());
    }
    bail!(
        "{kind} database schema v{version} is not supported by this x-loadgen (needs v{expected}); \
         stop x-loadgen, clear the data directory {data_dir}, start again \
         and set the admin password on first login"
    )
}

fn migrate_central_v8_to_v9(conn: &Connection) -> Result<()> {
    let (has_ctrl_table, has_paused, has_ramp_secs): (bool, bool, bool) = {
        let mut stmt = conn.prepare("PRAGMA table_info(run_control)")?;
        let cols: Vec<String> = stmt
            .query_map([], |row| row.get::<_, String>(1))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        (
            !cols.is_empty(),
            cols.iter().any(|c| c == "paused"),
            cols.iter().any(|c| c == "ramp_secs"),
        )
    };
    let tx = conn
        .unchecked_transaction()
        .context("begin v8 -> v9 migration transaction")?;
    if has_ctrl_table && !has_paused {
        tx.execute(
            "ALTER TABLE run_control ADD COLUMN paused INTEGER NOT NULL DEFAULT 0",
            [],
        )
        .context("add paused to run_control")?;
    }
    if has_ctrl_table && !has_ramp_secs {
        tx.execute(
            "ALTER TABLE run_control ADD COLUMN ramp_secs INTEGER NOT NULL DEFAULT 0",
            [],
        )
        .context("add ramp_secs to run_control")?;
    }
    tx.pragma_update(None, "user_version", 9)
        .context("set central user_version=9")?;
    tx.commit().context("commit v8 -> v9 migration")?;
    Ok(())
}

fn migrate_central_v7_to_v8(conn: &Connection) -> Result<()> {
    let (has_requests_table, has_pool_col): (bool, bool) = {
        let mut stmt = conn.prepare("PRAGMA table_info(requests)")?;
        let cols: Vec<String> = stmt
            .query_map([], |row| row.get::<_, String>(1))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        (
            !cols.is_empty(),
            cols.iter().any(|c| c == "payload_pool_json"),
        )
    };
    let tx = conn
        .unchecked_transaction()
        .context("begin v7 -> v8 migration transaction")?;
    if has_requests_table && !has_pool_col {
        tx.execute("ALTER TABLE requests ADD COLUMN payload_pool_json TEXT", [])
            .context("add payload_pool_json to requests")?;
    }
    tx.pragma_update(None, "user_version", 8)
        .context("set central user_version=8")?;
    tx.commit().context("commit v7 -> v8 migration")?;
    Ok(())
}

fn migrate_central_v6_to_v7(conn: &Connection) -> Result<()> {
    let has_simulation_col: bool = {
        let mut stmt = conn.prepare("PRAGMA table_info(load_profiles)")?;
        let cols: Vec<String> = stmt
            .query_map([], |row| row.get::<_, String>(1))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        cols.iter().any(|c| c == "simulation_json")
    };
    let tx = conn
        .unchecked_transaction()
        .context("begin v6 -> v7 migration transaction")?;
    if !has_simulation_col {
        tx.execute(
            "ALTER TABLE load_profiles ADD COLUMN simulation_json TEXT",
            [],
        )
        .context("add simulation_json to load_profiles")?;
    }
    tx.pragma_update(None, "user_version", 7)
        .context("set central user_version=7")?;
    tx.commit().context("commit v6 -> v7 migration")?;
    Ok(())
}

fn migrate_central_v5_to_v6(conn: &Connection) -> Result<()> {
    let has_callbacks_col: bool = {
        let mut stmt = conn.prepare("PRAGMA table_info(load_profiles)")?;
        let cols: Vec<String> = stmt
            .query_map([], |row| row.get::<_, String>(1))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        cols.iter().any(|c| c == "callbacks_json")
    };
    let tx = conn
        .unchecked_transaction()
        .context("begin v5 -> v6 migration transaction")?;
    tx.execute_batch(CENTRAL_MIGRATION_V5_TO_V6)
        .context("create callback tables")?;
    if !has_callbacks_col {
        tx.execute(
            "ALTER TABLE load_profiles ADD COLUMN callbacks_json TEXT",
            [],
        )
        .context("add callbacks_json to load_profiles")?;
    }
    tx.pragma_update(None, "user_version", 6)
        .context("set central user_version=6")?;
    tx.commit().context("commit v5 -> v6 migration")?;
    Ok(())
}

fn user_version(conn: &Connection) -> Result<i32> {
    conn.pragma_query_value(None, "user_version", |row| row.get(0))
        .context("read PRAGMA user_version")
}

fn ensure_worker_meta(conn: &Connection, run_id: &str, worker_index: u32) -> Result<()> {
    let count: i64 = conn
        .query_row("SELECT COUNT(*) FROM worker_meta", [], |row| row.get(0))
        .context("count worker_meta")?;
    if count > 0 {
        return Ok(());
    }
    let started = i64::try_from(unix_now_ms()?).unwrap_or(i64::MAX);
    conn.execute(
        "INSERT INTO worker_meta (run_id, worker_index, started_at) VALUES (?1, ?2, ?3)",
        rusqlite::params![run_id, worker_index, started],
    )
    .context("insert worker_meta")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::thread;
    use std::time::{Duration, Instant};

    use rusqlite::Connection;

    use super::dump::list_pending;
    use super::{
        DataPaths, DetailWriter, Sample, WriterConfig, import_pending_dir, journal_mode,
        open_central, open_worker_connection, synchronous, write_pending,
    };

    fn sample_count(conn: &Connection) -> i64 {
        conn.query_row("SELECT COUNT(*) FROM samples", [], |row| row.get(0))
            .expect("count samples")
    }

    fn checkpoint_count(conn: &Connection) -> i64 {
        conn.query_row("SELECT COUNT(*) FROM worker_checkpoints", [], |row| {
            row.get(0)
        })
        .expect("count checkpoints")
    }

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(tag: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "x-loadgen-db-{}-{}-{n}-{tag}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_millis())
            ));
            fs::create_dir_all(&path).expect("temp data dir");
            Self { path }
        }

        fn paths(&self) -> DataPaths {
            DataPaths::new(&self.path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn sample(seq: i64, product: &str) -> Sample {
        Sample {
            seq: Some(seq),
            start_unix_ms: 1_700_000_000_000 + seq,
            end_unix_ms: 1_700_000_000_100 + seq,
            latency_us: 100 + seq,
            product_id: product.to_string(),
            product_name: Some(format!("p-{product}")),
            request_index: Some(seq),
            http_status: Some(200),
            success: true,
            expected: true,
            reason: None,
            error_class: None,
            request_id: Some(format!("rid-{seq}")),
            error: None,
            response_bytes: Some(16),
            customer_name: None,
            ..Sample::default()
        }
    }

    #[test]
    fn databases_from_another_schema_version_are_refused_with_instructions() {
        let dir = TempDir::new("old-schema");
        let paths = dir.paths();
        paths.ensure().expect("data dir");
        {
            let old = Connection::open(paths.central_db()).expect("open");
            old.execute_batch("CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);")
                .expect("old table");
            old.pragma_update(None, "user_version", 2).expect("v2");
        }
        let err = open_central(&paths).expect_err("v2 central database is refused");
        let text = format!("{err:#}");
        assert!(text.contains("schema v2"), "{text}");
        assert!(text.contains("needs v9"), "{text}");
        assert!(text.contains("clear the data directory"), "{text}");
        assert!(text.contains(&dir.path.display().to_string()), "{text}");

        let run_id = "old-run";
        paths.ensure_run(run_id).expect("run dir");
        {
            let old = Connection::open(paths.worker_db(run_id, 0)).expect("open worker");
            old.pragma_update(None, "user_version", 1).expect("v1");
        }
        let err = open_worker_connection(&paths, run_id, 0).expect_err("v1 worker refused");
        assert!(format!("{err:#}").contains("worker database schema v1"));
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn v5_central_database_migrates_losslessly_to_v6() {
        let dir = TempDir::new("migrate-v5-v6");
        let paths = dir.paths();
        paths.ensure().expect("data dir");
        {
            let v5 = Connection::open(paths.central_db()).expect("open v5");
            v5.execute_batch(
                "CREATE TABLE auth_state (
                   id INTEGER PRIMARY KEY CHECK (id = 1),
                   password_hash TEXT,
                   must_change INTEGER NOT NULL DEFAULT 1,
                   updated_at INTEGER NOT NULL
                 );
                 INSERT INTO auth_state (id, password_hash, must_change, updated_at)
                   VALUES (1, 'argon2-hash-preserved', 0, 1700000000000);
                 CREATE TABLE environments (
                   id TEXT PRIMARY KEY,
                   name TEXT NOT NULL UNIQUE,
                   is_global INTEGER NOT NULL DEFAULT 0,
                   gateway_base_url TEXT,
                   variables_json TEXT NOT NULL DEFAULT '[]',
                   http_auth_json TEXT NOT NULL DEFAULT '{}',
                   tls_json TEXT NOT NULL DEFAULT '{}',
                   note TEXT,
                   created_at INTEGER NOT NULL,
                   updated_at INTEGER NOT NULL
                 );
                 INSERT INTO environments (id, name, is_global, gateway_base_url, created_at, updated_at)
                   VALUES ('env-keep', 'prod-lan', 0, 'http://192.168.50.50:8888', 1, 1);
                 CREATE TABLE load_profiles (
                   id TEXT PRIMARY KEY,
                   name TEXT NOT NULL UNIQUE,
                   model TEXT NOT NULL DEFAULT 'open_loop',
                   qps INTEGER,
                   concurrency INTEGER NOT NULL DEFAULT 10,
                   requests INTEGER,
                   duration_secs INTEGER,
                   warmup_secs INTEGER NOT NULL DEFAULT 0,
                   ramp_secs INTEGER NOT NULL DEFAULT 0,
                   timeout_secs INTEGER NOT NULL DEFAULT 30,
                   connect_timeout_secs INTEGER NOT NULL DEFAULT 5,
                   token_refresh_skew_secs INTEGER NOT NULL DEFAULT 60,
                   include_request_id INTEGER NOT NULL DEFAULT 1,
                   trace_sampled INTEGER NOT NULL DEFAULT 0,
                   processes INTEGER NOT NULL DEFAULT 1,
                   qps_mode TEXT NOT NULL DEFAULT 'total',
                   requests_mode TEXT NOT NULL DEFAULT 'total',
                   loop_enabled INTEGER NOT NULL DEFAULT 0,
                   rounds INTEGER,
                   loop_interval_secs INTEGER NOT NULL DEFAULT 0,
                   expected_reasons_json TEXT NOT NULL DEFAULT '[]',
                   detail_retain_days INTEGER,
                   detail_retain_rows INTEGER,
                   assert_json TEXT,
                   note TEXT,
                   created_at INTEGER NOT NULL,
                   updated_at INTEGER NOT NULL
                 );
                 CREATE TABLE environment_tenants (
                   id TEXT PRIMARY KEY,
                   environment_id TEXT NOT NULL,
                   name TEXT NOT NULL,
                   weight INTEGER NOT NULL DEFAULT 1,
                   api_key TEXT,
                   encryption_mode TEXT NOT NULL DEFAULT 'none',
                   tenant_id TEXT,
                   tenant_key_base64 TEXT,
                   suite TEXT,
                   data_alg TEXT,
                   mac_alg TEXT,
                   require_signature INTEGER,
                   allow_insecure INTEGER NOT NULL DEFAULT 0,
                   created_at INTEGER NOT NULL,
                   updated_at INTEGER NOT NULL
                 );",
            )
            .expect("seed v5");
            v5.pragma_update(None, "user_version", 5).expect("v5");
        }
        let conn = open_central(&paths).expect("migrate v5 -> v9");
        let ver: i32 = conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .expect("ver");
        assert_eq!(ver, 9);
        let hash: String = conn
            .query_row(
                "SELECT password_hash FROM auth_state WHERE id = 1",
                [],
                |r| r.get(0),
            )
            .expect("auth preserved");
        assert_eq!(hash, "argon2-hash-preserved");
        let env_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM environments WHERE id = 'env-keep'",
                [],
                |r| r.get(0),
            )
            .expect("env preserved");
        assert_eq!(env_count, 1);
        let cb_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM callback_endpoints", [], |r| r.get(0))
            .expect("callback_endpoints created");
        assert_eq!(cb_count, 0);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn v6_v7_and_v8_central_databases_migrate_losslessly_to_v9() {
        for start_ver in [6_i32, 7_i32, 8_i32] {
            let dir = TempDir::new(&format!("migrate-v{start_ver}-v9"));
            let paths = dir.paths();
            paths.ensure().expect("data dir");
            {
                let old = Connection::open(paths.central_db()).expect("open");
                old.execute_batch(
                    "CREATE TABLE collections (
                       id TEXT PRIMARY KEY,
                       parent_id TEXT,
                       name TEXT NOT NULL,
                       sort_order INTEGER NOT NULL DEFAULT 0,
                       default_protocol TEXT NOT NULL DEFAULT 'http',
                       auth_json TEXT NOT NULL DEFAULT '{}',
                       headers_json TEXT NOT NULL DEFAULT '[]',
                       variables_json TEXT NOT NULL DEFAULT '[]',
                       description TEXT,
                       created_at INTEGER NOT NULL,
                       updated_at INTEGER NOT NULL
                     );
                     INSERT INTO collections (id, name, created_at, updated_at)
                       VALUES ('col-1', 'c1', 1, 1);
                     CREATE TABLE requests (
                       id TEXT PRIMARY KEY,
                       collection_id TEXT NOT NULL,
                       name TEXT NOT NULL,
                       sort_order INTEGER NOT NULL DEFAULT 0,
                       protocol TEXT NOT NULL DEFAULT 'http',
                       method TEXT NOT NULL DEFAULT 'GET',
                       endpoint TEXT NOT NULL DEFAULT '',
                       params_json TEXT NOT NULL DEFAULT '[]',
                       headers_json TEXT NOT NULL DEFAULT '[]',
                       body_json TEXT NOT NULL DEFAULT '{}',
                       auth_json TEXT NOT NULL DEFAULT '{}',
                       mazbri_json TEXT NOT NULL DEFAULT '{}',
                       tls_json TEXT NOT NULL DEFAULT '{}',
                       assertions_json TEXT NOT NULL DEFAULT '{}',
                       weight INTEGER NOT NULL DEFAULT 1,
                       timeout_secs INTEGER,
                       created_at INTEGER NOT NULL,
                       updated_at INTEGER NOT NULL,
                       captures_json TEXT NOT NULL DEFAULT '[]'
                     );
                     INSERT INTO requests (id, collection_id, name, created_at, updated_at)
                       VALUES ('req-1', 'col-1', 'kept', 1, 1);
                     CREATE TABLE environments (
                       id TEXT PRIMARY KEY,
                       name TEXT NOT NULL UNIQUE,
                       is_global INTEGER NOT NULL DEFAULT 0,
                       gateway_base_url TEXT,
                       variables_json TEXT NOT NULL DEFAULT '[]',
                       http_auth_json TEXT NOT NULL DEFAULT '{}',
                       tls_json TEXT NOT NULL DEFAULT '{}',
                       note TEXT,
                       created_at INTEGER NOT NULL,
                       updated_at INTEGER NOT NULL
                     );
                     CREATE TABLE load_profiles (
                       id TEXT PRIMARY KEY,
                       name TEXT NOT NULL UNIQUE,
                       created_at INTEGER NOT NULL,
                       updated_at INTEGER NOT NULL
                     );
                     CREATE TABLE run_control (
                       run_id TEXT PRIMARY KEY,
                       stop_flag INTEGER NOT NULL DEFAULT 0,
                       qps INTEGER,
                       concurrency INTEGER,
                       epoch INTEGER NOT NULL DEFAULT 0,
                       updated_at INTEGER NOT NULL
                     );
                     INSERT INTO run_control (run_id, stop_flag, qps, concurrency, epoch, updated_at)
                       VALUES ('run-keep', 0, 100, 10, 1, 1);
                     CREATE TABLE environment_tenants (
                       id TEXT PRIMARY KEY,
                       environment_id TEXT NOT NULL,
                       name TEXT NOT NULL,
                       weight INTEGER NOT NULL DEFAULT 1,
                       api_key TEXT,
                       encryption_mode TEXT NOT NULL DEFAULT 'none',
                       tenant_id TEXT,
                       tenant_key_base64 TEXT,
                       suite TEXT,
                       data_alg TEXT,
                       mac_alg TEXT,
                       require_signature INTEGER,
                       allow_insecure INTEGER NOT NULL DEFAULT 0,
                       created_at INTEGER NOT NULL,
                       updated_at INTEGER NOT NULL
                     );",
                )
                .expect("seed old schema");
                if start_ver == 8 {
                    old.execute("ALTER TABLE requests ADD COLUMN payload_pool_json TEXT", [])
                        .expect("add v8 col");
                }
                old.pragma_update(None, "user_version", start_ver)
                    .expect("set start_ver");
            }
            let conn = open_central(&paths).expect("migrate to v9");
            let ver: i32 = conn
                .pragma_query_value(None, "user_version", |r| r.get(0))
                .expect("ver");
            assert_eq!(ver, 9);
            let saved = super::collections::get_request(&conn, "req-1").expect("existing request");
            assert_eq!(saved.name, "kept");
            assert!(saved.payload_pool.is_none());
            let ctrl = super::runs::get_run_control(&conn, "run-keep").expect("control migrated");
            assert!(!ctrl.paused);
            assert_eq!(ctrl.ramp_secs, 0);
        }
    }

    fn fast_config() -> WriterConfig {
        WriterConfig {
            capacity: 128,
            batch_size: 50,
            flush_interval: Duration::from_millis(20),
            checkpoint_interval: Duration::from_secs(1),
            ..WriterConfig::default()
        }
    }

    #[test]
    fn data_dir_is_created_with_mode_700_and_central_is_wal_normal() {
        let tmp = TempDir::new("central");
        let paths = tmp.paths();
        let conn = open_central(&paths).expect("open central");
        let mode = fs::metadata(paths.root())
            .expect("stat data dir")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700, "data dir mode {mode:#o}");
        assert_eq!(
            journal_mode(&conn).expect("journal_mode").to_lowercase(),
            "wal"
        );
        assert_eq!(synchronous(&conn).expect("synchronous"), 1);
        assert!(paths.central_db().is_file());
        assert!(paths.logs_dir().is_dir());
        assert!(paths.runs_dir().is_dir());
    }

    #[test]
    fn writer_commits_all_samples_and_a_checkpoint() {
        const N: i64 = 40;
        let tmp = TempDir::new("commit");
        let paths = tmp.paths();
        let writer = DetailWriter::start(&paths, "run-a", 0, fast_config()).expect("start");
        for i in 1..=N {
            assert!(writer.try_send(sample(i, "alpha")), "try_send {i}");
        }
        writer.close().expect("close");
        let conn = open_worker_connection(&paths, "run-a", 0).expect("reopen");
        assert_eq!(sample_count(&conn), N);
        assert!(checkpoint_count(&conn) >= 1);
    }

    #[test]
    fn close_returns_while_a_handle_is_still_held() {
        let tmp = TempDir::new("held-handle");
        let paths = tmp.paths();
        let mut config = fast_config();
        config.flush_interval = Duration::from_secs(30);
        config.checkpoint_interval = Duration::from_secs(30);
        let writer = DetailWriter::start(&paths, "run-held", 0, config).expect("start");
        let handle = writer.handle();
        assert!(handle.try_send(sample(1, "held")), "send before close");
        let start = Instant::now();
        writer.close().expect("close with live handle");
        let elapsed = start.elapsed();
        assert!(
            elapsed < Duration::from_secs(2),
            "close wedged while a handle was held ({elapsed:?})"
        );
        assert!(!handle.try_send(sample(2, "held")), "send after close");
        let conn = open_worker_connection(&paths, "run-held", 0).expect("reopen");
        assert_eq!(sample_count(&conn), 1);
    }

    #[test]
    fn try_send_does_not_block_when_the_queue_is_full() {
        const TOTAL: u64 = 200;
        let tmp = TempDir::new("drop");
        let paths = tmp.paths();
        let mut config = fast_config();
        config.capacity = 8;
        config.flush_interval = Duration::from_secs(30);
        config.batch_size = 10_000;
        let writer = DetailWriter::start(&paths, "run-b", 0, config).expect("start");
        let start = Instant::now();
        let mut accepted = 0_u64;
        for i in 0..TOTAL {
            if writer.try_send(sample(i64::try_from(i).expect("seq"), "beta")) {
                accepted += 1;
            }
        }
        let elapsed = start.elapsed();
        assert!(
            elapsed < Duration::from_millis(200),
            "try_send blocked ({elapsed:?})"
        );
        let dropped = writer.dropped_details();
        assert_eq!(accepted + dropped, TOTAL);
        assert!(dropped > 0, "expected overflow drops, accepted={accepted}");
        writer.close().expect("close");
    }

    #[test]
    fn commit_failure_dumps_pending_and_import_restores_then_deletes() {
        const N: i64 = 12;
        let tmp = TempDir::new("dump");
        let paths = tmp.paths();
        let mut config = fast_config();
        config.fail_commits = true;
        let writer = DetailWriter::start(&paths, "run-c", 1, config).expect("start");
        for i in 1..=N {
            assert!(writer.try_send(sample(i, "gamma")));
        }
        let close_err = writer.close();
        assert!(close_err.is_err(), "close should report the forced failure");
        let pending = list_pending(&paths, "run-c", 1).expect("list");
        assert_eq!(
            pending.len(),
            1,
            "expected one pending dump, got {pending:?}"
        );
        let conn = open_worker_connection(&paths, "run-c", 1).expect("reopen");
        assert_eq!(sample_count(&conn), 0);
        let imported = import_pending_dir(&conn, &paths, "run-c", 1).expect("import");
        assert_eq!(imported, usize::try_from(N).expect("n"));
        assert_eq!(sample_count(&conn), N);
        let leftover = list_pending(&paths, "run-c", 1).expect("list after");
        assert!(
            leftover.is_empty(),
            "dump file should be deleted: {leftover:?}"
        );
    }

    #[test]
    fn two_writers_on_two_worker_dbs_do_not_interfere() {
        let tmp = TempDir::new("parallel");
        let paths = tmp.paths();
        let left_paths = paths.clone();
        let right_paths = paths.clone();
        let left = thread::spawn(move || {
            let writer =
                DetailWriter::start(&left_paths, "run-d", 0, fast_config()).expect("start 0");
            for i in 1..=25 {
                assert!(writer.try_send(sample(i, "left")));
            }
            writer.close().expect("close 0");
        });
        let right = thread::spawn(move || {
            let writer =
                DetailWriter::start(&right_paths, "run-d", 1, fast_config()).expect("start 1");
            for i in 100..130 {
                assert!(writer.try_send(sample(i, "right")));
            }
            writer.close().expect("close 1");
        });
        left.join().expect("left thread");
        right.join().expect("right thread");

        let left_conn = open_worker_connection(&paths, "run-d", 0).expect("open 0");
        let right_conn = open_worker_connection(&paths, "run-d", 1).expect("open 1");
        assert_eq!(sample_count(&left_conn), 25);
        assert_eq!(sample_count(&right_conn), 30);
        let left_products: i64 = left_conn
            .query_row(
                "SELECT COUNT(*) FROM samples WHERE product_id = 'left'",
                [],
                |row| row.get(0),
            )
            .expect("left products");
        let right_products: i64 = right_conn
            .query_row(
                "SELECT COUNT(*) FROM samples WHERE product_id = 'right'",
                [],
                |row| row.get(0),
            )
            .expect("right products");
        assert_eq!(left_products, 25);
        assert_eq!(right_products, 30);
        assert!(checkpoint_count(&left_conn) >= 1);
        assert!(checkpoint_count(&right_conn) >= 1);
    }

    #[test]
    fn write_and_parse_pending_roundtrip_is_mode_600_and_ignores_duplicate_seq() {
        let tmp = TempDir::new("roundtrip");
        let paths = tmp.paths();
        paths.ensure_run("run-e").expect("run dir");
        let samples = vec![sample(7, "delta"), sample(8, "delta")];
        let path = write_pending(&paths, "run-e", 3, &samples).expect("write");
        assert!(
            path.file_name()
                .expect("name")
                .to_string_lossy()
                .starts_with("pending-w03-")
        );
        let mode = fs::metadata(&path).expect("stat").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let conn = open_worker_connection(&paths, "run-e", 3).expect("open");
        // Pre-insert seq=7 to simulate a partially committed batch before crash.
        super::dump::insert_samples(&conn, &[sample(7, "delta")]).expect("pre-insert");
        let n = import_pending_dir(&conn, &paths, "run-e", 3).expect("import");
        assert_eq!(n, 2);
        assert_eq!(sample_count(&conn), 2);
        assert!(!path.exists(), "imported dump should be removed");
    }

    #[test]
    fn collection_import_rolls_back_all_nodes_when_later_item_is_invalid() {
        let tmp = TempDir::new("import-tx");
        let paths = tmp.paths();
        let conn = open_central(&paths).expect("central");
        let payload = serde_json::json!([
            { "name": "valid-first", "default_protocol": "http" },
            { "name": "invalid-second", "default_protocol": "bogus-proto" }
        ]);
        let err = super::collections::import_collections_json(&conn, &payload, None);
        assert!(err.is_err());
        let tree = super::collections::list_collection_tree(&conn).expect("tree");
        assert!(
            tree.is_empty(),
            "partial collection import must roll back completely, got {tree:?}"
        );

        let env_payload = serde_json::json!([
            { "name": "env-valid-1", "gateway_base_url": "https://example.com" },
            { "name": "env-bad-2", "gateway_base_url": "ftp://invalid.example.com" }
        ]);
        let env_err = super::environments::import_environments_json(&conn, &env_payload);
        assert!(env_err.is_err());
        let envs = super::environments::list_environments(&conn).expect("envs");
        assert!(
            envs.iter().all(|e| e.is_global),
            "partial environment import must roll back non-global envs, got {envs:?}"
        );
    }

    #[test]
    fn writer_checkpoint_updates_in_place_and_preserves_timeseries() {
        let tmp = TempDir::new("cp-inplace");
        let paths = tmp.paths();
        let mut cfg = fast_config();
        cfg.checkpoint_interval = Duration::from_millis(30);
        let writer = DetailWriter::start(&paths, "run-cp", 0, cfg).expect("start");
        writer.publish_checkpoint(super::CheckpointUpdate {
            window_index: Some(0),
            counters_json: r#"{"samples":10}"#.into(),
            histogram_blob: Some(vec![1, 2, 3]),
            timeseries_json: Some(r#"[{"unix_sec":100,"samples":10}]"#.into()),
        });
        thread::sleep(Duration::from_millis(60));
        writer.publish_checkpoint(super::CheckpointUpdate {
            window_index: Some(1),
            counters_json: r#"{"samples":25}"#.into(),
            histogram_blob: Some(vec![4, 5]),
            timeseries_json: None,
        });
        writer.close().expect("close");

        let conn = open_worker_connection(&paths, "run-cp", 0).expect("open");
        assert_eq!(checkpoint_count(&conn), 1);
        let latest = super::runs::latest_worker_checkpoint(&conn)
            .expect("query cp")
            .expect("cp exists");
        assert_eq!(latest.window_index, Some(1));
        assert_eq!(latest.counters_json, r#"{"samples":25}"#);
        assert_eq!(latest.histogram_blob.as_deref(), Some(&[4_u8, 5][..]));
        assert_eq!(
            latest.timeseries_json.as_deref(),
            Some(r#"[{"unix_sec":100,"samples":10}]"#)
        );
    }

    #[test]
    fn writer_incrementally_trims_surplus_rows_to_shard_quota() {
        let tmp = TempDir::new("writer-trim");
        let paths = tmp.paths();
        let mut cfg = fast_config();
        cfg.detail_retain_rows = Some(40);
        cfg.worker_count = 2; // shard quota = 20
        let writer = DetailWriter::start(&paths, "run-trim", 0, cfg).expect("start");
        for i in 1..=120 {
            assert!(writer.try_send(sample(i, "trim-p")));
        }
        assert_eq!(writer.dropped_details(), 0);
        writer.close().expect("close");
        let conn = open_worker_connection(&paths, "run-trim", 0).expect("open");
        assert_eq!(sample_count(&conn), 20);
        let min_seq: i64 = conn
            .query_row("SELECT MIN(seq) FROM samples", [], |r| r.get(0))
            .expect("min seq");
        assert_eq!(min_seq, 101);
    }
}
