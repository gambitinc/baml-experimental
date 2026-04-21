//! Inspect a Python source file and decide which `tower` mode (if any) it
//! is a candidate for.
//!
//! Heuristic — keep it simple and predictable:
//!
//! 1. Find the first top-level `def`. If none, skip.
//! 2. Strip a leading docstring; check it for `@tower-pre:` / `@tower-spec:`.
//! 3. If the body is a single `return <expr>;`:
//!    - String shape (return type `str`, or expression contains a string
//!      literal / f-string)  →  `string` mode
//!    - Otherwise (return type `int`, or body uses only int operands) →
//!      `arithmetic` mode
//! 4. If the body matches `let-style assignments + while + return`:
//!    - With both `@tower-pre` and `@tower-spec` → `loop` mode
//!    - Without → skip with reason
//! 5. Anything else → skip
//!
//! We deliberately avoid trying to infer pre/spec automatically — that's a
//! correctness-critical input and demanding the user supply it via
//! docstring annotation is the right tradeoff.

use anyhow::{anyhow, Result};
use regex::Regex;
use rustpython_parser::ast::{self, Constant, Expr, Operator, Stmt};
use rustpython_parser::{parse, Mode};

#[derive(Debug, Clone)]
pub enum Mode2 {
    Arithmetic {
        func_name: String,
    },
    Loop {
        func_name: String,
        pre: String,
        spec: String,
    },
    String {
        func_name: String,
    },
    Http {
        func_name: String,
    },
    /// openai / anthropic / litellm SDK usage; verified via tower's
    /// pure-static AST-based proof (http_static mode).
    HttpStatic {
        func_name: String,
        sdk: String,
    },
    Skip {
        reason: String,
    },
}

pub fn classify(source: &str) -> Result<Mode2> {
    let parsed = match parse(source, Mode::Module, "<input>") {
        Ok(p) => p,
        Err(e) => return Ok(Mode2::Skip { reason: format!("parse_error: {}", e) }),
    };
    let body = match parsed {
        ast::Mod::Module(m) => m.body,
        _ => return Ok(Mode2::Skip { reason: "not_a_module".into() }),
    };

    // First top-level FunctionDef (skipping AsyncFunctionDef / classes / etc.)
    let func = body.iter().find_map(|s| {
        if let Stmt::FunctionDef(f) = s {
            Some(f)
        } else {
            None
        }
    });
    let func = match func {
        Some(f) => f,
        None => return Ok(Mode2::Skip { reason: "no_top_level_function".into() }),
    };

    let func_name = func.name.to_string();
    let docstring = extract_docstring(&func.body).unwrap_or_default();
    let pre = find_annotation(&docstring, "@tower-pre");
    let spec = find_annotation(&docstring, "@tower-spec");

    let effective_body = strip_leading_docstring(&func.body);

    // Case A: single return → arithmetic or string
    if effective_body.len() == 1 {
        if let Stmt::Return(ret) = effective_body[0] {
            let val = ret.value.as_deref().ok_or_else(|| anyhow!("bare return"))?;
            return Ok(classify_return(val, func, func_name));
        }
    }

    // Case B1: LLM SDK call (openai / anthropic / litellm). Match before
    // the raw-HTTP case because SDK candidates shouldn't fall through to
    // runtime monkey-patching.
    if let Some(sdk) = detect_llm_sdk(&effective_body) {
        if has_str_params(func) {
            return Ok(Mode2::HttpStatic { func_name, sdk });
        }
    }

    // Case B2: raw HTTP-shaped body (http.client.HTTPSConnection + .request("POST", ...))
    // Match this BEFORE loop shape because a single-loop POST call isn't
    // what we mean by "loop" mode.
    if has_http_shape(&effective_body) && params_are_single_string(func) {
        return Ok(Mode2::Http { func_name });
    }

    // Case C: loop shape
    if has_loop_shape(effective_body) {
        return match (pre, spec) {
            (Some(pre), Some(spec)) => Ok(Mode2::Loop {
                func_name,
                pre,
                spec,
            }),
            _ => Ok(Mode2::Skip {
                reason: "loop_needs_@tower-pre_and_@tower-spec_in_docstring".into(),
            }),
        };
    }

    Ok(Mode2::Skip {
        reason: "unrecognized_function_shape".into(),
    })
}

/// True iff the function takes exactly one string-typed parameter.
fn params_are_single_string(func: &ast::StmtFunctionDef) -> bool {
    if func.args.args.len() != 1 {
        return false;
    }
    let arg = &func.args.args[0];
    match arg.def.annotation.as_deref() {
        Some(Expr::Name(n)) => n.id.as_str() == "str",
        _ => false,
    }
}

/// True iff every function parameter is annotated as `str`. Looser than
/// `params_are_single_string` — multi-param SDK calls are fine.
fn has_str_params(func: &ast::StmtFunctionDef) -> bool {
    if func.args.args.is_empty() {
        return false;
    }
    for arg in func.args.args.iter() {
        match arg.def.annotation.as_deref() {
            Some(Expr::Name(n)) if n.id.as_str() == "str" => {}
            _ => return false,
        }
    }
    true
}

/// Scan body for known LLM SDK call patterns. Returns the SDK name if
/// matched; None otherwise. Currently recognizes:
///   - openai      → `<x>.chat.completions.create(...)`
///   - anthropic   → `<x>.messages.create(...)`
///   - litellm     → `litellm.completion(...)`
fn detect_llm_sdk(body: &[&Stmt]) -> Option<String> {
    let mut sdk: Option<String> = None;
    for stmt in body {
        walk_stmt(stmt, &mut |expr| {
            if sdk.is_some() {
                return;
            }
            if let Expr::Call(call) = expr {
                // openai: <x>.chat.completions.create
                if attr_chain_ends_with(&call.func, &["chat", "completions", "create"]) {
                    sdk = Some("openai".into());
                    return;
                }
                // anthropic: <x>.messages.create
                if attr_chain_ends_with(&call.func, &["messages", "create"]) {
                    sdk = Some("anthropic".into());
                    return;
                }
                // litellm: litellm.completion(...)
                if name_chain_equals(&call.func, &["litellm", "completion"]) {
                    sdk = Some("litellm".into());
                    return;
                }
            }
        });
        if sdk.is_some() {
            break;
        }
    }
    sdk
}

fn attr_chain_ends_with(func: &Expr, segments: &[&str]) -> bool {
    let mut cur = func;
    for seg in segments.iter().rev() {
        let Expr::Attribute(a) = cur else { return false; };
        if a.attr.as_str() != *seg {
            return false;
        }
        cur = a.value.as_ref();
    }
    true
}

fn name_chain_equals(func: &Expr, segments: &[&str]) -> bool {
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
    got == segments
}

/// True iff the function body contains both a `http.client.HTTPSConnection(...)`
/// construction and a `.request("POST", ...)` call. We don't require a
/// particular structural order; we just use this as a strong hint that
/// the function is an HTTP-POST builder.
fn has_http_shape(body: &[&Stmt]) -> bool {
    let mut saw_https_conn = false;
    let mut saw_post_request = false;
    for stmt in body {
        walk_stmt(stmt, &mut |expr| {
            if let Expr::Call(call) = expr {
                if call_path_ends_with(&call.func, &["http", "client", "HTTPSConnection"])
                    || call_path_ends_with(&call.func, &["client", "HTTPSConnection"])
                    || call_path_ends_with(&call.func, &["HTTPSConnection"])
                {
                    saw_https_conn = true;
                }
                if let Expr::Attribute(attr) = &*call.func {
                    if attr.attr.as_str() == "request" {
                        if let Some(first_arg) = call.args.first() {
                            if let Expr::Constant(c) = first_arg {
                                if let Constant::Str(s) = &c.value {
                                    if s.eq_ignore_ascii_case("POST") {
                                        saw_post_request = true;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        });
    }
    saw_https_conn && saw_post_request
}

/// Check whether a call target's dotted path ends with the given segments.
/// e.g. for `http.client.HTTPSConnection(...)`:
///   - Attribute("HTTPSConnection") on Attribute("client") on Name("http")
fn call_path_ends_with(func: &Expr, segments: &[&str]) -> bool {
    let mut got: Vec<String> = Vec::new();
    let mut cur = func;
    loop {
        match cur {
            Expr::Attribute(a) => {
                got.push(a.attr.to_string());
                cur = &a.value;
            }
            Expr::Name(n) => {
                got.push(n.id.to_string());
                break;
            }
            _ => return false,
        }
    }
    got.reverse();
    got.len() >= segments.len()
        && got[got.len() - segments.len()..]
            .iter()
            .zip(segments.iter())
            .all(|(g, s)| g == s)
}

/// Walk every Expr node in a statement, calling `visit` on each.
fn walk_stmt(stmt: &Stmt, visit: &mut impl FnMut(&Expr)) {
    match stmt {
        Stmt::Expr(e) => walk_expr(&e.value, visit),
        Stmt::Return(r) => {
            if let Some(v) = &r.value {
                walk_expr(v, visit);
            }
        }
        Stmt::Assign(a) => walk_expr(&a.value, visit),
        Stmt::AugAssign(a) => {
            walk_expr(&a.target, visit);
            walk_expr(&a.value, visit);
        }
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
// Helpers
// ---------------------------------------------------------------------------

fn extract_docstring(body: &[Stmt]) -> Option<String> {
    let first = body.first()?;
    if let Stmt::Expr(e) = first {
        if let Expr::Constant(c) = &*e.value {
            if let Constant::Str(s) = &c.value {
                return Some(s.clone());
            }
        }
    }
    None
}

fn strip_leading_docstring(body: &[Stmt]) -> Vec<&Stmt> {
    let mut out: Vec<&Stmt> = body.iter().collect();
    if let Some(first) = out.first() {
        if let Stmt::Expr(e) = first {
            if let Expr::Constant(c) = &*e.value {
                if matches!(c.value, Constant::Str(_)) {
                    out.remove(0);
                }
            }
        }
    }
    out
}

fn find_annotation(docstring: &str, marker: &str) -> Option<String> {
    let pattern = format!(r"{}:\s*(.+)", regex::escape(marker));
    let re = Regex::new(&pattern).ok()?;
    let cap = re.captures(docstring)?;
    Some(cap.get(1)?.as_str().trim().to_string())
}

fn has_loop_shape(body: Vec<&Stmt>) -> bool {
    let has_while = body.iter().any(|s| matches!(s, Stmt::While(_)));
    let has_return = body
        .last()
        .map(|s| matches!(s, Stmt::Return(_)))
        .unwrap_or(false);
    has_while && has_return
}

/// Return-type-aware classification of a single return expression.
fn classify_return(expr: &Expr, func: &ast::StmtFunctionDef, func_name: String) -> Mode2 {
    // 1. Honor explicit return-type annotations on the function.
    if let Some(returns) = func.returns.as_deref() {
        if let Expr::Name(n) = returns {
            match n.id.as_str() {
                "str" => return Mode2::String { func_name },
                "int" => {
                    return if expr_contains_string(expr) {
                        Mode2::Skip {
                            reason: "return type `int` but body contains string literals".into(),
                        }
                    } else if expr_uses_only_int_ops(expr) {
                        Mode2::Arithmetic { func_name }
                    } else {
                        Mode2::Skip {
                            reason: "int return but unsupported expression shape".into(),
                        }
                    };
                }
                "bool" | "float" => {
                    return Mode2::Skip {
                        reason: format!("unsupported return type `{}`", n.id),
                    };
                }
                _ => {}
            }
        }
    }

    // 2. No usable return-type annotation — fall back to body shape.
    if expr_contains_string(expr) {
        return Mode2::String { func_name };
    }
    if expr_uses_only_int_ops(expr) {
        return Mode2::Arithmetic { func_name };
    }
    Mode2::Skip {
        reason: "could not infer arithmetic vs string from body".into(),
    }
}

/// True iff the AST contains any string literal or f-string.
fn expr_contains_string(expr: &Expr) -> bool {
    let mut found = false;
    walk(expr, &mut |e| {
        if let Expr::Constant(c) = e {
            if matches!(c.value, Constant::Str(_)) {
                found = true;
            }
        }
        if matches!(e, Expr::JoinedStr(_)) {
            found = true;
        }
    });
    found
}

/// True iff all binops are +/-/*, all literals are int, and only Names + ints
/// appear. (Tower's arithmetic verifier doesn't currently support /.)
fn expr_uses_only_int_ops(expr: &Expr) -> bool {
    let mut ok = true;
    walk(expr, &mut |e| {
        match e {
            Expr::Name(_) => {}
            Expr::Constant(c) => {
                if !matches!(c.value, Constant::Int(_)) {
                    ok = false;
                }
            }
            Expr::BinOp(b) => match b.op {
                Operator::Add | Operator::Sub | Operator::Mult => {}
                _ => ok = false,
            },
            Expr::UnaryOp(u) => {
                if !matches!(u.op, ast::UnaryOp::USub) {
                    ok = false;
                }
            }
            _ => ok = false,
        }
    });
    ok
}

fn walk(expr: &Expr, visit: &mut impl FnMut(&Expr)) {
    visit(expr);
    match expr {
        Expr::BinOp(b) => {
            walk(&b.left, visit);
            walk(&b.right, visit);
        }
        Expr::UnaryOp(u) => walk(&u.operand, visit),
        Expr::JoinedStr(j) => {
            for v in &j.values {
                walk(v, visit);
            }
        }
        Expr::FormattedValue(f) => walk(&f.value, visit),
        _ => {}
    }
}
