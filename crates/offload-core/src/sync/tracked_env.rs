//! The environment variables that build scripts track with
//! `cargo:rerun-if-env-changed`, as Cargo recorded them in the synced
//! fingerprints, compared with the environment of the client (D-046).
//!
//! Cargo stores the value of each tracked variable in the fingerprint of
//! the build-script run. When a local value differs, local Cargo runs the
//! build script again and rebuilds its dependents, so the client names the
//! variable. It never prints a value.

use std::{
    collections::BTreeMap,
    error::Error,
    fmt::{self, Display, Formatter},
};

use serde_json::Value;

use super::target_units::TargetUnit;

/// The tracked variables of the build-script runs of a target, with the
/// values that Cargo recorded for them.
///
/// Cargo 1.100 (source tag `0.101.0`) writes the fingerprint of a unit as
/// JSON next to its hash file (`write_fingerprint`,
/// `src/compiler/fingerprint/mod.rs:1974-1990`). Its field `local` lists
/// the `LocalFingerprint` values, serialized with the variant name as the
/// key (`fingerprint/mod.rs:815-861`). Each `cargo:rerun-if-env-changed`
/// line is one `{"RerunIfEnvChanged":{"var":"<name>","val":<string or
/// null>}}`; Cargo takes the value from its `[env]` configuration, else
/// from `std::env::var(name).ok()`, so a value that is not UTF-8 counts as
/// unset (`LocalFingerprint::from_env`, `fingerprint/mod.rs:913-925`).
///
/// ```
/// use offload_core::{BuildScriptEnv, TargetUnit};
///
/// let unit = TargetUnit::parse("debug/build/gen/a31b5d27837f82ed").expect("unit");
/// let json = r#"{"local":[{"RerunIfEnvChanged":{"var":"CPATH","val":null}}]}"#;
/// let mut env = BuildScriptEnv::default();
/// env.add_fingerprint(&unit, json)?;
/// let differences = env.differences(|_| Some("/usr/include".to_owned()));
/// assert_eq!(
///     differences[0].to_string(),
///     "`CPATH` differs between the remote host and this environment, so local Cargo runs \
///      the build script of gen again"
/// );
/// # Ok::<(), offload_core::FingerprintJsonError>(())
/// ```
#[derive(Clone, Debug, Default)]
pub struct BuildScriptEnv {
    /// For each variable, the package of each build-script run that tracks
    /// it, with the value that Cargo recorded.
    vars: BTreeMap<String, Vec<(String, Option<String>)>>,
}

impl BuildScriptEnv {
    /// Whether a file of a fingerprint folder is the JSON fingerprint of a
    /// build-script run. Cargo names the fingerprint files of a unit
    /// `<flavor><kind>-<target>`, with the flavor `run-` for a build-script
    /// run (`CompilationFiles::fingerprint_file_path`,
    /// `src/compiler/build_runner/compilation_files.rs:335-349`), and adds
    /// `.json` for the JSON form.
    #[must_use]
    pub fn is_fingerprint_file(name: &str) -> bool {
        name.starts_with("run-") && name.ends_with(".json")
    }

    /// Adds the tracked variables of the fingerprint `json` of a
    /// build-script run of `unit`. A fingerprint without such a variable
    /// adds nothing.
    ///
    /// # Errors
    ///
    /// [`FingerprintJsonError`] when `json` is not JSON or not in the shape
    /// of Cargo's fingerprint; nothing is added then.
    pub fn add_fingerprint(
        &mut self,
        unit: &TargetUnit,
        json: &str,
    ) -> Result<(), FingerprintJsonError> {
        let fingerprint: Value = serde_json::from_str(json).map_err(FingerprintJsonError::Json)?;
        let local = fingerprint
            .get("local")
            .and_then(Value::as_array)
            .ok_or(FingerprintJsonError::Shape("no list `local`"))?;
        let mut tracked = Vec::new();
        for entry in local {
            let Some(env) = entry.get("RerunIfEnvChanged") else {
                continue;
            };
            let var = env
                .get("var")
                .and_then(Value::as_str)
                .ok_or(FingerprintJsonError::Shape("no string `var`"))?;
            let value = match env.get("val") {
                Some(Value::Null) => None,
                Some(Value::String(value)) => Some(value.clone()),
                _ => return Err(FingerprintJsonError::Shape("no string or null `val`")),
            };
            tracked.push((var.to_owned(), value));
        }
        for (var, value) in tracked {
            self.vars
                .entry(var)
                .or_default()
                .push((unit.package().to_owned(), value));
        }
        Ok(())
    }

    /// The tracked variables whose recorded value differs from the value
    /// that `local` gives, in the order of their names. A variable that is
    /// unset on one side and set on the other differs. `local` must answer
    /// as Cargo reads the variable: `std::env::var(name).ok()`.
    #[must_use]
    pub fn differences(&self, local: impl Fn(&str) -> Option<String>) -> Vec<EnvDifference> {
        let mut differences = Vec::new();
        for (var, runs) in &self.vars {
            let local = local(var);
            let mut packages: Vec<String> = runs
                .iter()
                .filter(|(_, recorded)| *recorded != local)
                .map(|(package, _)| package.clone())
                .collect();
            if packages.is_empty() {
                continue;
            }
            packages.sort_unstable();
            packages.dedup();
            differences.push(EnvDifference {
                var: var.clone(),
                packages,
            });
        }
        differences
    }
}

/// A tracked variable whose value differs between the remote build and the
/// client, with the packages whose build scripts track it. Its text names
/// the variable and the packages, never a value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnvDifference {
    var: String,
    /// Sorted, without duplicates, never empty.
    packages: Vec<String>,
}

impl EnvDifference {
    /// The name of the variable.
    #[inline]
    #[must_use]
    pub fn var(&self) -> &str {
        &self.var
    }

    /// The packages whose build scripts track the variable, sorted.
    #[inline]
    #[must_use]
    pub fn packages(&self) -> &[String] {
        &self.packages
    }
}

impl Display for EnvDifference {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        debug_assert!(
            !self.packages.is_empty(),
            "a difference comes from at least one build-script run"
        );
        let scripts = if self.packages.len() == 1 {
            "script"
        } else {
            "scripts"
        };
        write!(
            f,
            "`{}` differs between the remote host and this environment, so local Cargo runs \
             the build {scripts} of {} again",
            self.var,
            self.packages.join(", ")
        )
    }
}

/// A fingerprint file that [`BuildScriptEnv::add_fingerprint`] cannot read.
#[derive(Debug)]
pub enum FingerprintJsonError {
    /// The file is not JSON.
    Json(serde_json::Error),
    /// The JSON is not in the shape of Cargo's fingerprint.
    Shape(&'static str),
}

impl Display for FingerprintJsonError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Json(_) => f.write_str("the fingerprint is not JSON"),
            Self::Shape(problem) => write!(f, "the fingerprint has {problem}"),
        }
    }
}

impl Error for FingerprintJsonError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Json(source) => Some(source),
            Self::Shape(_) => None,
        }
    }
}

#[cfg(test)]
#[path = "tracked_env_tests.rs"]
mod tests;
