use super::*;

fn time(text: &str) -> RemoteTime {
    RemoteTime::parse(text).expect("valid time")
}

fn unit(hash: &str) -> TargetUnit {
    TargetUnit::parse(&format!("debug/build/app/{hash}")).expect("valid unit")
}

fn marker(call: u64, started: &str) -> CallMarker {
    CallMarker::new(CallTime::from_nanos(call), time(started))
}

fn calls(written: &[WrittenUnit]) -> Vec<(TargetUnit, u64)> {
    written
        .iter()
        .map(|written| (written.unit().clone(), written.call().as_nanos()))
        .collect()
}

const A: &str = "aaaaaaaaaaaaaaaa";
const B: &str = "bbbbbbbbbbbbbbbb";
const C: &str = "cccccccccccccccc";

#[test]
fn units_of_several_unsynced_calls_get_the_time_of_their_own_call() {
    // Three calls since the last finished sync; their markers come in any
    // order.
    let markers = [
        marker(3_000, "300"),
        marker(1_000, "100"),
        marker(2_000, "200"),
    ];
    let fingerprints = [
        (unit(A), time("150")),
        (unit(B), time("250.5")),
        (unit(B), time("210")),
        (unit(C), time("310")),
    ];
    assert_eq!(
        calls(&unit_call_times(&markers, &fingerprints)),
        [(unit(A), 1_000), (unit(B), 2_000), (unit(C), 3_000)]
    );
}

#[test]
fn the_newest_fingerprint_file_decides() {
    let markers = [marker(1_000, "100"), marker(2_000, "200")];
    let fingerprints = [(unit(A), time("150")), (unit(A), time("201"))];
    assert_eq!(
        calls(&unit_call_times(&markers, &fingerprints)),
        [(unit(A), 2_000)]
    );
}

#[test]
fn a_unit_older_than_all_markers_belongs_to_no_call() {
    let markers = [marker(1_000, "100")];
    let fingerprints = [(unit(A), time("99.999999999"))];
    assert!(unit_call_times(&markers, &fingerprints).is_empty());
    assert!(unit_call_times(&[], &[(unit(A), time("100"))]).is_empty());
}

#[test]
fn a_unit_at_the_time_of_a_marker_belongs_to_that_call() {
    let markers = [marker(1_000, "100"), marker(2_000, "200.000000001")];
    let fingerprints = [(unit(A), time("100")), (unit(B), time("200.0000000010"))];
    assert_eq!(
        calls(&unit_call_times(&markers, &fingerprints)),
        [(unit(A), 1_000), (unit(B), 2_000)]
    );
}

#[test]
fn remote_times_parse_with_nanosecond_precision() {
    assert_eq!(
        RemoteTime::parse("12.0000000019"),
        Some(RemoteTime { secs: 12, nanos: 1 })
    );
    assert_eq!(
        RemoteTime::parse("12"),
        Some(RemoteTime { secs: 12, nanos: 0 })
    );
    for invalid in ["", ".5", "1.2.3", "1e9", "+1", "1. 2"] {
        assert_eq!(RemoteTime::parse(invalid), None, "{invalid:?}");
    }
    for invalid in ["", "-1", "1.5", "18446744073709551616"] {
        assert_eq!(CallTime::parse(invalid), None, "{invalid:?}");
    }
}
