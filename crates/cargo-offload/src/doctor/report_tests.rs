use super::*;

#[test]
fn each_check_is_one_line_with_its_mark_and_fix() {
    assert_eq!(
        Check::ok("remote git", "git version 2.47.1").to_string(),
        "ok      remote git: git version 2.47.1"
    );
    assert_eq!(
        Check::error("remote rsync", "missing on h", "install rsync on h").to_string(),
        "error   remote rsync: missing on h; fix: install rsync on h"
    );
    assert_eq!(
        Check::warning("agent", "differs", "keep it").to_string(),
        "warning agent: differs; fix: keep it"
    );
}

#[test]
fn only_an_error_fails_the_report() {
    let ok = Check::ok("a", "b");
    let warning = Check::warning("a", "b", "c");
    let info = Check::info("a", "b");
    assert_eq!(exit_code(&[ok.clone(), warning.clone(), info]), 0);
    assert_eq!(exit_code(&[ok, Check::error("a", "b", "c"), warning]), 1);
    assert_eq!(exit_code(&[]), 0);
}
