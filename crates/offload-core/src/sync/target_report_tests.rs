use super::*;

const UNIT: &str = "debug/build/anyhow/de03debe275e1025";

#[test]
fn a_complete_report_parses() {
    let text = format!(
        "rsync no\ntarget target\ncall 2000 200\ncall 1000 100\nprofile debug\n\
         profile check/debug\nunit {UNIT} 150\nunit {UNIT} 120\nend\n"
    );
    let report = TargetReport::parse(text.as_bytes()).expect("valid report");
    assert_eq!(report.rsync(), RemoteRsync::Missing);
    assert_eq!(report.target(), &CargoTarget::Worktree("target".to_owned()));
    assert_eq!(
        report.profiles(),
        [
            ProfileDir::parse("debug").expect("profile"),
            ProfileDir::parse("check/debug").expect("profile"),
        ]
    );
    let written = report.written();
    assert_eq!(written.len(), 1);
    assert_eq!(written[0].unit(), &TargetUnit::parse(UNIT).expect("unit"));
    assert_eq!(written[0].call(), CallTime::from_nanos(1000));
}

/// `doc/` syncs only when a doc unit belongs to a call since the last
/// finished sync (D-040). A doc line counts as a fingerprint of its unit.
#[test]
fn a_written_doc_unit_syncs_the_doc_folder() {
    const DOC: &str = "debug/.fingerprint/app-1111111111111111";
    for (doc_time, expected) in [("150", DocFolder::Sync), ("50", DocFolder::Keep)] {
        let text = format!(
            "rsync yes\ntarget target\ncall 1000 100\nprofile debug\nunit {UNIT} 150\n\
             doc {DOC} {doc_time}\nend\n"
        );
        let report = TargetReport::parse(text.as_bytes()).expect("valid report");
        assert_eq!(report.docs(), expected, "doc unit at {doc_time}");
        let doc_written = report
            .written()
            .iter()
            .any(|written| written.unit().fingerprint_dir() == DOC);
        assert_eq!(doc_written, expected == DocFolder::Sync);
    }
    let without = TargetReport::parse(
        format!("rsync yes\ntarget target\ncall 1000 100\nprofile debug\nunit {UNIT} 150\nend\n")
            .as_bytes(),
    )
    .expect("valid report");
    assert_eq!(without.docs(), DocFolder::Keep);
}

#[test]
fn a_report_without_profiles_is_valid() {
    let report =
        TargetReport::parse(b"rsync yes\ntarget target\ncall 1 1\nend\n").expect("valid report");
    assert!(report.profiles().is_empty());
    assert!(report.written().is_empty());
}

/// A `settled` line names the call of its unit, whatever the times of the
/// other lines; its call must have a marker in the report.
#[test]
fn a_settled_unit_keeps_the_call_of_its_record() {
    const DOC: &str = "debug/build/app/1111111111111111";
    let text = format!(
        "rsync yes\ntarget target\ncall 1000 100\ncall 2000 200\nprofile debug\n\
         settled {UNIT} 1000\nsettled-doc {DOC} 2000\nend\n"
    );
    let report = TargetReport::parse(text.as_bytes()).expect("valid report");
    let written: Vec<(&str, u64)> = report
        .written()
        .iter()
        .map(|written| (written.unit().package(), written.call().as_nanos()))
        .collect();
    assert_eq!(written, [("anyhow", 1000), ("app", 2000)]);
    assert_eq!(report.docs(), DocFolder::Sync);
    let unknown = format!(
        "rsync yes\ntarget target\ncall 1000 100\nprofile debug\nsettled {UNIT} 3000\nend\n"
    );
    assert!(
        TargetReport::parse(unknown.as_bytes()).is_err(),
        "no marker of call 3000"
    );
}

/// The `file` lines form the manifest (D-019); one that does not parse
/// fails the report like any other line.
#[test]
fn the_file_lines_form_the_manifest() {
    let hash = "ab".repeat(32);
    let text = format!("rsync yes\ntarget target\nfile {hash} 3 1.5 debug/my app\nend\n");
    let report = TargetReport::parse(text.as_bytes()).expect("valid report");
    let paths: Vec<&str> = report.manifest().iter().map(ManifestFile::path).collect();
    assert_eq!(paths, ["debug/my app"]);
    let outside = format!("rsync yes\ntarget target\nfile {hash} 3 1.5 ../app\nend\n");
    assert!(TargetReport::parse(outside.as_bytes()).is_err());
}

/// Cargo writes its folder without resolving `.` and `..`; the folder is
/// in the worktree when the names resolve below it (D-040).
#[test]
fn the_target_folder_resolves_by_its_names() {
    for (line, expected) in [
        (
            "target sub/./target",
            CargoTarget::Worktree("sub/target".to_owned()),
        ),
        (
            "target sub//../target",
            CargoTarget::Worktree("target".to_owned()),
        ),
        (
            "target ../target",
            CargoTarget::Outside("../target".to_owned()),
        ),
        ("target sub/..", CargoTarget::Outside("sub/..".to_owned())),
        (
            "target-outside /elsewhere/my target",
            CargoTarget::Outside("/elsewhere/my target".to_owned()),
        ),
    ] {
        let report = TargetReport::parse(format!("rsync yes\n{line}\nend\n").as_bytes())
            .expect("valid report");
        assert_eq!(report.target(), &expected, "{line}");
    }
}

/// Without a folder, the output of `cargo metadata` is the error.
#[test]
fn a_report_without_a_target_folder_carries_the_metadata_error() {
    let report = TargetReport::parse(
        b"rsync yes\nmetadata-error error: no Cargo.toml\nmetadata-error \ncall 1 1\nend\n",
    )
    .expect("valid report");
    assert_eq!(
        report.target(),
        &CargoTarget::Unknown("error: no Cargo.toml\n\n".to_owned())
    );
    let repeated = TargetReport::parse(b"rsync yes\nmetadata-repeated\nend\n")
        .expect("a repeated metadata error");
    assert_eq!(repeated.target(), &CargoTarget::Repeated);
}

#[test]
fn invalid_reports_are_errors() {
    let unit_first = format!("rsync yes\nunit {UNIT} 1\nend\n");
    let unit_without_time = format!("rsync yes\nprofile debug\nunit {UNIT}\nend\n");
    let cases: [(&[u8], TargetReportError); 11] = [
        (b"rsync yes\nprofile debug\n", TargetReportError::Incomplete),
        (b"", TargetReportError::Incomplete),
        (b"\xff\nend\n", TargetReportError::NotUtf8),
        (
            b"profile debug\nend\n",
            TargetReportError::line("profile debug"),
        ),
        (
            b"rsync yes\nprofile ../x\nend\n",
            TargetReportError::line("profile ../x"),
        ),
        (
            b"rsync yes\ncall x 1\nend\n",
            TargetReportError::line("call x 1"),
        ),
        (
            unit_first.as_bytes(),
            TargetReportError::line(&format!("unit {UNIT} 1")),
        ),
        (
            unit_without_time.as_bytes(),
            TargetReportError::line(&format!("unit {UNIT}")),
        ),
        (
            b"rsync yes\ntarget a\ntarget-outside /b\nend\n",
            TargetReportError::line("target-outside /b"),
        ),
        (
            b"rsync yes\nmetadata-error e\ntarget a\nend\n",
            TargetReportError::line("target a"),
        ),
        (
            b"rsync yes\ntarget a\\\"b\nend\n",
            TargetReportError::EscapedPath("a\\\"b".to_owned()),
        ),
    ];
    for (bytes, expected) in cases {
        assert_eq!(
            TargetReport::parse(bytes),
            Err(expected),
            "{}",
            String::from_utf8_lossy(bytes)
        );
    }
}

#[test]
fn the_marker_holds_the_random_value_in_hexadecimal() {
    let mut nonce = [0; MARKER_NONCE_LEN];
    nonce[0] = 0x01;
    nonce[MARKER_NONCE_LEN - 1] = 0xfe;
    let marker = ReportMarker::new(nonce);
    assert_eq!(
        marker.as_bytes(),
        b"\x1ecargo-offload target 010000000000000000000000000000fe\n"
    );
}
