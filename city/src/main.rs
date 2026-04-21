//! city — transpile a Python codebase to BAML using `tower`.
//!
//! Walks the source directory, classifies each `.py` file via Python AST
//! (arithmetic / loop / string / skip), invokes `tower` on candidates,
//! mirrors the directory tree into the destination, and writes a JSON
//! report describing what happened to every file.

mod classify;
mod runner;

use anyhow::{anyhow, bail, Context, Result};
use clap::Parser;
use serde::Serialize;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

use classify::Mode2;
use runner::{invoke_tower, resolve_tower_bin};

#[derive(Parser, Debug)]
#[command(name = "city", about = "Transpile a Python codebase to BAML using tower")]
struct Cli {
    /// Source directory (Python codebase).
    src: PathBuf,
    /// Destination directory for the BAML version.
    dst: PathBuf,

    /// Path to the `tower` binary. Falls back to $TOWER_BIN, then to a
    /// sibling release build, then to `tower` on PATH.
    #[arg(long)]
    tower_bin: Option<PathBuf>,

    /// Max LLM candidates per file (passed to tower).
    #[arg(long, short = 'k', default_value_t = 5)]
    candidates: u32,

    /// Claude model alias (passed to tower).
    #[arg(long, default_value = "sonnet")]
    model: String,

    /// Print per-file verdicts as we go.
    #[arg(long, short = 'v')]
    verbose: bool,

    /// Just classify; don't actually run tower (useful to preview the plan).
    #[arg(long)]
    dry_run: bool,
}

#[derive(Debug, Serialize)]
struct FileReport {
    path: String,
    classification: String,
    /// For "skip", the reason. For successful runs, the BAML output path.
    /// For failures, the tower stderr.
    detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    func_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pre: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    spec: Option<String>,
}

#[derive(Debug, Serialize)]
struct RunReport {
    src: String,
    dst: String,
    tower_bin: String,
    files: Vec<FileReport>,
    summary: Summary,
}

#[derive(Debug, Default, Serialize)]
struct Summary {
    total_py_files: usize,
    arithmetic_ok: usize,
    arithmetic_fail: usize,
    string_ok: usize,
    string_fail: usize,
    loop_ok: usize,
    loop_fail: usize,
    http_ok: usize,
    http_fail: usize,
    http_static_ok: usize,
    http_static_fail: usize,
    skipped: usize,
    copied_as_is: usize,
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    if !cli.src.is_dir() {
        bail!("source `{}` is not a directory", cli.src.display());
    }
    let src = cli.src.canonicalize()?;
    let dst = if cli.dst.exists() {
        cli.dst.canonicalize()?
    } else {
        std::fs::create_dir_all(&cli.dst)?;
        cli.dst.canonicalize()?
    };
    if dst.starts_with(&src) || src.starts_with(&dst) {
        bail!("source and destination must not nest within each other");
    }

    let tower_bin = resolve_tower_bin(cli.tower_bin.as_deref());
    if !cli.dry_run {
        if !tower_bin.exists() {
            // Allow PATH-resolved binary; we'll find out at invocation time
            if cli.verbose {
                eprintln!(
                    "[warn] tower binary `{}` not found on disk; will try PATH lookup",
                    tower_bin.display()
                );
            }
        }
    }

    let mut report = RunReport {
        src: src.display().to_string(),
        dst: dst.display().to_string(),
        tower_bin: tower_bin.display().to_string(),
        files: Vec::new(),
        summary: Summary::default(),
    };

    for entry in WalkDir::new(&src).follow_links(false) {
        let entry = entry?;
        if entry.file_type().is_dir() {
            // Mirror directory structure
            let rel = entry.path().strip_prefix(&src)?;
            let target = dst.join(rel);
            std::fs::create_dir_all(&target).ok();
            continue;
        }
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        let rel = path.strip_prefix(&src)?;

        if path.extension().and_then(|e| e.to_str()) != Some("py") {
            // Copy non-python files verbatim so the destination tree is
            // a complete drop-in alongside the BAML.
            let target = dst.join(rel);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).ok();
            }
            std::fs::copy(path, &target)
                .with_context(|| format!("copying {}", rel.display()))?;
            report.summary.copied_as_is += 1;
            continue;
        }

        report.summary.total_py_files += 1;

        let source = std::fs::read_to_string(path)
            .with_context(|| format!("reading {}", path.display()))?;
        let mode = classify::classify(&source)?;

        let baml_path = dst.join(rel).with_extension("baml");
        if let Some(parent) = baml_path.parent() {
            std::fs::create_dir_all(parent).ok();
        }

        match &mode {
            Mode2::Skip { reason } => {
                if cli.verbose {
                    eprintln!("[skip] {}: {}", rel.display(), reason);
                }
                report.summary.skipped += 1;
                report.files.push(FileReport {
                    path: rel.display().to_string(),
                    classification: "skip".into(),
                    detail: reason.clone(),
                    func_name: None,
                    pre: None,
                    spec: None,
                });
                // Also copy the original .py so the destination tree is intact
                let target = dst.join(rel);
                std::fs::copy(path, &target).ok();
            }
            Mode2::Arithmetic { func_name } => {
                run_one(
                    &cli,
                    &tower_bin,
                    path,
                    &baml_path,
                    "arithmetic",
                    func_name,
                    None,
                    None,
                    rel,
                    &mut report,
                )?;
            }
            Mode2::String { func_name } => {
                run_one(
                    &cli,
                    &tower_bin,
                    path,
                    &baml_path,
                    "string",
                    func_name,
                    None,
                    None,
                    rel,
                    &mut report,
                )?;
            }
            Mode2::Loop {
                func_name,
                pre,
                spec,
            } => {
                run_one(
                    &cli,
                    &tower_bin,
                    path,
                    &baml_path,
                    "loop",
                    func_name,
                    Some(pre),
                    Some(spec),
                    rel,
                    &mut report,
                )?;
            }
            Mode2::Http { func_name } => {
                run_one(
                    &cli,
                    &tower_bin,
                    path,
                    &baml_path,
                    "http",
                    func_name,
                    None,
                    None,
                    rel,
                    &mut report,
                )?;
            }
            Mode2::HttpStatic { func_name, sdk } => {
                if cli.verbose {
                    eprintln!("    (sdk detected: {})", sdk);
                }
                run_one(
                    &cli,
                    &tower_bin,
                    path,
                    &baml_path,
                    "http-static",
                    func_name,
                    None,
                    None,
                    rel,
                    &mut report,
                )?;
            }
        }
    }

    // Write report
    let report_path = dst.join(".city_report.json");
    std::fs::write(&report_path, serde_json::to_string_pretty(&report)?)
        .with_context(|| format!("writing {}", report_path.display()))?;

    print_summary(&report);
    println!("\nReport: {}", report_path.display());

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn run_one(
    cli: &Cli,
    tower_bin: &Path,
    py: &Path,
    baml: &Path,
    mode: &str,
    func_name: &str,
    pre: Option<&str>,
    spec: Option<&str>,
    rel: &Path,
    report: &mut RunReport,
) -> Result<()> {
    if cli.dry_run {
        if cli.verbose {
            eprintln!("[plan] {} → {} ({})", rel.display(), mode, func_name);
        }
        report.files.push(FileReport {
            path: rel.display().to_string(),
            classification: mode.into(),
            detail: "dry_run".into(),
            func_name: Some(func_name.into()),
            pre: pre.map(String::from),
            spec: spec.map(String::from),
        });
        bump(&mut report.summary, mode, true);
        return Ok(());
    }

    if cli.verbose {
        eprintln!("[run] {} → {} ({})", rel.display(), mode, func_name);
    }

    let outcome = invoke_tower(tower_bin, py, baml, mode, cli.candidates, &cli.model, pre, spec)
        .with_context(|| format!("invoking tower on {}", rel.display()))?;

    bump(&mut report.summary, mode, outcome.success);

    let detail = if outcome.success {
        baml.display().to_string()
    } else {
        outcome
            .stderr
            .lines()
            .filter(|l| !l.is_empty())
            .next()
            .unwrap_or("")
            .to_string()
    };

    report.files.push(FileReport {
        path: rel.display().to_string(),
        classification: mode.into(),
        detail,
        func_name: Some(func_name.into()),
        pre: pre.map(String::from),
        spec: spec.map(String::from),
    });

    if cli.verbose {
        let tag = if outcome.success { "  ✓" } else { "  ✗" };
        eprintln!("{} {}", tag, rel.display());
    }
    Ok(())
}

fn bump(s: &mut Summary, mode: &str, success: bool) {
    match (mode, success) {
        ("arithmetic", true) => s.arithmetic_ok += 1,
        ("arithmetic", false) => s.arithmetic_fail += 1,
        ("string", true) => s.string_ok += 1,
        ("string", false) => s.string_fail += 1,
        ("loop", true) => s.loop_ok += 1,
        ("loop", false) => s.loop_fail += 1,
        ("http", true) => s.http_ok += 1,
        ("http", false) => s.http_fail += 1,
        ("http-static", true) => s.http_static_ok += 1,
        ("http-static", false) => s.http_static_fail += 1,
        _ => {}
    }
}

fn print_summary(report: &RunReport) {
    let s = &report.summary;
    println!("\n=== city summary ===");
    println!("source:      {}", report.src);
    println!("destination: {}", report.dst);
    println!("tower:       {}", report.tower_bin);
    println!();
    println!("python files:   {}", s.total_py_files);
    println!("  arithmetic:   {} ok / {} fail", s.arithmetic_ok, s.arithmetic_fail);
    println!("  string:       {} ok / {} fail", s.string_ok, s.string_fail);
    println!("  loop:         {} ok / {} fail", s.loop_ok, s.loop_fail);
    println!("  http:         {} ok / {} fail", s.http_ok, s.http_fail);
    println!("  http-static:  {} ok / {} fail", s.http_static_ok, s.http_static_fail);
    println!("  skipped:      {}", s.skipped);
    println!("non-py copied:  {}", s.copied_as_is);
    let _ = anyhow!("ok");
}
