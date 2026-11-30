use super::*;

/// The output of `cargo metadata --no-deps` for a workspace at `root` with
/// `packages`: each one a manifest folder and its path dependencies.
fn metadata(root: &str, packages: &[(&str, &[&str])]) -> Vec<u8> {
    let packages: Vec<Value> = packages
        .iter()
        .map(|(folder, paths)| {
            let dependencies: Vec<Value> = paths
                .iter()
                .map(|path| serde_json::json!({"name": "dep", "path": path}))
                .chain([serde_json::json!({"name": "serde", "path": null})])
                .collect();
            serde_json::json!({
                "manifest_path": format!("{folder}/Cargo.toml"),
                "dependencies": dependencies,
            })
        })
        .collect();
    serde_json::json!({"workspace_root": root, "packages": packages})
        .to_string()
        .into_bytes()
}

fn paths(items: &[&str]) -> Vec<PathBuf> {
    items.iter().map(PathBuf::from).collect()
}

/// The questions follow each path dependency that no output listed, once,
/// also the path dependencies of path dependencies; members and inside
/// folders stay out of the result.
#[test]
fn path_dependencies_of_path_dependencies_are_found_once() {
    let mut outside = OutsidePaths::new(Path::new("/w"));
    let workspace = metadata(
        "/w",
        &[
            (
                "/w/app",
                &["/w/crates/inner", "/x/lib/../lib", "/w/excluded"],
            ),
            ("/w/crates/inner", &["/x/lib"]),
        ],
    );
    outside.add_metadata(&workspace).expect("valid output");

    let mut asked = Vec::new();
    while let Some(manifest) = outside.next_manifest() {
        let output = match manifest.to_str().expect("UTF-8") {
            "/w/excluded/Cargo.toml" => metadata("/w/excluded", &[("/w/excluded", &[])]),
            "/x/lib/Cargo.toml" => metadata("/x/lib", &[("/x/lib", &["/y/leaf"])]),
            "/y/leaf/Cargo.toml" => metadata("/y/leaf", &[("/y/leaf", &["/x/lib"])]),
            other => panic!("unexpected question {other}"),
        };
        outside.add_metadata(&output).expect("valid output");
        asked.push(manifest);
    }
    assert_eq!(
        asked,
        paths(&[
            "/w/excluded/Cargo.toml",
            "/x/lib/Cargo.toml",
            "/y/leaf/Cargo.toml"
        ])
    );
    let items = outside.finish();
    assert_eq!(items.items(), paths(&["/x/lib", "/y/leaf"]));
    assert_eq!(items.binds(), paths(&["/x/lib", "/y/leaf"]));
}

/// A needed member of an outside workspace brings the root manifest, which
/// the namespace shows with the workspace root; another member that no
/// needed package depends on stays out, and so do an item inside an
/// outside package and an item whose folder holds the worktree.
#[test]
fn root_manifests_join_their_members_and_unneeded_items_stay_out() {
    let mut outside = OutsidePaths::new(Path::new("/p/repo"));
    let workspace = metadata("/p", &[("/p/repo", &["/o/ws/crates/a", "/d", "/d/sub"])]);
    outside.add_metadata(&workspace).expect("valid output");
    let member = metadata("/o/ws", &[("/o/ws/crates/a", &[]), ("/o/ws/crates/b", &[])]);
    let nested = metadata("/d", &[("/d", &[]), ("/d/sub", &[])]);
    outside.add_metadata(&member).expect("valid output");
    outside.add_metadata(&nested).expect("valid output");
    assert_eq!(outside.next_manifest(), None);

    let items = outside.finish();
    assert_eq!(
        items.items(),
        paths(&["/d", "/o/ws/crates/a", "/o/ws/Cargo.toml"])
    );
    assert_eq!(items.binds(), paths(&["/d", "/o/ws"]));
}

/// A `[patch]` entry with a `path`, relative to its base, makes its folder
/// needed, with its own path dependencies; a patch from a registry or git
/// adds nothing.
#[test]
fn patched_folders_are_needed_with_their_path_dependencies() {
    let mut outside = OutsidePaths::new(Path::new("/w"));
    outside
        .add_metadata(&metadata("/w", &[("/w", &[])]))
        .expect("valid output");
    assert_eq!(outside.workspace_root(), Some(Path::new("/w")));
    let manifest = "[package]\nname = \"w\"\n\n[patch.crates-io]\nfoo = { path = \"../foo\" }\n\
                    bar = \"1.0\"\n\n[patch.'https://example.invalid/x'.baz]\ngit = \"x\"\n";
    outside
        .add_patches(manifest, Path::new("/w"))
        .expect("valid manifest");
    let config = "patch.crates-io.qux.path = \"vendor/qux\"\n";
    outside
        .add_patches(config, Path::new("/home/me"))
        .expect("valid config");

    assert_eq!(
        outside.next_manifest(),
        Some(PathBuf::from("/foo/Cargo.toml"))
    );
    outside
        .add_metadata(&metadata("/foo", &[("/foo", &["/leaf"])]))
        .expect("valid output");
    assert_eq!(
        outside.next_manifest(),
        Some(PathBuf::from("/home/me/vendor/qux/Cargo.toml"))
    );
    assert_eq!(
        outside.next_manifest(),
        Some(PathBuf::from("/leaf/Cargo.toml"))
    );
    assert_eq!(outside.next_manifest(), None);
    assert_eq!(
        outside.finish().items(),
        paths(&["/foo", "/home/me/vendor/qux", "/leaf"])
    );
    assert!(matches!(
        OutsidePaths::new(Path::new("/w")).add_patches("patch = 1", Path::new("/w")),
        Err(MetadataError::Shape("patch"))
    ));
}

#[test]
fn an_unreadable_output_is_an_error() {
    let mut outside = OutsidePaths::new(Path::new("/w"));
    assert!(matches!(
        outside.add_metadata(b"error"),
        Err(MetadataError::Json(_))
    ));
    assert!(matches!(
        outside.add_metadata(&metadata("w", &[])),
        Err(MetadataError::Relative(path)) if path == Path::new("w")
    ));
    assert!(matches!(
        outside.add_metadata(br#"{"workspace_root": "/w"}"#),
        Err(MetadataError::Shape("packages"))
    ));
}
