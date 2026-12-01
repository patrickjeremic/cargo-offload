use super::*;
use crate::{ClientId, NamespaceRefusal};

/// An answer as the probe writes it, with `tools` for the tool lines.
fn answer(tools: &str, rest: &str) -> String {
    format!("uname Linux x86_64\n{tools}lock flock\nmethod direct userns\n{rest}end\n")
}

fn all_tools() -> String {
    RemoteTool::ALL
        .iter()
        .map(|tool| format!("tool {} {} 1.0\n", tool.word(), tool.word()))
        .collect()
}

#[test]
fn parses_every_fact() {
    let tools = all_tools().replace("tool wget wget 1.0\n", "missing wget\n");
    let rest = "disk 1000 250\nagent keys\nagent-key SHA256:b\nagent-key SHA256:a\n\
                loader path /lib64/ld-linux-x86-64.so.2\n";
    let facts = HostFacts::parse(answer(&tools, rest).as_bytes()).expect("answer");
    assert_eq!(facts.uname, "Linux x86_64");
    assert_eq!(
        facts.tool(RemoteTool::Rsync),
        &ToolState::Present("rsync 1.0".to_owned())
    );
    assert_eq!(facts.tool(RemoteTool::Wget), &ToolState::Missing);
    assert_eq!(facts.lock.as_deref(), Some("flock"));
    assert_eq!(
        facts.method,
        PathMethod::Direct(NamespaceRefusal::UserNamespace)
    );
    assert_eq!(
        facts.disk,
        Some(DiskSpace {
            capacity: 1000 * 1024,
            available: 250 * 1024
        })
    );
    let keys = ["SHA256:a", "SHA256:b"].map(str::to_owned).into();
    assert_eq!(facts.agent, AgentKeys::Keys(keys));
    assert_eq!(
        facts.loader,
        HostLoader::Path(b"/lib64/ld-linux-x86-64.so.2".to_vec())
    );
}

#[test]
fn an_agent_listing_without_keys_has_no_keys() {
    let facts = HostFacts::parse(answer(&all_tools(), "agent keys\nloader static\n").as_bytes())
        .expect("answer");
    assert_eq!(facts.agent, AgentKeys::NoKeys);
    assert_eq!(facts.loader, HostLoader::Static);
    assert_eq!(facts.disk, None);
}

#[test]
fn refuses_broken_answers() {
    let tools = all_tools();
    let rest = "agent none\nloader unknown\n";
    let without_git = tools.replace("tool git git 1.0\n", "");
    for (text, error) in [
        (answer(&without_git, rest), ProbeError::Missing("tool")),
        (
            answer(&tools, "agent none\n"),
            ProbeError::Missing("loader"),
        ),
        (
            answer(&tools, &format!("{rest}hello\n")),
            ProbeError::Line {
                line: "hello".to_owned(),
            },
        ),
        (answer(&tools, rest).replace("end\n", ""), ProbeError::NoEnd),
        (
            format!("{}more\n", answer(&tools, rest)),
            ProbeError::AfterEnd,
        ),
    ] {
        assert_eq!(HostFacts::parse(text.as_bytes()), Err(error), "{text}");
    }
}

#[test]
fn reads_the_local_agent_listing() {
    let listing = b"256 SHA256:x me (ED25519)\n3072 SHA256:y card (RSA)\n";
    let keys = ["SHA256:x", "SHA256:y"].map(str::to_owned).into();
    assert_eq!(
        AgentKeys::from_listing(Some(0), listing),
        AgentKeys::Keys(keys)
    );
    assert_eq!(AgentKeys::from_listing(None, b""), AgentKeys::NoAgent);
}

#[test]
fn the_floor_of_the_disk_follows_d_048() {
    let disk = |capacity: u64| DiskSpace {
        capacity,
        available: 0,
    };
    assert_eq!(disk(10 << 30).floor(), 5 << 30);
    assert_eq!(disk(200 << 30).floor(), 20 << 30);
    assert_eq!(disk(1500 << 30).floor(), 50 << 30);
}

#[test]
fn cleanup_uses_the_call_trap_convention() {
    let key = WorktreeKey::new(ClientId::from_bytes([7; 16]), Path::new("/home/me/project"))
        .expect("key");
    let probe = DoctorProbe::new(
        Path::new("/home/me/.cargo"),
        None,
        Path::new("/home/me/project"),
        ".cache/cargo-offload",
        &key,
    )
    .expect("probe");
    let expected = r#"probe_cleanup() {
  trap - EXIT HUP INT TERM
  if probe_pid=$(exec sh -c 'echo "$PPID"') && [ "$probe_pid" != "$$" ]; then
    return 0
  fi
  rm -rf -- "$probe_root"
  rmdir -- "$probe_parent" 2>/dev/null || :
if [ -n "${paths_tmp:-}" ]; then
  rm -rf -- "$paths_tmp"
fi
}
trap 'probe_rc=$?; probe_cleanup; exit "$probe_rc"' EXIT
trap 'probe_cleanup; kill -s HUP "${probe_pid:-$$}"; exit 129' HUP
trap 'probe_cleanup; kill -s INT "${probe_pid:-$$}"; exit 130' INT
trap 'probe_cleanup; kill -s TERM "${probe_pid:-$$}"; exit 143' TERM
"#;
    assert!(probe.as_str().contains(expected), "{}", probe.as_str());
}
