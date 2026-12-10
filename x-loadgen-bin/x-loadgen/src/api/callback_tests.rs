//! Integration tests for callback endpoints, HMAC verification, fault state machines,
//! endpoint reports, callback drain, SLA assertions, HTML export, and A/B comparison.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use hmac::{Hmac, KeyInit, Mac};
use serde_json::{Value, json};
use sha2::Sha256;

use super::server::{prepare, spawn};
use crate::auth::read_admin_passwd;
use crate::cli::ServeArgs;
use crate::db::DataPaths;

type HmacSha256 = Hmac<Sha256>;

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "x-loadgen-cb-{}-{}-{n}-{tag}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_millis())
        ));
        fs::create_dir_all(&path).expect("temp dir");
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

fn serve_args(dir: &std::path::Path, no_auth: bool) -> ServeArgs {
    ServeArgs {
        listen: "127.0.0.1:0".to_string(),
        data_dir: dir.to_path_buf(),
        no_auth,
        max_qps: None,
        max_concurrency: None,
        probe_history: crate::db::probes::DEFAULT_PROBE_HISTORY,
        log_rotate_hours: None,
        log_retain_hours: None,
    }
}

async fn start_server(
    dir: &std::path::Path,
    no_auth: bool,
) -> (String, tokio::sync::oneshot::Sender<()>) {
    let prepared = prepare(serve_args(dir, no_auth)).expect("prepare");
    let (addr, shutdown, _join) = spawn(prepared).await.expect("spawn");
    (format!("http://{addr}"), shutdown)
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .expect("client")
}

fn sign_mazbri(secret: &str, ts: i64, body: &str) -> String {
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).expect("hmac");
    mac.update(format!("{ts}.{body}").as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn callback_crud_hmac_verification_and_fault_state_machine() {
    let dir = TempDir::new("crud-hmac");
    // Run WITH auth enabled to verify management APIs require auth while ingest stays unauthenticated.
    let (base, _shutdown) = start_server(&dir.path, false).await;
    let init_token = read_admin_passwd(&dir.paths().admin_passwd()).expect("read passwd");
    let http = client();
    // Change initial password so must_change_password becomes false
    let new_token = "TestAdminToken#2026!Callbacks";
    let pw_resp = http
        .post(format!("{base}/api/v1/auth/password"))
        .header("authorization", format!("Bearer {init_token}"))
        .json(&json!({ "old_token": init_token, "new_token": new_token }))
        .send()
        .await
        .expect("change passwd");
    assert_eq!(pw_resp.status(), reqwest::StatusCode::OK);
    let auth_header = format!("Bearer {new_token}");

    // 0. Management API rejects unauthenticated call.
    let unauth = http
        .get(format!("{base}/api/v1/callbacks/endpoints"))
        .send()
        .await
        .expect("unauth");
    assert_eq!(unauth.status(), reqwest::StatusCode::UNAUTHORIZED);

    // 1. Create endpoint with fail_first_n_then_ack (fail_count=1, fail_status=503).
    let secret = "super-secret-cb-key-2026";
    let resp = http
        .post(format!("{base}/api/v1/callbacks/endpoints"))
        .header("authorization", &auth_header)
        .json(&json!({
            "slug": "insure-retry",
            "name": "车险重试演练端点",
            "protocol": "mazbri",
            "secret_key": secret,
            "ack_preset": "insure_core_ack",
            "fault_policy": {
                "mode": "fail_first_n_then_ack",
                "fail_count": 1,
                "fail_status": 503
            }
        }))
        .send()
        .await
        .expect("create endpoint");
    assert_eq!(resp.status(), reqwest::StatusCode::CREATED);
    let ep: Value = resp.json().await.expect("ep json");
    let ep_id = ep["id"].as_str().expect("id").to_string();
    assert!(ep.get("secret_key").is_none(), "secret_key must not leak");
    assert_eq!(ep["has_secret_key"], true);
    assert_eq!(ep["ingest_path"], "/api/v1/callbacks/ingest/insure-retry");

    let now_secs = i64::try_from(crate::db::unix_now_ms().expect("now")).expect("i64") / 1000;
    let payload = json!({
        "event_id": "evt-retry-001",
        "tenant_id": "tenant-huatai",
        "product_id": "30000101",
        "status": 200,
        "success": true,
        "data": {"resultCode": 1000},
        "response_bytes": 21,
        "body_encoding": "json"
    })
    .to_string();
    let sig = sign_mazbri(secret, now_secs, &payload);

    // 2. First valid attempt (NO Authorization header!) -> 503 DOWNSTREAM_BUSY (attempt_seq=1)
    let r1 = http
        .post(format!("{base}/api/v1/callbacks/ingest/insure-retry"))
        .header("content-type", "application/json")
        .header("x-mazbri-timestamp", now_secs.to_string())
        .header("x-mazbri-signature", &sig)
        .body(payload.clone())
        .send()
        .await
        .expect("r1");
    assert_eq!(r1.status(), reqwest::StatusCode::SERVICE_UNAVAILABLE);
    let b1: Value = r1.json().await.expect("b1");
    assert_eq!(b1["code"], "DOWNSTREAM_BUSY");
    assert_eq!(b1["attemptSeq"], 1);

    // 3. Second valid attempt -> 200 ACK_COMMITTED with idempotentReplay=true (attempt_seq=2)
    let r2 = http
        .post(format!("{base}/api/v1/callbacks/ingest/insure-retry"))
        .header("content-type", "application/json")
        .header("x-mazbri-timestamp", now_secs.to_string())
        .header("x-mazbri-signature", &sig)
        .body(payload.clone())
        .send()
        .await
        .expect("r2");
    assert_eq!(r2.status(), reqwest::StatusCode::OK);
    let b2: Value = r2.json().await.expect("b2");
    assert_eq!(b2["code"], "ACK_COMMITTED");
    assert_eq!(b2["idempotentReplay"], true);
    assert!(
        b2["receiptNo"]
            .as_str()
            .is_some_and(|s| s.starts_with("INS-"))
    );

    // 4. Invalid signature -> 401 CALLBACK_SIGNATURE_INVALID, still persisted for forensics
    let r3 = http
        .post(format!("{base}/api/v1/callbacks/ingest/insure-retry"))
        .header("content-type", "application/json")
        .header("x-mazbri-timestamp", now_secs.to_string())
        .header("x-mazbri-signature", "deadbeef")
        .body(payload.clone())
        .send()
        .await
        .expect("r3");
    assert_eq!(r3.status(), reqwest::StatusCode::UNAUTHORIZED);
    let b3: Value = r3.json().await.expect("b3");
    assert_eq!(b3["code"], "CALLBACK_SIGNATURE_INVALID");

    // 5. Missing headers & expired timestamp
    let r_miss = http
        .post(format!("{base}/api/v1/callbacks/ingest/insure-retry"))
        .header("content-type", "application/json")
        .body(payload.clone())
        .send()
        .await
        .expect("r_miss");
    assert_eq!(r_miss.status(), reqwest::StatusCode::UNAUTHORIZED);

    let old_ts = now_secs - 600;
    let old_sig = sign_mazbri(secret, old_ts, &payload);
    let r_exp = http
        .post(format!("{base}/api/v1/callbacks/ingest/insure-retry"))
        .header("content-type", "application/json")
        .header("x-mazbri-timestamp", old_ts.to_string())
        .header("x-mazbri-signature", &old_sig)
        .body(payload)
        .send()
        .await
        .expect("r_exp");
    assert_eq!(r_exp.status(), reqwest::StatusCode::UNAUTHORIZED);

    // 6. Query deliveries, detail, and endpoint report
    let deliv: Value = http
        .get(format!(
            "{base}/api/v1/callbacks/endpoints/{ep_id}/deliveries?event_id=evt-retry-001"
        ))
        .header("authorization", &auth_header)
        .send()
        .await
        .expect("deliveries")
        .json()
        .await
        .expect("deliv json");
    assert_eq!(deliv["total"], 5);
    let items = deliv["items"].as_array().expect("items");
    assert_eq!(items[0]["sig_status"], "timestamp_expired");
    assert_eq!(items[1]["sig_status"], "missing_headers");
    assert_eq!(items[2]["sig_status"], "invalid_mac");
    assert_eq!(items[3]["attempt_seq"], 2);
    assert_eq!(items[3]["response_status"], 200);
    assert_eq!(items[3]["schema_valid"], true);

    let ack_id = items[3]["id"].as_i64().expect("delivery id");
    let detail: Value = http
        .get(format!("{base}/api/v1/callbacks/deliveries/{ack_id}"))
        .header("authorization", &auth_header)
        .send()
        .await
        .expect("detail")
        .json()
        .await
        .expect("detail json");
    assert_eq!(detail["payload_json"]["product_id"], "30000101");

    let report: Value = http
        .get(format!("{base}/api/v1/callbacks/endpoints/{ep_id}/report"))
        .header("authorization", &auth_header)
        .send()
        .await
        .expect("report")
        .json()
        .await
        .expect("report json");
    assert_eq!(report["summary"]["total_deliveries"], 5);
    assert_eq!(report["security"]["sig_valid"], 2);
    assert_eq!(report["security"]["sig_invalid"], 1);
    assert_eq!(report["security"]["missing_headers"], 1);
    assert_eq!(report["security"]["timestamp_expired"], 1);

    // 7. Generic http_hmac endpoint with bank_risk_ack preset & clear deliveries
    let h_ep: Value = http
        .post(format!("{base}/api/v1/callbacks/endpoints"))
        .header("authorization", &auth_header)
        .json(&json!({
            "slug": "bank-hmac",
            "name": "银行风控回执",
            "protocol": "http_hmac",
            "secret_key": "bank-secret",
            "ack_preset": "bank_risk_ack",
            "protocol_config": {
                "signature_header": "x-bank-sig",
                "timestamp_header": "x-bank-ts",
                "signature_prefix": "sha256=",
                "event_id_json_path": "$.meta.eventId",
                "tenant_id_json_path": "$.meta.tenant"
            }
        }))
        .send()
        .await
        .expect("bank ep")
        .json()
        .await
        .expect("bank ep json");
    let h_ep_id = h_ep["id"].as_str().expect("id");
    let bank_body =
        json!({"meta": {"eventId": "bk-1", "tenant": "bank-a"}, "ok": true}).to_string();
    let bank_sig = format!(
        "sha256={}",
        sign_mazbri("bank-secret", now_secs, &bank_body)
    );
    let br = http
        .post(format!("{base}/api/v1/callbacks/ingest/bank-hmac"))
        .header("content-type", "application/json")
        .header("x-bank-ts", now_secs.to_string())
        .header("x-bank-sig", &bank_sig)
        .body(bank_body)
        .send()
        .await
        .expect("bank ingest");
    assert_eq!(br.status(), reqwest::StatusCode::OK);
    let br_json: Value = br.json().await.expect("br json");
    assert_eq!(br_json["code"], "RISK_DECISION_ARCHIVED");

    let cleared: Value = http
        .delete(format!(
            "{base}/api/v1/callbacks/endpoints/{h_ep_id}/deliveries"
        ))
        .header("authorization", &auth_header)
        .send()
        .await
        .expect("clear")
        .json()
        .await
        .expect("clear json");
    assert_eq!(cleared["deleted"], 1);
}

#[derive(Clone)]
struct MockTargetState {
    callback_url: String,
    secret: String,
    emit_callbacks: Arc<AtomicBool>,
    http: reqwest::Client,
}

async fn mock_forward_handler(
    State(st): State<MockTargetState>,
    headers: HeaderMap,
) -> (StatusCode, axum::Json<Value>) {
    let req_id = headers
        .get("x-request-id")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    if st.emit_callbacks.load(Ordering::Relaxed) && !req_id.is_empty() {
        let cb_url = st.callback_url.clone();
        let secret = st.secret.clone();
        let http = st.http.clone();
        tokio::spawn(async move {
            let ts = i64::try_from(crate::db::unix_now_ms().unwrap_or(0)).unwrap_or(0) / 1000;
            let body = json!({
                "event_id": req_id,
                "tenant_id": "tenant-test",
                "product_id": "prod-1",
                "status": 200,
                "success": true,
                "data": {"ok": true},
                "response_bytes": 11,
                "body_encoding": "json"
            })
            .to_string();
            let sig = sign_mazbri(&secret, ts, &body);
            let _ = http
                .post(&cb_url)
                .header("content-type", "application/json")
                .header("x-mazbri-timestamp", ts.to_string())
                .header("x-mazbri-signature", sig)
                .body(body)
                .send()
                .await;
        });
    }
    (StatusCode::OK, axum::Json(json!({"code": 0})))
}

async fn wait_run_finished(http: &reqwest::Client, base: &str, run_id: &str) -> Value {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        let run: Value = http
            .get(format!("{base}/api/v1/runs/{run_id}"))
            .send()
            .await
            .expect("get run")
            .json()
            .await
            .expect("run json");
        let status = run["status"].as_str().unwrap_or("");
        if matches!(status, "finished" | "failed" | "stopped") {
            return run;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "run {run_id} did not finish in time: {run}"
        );
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn run_callback_drain_sla_verdict_html_and_ab_compare() {
    let dir = TempDir::new("run-e2e");
    let (base, _shutdown) = start_server(&dir.path, true).await;
    let http = client();
    let secret = "e2e-callback-secret";

    // Create callback endpoint
    let ep: Value = http
        .post(format!("{base}/api/v1/callbacks/endpoints"))
        .json(&json!({
            "slug": "e2e-cb",
            "name": "E2E 回调端点",
            "protocol": "mazbri",
            "secret_key": secret,
            "ack_preset": "logistics_edi_ack"
        }))
        .send()
        .await
        .expect("create ep")
        .json()
        .await
        .expect("ep json");
    let ep_id = ep["id"].as_str().expect("ep id").to_string();

    // Start mock target server that sends signed callbacks back to x-loadgen
    let emit_callbacks = Arc::new(AtomicBool::new(true));
    let mock_state = MockTargetState {
        callback_url: format!("{base}/api/v1/callbacks/ingest/e2e-cb"),
        secret: secret.to_string(),
        emit_callbacks: Arc::clone(&emit_callbacks),
        http: http.clone(),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("mock bind");
    let mock_addr = listener.local_addr().expect("mock addr");
    let mock_router = Router::new()
        .route("/call", post(mock_forward_handler))
        .with_state(mock_state);
    let mock_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, mock_router).await;
    });

    // Helper to launch a short run with callback spec + callback SLA assertions
    let make_run_req = |title: &str, drain_secs: u64, include_all_asserts: bool| {
        let mut req = json!({
            "title": title,
            "adhoc_request": {
                "name": "mock-call",
                "protocol": "http",
                "method": "POST",
                "endpoint": format!("http://{mock_addr}/call"),
                "headers": [{"key": "content-type", "value": "application/json", "active": true}],
                "body": {"content_type": "application/json", "body": "{\"ping\":1}", "form": []}
            },
            "model": "open_loop",
            "qps": 15,
            "concurrency": 16,
            "duration_secs": 1,
            "warmup_secs": 0,
            "include_request_id": true,
            "callbacks": {
                "endpoint_ids": [ep_id],
                "drain_timeout_secs": drain_secs
            }
        });
        if include_all_asserts {
            req["assert"] = json!({
                "min_callback_delivery_rate": 1.0,
                "max_callback_invalid_signatures": 0,
                "callback_p99_ms": 5000
            });
        } else {
            req["assert"] = json!({
                "min_callback_delivery_rate": 1.0
            });
        }
        req
    };

    // Run A: callbacks emitted -> should PASS SLA
    let r_pass: Value = http
        .post(format!("{base}/api/v1/runs"))
        .json(&make_run_req("cb-pass", 8, true))
        .send()
        .await
        .expect("create run pass")
        .json()
        .await
        .expect("run pass json");
    let pass_run_id = r_pass["id"]
        .as_str()
        .unwrap_or_else(|| panic!("expected run id, got {r_pass}"))
        .to_string();
    let pass_run_done = wait_run_finished(&http, &base, &pass_run_id).await;
    assert_eq!(pass_run_done["status"], "finished", "{pass_run_done}");

    let report_pass: Value = http
        .get(format!("{base}/api/v1/runs/{pass_run_id}/report"))
        .send()
        .await
        .expect("report pass")
        .json()
        .await
        .expect("report pass json");
    assert_eq!(report_pass["verdict"]["result"], "pass", "{report_pass}");
    let cb_pass = &report_pass["callbacks"];
    let expected = cb_pass["reconciliation"]["expected_events"]
        .as_u64()
        .unwrap_or(0);
    assert!(expected > 0, "expected > 0 forward samples: {cb_pass}");
    assert_eq!(cb_pass["reconciliation"]["unique_acked"], expected);
    assert_eq!(cb_pass["reconciliation"]["missing_count"], 0);
    assert_eq!(cb_pass["reconciliation"]["delivery_rate"], 1.0);
    assert_eq!(cb_pass["security"]["sig_invalid"], 0);

    let timeline_pass = report_pass["timeline"].as_array().expect("timeline");
    assert!(
        timeline_pass
            .iter()
            .any(|e| e["event"] == "callback_drain_start"),
        "missing callback_drain_start"
    );
    assert!(
        timeline_pass
            .iter()
            .any(|e| e["event"] == "callback_drain_done"),
        "missing callback_drain_done"
    );

    // Offline HTML export includes callback section
    let html_resp = http
        .get(format!("{base}/api/v1/runs/{pass_run_id}/report.html"))
        .send()
        .await
        .expect("html pass");
    assert_eq!(html_resp.status(), reqwest::StatusCode::OK);
    let html = html_resp.text().await.expect("html text");
    assert!(html.contains("callbacks-section") && html.contains("e2e-cb"));

    // Run B: disable callbacks -> should drain timeout and FAIL SLA
    emit_callbacks.store(false, Ordering::Relaxed);
    let r_fail: Value = http
        .post(format!("{base}/api/v1/runs"))
        .json(&make_run_req("cb-fail", 1, false))
        .send()
        .await
        .expect("create run fail")
        .json()
        .await
        .expect("run fail json");
    let fail_run_id = r_fail["id"]
        .as_str()
        .unwrap_or_else(|| panic!("expected fail run id, got {r_fail}"))
        .to_string();
    let _ = wait_run_finished(&http, &base, &fail_run_id).await;

    let report_fail: Value = http
        .get(format!("{base}/api/v1/runs/{fail_run_id}/report"))
        .send()
        .await
        .expect("report fail")
        .json()
        .await
        .expect("report fail json");
    assert_eq!(report_fail["verdict"]["result"], "fail", "{report_fail}");
    assert_eq!(
        report_fail["callbacks"]["reconciliation"]["delivery_rate"],
        0.0
    );

    // A/B Compare includes callback diff metrics
    let cmp: Value = http
        .get(format!(
            "{base}/api/v1/runs/compare?base={pass_run_id}&target={fail_run_id}"
        ))
        .send()
        .await
        .expect("compare")
        .json()
        .await
        .expect("compare json");
    let metrics = cmp["metrics"].as_array().expect("metrics");
    assert!(
        metrics.iter().any(|m| m["key"] == "callback_delivery_rate"),
        "missing callback_delivery_rate in compare: {cmp}"
    );

    mock_handle.abort();
}
