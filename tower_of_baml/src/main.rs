//! tower — transpile + verify Python to BAML in a single command.
//!
//! Rust port of tower_of_baml_py. Feature-parity: same three modes
//! (arithmetic, loop, string), same LLM backend (`claude -p`), same
//! SMT backend (Z3). Verifiers return structured `VerifyResult`s that
//! serialize to JSON.

mod baml_parse;
mod prompts;
mod python_parse;
mod verify;

use anyhow::{anyhow, bail, Context as _, Result};
use clap::{Parser, ValueEnum};
use regex::Regex;
use rustpython_parser::ast::{self, Stmt};
use rustpython_parser::{parse as py_parse, Mode};
use serde::Serialize;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

use verify::VerifyResult;

// ---------------------------------------------------------------------------
// CLI
// ---------------------------------------------------------------------------

#[derive(Parser, Debug)]
#[command(name = "tower", about = "Transpile Python to BAML and verify with Z3")]
struct Cli {
    /// Python source file to transpile.
    python_file: PathBuf,

    /// Verification mode.
    #[arg(long)]
    mode: Mode2,

    /// Output BAML path (default: <source>.baml next to source).
    #[arg(long, short = 'o')]
    output: Option<PathBuf>,

    /// Max LLM candidates before giving up.
    #[arg(long, short = 'k', default_value_t = 5)]
    candidates: u32,

    /// Claude model alias (sonnet, opus, haiku, or full ID).
    #[arg(long, default_value = "sonnet")]
    model: String,

    /// BAML function name (default: PascalCase of Python function).
    #[arg(long = "baml-func")]
    baml_func: Option<String>,

    /// Loop-mode precondition (Z3 expression).
    #[arg(long, default_value = "true")]
    pre: String,

    /// Loop-mode expected-return expression (required for loop mode).
    #[arg(long)]
    spec: Option<String>,

    /// Print per-candidate verdicts.
    #[arg(long, short = 'v')]
    verbose: bool,

    /// Write full JSON log of every attempt.
    #[arg(long)]
    log: Option<PathBuf>,

    /// Skip LLM generation and verify a pre-existing BAML candidate. Useful
    /// for rigor testing a verifier against hand-crafted BAML, or for
    /// re-verifying a previously-accepted translation without spending
    /// another candidate.
    #[arg(long)]
    candidate: Option<PathBuf>,
}

#[derive(Clone, Debug, ValueEnum)]
enum Mode2 {
    Arithmetic,
    Loop,
    String,
    Http,
    HttpStatic,
}

// ---------------------------------------------------------------------------
// Helpers: Python signature inspection + PascalCase
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct PySignature {
    name: String,
    params: Vec<String>,
}

fn inspect_python(path: &Path) -> Result<PySignature> {
    let source = std::fs::read_to_string(path)
        .with_context(|| format!("reading {}", path.display()))?;
    let parsed = py_parse(&source, Mode::Module, path.to_string_lossy().as_ref())
        .map_err(|e| anyhow!("python parse error: {}", e))?;
    let body = match parsed {
        ast::Mod::Module(m) => m.body,
        _ => bail!("expected a Python module"),
    };
    for stmt in body {
        if let Stmt::FunctionDef(f) = stmt {
            let params: Vec<String> = f.args.args.iter().map(|a| a.def.arg.to_string()).collect();
            return Ok(PySignature {
                name: f.name.to_string(),
                params,
            });
        }
    }
    bail!("no top-level function found in {}", path.display())
}

fn pascal_case(snake: &str) -> String {
    snake
        .split(|c: char| c == '_' || c.is_whitespace())
        .filter(|s| !s.is_empty())
        .map(|w| {
            let mut c = w.chars();
            match c.next() {
                Some(first) => first.to_uppercase().collect::<String>() + c.as_str(),
                None => String::new(),
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// External tools: claude -p and baml-cli run --list
// ---------------------------------------------------------------------------

fn claude_cli() -> String {
    std::env::var("CLAUDE_CLI").unwrap_or_else(|_| "claude".into())
}
fn baml_cli() -> String {
    std::env::var("BAML_CLI").unwrap_or_else(|_| "baml-cli".into())
}

fn call_claude(prompt: &str, model: &str) -> Result<String> {
    let mut child = Command::new(claude_cli())
        .args([
            "-p",
            "--tools",
            "",
            "--model",
            model,
            "--output-format",
            "text",
            "--no-session-persistence",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("failed to spawn claude")?;
    child
        .stdin
        .as_mut()
        .ok_or_else(|| anyhow!("no stdin on claude"))?
        .write_all(prompt.as_bytes())?;
    let out = child.wait_with_output()?;
    if !out.status.success() {
        bail!(
            "claude failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn extract_baml_block(response: &str) -> Option<String> {
    let re1 = Regex::new(r"(?s)```baml\s*\n(.*?)```").unwrap();
    if let Some(c) = re1.captures(response) {
        return Some(c.get(1).unwrap().as_str().trim().to_string());
    }
    let re2 = Regex::new(r"(?s)```\s*\n(.*?)```").unwrap();
    re2.captures(response)
        .map(|c| c.get(1).unwrap().as_str().trim().to_string())
}

fn compile_check(code: &str, workdir: &Path) -> Result<(bool, String)> {
    if workdir.exists() {
        std::fs::remove_dir_all(workdir).ok();
    }
    std::fs::create_dir_all(workdir)?;
    std::fs::write(workdir.join("candidate.baml"), code)?;
    let out = Command::new(baml_cli())
        .args(["run", "--from", workdir.to_str().unwrap(), "--list"])
        .output()
        .context("failed to spawn baml-cli")?;
    let ok = out.status.success();
    let msg = if !out.stderr.is_empty() {
        String::from_utf8_lossy(&out.stderr).into_owned()
    } else {
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    Ok((ok, msg))
}

// ---------------------------------------------------------------------------
// Per-attempt record
// ---------------------------------------------------------------------------

#[derive(Serialize)]
struct AttemptRecord {
    attempt: u32,
    gen_time_s: f64,
    verdict: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    compiles: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    compile_output: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    verify_report: Option<VerifyResult>,
}

#[derive(Serialize)]
struct RunLog {
    success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    winning_attempt: Option<u32>,
    py_func: String,
    baml_func: String,
    attempts: Vec<AttemptRecord>,
}

// ---------------------------------------------------------------------------
// Main loop
// ---------------------------------------------------------------------------

fn run_verifier(
    mode: &Mode2,
    python_path: &Path,
    baml_path: &Path,
    py_func: &str,
    baml_func: &str,
    params: &[String],
    pre: &str,
    spec: Option<&str>,
) -> Result<(bool, VerifyResult)> {
    match mode {
        Mode2::Arithmetic => {
            verify::arithmetic::prove(python_path, baml_path, py_func, baml_func, params)
        }
        Mode2::String => {
            verify::string_concat::prove(python_path, baml_path, py_func, baml_func, params)
        }
        Mode2::Loop => verify::loop_::prove(
            python_path,
            baml_path,
            py_func,
            baml_func,
            params,
            pre,
            spec,
        ),
        Mode2::Http => {
            verify::http::prove(python_path, baml_path, py_func, baml_func, params)
        }
        Mode2::HttpStatic => {
            verify::http_static::prove(python_path, baml_path, py_func, baml_func, params)
        }
    }
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    if !cli.python_file.exists() {
        eprintln!("error: {} does not exist", cli.python_file.display());
        std::process::exit(2);
    }
    if matches!(cli.mode, Mode2::Loop) && cli.spec.is_none() {
        eprintln!("error: --mode loop requires --spec");
        std::process::exit(2);
    }

    let sig = inspect_python(&cli.python_file)?;
    let baml_func = cli.baml_func.clone().unwrap_or_else(|| pascal_case(&sig.name));

    let task = match cli.mode {
        Mode2::Arithmetic => prompts::ARITHMETIC_TASK,
        Mode2::Loop => prompts::LOOP_TASK,
        Mode2::String => prompts::STRING_TASK,
        Mode2::Http => prompts::HTTP_TASK,
        Mode2::HttpStatic => prompts::HTTP_STATIC_TASK,
    };
    let source = std::fs::read_to_string(&cli.python_file)?;
    let prompt = prompts::build(task, &sig.name, &sig.params, &baml_func, &source);

    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
    let workdir = exe_dir.join(".tower_tmp");

    let mut log = RunLog {
        success: false,
        winning_attempt: None,
        py_func: sig.name.clone(),
        baml_func: baml_func.clone(),
        attempts: Vec::new(),
    };
    let mut accepted_code: Option<String> = None;

    // --candidate bypass: verify a user-supplied BAML file, no LLM.
    if let Some(cand_path) = cli.candidate.as_ref() {
        if cli.verbose {
            eprintln!("[candidate] bypassing LLM; verifying {}", cand_path.display());
        }
        let code = std::fs::read_to_string(cand_path)
            .with_context(|| format!("reading candidate {}", cand_path.display()))?;
        let (compiles, msg) = compile_check(&code, &workdir)?;
        if !compiles {
            log.attempts.push(AttemptRecord {
                attempt: 1,
                gen_time_s: 0.0,
                verdict: "compile_failed".into(),
                compiles: Some(false),
                compile_output: Some(msg.chars().take(500).collect()),
                verify_report: None,
            });
            if cli.verbose {
                eprintln!("✗ candidate does not compile: {}", msg.lines().next().unwrap_or(""));
            }
        } else {
            let baml_path = workdir.join("candidate.baml");
            let (proven, report) = run_verifier(
                &cli.mode,
                &cli.python_file,
                &baml_path,
                &sig.name,
                &baml_func,
                &sig.params,
                &cli.pre,
                cli.spec.as_deref(),
            )?;
            let verdict = report.verdict.clone();
            log.attempts.push(AttemptRecord {
                attempt: 1,
                gen_time_s: 0.0,
                verdict: verdict.clone(),
                compiles: Some(true),
                compile_output: None,
                verify_report: Some(report),
            });
            if proven {
                log.success = true;
                log.winning_attempt = Some(1);
                accepted_code = Some(code);
                if cli.verbose {
                    eprintln!("✓ candidate verified: {}", verdict);
                }
            } else if cli.verbose {
                eprintln!("✗ candidate rejected: {}", verdict);
            }
        }
    } else {
    // Normal path: iterate LLM candidates until one verifies or we run out.
    for i in 1..=cli.candidates {
        if cli.verbose {
            eprintln!(
                "[attempt {}/{}] generating via claude ({})...",
                i, cli.candidates, cli.model
            );
        }
        let t0 = Instant::now();
        let response = match call_claude(&prompt, &cli.model) {
            Ok(r) => r,
            Err(e) => {
                log.attempts.push(AttemptRecord {
                    attempt: i,
                    gen_time_s: t0.elapsed().as_secs_f64(),
                    verdict: "llm_error".into(),
                    compiles: None,
                    compile_output: Some(e.to_string()),
                    verify_report: None,
                });
                if cli.verbose {
                    eprintln!("  -> LLM error: {}", e);
                }
                continue;
            }
        };
        let gen_time_s = t0.elapsed().as_secs_f64();

        let code = match extract_baml_block(&response) {
            Some(c) => c,
            None => {
                log.attempts.push(AttemptRecord {
                    attempt: i,
                    gen_time_s,
                    verdict: "no_baml_block".into(),
                    compiles: None,
                    compile_output: None,
                    verify_report: None,
                });
                if cli.verbose {
                    eprintln!("  -> no baml block in response");
                }
                continue;
            }
        };

        let (compiles, msg) = match compile_check(&code, &workdir) {
            Ok(v) => v,
            Err(e) => {
                log.attempts.push(AttemptRecord {
                    attempt: i,
                    gen_time_s,
                    verdict: "compile_tool_error".into(),
                    compiles: None,
                    compile_output: Some(e.to_string()),
                    verify_report: None,
                });
                continue;
            }
        };
        if !compiles {
            log.attempts.push(AttemptRecord {
                attempt: i,
                gen_time_s,
                verdict: "compile_failed".into(),
                compiles: Some(false),
                compile_output: Some(msg.chars().take(500).collect()),
                verify_report: None,
            });
            if cli.verbose {
                let first = msg.lines().next().unwrap_or("").to_string();
                eprintln!("  -> compile failed: {}", first);
            }
            continue;
        }

        let baml_path = workdir.join("candidate.baml");
        let (proven, report) = run_verifier(
            &cli.mode,
            &cli.python_file,
            &baml_path,
            &sig.name,
            &baml_func,
            &sig.params,
            &cli.pre,
            cli.spec.as_deref(),
        )?;
        let verdict = report.verdict.clone();
        log.attempts.push(AttemptRecord {
            attempt: i,
            gen_time_s,
            verdict: verdict.clone(),
            compiles: Some(true),
            compile_output: None,
            verify_report: Some(report),
        });

        if proven {
            if cli.verbose {
                eprintln!("  -> PROVEN EQUIVALENT (Z3 unsat) after {} candidate(s)", i);
            }
            log.success = true;
            log.winning_attempt = Some(i);
            accepted_code = Some(code);
            break;
        } else if cli.verbose {
            eprintln!("  -> rejected: {}", verdict);
        }
    }
    }  // end else branch (normal LLM path)

    if let Some(log_path) = &cli.log {
        if let Some(parent) = log_path.parent() {
            std::fs::create_dir_all(parent).ok();
        }
        std::fs::write(log_path, serde_json::to_string_pretty(&log)?)?;
        if cli.verbose {
            eprintln!("log: {}", log_path.display());
        }
    }

    if let Some(code) = accepted_code {
        let out = cli
            .output
            .clone()
            .unwrap_or_else(|| cli.python_file.with_extension("baml"));
        if let Some(parent) = out.parent() {
            std::fs::create_dir_all(parent).ok();
        }
        std::fs::write(&out, &code)?;
        println!("✓ verified BAML written to {}", out.display());
        println!(
            "  ({} → {}, attempt {}/{})",
            sig.name,
            baml_func,
            log.winning_attempt.unwrap(),
            cli.candidates
        );
        Ok(())
    } else {
        eprintln!(
            "✗ no candidate passed verification ({} attempts)",
            log.attempts.len()
        );
        let verdicts: Vec<&str> = log.attempts.iter().map(|a| a.verdict.as_str()).collect();
        eprintln!("  verdicts: {:?}", verdicts);
        std::process::exit(1);
    }
}
