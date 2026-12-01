use std::fs;

use offload_core::NamespaceRefusal;
use tempfile::TempDir;

use super::*;

fn host(name: &str) -> Host {
    Host::parse(name.to_owned()).expect("valid host")
}

#[test]
fn local_cargo_home_follows_cargo() {
    let os = |value: &str| Some(OsString::from(value));
    let dir = Path::new("/work/project");
    for (cargo_home, home, expected) in [
        (os("/opt/cargo"), os("/home/me"), Some("/opt/cargo")),
        (
            os("rel/cargo"),
            os("/home/me"),
            Some("/work/project/rel/cargo"),
        ),
        (os(""), os("/home/me"), Some("/home/me/.cargo")),
        (None, os("/home/me"), Some("/home/me/.cargo")),
        (None, None, None),
    ] {
        assert_eq!(
            local_cargo_home(cargo_home.clone(), home, dir),
            expected.map(PathBuf::from),
            "{cargo_home:?}"
        );
    }
}

#[test]
fn rustup_home_requires_a_rustup_cargo() {
    let temp = TempDir::new().expect("temp dir");
    let home = temp.path().join("home");
    let cargo = home.join(".rustup/toolchains/1.99.1-x86_64-unknown-linux-gnu/bin/cargo");
    fs::create_dir_all(cargo.parent().expect("toolchain bin")).expect("toolchain");
    fs::write(&cargo, "cargo").expect("Cargo");
    assert_eq!(
        local_rustup_home(
            None,
            Some(home.clone().into_os_string()),
            cargo.as_os_str(),
            None,
            temp.path(),
        ),
        Some(home.join(".rustup"))
    );

    let nix_bin = temp.path().join("nix/store/rust/bin");
    let proxy_bin = temp.path().join("proxies");
    fs::create_dir_all(&nix_bin).expect("Nix bin");
    fs::create_dir_all(&proxy_bin).expect("proxy bin");
    fs::write(nix_bin.join("cargo"), "Nix Cargo").expect("Nix Cargo");
    fs::write(proxy_bin.join("rustup"), "rustup").expect("rustup");
    let path = env::join_paths([&nix_bin, &proxy_bin]).expect("PATH");
    assert_eq!(
        local_rustup_home(
            Some(OsString::from("custom-rustup")),
            Some(home.into_os_string()),
            OsStr::new("cargo"),
            Some(path),
            temp.path(),
        ),
        None,
        "a Nix Cargo stays unmirrored even with RUSTUP_HOME and rustup on PATH"
    );
}

#[test]
fn a_rustup_proxy_uses_the_configured_absolute_rustup_home() {
    let temp = TempDir::new().expect("temp dir");
    let bin = temp.path().join("bin");
    fs::create_dir(&bin).expect("bin");
    let rustup = bin.join("rustup");
    fs::write(&rustup, "rustup proxy").expect("rustup");
    fs::hard_link(&rustup, bin.join("cargo")).expect("Cargo proxy");
    let detected = local_rustup_home(
        Some(OsString::from("configured/rustup")),
        None,
        OsStr::new("cargo"),
        Some(env::join_paths([&bin]).expect("PATH")),
        temp.path(),
    );
    assert_eq!(detected, Some(temp.path().join("configured/rustup")));
}

#[test]
fn each_host_warns_once_for_each_fallback() {
    let temp = TempDir::new().expect("temp dir");
    let methods = PathMethods::new(temp.path());
    let (a, b) = (host("a"), host("b"));
    let direct = PathMethod::Direct(NamespaceRefusal::UserNamespace);
    let none = PathMethod::Unmirrored(NamespaceRefusal::Mount);
    let warns = |host: &Host, method| methods.record(host, method).expect("record").is_some();

    assert!(!warns(&a, PathMethod::Namespace));
    assert!(warns(&a, direct));
    assert!(!warns(&a, direct), "the same method warns once");
    assert!(warns(&b, direct), "each host warns for itself");
    assert!(warns(&a, none), "a new method warns again");
    assert!(!warns(&a, PathMethod::Namespace));
    assert!(
        warns(&a, none),
        "a fallback after the namespace warns again"
    );
    let record = fs::read_to_string(temp.path().join("path-method/a")).expect("record");
    assert_eq!(record, "cargo-offload path method 1\nnone mount\n");
}

#[test]
fn clippy_without_a_rustup_mirror_warns_once_per_host_and_reason() {
    let temp = TempDir::new().expect("temp dir");
    let methods = PathMethods::new(temp.path());
    let (a, b) = (host("a"), host("b"));
    let no_namespace = ClippyWarningReason::NoNamespace(NamespaceRefusal::UserNamespace);
    let warning = methods
        .record_clippy(&a, no_namespace)
        .expect("record")
        .expect("first warning")
        .to_string();
    assert!(
        warning.contains("cannot mirror the local rustup folder"),
        "{warning}"
    );
    assert!(
        warning.contains("different absolute clippy-driver path"),
        "{warning}"
    );
    assert!(
        warning.contains("will rebuild the workspace crates"),
        "{warning}"
    );
    assert!(
        methods
            .record_clippy(&a, no_namespace)
            .expect("record")
            .is_none()
    );
    assert!(
        methods
            .record_clippy(&b, no_namespace)
            .expect("record")
            .is_some()
    );
    let no_rustup = methods
        .record_clippy(&a, ClippyWarningReason::NoRustup)
        .expect("record")
        .expect("a new reason warns")
        .to_string();
    assert!(no_rustup.contains("local Cargo does not come from rustup"));
    assert_eq!(
        fs::read_to_string(temp.path().join("clippy-rustup/a")).expect("record"),
        "cargo-offload clippy rustup 1\nno-rustup\n"
    );
}

#[test]
fn a_record_that_is_no_method_is_replaced() {
    let temp = TempDir::new().expect("temp dir");
    let methods = PathMethods::new(temp.path());
    fs::create_dir(temp.path().join("path-method")).expect("folder");
    fs::write(temp.path().join("path-method/a"), "garbage\n").expect("record");
    let method = PathMethod::Direct(NamespaceRefusal::Mount);
    let warning = methods.record(&host("a"), method).expect("record");
    assert_eq!(
        warning,
        Some(PathWarning {
            host: host("a"),
            method
        })
    );
    assert!(
        methods
            .record(&host("a"), method)
            .expect("record")
            .is_none()
    );
}
