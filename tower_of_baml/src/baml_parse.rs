//! BAML expression parsers.
//!
//! - `LogicParser`  — arithmetic + comparison + logical (&&, ||, !). Returns
//!    either a Bool (when the expression is a comparison/logical) or an Int
//!    (when it's pure arithmetic). Used for both phase-1 arithmetic and
//!    phase-2 loop invariants.
//! - `StringParser` — string literals + idents + `+` concatenation.

use anyhow::{anyhow, bail, Result};
use regex::Regex;
use std::collections::HashMap;
use z3::ast::{Ast, Bool, Dynamic, Int, String as Z3String};
use z3::Context;

// ---------------------------------------------------------------------------
// Shared: extract a BAML `function Name(...) -> Type { <body> }` block.
// Also helpers for stripping line comments and matching braces.
// ---------------------------------------------------------------------------

/// Strip `// ...` line comments while respecting `"..."` string literals.
/// A naive regex can't do this because `"https://"` contains `//` but is
/// not a comment.
pub fn strip_line_comments(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    let mut in_str = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            if b == b'\\' && i + 1 < bytes.len() {
                out.push(b as char);
                out.push(bytes[i + 1] as char);
                i += 2;
                continue;
            }
            if b == b'"' {
                in_str = false;
            }
            out.push(b as char);
            i += 1;
            continue;
        }
        // not inside a string
        if b == b'"' {
            in_str = true;
            out.push(b as char);
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            // skip to end of line
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        out.push(b as char);
        i += 1;
    }
    out
}

/// Find the matching `}` for the `{` at position `start`. Returns index
/// just AFTER the closing brace.
pub fn match_braces(src: &[u8], start: usize) -> Result<usize> {
    if src.get(start) != Some(&b'{') {
        bail!("match_braces: position {} is not '{{'", start);
    }
    let mut depth = 1i32;
    let mut pos = start + 1;
    while pos < src.len() && depth > 0 {
        match src[pos] {
            b'{' => depth += 1,
            b'}' => depth -= 1,
            _ => {}
        }
        pos += 1;
    }
    if depth != 0 {
        bail!("unbalanced braces");
    }
    Ok(pos)
}

/// Return (params_text, body_text) for the named function, with line
/// comments stripped. Params come back as `"x: int, y: int"`.
pub struct FnMatch {
    pub params: String,
    pub body: String,
}

pub fn find_function<'a>(src: &'a str, func_name: &str) -> Result<FnMatch> {
    let stripped = strip_line_comments(src);
    let re = Regex::new(&format!(
        r"function\s+{}\s*\((?P<params>[^)]*)\)\s*->\s*\w+\s*\{{",
        regex::escape(func_name),
    ))?;
    let m = re
        .captures(&stripped)
        .ok_or_else(|| anyhow!("function `{}` not found in BAML source", func_name))?;
    let params = m.name("params").unwrap().as_str().trim().to_string();
    let after_open = m.get(0).unwrap().end(); // just after '{'
    let body_open = after_open - 1; // the '{'
    let body_close = match_braces(stripped.as_bytes(), body_open)?;
    let body = stripped[body_open + 1..body_close - 1].to_string();
    Ok(FnMatch { params, body })
}

/// Parse `"x: int, y: int"` → `["x", "y"]`.
pub fn parse_param_names(params_src: &str) -> Vec<String> {
    if params_src.trim().is_empty() {
        return vec![];
    }
    params_src
        .split(',')
        .map(|raw| raw.split(':').next().unwrap().trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

// ---------------------------------------------------------------------------
// Token structures shared by all three parsers.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub enum Tok {
    Int(String),
    Str(String),
    Ident(String),
    Op(String),
    Bool(bool),
}

// ---------------------------------------------------------------------------
// LogicParser — IntParser + comparison + logical (for loop invariants)
// Grammar:
//   or     = and ('||' and)*
//   and    = not ('&&' not)*
//   not    = '!' not | cmp
//   cmp    = addL (CMP_OP addL)?
//   addL   = mulL (('+'|'-') mulL)*
//   mulL   = factL (('*'|'/') factL)*
//   factL  = '-' factL | primary
//   primary= INT | TRUE | FALSE | IDENT | '(' or ')'
// Returns a Z3 expression that may be Bool (comparison/logical) OR Int
// (pure arithmetic subexpression).
// ---------------------------------------------------------------------------

fn tokenize_logic_expr(src: &str) -> Result<Vec<Tok>> {
    let re = Regex::new(
        r"\s*(?:(\d+)|([A-Za-z_]\w*)|(==|!=|<=|>=|&&|\|\||[+\-*/()<>!]))",
    )?;
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos < src.len() {
        let rest = &src[pos..];
        if let Some(ch) = rest.chars().next() {
            if ch.is_whitespace() {
                pos += ch.len_utf8();
                continue;
            }
        }
        let caps = re.captures(rest).ok_or_else(|| anyhow!("logic-expr: unexpected at {}", pos))?;
        let m = caps.get(0).unwrap();
        if m.start() != 0 {
            bail!("logic-expr: unexpected at {}", pos);
        }
        if let Some(g) = caps.get(1) {
            out.push(Tok::Int(g.as_str().to_string()));
        } else if let Some(g) = caps.get(2) {
            let kw = g.as_str();
            match kw {
                "true" => out.push(Tok::Bool(true)),
                "false" => out.push(Tok::Bool(false)),
                "and" => out.push(Tok::Op("&&".into())),
                "or" => out.push(Tok::Op("||".into())),
                "not" => out.push(Tok::Op("!".into())),
                _ => out.push(Tok::Ident(kw.to_string())),
            }
        } else if let Some(g) = caps.get(3) {
            out.push(Tok::Op(g.as_str().to_string()));
        }
        pos += m.end();
    }
    Ok(out)
}

pub struct LogicParser<'ctx, 'env> {
    ctx: &'ctx Context,
    toks: Vec<Tok>,
    pos: usize,
    env: &'env HashMap<String, Dynamic<'ctx>>,
}

/// Either a Bool or an Int intermediate result during logic-expression parsing.
pub enum Expr<'ctx> {
    Bool(Bool<'ctx>),
    Int(Int<'ctx>),
}

impl<'ctx> Expr<'ctx> {
    pub fn into_bool(self) -> Result<Bool<'ctx>> {
        match self {
            Expr::Bool(b) => Ok(b),
            Expr::Int(_) => Err(anyhow!("expected Bool, got Int")),
        }
    }
    pub fn into_int(self) -> Result<Int<'ctx>> {
        match self {
            Expr::Int(i) => Ok(i),
            Expr::Bool(_) => Err(anyhow!("expected Int, got Bool")),
        }
    }
}

impl<'ctx, 'env> LogicParser<'ctx, 'env> {
    pub fn parse(
        ctx: &'ctx Context,
        src: &str,
        env: &'env HashMap<String, Dynamic<'ctx>>,
    ) -> Result<Expr<'ctx>> {
        let toks = tokenize_logic_expr(src)?;
        let mut p = LogicParser { ctx, toks, pos: 0, env };
        let out = p.or_expr()?;
        if p.pos != p.toks.len() {
            bail!("logic-expr: trailing tokens at {}", p.pos);
        }
        Ok(out)
    }

    fn peek(&self) -> Option<&Tok> { self.toks.get(self.pos) }
    fn eat(&mut self) -> Tok { let t = self.toks[self.pos].clone(); self.pos += 1; t }

    fn or_expr(&mut self) -> Result<Expr<'ctx>> {
        let first = self.and_expr()?;
        if !matches!(self.peek(), Some(Tok::Op(s)) if s == "||") {
            return Ok(first);
        }
        let mut node = first.into_bool()?;
        while matches!(self.peek(), Some(Tok::Op(s)) if s == "||") {
            self.eat();
            let rhs = self.and_expr()?.into_bool()?;
            node = Bool::or(self.ctx, &[&node, &rhs]);
        }
        Ok(Expr::Bool(node))
    }

    fn and_expr(&mut self) -> Result<Expr<'ctx>> {
        let first = self.not_expr()?;
        if !matches!(self.peek(), Some(Tok::Op(s)) if s == "&&") {
            return Ok(first);
        }
        let mut node = first.into_bool()?;
        while matches!(self.peek(), Some(Tok::Op(s)) if s == "&&") {
            self.eat();
            let rhs = self.not_expr()?.into_bool()?;
            node = Bool::and(self.ctx, &[&node, &rhs]);
        }
        Ok(Expr::Bool(node))
    }

    fn not_expr(&mut self) -> Result<Expr<'ctx>> {
        if matches!(self.peek(), Some(Tok::Op(s)) if s == "!") {
            self.eat();
            let inner = self.not_expr()?.into_bool()?;
            return Ok(Expr::Bool(inner.not()));
        }
        self.cmp_expr()
    }

    fn cmp_expr(&mut self) -> Result<Expr<'ctx>> {
        let lhs = self.add_expr()?;
        let op = match self.peek() {
            Some(Tok::Op(s)) if matches!(s.as_str(), "==" | "!=" | "<" | "<=" | ">" | ">=") => s.clone(),
            _ => return Ok(Expr::Int(lhs)),
        };
        self.eat();
        let rhs = self.add_expr()?;
        let b = match op.as_str() {
            "==" => lhs._eq(&rhs),
            "!=" => lhs._eq(&rhs).not(),
            "<"  => lhs.lt(&rhs),
            "<=" => lhs.le(&rhs),
            ">"  => lhs.gt(&rhs),
            ">=" => lhs.ge(&rhs),
            _ => unreachable!(),
        };
        Ok(Expr::Bool(b))
    }

    fn add_expr(&mut self) -> Result<Int<'ctx>> {
        let mut node = self.mul_expr()?;
        loop {
            let op = match self.peek() {
                Some(Tok::Op(s)) if s == "+" || s == "-" => s.clone(),
                _ => break,
            };
            self.eat();
            let rhs = self.mul_expr()?;
            node = if op == "+" { Int::add(self.ctx, &[&node, &rhs]) }
                   else { Int::sub(self.ctx, &[&node, &rhs]) };
        }
        Ok(node)
    }

    fn mul_expr(&mut self) -> Result<Int<'ctx>> {
        let mut node = self.factor()?;
        loop {
            let op = match self.peek() {
                Some(Tok::Op(s)) if s == "*" || s == "/" => s.clone(),
                _ => break,
            };
            self.eat();
            let rhs = self.factor()?;
            node = if op == "*" { Int::mul(self.ctx, &[&node, &rhs]) }
                   else { node.div(&rhs) };
        }
        Ok(node)
    }

    fn factor(&mut self) -> Result<Int<'ctx>> {
        if matches!(self.peek(), Some(Tok::Op(s)) if s == "-") {
            self.eat();
            let inner = self.factor()?;
            return Ok(inner.unary_minus());
        }
        self.primary_int()
    }

    fn primary_int(&mut self) -> Result<Int<'ctx>> {
        let tok = self.peek().cloned().ok_or_else(|| anyhow!("logic-expr: unexpected end"))?;
        match tok {
            Tok::Int(s) => {
                self.eat();
                Ok(Int::from_i64(self.ctx, s.parse::<i64>()?))
            }
            Tok::Ident(name) => {
                self.eat();
                let v = self.env.get(&name)
                    .ok_or_else(|| anyhow!("logic-expr: unknown identifier `{}`", name))?;
                v.as_int().ok_or_else(|| anyhow!("logic-expr: `{}` is not an Int", name))
            }
            Tok::Op(ref op) if op == "(" => {
                self.eat();
                let inner = self.or_expr()?;
                match self.peek() {
                    Some(Tok::Op(s)) if s == ")" => { self.eat(); inner.into_int() }
                    _ => bail!("logic-expr: expected ')'"),
                }
            }
            other => bail!("logic-expr: unexpected token {:?}", other),
        }
    }
}

// ---------------------------------------------------------------------------
// StringParser — string concat only
// Grammar:
//   expr    = primary ('+' primary)*
//   primary = STR | IDENT | '(' expr ')'
// ---------------------------------------------------------------------------

fn unescape(lit: &str) -> String {
    // Strip surrounding quotes, apply escape sequences.
    let inner = &lit[1..lit.len() - 1];
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some('\\') => out.push('\\'),
                Some('"') => out.push('"'),
                Some('\'') => out.push('\''),
                Some(other) => out.push(other),
                None => {}
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn tokenize_string_expr(src: &str) -> Result<Vec<Tok>> {
    // Hand-rolled scanner; avoids regex edge cases around escaped quotes.
    let mut out = Vec::new();
    let bytes = src.as_bytes();
    let mut pos = 0usize;
    while pos < bytes.len() {
        let b = bytes[pos];
        if (b as char).is_whitespace() {
            pos += 1;
            continue;
        }
        if b == b'"' {
            // consume a double-quoted string literal with \-escapes
            let start = pos;
            pos += 1;
            let mut raw = String::new();
            loop {
                if pos >= bytes.len() {
                    bail!("str-expr: unterminated string starting at {}", start);
                }
                let c = bytes[pos] as char;
                if c == '\\' {
                    pos += 1;
                    if pos >= bytes.len() {
                        bail!("str-expr: dangling backslash at {}", pos);
                    }
                    match bytes[pos] as char {
                        'n' => raw.push('\n'),
                        't' => raw.push('\t'),
                        'r' => raw.push('\r'),
                        '\\' => raw.push('\\'),
                        '"' => raw.push('"'),
                        '\'' => raw.push('\''),
                        other => raw.push(other),
                    }
                    pos += 1;
                } else if c == '"' {
                    pos += 1;
                    break;
                } else {
                    raw.push(c);
                    pos += 1;
                }
            }
            out.push(Tok::Str(raw));
            continue;
        }
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = pos;
            while pos < bytes.len() {
                let c = bytes[pos];
                if c.is_ascii_alphanumeric() || c == b'_' {
                    pos += 1;
                } else {
                    break;
                }
            }
            out.push(Tok::Ident(src[start..pos].to_string()));
            continue;
        }
        if b == b'+' || b == b'(' || b == b')' {
            out.push(Tok::Op((b as char).to_string()));
            pos += 1;
            continue;
        }
        bail!(
            "str-expr: unexpected char `{}` at {}",
            b as char,
            pos
        );
    }
    Ok(out)
}

pub struct StringParser<'ctx, 'env> {
    ctx: &'ctx Context,
    toks: Vec<Tok>,
    pos: usize,
    env: &'env HashMap<String, Dynamic<'ctx>>,
}

impl<'ctx, 'env> StringParser<'ctx, 'env> {
    pub fn parse(
        ctx: &'ctx Context,
        src: &str,
        env: &'env HashMap<String, Dynamic<'ctx>>,
    ) -> Result<Z3String<'ctx>> {
        let toks = tokenize_string_expr(src)?;
        let mut p = StringParser { ctx, toks, pos: 0, env };
        let out = p.expr()?;
        if p.pos != p.toks.len() {
            bail!("str-expr: trailing tokens at {}", p.pos);
        }
        Ok(out)
    }

    fn peek(&self) -> Option<&Tok> { self.toks.get(self.pos) }
    fn eat(&mut self) -> Tok { let t = self.toks[self.pos].clone(); self.pos += 1; t }

    fn expr(&mut self) -> Result<Z3String<'ctx>> {
        let mut parts = vec![self.primary()?];
        while matches!(self.peek(), Some(Tok::Op(s)) if s == "+") {
            self.eat();
            parts.push(self.primary()?);
        }
        let refs: Vec<&Z3String> = parts.iter().collect();
        Ok(Z3String::concat(self.ctx, &refs))
    }

    fn primary(&mut self) -> Result<Z3String<'ctx>> {
        let tok = self.peek().cloned().ok_or_else(|| anyhow!("str-expr: unexpected end"))?;
        match tok {
            Tok::Str(s) => {
                self.eat();
                Ok(Z3String::from_str(self.ctx, &s)
                    .map_err(|e| anyhow!("str-expr: bad literal: {}", e))?)
            }
            Tok::Ident(name) => {
                self.eat();
                let v = self.env.get(&name)
                    .ok_or_else(|| anyhow!("str-expr: unknown identifier `{}`", name))?;
                v.as_string().ok_or_else(|| anyhow!("str-expr: `{}` is not a String", name))
            }
            Tok::Op(ref op) if op == "(" => {
                self.eat();
                let inner = self.expr()?;
                match self.peek() {
                    Some(Tok::Op(s)) if s == ")" => { self.eat(); Ok(inner) }
                    _ => bail!("str-expr: expected ')'"),
                }
            }
            other => bail!("str-expr: unexpected token {:?}", other),
        }
    }
}
