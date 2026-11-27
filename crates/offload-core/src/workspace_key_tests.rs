use std::path::Path;

use super::*;

fn client(seed: u8) -> ClientId {
    let mut bytes = [0; ClientId::LEN];
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte = seed.wrapping_add(index as u8);
    }
    ClientId::from_bytes(bytes)
}

// The expected hex came from Python `hashlib.sha256` over the same byte
// stream, built by hand: for each of the domain tag, the client ID bytes
// 00..0f, and the path bytes, the length as a little-endian u64, then the
// bytes. A change of these values changes every remote folder name.
#[test]
fn repository_key_matches_known_answer() {
    let key = RepositoryKey::new(client(0), Path::new("/home/me/project/.git")).unwrap();
    assert_eq!(
        key.as_str(),
        "edcfec52d9ec458fd078fdf55ae9b63eef8d00d93b4399b9e42c67f6f3da7f88"
    );
}

#[test]
fn worktree_key_matches_known_answer() {
    let key = WorktreeKey::new(client(0), Path::new("/home/me/project")).unwrap();
    assert_eq!(
        key.as_str(),
        "c2d118a3633be413c0cab648366be1214b16e46e2e6b808aff22abdf49910b12"
    );
}

#[test]
fn different_paths_give_different_keys() {
    let a = WorktreeKey::new(client(0), Path::new("/w/a")).unwrap();
    let b = WorktreeKey::new(client(0), Path::new("/w/b")).unwrap();
    assert_ne!(a, b);
    let a = RepositoryKey::new(client(0), Path::new("/w/a/.git")).unwrap();
    let b = RepositoryKey::new(client(0), Path::new("/w/b/.git")).unwrap();
    assert_ne!(a, b);
}

#[test]
fn different_clients_give_different_keys() {
    let path = Path::new("/w/a");
    assert_ne!(
        WorktreeKey::new(client(0), path).unwrap(),
        WorktreeKey::new(client(1), path).unwrap()
    );
}

#[test]
fn repository_key_does_not_depend_on_worktree() {
    // Two worktrees of one repository report the same common git dir.
    let common = Path::new("/w/main/.git");
    let first = RepositoryKey::new(client(0), common).unwrap();
    let second = RepositoryKey::new(client(0), common).unwrap();
    assert_eq!(first, second);
    assert_ne!(
        WorktreeKey::new(client(0), Path::new("/w/main")).unwrap(),
        WorktreeKey::new(client(0), Path::new("/w/feature")).unwrap()
    );
}

#[test]
fn repository_and_worktree_keys_differ_for_same_path() {
    let path = Path::new("/w/a");
    assert_ne!(
        RepositoryKey::new(client(0), path).unwrap().as_str(),
        WorktreeKey::new(client(0), path).unwrap().as_str()
    );
}

#[test]
fn key_is_a_folder_name() {
    let key = WorktreeKey::new(client(3), Path::new("/a/ü/b c")).unwrap();
    assert_eq!(key.as_str().len(), 64);
    assert!(
        key.as_str()
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    );
}

#[test]
fn rejects_relative_path() {
    assert_eq!(
        WorktreeKey::new(client(0), Path::new("project")),
        Err(KeyError::RelativePath("project".into()))
    );
    assert_eq!(
        RepositoryKey::new(client(0), Path::new(".git")),
        Err(KeyError::RelativePath(".git".into()))
    );
}
