//! Workspace 候选必须来自 manifest 的 members/exclude 与根 package 身份，
//! 不能退回“扫到 manifest 就是候选”。禁止执行 cargo metadata。

use gitnexus_workspace_model::{classify_root_scope, scan_workspace_inventory};
use std::fs;
use std::path::Path;

fn write(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

#[test]
fn cargo_workspace_candidates_follow_members_exclude_and_root_package() {
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    write(
        &root.join("Cargo.toml"),
        r#"[package]
name = "root-package"
version = "0.1.0"
edition = "2021"
[workspace]
members = ["member"]
exclude = ["artifacts"]
"#,
    );
    write(&root.join("src/lib.rs"), "pub fn rootEntry() {}\n");
    write(
        &root.join("member/Cargo.toml"),
        "[package]\nname=\"member\"\nversion=\"0.1.0\"\nedition=\"2021\"\n",
    );
    write(&root.join("member/src/lib.rs"), "pub fn memberEntry() {}\n");
    write(
        &root.join("artifacts/Cargo.toml"),
        "[package]\nname=\"artifacts\"\nversion=\"0.1.0\"\nedition=\"2021\"\n",
    );
    write(
        &root.join("artifacts/src/lib.rs"),
        "pub fn ghostOnly() {}\n",
    );

    let inventory = scan_workspace_inventory(root, false).unwrap();
    let classified = classify_root_scope(root, &inventory);
    assert_eq!(classified.scope, "workspace");
    let canonical = root.canonicalize().unwrap();
    let expected = vec![
        canonical.to_string_lossy().to_string(),
        canonical.join("member").to_string_lossy().to_string(),
    ];
    assert_eq!(classified.candidates, expected);
    assert!(
        !classified
            .candidates
            .iter()
            .any(|path| path.ends_with("artifacts")),
        "excluded project must not be a candidate: {:?}",
        classified.candidates
    );
    assert_eq!(
        classified.nested_project_count, 2,
        "nestedProjects remain scan evidence"
    );
    assert!(
        classified.reason.contains("members"),
        "reason must explain members/exclude basis: {}",
        classified.reason
    );
}

#[test]
fn workspace_without_root_package_has_only_declared_members() {
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    write(
        &root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"member\"]\nexclude = [\"tools\"]\n",
    );
    write(
        &root.join("member/Cargo.toml"),
        "[package]\nname=\"member\"\nversion=\"0.1.0\"\nedition=\"2021\"\n",
    );
    write(&root.join("member/src/lib.rs"), "pub fn memberEntry() {}\n");
    write(
        &root.join("tools/Cargo.toml"),
        "[package]\nname=\"tools\"\nversion=\"0.1.0\"\nedition=\"2021\"\n",
    );
    write(&root.join("tools/src/lib.rs"), "pub fn toolEntry() {}\n");

    let inventory = scan_workspace_inventory(root, false).unwrap();
    let classified = classify_root_scope(root, &inventory);
    let canonical = root.canonicalize().unwrap();
    assert_eq!(
        classified.candidates,
        vec![canonical.join("member").to_string_lossy().to_string()]
    );
}
