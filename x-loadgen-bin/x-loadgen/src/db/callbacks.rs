//! SQLite persistence, models, and retention for cross-machine callback endpoints
//! and received delivery forensics.

use std::collections::HashSet;

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::error::StoreError;
use super::workspace::{new_id, non_empty_owned, now_ms};

pub const PROTOCOL_MAZBRI: &str = "mazbri";
pub const PROTOCOL_HTTP_HMAC: &str = "http_hmac";

pub const ACK_PRESET_INSURE_CORE: &str = "insure_core_ack";
pub const ACK_PRESET_BANK_RISK: &str = "bank_risk_ack";
pub const ACK_PRESET_LOGISTICS_EDI: &str = "logistics_edi_ack";
pub const ACK_PRESET_CUSTOM: &str = "custom";

pub const FAULT_ALWAYS_ACK: &str = "always_ack";
pub const FAULT_FAIL_FIRST_N: &str = "fail_first_n_then_ack";
pub const FAULT_ALWAYS_FAIL: &str = "always_fail";
pub const FAULT_PROBABILISTIC: &str = "probabilistic";

pub const SIG_STATUS_VALID: &str = "valid";
pub const SIG_STATUS_INVALID_MAC: &str = "invalid_mac";
pub const SIG_STATUS_MISSING_HEADERS: &str = "missing_headers";
pub const SIG_STATUS_TIMESTAMP_EXPIRED: &str = "timestamp_expired";

const DEFAULT_MAX_SKEW_SECS: i64 = 300;
const DEFAULT_MAX_RETAIN_ROWS: i64 = 50_000;
const DEFAULT_DRAIN_TIMEOUT_SECS: u64 = 30;

const fn default_true() -> bool {
    true
}
const fn default_max_skew_secs() -> i64 {
    DEFAULT_MAX_SKEW_SECS
}
const fn default_max_retain_rows() -> i64 {
    DEFAULT_MAX_RETAIN_ROWS
}
const fn default_drain_timeout_secs() -> u64 {
    DEFAULT_DRAIN_TIMEOUT_SECS
}
fn default_protocol() -> String {
    PROTOCOL_MAZBRI.to_string()
}
fn default_ack_preset() -> String {
    ACK_PRESET_INSURE_CORE.to_string()
}

/// Optional callback expectation attached to a load run or load profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct CallbackRunSpec {
    #[serde(default)]
    pub endpoint_ids: Vec<String>,
    #[serde(default)]
    pub product_ids: Vec<String>,
    #[serde(default = "default_drain_timeout_secs")]
    pub drain_timeout_secs: u64,
}

impl CallbackRunSpec {
    /// True when no callback endpoint is associated.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.endpoint_ids.is_empty()
    }

    /// Validate fields before persisting or running.
    ///
    /// # Errors
    ///
    /// Returns a validation error when `drain_timeout_secs` is out of range or
    /// endpoint IDs contain empty strings.
    pub fn validate(&self) -> Result<(), StoreError> {
        if self.endpoint_ids.iter().any(|s| s.trim().is_empty()) {
            return Err(StoreError::invalid(
                "callbacks.endpoint_ids must not contain empty values",
            ));
        }
        if !(1..=300).contains(&self.drain_timeout_secs) {
            return Err(StoreError::invalid(
                "callbacks.drain_timeout_secs must be between 1 and 300",
            ));
        }
        Ok(())
    }
}

/// Extra configuration for the `http_hmac` callback protocol.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HttpHmacConfig {
    #[serde(default = "default_sig_header")]
    pub signature_header: String,
    #[serde(default = "default_ts_header")]
    pub timestamp_header: String,
    #[serde(default = "default_sig_encoding")]
    pub signature_encoding: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_id_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_id_header: Option<String>,
}

fn default_sig_header() -> String {
    "X-Signature".to_string()
}
fn default_ts_header() -> String {
    "X-Timestamp".to_string()
}
fn default_sig_encoding() -> String {
    "hex".to_string()
}

impl Default for HttpHmacConfig {
    fn default() -> Self {
        Self {
            signature_header: default_sig_header(),
            timestamp_header: default_ts_header(),
            signature_encoding: default_sig_encoding(),
            event_id_path: Some("event_id".to_string()),
            event_id_header: None,
        }
    }
}

/// Deterministic or probabilistic fault injection policy evaluated per `event_id`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FaultPolicy {
    #[serde(default = "default_fault_mode")]
    pub mode: String,
    /// For `fail_first_n_then_ack`: number of initial attempts per `event_id` that fail.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fail_count: Option<u32>,
    /// HTTP status returned on forced failure (default 503 for `fail_first_n_then_ack`, 500 for `always_fail`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fail_status: Option<u16>,
    /// Optional delay injected on forced failure (ms), e.g. to trigger sender timeout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_delay_ms: Option<u64>,
    /// For `probabilistic`: probability in `[0, 1]` of returning `error_status`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_rate: Option<f64>,
    /// For `probabilistic`: HTTP status returned on probabilistic error (default 503).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_status: Option<u16>,
    /// For `probabilistic`: probability in `[0, 1]` of injecting `slow_delay_ms`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slow_rate: Option<f64>,
    /// For `probabilistic`: extra slow delay in ms (default 500).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slow_delay_ms: Option<u64>,
}

fn default_fault_mode() -> String {
    FAULT_ALWAYS_ACK.to_string()
}

impl Default for FaultPolicy {
    fn default() -> Self {
        Self {
            mode: default_fault_mode(),
            fail_count: None,
            fail_status: None,
            timeout_delay_ms: None,
            error_rate: None,
            error_status: None,
            slow_rate: None,
            slow_delay_ms: None,
        }
    }
}

impl FaultPolicy {
    /// Validate policy mode and bounds.
    ///
    /// # Errors
    ///
    /// Returns a validation error on unknown mode or out-of-range values.
    pub fn validate(&self) -> Result<(), StoreError> {
        match self.mode.trim() {
            FAULT_ALWAYS_ACK => Ok(()),
            FAULT_FAIL_FIRST_N | FAULT_ALWAYS_FAIL => {
                if let Some(st) = self.fail_status
                    && !(400..=599).contains(&st)
                {
                    return Err(StoreError::invalid(
                        "fault_policy.fail_status must be between 400 and 599",
                    ));
                }
                if let Some(ms) = self.timeout_delay_ms
                    && ms > 60_000
                {
                    return Err(StoreError::invalid(
                        "fault_policy.timeout_delay_ms must be <= 60000",
                    ));
                }
                Ok(())
            }
            FAULT_PROBABILISTIC => {
                if let Some(r) = self.error_rate
                    && !(0.0..=1.0).contains(&r)
                {
                    return Err(StoreError::invalid(
                        "fault_policy.error_rate must be between 0 and 1",
                    ));
                }
                if let Some(r) = self.slow_rate
                    && !(0.0..=1.0).contains(&r)
                {
                    return Err(StoreError::invalid(
                        "fault_policy.slow_rate must be between 0 and 1",
                    ));
                }
                if let Some(st) = self.error_status
                    && !(400..=599).contains(&st)
                {
                    return Err(StoreError::invalid(
                        "fault_policy.error_status must be between 400 and 599",
                    ));
                }
                if let Some(ms) = self.slow_delay_ms
                    && ms > 60_000
                {
                    return Err(StoreError::invalid(
                        "fault_policy.slow_delay_ms must be <= 60000",
                    ));
                }
                Ok(())
            }
            other => Err(StoreError::invalid(format!(
                "unsupported fault_policy.mode {other:?}"
            ))),
        }
    }
}

/// Full callback endpoint row (includes plaintext `secret_key`; never serialized directly to public APIs).
#[derive(Debug, Clone)]
pub struct CallbackEndpointRecord {
    pub id: String,
    pub slug: String,
    pub name: String,
    pub enabled: bool,
    pub protocol: String,
    pub secret_key: String,
    pub protocol_config: HttpHmacConfig,
    pub max_skew_secs: i64,
    pub reject_invalid_sig: bool,
    pub ack_preset: String,
    pub ack_template_json: Option<String>,
    pub latency_min_ms: i64,
    pub latency_max_ms: i64,
    pub fault_policy: FaultPolicy,
    pub max_retain_rows: i64,
    pub retain_days: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Public redacted representation of a callback endpoint with live delivery counts.
#[derive(Debug, Clone, Serialize)]
pub struct CallbackEndpointView {
    pub id: String,
    pub slug: String,
    pub name: String,
    pub enabled: bool,
    pub protocol: String,
    pub has_secret_key: bool,
    pub secret_key_masked: String,
    pub protocol_config: HttpHmacConfig,
    pub max_skew_secs: i64,
    pub reject_invalid_sig: bool,
    pub ack_preset: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ack_template_json: Option<String>,
    pub latency_min_ms: i64,
    pub latency_max_ms: i64,
    pub fault_policy: FaultPolicy,
    pub max_retain_rows: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retain_days: Option<i64>,
    pub ingest_path: String,
    pub total_deliveries: i64,
    pub valid_deliveries: i64,
    pub invalid_sig_deliveries: i64,
    pub acked_deliveries: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_received_at_ms: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Create/update request payload for a callback endpoint.
#[derive(Debug, Clone, Deserialize)]
pub struct CallbackEndpointInput {
    pub slug: String,
    pub name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_protocol")]
    pub protocol: String,
    /// Required on create; optional/empty on update to preserve existing secret.
    #[serde(default)]
    pub secret_key: Option<String>,
    #[serde(default)]
    pub protocol_config: Option<HttpHmacConfig>,
    #[serde(default = "default_max_skew_secs")]
    pub max_skew_secs: i64,
    #[serde(default = "default_true")]
    pub reject_invalid_sig: bool,
    #[serde(default = "default_ack_preset")]
    pub ack_preset: String,
    #[serde(default)]
    pub ack_template_json: Option<String>,
    #[serde(default)]
    pub latency_min_ms: i64,
    #[serde(default)]
    pub latency_max_ms: i64,
    #[serde(default)]
    pub fault_policy: Option<FaultPolicy>,
    #[serde(default = "default_max_retain_rows")]
    pub max_retain_rows: i64,
    #[serde(default)]
    pub retain_days: Option<i64>,
}

/// Summary row for paginated delivery listing.
#[derive(Debug, Clone, Serialize)]
pub struct CallbackDeliverySummary {
    pub id: i64,
    pub endpoint_id: String,
    pub received_at_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_addr: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tenant_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub product_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upstream_status: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upstream_success: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub declared_response_bytes: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body_encoding: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skew_ms: Option<i64>,
    pub sig_status: String,
    pub schema_valid: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schema_error: Option<String>,
    pub attempt_seq: i64,
    pub response_status: i64,
    pub simulated_delay_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ack_receipt_no: Option<String>,
    pub payload_bytes: i64,
    pub payload_truncated: bool,
}

/// Full delivery forensic detail (headers, raw payload, ack receipt and body).
#[derive(Debug, Clone, Serialize)]
pub struct CallbackDeliveryDetail {
    #[serde(flatten)]
    pub summary: CallbackDeliverySummary,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signature_header: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamp_header: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ack_body: Option<String>,
    pub headers: Value,
    pub payload_body: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payload_json: Option<Value>,
}

/// Record inserted on every incoming callback delivery.
pub struct NewCallbackDelivery<'a> {
    pub endpoint_id: &'a str,
    pub received_at_ms: i64,
    pub remote_addr: Option<&'a str>,
    pub event_id: Option<&'a str>,
    pub tenant_id: Option<&'a str>,
    pub product_id: Option<&'a str>,
    pub upstream_status: Option<i64>,
    pub upstream_success: Option<bool>,
    pub declared_response_bytes: Option<i64>,
    pub body_encoding: Option<&'a str>,
    pub signature_header: Option<&'a str>,
    pub timestamp_header: Option<&'a str>,
    pub skew_ms: Option<i64>,
    pub sig_status: &'a str,
    pub schema_valid: bool,
    pub schema_error: Option<&'a str>,
    pub attempt_seq: i64,
    pub response_status: i64,
    pub simulated_delay_ms: i64,
    pub ack_receipt_no: Option<&'a str>,
    pub ack_body: Option<&'a str>,
    pub payload_bytes: i64,
    pub headers_json: &'a str,
    pub payload_body: &'a str,
    pub payload_truncated: bool,
}

/// Filters for `GET /api/v1/callbacks/endpoints/{id}/deliveries`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeliveriesQuery {
    pub event_id: Option<String>,
    pub sig_status: Option<String>,
    pub product_id: Option<String>,
    pub tenant_id: Option<String>,
    pub from_ms: Option<i64>,
    pub to_ms: Option<i64>,
    pub after_id: Option<i64>,
    pub limit: Option<u32>,
}

/// Compact row used by report reconciliation.
#[derive(Debug, Clone)]
pub struct DeliveryAnalyticsRow {
    pub id: i64,
    pub endpoint_id: String,
    pub received_at_ms: i64,
    pub event_id: Option<String>,
    pub tenant_id: Option<String>,
    pub product_id: Option<String>,
    pub timestamp_header: Option<String>,
    pub skew_ms: Option<i64>,
    pub sig_status: String,
    pub schema_valid: bool,
    pub schema_error: Option<String>,
    pub attempt_seq: i64,
    pub response_status: i64,
    pub simulated_delay_ms: i64,
    pub ack_receipt_no: Option<String>,
    pub payload_bytes: i64,
}

fn mask_secret(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.is_empty() {
        String::new()
    } else if chars.len() <= 4 {
        "****".to_string()
    } else {
        let prefix: String = chars[..4].iter().collect();
        format!("{prefix}****")
    }
}

fn validate_slug(raw: &str) -> Result<String, StoreError> {
    let slug = raw.trim();
    if slug.is_empty() || slug.len() > 64 {
        return Err(StoreError::invalid(
            "slug must be between 1 and 64 characters",
        ));
    }
    if !slug
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(StoreError::invalid(
            "slug may only contain ASCII letters, digits, '-' and '_'",
        ));
    }
    Ok(slug.to_string())
}

fn validate_endpoint_input(
    input: &CallbackEndpointInput,
    require_secret: bool,
) -> Result<(String, String, HttpHmacConfig, FaultPolicy), StoreError> {
    let slug = validate_slug(&input.slug)?;
    let name = input.name.trim();
    if name.is_empty() {
        return Err(StoreError::invalid("endpoint name must not be empty"));
    }
    let proto = input.protocol.trim();
    if !matches!(proto, PROTOCOL_MAZBRI | PROTOCOL_HTTP_HMAC) {
        return Err(StoreError::invalid(format!(
            "protocol must be '{PROTOCOL_MAZBRI}' or '{PROTOCOL_HTTP_HMAC}', got {proto:?}"
        )));
    }
    if require_secret
        && input
            .secret_key
            .as_deref()
            .map(str::trim)
            .is_none_or(str::is_empty)
    {
        return Err(StoreError::invalid("secret_key is required"));
    }
    if !(1..=86_400).contains(&input.max_skew_secs) {
        return Err(StoreError::invalid(
            "max_skew_secs must be between 1 and 86400",
        ));
    }
    if !matches!(
        input.ack_preset.trim(),
        ACK_PRESET_INSURE_CORE
            | ACK_PRESET_BANK_RISK
            | ACK_PRESET_LOGISTICS_EDI
            | ACK_PRESET_CUSTOM
    ) {
        return Err(StoreError::invalid(format!(
            "unsupported ack_preset {:?}",
            input.ack_preset
        )));
    }
    if input.latency_min_ms < 0 || input.latency_max_ms < 0 || input.latency_max_ms > 60_000 {
        return Err(StoreError::invalid(
            "latency_min_ms and latency_max_ms must be between 0 and 60000",
        ));
    }
    if input.latency_min_ms > input.latency_max_ms {
        return Err(StoreError::invalid(
            "latency_min_ms must be <= latency_max_ms",
        ));
    }
    if !(100..=1_000_000).contains(&input.max_retain_rows) {
        return Err(StoreError::invalid(
            "max_retain_rows must be between 100 and 1000000",
        ));
    }
    if let Some(days) = input.retain_days
        && !(1..=3650).contains(&days)
    {
        return Err(StoreError::invalid(
            "retain_days must be between 1 and 3650 when set",
        ));
    }
    let hmac_cfg = input.protocol_config.clone().unwrap_or_default();
    if !matches!(hmac_cfg.signature_encoding.trim(), "hex" | "base64") {
        return Err(StoreError::invalid(
            "protocol_config.signature_encoding must be 'hex' or 'base64'",
        ));
    }
    let fault_policy = input.fault_policy.clone().unwrap_or_default();
    fault_policy.validate()?;
    Ok((slug, name.to_string(), hmac_cfg, fault_policy))
}

fn record_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<CallbackEndpointRecord> {
    let proto_cfg_raw: String = row.get(6)?;
    let fault_raw: String = row.get(13)?;
    Ok(CallbackEndpointRecord {
        id: row.get(0)?,
        slug: row.get(1)?,
        name: row.get(2)?,
        enabled: row.get::<_, i64>(3)? != 0,
        protocol: row.get(4)?,
        secret_key: row.get(5)?,
        protocol_config: serde_json::from_str(&proto_cfg_raw).unwrap_or_default(),
        max_skew_secs: row.get(7)?,
        reject_invalid_sig: row.get::<_, i64>(8)? != 0,
        ack_preset: row.get(9)?,
        ack_template_json: row.get(10)?,
        latency_min_ms: row.get(11)?,
        latency_max_ms: row.get(12)?,
        fault_policy: serde_json::from_str(&fault_raw).unwrap_or_default(),
        max_retain_rows: row.get(14)?,
        retain_days: row.get(15)?,
        created_at: row.get(16)?,
        updated_at: row.get(17)?,
    })
}

fn endpoint_counts(
    conn: &Connection,
    endpoint_id: &str,
) -> Result<(i64, i64, i64, i64, Option<i64>), StoreError> {
    conn.query_row(
        "SELECT
            COUNT(*),
            COALESCE(SUM(CASE WHEN sig_status = 'valid' THEN 1 ELSE 0 END), 0),
            COALESCE(SUM(CASE WHEN sig_status != 'valid' THEN 1 ELSE 0 END), 0),
            COALESCE(SUM(CASE WHEN response_status >= 200 AND response_status < 300 THEN 1 ELSE 0 END), 0),
            MAX(received_at_ms)
         FROM callback_deliveries
         WHERE endpoint_id = ?1",
        params![endpoint_id],
        |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        },
    )
    .map_err(StoreError::from)
}

fn to_view(
    conn: &Connection,
    rec: CallbackEndpointRecord,
) -> Result<CallbackEndpointView, StoreError> {
    let (total, valid, invalid, acked, last_ts) = endpoint_counts(conn, &rec.id)?;
    let ingest_path = format!("/api/v1/callbacks/ingest/{}", rec.slug);
    Ok(CallbackEndpointView {
        id: rec.id,
        slug: rec.slug,
        name: rec.name,
        enabled: rec.enabled,
        protocol: rec.protocol,
        has_secret_key: !rec.secret_key.is_empty(),
        secret_key_masked: mask_secret(&rec.secret_key),
        protocol_config: rec.protocol_config,
        max_skew_secs: rec.max_skew_secs,
        reject_invalid_sig: rec.reject_invalid_sig,
        ack_preset: rec.ack_preset,
        ack_template_json: rec.ack_template_json,
        latency_min_ms: rec.latency_min_ms,
        latency_max_ms: rec.latency_max_ms,
        fault_policy: rec.fault_policy,
        max_retain_rows: rec.max_retain_rows,
        retain_days: rec.retain_days,
        ingest_path,
        total_deliveries: total,
        valid_deliveries: valid,
        invalid_sig_deliveries: invalid,
        acked_deliveries: acked,
        last_received_at_ms: last_ts,
        created_at: rec.created_at,
        updated_at: rec.updated_at,
    })
}

const ENDPOINT_COLS: &str = "id, slug, name, enabled, protocol, secret_key, protocol_config_json,
    max_skew_secs, reject_invalid_sig, ack_preset, ack_template_json,
    latency_min_ms, latency_max_ms, fault_policy_json, max_retain_rows, retain_days,
    created_at, updated_at";

/// List all callback endpoints with live counts and masked secrets.
///
/// # Errors
///
/// Returns storage error on query failure.
pub fn list_endpoints(conn: &Connection) -> Result<Vec<CallbackEndpointView>, StoreError> {
    let sql = format!("SELECT {ENDPOINT_COLS} FROM callback_endpoints ORDER BY created_at DESC");
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map([], record_from_row)?
        .collect::<Result<Vec<_>, _>>()?;
    let mut views = Vec::with_capacity(rows.len());
    for rec in rows {
        views.push(to_view(conn, rec)?);
    }
    Ok(views)
}

/// Fetch one endpoint record (including `secret_key`) by ID.
///
/// # Errors
///
/// Returns not-found if missing.
pub fn get_endpoint_record(
    conn: &Connection,
    id: &str,
) -> Result<CallbackEndpointRecord, StoreError> {
    let sql = format!("SELECT {ENDPOINT_COLS} FROM callback_endpoints WHERE id = ?1");
    conn.query_row(&sql, params![id], record_from_row)
        .optional()?
        .ok_or_else(|| StoreError::not_found(format!("callback endpoint {id} not found")))
}

/// Fetch one endpoint public view by ID.
///
/// # Errors
///
/// Returns not-found if missing.
pub fn get_endpoint(conn: &Connection, id: &str) -> Result<CallbackEndpointView, StoreError> {
    let rec = get_endpoint_record(conn, id)?;
    to_view(conn, rec)
}

/// Fetch one endpoint record by `slug`.
///
/// # Errors
///
/// Returns not-found if missing.
pub fn get_endpoint_by_slug(
    conn: &Connection,
    slug: &str,
) -> Result<CallbackEndpointRecord, StoreError> {
    let sql = format!("SELECT {ENDPOINT_COLS} FROM callback_endpoints WHERE slug = ?1");
    conn.query_row(&sql, params![slug], record_from_row)
        .optional()?
        .ok_or_else(|| StoreError::not_found(format!("callback endpoint slug '{slug}' not found")))
}

/// Create a new callback endpoint.
///
/// # Errors
///
/// Returns validation, conflict (duplicate slug), or storage error.
pub fn create_endpoint(
    conn: &Connection,
    input: &CallbackEndpointInput,
) -> Result<CallbackEndpointView, StoreError> {
    let (slug, name, hmac_cfg, fault_policy) = validate_endpoint_input(input, true)?;
    let secret_key = input.secret_key.as_deref().map_or_default(str::trim);
    let id = new_id();
    let now = now_ms()?;
    let proto_cfg_json = serde_json::to_string(&hmac_cfg)?;
    let fault_json = serde_json::to_string(&fault_policy)?;
    conn.execute(
        "INSERT INTO callback_endpoints (
            id, slug, name, enabled, protocol, secret_key, protocol_config_json,
            max_skew_secs, reject_invalid_sig, ack_preset, ack_template_json,
            latency_min_ms, latency_max_ms, fault_policy_json, max_retain_rows,
            retain_days, created_at, updated_at
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6, ?7,
            ?8, ?9, ?10, ?11,
            ?12, ?13, ?14, ?15,
            ?16, ?17, ?17
         )",
        params![
            id,
            slug,
            name,
            i64::from(input.enabled),
            input.protocol.trim(),
            secret_key,
            proto_cfg_json,
            input.max_skew_secs,
            i64::from(input.reject_invalid_sig),
            input.ack_preset.trim(),
            non_empty_owned(input.ack_template_json.as_deref()),
            input.latency_min_ms,
            input.latency_max_ms,
            fault_json,
            input.max_retain_rows,
            input.retain_days,
            now,
        ],
    )
    .map_err(|err| map_slug_conflict(err, &slug))?;
    get_endpoint(conn, &id)
}

/// Update an existing callback endpoint. Omitting `secret_key` keeps the stored secret.
///
/// # Errors
///
/// Returns validation, not-found, conflict, or storage error.
pub fn update_endpoint(
    conn: &Connection,
    id: &str,
    input: &CallbackEndpointInput,
) -> Result<CallbackEndpointView, StoreError> {
    let existing = get_endpoint_record(conn, id)?;
    let (slug, name, hmac_cfg, fault_policy) = validate_endpoint_input(input, false)?;
    let secret_key = input
        .secret_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&existing.secret_key);
    let now = now_ms()?;
    let proto_cfg_json = serde_json::to_string(&hmac_cfg)?;
    let fault_json = serde_json::to_string(&fault_policy)?;
    conn.execute(
        "UPDATE callback_endpoints SET
            slug = ?1, name = ?2, enabled = ?3, protocol = ?4, secret_key = ?5,
            protocol_config_json = ?6, max_skew_secs = ?7, reject_invalid_sig = ?8,
            ack_preset = ?9, ack_template_json = ?10, latency_min_ms = ?11,
            latency_max_ms = ?12, fault_policy_json = ?13, max_retain_rows = ?14,
            retain_days = ?15, updated_at = ?16
         WHERE id = ?17",
        params![
            slug,
            name,
            i64::from(input.enabled),
            input.protocol.trim(),
            secret_key,
            proto_cfg_json,
            input.max_skew_secs,
            i64::from(input.reject_invalid_sig),
            input.ack_preset.trim(),
            non_empty_owned(input.ack_template_json.as_deref()),
            input.latency_min_ms,
            input.latency_max_ms,
            fault_json,
            input.max_retain_rows,
            input.retain_days,
            now,
            id,
        ],
    )
    .map_err(|err| map_slug_conflict(err, &slug))?;
    get_endpoint(conn, id)
}

/// Delete a callback endpoint (cascades `callback_deliveries`).
///
/// # Errors
///
/// Returns not-found if missing.
pub fn delete_endpoint(conn: &Connection, id: &str) -> Result<(), StoreError> {
    let changed = conn.execute("DELETE FROM callback_endpoints WHERE id = ?1", params![id])?;
    if changed == 0 {
        return Err(StoreError::not_found(format!(
            "callback endpoint {id} not found"
        )));
    }
    Ok(())
}

/// Compute the 1-based arrival sequence number for `(endpoint_id, event_id)`.
///
/// # Errors
///
/// Returns storage error on query failure.
pub fn next_attempt_seq(
    conn: &Connection,
    endpoint_id: &str,
    event_id: Option<&str>,
) -> Result<i64, StoreError> {
    let Some(ev) = event_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(1);
    };
    let prev: i64 = conn.query_row(
        "SELECT COUNT(*) FROM callback_deliveries WHERE endpoint_id = ?1 AND event_id = ?2",
        params![endpoint_id, ev],
        |row| row.get(0),
    )?;
    Ok(prev.saturating_add(1))
}

/// Insert a received callback delivery row and return its autoincrement ID.
///
/// # Errors
///
/// Returns storage error on insert failure.
pub fn insert_delivery(
    conn: &Connection,
    item: &NewCallbackDelivery<'_>,
) -> Result<i64, StoreError> {
    conn.execute(
        "INSERT INTO callback_deliveries (
            endpoint_id, received_at_ms, remote_addr, event_id, tenant_id, product_id,
            upstream_status, upstream_success, declared_response_bytes, body_encoding,
            signature_header, timestamp_header, skew_ms, sig_status, schema_valid,
            schema_error, attempt_seq, response_status, simulated_delay_ms,
            ack_receipt_no, ack_body, payload_bytes, headers_json, payload_body,
            payload_truncated
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6,
            ?7, ?8, ?9, ?10,
            ?11, ?12, ?13, ?14, ?15,
            ?16, ?17, ?18, ?19,
            ?20, ?21, ?22, ?23, ?24,
            ?25
         )",
        params![
            item.endpoint_id,
            item.received_at_ms,
            item.remote_addr,
            item.event_id,
            item.tenant_id,
            item.product_id,
            item.upstream_status,
            item.upstream_success.map(i64::from),
            item.declared_response_bytes,
            item.body_encoding,
            item.signature_header,
            item.timestamp_header,
            item.skew_ms,
            item.sig_status,
            i64::from(item.schema_valid),
            item.schema_error,
            item.attempt_seq,
            item.response_status,
            item.simulated_delay_ms,
            item.ack_receipt_no,
            item.ack_body,
            item.payload_bytes,
            item.headers_json,
            item.payload_body,
            i64::from(item.payload_truncated),
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

/// Paginated query of deliveries for one endpoint (newest first).
///
/// # Errors
///
/// Returns not-found if the endpoint does not exist, or storage error.
pub fn list_deliveries(
    conn: &Connection,
    endpoint_id: &str,
    query: &DeliveriesQuery,
) -> Result<(Vec<CallbackDeliverySummary>, Option<i64>, i64), StoreError> {
    let _ = get_endpoint_record(conn, endpoint_id)?;
    let limit = i64::from(query.limit.unwrap_or(100).clamp(1, 500));

    let mut clauses = vec!["endpoint_id = ?".to_string()];
    let mut vals: Vec<rusqlite::types::Value> = vec![endpoint_id.to_string().into()];

    if let Some(ev) = query
        .event_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        clauses.push("event_id = ?".to_string());
        vals.push(ev.to_string().into());
    }
    if let Some(sig) = query
        .sig_status
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        clauses.push("sig_status = ?".to_string());
        vals.push(sig.to_string().into());
    }
    if let Some(pid) = query
        .product_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        clauses.push("product_id = ?".to_string());
        vals.push(pid.to_string().into());
    }
    if let Some(tid) = query
        .tenant_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        clauses.push("tenant_id = ?".to_string());
        vals.push(tid.to_string().into());
    }
    if let Some(from_ms) = query.from_ms {
        clauses.push("received_at_ms >= ?".to_string());
        vals.push(from_ms.into());
    }
    if let Some(to_ms) = query.to_ms {
        clauses.push("received_at_ms <= ?".to_string());
        vals.push(to_ms.into());
    }

    let count_sql = format!(
        "SELECT COUNT(*) FROM callback_deliveries WHERE {}",
        clauses.join(" AND ")
    );
    let total: i64 =
        conn.query_row(&count_sql, rusqlite::params_from_iter(vals.iter()), |row| {
            row.get(0)
        })?;

    if let Some(after_id) = query.after_id {
        clauses.push("id < ?".to_string());
        vals.push(after_id.into());
    }
    vals.push((limit + 1).into());

    let sql = format!(
        "SELECT id, endpoint_id, received_at_ms, remote_addr, event_id, tenant_id, product_id,
                upstream_status, upstream_success, declared_response_bytes, body_encoding,
                skew_ms, sig_status, schema_valid, schema_error, attempt_seq, response_status,
                simulated_delay_ms, ack_receipt_no, payload_bytes, payload_truncated
         FROM callback_deliveries
         WHERE {}
         ORDER BY id DESC
         LIMIT ?",
        clauses.join(" AND ")
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut items = stmt
        .query_map(rusqlite::params_from_iter(vals.iter()), summary_from_row)?
        .collect::<Result<Vec<_>, _>>()?;
    let limit_usize = usize::try_from(limit).unwrap_or(100);
    let next_after_id = if items.len() > limit_usize {
        items.truncate(limit_usize);
        items.last().map(|r| r.id)
    } else {
        None
    };
    Ok((items, next_after_id, total))
}

/// Delete all deliveries for an endpoint and return deleted row count.
///
/// # Errors
///
/// Returns not-found if endpoint is unknown.
pub fn clear_deliveries(conn: &Connection, endpoint_id: &str) -> Result<usize, StoreError> {
    let _ = get_endpoint_record(conn, endpoint_id)?;
    let deleted = conn.execute(
        "DELETE FROM callback_deliveries WHERE endpoint_id = ?1",
        params![endpoint_id],
    )?;
    Ok(deleted)
}

/// Fetch one full delivery row by ID.
///
/// # Errors
///
/// Returns not-found if missing.
pub fn get_delivery(conn: &Connection, id: i64) -> Result<CallbackDeliveryDetail, StoreError> {
    conn.query_row(
        "SELECT id, endpoint_id, received_at_ms, remote_addr, event_id, tenant_id, product_id,
                upstream_status, upstream_success, declared_response_bytes, body_encoding,
                skew_ms, sig_status, schema_valid, schema_error, attempt_seq, response_status,
                simulated_delay_ms, ack_receipt_no, payload_bytes, payload_truncated,
                signature_header, timestamp_header, ack_body, headers_json, payload_body
         FROM callback_deliveries WHERE id = ?1",
        params![id],
        |row| {
            let summary = summary_from_row(row)?;
            let headers_raw: String = row.get(24)?;
            let payload_body: String = row.get(25)?;
            let headers = serde_json::from_str::<Value>(&headers_raw).unwrap_or_else(|_| json!([]));
            let payload_json = serde_json::from_str::<Value>(&payload_body).ok();
            Ok(CallbackDeliveryDetail {
                summary,
                signature_header: row.get(21)?,
                timestamp_header: row.get(22)?,
                ack_body: row.get(23)?,
                headers,
                payload_body,
                payload_json,
            })
        },
    )
    .optional()?
    .ok_or_else(|| StoreError::not_found(format!("callback delivery {id} not found")))
}

/// Load analytics rows across one or more endpoints within an optional `[from_ms, to_ms]` window.
///
/// # Errors
///
/// Returns storage error on query failure.
pub fn query_deliveries_for_endpoints(
    conn: &Connection,
    endpoint_ids: &[String],
    from_ms: Option<i64>,
    to_ms: Option<i64>,
) -> Result<Vec<DeliveryAnalyticsRow>, StoreError> {
    if endpoint_ids.is_empty() {
        return Ok(Vec::new());
    }
    let placeholders = vec!["?"; endpoint_ids.len()].join(", ");
    let mut clauses = vec![format!("endpoint_id IN ({placeholders})")];
    let mut vals: Vec<rusqlite::types::Value> =
        endpoint_ids.iter().cloned().map(Into::into).collect();
    if let Some(from) = from_ms {
        clauses.push("received_at_ms >= ?".to_string());
        vals.push(from.into());
    }
    if let Some(to) = to_ms {
        clauses.push("received_at_ms <= ?".to_string());
        vals.push(to.into());
    }
    let sql = format!(
        "SELECT id, endpoint_id, received_at_ms, event_id, tenant_id, product_id,
                timestamp_header, skew_ms, sig_status, schema_valid, schema_error,
                attempt_seq, response_status, simulated_delay_ms, ack_receipt_no, payload_bytes
         FROM callback_deliveries
         WHERE {}
         ORDER BY received_at_ms ASC, id ASC",
        clauses.join(" AND ")
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(rusqlite::params_from_iter(vals.iter()), |row| {
        Ok(DeliveryAnalyticsRow {
            id: row.get(0)?,
            endpoint_id: row.get(1)?,
            received_at_ms: row.get(2)?,
            event_id: row.get(3)?,
            tenant_id: row.get(4)?,
            product_id: row.get(5)?,
            timestamp_header: row.get(6)?,
            skew_ms: row.get(7)?,
            sig_status: row.get(8)?,
            schema_valid: row.get::<_, i64>(9)? != 0,
            schema_error: row.get(10)?,
            attempt_seq: row.get(11)?,
            response_status: row.get(12)?,
            simulated_delay_ms: row.get(13)?,
            ack_receipt_no: row.get(14)?,
            payload_bytes: row.get(15)?,
        })
    })?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(StoreError::from)
}

/// Count how many `expected_event_ids` have at least one valid, 2xx-acked delivery
/// across `endpoint_ids` since `since_ms`.
///
/// # Errors
///
/// Returns storage error on query failure.
pub fn count_acked_events<S: std::hash::BuildHasher>(
    conn: &Connection,
    endpoint_ids: &[String],
    since_ms: i64,
    expected_event_ids: &HashSet<String, S>,
) -> Result<usize, StoreError> {
    if endpoint_ids.is_empty() || expected_event_ids.is_empty() {
        return Ok(0);
    }
    let placeholders = vec!["?"; endpoint_ids.len()].join(", ");
    let mut vals: Vec<rusqlite::types::Value> =
        endpoint_ids.iter().cloned().map(Into::into).collect();
    vals.push(since_ms.into());
    let sql = format!(
        "SELECT DISTINCT event_id FROM callback_deliveries
         WHERE endpoint_id IN ({placeholders})
           AND received_at_ms >= ?
           AND sig_status = 'valid'
           AND response_status >= 200
           AND response_status < 300
           AND event_id IS NOT NULL"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(rusqlite::params_from_iter(vals.iter()), |row| {
        row.get::<_, String>(0)
    })?;
    let mut matched = 0usize;
    for row in rows {
        if expected_event_ids.contains(&row?) {
            matched += 1;
        }
    }
    Ok(matched)
}

/// Enforce `retain_days` and `max_retain_rows` across all callback endpoints.
///
/// # Errors
///
/// Returns storage error if cleanup queries fail.
pub fn sweep_retention(conn: &Connection) -> Result<(), StoreError> {
    let now = now_ms()?;
    let mut stmt =
        conn.prepare("SELECT id, max_retain_rows, retain_days FROM callback_endpoints")?;
    let endpoints: Vec<(String, i64, Option<i64>)> = stmt
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);

    for (ep_id, max_rows, retain_days) in endpoints {
        if let Some(days) = retain_days.filter(|d| *d > 0) {
            let cutoff = now.saturating_sub(days.saturating_mul(86_400_000));
            conn.execute(
                "DELETE FROM callback_deliveries WHERE endpoint_id = ?1 AND received_at_ms < ?2",
                params![ep_id, cutoff],
            )?;
        }
        if max_rows > 0 {
            conn.execute(
                "DELETE FROM callback_deliveries
                 WHERE endpoint_id = ?1
                   AND id NOT IN (
                       SELECT id FROM callback_deliveries
                       WHERE endpoint_id = ?1
                       ORDER BY id DESC
                       LIMIT ?2
                   )",
                params![ep_id, max_rows],
            )?;
        }
    }
    Ok(())
}

fn summary_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<CallbackDeliverySummary> {
    let upstream_success_raw: Option<i64> = row.get(8)?;
    Ok(CallbackDeliverySummary {
        id: row.get(0)?,
        endpoint_id: row.get(1)?,
        received_at_ms: row.get(2)?,
        remote_addr: row.get(3)?,
        event_id: row.get(4)?,
        tenant_id: row.get(5)?,
        product_id: row.get(6)?,
        upstream_status: row.get(7)?,
        upstream_success: upstream_success_raw.map(|v| v != 0),
        declared_response_bytes: row.get(9)?,
        body_encoding: row.get(10)?,
        skew_ms: row.get(11)?,
        sig_status: row.get(12)?,
        schema_valid: row.get::<_, i64>(13)? != 0,
        schema_error: row.get(14)?,
        attempt_seq: row.get(15)?,
        response_status: row.get(16)?,
        simulated_delay_ms: row.get(17)?,
        ack_receipt_no: row.get(18)?,
        payload_bytes: row.get(19)?,
        payload_truncated: row.get::<_, i64>(20)? != 0,
    })
}

fn map_slug_conflict(err: rusqlite::Error, slug: &str) -> StoreError {
    if let rusqlite::Error::SqliteFailure(inner, _) = &err
        && inner.code == rusqlite::ErrorCode::ConstraintViolation
    {
        return StoreError::conflict(format!("callback endpoint slug '{slug}' already exists"));
    }
    StoreError::from(err)
}
