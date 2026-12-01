use offload_core::{BuildScriptEnv, TargetUnit};

use super::*;
use crate::doctor::report::{Mark, exit_code};

const SECRET: &str = "s3cr3t-do-not-print";

fn host() -> Host {
    Host::parse("h".to_owned()).expect("host")
}

fn keys(names: &[&str]) -> AgentKeys {
    AgentKeys::Keys(names.iter().map(|name| (*name).to_owned()).collect())
}

/// A host of the same system with every tool, the namespace, room on its
/// disk, the forwarded agent, and a loader at `/lib64/ld.so`.
fn facts() -> HostFacts {
    HostFacts {
        uname: "Linux x86_64".to_owned(),
        tools: RemoteTool::ALL
            .into_iter()
            .map(|tool| (tool, ToolState::Present(format!("{} 1.0", tool.word()))))
            .collect(),
        lock: Some("flock".to_owned()),
        method: PathMethod::Namespace,
        disk: Some(DiskSpace {
            capacity: 1000 << 30,
            available: 500 << 30,
        }),
        agent: keys(&["SHA256:a"]),
        loader: HostLoader::Path(b"/lib64/ld.so".to_vec()),
    }
}

fn local(project: Project) -> LocalFacts {
    LocalFacts {
        system: NixSystem::from_uname("Linux x86_64").expect("system"),
        tools: vec![
            (
                LocalTool::Git,
                ToolState::Present("git version 2.47.1".to_owned()),
            ),
            (
                LocalTool::Rsync,
                ToolState::Present("rsync  version 3.4.1  protocol version 32".to_owned()),
            ),
        ],
        agent: keys(&["SHA256:a"]),
        project,
    }
}

fn plain() -> Project {
    Project::Plain {
        env: EnvCheck::Compared(Vec::new()),
        rustup_home: None,
    }
}

fn missing(facts: &mut HostFacts, tool: RemoteTool) {
    for (each, state) in &mut facts.tools {
        if *each == tool {
            *state = ToolState::Missing;
        }
    }
}

fn lines(checks: &[Check]) -> Vec<String> {
    checks.iter().map(ToString::to_string).collect()
}

fn find<'a>(checks: &'a [Check], subject: &str) -> &'a Check {
    checks
        .iter()
        .find(|check| check.subject == subject)
        .unwrap_or_else(|| panic!("no check {subject}: {:#?}", lines(checks)))
}

#[test]
fn a_healthy_setup_has_no_error_and_no_warning() {
    let checks = remote_checks(&host(), &local(plain()), &facts(), |_| true);
    assert!(
        checks
            .iter()
            .all(|check| matches!(check.mark, Mark::Ok | Mark::Info)),
        "{:#?}",
        lines(&checks)
    );
    assert_eq!(exit_code(&checks), 0);
}

#[test]
fn each_missing_tool_is_named_and_fails_the_report() {
    let mut facts = facts();
    for tool in [RemoteTool::Git, RemoteTool::Rsync, RemoteTool::Cc] {
        missing(&mut facts, tool);
    }
    for tool in [
        RemoteTool::Rustup,
        RemoteTool::ToolRustup,
        RemoteTool::Curl,
        RemoteTool::Wget,
    ] {
        missing(&mut facts, tool);
    }
    facts.lock = None;
    let checks = remote_checks(&host(), &local(plain()), &facts, |_| true);
    for (subject, name) in [
        ("remote git", "install git on h"),
        ("remote rsync", "install rsync on h"),
        ("remote cc", "install cc on h"),
        ("remote rustup", "install rustup, or curl or wget, on h"),
        ("remote lock tool", "install flock (util-linux) on h"),
    ] {
        let check = find(&checks, subject);
        assert_eq!(check.mark, Mark::Error, "{check}");
        assert!(check.to_string().contains(name), "{check}");
    }
    assert_eq!(exit_code(&checks), 1);
}

#[test]
fn nix_mode_needs_nix_and_plain_mode_can_install_rustup() {
    let mut facts = facts();
    missing(&mut facts, RemoteTool::Nix);
    missing(&mut facts, RemoteTool::Rustup);
    missing(&mut facts, RemoteTool::ToolRustup);
    let nix = Project::Nix {
        mbx: MbxFacts {
            in_dev_shell: false,
            managed_target: false,
        },
        env: EnvCheck::NoTarget,
    };
    let checks = remote_checks(&host(), &local(nix), &facts, |_| true);
    assert_eq!(find(&checks, "remote nix").mark, Mark::Error);
    let checks = remote_checks(&host(), &local(plain()), &facts, |_| true);
    assert_eq!(find(&checks, "remote rustup").mark, Mark::Warning);
    assert_eq!(exit_code(&checks), 0, "a warning keeps 0");
}

#[test]
fn an_old_local_rsync_is_an_error() {
    let mut local = local(plain());
    local.tools[1].1 = ToolState::Present("rsync  version 3.1.2  protocol version 31".to_owned());
    local.tools.push((LocalTool::Ssh, ToolState::Missing));
    let checks = local_checks(&local);
    assert_eq!(find(&checks, "local rsync").mark, Mark::Error);
    assert_eq!(find(&checks, "local ssh").mark, Mark::Error);
    assert_eq!(
        rsync_version("rsync  version 3.1.3  protocol version 31"),
        Some((3, 1, 3))
    );
}

#[test]
fn another_agent_warns_without_naming_a_key() {
    let mut local = local(plain());
    local.agent = keys(&[&format!("SHA256:{SECRET}-local")]);
    let mut facts = facts();
    facts.agent = keys(&[&format!("SHA256:{SECRET}-remote")]);
    let checks = remote_checks(&host(), &local, &facts, |_| true);
    let agent = find(&checks, "agent");
    assert_eq!(agent.mark, Mark::Warning);
    assert!(agent.finding.contains("replaces SSH_AUTH_SOCK"), "{agent}");
    assert!(
        lines(&checks).iter().all(|line| !line.contains(SECRET)),
        "{:#?}",
        lines(&checks)
    );
}

#[test]
fn a_differing_tracked_variable_is_named_without_its_value() {
    let unit = TargetUnit::parse("debug/build/gen/a31b5d27837f82ed").expect("unit");
    let json = format!(
        r#"{{"local":[{{"RerunIfEnvChanged":{{"var":"CPATH","val":"{SECRET}-remote"}}}}]}}"#
    );
    let mut env = BuildScriptEnv::default();
    env.add_fingerprint(&unit, &json).expect("fingerprint");
    let differences = env.differences(|_| Some(format!("{SECRET}-local")));
    let checks = project_checks(&Project::Plain {
        env: EnvCheck::Compared(differences),
        rustup_home: None,
    });
    let lines = lines(&checks);
    assert_eq!(lines.len(), 1);
    assert!(
        lines[0].starts_with("warning tracked variables: `CPATH` differs"),
        "{lines:?}"
    );
    assert!(!lines[0].contains(SECRET), "{lines:?}");
}

#[test]
fn a_missing_loader_warns_in_plain_mode() {
    let checks = remote_checks(&host(), &local(plain()), &facts(), |_| false);
    let loader = find(&checks, "program loader");
    assert_eq!(loader.mark, Mark::Warning);
    assert!(loader.finding.contains("/lib64/ld.so"), "{loader}");
}

#[test]
fn doctor_reports_a_mirrored_rustup_home() {
    let project = Project::Plain {
        env: EnvCheck::NoTarget,
        rustup_home: Some(PathBuf::from("/home/me/.rustup")),
    };
    let checks = remote_checks(&host(), &local(project), &facts(), |_| true);
    let method = find(&checks, "path method");
    assert_eq!(method.mark, Mark::Ok);
    assert!(method.finding.contains("RUSTUP_HOME"), "{method}");
}

#[test]
fn mbx_without_the_namespace_needs_a_managed_target() {
    let mut facts = facts();
    facts.method = PathMethod::Direct(NamespaceRefusal::Mount);
    facts.disk = Some(DiskSpace {
        capacity: 1000 << 30,
        available: 10 << 30,
    });
    let nix = Project::Nix {
        mbx: MbxFacts {
            in_dev_shell: true,
            managed_target: false,
        },
        env: EnvCheck::NoTarget,
    };
    let checks = remote_checks(&host(), &local(nix), &facts, |_| true);
    assert_eq!(find(&checks, "mbx target").mark, Mark::Warning);
    assert_eq!(find(&checks, "path method").mark, Mark::Warning);
    assert_eq!(find(&checks, "remote free space").mark, Mark::Warning);
    assert_eq!(exit_code(&checks), 0);
}
