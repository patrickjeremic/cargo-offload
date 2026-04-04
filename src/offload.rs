//! Core offload engine: sync, build, and artifact management over SSH.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::{fs, io};

use anyhow::{Context, Result, bail};
use log::{debug, info};
use shell_escape::escape;

use crate::cli::{Cli, PortForward};

/// Manages remote compilation and artifact transfer for a single project.
pub struct CargoOffload {
    host: String,
    port: u16,
    remote_dir: String,
    toolchain: Option<String>,
    target: String,
    sync_git: bool,
    copy_all_artifacts: bool,
    progress_flag: Option<String>,
}

impl CargoOffload {
    /// Create a new offload session from parsed CLI arguments.
    ///
    /// Resolves the SSH host/port, remote directory, target triple, and
    /// toolchain. Fails if no host is configured.
    pub fn new(
        cli: &Cli,
        toolchain: Option<String>,
        progress_flag: Option<String>,
    ) -> Result<Self> {
        let (host, port) = Self::parse_host_and_port(cli)?;
        info!("Executing command on {host}:{port}");

        let current_dir =
            std::env::current_dir().context("failed to determine current directory")?;
        let local_folder_name = current_dir
            .file_name()
            .context("current directory has no name")?
            .to_string_lossy()
            .to_string();

        let remote_dir = format!("/tmp/cargo-offload/{local_folder_name}");

        let target = cli
            .target
            .clone()
            .unwrap_or_else(|| "x86_64-unknown-linux-gnu".to_string());

        Ok(Self {
            host,
            port,
            remote_dir,
            toolchain,
            target,
            sync_git: cli.sync_git,
            copy_all_artifacts: cli.copy_all_artifacts,
            progress_flag,
        })
    }

    fn parse_host_and_port(cli: &Cli) -> Result<(String, u16)> {
        let host_str = cli
            .host
            .clone()
            .or_else(|| std::env::var("CARGO_OFFLOAD_HOST").ok())
            .context("host must be specified via --host or CARGO_OFFLOAD_HOST")?;

        if let Some(colon_pos) = host_str.rfind(':') {
            let (host_part, port_part) = host_str.split_at(colon_pos);
            let port_str = &port_part[1..];

            if let Ok(port) = port_str.parse::<u16>() {
                let final_port = cli.port.unwrap_or(port);
                return Ok((host_part.to_string(), final_port));
            }
        }

        Ok((host_str, cli.port.unwrap_or(22)))
    }

    /// Sync local source code to the remote server via rsync.
    pub fn sync_source(&self) -> Result<()> {
        info!("Syncing source code to remote...");

        self.run_ssh_command(
            &format!("mkdir -p {}", escape(self.remote_dir.as_str().into())),
            false,
            &[],
        )
        .context("failed to create remote directory")?;

        let mut cmd = self.rsync_base();
        cmd.arg("--delete")
            .arg("--filter=:- .gitignore")
            .arg("--exclude=target/")
            .arg("--exclude=*.swp")
            .arg("--exclude=*.tmp")
            .arg("--exclude=.cargo/");

        if !self.sync_git {
            cmd.arg("--exclude=.git/");
        }

        cmd.arg(".")
            .arg(format!("{}:{}/", self.host, self.remote_dir))
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());

        let output = cmd
            .output()
            .context("failed to execute rsync for source sync")?;
        if !output.status.success() {
            bail!(
                "rsync failed (exit {}): {}",
                output.status.code().unwrap_or(-1),
                String::from_utf8_lossy(&output.stderr)
            );
        }

        Ok(())
    }

    /// Install the required toolchain and target on the remote server.
    pub fn setup_toolchain(&self) -> Result<()> {
        if let Some(toolchain) = &self.toolchain {
            info!("Setting up toolchain {toolchain} on remote...");
            self.run_ssh_command(
                &format!(
                    "cd {} && rustup toolchain install {}",
                    escape(self.remote_dir.as_str().into()),
                    escape(toolchain.as_str().into())
                ),
                false,
                &[],
            )
            .with_context(|| format!("failed to install toolchain '{toolchain}' on remote"))?;
        }

        let target = &self.target;
        info!("Ensuring target {target} is installed on remote...");
        let cmd = if let Some(toolchain) = &self.toolchain {
            format!(
                "cd {} && rustup target add {} --toolchain {}",
                escape(self.remote_dir.as_str().into()),
                escape(self.target.as_str().into()),
                escape(toolchain.as_str().into())
            )
        } else {
            format!(
                "cd {} && rustup target add {}",
                escape(self.remote_dir.as_str().into()),
                escape(self.target.as_str().into())
            )
        };

        self.run_ssh_command(&cmd, false, &[])
            .with_context(|| format!("failed to add target '{}' on remote", self.target))?;

        Ok(())
    }

    /// Run a cargo subcommand on the remote server.
    pub fn run_cargo_command(
        &self,
        subcommand: &str,
        args: &[String],
        env_vars: &[String],
        forward_ports: &[PortForward],
    ) -> Result<()> {
        info!("Running cargo {subcommand} on remote...");

        let mut cargo_args = Vec::new();

        if let Some(toolchain) = &self.toolchain {
            cargo_args.push(format!("+{toolchain}"));
        }

        cargo_args.push(subcommand.to_string());

        let mut has_target = false;
        let mut final_args = Vec::new();
        let mut i = 0;
        while i < args.len() {
            if args[i] == "--target" {
                has_target = true;
                final_args.push(args[i].clone());
                if i + 1 < args.len() {
                    i += 1;
                    final_args.push(args[i].clone());
                }
            } else {
                final_args.push(args[i].clone());
            }
            i += 1;
        }

        if !has_target {
            cargo_args.push("--target".to_string());
            cargo_args.push(self.target.clone());
        }

        cargo_args.extend(final_args);

        let env_prefix = if !env_vars.is_empty() {
            let quoted: Vec<String> = env_vars
                .iter()
                .map(|var| {
                    if let Some(pos) = var.find('=') {
                        let name = &var[..=pos];
                        let value = &var[pos + 1..];
                        format!("{}{}", name, escape(value.into()))
                    } else {
                        var.clone()
                    }
                })
                .collect();
            format!("{} ", quoted.join(" "))
        } else {
            String::new()
        };

        let cargo_cmd = format!(
            "cd {} && {}cargo {}",
            escape(self.remote_dir.as_str().into()),
            env_prefix,
            cargo_args.join(" ")
        );

        self.run_ssh_command(&cargo_cmd, true, forward_ports)
            .with_context(|| format!("cargo {subcommand} failed on remote"))?;

        debug!("Cargo {subcommand} completed successfully on remote");
        Ok(())
    }

    /// Run a `rustup toolchain` subcommand on the remote server.
    pub fn toolchain_remote(&self, args: &[String]) -> Result<()> {
        debug!("Running rustup toolchain command on remote...");

        let escaped_args: Vec<String> = args.iter().map(|a| escape(a.into()).to_string()).collect();
        let cmd = format!("rustup toolchain {}", escaped_args.join(" "));

        self.run_ssh_command(&cmd, true, &[])
            .context("rustup toolchain command failed on remote")?;

        debug!("Toolchain command completed successfully on remote");
        Ok(())
    }

    /// Copy build artifacts from the remote server to local `target/offload/`.
    ///
    /// Returns paths to all copied binaries/examples.
    pub fn copy_artifacts(
        &self,
        args: &[String],
        specific_bin: Option<&String>,
        specific_example: Option<&String>,
    ) -> Result<Vec<PathBuf>> {
        let release = args.contains(&"--release".to_string());
        let profile = if release { "release" } else { "debug" };
        let remote_profile_dir = format!("{}/target/{}/{}", self.remote_dir, self.target, profile);

        let local_profile_dir = format!("target/offload/{}/{}", self.target, profile);
        fs::create_dir_all(&local_profile_dir)
            .with_context(|| format!("failed to create local target dir: {local_profile_dir}"))?;

        info!("Copying artifacts from remote target directory...");

        let mut cmd = self.rsync_base();
        cmd.arg("--delete")
            .arg("--exclude=.cargo-lock")
            .arg("--exclude=*.d");

        if !self.copy_all_artifacts {
            cmd.arg("--exclude=build/")
                .arg("--exclude=deps/")
                .arg("--exclude=incremental/");
        }

        cmd.arg(format!("{}:{}/", self.host, remote_profile_dir))
            .arg(format!("{local_profile_dir}/"))
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());

        let output = cmd
            .output()
            .context("failed to execute rsync for artifact copy")?;
        if !output.status.success() {
            bail!(
                "artifact copy failed (exit {}): {}",
                output.status.code().unwrap_or(-1),
                String::from_utf8_lossy(&output.stderr)
            );
        }

        Self::make_executables(&local_profile_dir);

        let result_paths =
            Self::collect_artifact_paths(&local_profile_dir, specific_bin, specific_example)?;

        info!("Successfully copied artifacts from remote target directory");
        Ok(result_paths)
    }

    /// Clean remote build directory and local offload artifacts.
    pub fn clean(&self) -> Result<()> {
        info!("Cleaning remote build directory...");

        self.run_ssh_command(
            &format!("rm -rf {}", escape(self.remote_dir.as_str().into())),
            false,
            &[],
        )
        .context("failed to clean remote directory")?;

        let local_offload_dir = "target/offload";
        if Path::new(local_offload_dir).exists() {
            info!("Cleaning local offload directory...");
            fs::remove_dir_all(local_offload_dir).context("failed to clean local offload dir")?;
        }

        info!("Clean completed successfully");
        Ok(())
    }

    /// Run a locally-copied binary with the given arguments.
    pub fn run_binary(&self, binary_path: &Path, args: &[String]) -> Result<()> {
        info!("Running: {} {}", binary_path.display(), args.join(" "));

        let status = Command::new(binary_path)
            .args(args)
            .status()
            .with_context(|| format!("failed to execute {}", binary_path.display()))?;

        if !status.success() {
            std::process::exit(status.code().unwrap_or(1));
        }

        Ok(())
    }

    /// Build a base rsync `Command` with common flags for this session.
    fn rsync_base(&self) -> Command {
        let mut cmd = Command::new("rsync");
        cmd.arg("-a")
            .arg("--compress")
            .arg("-e")
            .arg(format!("ssh -p {}", self.port));

        if let Some(progress_flag) = &self.progress_flag {
            cmd.arg(progress_flag);
        }

        cmd
    }

    fn run_ssh_command(
        &self,
        command: &str,
        print_output: bool,
        forward_ports: &[PortForward],
    ) -> Result<()> {
        let mut ssh_cmd = Command::new("ssh");
        ssh_cmd.arg("-t");

        for pf in forward_ports {
            ssh_cmd.arg("-L").arg(pf.to_ssh_arg());
        }

        if !forward_ports.is_empty() {
            let display: Vec<String> = forward_ports.iter().map(ToString::to_string).collect();
            info!("Port forwarding: {}", display.join(", "));
        }

        ssh_cmd
            .arg("-p")
            .arg(self.port.to_string())
            .arg(&self.host)
            .arg(command);

        if print_output {
            ssh_cmd.stdout(Stdio::inherit()).stderr(Stdio::inherit());
            let status = ssh_cmd.status().context("failed to execute ssh")?;
            if !status.success() {
                bail!("SSH command failed (exit {})", status.code().unwrap_or(-1));
            }
        } else {
            let output = ssh_cmd.output().context("failed to execute ssh")?;
            if !output.status.success() {
                io::Write::write_all(&mut io::stdout(), &output.stdout)?;
                io::Write::write_all(&mut io::stderr(), &output.stderr)?;
                bail!(
                    "SSH command failed (exit {})",
                    output.status.code().unwrap_or(-1)
                );
            }
        }

        Ok(())
    }

    #[cfg(unix)]
    fn make_executables(profile_dir: &str) {
        use std::os::unix::fs::PermissionsExt;

        let set_executable = |path: &Path| {
            if let Ok(meta) = fs::metadata(path) {
                if meta.is_file() {
                    let mut perms = meta.permissions();
                    perms.set_mode(0o755);
                    let _ = fs::set_permissions(path, perms);
                }
            }
        };

        for dir in &[profile_dir.to_string(), format!("{profile_dir}/examples")] {
            if let Ok(entries) = fs::read_dir(dir) {
                for entry in entries.flatten() {
                    if entry.file_type().map(|ft| ft.is_file()).unwrap_or(false) {
                        set_executable(&entry.path());
                    }
                }
            }
        }
    }

    #[cfg(not(unix))]
    fn make_executables(_profile_dir: &str) {}

    fn collect_artifact_paths(
        profile_dir: &str,
        specific_bin: Option<&String>,
        specific_example: Option<&String>,
    ) -> Result<Vec<PathBuf>> {
        let mut paths = Vec::new();

        if let Some(bin_name) = specific_bin {
            let bin_path = PathBuf::from(format!("{profile_dir}/{bin_name}"));
            if !bin_path.exists() {
                bail!("binary '{}' not found after copy", bin_name);
            }
            paths.push(bin_path);
            return Ok(paths);
        }

        if let Some(example_name) = specific_example {
            let path = PathBuf::from(format!("{profile_dir}/examples/{example_name}"));
            if !path.exists() {
                bail!("example '{}' not found after copy", example_name);
            }
            paths.push(path);
            return Ok(paths);
        }

        if let Ok(entries) = fs::read_dir(profile_dir) {
            for entry in entries.flatten() {
                if entry.file_type().map(|ft| ft.is_file()).unwrap_or(false) {
                    let path = entry.path();
                    if let Some(name) = path.file_name() {
                        if !name.to_string_lossy().starts_with("lib") {
                            paths.push(path);
                        }
                    }
                }
            }
        }

        let examples_dir = format!("{profile_dir}/examples");
        if Path::new(&examples_dir).exists() {
            if let Ok(entries) = fs::read_dir(&examples_dir) {
                for entry in entries.flatten() {
                    if entry.file_type().map(|ft| ft.is_file()).unwrap_or(false) {
                        paths.push(entry.path());
                    }
                }
            }
        }

        Ok(paths)
    }
}
