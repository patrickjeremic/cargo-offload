use super::*;

fn parse(current: &str, args: &[&str]) -> TargetArgs {
    TargetArgs::parse(current, args.iter().copied()).expect("no NUL byte")
}

fn metadata(args: &TargetArgs) -> Vec<&str> {
    args.metadata_args().iter().map(ShellWord::as_str).collect()
}

#[test]
fn each_form_of_the_metadata_options_is_forwarded_in_order() {
    let args = parse(
        "",
        &[
            "build",
            "--manifest-path",
            "crates/app/Cargo.toml",
            "--config",
            "build.jobs=2",
            "-p",
            "app",
            "--config=profile.dev.debug=0",
            "-Z",
            "unstable-options",
            "-Zbuild-std",
            "--manifest-path=other/Cargo.toml",
            "--release",
        ],
    );
    assert_eq!(
        metadata(&args),
        [
            "'--manifest-path'",
            "'crates/app/Cargo.toml'",
            "'--config'",
            "'build.jobs=2'",
            "'--config=profile.dev.debug=0'",
            "'-Z'",
            "'unstable-options'",
            "'-Zbuild-std'",
            "'--manifest-path=other/Cargo.toml'",
        ]
    );
    assert_eq!(args.target_dir(), None);
}

#[test]
fn repeated_config_options_all_count() {
    let args = parse(
        "",
        &[
            "check",
            "--config",
            "a=1",
            "--config=b=2",
            "--config",
            "c=3",
        ],
    );
    assert_eq!(
        metadata(&args),
        [
            "'--config'",
            "'a=1'",
            "'--config=b=2'",
            "'--config'",
            "'c=3'"
        ]
    );
}

#[test]
fn arguments_after_the_first_double_dash_are_ignored() {
    let args = parse(
        "",
        &[
            "run",
            "--config",
            "a=1",
            "--",
            "--config",
            "b=2",
            "--target-dir",
            "out",
            "-Zx",
        ],
    );
    assert_eq!(metadata(&args), ["'--config'", "'a=1'"]);
    assert_eq!(args.target_dir(), None);
}

#[test]
fn the_target_dir_is_relative_to_the_folder_of_the_call_and_the_last_counts() {
    assert_eq!(
        parse("", &["build", "--target-dir", "out"]).target_dir(),
        Some("out")
    );
    assert_eq!(
        parse("crates/app", &["build", "--target-dir=../out"]).target_dir(),
        Some("crates/app/../out")
    );
    assert_eq!(
        parse("crates/app", &["build", "--target-dir", "/abs/out"]).target_dir(),
        Some("/abs/out")
    );
    let twice = parse("", &["build", "--target-dir", "a", "--target-dir=b"]);
    assert_eq!(twice.target_dir(), Some("b"));
    assert!(
        metadata(&twice).is_empty(),
        "`cargo metadata` has no --target-dir"
    );
}

#[test]
fn an_option_without_its_value_and_similar_names_are_left_out() {
    let args = parse(
        "",
        &["build", "--configx", "--target-directory=x", "--config"],
    );
    assert!(metadata(&args).is_empty());
    assert_eq!(args.target_dir(), None);
    assert_eq!(parse("", &["build", "--target-dir"]).target_dir(), None);
}

#[test]
fn a_nul_byte_is_refused() {
    assert_eq!(
        TargetArgs::parse("", ["build", "--config", "a=\0"]),
        Err(QuoteError::Nul)
    );
    assert_eq!(
        TargetArgs::parse("", ["build", "--target-dir", "\0"]),
        Err(QuoteError::Nul)
    );
}
