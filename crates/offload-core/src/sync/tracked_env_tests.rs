use super::*;

/// The fingerprint of a build-script run that Cargo 1.100 wrote in the
/// build-dir layout, with `OFFLOAD_FIXTURE_SET='a "quoted" value'` and
/// `OFFLOAD_FIXTURE_UNSET` unset; the build script printed
/// `cargo:rerun-if-changed=build.rs` and both `rerun-if-env-changed` lines.
/// Only its `rustflags`, which named a store path of the linker, are
/// emptied.
const BUILD_DIR_JSON: &str = r#"{"rustc":2642861616376027855,"features":"","declared_features":"","target":0,"profile":0,"path":0,"deps":[[12780714327269809236,"build_script_build",false,14593071201041481466]],"local":[{"RerunIfChanged":{"output":"debug/build/envfix/a31b5d27837f82ed/run/stdout","paths":["build.rs"]}},{"RerunIfEnvChanged":{"var":"OFFLOAD_FIXTURE_SET","val":"a \"quoted\" value"}},{"RerunIfEnvChanged":{"var":"OFFLOAD_FIXTURE_UNSET","val":null}}],"rustflags":[],"config":0,"compile_kind":0}"#;

/// The same fingerprint in the older layout, where the output of the run
/// lies in `build/<package>-<hash>/`.
const OLDER_JSON: &str = r#"{"rustc":2642861616376027855,"features":"","declared_features":"","target":0,"profile":0,"path":0,"deps":[[12780714327269809236,"build_script_build",false,14593071201041481466]],"local":[{"RerunIfChanged":{"output":"debug/build/oldfix-a31b5d27837f82ed/output","paths":["build.rs"]}},{"RerunIfEnvChanged":{"var":"OFFLOAD_FIXTURE_SET","val":"a \"quoted\" value"}},{"RerunIfEnvChanged":{"var":"OFFLOAD_FIXTURE_UNSET","val":null}}],"rustflags":[],"config":0,"compile_kind":0}"#;

fn unit(path: &str) -> TargetUnit {
    TargetUnit::parse(path).expect("valid unit")
}

fn both_layouts() -> BuildScriptEnv {
    let mut env = BuildScriptEnv::default();
    env.add_fingerprint(&unit("debug/build/envfix/a31b5d27837f82ed"), BUILD_DIR_JSON)
        .expect("build-dir layout");
    env.add_fingerprint(
        &unit("debug/.fingerprint/oldfix-a31b5d27837f82ed"),
        OLDER_JSON,
    )
    .expect("older layout");
    env
}

fn summary(differences: &[EnvDifference]) -> Vec<(&str, Vec<&str>)> {
    differences
        .iter()
        .map(|difference| {
            (
                difference.var(),
                difference.packages().iter().map(String::as_str).collect(),
            )
        })
        .collect()
}

#[test]
fn equal_values_give_no_difference() {
    let env = both_layouts();
    let differences = env.differences(|var| match var {
        "OFFLOAD_FIXTURE_SET" => Some("a \"quoted\" value".to_owned()),
        _ => None,
    });
    assert_eq!(differences, []);
}

#[test]
fn a_different_value_and_a_one_sided_unset_differ_in_both_layouts() {
    let env = both_layouts();
    let differences = env.differences(|var| match var {
        "OFFLOAD_FIXTURE_SET" => Some("another value".to_owned()),
        "OFFLOAD_FIXTURE_UNSET" => Some(String::new()),
        _ => None,
    });
    assert_eq!(
        summary(&differences),
        [
            ("OFFLOAD_FIXTURE_SET", vec!["envfix", "oldfix"]),
            ("OFFLOAD_FIXTURE_UNSET", vec!["envfix", "oldfix"]),
        ]
    );
    let unset_locally = env.differences(|_| None);
    assert_eq!(
        summary(&unset_locally),
        [("OFFLOAD_FIXTURE_SET", vec!["envfix", "oldfix"])]
    );
}

#[test]
fn the_line_names_the_variable_and_the_crates_but_no_value() {
    let line = both_layouts().differences(|_| Some("local secret".to_owned()))[0].to_string();
    assert_eq!(
        line,
        "`OFFLOAD_FIXTURE_SET` differs between the remote host and this environment, so local \
         Cargo runs the build scripts of envfix, oldfix again"
    );
    assert!(!line.contains("quoted") && !line.contains("secret"));
}

#[test]
fn a_fingerprint_without_tracked_variables_adds_nothing() {
    let mut env = BuildScriptEnv::default();
    env.add_fingerprint(
        &unit("debug/build/app/1111111111111111"),
        r#"{"local":[{"CheckDepInfo":{"dep_info":"x.d","checksum":false}}]}"#,
    )
    .expect("valid fingerprint");
    assert_eq!(env.differences(|_| Some("set".to_owned())), []);
}

#[test]
fn a_broken_fingerprint_is_an_error_and_adds_nothing() {
    let mut env = BuildScriptEnv::default();
    let app = unit("debug/build/app/1111111111111111");
    for broken in [
        "not json",
        r#"{"rustc":1}"#,
        r#"{"local":[{"RerunIfEnvChanged":{"var":"FIRST","val":null}},{"RerunIfEnvChanged":{"var":"X","val":1}}]}"#,
        r#"{"local":[{"RerunIfEnvChanged":{"val":null}}]}"#,
    ] {
        assert!(env.add_fingerprint(&app, broken).is_err(), "{broken}");
    }
    assert_eq!(env.differences(|_| Some("set".to_owned())), []);
}

#[test]
fn only_the_json_fingerprints_of_build_script_runs_are_read() {
    for (name, expected) in [
        ("run-build-script-build-script-build.json", true),
        ("run-build-script-build-script-build", false),
        ("build-script-build-script-build.json", false),
        ("lib-envfix.json", false),
        ("dep-run-build-script-build-script-build", false),
    ] {
        assert_eq!(
            BuildScriptEnv::is_fingerprint_file(name),
            expected,
            "{name}"
        );
    }
}
