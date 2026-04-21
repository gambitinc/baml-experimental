//! Python source → Z3 expression, via `rustpython-parser`.
//!
//! Two entry points, one per sort:
//!   - `extract_int_fn`    — arithmetic function → Z3 Int
//!   - `extract_string_fn` — string-concat function → Z3 String
//!
//! Both find a top-level `def` by name, walk to its single `return` stmt,
//! translate the expression AST node-by-node.

use anyhow::{anyhow, bail, Result};
use rustpython_parser::ast::{self, Constant, Expr, Operator, Stmt, UnaryOp};
use rustpython_parser::{parse, Mode};
use std::collections::HashMap;
use z3::ast::{Ast, Dynamic, Int, String as Z3String};
use z3::Context;

// ---------------------------------------------------------------------------
// Shared: find a top-level `def <name>(...)` and return its return-expression
// ---------------------------------------------------------------------------

struct FnBits<'a> {
    params: Vec<String>,
    return_expr: &'a Expr,
}

fn locate_fn<'a>(source: &'a str, func_name: &str) -> Result<(Vec<String>, Expr)> {
    let parsed = parse(source, Mode::Module, "<embedded>")
        .map_err(|e| anyhow!("python parse error: {}", e))?;
    let body = match parsed {
        ast::Mod::Module(m) => m.body,
        _ => bail!("expected a Module"),
    };
    for stmt in body {
        if let Stmt::FunctionDef(f) = stmt {
            if f.name.as_str() == func_name {
                let mut params = Vec::new();
                for arg in f.args.args.iter() {
                    params.push(arg.def.arg.to_string());
                }
                for s in f.body.iter() {
                    if let Stmt::Return(r) = s {
                        if let Some(v) = r.value.clone() {
                            return Ok((params, (*v).clone()));
                        }
                    }
                }
                bail!("python fn `{}`: no return value", func_name);
            }
        }
    }
    bail!("python fn `{}` not found", func_name)
}

// ---------------------------------------------------------------------------
// Arithmetic Int translation
// ---------------------------------------------------------------------------

fn py_int_expr<'ctx>(
    ctx: &'ctx Context,
    node: &Expr,
    env: &HashMap<String, Dynamic<'ctx>>,
) -> Result<Int<'ctx>> {
    match node {
        Expr::Name(n) => {
            let name = n.id.as_str();
            let v = env
                .get(name)
                .ok_or_else(|| anyhow!("python-int: unknown variable `{}`", name))?;
            v.as_int()
                .ok_or_else(|| anyhow!("python-int: `{}` is not an Int", name))
        }
        Expr::Constant(c) => match &c.value {
            Constant::Int(big) => {
                let i: i64 = big
                    .try_into()
                    .map_err(|_| anyhow!("python-int: integer too large for i64"))?;
                Ok(Int::from_i64(ctx, i))
            }
            other => bail!("python-int: unsupported literal {:?}", other),
        },
        Expr::BinOp(b) => {
            let left = py_int_expr(ctx, &b.left, env)?;
            let right = py_int_expr(ctx, &b.right, env)?;
            match b.op {
                Operator::Add => Ok(Int::add(ctx, &[&left, &right])),
                Operator::Sub => Ok(Int::sub(ctx, &[&left, &right])),
                Operator::Mult => Ok(Int::mul(ctx, &[&left, &right])),
                ref other => bail!("python-int: unsupported binop {:?}", other),
            }
        }
        Expr::UnaryOp(u) => match u.op {
            UnaryOp::USub => Ok(py_int_expr(ctx, &u.operand, env)?.unary_minus()),
            ref other => bail!("python-int: unsupported unary {:?}", other),
        },
        other => bail!("python-int: unsupported node {:?}", other.python_name()),
    }
}

pub fn extract_int_fn<'ctx>(
    ctx: &'ctx Context,
    source: &str,
    func_name: &str,
    env: &HashMap<String, Dynamic<'ctx>>,
) -> Result<(Vec<String>, Int<'ctx>)> {
    let (params, ret) = locate_fn(source, func_name)?;
    let expr = py_int_expr(ctx, &ret, env)?;
    Ok((params, expr))
}

// ---------------------------------------------------------------------------
// String concat translation
// ---------------------------------------------------------------------------

fn py_str_expr<'ctx>(
    ctx: &'ctx Context,
    node: &Expr,
    env: &HashMap<String, Dynamic<'ctx>>,
) -> Result<Z3String<'ctx>> {
    match node {
        Expr::Name(n) => {
            let name = n.id.as_str();
            let v = env
                .get(name)
                .ok_or_else(|| anyhow!("python-str: unknown variable `{}`", name))?;
            v.as_string()
                .ok_or_else(|| anyhow!("python-str: `{}` is not a String", name))
        }
        Expr::Constant(c) => match &c.value {
            Constant::Str(s) => Z3String::from_str(ctx, s)
                .map_err(|e| anyhow!("python-str: bad literal: {}", e)),
            other => bail!("python-str: unsupported literal {:?}", other),
        },
        Expr::BinOp(b) => match b.op {
            Operator::Add => {
                let l = py_str_expr(ctx, &b.left, env)?;
                let r = py_str_expr(ctx, &b.right, env)?;
                Ok(Z3String::concat(ctx, &[&l, &r]))
            }
            ref other => bail!("python-str: unsupported binop {:?} (only `+` allowed)", other),
        },
        Expr::JoinedStr(js) => {
            let mut parts: Vec<Z3String<'ctx>> = Vec::new();
            for v in &js.values {
                match v {
                    Expr::Constant(c) => {
                        if let Constant::Str(s) = &c.value {
                            parts.push(
                                Z3String::from_str(ctx, s)
                                    .map_err(|e| anyhow!("python-str: bad f-string literal: {}", e))?,
                            );
                        } else {
                            bail!("python-str: non-string constant in f-string");
                        }
                    }
                    Expr::FormattedValue(fv) => {
                        parts.push(py_str_expr(ctx, &fv.value, env)?);
                    }
                    other => bail!("python-str: unsupported f-string piece {:?}", other.python_name()),
                }
            }
            let refs: Vec<&Z3String> = parts.iter().collect();
            Ok(Z3String::concat(ctx, &refs))
        }
        other => bail!("python-str: unsupported node {:?}", other.python_name()),
    }
}

pub fn extract_string_fn<'ctx>(
    ctx: &'ctx Context,
    source: &str,
    func_name: &str,
    env: &HashMap<String, Dynamic<'ctx>>,
) -> Result<(Vec<String>, Z3String<'ctx>)> {
    let (params, ret) = locate_fn(source, func_name)?;
    let expr = py_str_expr(ctx, &ret, env)?;
    Ok((params, expr))
}
