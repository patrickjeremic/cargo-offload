use super::*;
use crate::paths::NamespaceRefusal;

/// Every status line: `ready` without and with each path method, and each
/// repair.
fn all() -> Vec<Status> {
    let mut all = vec![
        Status::Ready(None),
        Status::Ready(Some(PathMethod::Namespace)),
    ];
    for refusal in NamespaceRefusal::ALL {
        all.push(Status::Ready(Some(PathMethod::Direct(refusal))));
        all.push(Status::Ready(Some(PathMethod::Unmirrored(refusal))));
    }
    all.extend(Repair::ALL.map(Status::Repair));
    all
}

#[test]
fn parses_each_status_line() {
    for status in all() {
        let line = format!("{status}\n");
        assert_eq!(Status::parse(line.as_bytes()), Ok(status), "{line:?}");
        assert!(line.len() <= Status::MAX_LINE_LEN, "{line:?}");
    }
}

#[test]
fn path_method_lines_name_the_method_and_the_reason() {
    for (line, expected) in [
        ("cargo-offload ready namespace\n", PathMethod::Namespace),
        (
            "cargo-offload ready direct userns\n",
            PathMethod::Direct(NamespaceRefusal::UserNamespace),
        ),
        (
            "cargo-offload ready none mount\n",
            PathMethod::Unmirrored(NamespaceRefusal::Mount),
        ),
        (
            "cargo-offload ready direct map-user\n",
            PathMethod::Direct(NamespaceRefusal::MapUser),
        ),
        (
            "cargo-offload ready none nested-paths\n",
            PathMethod::Unmirrored(NamespaceRefusal::NestedPaths),
        ),
    ] {
        assert_eq!(
            Status::parse(line.as_bytes()),
            Ok(Status::Ready(Some(expected))),
            "{line:?}"
        );
    }
}

#[test]
fn rejects_every_other_first_line() {
    let lines: [&[u8]; 16] = [
        b"cargo-offload ready",
        b"cargo-offload ready \n",
        b"cargo-offload ready\r\n",
        b" cargo-offload ready\n",
        b"cargo-offload readyx\n",
        b"cargo-offload\n",
        b"cargo-offload stale\n",
        b"\n",
        b"Last login: today\n",
        b"cargo-offload ready namespace userns\n",
        b"cargo-offload ready direct\n",
        b"cargo-offload ready none \n",
        b"cargo-offload ready none  mount\n",
        b"cargo-offload ready direct unknown\n",
        b"cargo-offload ready other mount\n",
        b"cargo-offload ready namespace\r\n",
    ];
    for line in lines {
        assert_eq!(
            Status::parse(line),
            Err(StatusError::Unknown(line.to_vec())),
            "{:?}",
            String::from_utf8_lossy(line)
        );
    }
}

#[test]
fn empty_output_has_no_status() {
    assert_eq!(Status::parse(b""), Err(StatusError::Missing));
}
