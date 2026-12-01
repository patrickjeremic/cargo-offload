use tempfile::TempDir;

use super::*;

fn os(value: &str) -> Option<OsString> {
    Some(OsString::from(value))
}

#[test]
fn state_dir_prefers_an_absolute_xdg_state_home() {
    let dir = state_dir(os("/xdg/state"), os("/home/me")).expect("dir");
    assert_eq!(dir, Path::new("/xdg/state/cargo-offload"));
}

#[test]
fn state_dir_ignores_an_empty_or_relative_xdg_state_home() {
    for xdg in [None, os(""), os("relative/state")] {
        let dir = state_dir(xdg.clone(), os("/home/me")).expect("dir");
        assert_eq!(
            dir,
            Path::new("/home/me/.local/state/cargo-offload"),
            "{xdg:?}"
        );
    }
}

#[test]
fn state_dir_needs_a_home() {
    for home in [None, os(""), os("relative")] {
        assert!(matches!(
            state_dir(None, home),
            Err(LocalStateError::NoHome)
        ));
    }
}

#[test]
fn control_dir_path_falls_back_to_a_folder_per_user() {
    let temp = Path::new("/tmp");
    assert_eq!(
        control_dir_path(os("/run/user/1000"), temp, 1000),
        Path::new("/run/user/1000/cargo-offload")
    );
    assert_eq!(
        control_dir_path(None, temp, 1000),
        Path::new("/tmp/cargo-offload-1000")
    );
    assert_eq!(
        control_dir_path(os("run/user/1000"), temp, 1000),
        Path::new("/tmp/cargo-offload-1000")
    );
}

fn own_uid() -> u32 {
    rustix::process::getuid().as_raw()
}

#[test]
fn prepare_control_dir_creates_a_private_folder() {
    let temp = TempDir::new().expect("temp dir");
    let path = temp.path().join("sockets");
    prepare_control_dir(&path, own_uid()).expect("prepared");
    let mode = fs::metadata(&path).expect("created").permissions().mode();
    assert_eq!(mode & 0o777, 0o700);
    prepare_control_dir(&path, own_uid()).expect("an existing private folder is fine");
}

#[test]
fn prepare_control_dir_rejects_a_folder_open_to_others() {
    let temp = TempDir::new().expect("temp dir");
    let path = temp.path().join("sockets");
    fs::create_dir(&path).expect("create");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod");
    assert!(matches!(
        prepare_control_dir(&path, own_uid()),
        Err(LocalStateError::NotPrivate(_))
    ));
}

#[test]
fn prepare_control_dir_rejects_a_folder_of_another_user() {
    let temp = TempDir::new().expect("temp dir");
    let path = temp.path().join("sockets");
    assert!(matches!(
        prepare_control_dir(&path, own_uid().wrapping_add(1)),
        Err(LocalStateError::NotPrivate(_))
    ));
}

#[test]
fn prepare_control_dir_rejects_white_space_before_it_creates_anything() {
    let temp = TempDir::new().expect("temp dir");
    let path = temp.path().join("my sockets");
    assert!(matches!(
        prepare_control_dir(&path, own_uid()),
        Err(LocalStateError::ControlDir(_))
    ));
    assert!(!path.exists());
}

#[test]
fn client_id_is_created_once_and_read_back() {
    let temp = TempDir::new().expect("temp dir");
    let dir = temp.path().join("state");
    let first = load_or_create_with(&dir, || Ok([1; ClientId::LEN])).expect("created");
    let second = load_or_create_with(&dir, || panic!("an existing ID needs no random bytes"))
        .expect("read back");
    assert_eq!(first, ClientId::from_bytes([1; ClientId::LEN]));
    assert_eq!(second, first);
    let names: Vec<OsString> = fs::read_dir(&dir)
        .expect("list")
        .map(|entry| entry.expect("entry").file_name())
        .collect();
    assert_eq!(
        names,
        [OsString::from(CLIENT_ID_FILE)],
        "no temporary file stays"
    );
}

#[test]
fn a_racing_first_run_keeps_the_id_that_was_published_first() {
    let temp = TempDir::new().expect("temp dir");
    let dir = temp.path().join("state");
    let path = dir.join(CLIENT_ID_FILE);
    // The other run publishes its ID after this run found no file and
    // before this run publishes its own candidate.
    let id = load_or_create_with(&dir, || {
        fs::write(&path, [2; ClientId::LEN]).expect("other run publishes");
        Ok([3; ClientId::LEN])
    })
    .expect("loaded");
    assert_eq!(id, ClientId::from_bytes([2; ClientId::LEN]));
    assert_eq!(fs::read(&path).expect("read"), [2; ClientId::LEN]);
}

#[test]
fn client_id_of_the_wrong_length_is_an_error() {
    let temp = TempDir::new().expect("temp dir");
    fs::write(temp.path().join(CLIENT_ID_FILE), b"short").expect("write");
    assert!(matches!(
        load_or_create_with(temp.path(), || panic!("a corrupt ID is not replaced")),
        Err(LocalStateError::CorruptClientId(_))
    ));
}

#[test]
fn host_file_names_hold_no_path_syntax() {
    for (host, name) in [
        ("hetzner", "hetzner"),
        ("user@build.example", "user@build.example"),
        ("..", "%2E."),
        (".hidden", "%2Ehidden"),
        ("ssh://a:22/x", "ssh%3A%2F%2Fa%3A22%2Fx"),
        ("50%", "50%25"),
    ] {
        assert_eq!(host_file_name(host), name, "{host}");
    }
}

#[test]
fn another_state_record_version_is_ignored_and_replaced() {
    let temp = TempDir::new().expect("temp dir");
    let path = temp.path().join("record");
    write_versioned_state_file(&path, "format 0", "old").expect("old version");

    assert_eq!(
        read_versioned_state_file(&path, "format 1").expect("read"),
        None
    );
    write_versioned_state_file(&path, "format 1", "new").expect("replace");
    assert_eq!(
        read_versioned_state_file(&path, "format 1").expect("read"),
        Some("new".to_owned())
    );
}

#[test]
fn a_state_file_is_replaced_atomically() {
    let dir = TempDir::new().expect("temp dir");
    let path = dir.path().join("call-1-2.json");
    write_state_file(&path, "first").expect("first write");
    let mut old = File::open(&path).expect("open the first file");
    write_state_file(&path, "second").expect("second write");
    // The rename leaves the open file whole: a reader never sees a part.
    let mut seen = String::new();
    old.read_to_string(&mut seen).expect("read the first file");
    assert_eq!(seen, "first\n");
    assert_eq!(
        read_state_file(&path).expect("read"),
        Some("second".to_owned())
    );
    let names: Vec<_> = fs::read_dir(dir.path())
        .expect("list")
        .map(|entry| entry.expect("entry").file_name())
        .collect();
    assert_eq!(names, [OsString::from("call-1-2.json")]);
}
