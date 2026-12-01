use super::*;

const HASH: &str = "de03debe275e1025";

fn profile(text: &str) -> ProfileDir {
    ProfileDir::parse(text).expect("valid profile folder")
}

#[test]
fn profile_folders_have_one_or_two_plain_names() {
    for valid in [
        "debug",
        "release",
        "check/debug",
        "x86_64-unknown-linux-gnu/debug",
        "rust-analyzer/debug",
    ] {
        assert!(ProfileDir::parse(valid).is_some(), "{valid}");
    }
    for invalid in [
        "",
        "/debug",
        "debug/",
        "a/b/c",
        "..",
        "../debug",
        ".hidden",
        "check/.x",
        "with space",
        "glob*",
        "debug\n",
    ] {
        assert!(ProfileDir::parse(invalid).is_none(), "{invalid:?}");
    }
}

#[test]
fn units_of_both_layouts_name_their_fingerprint_folder() {
    let cases = [
        (
            format!("debug/build/anyhow/{HASH}"),
            "debug",
            format!("debug/build/anyhow/{HASH}/fingerprint"),
        ),
        (
            format!("check/debug/build/proc-macro2/{HASH}"),
            "check/debug",
            format!("check/debug/build/proc-macro2/{HASH}/fingerprint"),
        ),
        (
            format!("debug/.fingerprint/anyhow-{HASH}"),
            "debug",
            format!("debug/.fingerprint/anyhow-{HASH}"),
        ),
        (
            format!("x86_64-unknown-linux-gnu/release/.fingerprint/cargo-offload-{HASH}"),
            "x86_64-unknown-linux-gnu/release",
            format!("x86_64-unknown-linux-gnu/release/.fingerprint/cargo-offload-{HASH}"),
        ),
    ];
    for (path, profile_dir, fingerprint) in cases {
        let unit = TargetUnit::parse(&path).expect("valid unit");
        assert_eq!(unit.profile(), &profile(profile_dir), "{path}");
        assert_eq!(unit.fingerprint_dir(), fingerprint, "{path}");
    }
}

/// The names of the older layout that belong to a unit are the names that
/// the rsync patterns `*-<hash>` and `*-<hash>.*` of its exclude rules
/// match.
#[test]
fn output_names_carry_the_hash_of_their_unit() {
    for (name, belongs) in [
        (format!("libanyhow-{HASH}.rlib"), true),
        (format!("anyhow-{HASH}.d"), true),
        (format!("anyhow-{HASH}"), true),
        (format!("build_script_build-{HASH}"), true),
        (format!("app-{HASH}.app.1a2b3c-cgu.0.rcgu.o"), true),
        (format!("app-{HASH}.long-type-123.txt"), true),
        (format!("app-{HASH}0"), false),
        (format!("app-{HASH}-x"), false),
        (format!("app{HASH}"), false),
        (format!("libanyhow-{HASH}x.rlib"), false),
    ] {
        assert_eq!(
            output_name_hashes(&name).any(|hash| hash == HASH),
            belongs,
            "{name}"
        );
    }
}

#[test]
fn invalid_unit_folders_are_rejected() {
    for invalid in [
        format!("build/anyhow/{HASH}"),
        format!("a/b/c/build/anyhow/{HASH}"),
        "debug/build/anyhow/NOTHEX".to_owned(),
        "debug/build/anyhow".to_owned(),
        format!("debug/deps/anyhow-{HASH}"),
        format!("debug/.fingerprint/-{HASH}"),
        "debug/.fingerprint/anyhow".to_owned(),
        format!("debug/build/../{HASH}"),
        format!("debug/build/.x/{HASH}"),
    ] {
        assert!(TargetUnit::parse(&invalid).is_none(), "{invalid}");
    }
}

#[test]
fn kept_units_come_first_and_cover_all_their_files() {
    let profiles = [profile("debug"), profile("check/debug")];
    let kept = [
        TargetUnit::parse(&format!("debug/build/anyhow/{HASH}")).expect("unit"),
        TargetUnit::parse(&format!("check/debug/.fingerprint/anyhow-{HASH}")).expect("unit"),
    ];
    let rules = CopySet::new(&profiles, &kept, DocFolder::Keep).rules();
    let lines: Vec<&str> = rules.lines().collect();
    let expected_head = [
        format!("- /debug/build/anyhow/{HASH}/"),
        format!("- /check/debug/.fingerprint/anyhow-{HASH}/"),
        format!("- /check/debug/deps/*-{HASH}"),
        format!("- /check/debug/deps/*-{HASH}.*"),
        format!("- /check/debug/build/*-{HASH}"),
        format!("- /check/debug/build/*-{HASH}.*"),
        format!("- /check/debug/examples/*-{HASH}"),
        format!("- /check/debug/examples/*-{HASH}.*"),
        "+ /check/".to_owned(),
        "+ /debug/".to_owned(),
    ];
    assert_eq!(lines[..expected_head.len()], expected_head);
    assert_eq!(lines.last(), Some(&"- *"));
}

/// `doc/` syncs only when a doc unit was written (D-040); `CACHEDIR.TAG`
/// always syncs.
#[test]
fn the_doc_folder_has_rules_only_when_it_syncs() {
    let profiles = [profile("debug")];
    let doc_rules = ["- /doc/.*", "+ /doc/***"];
    let synced = CopySet::new(&profiles, &[], DocFolder::Sync).rules();
    let kept = CopySet::new(&profiles, &[], DocFolder::Keep).rules();
    for rule in doc_rules {
        assert!(synced.lines().any(|line| line == rule), "{synced}");
        assert!(!kept.contains("/doc/"), "{kept}");
    }
    for rules in [&synced, &kept] {
        assert!(rules.lines().any(|line| line == "+ /CACHEDIR.TAG"));
        assert_eq!(rules.lines().last(), Some("- *"));
    }
}
