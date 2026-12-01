//! The lines of the report of `cargo offload doctor` and its exit code.

use std::fmt::{self, Display, Formatter};

/// How a check turned out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    Ok,
    /// A fact without a judgement, for example the free space.
    Info,
    /// The tool works, but something costs time or a feature.
    Warning,
    /// The tool cannot work as it should until the user fixes it.
    Error,
}

impl Mark {
    const fn label(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Info => "info",
            Self::Warning => "warning",
            Self::Error => "error",
        }
    }
}

/// One line of the report: the mark, what was checked, the finding, and a
/// hint how to fix it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Check {
    pub mark: Mark,
    pub subject: String,
    pub finding: String,
    pub fix: Option<String>,
}

impl Check {
    pub fn ok(subject: impl Into<String>, finding: impl Into<String>) -> Self {
        Self::new(Mark::Ok, subject, finding, None)
    }

    pub fn info(subject: impl Into<String>, finding: impl Into<String>) -> Self {
        Self::new(Mark::Info, subject, finding, None)
    }

    pub fn warning(
        subject: impl Into<String>,
        finding: impl Into<String>,
        fix: impl Into<String>,
    ) -> Self {
        Self::new(Mark::Warning, subject, finding, Some(fix.into()))
    }

    pub fn error(
        subject: impl Into<String>,
        finding: impl Into<String>,
        fix: impl Into<String>,
    ) -> Self {
        Self::new(Mark::Error, subject, finding, Some(fix.into()))
    }

    fn new(
        mark: Mark,
        subject: impl Into<String>,
        finding: impl Into<String>,
        fix: Option<String>,
    ) -> Self {
        Self {
            mark,
            subject: subject.into(),
            finding: finding.into(),
            fix,
        }
    }
}

impl Display for Check {
    /// `<mark> <subject>: <finding>`, then `; fix: <hint>` when the check
    /// has a hint, on one line.
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:<7} {}: {}",
            self.mark.label(),
            self.subject,
            self.finding
        )?;
        if let Some(fix) = &self.fix {
            write!(f, "; fix: {fix}")?;
        }
        Ok(())
    }
}

/// The exit code of a report: 1 when a check found an error, else 0.
/// Warnings keep 0.
pub fn exit_code(checks: &[Check]) -> u8 {
    u8::from(checks.iter().any(|check| check.mark == Mark::Error))
}

#[cfg(test)]
#[path = "report_tests.rs"]
mod tests;
