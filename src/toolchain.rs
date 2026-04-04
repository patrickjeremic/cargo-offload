//! Rust toolchain detection from project files and the local cargo installation.

use std::path::Path;

use anyhow::{Context, Result};
use log::debug;
use serde::Deserialize;

/// Detect the Rust toolchain channel from `rust-toolchain.toml` or `rust-toolchain`.
///
/// Checks `rust-toolchain.toml` first (TOML with `[toolchain]` table), then
/// falls back to the plain-text `rust-toolchain` file.
pub fn detect_from_files() -> Result<Option<String>> {
    #[derive(Deserialize)]
    struct RustToolchainToml {
        toolchain: Option<ToolchainConfig>,
    }

    #[derive(Deserialize)]
    struct ToolchainConfig {
        channel: Option<String>,
    }

    if Path::new("rust-toolchain.toml").exists() {
        let content = std::fs::read_to_string("rust-toolchain.toml")
            .context("failed to read rust-toolchain.toml")?;
        let parsed: RustToolchainToml =
            toml::from_str(&content).context("failed to parse rust-toolchain.toml")?;
        if let Some(channel) = parsed.toolchain.and_then(|t| t.channel) {
            debug!("Detected toolchain from rust-toolchain.toml: {channel}");
            return Ok(Some(channel));
        }
    }

    if Path::new("rust-toolchain").exists() {
        let content =
            std::fs::read_to_string("rust-toolchain").context("failed to read rust-toolchain")?;
        let toolchain = content.trim().to_string();
        if !toolchain.is_empty() {
            debug!("Detected toolchain from rust-toolchain: {toolchain}");
            return Ok(Some(toolchain));
        }
    }

    Ok(None)
}

/// Detect the Rust toolchain version from the local `cargo --version` output.
pub fn detect_from_cargo() -> Result<Option<String>> {
    let output = std::process::Command::new("cargo")
        .arg("--version")
        .output()
        .context("failed to execute `cargo --version`")?;

    if !output.status.success() {
        return Ok(None);
    }

    let stdout = String::from_utf8(output.stdout).context("invalid `cargo --version` output")?;
    let parts: Vec<&str> = stdout.trim().split(' ').collect();

    // Expected format: "cargo 1.87.0 (hash date)"
    if parts.len() >= 2 && parts[0] == "cargo" {
        return Ok(Some(parts[1].to_string()));
    }

    Ok(None)
}

/// Resolve the toolchain to use, in priority order:
/// 1. Explicit CLI `+toolchain` override
/// 2. Project toolchain files (`rust-toolchain.toml` / `rust-toolchain`)
/// 3. Local cargo version
pub fn resolve(cli_toolchain: Option<String>) -> Result<Option<String>> {
    if cli_toolchain.is_some() {
        return Ok(cli_toolchain);
    }

    if let Some(tc) = detect_from_files()? {
        return Ok(Some(tc));
    }

    detect_from_cargo()
}
