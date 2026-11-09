//! 项目身份与源码边界派生：单项目根不依赖 workspace 路由也要有边界。
//!
//! 反例：根 Cargo.toml 仅 [package]，嵌套 artifacts/snapshot 是独立 package；
//! 旧实现 only-routed 才生成边界，导致查询返回两个 rootEntry。

use gitnexus_workspace_model::{
    classify_root_scope, derive_project_source_boundary, scan_workspace_inventory,
};
use std::fs;
use std::path::Path;

fn write(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn cargo_package(name: &str) -> String {
    format!("[package]\nname=\"{name}\"\nversion=\"0.1.0\"\nedition=\"2021\"\n")
}

#[test]
fn single_project_with_nested_independent_package_gets_source_boundary() {
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    write(&root.join("Cargo.toml"), &cargo_package("rootpkg"));
    write(&root.join("src/lib.rs"), "pub fn rootEntry() {}\n");
    write(
        &root.join("artifacts/snapshot/Cargo.toml"),
        &cargo_package("snapshot"),
    );
    write(
        &root.join("artifacts/snapshot/src/lib.rs"),
        "pub fn rootEntry() {}\n",
    );

    let inventory = scan_workspace_inventory(root, false).unwrap();
    let classified = classify_root_scope(root, &inventory);
    assert_eq!(classified.scope, "single-project");
    let boundary = derive_project_source_boundary(root, &inventory, &classified);
    assert_eq!(boundary.scope, "single-project");
    assert_eq!(
        boundary.project.as_ref().and_then(|p| p.name.as_deref()),
        Some("rootpkg")
    );
    assert_eq!(
        boundary.project.as_ref().map(|p| p.manifest_file.as_str()),
        Some("Cargo.toml")
    );
    assert_eq!(boundary.excluded_prefixes, vec!["artifacts/snapshot"]);
    assert!(boundary.excludes_path("artifacts/snapshot/src/lib.rs"));
    assert!(!boundary.excludes_path("src/lib.rs"));
    assert_eq!(
        boundary.basis,
        "single-project:nested-independent-projects-excluded"
    );
}

#[test]
fn plain_single_project_has_identity_without_exclusions() {
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    write(&root.join("Cargo.toml"), &cargo_package("plain"));
    write(&root.join("src/lib.rs"), "pub fn only() {}\n");

    let inventory = scan_workspace_inventory(root, false).unwrap();
    let classified = classify_root_scope(root, &inventory);
    let boundary = derive_project_source_boundary(root, &inventory, &classified);
    assert_eq!(boundary.scope, "single-project");
    assert_eq!(
        boundary.project.as_ref().and_then(|p| p.name.as_deref()),
        Some("plain")
    );
    assert!(boundary.excluded_prefixes.is_empty());
    assert!(!boundary.has_exclusions());
}

#[test]
fn workspace_without_root_package_does_not_claim_project_identity() {
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    write(
        &root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"member\"]\n",
    );
    write(&root.join("member/Cargo.toml"), &cargo_package("member"));
    write(&root.join("member/src/lib.rs"), "pub fn member() {}\n");

    let inventory = scan_workspace_inventory(root, false).unwrap();
    let classified = classify_root_scope(root, &inventory);
    assert_eq!(classified.scope, "workspace");
    let boundary = derive_project_source_boundary(root, &inventory, &classified);
    assert_eq!(boundary.scope, "workspace");
    assert!(boundary.project.is_none());
    assert!(boundary.excluded_prefixes.is_empty());
    assert_eq!(
        boundary.basis,
        "workspace:explicit-project-selection-required"
    );
}

#[test]
fn workspace_with_root_package_excludes_nested_projects_from_root_queries() {
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    write(
        &root.join("Cargo.toml"),
        "[package]\nname=\"root-package\"\nversion=\"0.1.0\"\nedition=\"2021\"\n[workspace]\nmembers=[\"member\"]\nexclude=[\"artifacts\"]\n",
    );
    write(&root.join("src/lib.rs"), "pub fn rootEntry() {}\n");
    write(&root.join("member/Cargo.toml"), &cargo_package("member"));
    write(&root.join("member/src/lib.rs"), "pub fn member() {}\n");
    write(
        &root.join("artifacts/Cargo.toml"),
        &cargo_package("artifacts"),
    );
    write(&root.join("artifacts/src/lib.rs"), "pub fn ghost() {}\n");

    let inventory = scan_workspace_inventory(root, false).unwrap();
    let classified = classify_root_scope(root, &inventory);
    assert_eq!(classified.scope, "workspace");
    let boundary = derive_project_source_boundary(root, &inventory, &classified);
    assert_eq!(boundary.scope, "workspace-root-package");
    assert_eq!(
        boundary.project.as_ref().and_then(|p| p.name.as_deref()),
        Some("root-package")
    );
    assert_eq!(
        boundary.excluded_prefixes,
        vec!["artifacts".to_string(), "member".to_string()]
    );
    assert!(boundary.excludes_path("member/src/lib.rs"));
    assert!(boundary.excludes_path("artifacts/src/lib.rs"));
    assert!(!boundary.excludes_path("src/lib.rs"));
}
