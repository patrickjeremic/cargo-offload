//! cargo-offload: offload Rust compilation to a remote server.

use std::path::Path;
use std::time::Instant;

use anyhow::{Context, Result, bail};
use clap::Parser;
use log::{debug, info};

mod args;
mod cli;
mod offload;
mod toolchain;

use args::{format_duration, parse_cargo_style_args, parse_flag, separate_run_args};
use cli::{Cli, Commands};
use offload::CargoOffload;

/// Verify rsync and ssh are available. Returns the best progress flag for rsync.
fn check_prerequisites() -> Result<Option<String>> {
    let progress_flag = match std::process::Command::new("rsync")
        .arg("--version")
        .output()
    {
        Ok(output) if output.status.success() => {
            debug!("rsync is available");

            match std::process::Command::new("rsync")
                .arg("--info=progress2")
                .arg("--dry-run")
                .arg("--quiet")
                .arg("/dev/null")
                .arg("/tmp/")
                .output()
            {
                Ok(test) if test.status.success() => {
                    debug!("rsync supports --info=progress2");
                    Some("--info=progress2".to_string())
                }
                _ => {
                    #[cfg(target_os = "macos")]
                    {
                        debug!(
                            "rsync does not support --info=progress2 on macOS, disabling noisy progress output"
                        );
                        None
                    }

                    #[cfg(not(target_os = "macos"))]
                    {
                        debug!(
                            "rsync does not support --info=progress2, falling back to --progress"
                        );
                        Some("--progress".to_string())
                    }
                }
            }
        }
        Ok(_) => bail!("rsync is installed but not working properly"),
        Err(_) => bail!("rsync is not installed or not found in PATH"),
    };

    match std::process::Command::new("ssh").arg("-V").output() {
        Ok(output) if output.status.success() => debug!("ssh is available"),
        Ok(_) => eprintln!("Warning: ssh may not be working properly"),
        Err(_) => eprintln!("Warning: ssh is not installed or not found in PATH"),
    }

    Ok(progress_flag)
}

fn main() -> Result<()> {
    env_logger::init_from_env(env_logger::Env::new().default_filter_or("warn"));

    let progress_flag = check_prerequisites()?;
    let start_time = Instant::now();

    let raw_args: Vec<String> = std::env::args().collect();
    let (toolchain, filtered_args) = parse_cargo_style_args(raw_args);

    let cli = match Cli::try_parse_from(filtered_args) {
        Ok(cli) => cli,
        Err(err) => {
            err.print().expect("failed to write error");
            std::process::exit(err.exit_code());
        }
    };

    if !Path::new("Cargo.toml").exists() {
        bail!("not in a Rust project directory (Cargo.toml not found)");
    }

    let forward_ports = cli.forward_ports().context("invalid --forward flag")?;

    let resolved_toolchain =
        toolchain::resolve(toolchain).context("failed to detect Rust toolchain")?;

    let offload = CargoOffload::new(&cli, resolved_toolchain, progress_flag)?;

    match cli.command {
        Commands::Build { ref args } => {
            offload.sync_source()?;
            offload.setup_toolchain()?;
            offload.run_cargo_command("build", args, &cli.env_vars, &[])?;
            offload.copy_artifacts(args, None, None)?;
            info!(
                "Build completed successfully (took {})",
                format_duration(start_time.elapsed())
            );
        }

        Commands::Run { ref args } | Commands::RunLocal { ref args } => {
            run_local(&offload, &cli, args, &start_time)?;
        }

        Commands::RunRemote { ref args } => {
            offload.sync_source()?;
            offload.setup_toolchain()?;
            offload.run_cargo_command("run", args, &cli.env_vars, &forward_ports)?;
            info!(
                "Remote run completed successfully (took {})",
                format_duration(start_time.elapsed())
            );
        }

        Commands::Test { ref args } => {
            offload.sync_source()?;
            offload.setup_toolchain()?;
            offload.run_cargo_command("test", args, &cli.env_vars, &[])?;
            info!(
                "Tests completed successfully (took {})",
                format_duration(start_time.elapsed())
            );
        }

        Commands::Clippy { ref args } => {
            offload.sync_source()?;
            offload.setup_toolchain()?;
            offload.run_cargo_command("clippy", args, &cli.env_vars, &[])?;
            info!(
                "Clippy completed successfully (took {})",
                format_duration(start_time.elapsed())
            );
        }

        Commands::Toolchain { ref args } => {
            offload.toolchain_remote(args)?;
        }

        Commands::Clean => {
            offload.clean()?;
            info!(
                "Clean completed successfully (took {})",
                format_duration(start_time.elapsed())
            );
        }
    }

    Ok(())
}

/// Build remotely, copy artifacts, and run the binary locally.
fn run_local(
    offload: &CargoOffload,
    cli: &Cli,
    args: &[String],
    start_time: &Instant,
) -> Result<()> {
    let (build_args, run_args) = separate_run_args(args);

    let bin = parse_flag(&build_args, "bin")?;
    let example = parse_flag(&build_args, "example")?;

    offload.sync_source()?;
    offload.setup_toolchain()?;

    let mut final_build_args = build_args;
    if let Some(ref bin_name) = bin {
        final_build_args.push("--bin".to_string());
        final_build_args.push(bin_name.clone());
    } else if let Some(ref example_name) = example {
        final_build_args.push("--example".to_string());
        final_build_args.push(example_name.clone());
    }

    offload.run_cargo_command("build", &final_build_args, &cli.env_vars, &[])?;
    let artifacts = offload.copy_artifacts(&final_build_args, bin.as_ref(), example.as_ref())?;

    let artifact_to_run = select_artifact(artifacts, bin.as_deref(), example.as_deref())?;

    offload.run_binary(&artifact_to_run, &run_args)?;
    info!(
        "Run completed successfully (took {})",
        format_duration(start_time.elapsed())
    );
    Ok(())
}

/// Pick the right binary from a list of copied artifacts.
fn select_artifact(
    artifacts: Vec<std::path::PathBuf>,
    bin: Option<&str>,
    example: Option<&str>,
) -> Result<std::path::PathBuf> {
    if let Some(example_name) = example {
        return artifacts
            .into_iter()
            .find(|p| {
                p.parent()
                    .and_then(|parent| parent.file_name())
                    .map(|name| name == "examples")
                    .unwrap_or(false)
                    && p.file_name().unwrap().to_string_lossy() == example_name
            })
            .context(format!("example '{example_name}' not found in artifacts"));
    }

    if let Some(bin_name) = bin {
        return artifacts
            .into_iter()
            .find(|p| p.file_name().unwrap().to_string_lossy() == bin_name)
            .context(format!("binary '{bin_name}' not found in artifacts"));
    }

    let binaries: Vec<_> = artifacts
        .into_iter()
        .filter(|p| {
            !p.parent()
                .and_then(|parent| parent.file_name())
                .map(|name| name == "examples")
                .unwrap_or(false)
                && !p.file_name().unwrap().to_string_lossy().starts_with("lib")
        })
        .collect();

    debug!(
        "found binaries: {}",
        binaries
            .iter()
            .map(|p| p.to_string_lossy())
            .collect::<Vec<_>>()
            .join(", ")
    );

    match binaries.len() {
        1 => Ok(binaries.into_iter().next().unwrap()),
        0 => bail!("no binaries found to run"),
        _ => bail!("multiple binaries found — use --bin to specify which one to run"),
    }
}
