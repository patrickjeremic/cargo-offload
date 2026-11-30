use std::convert::Infallible;

use super::*;

fn parse(current: &str, args: &[&str]) -> TargetArgs {
    TargetArgs::parse(current, args.iter().copied()).expect("no NUL byte")
}

fn metadata(args: &TargetArgs) -> Vec<&str> {
    args.metadata_args().iter().map(String::as_str).collect()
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
            "--manifest-path",
            "crates/app/Cargo.toml",
            "--config",
            "build.jobs=2",
            "--config=profile.dev.debug=0",
            "-Z",
            "unstable-options",
            "-Zbuild-std",
            "--manifest-path=other/Cargo.toml",
        ]
    );
    assert_eq!(args.target_dir(), None);
    // Another manifest gets the same options without `--manifest-path`.
    assert_eq!(
        args.config_args(),
        [
            "--config",
            "build.jobs=2",
            "--config=profile.dev.debug=0",
            "-Z",
            "unstable-options",
            "-Zbuild-std",
        ]
    );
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
        ["--config", "a=1", "--config=b=2", "--config", "c=3"]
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
    assert_eq!(metadata(&args), ["--config", "a=1"]);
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

const MBX: LaneEnv = LaneEnv {
    mbx: true,
    target_dir: false,
    build_dir: false,
};

const ON: MbxTargetSettings = MbxTargetSettings {
    views: true,
    lanes: true,
};

fn roots(json: &str) -> CargoRoots {
    CargoRoots::parse(json.as_bytes()).expect("metadata")
}

/// Cargo's answer for the workspace `/w` with its default folders.
fn default_roots() -> CargoRoots {
    roots(r#"{"workspace_root":"/w","target_directory":"/w/target","build_directory":"/w/target"}"#)
}

/// The lane of `candidate` for a call in `current` of the worktree `/w`.
fn lane_dir(candidate: LaneCandidate, roots: &CargoRoots, current: &str) -> Option<String> {
    candidate
        .lane(
            ON,
            || Ok::<_, Infallible>(roots.clone()),
            Path::new("/w"),
            Path::new(current),
        )
        .unwrap_or_else(|never| match never {})
        .map(|lane| lane.dir().to_owned())
}

fn lane(args: &[&str]) -> Option<CheckLane> {
    LaneCandidate::find(args, MBX)?
        .lane(
            ON,
            || Ok::<_, Infallible>(default_roots()),
            Path::new("/w"),
            Path::new("/w"),
        )
        .unwrap_or_else(|never| match never {})
}

#[test]
fn check_clippy_and_the_built_in_alias_c_take_the_lane_after_global_options() {
    for subcommand in ["check", "clippy", "c"] {
        let args = [
            "-v",
            "--color",
            "always",
            "--config",
            "build.jobs=2",
            "-Z",
            "unstable-options",
            subcommand,
            "-p",
            "app",
            "--",
            "-D",
            "warnings",
        ];
        let lane = lane(&args).expect("a check in the lane");
        let os: Vec<OsString> = args.iter().map(OsString::from).collect();
        let inserted = lane.insert(&os);
        assert_eq!(inserted[..8], os[..8]);
        assert_eq!(inserted[8..10], ["--target-dir", "target/check"]);
        assert_eq!(inserted[10..], os[8..]);
    }
}

#[test]
fn other_subcommands_and_user_aliases_keep_the_target() {
    for subcommand in ["build", "test", "nextest", "doc", "chk", "run"] {
        assert_eq!(lane(&[subcommand]), None, "{subcommand}");
    }
    assert_eq!(lane(&["--", "check"]), None, "no subcommand");
    assert_eq!(lane(&["-v"]), None, "no subcommand");
}

#[test]
fn the_lane_needs_mbx_and_no_target_or_build_folder_from_the_environment() {
    let without = |env: LaneEnv| LaneCandidate::find(&["check"], env);
    assert!(without(MBX).is_some());
    let no_mbx = LaneEnv { mbx: false, ..MBX };
    let target_dir = LaneEnv {
        target_dir: true,
        ..MBX
    };
    let build_dir = LaneEnv {
        build_dir: true,
        ..MBX
    };
    for env in [no_mbx, target_dir, build_dir] {
        assert_eq!(without(env), None, "{env:?}");
    }
}

#[test]
fn arguments_that_name_a_folder_or_its_configuration_keep_the_target() {
    let moved: [&[&str]; 11] = [
        &["check", "--target-dir", "out"],
        &["check", "--target-dir=out"],
        &["--config", "build.target-dir=\"out\"", "check"],
        &["check", "--config=build.build-dir=\"b\""],
        &["check", "--config", "build.build-dir=\"b\""],
        &["check", "--config", " include = \"x.toml\""],
        &["check", "--config", "extra.toml"],
        &["-C", "crates/app", "check"],
        &["-Ccrates/app", "check"],
        &["--directory", "crates/app", "check"],
        &["check", "--directory=crates/app"],
    ];
    for args in moved {
        assert_eq!(lane(args), None, "{args:?}");
    }
    assert!(
        lane(&["clippy", "--", "--target-dir", "x", "--config", "a"]).is_some(),
        "arguments after `--` are not Cargo's"
    );
}

#[test]
fn the_lane_needs_its_settings_and_the_default_target_without_a_build_folder() {
    let candidate = LaneCandidate::find(&["check"], MBX).expect("candidate");
    let at = |roots: &CargoRoots| lane_dir(candidate, roots, "/w");
    assert_eq!(at(&default_roots()).as_deref(), Some("target/check"));
    let views_off = MbxTargetSettings { views: false, ..ON };
    let lanes_off = MbxTargetSettings { lanes: false, ..ON };
    for settings in [views_off, lanes_off] {
        assert_eq!(
            candidate.lane(
                settings,
                || Err("Cargo asked"),
                Path::new("/w"),
                Path::new("/w")
            ),
            Ok(None),
            "{settings:?}: mbx gives no lane, and Cargo is not asked"
        );
    }
    let moved = roots(r#"{"workspace_root":"/w","target_directory":"/w/out"}"#);
    assert_eq!(at(&moved), None, "another target folder");
    let build = roots(
        r#"{"workspace_root":"/w","target_directory":"/w/target","build_directory":"/w/build"}"#,
    );
    assert_eq!(at(&build), None, "a separate build folder");
    let old_cargo = roots(r#"{"workspace_root":"/w","target_directory":"/w/target"}"#);
    assert_eq!(at(&old_cargo).as_deref(), Some("target/check"));
    assert_eq!(
        candidate.lane(ON, || Err("no metadata"), Path::new("/w"), Path::new("/w")),
        Err("no metadata")
    );
}

#[test]
fn the_lane_counts_from_the_folder_of_the_call_inside_the_worktree() {
    let candidate = LaneCandidate::find(&["clippy"], MBX).expect("candidate");
    let sub = roots(
        r#"{"workspace_root":"/w/sub","target_directory":"/w/sub/target","build_directory":"/w/sub/target"}"#,
    );
    assert_eq!(
        lane_dir(candidate, &sub, "/w").as_deref(),
        Some("sub/target/check")
    );
    assert_eq!(
        lane_dir(candidate, &sub, "/w/sub/crates/a").as_deref(),
        Some("../../../sub/target/check")
    );
    let outside = roots(
        r#"{"workspace_root":"/elsewhere","target_directory":"/elsewhere/target","build_directory":"/elsewhere/target"}"#,
    );
    assert_eq!(
        lane_dir(candidate, &outside, "/w"),
        None,
        "a workspace outside the worktree"
    );
}

#[test]
fn metadata_without_json_or_folders_is_an_error() {
    assert!(matches!(
        CargoRoots::parse(b"error: no Cargo.toml"),
        Err(CargoRootsError::Json(_))
    ));
    assert!(matches!(
        CargoRoots::parse(br#"{"workspace_root":"/w"}"#),
        Err(CargoRootsError::Shape("no string `target_directory`"))
    ));
    assert!(matches!(
        CargoRoots::parse(br#"{"target_directory":"/w/target"}"#),
        Err(CargoRootsError::Shape("no string `workspace_root`"))
    ));
}
