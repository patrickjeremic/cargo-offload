use super::*;

#[test]
fn parses_each_status_line() {
    for status in Status::ALL {
        let line = format!("{}\n", status.line());
        assert_eq!(Status::parse(line.as_bytes()), Ok(status), "{line:?}");
        assert!(line.len() <= Status::MAX_LINE_LEN, "{line:?}");
    }
}

#[test]
fn rejects_every_other_first_line() {
    let lines: [&[u8]; 9] = [
        b"cargo-offload ready",
        b"cargo-offload ready \n",
        b"cargo-offload ready\r\n",
        b" cargo-offload ready\n",
        b"cargo-offload readyx\n",
        b"cargo-offload\n",
        b"cargo-offload stale\n",
        b"\n",
        b"Last login: today\n",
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
