//! Thin wrapper around `tower` invocation.

use anyhow::{anyhow, Result};
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug)]
pub struct TowerOutcome {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

pub fn invoke_tower(
    tower_bin: &Path,
    python_path: &Path,
    output_path: &Path,
    mode: &str,
    candidates: u32,
    model: &str,
    pre: Option<&str>,
    spec: Option<&str>,
) -> Result<TowerOutcome> {
    let mut cmd = Command::new(tower_bin);
    cmd.arg(python_path)
        .arg("--mode")
        .arg(mode)
        .arg("-o")
        .arg(output_path)
        .arg("-k")
        .arg(candidates.to_string())
        .arg("--model")
        .arg(model);
    if let Some(p) = pre {
        cmd.arg("--pre").arg(p);
    }
    if let Some(s) = spec {
        cmd.arg("--spec").arg(s);
    }

    let out = cmd
        .output()
        .map_err(|e| anyhow!("failed to spawn `{}`: {}", tower_bin.display(), e))?;
    Ok(TowerOutcome {
        success: out.status.success(),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    })
}

/// Resolve the tower binary path. Order:
///   1. Explicit --tower-bin on the CLI
///   2. $TOWER_BIN env var
///   3. Sibling release build at ../tower_of_baml/target/release/tower
///   4. `tower` on PATH
pub fn resolve_tower_bin(explicit: Option<&Path>) -> PathBuf {
    if let Some(p) = explicit {
        return p.to_path_buf();
    }
    if let Ok(env) = std::env::var("TOWER_BIN") {
        if !env.is_empty() {
            return PathBuf::from(env);
        }
    }
    // Sibling release build, relative to the city binary itself.
    if let Ok(self_exe) = std::env::current_exe() {
        if let Some(city_dir) = self_exe.parent().and_then(|p| p.parent()).and_then(|p| p.parent()) {
            // city/target/release/city → walk up to city/, then sibling tower_of_baml/
            let candidate = city_dir
                .parent()
                .map(|p| p.join("tower_of_baml/target/release/tower"));
            if let Some(c) = candidate {
                if c.exists() {
                    return c;
                }
            }
        }
    }
    PathBuf::from("tower")
}
