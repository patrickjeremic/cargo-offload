use super::*;

const SHA1: &str = "21e9ae40bd8a8a983fd858d9a253887f37d219e0";
const OTHER: &str = "8c0fa1fb714f871705960b82b588a39cc75e2693";

fn commit(text: &str) -> CommitId {
    CommitId::parse(text).expect("valid test ID")
}

#[test]
fn commit_id_accepts_sha1_and_sha256_names() {
    let sha256 = "a".repeat(64);
    for text in [SHA1, sha256.as_str()] {
        assert_eq!(CommitId::parse(text).map(|id| id.0), Ok(text.to_owned()));
    }
}

#[test]
fn commit_id_rejects_everything_else() {
    let upper = SHA1.to_uppercase();
    let short = &SHA1[..39];
    let long = format!("{SHA1}0");
    let newline = format!("{SHA1}\n");
    let option = format!("--{}", &SHA1[2..]);
    for text in [
        "",
        short,
        &long,
        &upper,
        &newline,
        &option,
        "HEAD",
        &"g".repeat(40),
    ] {
        assert_eq!(
            CommitId::parse(text),
            Err(CommitIdError(text.to_owned())),
            "{text:?}"
        );
    }
}

#[test]
fn plan_sorts_and_dedups_the_assumed_snapshots() {
    let plan = SyncPlan::new(commit(SHA1), [commit(OTHER), commit(SHA1), commit(OTHER)]);
    assert_eq!(plan.assumed(), [commit(SHA1), commit(OTHER)]);
    assert!(
        !plan.needs_pack(),
        "the remote host has an assumed snapshot"
    );
    assert!(SyncPlan::new(commit(SHA1), [commit(OTHER)]).needs_pack());
    assert!(SyncPlan::new(commit(SHA1), []).needs_pack());
}
