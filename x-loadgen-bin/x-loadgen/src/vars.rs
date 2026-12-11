//! Hoppscotch-compatible variable interpolation (`<<var>>` and `{{var}}`)
//! plus load-test runtime tokens (`seq`, `$timestamp`, `$timestampMs`,
//! `$randomUUID`, `$randomInt`) and response captures (`captures.<name>`).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use rand::RngExt;
use uuid::Uuid;

use crate::capture::{CAPTURE_VAR_PREFIX, Captures};

/// Prefix for per-request payload-pool row bindings (`{{row.<key>}}`).
pub const ROW_VAR_PREFIX: &str = "row.";

/// Per-request runtime tokens (`{{seq}}` / `<<seq>>`, `$randomUUID`, `{{row.<key>}}`, etc.).
#[derive(Debug, Clone)]
pub struct RuntimeVars {
    /// Monotonic 0-based request index (`{{seq}}` / `<<seq>>`).
    pub seq: u64,
    /// Pre-generated `UUIDv4` for this request execution.
    pub uuid: String,
    /// Latest captured values (`{{captures.<name>}}`).
    pub captures: Arc<Captures>,
    /// Atomically drawn row from `payload_pool.rows` (`{{row.<key>}}`).
    pub row: Option<Arc<BTreeMap<String, String>>>,
}

impl RuntimeVars {
    /// Construct runtime tokens for request index `seq`.
    #[must_use]
    pub fn for_index(seq: u64) -> Self {
        Self {
            seq,
            uuid: Uuid::new_v4().to_string(),
            captures: Arc::default(),
            row: None,
        }
    }

    /// Lightweight tokens when the request template contains no runtime placeholders.
    #[must_use]
    pub fn empty(seq: u64) -> Self {
        Self {
            seq,
            uuid: String::new(),
            captures: Arc::default(),
            row: None,
        }
    }

    /// Same tokens with `captures` readable as `{{captures.<name>}}`.
    #[must_use]
    pub fn with_captures(mut self, captures: Arc<Captures>) -> Self {
        self.captures = captures;
        self
    }

    /// Same tokens with `row` readable as `{{row.<key>}}`.
    #[must_use]
    pub fn with_row(mut self, row: Arc<BTreeMap<String, String>>) -> Self {
        self.row = Some(row);
        self
    }
}

/// Interpolate both Hoppscotch `<<name>>` and mustache `{{name}}` placeholders
/// inside `template`. Unknown variables are left untouched so downstream
/// debugging can inspect them.
#[must_use]
pub fn render_str(
    template: &str,
    vars: &BTreeMap<String, String>,
    runtime: &RuntimeVars,
) -> String {
    if !template.contains("<<") && !template.contains("{{") {
        return template.to_string();
    }
    let bytes = template.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0;
    while i < len {
        if i + 3 < len
            && bytes[i] == b'<'
            && bytes[i + 1] == b'<'
            && let Some(end) = find_closing(template, i + 2, ">>")
        {
            let raw_name = &template[i + 2..end];
            let trimmed = raw_name.trim();
            if let Some(val) = resolve_token(trimmed, vars, runtime) {
                out.push_str(&val);
            } else {
                out.push_str(&template[i..end + 2]);
            }
            i = end + 2;
            continue;
        }
        if i + 3 < len
            && bytes[i] == b'{'
            && bytes[i + 1] == b'{'
            && let Some(end) = find_closing(template, i + 2, "}}")
        {
            let raw_name = &template[i + 2..end];
            let trimmed = raw_name.trim();
            if let Some(val) = resolve_token(trimmed, vars, runtime) {
                out.push_str(&val);
            } else {
                out.push_str(&template[i..end + 2]);
            }
            i = end + 2;
            continue;
        }
        let ch = template[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Return any unresolved variable names referenced via `<<name>>` or `{{name}}`.
#[must_use]
pub fn unresolved_tokens(
    template: &str,
    vars: &BTreeMap<String, String>,
    runtime: &RuntimeVars,
) -> Vec<String> {
    let mut missing = Vec::new();
    for token in scan_tokens(template) {
        if resolve_token(&token, vars, runtime).is_none() && !missing.contains(&token) {
            missing.push(token);
        }
    }
    missing
}

/// Whether `template` references any per-request runtime token (`seq`,
/// `$timestamp*`, `$random*`, `$choice`, `captures.*`, or `row.*`).
#[must_use]
pub fn has_runtime_tokens(template: &str) -> bool {
    if !template.contains("<<") && !template.contains("{{") {
        return false;
    }
    scan_tokens(template).iter().any(|t| is_runtime_token(t))
}

fn is_runtime_token(name: &str) -> bool {
    if parse_func_call(name).is_some() {
        return true;
    }
    matches!(
        name,
        "seq"
            | "$seq"
            | "$timestamp"
            | "$timestampMs"
            | "$isoTimestamp"
            | "$randomUUID"
            | "$guid"
            | "$randomInt"
    ) || name.starts_with(CAPTURE_VAR_PREFIX)
        || name.starts_with(ROW_VAR_PREFIX)
}

fn scan_tokens(template: &str) -> Vec<String> {
    let bytes = template.as_bytes();
    let len = bytes.len();
    let mut found = Vec::new();
    let mut i = 0;
    while i < len {
        if i + 3 < len
            && bytes[i] == b'<'
            && bytes[i + 1] == b'<'
            && let Some(end) = find_closing(template, i + 2, ">>")
        {
            let name = template[i + 2..end].trim();
            if is_valid_token_name(name) {
                found.push(name.to_string());
            }
            i = end + 2;
            continue;
        }
        if i + 3 < len
            && bytes[i] == b'{'
            && bytes[i + 1] == b'{'
            && let Some(end) = find_closing(template, i + 2, "}}")
        {
            let name = template[i + 2..end].trim();
            if is_valid_token_name(name) {
                found.push(name.to_string());
            }
            i = end + 2;
            continue;
        }
        let ch = template[i..].chars().next().unwrap_or('\0');
        i += ch.len_utf8();
    }
    found
}

fn find_closing(text: &str, start: usize, closing: &str) -> Option<usize> {
    let rest = &text[start..];
    let rel = rest.find(closing)?;
    let inner = &rest[..rel];
    if inner.contains('\n') || inner.contains('\r') {
        return None;
    }
    Some(start + rel)
}

fn is_valid_token_name(name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    if parse_func_call(name).is_some() {
        return true;
    }
    name.chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '$'))
}

fn parse_func_call(name: &str) -> Option<(&str, &str)> {
    let open = name.find('(')?;
    if !name.ends_with(')') {
        return None;
    }
    let fn_name = name[..open].trim();
    if !matches!(
        fn_name,
        "$randomInt" | "$choice" | "$randomHex" | "$randomString"
    ) {
        return None;
    }
    let args = &name[open + 1..name.len() - 1];
    Some((fn_name, args))
}

fn resolve_func_call(fn_name: &str, args: &str) -> Option<String> {
    let mut rng = rand::rng();
    match fn_name {
        "$randomInt" => {
            let mut parts = args.split(',');
            let a: i64 = parts.next()?.trim().parse().ok()?;
            let b: i64 = parts.next()?.trim().parse().ok()?;
            if parts.next().is_some() {
                return None;
            }
            let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
            Some(rng.random_range(lo..=hi).to_string())
        }
        "$choice" => {
            let choices: Vec<&str> = args
                .split('|')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect();
            if choices.is_empty() {
                return None;
            }
            let idx = rng.random_range(0..choices.len());
            Some(choices[idx].to_string())
        }
        "$randomHex" => {
            const HEX: &[u8; 16] = b"0123456789abcdef";
            let len: usize = args.trim().parse().ok()?;
            if !(1..=64).contains(&len) {
                return None;
            }
            let mut s = String::with_capacity(len);
            for _ in 0..len {
                s.push(HEX[rng.random_range(0..16)] as char);
            }
            Some(s)
        }
        "$randomString" => {
            const ALNUM: &[u8; 62] =
                b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
            let len: usize = args.trim().parse().ok()?;
            if !(1..=64).contains(&len) {
                return None;
            }
            let mut s = String::with_capacity(len);
            for _ in 0..len {
                s.push(ALNUM[rng.random_range(0..ALNUM.len())] as char);
            }
            Some(s)
        }
        _ => None,
    }
}

fn resolve_token(
    name: &str,
    vars: &BTreeMap<String, String>,
    runtime: &RuntimeVars,
) -> Option<String> {
    if let Some((fn_name, args)) = parse_func_call(name) {
        return resolve_func_call(fn_name, args);
    }
    if !is_valid_token_name(name) {
        return None;
    }
    match name {
        "seq" | "$seq" => Some(runtime.seq.to_string()),
        "$timestamp" => {
            let secs = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            Some(secs.to_string())
        }
        "$timestampMs" | "$isoTimestamp" => {
            let ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
            Some(ms.to_string())
        }
        "$randomUUID" | "$guid" => Some(runtime.uuid.clone()),
        "$randomInt" => {
            let mixed = runtime
                .seq
                .wrapping_add(1)
                .wrapping_mul(0x9E37_79B9_7F4A_7C15)
                ^ SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |d| u64::from(d.subsec_nanos()));
            Some((mixed % 1000).to_string())
        }
        _ => {
            if let Some(capture) = name.strip_prefix(CAPTURE_VAR_PREFIX) {
                runtime.captures.get(capture).cloned()
            } else if let Some(row_key) = name.strip_prefix(ROW_VAR_PREFIX) {
                runtime
                    .row
                    .as_ref()
                    .and_then(|row| row.get(row_key))
                    .cloned()
            } else {
                vars.get(name).cloned()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::{RuntimeVars, render_str, unresolved_tokens};

    #[test]
    fn renders_hoppscotch_and_mustache_and_dynamic_tokens() {
        let mut vars = BTreeMap::new();
        vars.insert("baseUrl".into(), "https://api.example.com".into());
        vars.insert("api_version".into(), "v2".into());
        let rt = RuntimeVars::for_index(42);
        let out = render_str(
            "<<baseUrl>>/{{api_version}}/items/{{seq}}?uid=<<$randomUUID>>",
            &vars,
            &rt,
        );
        assert!(out.starts_with("https://api.example.com/v2/items/42?uid="));
        assert_eq!(
            out.len(),
            "https://api.example.com/v2/items/42?uid=".len() + 36
        );
    }

    #[test]
    fn preserves_json_braces_and_reports_unresolved() {
        let vars = BTreeMap::new();
        let raw = r#"{"id": {{seq}}, "missing": "<<unknownVar>>", "nested": {"a": 1}}"#;
        let rt = RuntimeVars::for_index(7);
        let out = render_str(raw, &vars, &rt);
        assert_eq!(
            out,
            r#"{"id": 7, "missing": "<<unknownVar>>", "nested": {"a": 1}}"#
        );
        assert_eq!(
            unresolved_tokens(raw, &vars, &rt),
            vec!["unknownVar".to_string()]
        );
    }

    #[test]
    fn captures_resolve_only_from_the_runtime_map() {
        let mut vars = BTreeMap::new();
        vars.insert("captures.job_id".into(), "from-env".into());
        let mut captured = crate::capture::Captures::new();
        captured.insert("job_id".into(), "j-9".into());
        let rt = RuntimeVars::for_index(0).with_captures(std::sync::Arc::new(captured));
        assert_eq!(
            render_str("/jobs/{{captures.job_id}}", &vars, &rt),
            "/jobs/j-9"
        );
        let empty = RuntimeVars::for_index(0);
        assert_eq!(
            render_str("/jobs/<<captures.job_id>>", &vars, &empty),
            "/jobs/<<captures.job_id>>"
        );
        assert_eq!(
            unresolved_tokens("{{captures.job_id}}", &vars, &empty),
            vec!["captures.job_id".to_string()]
        );
    }

    #[test]
    fn renders_random_template_functions_and_preserves_invalid() {
        let vars = BTreeMap::new();
        let rt = RuntimeVars::for_index(1);
        for _ in 0..20 {
            let n: i64 = render_str("{{$randomInt(10, 20)}}", &vars, &rt)
                .parse()
                .expect("int");
            assert!((10..=20).contains(&n), "out of range: {n}");
            let picked = render_str("{{$choice(alpha|beta|gamma)}}", &vars, &rt);
            assert!(["alpha", "beta", "gamma"].contains(&picked.as_str()));
            let hex = render_str("<<$randomHex(16)>>", &vars, &rt);
            assert_eq!(hex.len(), 16);
            assert!(hex.chars().all(|c| c.is_ascii_hexdigit()));
            let alnum = render_str("{{$randomString(12)}}", &vars, &rt);
            assert_eq!(alnum.len(), 12);
            assert!(alnum.chars().all(|c| c.is_ascii_alphanumeric()));
        }
        assert_eq!(
            render_str("{{$randomHex(999)}}", &vars, &rt),
            "{{$randomHex(999)}}"
        );
        assert_eq!(render_str("{{$choice()}}", &vars, &rt), "{{$choice()}}");
    }

    #[test]
    fn classifies_static_vs_runtime_tokens() {
        use super::has_runtime_tokens;
        assert!(!has_runtime_tokens(r#"{"code":"A01"}"#));
        assert!(!has_runtime_tokens(
            r#"{"tenant":"<<tenant_code>>","v":"{{api_ver}}"}"#
        ));
        assert!(has_runtime_tokens(r#"{"seq":"{{seq}}"}"#));
        assert!(has_runtime_tokens(r#"{"id":"<<$randomUUID>>"}"#));
        assert!(has_runtime_tokens(r#"{"n":"{{$randomInt(1,9)}}"}"#));
        assert!(has_runtime_tokens(r#"{"c":"{{$choice(a|b)}}"}"#));
        assert!(has_runtime_tokens(r#"{"t":"{{$timestampMs}}"}"#));
        assert!(has_runtime_tokens(r#"{"p":"{{captures.token}}"}"#));
        assert!(has_runtime_tokens(r#"{"v":"{{row.vin}}"}"#));
    }

    #[test]
    fn row_tokens_resolve_from_drawn_row_and_combine_with_random_uuid() {
        let vars = BTreeMap::new();
        let mut row = BTreeMap::new();
        row.insert("plate".into(), "浙A88888".into());
        row.insert("vin".into(), "VIN123456".into());
        let rt = RuntimeVars::for_index(3).with_row(std::sync::Arc::new(row));
        let rendered = render_str(
            r#"{"accessId":"{{$randomUUID}}","plate":"{{row.plate}}","vin":"<<row.vin>>"}"#,
            &vars,
            &rt,
        );
        assert!(rendered.contains(&rt.uuid));
        assert!(rendered.contains(r#""plate":"浙A88888""#));
        assert!(rendered.contains(r#""vin":"VIN123456""#));
        assert_eq!(
            unresolved_tokens("{{row.plate}} {{row.missing}}", &vars, &rt),
            vec!["row.missing".to_string()]
        );
    }
}
