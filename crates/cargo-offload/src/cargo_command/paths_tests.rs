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
