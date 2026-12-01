use tempfile::TempDir;

use super::*;
use crate::doctor::checks::project_checks;

/// A git that answers as outside a repository: it prints git's error on
/// standard error and exits with 128. First it records in `record` of its
/// folder whether its standard error is `/dev/null`.
fn outside_git() -> Command {
    let mut command = Command::new("sh");
    command
        .arg("-c")
        .arg(
            "if [ /dev/stderr -ef /dev/null ]; then echo silent; else echo loud; fi >record\n\
             echo 'fatal: not a git repository (or any of the parent directories): .git' >&2\n\
             exit 128",
        )
        .arg("git");
    command
}

#[test]
fn outside_a_repository_git_prints_nothing_and_the_report_says_so() {
    let dir = TempDir::new().expect("temp dir");
    assert!(repository(dir.path(), outside_git).is_none());
    assert_eq!(
        fs::read_to_string(dir.path().join("record")).expect("record"),
        "silent\n",
        "git's error must not reach the standard error of doctor"
    );
    let lines: Vec<String> = project_checks(&Project::Outside)
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(
        lines,
        ["info    project: not in a git repository; the project checks are skipped"]
    );
}
