//! HTTP handlers for callback receiving endpoints, forensic deliveries,
//! standalone endpoint reports, and HMAC-verified cross-machine ingest.

use std::time::Duration;

use axum::Json;
use axum::body::Bytes;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use hmac::{Hmac, KeyInit, Mac};
use rand::RngExt;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::Sha256;
use subtle::ConstantTimeEq;

use super::error::ApiError;
use super::server::{AppState, require_ready_auth};
use crate::db::callbacks::{
    ACK_PRESET_BANK_RISK, ACK_PRESET_CUSTOM, ACK_PRESET_LOGISTICS_EDI, CallbackDeliveryDetail,
    CallbackEndpointInput, CallbackEndpointRecord, CallbackEndpointView, DeliveriesQuery,
    FAULT_ALWAYS_FAIL, FAULT_FAIL_FIRST_N, FAULT_PROBABILISTIC, NewCallbackDelivery,
    PROTOCOL_HTTP_HMAC, PROTOCOL_MAZBRI, SIG_STATUS_INVALID_MAC, SIG_STATUS_MISSING_HEADERS,
    SIG_STATUS_TIMESTAMP_EXPIRED, SIG_STATUS_VALID, clear_deliveries, create_endpoint,
    delete_endpoint, get_delivery, get_endpoint, get_endpoint_by_slug, insert_delivery,
    list_deliveries, list_endpoints, next_attempt_seq, update_endpoint,
};

type HmacSha256 = Hmac<Sha256>;

/// Maximum stored payload body size per delivery row (256 KiB; full wire body up to 2 MiB is still verified).
const MAX_STORED_PAYLOAD_BYTES: usize = 256 * 1024;

/// Query string for `GET /api/v1/callbacks/endpoints/{id}/report`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EndpointReportQuery {
    pub from_ms: Option<i64>,
    pub to_ms: Option<i64>,
}

/// `GET /api/v1/callbacks/endpoints`
///
/// # Errors
///
/// Returns authentication or storage errors.
pub async fn list_callback_endpoints(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<CallbackEndpointView>>, ApiError> {
    require_ready_auth(&state, &headers)?;
    let conn = state.lock_db()?;
    Ok(Json(list_endpoints(&conn)?))
}

/// `POST /api/v1/callbacks/endpoints`
///
/// # Errors
///
/// Returns authentication, validation, conflict, or storage errors.
pub async fn create_callback_endpoint(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<CallbackEndpointInput>,
) -> Result<(StatusCode, Json<CallbackEndpointView>), ApiError> {
    require_ready_auth(&state, &headers)?;
    let conn = state.lock_db()?;
    let created = create_endpoint(&conn, &input)?;
    Ok((StatusCode::CREATED, Json(created)))
}

/// `GET /api/v1/callbacks/endpoints/{id}`
///
/// # Errors
///
/// Returns authentication, not-found, or storage errors.
pub async fn get_callback_endpoint(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<CallbackEndpointView>, ApiError> {
    require_ready_auth(&state, &headers)?;
    let conn = state.lock_db()?;
    Ok(Json(get_endpoint(&conn, &id)?))
}

/// `PUT /api/v1/callbacks/endpoints/{id}`
///
/// # Errors
///
/// Returns authentication, validation, not-found, conflict, or storage errors.
pub async fn update_callback_endpoint(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(input): Json<CallbackEndpointInput>,
) -> Result<Json<CallbackEndpointView>, ApiError> {
    require_ready_auth(&state, &headers)?;
    let conn = state.lock_db()?;
    Ok(Json(update_endpoint(&conn, &id, &input)?))
}

/// `DELETE /api/v1/callbacks/endpoints/{id}`
///
/// # Errors
///
/// Returns authentication, not-found, or storage errors.
pub async fn delete_callback_endpoint(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    require_ready_auth(&state, &headers)?;
    let conn = state.lock_db()?;
    delete_endpoint(&conn, &id)?;
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /api/v1/callbacks/endpoints/{id}/deliveries`
///
/// # Errors
///
/// Returns authentication, validation, not-found, or storage errors.
pub async fn list_callback_deliveries(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    query: Result<Query<DeliveriesQuery>, QueryRejection>,
) -> Result<Json<Value>, ApiError> {
    require_ready_auth(&state, &headers)?;
    let Query(query) = query?;
    let conn = state.lock_db()?;
    let (items, next_after_id, total) = list_deliveries(&conn, &id, &query)?;
    Ok(Json(json!({
        "items": items,
        "total": total,
        "next_after_id": next_after_id,
    })))
}

/// `DELETE /api/v1/callbacks/endpoints/{id}/deliveries`
///
/// # Errors
///
/// Returns authentication, not-found, or storage errors.
pub async fn clear_callback_deliveries(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require_ready_auth(&state, &headers)?;
    let conn = state.lock_db()?;
    let deleted = clear_deliveries(&conn, &id)?;
    Ok(Json(json!({ "deleted": deleted })))
}

/// `GET /api/v1/callbacks/deliveries/{id}`
///
/// # Errors
///
/// Returns authentication, not-found, or storage errors.
pub async fn get_callback_delivery(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<Json<CallbackDeliveryDetail>, ApiError> {
    require_ready_auth(&state, &headers)?;
    let conn = state.lock_db()?;
    Ok(Json(get_delivery(&conn, id)?))
}

/// `GET /api/v1/callbacks/endpoints/{id}/report`
///
/// # Errors
///
/// Returns authentication, validation, not-found, or storage errors.
pub async fn get_callback_endpoint_report(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    query: Result<Query<EndpointReportQuery>, QueryRejection>,
) -> Result<Json<Value>, ApiError> {
    require_ready_auth(&state, &headers)?;
    let Query(query) = query?;
    let conn = state.lock_db()?;
    let report =
        crate::report::callbacks::build_endpoint_report(&conn, &id, query.from_ms, query.to_ms)?;
    Ok(Json(report))
}

/// `POST /api/v1/callbacks/ingest/{slug}` (unauthenticated; HMAC-SHA256 verified).
///
/// # Errors
///
/// Returns 404 if slug is unknown or disabled, or 500 on storage failure.
#[allow(clippy::too_many_lines)]
pub async fn ingest_callback(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let received_at_ms = i64::try_from(crate::db::unix_now_ms().unwrap_or(0)).unwrap_or(0);
    let ep = {
        let conn = state.lock_db()?;
        get_endpoint_by_slug(&conn, slug.trim())?
    };
    if !ep.enabled {
        return Err(ApiError::not_found(format!(
            "callback endpoint '{slug}' is disabled"
        )));
    }

    let remote_addr = headers
        .get("x-forwarded-for")
        .or_else(|| headers.get("x-real-ip"))
        .and_then(|v| v.to_str().ok())
        .map(|s| s.split(',').next().unwrap_or(s).trim().to_string());

    let raw_body_str = std::str::from_utf8(&body).ok();
    let parsed_json: Option<Value> = raw_body_str.and_then(|s| serde_json::from_str(s).ok());

    let (sig_header_val, ts_header_val, skew_ms, sig_status) =
        verify_signature(&ep, &headers, &body, received_at_ms);

    let extracted = extract_payload_fields(&ep, &headers, parsed_json.as_ref());
    let (schema_valid, schema_error) = validate_payload_schema(&ep, parsed_json.as_ref());

    let serialized_headers = serialize_headers(&headers);
    let payload_bytes = i64::try_from(body.len()).unwrap_or(i64::MAX);
    let (stored_body, payload_truncated) = truncate_body(&body);

    // Atomically read attempt_seq and decide outcome while keeping latency sleep outside the DB lock.
    let (attempt_seq, response_status, delay_ms, ack_receipt_no, ack_body) = {
        let conn = state.lock_db()?;
        let attempt_seq = next_attempt_seq(&conn, &ep.id, extracted.event_id.as_deref())?;
        let receipt_no = format!(
            "{:012X}{:04X}",
            u64::try_from(received_at_ms.max(0)).unwrap_or(0) & 0xFFFF_FFFF_FFFF,
            u64::try_from(attempt_seq.max(0)).unwrap_or(0) & 0xFFFF
        );

        let (resp_status, sim_delay_ms, resp_body) = decide_response(
            &ep,
            sig_status,
            attempt_seq,
            received_at_ms,
            &receipt_no,
            &extracted,
        );

        insert_delivery(
            &conn,
            &NewCallbackDelivery {
                endpoint_id: &ep.id,
                received_at_ms,
                remote_addr: remote_addr.as_deref(),
                event_id: extracted.event_id.as_deref(),
                tenant_id: extracted.tenant_id.as_deref(),
                product_id: extracted.product_id.as_deref(),
                upstream_status: extracted.upstream_status,
                upstream_success: extracted.upstream_success,
                declared_response_bytes: extracted.declared_response_bytes,
                body_encoding: extracted.body_encoding.as_deref(),
                signature_header: sig_header_val.as_deref(),
                timestamp_header: ts_header_val.as_deref(),
                skew_ms,
                sig_status,
                schema_valid,
                schema_error: schema_error.as_deref(),
                attempt_seq,
                response_status: i64::from(resp_status),
                simulated_delay_ms: i64::try_from(sim_delay_ms).unwrap_or(i64::MAX),
                ack_receipt_no: (200..300)
                    .contains(&resp_status)
                    .then_some(receipt_no.as_str()),
                ack_body: Some(&resp_body),
                payload_bytes,
                headers_json: &serialized_headers,
                payload_body: &stored_body,
                payload_truncated,
            },
        )?;
        (
            attempt_seq,
            resp_status,
            sim_delay_ms,
            receipt_no,
            resp_body,
        )
    };

    if delay_ms > 0 {
        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
    }

    let status = StatusCode::from_u16(response_status).unwrap_or(StatusCode::OK);
    let mut resp_headers = HeaderMap::new();
    resp_headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    if let Ok(v) = HeaderValue::from_str(&attempt_seq.to_string()) {
        resp_headers.insert("x-callback-attempt-seq", v);
    }
    if (200..300).contains(&response_status)
        && let Ok(v) = HeaderValue::from_str(&ack_receipt_no)
    {
        resp_headers.insert("x-callback-receipt-no", v);
    }
    Ok((status, resp_headers, ack_body).into_response())
}

struct ExtractedFields {
    event_id: Option<String>,
    tenant_id: Option<String>,
    product_id: Option<String>,
    upstream_status: Option<i64>,
    upstream_success: Option<bool>,
    declared_response_bytes: Option<i64>,
    body_encoding: Option<String>,
}

fn verify_signature(
    ep: &CallbackEndpointRecord,
    headers: &HeaderMap,
    raw_body: &[u8],
    received_at_ms: i64,
) -> (Option<String>, Option<String>, Option<i64>, &'static str) {
    let (sig_hdr_name, ts_hdr_name, encoding) = if ep.protocol == PROTOCOL_HTTP_HMAC {
        (
            ep.protocol_config.signature_header.as_str(),
            ep.protocol_config.timestamp_header.as_str(),
            ep.protocol_config.signature_encoding.as_str(),
        )
    } else {
        ("x-mazbri-signature", "x-mazbri-timestamp", "hex")
    };

    let sig_val = get_header_ci(headers, sig_hdr_name);
    let ts_val = get_header_ci(headers, ts_hdr_name);

    let (Some(sig_str), Some(ts_str)) = (sig_val.as_deref(), ts_val.as_deref()) else {
        return (sig_val, ts_val, None, SIG_STATUS_MISSING_HEADERS);
    };
    let Ok(ts_secs) = ts_str.trim().parse::<i64>() else {
        return (sig_val, ts_val, None, SIG_STATUS_MISSING_HEADERS);
    };

    let now_secs = received_at_ms / 1000;
    let skew_ms = received_at_ms.saturating_sub(ts_secs.saturating_mul(1000));
    if (now_secs - ts_secs).abs() > ep.max_skew_secs {
        return (sig_val, ts_val, Some(skew_ms), SIG_STATUS_TIMESTAMP_EXPIRED);
    }

    let Ok(body_utf8) = std::str::from_utf8(raw_body) else {
        return (sig_val, ts_val, Some(skew_ms), SIG_STATUS_INVALID_MAC);
    };

    let Ok(mut mac) = HmacSha256::new_from_slice(ep.secret_key.as_bytes()) else {
        return (sig_val, ts_val, Some(skew_ms), SIG_STATUS_INVALID_MAC);
    };
    mac.update(ts_str.trim().as_bytes());
    mac.update(b".");
    mac.update(body_utf8.as_bytes());
    let expected_bytes = mac.finalize().into_bytes();

    let expected_str = if encoding == "base64" {
        base64::engine::general_purpose::STANDARD.encode(expected_bytes)
    } else {
        hex::encode(expected_bytes)
    };

    let presented = sig_str
        .trim()
        .strip_prefix("sha256=")
        .unwrap_or_else(|| sig_str.trim());
    let matched = if encoding == "base64" {
        presented.as_bytes().ct_eq(expected_str.as_bytes())
    } else {
        presented
            .to_ascii_lowercase()
            .as_bytes()
            .ct_eq(expected_str.as_bytes())
    };

    if bool::from(matched) {
        (sig_val, ts_val, Some(skew_ms), SIG_STATUS_VALID)
    } else {
        (sig_val, ts_val, Some(skew_ms), SIG_STATUS_INVALID_MAC)
    }
}

fn extract_payload_fields(
    ep: &CallbackEndpointRecord,
    headers: &HeaderMap,
    json_body: Option<&Value>,
) -> ExtractedFields {
    let event_id = if ep.protocol == PROTOCOL_HTTP_HMAC {
        ep.protocol_config
            .event_id_header
            .as_deref()
            .filter(|h| !h.trim().is_empty())
            .and_then(|h| get_header_ci(headers, h))
            .or_else(|| {
                let path = ep
                    .protocol_config
                    .event_id_path
                    .as_deref()
                    .unwrap_or("event_id");
                json_body.and_then(|v| json_path_string(v, path))
            })
    } else {
        json_body.and_then(|v| json_path_string(v, "event_id"))
    };

    ExtractedFields {
        event_id,
        tenant_id: json_body.and_then(|v| json_path_string(v, "tenant_id")),
        product_id: json_body.and_then(|v| json_path_string(v, "product_id")),
        upstream_status: json_body.and_then(|v| v.get("status")?.as_i64()),
        upstream_success: json_body.and_then(|v| v.get("success")?.as_bool()),
        declared_response_bytes: json_body.and_then(|v| v.get("response_bytes")?.as_i64()),
        body_encoding: json_body.and_then(|v| json_path_string(v, "body_encoding")),
    }
}

fn validate_payload_schema(
    ep: &CallbackEndpointRecord,
    json_body: Option<&Value>,
) -> (bool, Option<String>) {
    let Some(val) = json_body else {
        return (false, Some("payload is not valid JSON".to_string()));
    };
    let Some(obj) = val.as_object() else {
        return (
            false,
            Some("payload root must be a JSON object".to_string()),
        );
    };
    if ep.protocol != PROTOCOL_MAZBRI {
        return (true, None);
    }
    let mut missing = Vec::new();
    for key in [
        "event_id",
        "tenant_id",
        "product_id",
        "status",
        "success",
        "data",
        "response_bytes",
        "body_encoding",
    ] {
        if !obj.contains_key(key) {
            missing.push(key);
        }
    }
    if !missing.is_empty() {
        return (
            false,
            Some(format!("missing required fields: {}", missing.join(", "))),
        );
    }
    if obj
        .get("event_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .is_none_or(str::is_empty)
    {
        return (
            false,
            Some("event_id must be a non-empty string".to_string()),
        );
    }
    if obj.get("status").and_then(Value::as_i64).is_none() {
        return (false, Some("status must be an integer".to_string()));
    }
    let Some(success) = obj.get("success").and_then(Value::as_bool) else {
        return (false, Some("success must be a boolean".to_string()));
    };
    if obj.get("response_bytes").and_then(Value::as_u64).is_none() {
        return (
            false,
            Some("response_bytes must be a non-negative integer".to_string()),
        );
    }
    if obj
        .get("body_encoding")
        .and_then(Value::as_str)
        .map(str::trim)
        .is_none_or(str::is_empty)
    {
        return (
            false,
            Some("body_encoding must be a non-empty string".to_string()),
        );
    }
    if success && obj.get("data").is_none_or(Value::is_null) {
        return (
            false,
            Some("data must be non-null when success is true".to_string()),
        );
    }
    (true, None)
}

fn decide_response(
    ep: &CallbackEndpointRecord,
    sig_status: &str,
    attempt_seq: i64,
    received_at_ms: i64,
    receipt_no: &str,
    extracted: &ExtractedFields,
) -> (u16, u64, String) {
    let event_id = extracted.event_id.as_deref().unwrap_or("");
    if ep.reject_invalid_sig && sig_status != SIG_STATUS_VALID {
        let body = json!({
            "code": "CALLBACK_SIGNATURE_INVALID",
            "reason": sig_status,
            "eventId": event_id,
        })
        .to_string();
        return (401, 0, body);
    }

    let base_delay = sample_latency_ms(ep.latency_min_ms, ep.latency_max_ms);
    let fp = &ep.fault_policy;
    match fp.mode.as_str() {
        FAULT_FAIL_FIRST_N => {
            let n = i64::from(fp.fail_count.unwrap_or(1));
            if attempt_seq <= n {
                let status = fp.fail_status.unwrap_or(503);
                let extra = fp.timeout_delay_ms.unwrap_or(0);
                let body = json!({
                    "code": "DOWNSTREAM_BUSY",
                    "retryable": true,
                    "eventId": event_id,
                    "attemptSeq": attempt_seq,
                })
                .to_string();
                return (status, base_delay.saturating_add(extra), body);
            }
        }
        FAULT_ALWAYS_FAIL => {
            let status = fp.fail_status.unwrap_or(500);
            let extra = fp.timeout_delay_ms.unwrap_or(0);
            let body = json!({
                "code": "DOWNSTREAM_ERROR",
                "retryable": true,
                "eventId": event_id,
                "attemptSeq": attempt_seq,
            })
            .to_string();
            return (status, base_delay.saturating_add(extra), body);
        }
        FAULT_PROBABILISTIC => {
            let mut rng = rand::rng();
            let slow_extra = if fp.slow_rate.is_some_and(|r| rng.random::<f64>() < r) {
                fp.slow_delay_ms.unwrap_or(500)
            } else {
                0
            };
            if fp.error_rate.is_some_and(|r| rng.random::<f64>() < r) {
                let status = fp.error_status.unwrap_or(503);
                let body = json!({
                    "code": "DOWNSTREAM_BUSY",
                    "retryable": true,
                    "eventId": event_id,
                    "attemptSeq": attempt_seq,
                })
                .to_string();
                return (status, base_delay.saturating_add(slow_extra), body);
            }
            let ack = render_ack_body(ep, attempt_seq, received_at_ms, receipt_no, extracted);
            return (200, base_delay.saturating_add(slow_extra), ack);
        }
        _ => {}
    }

    let ack = render_ack_body(ep, attempt_seq, received_at_ms, receipt_no, extracted);
    (200, base_delay, ack)
}

fn render_ack_body(
    ep: &CallbackEndpointRecord,
    attempt_seq: i64,
    received_at_ms: i64,
    receipt_no: &str,
    extracted: &ExtractedFields,
) -> String {
    let event_id = extracted.event_id.as_deref().unwrap_or("");
    let tenant_id = extracted.tenant_id.as_deref().unwrap_or("");
    let product_id = extracted.product_id.as_deref().unwrap_or("");
    let replay = attempt_seq > 1;

    if ep.ack_preset == ACK_PRESET_CUSTOM
        && let Some(tpl) = ep
            .ack_template_json
            .as_deref()
            .filter(|s| !s.trim().is_empty())
    {
        return tpl
            .replace("{{event_id}}", event_id)
            .replace("{{tenant_id}}", tenant_id)
            .replace("{{product_id}}", product_id)
            .replace("{{receipt_no}}", receipt_no)
            .replace("{{attempt_seq}}", &attempt_seq.to_string())
            .replace("{{received_at_ms}}", &received_at_ms.to_string())
            .replace(
                "{{idempotent_replay}}",
                if replay { "true" } else { "false" },
            );
    }

    match ep.ack_preset.as_str() {
        ACK_PRESET_BANK_RISK => json!({
            "code": "RISK_DECISION_ARCHIVED",
            "receiptNo": format!("BNK-{receipt_no}"),
            "eventId": event_id,
            "tenantId": tenant_id,
            "productId": product_id,
            "ruleEngineVersion": "2026.4-prod",
            "decisionStatus": "COMMITTED",
            "idempotentReplay": replay,
            "attemptSeq": attempt_seq,
            "processedAt": received_at_ms,
        })
        .to_string(),
        ACK_PRESET_LOGISTICS_EDI => json!({
            "code": "EDI_WAYBILL_SIGNED",
            "receiptNo": format!("LOG-{receipt_no}"),
            "confirmNo": format!("WB-{receipt_no}"),
            "eventId": event_id,
            "productId": product_id,
            "signStatus": "SIGNED",
            "idempotentReplay": replay,
            "attemptSeq": attempt_seq,
            "processedAt": received_at_ms,
        })
        .to_string(),
        _ => json!({
            "code": "ACK_COMMITTED",
            "receiptNo": format!("INS-{receipt_no}"),
            "eventId": event_id,
            "productId": product_id,
            "archiveStatus": "SETTLED",
            "idempotentReplay": replay,
            "attemptSeq": attempt_seq,
            "processedAt": received_at_ms,
        })
        .to_string(),
    }
}

fn sample_latency_ms(min_ms: i64, max_ms: i64) -> u64 {
    let lo = u64::try_from(min_ms.max(0)).unwrap_or(0);
    let hi = u64::try_from(max_ms.max(min_ms).max(0)).unwrap_or(lo);
    if hi <= lo {
        lo
    } else {
        rand::rng().random_range(lo..=hi)
    }
}

fn get_header_ci(headers: &HeaderMap, name: &str) -> Option<String> {
    let target = name.trim().to_ascii_lowercase();
    for (k, v) in headers {
        if k.as_str().eq_ignore_ascii_case(&target)
            && let Ok(s) = v.to_str()
        {
            return Some(s.to_string());
        }
    }
    None
}

fn json_path_string(val: &Value, path: &str) -> Option<String> {
    let mut cur = val;
    for seg in path.trim().trim_start_matches("$.").split('.') {
        if seg.is_empty() {
            continue;
        }
        cur = cur.get(seg)?;
    }
    match cur {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn serialize_headers(headers: &HeaderMap) -> String {
    let pairs: Vec<(String, String)> = headers
        .iter()
        .map(|(k, v)| {
            let name = k.as_str().to_string();
            let val = if matches!(
                name.to_ascii_lowercase().as_str(),
                "authorization" | "cookie" | "x-api-key"
            ) {
                "******".to_string()
            } else {
                v.to_str().unwrap_or("<binary>").to_string()
            };
            (name, val)
        })
        .collect();
    serde_json::to_string(&pairs).unwrap_or_else(|_| "[]".to_string())
}

fn truncate_body(body: &[u8]) -> (String, bool) {
    if body.len() <= MAX_STORED_PAYLOAD_BYTES {
        (String::from_utf8_lossy(body).into_owned(), false)
    } else {
        (
            String::from_utf8_lossy(&body[..MAX_STORED_PAYLOAD_BYTES]).into_owned(),
            true,
        )
    }
}
