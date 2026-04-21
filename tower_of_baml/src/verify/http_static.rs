//! HTTP-mode verifier, pure-static variant.
//!
//! For programs that call an LLM via a recognized Python SDK, we derive the
//! outgoing HTTP request entirely from the AST. Each SDK has a known wire
//! contract (endpoint URL, auth scheme, JSON body shape); given that
//! contract, the kwargs of the SDK call fully determine the request.
//!
//! Currently supported SDK contracts:
//!   - openai      — `<x>.chat.completions.create(...)`
//!   - anthropic   — `<x>.messages.create(...)`
//!   - litellm     — `litellm.completion(model="<provider>/...")`, dispatches
//!                    to either openai or anthropic contract based on model prefix
//!
//! Multi-parameter functions are supported by assigning each `str` parameter
//! a unique SENTINEL string and partitioning the body into a sequence of
//! literal/param slots. Z3 then proves the slot sequences from both sides
//! are equivalent under all input assignments.

use anyhow::{anyhow, bail, Context as _, Result};
use rustpython_parser::ast::{self, Constant, Expr, Stmt};
use rustpython_parser::{parse as py_parse, Mode};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use z3::ast::{Ast, String as Z3String};
use z3::{Config, Context, SatResult, Solver};

use crate::verify::VerifyResult;

const SENTINEL_PREFIX: &str = "xSNTNL";  // followed by zero-padded index
const SENTINEL_SUFFIX: &str = "PLACEHLDRx";
const DUMMY_KEY: &str = "xDUMMYAPIKEYFORVERIFICATIONx";

fn sentinel_for(idx: usize) -> String {
    format!("{}{:03}{}", SENTINEL_PREFIX, idx, SENTINEL_SUFFIX)
}

// ---------------------------------------------------------------------------
// Body tree — JSON values with named param holes
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum BodyNode {
    Literal(Value),
    Param(String),                       // refers to a function parameter by name
    Array(Vec<BodyNode>),
    Object(Vec<(String, BodyNode)>),     // preserves insertion order; canonicalized later
    /// A template string assembled from literal text and parameter slots.
    /// Renders to a single JSON-encoded string. Used for f-strings and
    /// string concatenation where one or more params are interleaved with
    /// constants in the same string position.
    StringTemplate(Vec<StringPart>),
}

#[derive(Debug, Clone)]
enum StringPart {
    Literal(String),
    Param(String),
}

// ---------------------------------------------------------------------------
// SDK contracts — what the SDK emits at the wire level
// ---------------------------------------------------------------------------

struct ExtractedRequest {
    sdk_name: &'static str,
    method: String,
    url: String,
    headers: BTreeMap<String, String>,    // already lowercased
    body: BodyNode,
}

/// Try every registered SDK contract; return the first that matches the AST.
fn try_extract_any(
    source: &str,
    func_name: &str,
    params: &[String],
) -> Result<ExtractedRequest> {
    let parsed = py_parse(source, Mode::Module, "<input>")
        .map_err(|e| anyhow!("python parse error: {}", e))?;
    let body = match parsed {
        ast::Mod::Module(m) => m.body,
        _ => bail!("expected a Python module"),
    };
    let func = body
        .iter()
        .find_map(|s| if let Stmt::FunctionDef(f) = s { Some(f) } else { None })
        .ok_or_else(|| anyhow!("no top-level function in source"))?;
    if func.name.as_str() != func_name {
        bail!(
            "first top-level function is `{}`, not `{}`",
            func.name,
            func_name
        );
    }

    // Try each contract in order. Each one walks the function body looking
    // for its own call shape; the first to find one wins.
    if let Some(req) = try_extract_openai(&func.body, params)? {
        return Ok(req);
    }
    if let Some(req) = try_extract_anthropic(&func.body, params)? {
        return Ok(req);
    }
    if let Some(req) = try_extract_litellm(&func.body, params)? {
        return Ok(req);
    }
    bail!("no recognized SDK call (openai / anthropic / litellm) found in `{}`", func_name)
}

// ---- OpenAI contract -------------------------------------------------------

fn try_extract_openai(body: &[Stmt], params: &[String]) -> Result<Option<ExtractedRequest>> {
    let Some(call) = find_call_with_attr_chain(body, &["chat", "completions", "create"]) else {
        return Ok(None);
    };
    let kwargs_node = kwargs_to_body_node(&call.keywords, params)?;
    let mut headers = BTreeMap::new();
    headers.insert("content-type".into(), "application/json".into());
    headers.insert("authorization".into(), format!("Bearer {}", DUMMY_KEY));
    Ok(Some(ExtractedRequest {
        sdk_name: "openai",
        method: "POST".into(),
        url: "https://api.openai.com/v1/chat/completions".into(),
        headers,
        body: kwargs_node,
    }))
}

// ---- Anthropic contract ----------------------------------------------------

fn try_extract_anthropic(body: &[Stmt], params: &[String]) -> Result<Option<ExtractedRequest>> {
    let Some(call) = find_call_with_attr_chain(body, &["messages", "create"]) else {
        return Ok(None);
    };
    let kwargs_node = kwargs_to_body_node(&call.keywords, params)?;
    let mut headers = BTreeMap::new();
    headers.insert("content-type".into(), "application/json".into());
    headers.insert("x-api-key".into(), DUMMY_KEY.into());
    headers.insert("anthropic-version".into(), "2023-06-01".into());
    Ok(Some(ExtractedRequest {
        sdk_name: "anthropic",
        method: "POST".into(),
        url: "https://api.anthropic.com/v1/messages".into(),
        headers,
        body: kwargs_node,
    }))
}

// ---- LiteLLM contract ------------------------------------------------------
//
// litellm.completion(model="<provider>/<model>", ...) dispatches to the
// underlying provider. We read the model prefix to decide which endpoint
// contract applies. Currently routes openai/* and anthropic/* prefixes.

fn try_extract_litellm(body: &[Stmt], params: &[String]) -> Result<Option<ExtractedRequest>> {
    let Some(call) = find_call_named(body, &["litellm", "completion"]) else {
        return Ok(None);
    };
    let kwargs_node = kwargs_to_body_node(&call.keywords, params)?;

    // Look up the `model` kwarg; it must be a literal string with a
    // <provider>/<model> prefix we can route on.
    let model_str = literal_string_kwarg(&call.keywords, "model")
        .ok_or_else(|| anyhow!("litellm.completion: `model` kwarg must be a literal string"))?;

    let (provider, _suffix) = model_str
        .split_once('/')
        .ok_or_else(|| anyhow!("litellm: model `{}` has no provider prefix", model_str))?;

    match provider {
        "openai" => {
            // litellm strips the prefix and forwards to openai's endpoint with the rest of the model name.
            // Body should match what openai's SDK would emit, with the model name shortened.
            let body_with_unprefixed_model = strip_model_prefix(kwargs_node, "openai/")?;
            let mut headers = BTreeMap::new();
            headers.insert("content-type".into(), "application/json".into());
            headers.insert("authorization".into(), format!("Bearer {}", DUMMY_KEY));
            Ok(Some(ExtractedRequest {
                sdk_name: "litellm/openai",
                method: "POST".into(),
                url: "https://api.openai.com/v1/chat/completions".into(),
                headers,
                body: body_with_unprefixed_model,
            }))
        }
        "anthropic" => {
            let body_with_unprefixed_model = strip_model_prefix(kwargs_node, "anthropic/")?;
            let mut headers = BTreeMap::new();
            headers.insert("content-type".into(), "application/json".into());
            headers.insert("x-api-key".into(), DUMMY_KEY.into());
            headers.insert("anthropic-version".into(), "2023-06-01".into());
            Ok(Some(ExtractedRequest {
                sdk_name: "litellm/anthropic",
                method: "POST".into(),
                url: "https://api.anthropic.com/v1/messages".into(),
                headers,
                body: body_with_unprefixed_model,
            }))
        }
        other => bail!("litellm: unsupported provider prefix `{}/`", other),
    }
}

/// Replace `BodyNode::Literal("<prefix><rest>")` at the `model` key with `Literal("<rest>")`.
fn strip_model_prefix(mut body: BodyNode, prefix: &str) -> Result<BodyNode> {
    if let BodyNode::Object(ref mut kv) = body {
        for (k, v) in kv.iter_mut() {
            if k == "model" {
                if let BodyNode::Literal(Value::String(s)) = v {
                    if let Some(rest) = s.strip_prefix(prefix) {
                        *s = rest.to_string();
                    } else {
                        bail!("litellm: model `{}` does not start with `{}`", s, prefix);
                    }
                } else {
                    bail!("litellm: `model` must be a string literal");
                }
            }
        }
    }
    Ok(body)
}

// ---------------------------------------------------------------------------
// AST walking helpers
// ---------------------------------------------------------------------------

fn find_call_with_attr_chain<'a>(body: &'a [Stmt], chain: &[&str]) -> Option<&'a ast::ExprCall> {
    let mut found: Option<*const ast::ExprCall> = None;
    for stmt in body {
        walk_stmt(stmt, &mut |e| {
            if found.is_some() {
                return;
            }
            if let Expr::Call(call) = e {
                if attr_chain_matches(&call.func, chain) {
                    found = Some(call as *const _);
                }
            }
        });
        if found.is_some() {
            break;
        }
    }
    // SAFETY: pointer derived from a reference into `body`; lives for the borrow.
    found.map(|p| unsafe { &*p })
}

fn find_call_named<'a>(body: &'a [Stmt], chain: &[&str]) -> Option<&'a ast::ExprCall> {
    let mut found: Option<*const ast::ExprCall> = None;
    for stmt in body {
        walk_stmt(stmt, &mut |e| {
            if found.is_some() {
                return;
            }
            if let Expr::Call(call) = e {
                if name_chain_matches(&call.func, chain) {
                    found = Some(call as *const _);
                }
            }
        });
        if found.is_some() {
            break;
        }
    }
    found.map(|p| unsafe { &*p })
}

/// Match e.g. `<anything>.chat.completions.create` — chain in reverse from the call site.
fn attr_chain_matches(func: &Expr, chain: &[&str]) -> bool {
    let mut cur = func;
    for seg in chain.iter().rev() {
        let Expr::Attribute(a) = cur else { return false; };
        if a.attr.as_str() != *seg {
            return false;
        }
        cur = a.value.as_ref();
    }
    true
}

/// Match `litellm.completion` — full module-qualified path from the root.
fn name_chain_matches(func: &Expr, chain: &[&str]) -> bool {
    let mut got: Vec<&str> = Vec::new();
    let mut cur = func;
    loop {
        match cur {
            Expr::Attribute(a) => {
                got.push(a.attr.as_str());
                cur = a.value.as_ref();
            }
            Expr::Name(n) => {
                got.push(n.id.as_str());
                break;
            }
            _ => return false,
        }
    }
    got.reverse();
    got == chain
}

fn literal_string_kwarg(kws: &[ast::Keyword], name: &str) -> Option<String> {
    for kw in kws {
        if kw.arg.as_ref().map(|a| a.as_str()) == Some(name) {
            if let Expr::Constant(c) = &kw.value {
                if let Constant::Str(s) = &c.value {
                    return Some(s.clone());
                }
            }
        }
    }
    None
}

fn kwargs_to_body_node(
    kws: &[ast::Keyword],
    param_names: &[String],
) -> Result<BodyNode> {
    let mut kv: Vec<(String, BodyNode)> = Vec::new();
    for kw in kws {
        let key = kw
            .arg
            .as_ref()
            .ok_or_else(|| anyhow!("`**kwargs` splat not supported; use explicit keyword arguments"))?
            .to_string();
        let value = expr_to_body_node(&kw.value, param_names)
            .with_context(|| format!("translating kwarg `{}`", key))?;
        kv.push((key, value));
    }
    if kv.is_empty() {
        bail!("call has no keyword arguments");
    }
    Ok(BodyNode::Object(kv))
}

fn expr_to_body_node(expr: &Expr, param_names: &[String]) -> Result<BodyNode> {
    match expr {
        Expr::Name(n) => {
            if param_names.iter().any(|p| p == n.id.as_str()) {
                Ok(BodyNode::Param(n.id.to_string()))
            } else {
                bail!(
                    "identifier `{}` is not a function parameter (must be a literal or one of {:?})",
                    n.id,
                    param_names
                )
            }
        }
        Expr::Constant(c) => match &c.value {
            Constant::Str(s) => Ok(BodyNode::Literal(Value::String(s.clone()))),
            Constant::Int(big) => {
                let n: i64 = big
                    .try_into()
                    .map_err(|_| anyhow!("integer literal too large for i64"))?;
                Ok(BodyNode::Literal(json!(n)))
            }
            Constant::Float(f) => Ok(BodyNode::Literal(json!(f))),
            Constant::Bool(b) => Ok(BodyNode::Literal(Value::Bool(*b))),
            Constant::None => Ok(BodyNode::Literal(Value::Null)),
            other => bail!("unsupported constant: {:?}", other),
        },
        Expr::List(l) => {
            let mut items = Vec::with_capacity(l.elts.len());
            for item in &l.elts {
                items.push(expr_to_body_node(item, param_names)?);
            }
            Ok(BodyNode::Array(items))
        }
        Expr::Dict(d) => {
            let mut kv: Vec<(String, BodyNode)> = Vec::new();
            for (k_opt, v) in d.keys.iter().zip(d.values.iter()) {
                let key = match k_opt {
                    Some(Expr::Constant(c)) => match &c.value {
                        Constant::Str(s) => s.clone(),
                        _ => bail!("dict key must be a string literal"),
                    },
                    _ => bail!("dict key must be a string literal"),
                };
                let value = expr_to_body_node(v, param_names)?;
                kv.push((key, value));
            }
            Ok(BodyNode::Object(kv))
        }
        Expr::UnaryOp(u) if matches!(u.op, ast::UnaryOp::USub) => {
            if let Expr::Constant(c) = u.operand.as_ref() {
                match &c.value {
                    Constant::Int(big) => {
                        let n: i64 = big
                            .try_into()
                            .map_err(|_| anyhow!("integer literal too large for i64"))?;
                        Ok(BodyNode::Literal(json!(-n)))
                    }
                    Constant::Float(f) => Ok(BodyNode::Literal(json!(-f))),
                    other => bail!("cannot negate {:?}", other),
                }
            } else {
                bail!("unary minus only supported on numeric literals")
            }
        }
        // f-string with embedded params: f"Topic: {topic}\nText: {text}"
        Expr::JoinedStr(j) => {
            let mut parts: Vec<StringPart> = Vec::new();
            for v in &j.values {
                match v {
                    Expr::Constant(c) => {
                        if let Constant::Str(s) = &c.value {
                            parts.push(StringPart::Literal(s.clone()));
                        } else {
                            bail!("non-string constant in f-string");
                        }
                    }
                    Expr::FormattedValue(fv) => {
                        if fv.format_spec.is_some() {
                            bail!("f-string format specs not supported");
                        }
                        match fv.value.as_ref() {
                            Expr::Name(n) => {
                                if param_names.iter().any(|p| p == n.id.as_str()) {
                                    parts.push(StringPart::Param(n.id.to_string()));
                                } else {
                                    bail!(
                                        "f-string interpolates `{}`, which is not a function parameter",
                                        n.id
                                    );
                                }
                            }
                            _ => bail!("f-string interpolations must be a bare parameter name"),
                        }
                    }
                    _ => bail!("unsupported f-string piece"),
                }
            }
            Ok(BodyNode::StringTemplate(parts))
        }
        // String concatenation: "a " + b + " c"
        Expr::BinOp(b) if matches!(b.op, ast::Operator::Add) => {
            // Flatten left-associative + chain into a list, then build a template.
            let mut flat: Vec<&Expr> = Vec::new();
            collect_concat_chain(expr, &mut flat);
            let mut parts: Vec<StringPart> = Vec::new();
            for piece in flat {
                match piece {
                    Expr::Constant(c) => {
                        if let Constant::Str(s) = &c.value {
                            parts.push(StringPart::Literal(s.clone()));
                        } else {
                            bail!("non-string constant in `+` chain");
                        }
                    }
                    Expr::Name(n) => {
                        if param_names.iter().any(|p| p == n.id.as_str()) {
                            parts.push(StringPart::Param(n.id.to_string()));
                        } else {
                            bail!(
                                "`+` chain references `{}`, which is not a function parameter",
                                n.id
                            );
                        }
                    }
                    _ => bail!("`+` chain may only contain string literals and parameter names"),
                }
            }
            Ok(BodyNode::StringTemplate(parts))
        }
        other => bail!("unsupported expression in SDK kwargs: {}", other.python_name()),
    }
}

/// Recurse through nested BinOp(Add) producing a flat list of leaves.
fn collect_concat_chain<'a>(expr: &'a Expr, out: &mut Vec<&'a Expr>) {
    if let Expr::BinOp(b) = expr {
        if matches!(b.op, ast::Operator::Add) {
            collect_concat_chain(&b.left, out);
            collect_concat_chain(&b.right, out);
            return;
        }
    }
    out.push(expr);
}

fn walk_stmt(stmt: &Stmt, visit: &mut impl FnMut(&Expr)) {
    match stmt {
        Stmt::Expr(e) => walk_expr(&e.value, visit),
        Stmt::Return(r) => {
            if let Some(v) = &r.value {
                walk_expr(v, visit);
            }
        }
        Stmt::Assign(a) => walk_expr(&a.value, visit),
        Stmt::AugAssign(a) => walk_expr(&a.value, visit),
        Stmt::AnnAssign(a) => {
            if let Some(v) = &a.value {
                walk_expr(v, visit);
            }
        }
        Stmt::If(i) => {
            walk_expr(&i.test, visit);
            for s in &i.body {
                walk_stmt(s, visit);
            }
            for s in &i.orelse {
                walk_stmt(s, visit);
            }
        }
        Stmt::For(f) => {
            walk_expr(&f.iter, visit);
            for s in &f.body {
                walk_stmt(s, visit);
            }
        }
        Stmt::While(w) => {
            walk_expr(&w.test, visit);
            for s in &w.body {
                walk_stmt(s, visit);
            }
        }
        _ => {}
    }
}

fn walk_expr(expr: &Expr, visit: &mut impl FnMut(&Expr)) {
    visit(expr);
    match expr {
        Expr::Call(c) => {
            walk_expr(&c.func, visit);
            for a in &c.args {
                walk_expr(a, visit);
            }
            for kw in &c.keywords {
                walk_expr(&kw.value, visit);
            }
        }
        Expr::Attribute(a) => walk_expr(&a.value, visit),
        Expr::BinOp(b) => {
            walk_expr(&b.left, visit);
            walk_expr(&b.right, visit);
        }
        Expr::UnaryOp(u) => walk_expr(&u.operand, visit),
        Expr::Dict(d) => {
            for k in &d.keys {
                if let Some(k) = k {
                    walk_expr(k, visit);
                }
            }
            for v in &d.values {
                walk_expr(v, visit);
            }
        }
        Expr::List(l) => {
            for e in &l.elts {
                walk_expr(e, visit);
            }
        }
        Expr::Subscript(s) => {
            walk_expr(&s.value, visit);
            walk_expr(&s.slice, visit);
        }
        Expr::JoinedStr(j) => {
            for v in &j.values {
                walk_expr(v, visit);
            }
        }
        Expr::FormattedValue(f) => walk_expr(&f.value, visit),
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Canonical JSON with multi-param sentinels
// ---------------------------------------------------------------------------

/// Serialize `node` to canonical JSON, mapping each `Param(name)` to its
/// per-name SENTINEL via the sentinels map.
fn canonical_json(node: &BodyNode, sentinels: &BTreeMap<String, String>) -> String {
    match node {
        BodyNode::Literal(v) => serde_canonical(v),
        BodyNode::Param(name) => {
            let s = sentinels
                .get(name)
                .cloned()
                .unwrap_or_else(|| name.clone());
            serde_canonical(&Value::String(s))
        }
        BodyNode::Array(items) => {
            let parts: Vec<String> = items.iter().map(|n| canonical_json(n, sentinels)).collect();
            format!("[{}]", parts.join(","))
        }
        BodyNode::Object(kv) => {
            let mut pairs: Vec<(&String, &BodyNode)> = kv.iter().map(|(k, v)| (k, v)).collect();
            pairs.sort_by(|a, b| a.0.cmp(b.0));
            let parts: Vec<String> = pairs
                .iter()
                .map(|(k, v)| {
                    format!(
                        "{}:{}",
                        serde_canonical(&Value::String((*k).clone())),
                        canonical_json(v, sentinels)
                    )
                })
                .collect();
            format!("{{{}}}", parts.join(","))
        }
        BodyNode::StringTemplate(parts) => {
            // Build the assembled string with sentinels in param positions,
            // then JSON-encode (escapes quotes, newlines, etc.).
            let mut s = String::new();
            for p in parts {
                match p {
                    StringPart::Literal(t) => s.push_str(t),
                    StringPart::Param(name) => {
                        let sent = sentinels.get(name).cloned().unwrap_or_else(|| name.clone());
                        s.push_str(&sent);
                    }
                }
            }
            serde_canonical(&Value::String(s))
        }
    }
}

fn serde_canonical(v: &Value) -> String {
    match v {
        Value::Object(map) => {
            let mut pairs: Vec<(&String, &Value)> = map.iter().collect();
            pairs.sort_by(|a, b| a.0.cmp(b.0));
            let parts: Vec<String> = pairs
                .iter()
                .map(|(k, v)| {
                    format!(
                        "{}:{}",
                        serde_json::to_string(k).unwrap(),
                        serde_canonical(v)
                    )
                })
                .collect();
            format!("{{{}}}", parts.join(","))
        }
        Value::Array(arr) => {
            let parts: Vec<String> = arr.iter().map(serde_canonical).collect();
            format!("[{}]", parts.join(","))
        }
        other => serde_json::to_string(other).unwrap(),
    }
}

// ---------------------------------------------------------------------------
// BAML side — render request via $build_request, normalize
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, Clone)]
struct RawRequest {
    method: String,
    url: String,
    headers: BTreeMap<String, String>,
    body: String,
}

fn render_baml_request(
    baml_path: &Path,
    func: &str,
    param_to_sentinel: &BTreeMap<String, String>,
) -> Result<RawRequest> {
    let baml_dir = baml_path
        .parent()
        .ok_or_else(|| anyhow!("baml path has no parent"))?;
    let baml_cli = std::env::var("BAML_CLI").unwrap_or_else(|_| "baml-cli".into());

    let json_args: Value = param_to_sentinel
        .iter()
        .map(|(k, v)| (k.clone(), Value::String(v.clone())))
        .collect::<serde_json::Map<_, _>>()
        .into();
    let json_args_str = json_args.to_string();

    let out = Command::new(&baml_cli)
        .args([
            "run",
            "--from",
            baml_dir.to_str().unwrap(),
            "--function",
            &format!("{}$build_request", func),
            "--json-args",
            &json_args_str,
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
    if let Value::Object(ref mut m) = v {
        m.remove("__type");
    }
    let raw: RawRequest = serde_json::from_value(v)
        .with_context(|| format!("mapping $build_request JSON: {}", stdout.trim()))?;
    Ok(raw)
}

fn normalize(r: &RawRequest) -> Result<RawRequest> {
    let headers: BTreeMap<String, String> = r
        .headers
        .iter()
        .map(|(k, v)| (k.to_ascii_lowercase(), v.clone()))
        .collect();
    let body = if r.body.trim().is_empty() {
        String::new()
    } else {
        let mut v: Value = serde_json::from_str(&r.body)
            .with_context(|| format!("parsing body as JSON: {}", r.body))?;
        unwrap_structured_content(&mut v);
        serde_canonical(&v)
    };
    Ok(RawRequest {
        method: r.method.to_ascii_uppercase(),
        url: r.url.clone(),
        headers,
        body,
    })
}

/// OpenAI- and Anthropic-style structured-content blocks are equivalent
/// to plain strings whenever they're a single `{"type":"text","text":"X"}`
/// element. BAML emits the structured form; SDKs typically write the plain
/// form. Unwrap so the canonical-JSON comparison succeeds.
fn unwrap_structured_content(v: &mut Value) {
    fn maybe_unwrap(field: &mut Value) {
        if let Value::Array(parts) = field {
            if parts.len() == 1 {
                if let Some(obj) = parts[0].as_object() {
                    if obj.get("type").and_then(Value::as_str) == Some("text") {
                        if let Some(text) = obj.get("text").cloned() {
                            *field = text;
                        }
                    }
                }
            }
        }
    }
    if let Some(messages) = v.get_mut("messages").and_then(Value::as_array_mut) {
        for msg in messages {
            if let Some(content) = msg.get_mut("content") {
                maybe_unwrap(content);
            }
        }
    }
    // Anthropic: top-level `system` field, same array-of-text-parts shape.
    if let Some(system) = v.get_mut("system") {
        maybe_unwrap(system);
    }
}

// ---------------------------------------------------------------------------
// Multi-param body partitioning + Z3 proof
// ---------------------------------------------------------------------------

/// A piece of a partitioned body. Either fixed bytes (slab between sentinels)
/// or a hole that will be filled by a parameter.
#[derive(Debug, Clone)]
enum Slot {
    Fixed(String),
    Param(String),
}

/// Split `body` into a sequence of Slot::Fixed / Slot::Param using each
/// param's sentinel. Each sentinel must occur exactly once in `body`.
fn partition_body(
    body: &str,
    sentinels: &BTreeMap<String, String>,
) -> Result<Vec<Slot>> {
    // Find each sentinel's start position in the body. Each must occur once.
    let mut positions: Vec<(usize, &str, &str)> = Vec::new();
    for (param, sentinel) in sentinels {
        let count = body.matches(sentinel.as_str()).count();
        if count != 1 {
            bail!(
                "sentinel for param `{}` must appear exactly once in body; found {}",
                param,
                count
            );
        }
        let pos = body.find(sentinel.as_str()).unwrap();
        positions.push((pos, param, sentinel));
    }
    positions.sort_by_key(|p| p.0);

    let mut slots: Vec<Slot> = Vec::new();
    let mut cursor = 0usize;
    for (pos, param, sentinel) in positions {
        if pos > cursor {
            slots.push(Slot::Fixed(body[cursor..pos].to_string()));
        }
        slots.push(Slot::Param((*param).to_string()));
        cursor = pos + sentinel.len();
    }
    if cursor < body.len() {
        slots.push(Slot::Fixed(body[cursor..].to_string()));
    }
    Ok(slots)
}

/// Proof: given two slot sequences over the same param universe, prove the
/// two are equal under all string assignments to the params.
///
/// Approach: build Concat expressions for each side, with a shared
/// `Z3 String` variable per param. Assert inequality, expect unsat.
fn prove_slot_equivalence(
    py_slots: &[Slot],
    baml_slots: &[Slot],
    param_names: &[String],
) -> Result<(SatResult, Option<BTreeMap<String, String>>)> {
    let cfg = Config::new();
    let ctx = Context::new(&cfg);

    let mut param_vars: BTreeMap<String, Z3String> = BTreeMap::new();
    for p in param_names {
        param_vars.insert(p.clone(), Z3String::new_const(&ctx, p.clone()));
    }

    let build = |slots: &[Slot]| -> Result<Z3String> {
        let mut parts: Vec<Z3String> = Vec::new();
        for s in slots {
            match s {
                Slot::Fixed(lit) => parts.push(
                    Z3String::from_str(&ctx, lit).map_err(|e| anyhow!("z3 string lit: {}", e))?,
                ),
                Slot::Param(name) => parts.push(
                    param_vars
                        .get(name)
                        .ok_or_else(|| anyhow!("unknown param `{}`", name))?
                        .clone(),
                ),
            }
        }
        if parts.is_empty() {
            Ok(Z3String::from_str(&ctx, "").unwrap())
        } else if parts.len() == 1 {
            Ok(parts.into_iter().next().unwrap())
        } else {
            let refs: Vec<&Z3String> = parts.iter().collect();
            Ok(Z3String::concat(&ctx, &refs))
        }
    };

    let py_expr = build(py_slots)?;
    let baml_expr = build(baml_slots)?;

    let solver = Solver::new(&ctx);
    solver.assert(&py_expr._eq(&baml_expr).not());
    let result = solver.check();

    let model = if result == SatResult::Sat {
        let mut m = BTreeMap::new();
        if let Some(model) = solver.get_model() {
            for (p, v) in &param_vars {
                if let Some(eval) = model.eval(v, true) {
                    m.insert(p.clone(), eval.to_string());
                }
            }
        }
        Some(m)
    } else {
        None
    };
    Ok((result, model))
}

// ---------------------------------------------------------------------------
// Public entry point
// ---------------------------------------------------------------------------

pub fn prove(
    python_path: &Path,
    baml_path: &Path,
    python_func: &str,
    baml_func: &str,
    params: &[String],
) -> Result<(bool, VerifyResult)> {
    if params.is_empty() {
        return Ok((
            false,
            VerifyResult::err(
                "http_static_param_count",
                "http_static mode requires at least one parameter".to_string(),
            ),
        ));
    }

    // 1. Parse Python; pick the first matching SDK contract.
    let source = std::fs::read_to_string(python_path)
        .with_context(|| format!("reading {}", python_path.display()))?;
    let extracted = match try_extract_any(&source, python_func, params) {
        Ok(x) => x,
        Err(e) => {
            return Ok((
                false,
                VerifyResult::err("python_ast_pattern_not_found", e.to_string()),
            ));
        }
    };

    // 2. Per-param sentinel assignment.
    let sentinels: BTreeMap<String, String> = params
        .iter()
        .enumerate()
        .map(|(i, p)| (p.clone(), sentinel_for(i)))
        .collect();
    // 3. Render Python body with sentinels in param slots.
    let py_body = canonical_json(&extracted.body, &sentinels);

    // 4. Render BAML side.
    let baml_raw = match render_baml_request(baml_path, baml_func, &sentinels) {
        Ok(r) => r,
        Err(e) => {
            return Ok((
                false,
                VerifyResult::err("baml_build_request_failed", e.to_string()),
            ));
        }
    };
    let baml = match normalize(&baml_raw) {
        Ok(r) => r,
        Err(e) => {
            return Ok((
                false,
                VerifyResult::err("baml_normalize_failed", e.to_string()),
            ));
        }
    };

    let mut report = VerifyResult {
        verdict: String::new(),
        python_expr: Some(format!(
            "[{}] method={} url={} body={}",
            extracted.sdk_name, extracted.method, extracted.url, py_body
        )),
        baml_expr: Some(format!(
            "method={} url={} body={}",
            baml.method, baml.url, baml.body
        )),
        z3_result: None,
        counterexample: None,
        error: None,
        init: None,
        preserve: None,
        post: None,
        invariant: None,
    };

    // 5. Input-independent parts.
    if extracted.method != baml.method {
        report.verdict = "method_mismatch".into();
        return Ok((false, report));
    }
    if extracted.url != baml.url {
        report.verdict = "url_mismatch".into();
        return Ok((false, report));
    }
    for (k, v) in &extracted.headers {
        if baml.headers.get(k).map(String::as_str) != Some(v.as_str()) {
            report.verdict = format!("header_mismatch:{}", k);
            return Ok((false, report));
        }
    }

    // 6. Multi-sentinel slot partitioning on both sides.
    let py_slots = match partition_body(&py_body, &sentinels) {
        Ok(s) => s,
        Err(e) => {
            report.verdict = format!("python_slot_partition_failed: {}", e);
            return Ok((false, report));
        }
    };
    let baml_slots = match partition_body(&baml.body, &sentinels) {
        Ok(s) => s,
        Err(e) => {
            report.verdict = format!("baml_slot_partition_failed: {}", e);
            return Ok((false, report));
        }
    };

    // 7. Z3 over all string assignments.
    let (result, cx) = prove_slot_equivalence(&py_slots, &baml_slots, params)?;
    report.z3_result = Some(format!("{:?}", result).to_lowercase());
    match result {
        SatResult::Unsat => {
            report.verdict = "proven_equivalent".into();
            Ok((true, report))
        }
        SatResult::Sat => {
            if let Some(model) = cx {
                report.counterexample = Some(serde_json::to_value(model).unwrap_or(Value::Null));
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
