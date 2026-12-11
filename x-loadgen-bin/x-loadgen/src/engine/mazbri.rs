//! mazbri gateway protocol: token exchange, sealed gateway calls, decoded judging.
//!
//! Per tenant the executor keeps one [`TokenBroker`] (`POST {base}/auth/token`,
//! single-flight, refreshed `token_refresh_skew_secs` before expiry) and one
//! [`GatewaySession`] built from the page-entered settings. Each request:
//!
//! 1. renders the request into a [`GatewayRequest`] (with Hoppscotch `<<var>>` / `{{seq}}` interpolation);
//! 2. seals it (`request` / `full`) into a mazbri transport envelope;
//! 3. sends `POST {base}/api/v1/gateway` with `Authorization: Bearer`;
//! 4. decodes the response (opening the envelope under `full`) and judges the
//!    decrypted `data`. Latency covers sealing, the call, and decoding.

use std::collections::BTreeMap;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow};
use rand::RngExt;
use reqwest::Client;
use serde_json::Value;
use x_loadgen_sdk::{
    Error as SdkError, GATEWAY_INVOKE_PATH, GatewayRequest, GatewayResponseEnvelope,
    GatewaySession, TOKEN_PATH, parse_token_response, token_request_body,
};

use crate::capture::Captures;
use crate::db::workspace::{RequestBodySpec, TenantSpec};
use crate::engine::metrics::unix_now_ms;
use crate::engine::token::{CachedToken, RefreshFn, TokenBroker, TokenError, box_refresh};
use crate::engine::transport::{
    CachedGatewayBody, ExecOutcome, PreparedRequest, RequestIds, active_kv_pairs, apply_judge,
    elapsed_us, failed_outcome, failure_body_text, join_url, response_request_id, urlencoding_lite,
};
use crate::expect::judge;
use crate::vars::{RuntimeVars, render_str};

/// Shortest token lifetime used after subtracting the refresh skew.
const MIN_TOKEN_LIFETIME: Duration = Duration::from_secs(1);
/// Upper bound on a cached token lifetime (guards `Instant` overflow).
const MAX_TOKEN_LIFETIME: Duration = Duration::from_hours(24);
/// Maximum transient retries inside a single token refresh attempt.
const MAX_TOKEN_REFRESH_RETRIES: usize = 2;

/// Current Unix timestamp in seconds.
#[must_use]
pub(crate) fn unix_now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// Credentials and codec for one mazbri tenant against one gateway URL.
pub struct MazbriTenant {
    invoke_url: String,
    session: GatewaySession,
    broker: TokenBroker,
}

impl MazbriTenant {
    /// Build the session (validating every field) and the token broker.
    ///
    /// # Errors
    ///
    /// Returns an error naming the tenant when its settings are invalid or the
    /// `api_key` is missing; key material never appears in the message.
    pub fn new(
        client: &Client,
        base_url: &str,
        tenant: &TenantSpec,
        skew: Duration,
    ) -> Result<Self> {
        let session = tenant
            .settings()
            .session()
            .map_err(|error| anyhow!("tenant {}: {error}", tenant.name))?;
        let api_key = tenant
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|key| !key.is_empty())
            .with_context(|| format!("tenant {} has no api_key", tenant.name))?
            .to_string();
        let refresh = token_refresher(
            client.clone(),
            join_url(base_url, TOKEN_PATH),
            api_key,
            skew,
        );
        Ok(Self {
            invoke_url: join_url(base_url, GATEWAY_INVOKE_PATH),
            session,
            broker: TokenBroker::new(refresh),
        })
    }

    /// Execute one request call through the gateway.
    pub async fn execute(
        &self,
        client: &Client,
        req: &PreparedRequest,
        ids: &RequestIds,
        runtime: &RuntimeVars,
        pool_idx: Option<usize>,
        customer_name: Option<String>,
    ) -> ExecOutcome {
        let token_wait = Instant::now();
        let token = match self.broker.get().await {
            Ok(token) => token,
            Err(TokenError(message)) => {
                let wait_us = elapsed_us(token_wait);
                let now = unix_now_ms();
                let mut failed = failed_outcome(
                    now,
                    now,
                    0,
                    ids,
                    Some("token_refresh".into()),
                    Some(message),
                    None,
                    customer_name,
                );
                failed.protocol = crate::db::workspace::PROTOCOL_MAZBRI.to_string();
                failed.http_method = Some(req.method.as_str().to_string());
                failed.token_wait_us = Some(wait_us);
                return failed;
            }
        };
        // A single-flight refresh can stall every caller; charge that wait as
        // queueing delay (it is not part of the wire latency itself).
        let pre_send_wait_us = u64::try_from(token_wait.elapsed().as_micros()).unwrap_or(u64::MAX);
        let mut outcome = self
            .execute_with_token(client, req, &token, ids, runtime, pool_idx, customer_name)
            .await;
        outcome.pre_send_wait_us = pre_send_wait_us;
        outcome.token_wait_us = i64::try_from(pre_send_wait_us).ok();
        outcome
    }

    #[allow(clippy::too_many_lines, clippy::too_many_arguments)]
    async fn execute_with_token(
        &self,
        client: &Client,
        req: &PreparedRequest,
        token: &str,
        ids: &RequestIds,
        runtime: &RuntimeVars,
        pool_idx: Option<usize>,
        customer_name: Option<String>,
    ) -> ExecOutcome {
        let started = unix_now_ms();
        let seal_started = Instant::now();
        let (request, request_bytes) =
            match self.build_call(client, req, token, ids, runtime, pool_idx) {
                Ok(built) => built,
                // Never reached the wire: latency 0 keeps it out of the histogram.
                Err((class, message)) => {
                    let mut failed = failed_outcome(
                        started,
                        unix_now_ms(),
                        0,
                        ids,
                        Some(class.into()),
                        Some(message),
                        None,
                        customer_name,
                    );
                    failed.protocol = crate::db::workspace::PROTOCOL_MAZBRI.to_string();
                    failed.http_method = Some(req.method.as_str().to_string());
                    failed.crypto_seal_us = Some(elapsed_us(seal_started));
                    return failed;
                }
            };
        let crypto_seal_us = elapsed_us(seal_started);
        // Start the clock after sealing/signing (client-side CPU work).
        let started = unix_now_ms();
        let sent = Instant::now();
        let fail = |class: &str, message: String, status: Option<i64>, ttfb: Option<i64>| {
            let total_us = elapsed_us(sent);
            let mut f = failed_outcome(
                started,
                unix_now_ms(),
                total_us,
                ids,
                Some(class.into()),
                Some(message),
                status,
                customer_name.clone(),
            );
            f.protocol = crate::db::workspace::PROTOCOL_MAZBRI.to_string();
            f.http_method = Some(req.method.as_str().to_string());
            f.request_bytes = Some(request_bytes);
            f.crypto_seal_us = Some(crypto_seal_us);
            f.ttfb_us = ttfb;
            f.transfer_us = ttfb.map(|t| total_us.saturating_sub(t).max(0));
            f
        };
        let response = match request.send().await {
            Ok(response) => response,
            Err(error) => return fail("transport", error.to_string(), None, None),
        };
        let ttfb_us = elapsed_us(sent);
        let http_status = response.status().as_u16();
        if http_status == 401 {
            self.broker.invalidate(token);
        }
        let trace_echo = ids.trace_echo(response.headers());
        let request_id = ids
            .request_id
            .clone()
            .or_else(|| response_request_id(response.headers()));
        let raw = match response.bytes().await {
            Ok(raw) => raw,
            Err(error) => {
                let mut failed = fail(
                    "transport",
                    error.to_string(),
                    Some(i64::from(http_status)),
                    Some(ttfb_us),
                );
                failed.request_id = request_id;
                failed.trace_echo = trace_echo;
                return failed;
            }
        };
        // Stop the clock before decrypting/decoding the response.
        let latency_us = elapsed_us(sent);
        let transfer_us = latency_us.saturating_sub(ttfb_us).max(0);
        let end_unix_ms = unix_now_ms();
        let unseal_started = Instant::now();
        let decoded = self.session.decode_response(http_status, &raw);
        let crypto_unseal_us = elapsed_us(unseal_started);
        let mut outcome = ExecOutcome {
            start_unix_ms: started,
            end_unix_ms,
            latency_us,
            protocol: crate::db::workspace::PROTOCOL_MAZBRI.to_string(),
            http_method: Some(req.method.as_str().to_string()),
            http_status: Some(i64::from(http_status)),
            transport_ok: false,
            expected: false,
            reason: None,
            error_class: None,
            error: None,
            request_bytes: Some(request_bytes),
            response_bytes: i64::try_from(raw.len()).ok(),
            ttfb_us: Some(ttfb_us),
            transfer_us: Some(transfer_us),
            crypto_seal_us: Some(crypto_seal_us),
            crypto_unseal_us: Some(crypto_unseal_us),
            token_wait_us: None,
            request_id,
            trace_id: Some(ids.trace_id()),
            trace_echo,
            captures: Captures::new(),
            failure_body: None,
            body: None,
            customer_name,
            pre_send_wait_us: 0,
        };
        judge_decoded(&mut outcome, decoded, http_status, req, &raw);
        outcome
    }

    /// Render, seal, and sign one gateway call.
    fn build_call(
        &self,
        client: &Client,
        req: &PreparedRequest,
        token: &str,
        ids: &RequestIds,
        runtime: &RuntimeVars,
        pool_idx: Option<usize>,
    ) -> Result<(reqwest::RequestBuilder, i64), (&'static str, String)> {
        let dynamic_plaintext;
        let plaintext: &[u8] = if let Some(cached) = req.static_gateway_plaintext.as_deref() {
            cached
        } else if let Some(idx) = pool_idx
            && let Some(pool) = req.static_gateway_plaintext_pool.as_deref()
            && let Some(cached) = pool.get(idx)
        {
            cached.as_slice()
        } else {
            let gw_req = build_gateway_request(req, runtime, req.pool_body(pool_idx));
            dynamic_plaintext = serde_json::to_vec(&gw_req)
                .map_err(|error| ("config", format!("gateway request: {error}")))?;
            &dynamic_plaintext
        };
        let encoded = self
            .session
            .encode_request(plaintext, unix_now_secs())
            .map_err(|error| ("crypto", format!("seal request: {error}")))?;
        let body_len = i64::try_from(encoded.body.len()).unwrap_or(i64::MAX);
        let mut request = client
            .post(&self.invoke_url)
            .bearer_auth(token)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(encoded.body);
        for (name, value) in ids.headers() {
            request = request.header(name, value);
        }
        if let Some(timeout) = req.timeout {
            request = request.timeout(timeout);
        }
        Ok((request, body_len))
    }
}

/// Render a [`PreparedRequest`] into a [`GatewayRequest`] for `runtime`.
pub(crate) fn build_gateway_request(
    req: &PreparedRequest,
    runtime: &RuntimeVars,
    body_override: Option<&str>,
) -> GatewayRequest {
    let render_map = |pairs: &[(String, String)]| {
        (!pairs.is_empty()).then(|| {
            pairs
                .iter()
                .map(|(key, value)| {
                    (
                        render_str(key, &req.variables, runtime),
                        render_str(value, &req.variables, runtime),
                    )
                })
                .collect::<BTreeMap<_, _>>()
        })
    };

    let body = if body_override.is_some() {
        render_gateway_body(&req.body, &req.variables, runtime, body_override)
    } else {
        match &req.static_gateway_body {
            CachedGatewayBody::Static(cached) => cached.clone(),
            CachedGatewayBody::Dynamic => {
                render_gateway_body(&req.body, &req.variables, runtime, None)
            }
        }
    };

    let raw_ep = render_str(&req.endpoint_template, &req.variables, runtime);
    let path = if raw_ep.is_empty() {
        "/".to_string()
    } else {
        raw_ep
    };
    let product_id = render_str(&req.product_id_template, &req.variables, runtime);

    GatewayRequest {
        product_id,
        path,
        method: req.method.as_str().to_string(),
        query: render_map(&req.params),
        headers: render_map(&req.headers),
        body,
    }
}

pub(crate) fn render_gateway_body(
    body_spec: &RequestBodySpec,
    variables: &BTreeMap<String, String>,
    runtime: &RuntimeVars,
    body_override: Option<&str>,
) -> Option<Value> {
    let ct = body_spec
        .content_type
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("none"));
    let effective_raw = body_override.or(body_spec.body.as_deref());

    match ct {
        Some("application/x-www-form-urlencoded") => {
            let active_form = active_kv_pairs(&body_spec.form);
            if body_override.is_some() || active_form.is_empty() {
                effective_raw.map(|raw| Value::String(render_str(raw, variables, runtime)))
            } else {
                let encoded = active_form
                    .iter()
                    .map(|(k, v)| {
                        format!(
                            "{}={}",
                            urlencoding_lite(&render_str(k, variables, runtime)),
                            urlencoding_lite(&render_str(v, variables, runtime))
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("&");
                Some(Value::String(encoded))
            }
        }
        Some("application/json") | None => effective_raw.filter(|s| !s.is_empty()).map(|text| {
            let rendered = render_str(text, variables, runtime);
            serde_json::from_str(&rendered).unwrap_or(Value::String(rendered))
        }),
        Some(_) => effective_raw.map(|text| Value::String(render_str(text, variables, runtime))),
    }
}

/// Fill `outcome` from the decoded response and run the request expectations.
fn judge_decoded(
    outcome: &mut ExecOutcome,
    decoded: Result<GatewayResponseEnvelope, SdkError>,
    http_status: u16,
    req: &PreparedRequest,
    raw: &[u8],
) {
    let http_ok = (200..300).contains(&http_status);
    // Failed samples keep the decoded envelope (plaintext even under full
    // encryption) or, when it cannot be decoded, the raw response text.
    let mut envelope_text = None;
    let rejection = match decoded {
        Ok(envelope) => {
            outcome.transport_ok = http_ok && envelope.success;
            if outcome.request_id.is_none() {
                outcome.request_id.clone_from(&envelope.request_id);
            }
            let message = rejection_message(&envelope, http_status);
            if !outcome.transport_ok || !req.checks.is_empty() {
                envelope_text = serde_json::to_string(&envelope).ok();
            }
            outcome.body = envelope.data;
            message
        }
        Err(error) if http_ok => {
            outcome.error_class = Some(decode_error_class(&error).into());
            outcome.error = Some(format!("decode response: {error}"));
            outcome.failure_body = Some(failure_body_text(&String::from_utf8_lossy(raw)));
            return;
        }
        Err(_) => format!("gateway rejected the call with HTTP {http_status}"),
    };
    let judgement = judge(
        outcome.transport_ok,
        outcome.body.as_ref(),
        req.transport,
        &req.checks,
    );
    apply_judge(outcome, judgement);
    if !outcome.transport_ok && outcome.error_class.as_deref() == Some("transport") {
        outcome.error = Some(rejection);
    }
    if outcome.failed() {
        let text = envelope_text.unwrap_or_else(|| String::from_utf8_lossy(raw).into_owned());
        outcome.failure_body = Some(failure_body_text(&text));
    }
}

pub(crate) fn compute_token_windows(expires_in: u64, skew: Duration) -> (Duration, Duration) {
    let base_lifetime = Duration::from_secs(expires_in)
        .saturating_sub(skew)
        .clamp(MIN_TOKEN_LIFETIME, MAX_TOKEN_LIFETIME);
    let max_jitter_ms = if skew.is_zero() {
        0
    } else {
        u64::try_from(
            base_lifetime
                .as_millis()
                .div_euclid(10)
                .min(skew.as_millis()),
        )
        .unwrap_or(u64::MAX)
    };
    let jitter = if max_jitter_ms > 0 {
        Duration::from_millis(rand::rng().random_range(0..=max_jitter_ms))
    } else {
        Duration::ZERO
    };
    let refresh_after = base_lifetime.saturating_sub(jitter).max(MIN_TOKEN_LIFETIME);
    let hard_lifetime = Duration::from_secs(expires_in)
        .saturating_sub(Duration::from_secs(5))
        .max(refresh_after)
        .min(MAX_TOKEN_LIFETIME);
    (refresh_after, hard_lifetime)
}

fn token_retry_delay(attempt: usize) -> Duration {
    let (low, high) = if attempt == 0 {
        (80_u64, 160_u64)
    } else {
        (160_u64, 320_u64)
    };
    Duration::from_millis(rand::rng().random_range(low..=high))
}

pub(crate) fn token_refresher(
    client: Client,
    url: String,
    api_key: String,
    skew: Duration,
) -> RefreshFn {
    box_refresh(move || {
        let client = client.clone();
        let url = url.clone();
        let body = token_request_body(&api_key);
        async move {
            for attempt in 0..=MAX_TOKEN_REFRESH_RETRIES {
                let response = match client.post(&url).json(&body).send().await {
                    Ok(response) => response,
                    Err(error) => {
                        if !error.is_timeout() && attempt < MAX_TOKEN_REFRESH_RETRIES {
                            tokio::time::sleep(token_retry_delay(attempt)).await;
                            continue;
                        }
                        return Err(TokenError(format!("token request failed: {error}")));
                    }
                };
                let status = response.status().as_u16();
                let raw = match response.bytes().await {
                    Ok(raw) => raw,
                    Err(error) => {
                        if !error.is_timeout() && attempt < MAX_TOKEN_REFRESH_RETRIES {
                            tokio::time::sleep(token_retry_delay(attempt)).await;
                            continue;
                        }
                        return Err(TokenError(format!("token response failed: {error}")));
                    }
                };
                if status == 503 && attempt < MAX_TOKEN_REFRESH_RETRIES {
                    tokio::time::sleep(token_retry_delay(attempt)).await;
                    continue;
                }
                let issued = parse_token_response(status, &raw)
                    .map_err(|error| TokenError(error.to_string()))?;
                let (refresh_after, hard_lifetime) = compute_token_windows(issued.expires_in, skew);
                let now = Instant::now();
                return Ok(CachedToken {
                    value: issued.access_token,
                    refresh_at: now + refresh_after,
                    hard_expires_at: now + hard_lifetime,
                });
            }
            Err(TokenError("token refresh retries exhausted".into()))
        }
    })
}

fn rejection_message(envelope: &GatewayResponseEnvelope, http_status: u16) -> String {
    envelope.error.clone().unwrap_or_else(|| {
        format!(
            "gateway call failed (HTTP {http_status}, upstream status {})",
            envelope.status
        )
    })
}

pub(crate) fn decode_error_class(error: &SdkError) -> &'static str {
    match error {
        SdkError::Crypto(_) | SdkError::LegacyDenied(_) | SdkError::UnsupportedAlgorithm(_) => {
            "crypto"
        }
        _ => "protocol",
    }
}
