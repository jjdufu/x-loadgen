//! Tenant/request mixing and the dual-protocol (`http` + `mazbri`) request executor.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as FmtWrite;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use rand::RngExt;
use reqwest::header::HeaderMap;
use reqwest::{Client, Method};
use serde_json::Value;
use x_loadgen_sdk::{REQUEST_ID_HEADER, TRACEPARENT_HEADER, TraceParent, new_request_id};

use crate::capture::{self, CaptureSpec, Captures};
use crate::db::TraceEcho;
use crate::db::profiles::LoadConfig;
use crate::db::workspace::{
    HttpAuthSpec, KeyValueRow, PROTOCOL_HTTP, PROTOCOL_MAZBRI, PayloadPoolSpec, RequestBodySpec,
    TlsSpec, non_empty_owned, non_empty_str,
};
use crate::engine::mazbri::MazbriTenant;
use crate::engine::metrics::unix_now_ms;
use crate::engine::snapshot::{ExecutionRequest, ExecutionTarget};
use crate::expect::{FieldCheck, Judge, TransportExpect, judge};
use crate::http::{HttpClientOptions, build_http_client};
use crate::vars::{RuntimeVars, has_runtime_tokens, render_str};

fn hash_seed(seed: u64) -> u64 {
    let mut x = seed.wrapping_add(1).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    x ^= x >> 32;
    x
}

/// Deterministic weighted pick. `seed` is the request index (`next_index`).
#[must_use]
pub fn mix_request_seed(seed: u64, weights: &[u64]) -> usize {
    let total: u64 = weights.iter().copied().sum();
    if total == 0 || weights.is_empty() {
        return 0;
    }
    let r = hash_seed(seed) % total;
    let mut acc = 0_u64;
    for (index, weight) in weights.iter().enumerate() {
        acc = acc.saturating_add(*weight);
        if r < acc {
            return index;
        }
    }
    weights.len() - 1
}

/// Context passed to a [`RequestExecutor`] for a single request.
#[derive(Debug, Clone)]
pub struct RequestCtx {
    pub index: u64,
    pub request_key: String,
    pub product_id: String,
    pub product_name: Option<String>,
    pub tenant_name: Option<String>,
}

/// Prefix of the `X-Request-Id` sent by an interactive single probe.
pub const PROBE_REQUEST_ID_PREFIX: &str = "probe-";

/// Identity of one outgoing request, fixed before anything is sent so a
/// timeout or a dropped connection still has both ids recorded.
///
/// `X-Request-Id` is a `UUIDv7` (`probe-<UUIDv7>` for single probes) and may be
/// switched off for load runs; a W3C `traceparent` with a fresh trace-id is
/// always sent (mazbri protocol: request identity and tracing).
#[derive(Debug, Clone)]
pub struct RequestIds {
    pub request_id: Option<String>,
    pub trace: TraceParent,
}

impl RequestIds {
    /// Ids for one load-run request.
    #[must_use]
    pub fn for_load(include_request_id: bool, sampled: bool) -> Self {
        Self {
            request_id: include_request_id.then(new_request_id),
            trace: TraceParent::generate(sampled),
        }
    }

    /// Ids for one interactive single probe (`probe-<UUIDv7>`).
    #[must_use]
    pub fn for_probe(sampled: bool) -> Self {
        Self {
            request_id: Some(format!("{PROBE_REQUEST_ID_PREFIX}{}", new_request_id())),
            trace: TraceParent::generate(sampled),
        }
    }

    /// Lowercase trace-id recorded with the sample.
    #[must_use]
    pub fn trace_id(&self) -> String {
        self.trace.trace_id()
    }

    /// Request headers carrying the ids (`X-Request-Id` only when enabled).
    #[must_use]
    pub fn headers(&self) -> Vec<(String, String)> {
        let mut out = Vec::with_capacity(2);
        if let Some(rid) = self.request_id.as_deref() {
            out.push(("X-Request-Id".to_string(), rid.to_string()));
        }
        out.push((TRACEPARENT_HEADER.to_string(), self.trace.to_string()));
        out
    }

    /// Compare the response `traceparent` with the one sent.
    #[must_use]
    pub fn trace_echo(&self, response: &HeaderMap) -> TraceEcho {
        let Some(value) = response.get(TRACEPARENT_HEADER) else {
            return TraceEcho::Absent;
        };
        self.compare_traceparent(value.to_str().ok())
    }

    /// Compare a returned `traceparent` value (`None`: not valid text) with the one sent.
    #[must_use]
    pub fn compare_traceparent(&self, value: Option<&str>) -> TraceEcho {
        match value.and_then(TraceParent::parse) {
            Some(echoed) if echoed.same_trace(&self.trace) => TraceEcho::Match,
            _ => TraceEcho::Mismatch,
        }
    }
}

/// Response `X-Request-Id`, used when no id was sent.
#[must_use]
pub fn response_request_id(response: &HeaderMap) -> Option<String> {
    response
        .get(REQUEST_ID_HEADER)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

/// Longest response text kept with a failed sample.
pub const MAX_FAILURE_BODY_BYTES: usize = 2048;

/// `text` cut to [`MAX_FAILURE_BODY_BYTES`] at a character boundary.
#[must_use]
pub fn failure_body_text(text: &str) -> String {
    let mut cut = text.len().min(MAX_FAILURE_BODY_BYTES);
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    text[..cut].to_string()
}

impl ExecOutcome {
    /// Whether this outcome is a failure before run-level expected reasons apply.
    #[must_use]
    pub fn failed(&self) -> bool {
        !self.expected && (!self.transport_ok || self.error_class.is_some())
    }
}

/// Result of a single executed request (no scheduling or metrics).
#[derive(Debug, Clone, Default)]
pub struct ExecOutcome {
    pub start_unix_ms: i64,
    pub end_unix_ms: i64,
    pub latency_us: i64,
    pub protocol: String,
    pub http_method: Option<String>,
    pub http_status: Option<i64>,
    pub transport_ok: bool,
    pub expected: bool,
    pub reason: Option<String>,
    pub error_class: Option<String>,
    pub error: Option<String>,
    pub request_bytes: Option<i64>,
    pub response_bytes: Option<i64>,
    pub ttfb_us: Option<i64>,
    pub transfer_us: Option<i64>,
    pub crypto_seal_us: Option<i64>,
    pub crypto_unseal_us: Option<i64>,
    pub token_wait_us: Option<i64>,
    pub request_id: Option<String>,
    /// Trace-id of the `traceparent` sent with this request.
    pub trace_id: Option<String>,
    /// How the response `traceparent` compared with the one sent.
    pub trace_echo: TraceEcho,
    /// Values read by the request's captures.
    pub captures: Captures,
    /// Response text kept for failed requests only (≤ [`MAX_FAILURE_BODY_BYTES`]).
    pub failure_body: Option<String>,
    pub body: Option<Value>,
    pub customer_name: Option<String>,
    /// Time spent waiting before the request could be sent (for example on a
    /// single-flight token refresh). Not part of `latency_us`; the scheduler
    /// charges it to the latency histogram as queueing delay.
    pub pre_send_wait_us: u64,
}

/// Executes one request (HTTP, mazbri gateway, or a test mock).
pub trait RequestExecutor: Send + Sync {
    /// Run a single request.
    fn execute<'a>(
        &'a self,
        ctx: &'a RequestCtx,
    ) -> Pin<Box<dyn Future<Output = ExecOutcome> + Send + 'a>>;
}

/// A request or tenant entry with a weight used by [`mix_request_seed`].
#[derive(Debug, Clone)]
pub struct Weighted<T> {
    pub weight: u64,
    pub value: T,
}

/// Strategy for choosing the next request or tenant from a weighted pool.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SelectionMode {
    /// Deterministic weighted hash over request index (reproducible regression).
    #[default]
    WeightedDeterministic,
    /// True random weighted draw using thread RNG.
    WeightedRandom,
    /// True uniform random draw ignoring individual weights.
    UniformRandom,
    /// Cyclic sequential order.
    RoundRobin,
}

impl SelectionMode {
    /// Parse from optional serialized name; unknown/missing falls back to `WeightedDeterministic`.
    #[must_use]
    pub fn from_opt_str(raw: Option<&str>) -> Self {
        match raw.map(str::trim) {
            Some("weighted_random") => Self::WeightedRandom,
            Some("uniform_random") => Self::UniformRandom,
            Some("round_robin") => Self::RoundRobin,
            _ => Self::WeightedDeterministic,
        }
    }
}

/// Precompute inclusive prefix sums of `item.weight.max(1)` for `O(log N)` weighted picks.
#[must_use]
pub fn cumulative_weights<T>(items: &[Weighted<T>]) -> Vec<u64> {
    let mut acc = 0_u64;
    items
        .iter()
        .map(|item| {
            acc = acc.saturating_add(item.weight.max(1));
            acc
        })
        .collect()
}

/// Pick an item using deterministic hash mixing without allocating a temporary weight slice.
#[must_use]
pub fn pick_weighted<T>(seed: u64, items: &[Weighted<T>]) -> Option<&T> {
    if items.is_empty() {
        return None;
    }
    let total: u64 = items
        .iter()
        .map(|item| item.weight.max(1))
        .fold(0_u64, u64::saturating_add);
    if total == 0 {
        return Some(&items[0].value);
    }
    let r = hash_seed(seed) % total;
    let mut acc = 0_u64;
    for item in items {
        acc = acc.saturating_add(item.weight.max(1));
        if r < acc {
            return Some(&item.value);
        }
    }
    items.last().map(|item| &item.value)
}

/// Pick an item from `items` according to [`SelectionMode`] using precomputed `cum_weights`.
#[must_use]
pub fn pick_with_mode<'a, T>(
    seed: u64,
    items: &'a [Weighted<T>],
    cum_weights: &[u64],
    mode: SelectionMode,
) -> Option<&'a T> {
    if items.is_empty() {
        return None;
    }
    if items.len() == 1 {
        return Some(&items[0].value);
    }
    match mode {
        SelectionMode::WeightedDeterministic => {
            let total = cum_weights.last().copied().unwrap_or(0);
            if total == 0 {
                return Some(&items[0].value);
            }
            let r = hash_seed(seed) % total;
            let idx = cum_weights.partition_point(|&acc| acc <= r);
            items.get(idx).or_else(|| items.last()).map(|i| &i.value)
        }
        SelectionMode::UniformRandom => {
            let idx = rand::rng().random_range(0..items.len());
            items.get(idx).map(|item| &item.value)
        }
        SelectionMode::RoundRobin => {
            let idx = usize::try_from(seed % (items.len() as u64)).unwrap_or(0);
            items.get(idx).map(|item| &item.value)
        }
        SelectionMode::WeightedRandom => {
            let total = cum_weights.last().copied().unwrap_or(0);
            if total == 0 {
                return Some(&items[0].value);
            }
            let r = rand::rng().random_range(0..total);
            let idx = cum_weights.partition_point(|&acc| acc <= r);
            items.get(idx).or_else(|| items.last()).map(|i| &i.value)
        }
    }
}

/// Executor built from a [`crate::engine::RunSnapshot`].
///
/// Reuses connection pools and per-tenant [`MazbriTenant`] token brokers / sessions
/// across windows, supporting both `http` and `mazbri` requests inside the same
/// workspace or collection.
pub struct HttpExecutor {
    pub(crate) client: Client,
    pub(crate) base_url: Option<String>,
    pub(crate) include_request_id: bool,
    pub(crate) trace_sampled: bool,
    requests: HashMap<String, PreparedRequest>,
    /// Latest value of every capture in this process (`{{captures.<name>}}`).
    captures: Mutex<Arc<Captures>>,
    http_tenants: HashMap<String, Option<String>>,
    mazbri_tenants: HashMap<(String, String), Arc<MazbriTenant>>,
}

pub(crate) enum PreparedMazbriMode {
    Inline {
        tenant_name: String,
        tenant: Arc<MazbriTenant>,
    },
    Environment {
        gateway_base_url: String,
        pinned_tenant: Option<String>,
    },
}

#[derive(Debug, Clone, Default)]
pub(crate) enum CachedGatewayBody {
    #[default]
    Dynamic,
    Static(Option<Value>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PoolSelection {
    Random,
    RoundRobin,
}

pub(crate) enum PreparedPayloadPool {
    Rows {
        selection: PoolSelection,
        rows: Vec<Arc<BTreeMap<String, String>>>,
    },
    Bodies {
        selection: PoolSelection,
        bodies: Vec<String>,
    },
}

impl PreparedPayloadPool {
    pub(crate) fn from_spec(spec: &PayloadPoolSpec) -> Self {
        let selection = if spec.selection.trim() == "round_robin" {
            PoolSelection::RoundRobin
        } else {
            PoolSelection::Random
        };
        if spec.rows.is_empty() {
            Self::Bodies {
                selection,
                bodies: spec.bodies.clone(),
            }
        } else {
            Self::Rows {
                selection,
                rows: spec.rows.iter().cloned().map(Arc::new).collect(),
            }
        }
    }
}

pub(crate) struct PreparedRequest {
    pub(crate) product_id_template: String,
    pub(crate) method: Method,
    pub(crate) endpoint_template: String,
    pub(crate) params: Vec<(String, String)>,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: RequestBodySpec,
    pub(crate) auth: HttpAuthSpec,
    pub(crate) variables: BTreeMap<String, String>,
    pub(crate) timeout: Option<Duration>,
    pub(crate) transport: TransportExpect,
    pub(crate) checks: Vec<FieldCheck>,
    pub(crate) captures: Vec<CaptureSpec>,
    pub(crate) custom_client: Option<Client>,
    pub(crate) mazbri_mode: Option<PreparedMazbriMode>,
    pub(crate) payload_pool: Option<PreparedPayloadPool>,
    pub(crate) rr_counter: AtomicU64,
    pub(crate) static_gateway_body: CachedGatewayBody,
    pub(crate) static_gateway_plaintext: Option<Vec<u8>>,
    pub(crate) static_gateway_plaintext_pool: Option<Vec<Vec<u8>>>,
}

impl PreparedRequest {
    /// Atomically select an index in `payload_pool` according to its selection strategy.
    pub(crate) fn draw_pool_slot(&self) -> Option<usize> {
        let pool = self.payload_pool.as_ref()?;
        let (selection, len) = match pool {
            PreparedPayloadPool::Rows { selection, rows } => (*selection, rows.len()),
            PreparedPayloadPool::Bodies { selection, bodies } => (*selection, bodies.len()),
        };
        if len == 0 {
            return None;
        }
        if len == 1 {
            return Some(0);
        }
        Some(match selection {
            PoolSelection::Random => rand::rng().random_range(0..len),
            PoolSelection::RoundRobin => {
                let n = self.rr_counter.fetch_add(1, Ordering::Relaxed);
                usize::try_from(n % (len as u64)).unwrap_or(0)
            }
        })
    }

    pub(crate) fn pool_row(&self, idx: Option<usize>) -> Option<Arc<BTreeMap<String, String>>> {
        let idx = idx?;
        match self.payload_pool.as_ref()? {
            PreparedPayloadPool::Rows { rows, .. } => rows.get(idx).cloned(),
            PreparedPayloadPool::Bodies { .. } => None,
        }
    }

    pub(crate) fn pool_body(&self, idx: Option<usize>) -> Option<&str> {
        let idx = idx?;
        match self.payload_pool.as_ref()? {
            PreparedPayloadPool::Bodies { bodies, .. } => bodies.get(idx).map(String::as_str),
            PreparedPayloadPool::Rows { .. } => None,
        }
    }

    /// Pre-render static variables and cache parsed JSON `Value` / serialized
    /// `GatewayRequest` bytes when runtime placeholders (`seq`, `$timestamp*`,
    /// `$random*`, `$choice`, `captures.*`, `row.*`) are absent.
    pub(crate) fn init_mazbri_cache(&mut self) {
        let rest_has_rt = has_runtime_tokens(&self.product_id_template)
            || has_runtime_tokens(&self.endpoint_template)
            || self
                .params
                .iter()
                .any(|(k, v)| has_runtime_tokens(k) || has_runtime_tokens(v))
            || self
                .headers
                .iter()
                .any(|(k, v)| has_runtime_tokens(k) || has_runtime_tokens(v));
        let empty_rt = RuntimeVars::empty(0);

        if let Some(pool) = self.payload_pool.as_ref() {
            self.static_gateway_body = CachedGatewayBody::Dynamic;
            self.static_gateway_plaintext = None;
            self.static_gateway_plaintext_pool = None;
            if let PreparedPayloadPool::Bodies { bodies, .. } = pool
                && !rest_has_rt
                && !bodies.iter().any(|b| has_runtime_tokens(b))
            {
                let mut pool_bytes = Vec::with_capacity(bodies.len());
                let mut all_ok = true;
                for body_str in bodies {
                    let gw_req = crate::engine::mazbri::build_gateway_request(
                        self,
                        &empty_rt,
                        Some(body_str),
                    );
                    if let Ok(bytes) = serde_json::to_vec(&gw_req) {
                        pool_bytes.push(bytes);
                    } else {
                        all_ok = false;
                        break;
                    }
                }
                if all_ok {
                    self.static_gateway_plaintext_pool = Some(pool_bytes);
                }
            }
            return;
        }

        let ct = self
            .body
            .content_type
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("none"));
        let body_has_rt = match ct {
            Some("application/x-www-form-urlencoded") => {
                let active_form = active_kv_pairs(&self.body.form);
                if active_form.is_empty() {
                    self.body.body.as_deref().is_some_and(has_runtime_tokens)
                } else {
                    active_form
                        .iter()
                        .any(|(k, v)| has_runtime_tokens(k) || has_runtime_tokens(v))
                }
            }
            _ => self.body.body.as_deref().is_some_and(has_runtime_tokens),
        };
        if !body_has_rt {
            self.static_gateway_body =
                CachedGatewayBody::Static(crate::engine::mazbri::render_gateway_body(
                    &self.body,
                    &self.variables,
                    &empty_rt,
                    None,
                ));
        }
        if !body_has_rt && !rest_has_rt {
            let gw_req = crate::engine::mazbri::build_gateway_request(self, &empty_rt, None);
            self.static_gateway_plaintext = serde_json::to_vec(&gw_req).ok();
        }
    }
}

/// Rendered HTTP wire components shared between load-test execution and Probe (`Send`).
#[derive(Debug, Clone)]
pub(crate) struct RenderedHttpCall {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub basic_auth: Option<(String, String)>,
    pub body_bytes: Option<Vec<u8>>,
    pub content_type: Option<String>,
    pub body_preview: Option<String>,
}

impl HttpExecutor {
    /// Build a client and per-request execution templates from a frozen snapshot.
    ///
    /// # Errors
    ///
    /// Returns an error if the HTTP/TLS client cannot be constructed or any
    /// request / Mazbri session is invalid.
    pub fn from_snapshot(target: &ExecutionTarget, template: &LoadConfig) -> Result<Self> {
        if target.requests.is_empty() {
            bail!("the snapshot has no requests to execute");
        }
        let client = build_client_for_tls(&target.tls, template)?;
        let skew = Duration::from_secs(
            u64::try_from(template.token_refresh_skew_secs.max(0)).unwrap_or(0),
        );

        let mut http_tenants = HashMap::new();
        for tenant in &target.tenants {
            http_tenants.insert(
                tenant.name.trim().to_string(),
                non_empty_owned(tenant.api_key.as_deref()),
            );
        }

        let mut mazbri_tenants: HashMap<(String, String), Arc<MazbriTenant>> = HashMap::new();
        let mut requests = HashMap::with_capacity(target.requests.len());

        for req in &target.requests {
            let prepared =
                prepare_request(req, target, template, &client, skew, &mut mazbri_tenants)?;
            requests.insert(req.id.clone(), prepared);
        }

        Ok(Self {
            client,
            base_url: target.gateway_base_url.clone(),
            include_request_id: template.include_request_id,
            trace_sampled: template.trace_sampled,
            requests,
            captures: Mutex::default(),
            http_tenants,
            mazbri_tenants,
        })
    }
}

pub(crate) fn build_client_for_tls(tls: &TlsSpec, template: &LoadConfig) -> Result<Client> {
    let options = HttpClientOptions {
        connect_timeout_secs: u64::try_from(template.connect_timeout_secs.max(0))
            .unwrap_or(u64::MAX)
            .max(1),
        timeout_secs: u64::try_from(template.timeout_secs.max(0))
            .unwrap_or(u64::MAX)
            .max(1),
        user_agent: format!("x-loadgen/{}", env!("CARGO_PKG_VERSION")),
        client_cert: non_empty_owned(tls.client_cert.as_deref()),
        client_key: non_empty_owned(tls.client_key.as_deref()),
        ca_cert: non_empty_owned(tls.ca_cert.as_deref()),
        insecure_skip_verify: tls.insecure_skip_verify,
        ..HttpClientOptions::new()
    };
    build_http_client(&options)
}

fn prepare_request(
    req: &ExecutionRequest,
    target: &ExecutionTarget,
    template: &LoadConfig,
    default_client: &Client,
    skew: Duration,
    mazbri_tenants: &mut HashMap<(String, String), Arc<MazbriTenant>>,
) -> Result<PreparedRequest> {
    let method = Method::from_bytes(req.method.trim().as_bytes())
        .with_context(|| format!("invalid HTTP method {}", req.method))?;
    let timeout_secs = req.timeout_secs.unwrap_or(template.timeout_secs);
    let timeout = (timeout_secs > 0)
        .then(|| Duration::from_secs(u64::try_from(timeout_secs).unwrap_or(u64::MAX)));
    let transport =
        TransportExpect::parse(&req.assertions.expect_transport).unwrap_or(TransportExpect::Ok);

    let merged_tls = req.tls.overlay_on(&target.tls);
    let custom_client = if merged_tls == target.tls {
        None
    } else {
        Some(build_client_for_tls(&merged_tls, template)?)
    };
    let effective_client = custom_client.as_ref().unwrap_or(default_client);

    let params = active_kv_pairs(&req.params);
    let headers = active_kv_pairs(&req.headers);

    let mazbri_mode = match req.protocol.as_str() {
        PROTOCOL_HTTP => None,
        PROTOCOL_MAZBRI => Some(prepare_mazbri_mode(
            req,
            target,
            effective_client,
            skew,
            mazbri_tenants,
        )?),
        other => bail!("unsupported request protocol {other:?}"),
    };

    let payload_pool = req
        .payload_pool
        .as_ref()
        .map(PreparedPayloadPool::from_spec);
    let mut prepared = PreparedRequest {
        product_id_template: req.mazbri.product_id.clone(),
        method,
        endpoint_template: req.endpoint.clone(),
        params,
        headers,
        body: req.body.clone(),
        auth: req.auth.clone(),
        variables: req.variables.clone(),
        timeout,
        transport,
        checks: req.assertions.checks.clone(),
        captures: req.captures.clone(),
        custom_client,
        mazbri_mode,
        payload_pool,
        rr_counter: AtomicU64::new(rand::rng().random()),
        static_gateway_body: CachedGatewayBody::Dynamic,
        static_gateway_plaintext: None,
        static_gateway_plaintext_pool: None,
    };
    if prepared.mazbri_mode.is_some() {
        prepared.init_mazbri_cache();
    }
    Ok(prepared)
}

fn prepare_mazbri_mode(
    req: &ExecutionRequest,
    target: &ExecutionTarget,
    effective_client: &Client,
    skew: Duration,
    mazbri_tenants: &mut HashMap<(String, String), Arc<MazbriTenant>>,
) -> Result<PreparedMazbriMode> {
    let sample_rt = RuntimeVars::for_index(0);
    let raw_gw = non_empty_str(req.mazbri.gateway_base_url.as_deref())
        .or_else(|| non_empty_str(target.gateway_base_url.as_deref()))
        .or_else(|| req.variables.get("gateway_base_url").map(String::as_str))
        .or_else(|| req.variables.get("baseUrl").map(String::as_str))
        .with_context(|| format!("mazbri request '{}' has no gateway_base_url", req.name))?;
    let gw_url = render_str(raw_gw, &req.variables, &sample_rt);

    match req.mazbri.tenant_source.trim() {
        "inline" => {
            let spec =
                req.mazbri.inline_tenant.as_ref().with_context(|| {
                    format!("mazbri request '{}' missing inline_tenant", req.name)
                })?;
            let prepared = MazbriTenant::new(effective_client, &gw_url, spec, skew)?;
            Ok(PreparedMazbriMode::Inline {
                tenant_name: spec.name.trim().to_string(),
                tenant: Arc::new(prepared),
            })
        }
        "environment" => {
            if target.tenants.is_empty() {
                bail!(
                    "mazbri request '{}' needs at least one tenant in environment",
                    req.name
                );
            }
            let pinned = non_empty_owned(req.mazbri.tenant_name.as_deref());
            if let Some(pin_name) = pinned.as_deref() {
                let spec = target
                    .tenants
                    .iter()
                    .find(|t| t.name.trim() == pin_name)
                    .with_context(|| {
                        format!("pinned mazbri tenant '{pin_name}' not found in environment")
                    })?;
                let key = (gw_url.clone(), pin_name.to_string());
                if let std::collections::hash_map::Entry::Vacant(e) = mazbri_tenants.entry(key) {
                    let built = MazbriTenant::new(effective_client, &gw_url, spec, skew)?;
                    e.insert(Arc::new(built));
                }
            } else {
                for spec in &target.tenants {
                    let t_name = spec.name.trim().to_string();
                    let key = (gw_url.clone(), t_name);
                    if let std::collections::hash_map::Entry::Vacant(e) = mazbri_tenants.entry(key)
                    {
                        let built = MazbriTenant::new(effective_client, &gw_url, spec, skew)?;
                        e.insert(Arc::new(built));
                    }
                }
            }
            Ok(PreparedMazbriMode::Environment {
                gateway_base_url: gw_url,
                pinned_tenant: pinned,
            })
        }
        other => bail!("unsupported mazbri tenant_source {other:?}"),
    }
}

pub(crate) fn active_kv_pairs(rows: &[KeyValueRow]) -> Vec<(String, String)> {
    rows.iter()
        .filter(|row| row.active && !row.key.trim().is_empty())
        .map(|row| (row.key.trim().to_string(), row.value.clone()))
        .collect()
}

pub(crate) fn urlencoding_lite(value: &str) -> String {
    let mut out = String::new();
    for ch in value.chars() {
        match ch {
            'A'..='Z' | 'a'..='z' | '0'..='9' | '-' | '_' | '.' | '~' => out.push(ch),
            _ => {
                for byte in ch.to_string().as_bytes() {
                    let _ = write!(out, "%{byte:02X}");
                }
            }
        }
    }
    out
}

pub(crate) fn join_url(base: &str, path: &str) -> String {
    let base = base.trim_end_matches('/');
    if path.starts_with("http://") || path.starts_with("https://") {
        return path.to_string();
    }
    if path.is_empty() {
        return base.to_string();
    }
    if path.starts_with('/') {
        format!("{base}{path}")
    } else {
        format!("{base}/{path}")
    }
}

/// Render URL, query string, headers, HTTP auth, and body for one HTTP execution.
pub(crate) fn render_http_call(
    base_url: Option<&str>,
    req: &PreparedRequest,
    runtime: &RuntimeVars,
    tenant_api_key: Option<&str>,
    ids: &RequestIds,
    body_override: Option<&str>,
) -> RenderedHttpCall {
    let rendered_ep = render_str(&req.endpoint_template, &req.variables, runtime);
    let mut url = if rendered_ep.starts_with("http://") || rendered_ep.starts_with("https://") {
        rendered_ep
    } else {
        let fallback_base = base_url
            .or_else(|| req.variables.get("baseUrl").map(String::as_str))
            .unwrap_or("");
        let rendered_base = render_str(fallback_base, &req.variables, runtime);
        join_url(&rendered_base, &rendered_ep)
    };

    let mut query_items: Vec<(String, String)> = req
        .params
        .iter()
        .map(|(k, v)| {
            (
                render_str(k, &req.variables, runtime),
                render_str(v, &req.variables, runtime),
            )
        })
        .collect();

    let mut headers: Vec<(String, String)> = req
        .headers
        .iter()
        .map(|(k, v)| {
            (
                render_str(k, &req.variables, runtime),
                render_str(v, &req.variables, runtime),
            )
        })
        .collect();

    let basic_auth = apply_http_auth(
        &req.auth,
        &req.variables,
        runtime,
        tenant_api_key,
        &mut headers,
        &mut query_items,
    );

    headers.extend(ids.headers());

    if !query_items.is_empty() {
        let encoded = query_items
            .iter()
            .map(|(k, v)| format!("{}={}", urlencoding_lite(k), urlencoding_lite(v)))
            .collect::<Vec<_>>()
            .join("&");
        if url.contains('?') {
            url.push('&');
        } else {
            url.push('?');
        }
        url.push_str(&encoded);
    }

    let has_explicit_ct = headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("content-type"));

    let (body_bytes, content_type, body_preview) =
        render_body(&req.body, &req.variables, runtime, body_override);
    let effective_ct = if has_explicit_ct { None } else { content_type };

    RenderedHttpCall {
        url,
        headers,
        basic_auth,
        body_bytes,
        content_type: effective_ct,
        body_preview,
    }
}

fn apply_http_auth(
    auth: &HttpAuthSpec,
    variables: &BTreeMap<String, String>,
    runtime: &RuntimeVars,
    tenant_api_key: Option<&str>,
    headers: &mut Vec<(String, String)>,
    query_items: &mut Vec<(String, String)>,
) -> Option<(String, String)> {
    if !auth.auth_active {
        if let Some(api_key) = tenant_api_key {
            headers.push(("X-API-KEY".into(), api_key.to_string()));
        }
        return None;
    }
    match auth.auth_type.trim() {
        "bearer" => {
            if let Some(tok) = non_empty_str(auth.token.as_deref()) {
                let rendered = render_str(tok, variables, runtime);
                headers.push(("Authorization".into(), format!("Bearer {rendered}")));
            }
            None
        }
        "basic" => {
            let user = render_str(auth.username.as_deref().unwrap_or(""), variables, runtime);
            let pass = render_str(auth.password.as_deref().unwrap_or(""), variables, runtime);
            Some((user, pass))
        }
        "api-key" => {
            if let Some(k) = non_empty_str(auth.key.as_deref()) {
                let rk = render_str(k, variables, runtime);
                let rv = render_str(auth.value.as_deref().unwrap_or(""), variables, runtime);
                if auth.add_to.as_deref() == Some("QUERY_PARAMS") {
                    query_items.push((rk, rv));
                } else {
                    headers.push((rk, rv));
                }
            }
            None
        }
        _ => {
            if let Some(api_key) = tenant_api_key {
                headers.push(("X-API-KEY".into(), api_key.to_string()));
            }
            None
        }
    }
}

fn render_body(
    spec: &RequestBodySpec,
    static_vars: &BTreeMap<String, String>,
    runtime: &RuntimeVars,
    body_override: Option<&str>,
) -> (Option<Vec<u8>>, Option<String>, Option<String>) {
    let ct = spec
        .content_type
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("none"));
    let effective_raw = body_override.or(spec.body.as_deref());

    match ct {
        None => {
            if let Some(raw) = effective_raw.filter(|s| !s.is_empty()) {
                let rendered = render_str(raw, static_vars, runtime);
                (
                    Some(rendered.clone().into_bytes()),
                    Some("application/json".to_string()),
                    Some(rendered),
                )
            } else {
                (None, None, None)
            }
        }
        Some("application/x-www-form-urlencoded") => {
            let active_form = active_kv_pairs(&spec.form);
            let encoded = if body_override.is_none() && !active_form.is_empty() {
                active_form
                    .iter()
                    .map(|(k, v)| {
                        format!(
                            "{}={}",
                            urlencoding_lite(&render_str(k, static_vars, runtime)),
                            urlencoding_lite(&render_str(v, static_vars, runtime))
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("&")
            } else if let Some(raw) = effective_raw {
                render_str(raw, static_vars, runtime)
            } else {
                String::new()
            };
            (
                Some(encoded.clone().into_bytes()),
                Some("application/x-www-form-urlencoded".to_string()),
                Some(encoded),
            )
        }
        Some("multipart/form-data") => {
            let boundary = format!("----xloadgen{}", runtime.uuid.replace('-', ""));
            let mut buf = String::new();
            for (k, v) in active_kv_pairs(&spec.form) {
                let rk = render_str(&k, static_vars, runtime).replace('"', "%22");
                let rv = render_str(&v, static_vars, runtime);
                let _ = write!(
                    buf,
                    "--{boundary}\r\nContent-Disposition: form-data; name=\"{rk}\"\r\n\r\n{rv}\r\n"
                );
            }
            let _ = write!(buf, "--{boundary}--\r\n");
            (
                Some(buf.clone().into_bytes()),
                Some(format!("multipart/form-data; boundary={boundary}")),
                Some(buf),
            )
        }
        Some(other_ct) => {
            let rendered = render_str(effective_raw.unwrap_or(""), static_vars, runtime);
            (
                Some(rendered.clone().into_bytes()),
                Some(other_ct.to_string()),
                Some(rendered),
            )
        }
    }
}

impl RequestExecutor for HttpExecutor {
    fn execute<'a>(
        &'a self,
        ctx: &'a RequestCtx,
    ) -> Pin<Box<dyn Future<Output = ExecOutcome> + Send + 'a>> {
        Box::pin(async move { self.execute_one(ctx).await })
    }
}

impl HttpExecutor {
    async fn execute_one(&self, ctx: &RequestCtx) -> ExecOutcome {
        let started = unix_now_ms();
        let ids = RequestIds::for_load(self.include_request_id, self.trace_sampled);
        let lookup_key = if self.requests.contains_key(&ctx.request_key) {
            &ctx.request_key
        } else {
            &ctx.product_id
        };
        let Some(req) = self.requests.get(lookup_key) else {
            return failed_outcome(
                started,
                started,
                0,
                &ids,
                Some("config".into()),
                Some(format!("unknown request_key {}", ctx.request_key)),
                None,
                ctx.tenant_name.clone(),
            );
        };

        let client = req.custom_client.as_ref().unwrap_or(&self.client);
        let pool_idx = req.draw_pool_slot();
        let can_skip_runtime = req.mazbri_mode.is_some()
            && (req.static_gateway_plaintext.is_some()
                || req.static_gateway_plaintext_pool.is_some());
        let mut runtime = if can_skip_runtime {
            RuntimeVars::empty(ctx.index)
        } else {
            RuntimeVars::for_index(ctx.index).with_captures(self.latest_captures())
        };
        if let Some(row) = req.pool_row(pool_idx) {
            runtime = runtime.with_row(row);
        }
        let mut outcome = if let Some(mazbri_mode) = req.mazbri_mode.as_ref() {
            match self.resolve_mazbri_tenant(started, ctx, mazbri_mode, &ids) {
                Ok((name, tenant)) => {
                    tenant
                        .execute(client, req, &ids, &runtime, pool_idx, Some(name))
                        .await
                }
                Err(failed) => *failed,
            }
        } else {
            self.send_http(
                started,
                ctx,
                req,
                client,
                &ids,
                &runtime,
                req.pool_body(pool_idx),
            )
            .await
        };
        if !req.captures.is_empty() {
            outcome.captures = capture::extract(outcome.body.as_ref(), &req.captures);
            self.remember_captures(&outcome.captures);
        }
        outcome
    }

    /// Snapshot of the latest captured values.
    fn latest_captures(&self) -> Arc<Captures> {
        Arc::clone(&self.captures.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// Merge newly captured values into the latest values.
    fn remember_captures(&self, captured: &Captures) {
        if captured.is_empty() {
            return;
        }
        let mut latest = self.captures.lock().unwrap_or_else(PoisonError::into_inner);
        let mut next = Captures::clone(&latest);
        next.extend(captured.iter().map(|(k, v)| (k.clone(), v.clone())));
        *latest = Arc::new(next);
    }

    #[allow(clippy::too_many_arguments)]
    async fn send_http(
        &self,
        started: i64,
        ctx: &RequestCtx,
        req: &PreparedRequest,
        client: &Client,
        ids: &RequestIds,
        runtime: &RuntimeVars,
        body_override: Option<&str>,
    ) -> ExecOutcome {
        let tenant_api_key = ctx
            .tenant_name
            .as_deref()
            .and_then(|name| self.http_tenants.get(name))
            .and_then(|opt| opt.as_deref());

        let call = render_http_call(
            self.base_url.as_deref(),
            req,
            runtime,
            tenant_api_key,
            ids,
            body_override,
        );

        let mut builder = client.request(req.method.clone(), &call.url);
        if let Some(timeout) = req.timeout {
            builder = builder.timeout(timeout);
        }
        if let Some((user, pass)) = call.basic_auth {
            builder = builder.basic_auth(user, Some(pass));
        }
        for (k, v) in call.headers {
            builder = builder.header(k, v);
        }
        if let Some(ct) = call.content_type {
            builder = builder.header(reqwest::header::CONTENT_TYPE, ct);
        }
        let req_bytes = call
            .body_bytes
            .as_ref()
            .and_then(|b| i64::try_from(b.len()).ok());
        if let Some(bytes) = call.body_bytes {
            builder = builder.body(bytes);
        }

        let sent = Instant::now();
        match builder.send().await {
            Ok(response) => {
                let ttfb_us = elapsed_us(sent);
                classify_response(
                    started,
                    sent,
                    ttfb_us,
                    req_bytes,
                    ids,
                    req,
                    response,
                    ctx.tenant_name.clone(),
                )
                .await
            }
            Err(err) => {
                let mut failed = failed_outcome(
                    started,
                    unix_now_ms(),
                    elapsed_us(sent),
                    ids,
                    Some("transport".into()),
                    Some(err.to_string()),
                    None,
                    ctx.tenant_name.clone(),
                );
                failed.protocol = PROTOCOL_HTTP.to_string();
                failed.http_method = Some(req.method.as_str().to_string());
                failed.request_bytes = req_bytes;
                failed
            }
        }
    }

    /// Tenant that sends this mazbri call, or the failed outcome when none fits.
    fn resolve_mazbri_tenant(
        &self,
        started: i64,
        ctx: &RequestCtx,
        mazbri_mode: &PreparedMazbriMode,
        ids: &RequestIds,
    ) -> Result<(String, Arc<MazbriTenant>), Box<ExecOutcome>> {
        match mazbri_mode {
            PreparedMazbriMode::Inline {
                tenant_name,
                tenant,
            } => Ok((tenant_name.clone(), Arc::clone(tenant))),
            PreparedMazbriMode::Environment {
                gateway_base_url,
                pinned_tenant,
            } => {
                let chosen = pinned_tenant.as_deref().or(ctx.tenant_name.as_deref());
                let Some(name) = chosen else {
                    return Err(Box::new(failed_outcome(
                        started,
                        started,
                        0,
                        ids,
                        Some("config".into()),
                        Some("no mazbri tenant selected for this request".into()),
                        None,
                        None,
                    )));
                };
                let key = (gateway_base_url.clone(), name.to_string());
                let Some(found) = self.mazbri_tenants.get(&key) else {
                    return Err(Box::new(failed_outcome(
                        started,
                        started,
                        0,
                        ids,
                        Some("config".into()),
                        Some(format!("mazbri tenant '{name}' not prepared")),
                        None,
                        Some(name.to_string()),
                    )));
                };
                Ok((name.to_string(), Arc::clone(found)))
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn classify_response(
    started: i64,
    sent: Instant,
    ttfb_us: i64,
    request_bytes: Option<i64>,
    ids: &RequestIds,
    req: &PreparedRequest,
    response: reqwest::Response,
    customer_name: Option<String>,
) -> ExecOutcome {
    let status = i64::from(response.status().as_u16());
    let transport_ok = response.status().is_success();
    let trace_echo = ids.trace_echo(response.headers());
    let request_id = ids
        .request_id
        .clone()
        .or_else(|| response_request_id(response.headers()));
    let raw_bytes = match response.bytes().await {
        Ok(b) => b,
        Err(err) => {
            let total_us = elapsed_us(sent);
            let mut failed = failed_outcome(
                started,
                unix_now_ms(),
                total_us,
                ids,
                Some("transport".into()),
                Some(err.to_string()),
                Some(status),
                customer_name,
            );
            failed.protocol = PROTOCOL_HTTP.to_string();
            failed.http_method = Some(req.method.as_str().to_string());
            failed.request_bytes = request_bytes;
            failed.ttfb_us = Some(ttfb_us);
            failed.transfer_us = Some(total_us.saturating_sub(ttfb_us).max(0));
            failed.request_id = request_id;
            failed.trace_echo = trace_echo;
            return failed;
        }
    };
    // Stop the clock once the last body byte arrived: JSON parsing below is
    // client-side CPU work and must not be charged to the target.
    let latency_us = elapsed_us(sent);
    let transfer_us = latency_us.saturating_sub(ttfb_us).max(0);
    let end_unix_ms = unix_now_ms();
    let bytes = i64::try_from(raw_bytes.len()).ok();
    let body = serde_json::from_slice::<Value>(&raw_bytes).ok();
    let mut outcome = ExecOutcome {
        start_unix_ms: started,
        end_unix_ms,
        latency_us,
        protocol: PROTOCOL_HTTP.to_string(),
        http_method: Some(req.method.as_str().to_string()),
        http_status: Some(status),
        transport_ok,
        expected: false,
        reason: None,
        error_class: None,
        error: None,
        request_bytes,
        response_bytes: bytes,
        ttfb_us: Some(ttfb_us),
        transfer_us: Some(transfer_us),
        crypto_seal_us: None,
        crypto_unseal_us: None,
        token_wait_us: None,
        request_id,
        trace_id: Some(ids.trace_id()),
        trace_echo,
        captures: Captures::new(),
        failure_body: None,
        body,
        customer_name,
        pre_send_wait_us: 0,
    };
    let judgement = judge(
        transport_ok,
        outcome.body.as_ref(),
        req.transport,
        &req.checks,
    );
    apply_judge(&mut outcome, judgement);
    if outcome.failed() {
        outcome.failure_body = Some(failure_body_text(&String::from_utf8_lossy(&raw_bytes)));
    }
    outcome
}

#[allow(clippy::too_many_arguments)]
pub(super) fn failed_outcome(
    start_unix_ms: i64,
    end_unix_ms: i64,
    latency_us: i64,
    ids: &RequestIds,
    error_class: Option<String>,
    error: Option<String>,
    http_status: Option<i64>,
    customer_name: Option<String>,
) -> ExecOutcome {
    ExecOutcome {
        start_unix_ms,
        end_unix_ms,
        latency_us,
        http_status,
        error_class,
        error,
        request_id: ids.request_id.clone(),
        trace_id: Some(ids.trace_id()),
        customer_name,
        ..ExecOutcome::default()
    }
}

pub(super) fn elapsed_us(started: Instant) -> i64 {
    i64::try_from(started.elapsed().as_micros()).unwrap_or(i64::MAX)
}

pub(super) fn apply_judge(outcome: &mut ExecOutcome, judgement: Judge) {
    match judgement {
        Judge::Met => {
            outcome.expected = !outcome.transport_ok;
            outcome.reason = Some(if outcome.transport_ok {
                "ok".into()
            } else {
                "reject".into()
            });
        }
        Judge::TransportFailed => {
            outcome.transport_ok = false;
            outcome.expected = false;
            outcome.error_class = Some("transport".into());
            outcome.error = Some("transport expectation was not met".into());
        }
        Judge::Failed { class, message } => {
            outcome.expected = false;
            outcome.error_class = Some(class.to_string());
            outcome.error = Some(message);
        }
    }
}
