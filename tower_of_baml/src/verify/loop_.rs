//! Phase-2 loop verifier: discharge init, preservation, and post
//! obligations via Z3 against an LLM-supplied invariant.

use anyhow::{anyhow, bail, Result};
use regex::Regex;
use serde_json::json;
use std::collections::HashMap;
use std::path::Path;
use z3::ast::{Ast, Bool, Dynamic, Int};
use z3::{Config, Context, SatResult, Solver};

use crate::baml_parse::{
    find_function, match_braces, parse_param_names, strip_line_comments, LogicParser,
};
use crate::verify::{ObligationOutcome, VerifyResult};

// ---------------------------------------------------------------------------
// BAML loop structure
// ---------------------------------------------------------------------------

struct LoopProg {
    params: Vec<String>,
    /// (name, init-expr)
    inits: Vec<(String, Int<'static>)>,
    // These refer to the shared context, but we parse+use them within one
    // function. Keeping generic over 'ctx avoids unsafe static.
}

fn extract_invariant(baml: &str) -> Option<String> {
    let re = Regex::new(r"(?m)//\s*@invariant\s*:\s*(.+?)\s*$").unwrap();
    re.captures(baml).map(|c| c.get(1).unwrap().as_str().trim().to_string())
}

pub fn prove(
    python_path: &Path,
    baml_path: &Path,
    _python_func: &str,
    baml_func: &str,
    params: &[String],
    pre_src: &str,
    spec_src: Option<&str>,
) -> Result<(bool, VerifyResult)> {
    let _ = python_path; // python side is only used for its meaning; we verify BAML against spec
    let spec_src = match spec_src {
        Some(s) => s,
        None => {
            return Ok((
                false,
                VerifyResult::err(
                    "no_spec",
                    "loop verification requires --spec (expected return expression)",
                ),
            ));
        }
    };

    let cfg = Config::new();
    let ctx = Context::new(&cfg);

    // Initial env: parameters as Int vars.
    let mut env: HashMap<String, Dynamic> = HashMap::new();
    for name in params {
        env.insert(name.clone(), Int::new_const(&ctx, name.clone()).into());
    }

    let baml_src = std::fs::read_to_string(baml_path)?;
    let invariant_src = match extract_invariant(&baml_src) {
        Some(s) => s,
        None => {
            return Ok((
                false,
                VerifyResult::err(
                    "no_invariant_comment",
                    "BAML must include a // @invariant: <expr> comment",
                ),
            ));
        }
    };

    // Strip comments for structural parsing, then find the function body.
    let stripped = strip_line_comments(&baml_src);
    let fn_m = match find_function(&stripped, baml_func) {
        Ok(v) => v,
        Err(e) => return Ok((false, VerifyResult::err("baml_parse_error", e.to_string()))),
    };
    let baml_params = parse_param_names(&fn_m.params);
    let body = &fn_m.body;

    // Locate the while-loop
    let while_re = Regex::new(r"(?s)while\s+([^{]+?)\s*\{").unwrap();
    let while_m = match while_re.captures(body) {
        Some(m) => m,
        None => return Ok((false, VerifyResult::err("baml_parse_error", "no while loop"))),
    };
    let whole = while_m.get(0).unwrap();
    let cond_src = while_m.get(1).unwrap().as_str().trim().to_string();
    let while_start = whole.start();
    let loop_body_open = whole.end() - 1; // position of '{'
    let loop_body_close = match match_braces(body.as_bytes(), loop_body_open) {
        Ok(v) => v,
        Err(e) => return Ok((false, VerifyResult::err("baml_parse_error", e.to_string()))),
    };
    let pre_while = &body[..while_start];
    let loop_body = &body[loop_body_open + 1..loop_body_close - 1];
    let post_while = &body[loop_body_close..];

    // First pass: register every `let`-bound name as an Int var in env
    let let_name_re = Regex::new(r"let\s+(\w+)(?:\s*:\s*\w+)?\s*=").unwrap();
    for c in let_name_re.captures_iter(pre_while) {
        let name = c.get(1).unwrap().as_str().to_string();
        env.entry(name.clone()).or_insert_with(|| {
            Int::new_const(&ctx, name.clone()).into()
        });
    }

    // Parse init expressions
    let let_re = Regex::new(r"let\s+(\w+)(?:\s*:\s*\w+)?\s*=\s*([^;]+);").unwrap();
    let mut inits: Vec<(String, Int)> = Vec::new();
    for c in let_re.captures_iter(pre_while) {
        let name = c.get(1).unwrap().as_str().to_string();
        let init_src = c.get(2).unwrap().as_str().trim();
        let init_expr = match LogicParser::parse(&ctx, init_src, &env)
            .and_then(|e| e.into_int())
        {
            Ok(v) => v,
            Err(e) => {
                return Ok((
                    false,
                    VerifyResult::err("baml_parse_error", format!("init `{}`: {}", name, e)),
                ))
            }
        };
        inits.push((name, init_expr));
    }

    // Parse assignments in the loop body.
    let assign_re = Regex::new(r"(\w+)\s*(\+=|-=|\*=|/=|=)\s*([^;]+);").unwrap();
    let mut assignments: Vec<(String, Int)> = Vec::new();
    for c in assign_re.captures_iter(loop_body) {
        let name = c.get(1).unwrap().as_str().to_string();
        let op = c.get(2).unwrap().as_str().to_string();
        let rhs_src = c.get(3).unwrap().as_str().trim();
        let rhs = match LogicParser::parse(&ctx, rhs_src, &env).and_then(|e| e.into_int()) {
            Ok(v) => v,
            Err(e) => {
                return Ok((
                    false,
                    VerifyResult::err("baml_parse_error", format!("rhs of `{}`: {}", name, e)),
                ))
            }
        };
        let current = env
            .get(&name)
            .and_then(|d| d.as_int())
            .ok_or_else(|| anyhow!("assignment to unknown var `{}`", name))?;
        let value = match op.as_str() {
            "=" => rhs,
            "+=" => Int::add(&ctx, &[&current, &rhs]),
            "-=" => Int::sub(&ctx, &[&current, &rhs]),
            "*=" => Int::mul(&ctx, &[&current, &rhs]),
            "/=" => current.div(&rhs),
            _ => bail!("unsupported operator {}", op),
        };
        assignments.push((name, value));
    }

    // Parse the return expression.
    let ret_re = Regex::new(r"return\s+([^;]+);").unwrap();
    let ret_m = match ret_re.captures(post_while) {
        Some(m) => m,
        None => return Ok((false, VerifyResult::err("baml_parse_error", "no return"))),
    };
    let ret_src = ret_m.get(1).unwrap().as_str().trim();
    let return_expr = match LogicParser::parse(&ctx, ret_src, &env).and_then(|e| e.into_int()) {
        Ok(v) => v,
        Err(e) => return Ok((false, VerifyResult::err("baml_parse_error", e.to_string()))),
    };

    // Parse cond (bool), invariant (bool), pre (bool), spec (int)
    let cond: Bool = match LogicParser::parse(&ctx, &cond_src, &env).and_then(|e| e.into_bool()) {
        Ok(v) => v,
        Err(e) => return Ok((false, VerifyResult::err("baml_parse_error", format!("cond: {}", e)))),
    };
    let inv: Bool = match LogicParser::parse(&ctx, &invariant_src, &env).and_then(|e| e.into_bool()) {
        Ok(v) => v,
        Err(e) => {
            let mut r = VerifyResult::err("invariant_parse_error", e.to_string());
            r.invariant = Some(invariant_src.clone());
            return Ok((false, r));
        }
    };
    let pre: Bool = match LogicParser::parse(&ctx, pre_src, &env).and_then(|e| e.into_bool()) {
        Ok(v) => v,
        Err(e) => return Ok((false, VerifyResult::err("pre_parse_error", e.to_string()))),
    };
    let spec: Int = match LogicParser::parse(&ctx, spec_src, &env).and_then(|e| e.into_int()) {
        Ok(v) => v,
        Err(e) => return Ok((false, VerifyResult::err("spec_parse_error", e.to_string()))),
    };

    let _ = baml_params; // (not used for verification, but could sanity-check)

    // Substitution helpers — (from, to) as concrete Int pairs so Z3's
    // generic `substitute<T: Ast>` can resolve T = Int.
    let init_subs: Vec<(Int, Int)> = inits
        .iter()
        .filter_map(|(n, e)| env.get(n).and_then(|d| d.as_int()).map(|d| (d, e.clone())))
        .collect();
    let body_subs: Vec<(Int, Int)> = assignments
        .iter()
        .filter_map(|(n, e)| env.get(n).and_then(|d| d.as_int()).map(|d| (d, e.clone())))
        .collect();

    let inv_on_init = substitute_bool(&inv, &init_subs);
    let inv_after_body = substitute_bool(&inv, &body_subs);

    // (1) Initialization: pre ⇒ inv[inits]
    let solver = Solver::new(&ctx);
    solver.push();
    solver.assert(&pre);
    solver.assert(&inv_on_init.not());
    let (init_ok, init_cx) = discharge(&solver, &env, params);
    solver.pop(1);

    let mut report = VerifyResult {
        verdict: String::new(),
        python_expr: None,
        baml_expr: Some(format!("{}", return_expr)),
        z3_result: None,
        counterexample: None,
        error: None,
        init: Some(ObligationOutcome {
            discharged: init_ok,
            counterexample: if init_ok { None } else { Some(init_cx.clone()) },
        }),
        preserve: None,
        post: None,
        invariant: Some(invariant_src.clone()),
    };
    if !init_ok {
        report.verdict = "init_failed".into();
        return Ok((false, report));
    }

    // (2) Preservation: inv ∧ cond ⇒ inv[body]
    solver.push();
    solver.assert(&inv);
    solver.assert(&cond);
    solver.assert(&inv_after_body.not());
    let (preserve_ok, preserve_cx) = discharge(&solver, &env, params);
    solver.pop(1);
    report.preserve = Some(ObligationOutcome {
        discharged: preserve_ok,
        counterexample: if preserve_ok { None } else { Some(preserve_cx.clone()) },
    });
    if !preserve_ok {
        report.verdict = "preservation_failed".into();
        return Ok((false, report));
    }

    // (3) Post: inv ∧ ¬cond ⇒ return == spec
    solver.push();
    solver.assert(&inv);
    solver.assert(&cond.not());
    solver.assert(&return_expr._eq(&spec).not());
    let (post_ok, post_cx) = discharge(&solver, &env, params);
    solver.pop(1);
    report.post = Some(ObligationOutcome {
        discharged: post_ok,
        counterexample: if post_ok { None } else { Some(post_cx.clone()) },
    });
    if !post_ok {
        report.verdict = "post_condition_failed".into();
        return Ok((false, report));
    }

    report.verdict = "proven_equivalent".into();
    report.z3_result = Some("unsat".into());
    Ok((true, report))
}

fn substitute_bool<'ctx>(
    inv: &Bool<'ctx>,
    subs: &[(Int<'ctx>, Int<'ctx>)],
) -> Bool<'ctx> {
    if subs.is_empty() {
        return inv.clone();
    }
    let pairs: Vec<(&Int, &Int)> = subs.iter().map(|(f, t)| (f, t)).collect();
    inv.substitute(&pairs)
}

fn discharge(
    solver: &Solver,
    env: &HashMap<String, Dynamic>,
    params: &[String],
) -> (bool, serde_json::Value) {
    match solver.check() {
        SatResult::Unsat => (true, serde_json::Value::Null),
        SatResult::Sat => {
            let m = solver.get_model().unwrap();
            let mut obj = serde_json::Map::new();
            // Report values of all declared Ints in env
            for (name, d) in env {
                if let Some(i) = d.as_int() {
                    if let Some(v) = m.eval(&i, true) {
                        obj.insert(name.clone(), json!(v.to_string()));
                    }
                }
            }
            (false, serde_json::Value::Object(obj))
        }
        SatResult::Unknown => (false, json!({"note": "solver returned unknown"})),
    }
}
