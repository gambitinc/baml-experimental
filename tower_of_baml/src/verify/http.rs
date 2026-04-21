//! HTTP-mode verifier: prove that a Python `http.client`-based function and
//! a BAML `client<llm>` function build byte-identical HTTP requests for
//! every possible input.
//!
//! The proof is static in the formal sense — for every possible string
//! input, the two implementations produce the identical outgoing request
//! — but it does execute the request-building code of both sides with a
//! sentinel value, so it's not a pure AST-to-AST proof. No network or
//! LLM calls occur.
//!
//! Pipeline:
//!   1. Render the Python request. Write a wrapper that monkey-patches
//!      `http.client.HTTPSConnection.request` to capture its arguments,
//!      imports the user module, calls the target function with a unique
//!      SENTINEL string, and prints the captured (method, url, headers,
//!      body) as JSON. We terminate execution at the `request()` call via
//!      `SystemExit` so no actual I/O occurs.
//!   2. Render the BAML request. Invoke `baml-cli run --function
//!      <Fn>$build_request --json-args '{..}' --output json`. BAML's
//!      compiler synthesizes `$build_request` for every LLM function; it
//!      returns the rendered `baml.http.Request` without making the call.
//!   3. Normalize both: lowercase header keys, unwrap OpenAI's
//!      `"content": [{"type":"text","text": X}]` sugar, serialize JSON
//!      bodies with `sort_keys=True, separators=(",", ":")`.
//!   4. Confirm method / URL / content-type / authorization are byte-
//!      identical (these don't depend on the input).
//!   5. Partition each normalized body at SENTINEL → (prefix, suffix).
//!   6. Assert
//!          py_prefix ++ text ++ py_suffix  !=
//!          baml_prefix ++ text ++ baml_suffix
//!      and ask Z3. `unsat` ⇒ proven equal for every `text ∈ String`.

use anyhow::{anyhow, bail, Context as _, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use z3::ast::{Ast, String as Z3String};
use z3::{Config, Context, SatResult, Solver};

use crate::verify::VerifyResult;

const SENTINEL: &str = "xSENTINELTEXTPLACEHOLDER7f3a2ex";
const DUMMY_KEY: &str = "xDUMMYAPIKEYFORVERIFICATIONx";

/// Shape we recover from both sides after monkey-patch / build_request.
#[derive(Debug, Deserialize, Clone)]
struct RawRequest {
    method: String,
    #[serde(alias = "url")]
    url: String,
    headers: BTreeMap<String, String>,
    body: String,
}

pub fn prove(
    python_path: &Path,
    baml_path: &Path,
    python_func: &str,
    baml_func: &str,
    params: &[String],
) -> Result<(bool, VerifyResult)> {
    if params.len() != 1 {
        return Ok((
            false,
            VerifyResult::err(
                "http_mode_param_count",
                format!(
                    "http mode currently requires exactly one input parameter, got {:?}",
                    params
                ),
            ),
        ));
    }
    let param = &params[0];

    // 1. Render Python request
    let py_raw = match render_python_request(python_path, python_func, param) {
        Ok(r) => r,
        Err(e) => {
            return Ok((
                false,
                VerifyResult::err("python_render_failed", e.to_string()),
            ))
        }
    };

    // 2. Render BAML request
    let baml_raw = match render_baml_request(baml_path, baml_func, param) {
        Ok(r) => r,
        Err(e) => {
            return Ok((
                false,
                VerifyResult::err("baml_build_request_failed", e.to_string()),
            ))
        }
    };

    // 3. Normalize
    let py = match normalize(&py_raw) {
        Ok(n) => n,
        Err(e) => return Ok((false, VerifyResult::err("py_normalize_failed", e.to_string()))),
    };
    let baml = match normalize(&baml_raw) {
        Ok(n) => n,
        Err(e) => return Ok((false, VerifyResult::err("baml_normalize_failed", e.to_string()))),
    };

    let mut report = VerifyResult {
        verdict: String::new(),
        python_expr: Some(format!(
            "method={} url={} headers={:?} body={}",
            py.method, py.url, py.headers, py.body
        )),
        baml_expr: Some(format!(
            "method={} url={} headers={:?} body={}",
            baml.method, baml.url, baml.headers, baml.body
        )),
        z3_result: None,
        counterexample: None,
        error: None,
        init: None,
        preserve: None,
        post: None,
        invariant: None,
    };

    // 4. Input-independent parts
    if py.method.to_uppercase() != baml.method.to_uppercase() {
        report.verdict = "method_mismatch".into();
        return Ok((false, report));
    }
    if py.url != baml.url {
        report.verdict = "url_mismatch".into();
        return Ok((false, report));
    }
    for h in &["content-type", "authorization"] {
        let py_v = py.headers.get(*h);
        let baml_v = baml.headers.get(*h);
        if py_v != baml_v {
            report.verdict = format!("header_mismatch:{}", h);
            return Ok((false, report));
        }
    }

    // 5. Sentinel partition on body
    let py_body = &py.body;
    let baml_body = &baml.body;
    if py_body.matches(SENTINEL).count() != 1 {
        report.verdict = "python_sentinel_count".into();
        return Ok((false, report));
    }
    if baml_body.matches(SENTINEL).count() != 1 {
        report.verdict = "baml_sentinel_count".into();
        return Ok((false, report));
    }
    let (py_pre, py_suf) = split_once(py_body, SENTINEL).unwrap();
    let (baml_pre, baml_suf) = split_once(baml_body, SENTINEL).unwrap();

    // 6. Z3 proof over all strings
    let cfg = Config::new();
    let ctx = Context::new(&cfg);
    let text = Z3String::new_const(&ctx, param.clone());

    let py_pre_lit =
        Z3String::from_str(&ctx, &py_pre).map_err(|e| anyhow!("py prefix literal: {}", e))?;
    let py_suf_lit =
        Z3String::from_str(&ctx, &py_suf).map_err(|e| anyhow!("py suffix literal: {}", e))?;
    let baml_pre_lit =
        Z3String::from_str(&ctx, &baml_pre).map_err(|e| anyhow!("baml prefix literal: {}", e))?;
    let baml_suf_lit =
        Z3String::from_str(&ctx, &baml_suf).map_err(|e| anyhow!("baml suffix literal: {}", e))?;

    let py_expr = Z3String::concat(&ctx, &[&py_pre_lit, &text, &py_suf_lit]);
    let baml_expr = Z3String::concat(&ctx, &[&baml_pre_lit, &text, &baml_suf_lit]);

    let solver = Solver::new(&ctx);
    solver.assert(&py_expr._eq(&baml_expr).not());
    let result = solver.check();

    report.z3_result = Some(format!("{:?}", result).to_lowercase());
    match result {
        SatResult::Unsat => {
            report.verdict = "proven_equivalent".into();
            Ok((true, report))
        }
        SatResult::Sat => {
            if let Some(model) = solver.get_model() {
                if let Some(v) = model.eval(&text, true) {
                    report.counterexample = Some(json!({ param.as_str(): v.to_string() }));
                }
            }
            report.verdict = "counterexample".into();
            Ok((false, report))
        }
        SatResult::Unknown => {
            report.verdict = "unknown".into();
            Ok((false, report))
        }
    }
}

// ---------------------------------------------------------------------------
// Python side — monkey-patch http.client and capture request()
// ---------------------------------------------------------------------------

fn render_python_request(
    python_path: &Path,
    func: &str,
    param_name: &str,
) -> Result<RawRequest> {
    let abs = python_path
        .canonicalize()
        .with_context(|| format!("canonicalize {}", python_path.display()))?;
    let wrapper = build_wrapper(&abs, func, param_name);

    let python_bin = std::env::var("PYTHON_BIN").unwrap_or_else(|_| "python3".into());
    let out = Command::new(&python_bin)
        .arg("-c")
        .arg(&wrapper)
        .env("OPENAI_API_KEY", DUMMY_KEY)
        .env("API_KEY", DUMMY_KEY)
        .env("ANTHROPIC_API_KEY", DUMMY_KEY)
        .output()
        .with_context(|| format!("spawn `{}`", python_bin))?;
    if !out.status.success() {
        bail!(
            "python wrapper failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let payload = stdout
        .lines()
        .last()
        .ok_or_else(|| anyhow!("python wrapper produced no output"))?;
    let raw: RawRequest = serde_json::from_str(payload)
        .with_context(|| format!("parsing wrapper output: {}", payload))?;
    Ok(raw)
}

fn build_wrapper(python_path: &Path, func: &str, _param: &str) -> String {
    // Intercepts HTTPSConnection.request via SystemExit so no network I/O
    // happens. Encodes path/func/sentinel as JSON (valid Python string
    // literals) so we don't have to worry about shell/path escaping.
    let path_lit = serde_json::to_string(&python_path.display().to_string()).unwrap();
    let func_lit = serde_json::to_string(func).unwrap();
    let sentinel_lit = serde_json::to_string(SENTINEL).unwrap();

    let wrapper = r#"
import sys, json, importlib.util
import http.client as _hc

_captured = {}
_orig_init = _hc.HTTPSConnection.__init__
_orig_request = _hc.HTTPSConnection.request

def _init(self, host, *a, **kw):
    _captured['host'] = host
    return _orig_init(self, host, *a, **kw)

def _req(self, method, url, body=None, headers=None, *a, **kw):
    if isinstance(body, (bytes, bytearray)):
        body_s = body.decode('utf-8', 'replace')
    elif body is None:
        body_s = ''
    else:
        body_s = str(body)
    hdr_dict = {}
    if headers:
        if hasattr(headers, 'items'):
            hdr_dict = dict(headers.items())
        else:
            for k, v in headers:
                hdr_dict[str(k)] = str(v)
    _captured['method'] = method
    _captured['url'] = 'https://' + _captured.get('host', '') + url
    _captured['headers'] = hdr_dict
    _captured['body'] = body_s
    raise SystemExit(0)

_hc.HTTPSConnection.__init__ = _init
_hc.HTTPSConnection.request = _req

try:
    spec = importlib.util.spec_from_file_location('_usermod', __PATH_LIT__)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    try:
        getattr(mod, __FUNC_LIT__)(__SENTINEL_LIT__)
    except SystemExit:
        pass
except Exception as e:
    print(json.dumps({'_error': str(e)}), file=sys.stderr)
    sys.exit(1)

print(json.dumps(_captured))
"#;
    wrapper
        .replace("__PATH_LIT__", &path_lit)
        .replace("__FUNC_LIT__", &func_lit)
        .replace("__SENTINEL_LIT__", &sentinel_lit)
        .trim_start()
        .to_string()
}

// ---------------------------------------------------------------------------
// BAML side — invoke <Fn>$build_request via baml-cli
// ---------------------------------------------------------------------------

fn render_baml_request(baml_path: &Path, func: &str, param_name: &str) -> Result<RawRequest> {
    // baml-cli run needs a project dir, not a file.
    let baml_dir = baml_path
        .parent()
        .ok_or_else(|| anyhow!("baml path has no parent"))?;

    let baml_cli = std::env::var("BAML_CLI").unwrap_or_else(|_| "baml-cli".into());
    let json_args = json!({ param_name: SENTINEL }).to_string();

    let out = Command::new(&baml_cli)
        .args([
            "run",
            "--from",
            baml_dir.to_str().unwrap(),
            "--function",
            &format!("{}$build_request", func),
            "--json-args",
            &json_args,
            "--output",
            "json",
        ])
        .env("OPENAI_API_KEY", DUMMY_KEY)
        .env("ANTHROPIC_API_KEY", DUMMY_KEY)
        .output()
        .with_context(|| format!("spawn `{}`", baml_cli))?;

    if !out.status.success() {
        bail!(
            "$build_request failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }

    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut v: Value = serde_json::from_str(stdout.trim())
        .with_context(|| format!("parsing $build_request output: {}", stdout.trim()))?;
    // Drop the __type field if present
    if let Value::Object(ref mut m) = v {
        m.remove("__type");
    }
    let raw: RawRequest = serde_json::from_value(v)
        .with_context(|| format!("mapping $build_request JSON: {}", stdout.trim()))?;
    Ok(raw)
}

// ---------------------------------------------------------------------------
// Normalization — put both sides in a canonical form for byte comparison
// ---------------------------------------------------------------------------

fn normalize(r: &RawRequest) -> Result<RawRequest> {
    // Headers: lowercase keys.
    let headers: BTreeMap<String, String> = r
        .headers
        .iter()
        .map(|(k, v)| (k.to_ascii_lowercase(), v.clone()))
        .collect();

    // Body: JSON canonicalize + unwrap structured content.
    let body = if r.body.trim().is_empty() {
        String::new()
    } else {
        let mut v: Value = serde_json::from_str(&r.body)
            .with_context(|| format!("parsing body as JSON: {}", r.body))?;
        unwrap_structured_content(&mut v);
        canonical_json(&v)
    };

    Ok(RawRequest {
        method: r.method.to_ascii_uppercase(),
        url: r.url.clone(),
        headers,
        body,
    })
}

/// OpenAI accepts both `"content": "X"` and
/// `"content": [{"type": "text", "text": "X"}]`. BAML emits the latter;
/// Python typically writes the former. Unwrap.
fn unwrap_structured_content(v: &mut Value) {
    if let Some(messages) = v.get_mut("messages").and_then(Value::as_array_mut) {
        for msg in messages {
            if let Some(content) = msg.get_mut("content") {
                if let Value::Array(parts) = content {
                    if parts.len() == 1 {
                        if let Some(obj) = parts[0].as_object() {
                            if obj.get("type").and_then(Value::as_str) == Some("text") {
                                if let Some(text) = obj.get("text").cloned() {
                                    *content = text;
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// JSON serialization with sorted keys and no whitespace — matches Python's
/// `json.dumps(obj, sort_keys=True, separators=(",", ":"))`.
fn canonical_json(v: &Value) -> String {
    match v {
        Value::Object(map) => {
            let mut pairs: Vec<(&String, &Value)> = map.iter().collect();
            pairs.sort_by(|a, b| a.0.cmp(b.0));
            let parts: Vec<String> = pairs
                .iter()
                .map(|(k, v)| format!("{}:{}", serde_json::to_string(k).unwrap(), canonical_json(v)))
                .collect();
            format!("{{{}}}", parts.join(","))
        }
        Value::Array(arr) => {
            let parts: Vec<String> = arr.iter().map(canonical_json).collect();
            format!("[{}]", parts.join(","))
        }
        other => serde_json::to_string(other).unwrap(),
    }
}

fn split_once(s: &str, sep: &str) -> Option<(String, String)> {
    let idx = s.find(sep)?;
    Some((s[..idx].to_string(), s[idx + sep.len()..].to_string()))
}
