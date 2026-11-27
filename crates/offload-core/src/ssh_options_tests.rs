use super::*;

fn options() -> SshOptions {
    SshOptions::new(ControlDir::new(Path::new("/run/user/1000/cargo-offload")).expect("valid"))
}

const SHARED: [&str; 12] = [
    "-o",
    "ControlMaster=auto",
    "-o",
    "ControlPath=/run/user/1000/cargo-offload/%C",
    "-o",
    "ControlPersist=3600",
    "-o",
    "ConnectTimeout=30",
    "-o",
    "ServerAliveInterval=15",
    "-o",
    "ServerAliveCountMax=4",
];

#[test]
fn each_call_kind_sets_its_agent_forwarding() {
    let cases: [(SshCall, &[&str]); 4] = [
        (SshCall::Cargo, &["-T", "-A"]),
        (SshCall::Transfer, &["-o", "ForwardAgent=no"]),
        (SshCall::OpenMaster, &["-f", "-N", "-o", "ForwardAgent=yes"]),
        (SshCall::CheckMaster, &["-O", "check"]),
    ];
    for (call, own) in cases {
        let expected: Vec<&str> = SHARED
            .iter()
            .chain(own)
            .chain(&["--", "box"])
            .copied()
            .collect();
        assert_eq!(options().args(call, "box"), expected, "{call:?}");
    }
}

#[test]
fn host_that_looks_like_an_option_stays_after_the_separator() {
    let host = "-oProxyCommand=touch /tmp/pwned";
    let args = options().args(SshCall::Cargo, host);
    assert_eq!(args[args.len() - 2..], ["--", host]);
}

#[test]
fn control_dir_rejects_white_space() {
    for path in ["/tmp/a b", "/tmp/a\tb", "/tmp/a\nb", "/tmp/a\u{a0}b"] {
        let error = ControlDir::new(Path::new(path)).expect_err(path);
        assert_eq!(error.problem(), ControlDirProblem::WhiteSpace, "{path:?}");
    }
}

#[test]
fn control_dir_rejects_a_relative_path() {
    let error = ControlDir::new(Path::new("run/cargo-offload")).expect_err("relative");
    assert_eq!(error.problem(), ControlDirProblem::Relative);
}

#[test]
fn control_path_doubles_percent_signs() {
    let dir = ControlDir::new(Path::new("/tmp/100%")).expect("valid");
    assert_eq!(dir.control_path(), "/tmp/100%%/%C");
}
