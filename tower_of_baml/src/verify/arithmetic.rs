//! Phase-1 style: prove ∀ params ∈ ℤⁿ. python(params) == baml(params).
//!
//! Parse both sides to Z3 Int expressions, assert their difference, ask Z3
//! if a satisfying model exists. `unsat` ⇒ proven equivalent.

use anyhow::{bail, Result};
use serde_json::json;
use std::collections::HashMap;
use std::path::Path;
use z3::ast::{Ast, Dynamic, Int};
use z3::{Config, Context, SatResult, Solver};

use crate::baml_parse::{find_function, LogicParser};
use crate::python_parse::extract_int_fn;
use crate::verify::VerifyResult;

pub fn prove(
    python_path: &Path,
    baml_path: &Path,
    python_func: &str,
    baml_func: &str,
    params: &[String],
) -> Result<(bool, VerifyResult)> {
    let cfg = Config::new();
    let ctx = Context::new(&cfg);

    let mut env: HashMap<String, Dynamic> = HashMap::new();
    for name in params {
        env.insert(name.clone(), Int::new_const(&ctx, name.clone()).into());
    }

    let python_src = std::fs::read_to_string(python_path)?;
    let baml_src = std::fs::read_to_string(baml_path)?;

    let (py_params, py_expr) = match extract_int_fn(&ctx, &python_src, python_func, &env) {
        Ok(v) => v,
        Err(e) => return Ok((false, VerifyResult::err("parse_error_python", e.to_string()))),
    };

    let baml_fn = match find_function(&baml_src, baml_func) {
        Ok(v) => v,
        Err(e) => return Ok((false, VerifyResult::err("parse_error_baml", e.to_string()))),
    };
    let baml_params = crate::baml_parse::parse_param_names(&baml_fn.params);
    let body_trimmed = trim_return(&baml_fn.body)?;
    let baml_expr_generic = match LogicParser::parse(&ctx, body_trimmed, &env) {
        Ok(v) => v,
        Err(e) => return Ok((false, VerifyResult::err("parse_error_baml", e.to_string()))),
    };
    let baml_expr = match baml_expr_generic.into_int() {
        Ok(v) => v,
        Err(e) => return Ok((false, VerifyResult::err("parse_error_baml", e.to_string()))),
    };

    let expected: Vec<String> = params.to_vec();
    if py_params != expected || baml_params != expected {
        let mut r = VerifyResult::err(
            "param_mismatch",
            format!("python={:?} baml={:?} expected={:?}", py_params, baml_params, expected),
        );
        r.python_expr = Some(format!("{:?}", py_params));
        r.baml_expr = Some(format!("{:?}", baml_params));
        return Ok((false, r));
    }

    let solver = Solver::new(&ctx);
    solver.assert(&py_expr._eq(&baml_expr).not());
    let result = solver.check();

    let mut report = VerifyResult {
        verdict: String::new(),
        python_expr: Some(format!("{}", py_expr)),
        baml_expr: Some(format!("{}", baml_expr)),
        z3_result: Some(format!("{:?}", result).to_lowercase()),
        counterexample: None,
        error: None,
        init: None,
        preserve: None,
        post: None,
        invariant: None,
    };

    match result {
        SatResult::Unsat => {
            report.verdict = "proven_equivalent".into();
            Ok((true, report))
        }
        SatResult::Sat => {
            let m = solver.get_model().ok_or_else(|| anyhow::anyhow!("sat but no model"))?;
            let mut cx = serde_json::Map::new();
            for name in params {
                if let Some(v) = env.get(name).and_then(|d| d.as_int()) {
                    if let Some(mv) = m.eval(&v, true) {
                        cx.insert(name.clone(), json!(mv.to_string()));
                    }
                }
            }
            report.counterexample = Some(serde_json::Value::Object(cx));
            report.verdict = "counterexample".into();
            Ok((false, report))
        }
        SatResult::Unknown => {
            report.verdict = "unknown".into();
            Ok((false, report))
        }
    }
}

fn trim_return(body: &str) -> Result<&str> {
    let t = body.trim().trim_end_matches(';').trim();
    let t = t.strip_prefix("return").unwrap_or(t).trim();
    if t.is_empty() {
        bail!("empty body");
    }
    Ok(t)
}
