//! Pure argument parsing utilities.
//!
//! These functions operate on string slices with no I/O, making them
//! straightforward to test.

use anyhow::{Result, bail};

/// Extract a `+toolchain` argument from the raw arg list.
///
/// Returns the toolchain string (without the `+` prefix) and the remaining
/// arguments with the toolchain arg removed.
pub fn parse_cargo_style_args(raw_args: Vec<String>) -> (Option<String>, Vec<String>) {
    if let Some(pos) = raw_args.iter().position(|arg| arg.starts_with('+')) {
        let toolchain = raw_args[pos].trim_start_matches('+');
        let mut filtered = raw_args[..pos].to_vec();
        filtered.extend_from_slice(&raw_args[pos + 1..]);
        (Some(toolchain.to_string()), filtered)
    } else {
        (None, raw_args)
    }
}

/// Split arguments at `--` into build args and run args.
pub fn separate_run_args(args: &[String]) -> (Vec<String>, Vec<String>) {
    if let Some(pos) = args.iter().position(|arg| arg == "--") {
        (args[..pos].to_vec(), args[pos + 1..].to_vec())
    } else {
        (args.to_vec(), vec![])
    }
}

/// Parse a `--flag value` or `--flag=value` pair from an argument list.
///
/// Returns `Ok(Some(value))` if found, `Ok(None)` if absent.
pub fn parse_flag(args: &[String], flag: &str) -> Result<Option<String>> {
    debug_assert!(
        !flag.starts_with('-'),
        "flag name should not include dashes, got: {flag}"
    );

    let mut i = 0;
    while i < args.len() {
        if let Some(rest) = args[i].strip_prefix("--") {
            if let Some((key, value)) = rest.split_once('=') {
                if key == flag {
                    return Ok(Some(value.to_string()));
                }
            } else if rest == flag {
                let next = args.get(i + 1);
                match next {
                    Some(v) if !v.starts_with('-') => return Ok(Some(v.clone())),
                    Some(v) => bail!("invalid argument `--{flag} {v}`"),
                    None => bail!("--{flag} requires a value"),
                }
            }
        }
        i += 1;
    }

    Ok(None)
}

/// Format a `Duration` as a human-readable string.
pub fn format_duration(duration: std::time::Duration) -> String {
    let total_secs = duration.as_secs();
    let minutes = total_secs / 60;
    let seconds = total_secs % 60;
    let millis = duration.subsec_millis();

    if minutes > 0 {
        format!("{minutes}m {seconds}.{millis:03}s")
    } else {
        format!("{seconds}.{millis:03}s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    // --- parse_cargo_style_args ---

    #[test]
    fn toolchain_extracted_from_args() {
        let args = vec!["offload".into(), "+nightly".into(), "build".into()];
        let (tc, rest) = parse_cargo_style_args(args);
        assert_eq!(tc.as_deref(), Some("nightly"));
        assert_eq!(rest, vec!["offload", "build"]);
    }

    #[test]
    fn no_toolchain_returns_none() {
        let args = vec!["offload".into(), "build".into()];
        let (tc, rest) = parse_cargo_style_args(args);
        assert!(tc.is_none());
        assert_eq!(rest, vec!["offload", "build"]);
    }

    // --- separate_run_args ---

    #[test]
    fn separate_at_double_dash() {
        let args: Vec<String> = vec!["--release", "--", "--port", "8080"]
            .into_iter()
            .map(Into::into)
            .collect();
        let (build, run) = separate_run_args(&args);
        assert_eq!(build, vec!["--release"]);
        assert_eq!(run, vec!["--port", "8080"]);
    }

    #[test]
    fn no_double_dash_means_no_run_args() {
        let args: Vec<String> = vec!["--release".into()];
        let (build, run) = separate_run_args(&args);
        assert_eq!(build, vec!["--release"]);
        assert!(run.is_empty());
    }

    // --- parse_flag ---

    #[test]
    fn parse_flag_key_value_syntax() {
        let args: Vec<String> = vec!["--bin=myapp".into()];
        assert_eq!(parse_flag(&args, "bin").unwrap(), Some("myapp".into()));
    }

    #[test]
    fn parse_flag_separate_value() {
        let args: Vec<String> = vec!["--bin".into(), "myapp".into()];
        assert_eq!(parse_flag(&args, "bin").unwrap(), Some("myapp".into()));
    }

    #[test]
    fn parse_flag_missing_returns_none() {
        let args: Vec<String> = vec!["--release".into()];
        assert_eq!(parse_flag(&args, "bin").unwrap(), None);
    }

    #[test]
    fn parse_flag_empty_args() {
        let args: Vec<String> = vec![];
        assert_eq!(parse_flag(&args, "bin").unwrap(), None);
    }

    #[test]
    fn parse_flag_key_value_as_last_arg() {
        let args: Vec<String> = vec!["--release".into(), "--bin=myapp".into()];
        assert_eq!(parse_flag(&args, "bin").unwrap(), Some("myapp".into()));
    }

    #[test]
    fn parse_flag_rejects_flag_as_value() {
        let args: Vec<String> = vec!["--bin".into(), "--release".into()];
        assert!(parse_flag(&args, "bin").is_err());
    }

    #[test]
    fn parse_flag_missing_value_at_end() {
        let args: Vec<String> = vec!["--bin".into()];
        assert!(parse_flag(&args, "bin").is_err());
    }

    // --- format_duration ---

    #[test]
    fn format_seconds_only() {
        assert_eq!(format_duration(Duration::from_millis(5_432)), "5.432s");
    }

    #[test]
    fn format_with_minutes() {
        assert_eq!(format_duration(Duration::from_secs(125)), "2m 5.000s");
    }
}
