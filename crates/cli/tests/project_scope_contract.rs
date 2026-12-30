//! 项目/workspace 范围契约回归。
//!
//! 重点：根有 manifest 且有嵌套 manifest 时，单项目分析不得静默切换
//! effective root；真正 workspace 必须保留显式选根流程。

use assert_cmd::Command;
use serde_json::Value;
use std::fs;
use std::path::Path;

fn fixture(relative: &str) -> String {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| ".".to_string());
    format!("{manifest_dir}/../../fixtures/{relative}")
}

fn run_json(args: &[&str]) -> Value {
    let assert = Command::cargo_bin("codelattice")
        .expect("codelattice binary")
        .args(args)
        .assert()
        .success();
    let stdout = String::from_utf8(assert.get_output().stdout.clone()).expect("utf8 stdout");
    serde_json::from_str(&stdout).expect("stdout must be valid JSON")
}

fn write(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn cargo_manifest(name: &str) -> String {
    format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n")
}

#[test]
fn nested_manifest_does_not_switch_single_project_root() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write(&root.join("Cargo.toml"), &cargo_manifest("root-app"));
    write(&root.join("src/main.rs"), "fn main() {}\n");
    write(
        &root.join("legacy-copy/Cargo.toml"),
        &cargo_manifest("legacy-copy"),
    );
    write(&root.join("legacy-copy/src/lib.rs"), "pub fn legacy() {}\n");
    let root_str = root.to_string_lossy().to_string();

    let value = run_json(&[
        "analyze",
        "--root",
        &root_str,
        "--language",
        "auto",
        "--profile",
        "symbols",
        "--profile-page-size",
        "0",
    ]);
    assert_eq!(
        value["schemaVersion"], "codelattice.analyzeSymbols.v1",
        "single project must not fall into workspace auto-entry: {value}"
    );
    assert_eq!(value["scope"], "single-project");
    assert_eq!(value["requestedRoot"], value["effectiveRoot"]);
    assert_eq!(
        Path::new(value["effectiveRoot"].as_str().unwrap()),
        root.canonicalize().unwrap()
    );
    assert_eq!(value["effectiveLanguage"], "rust");
    assert_eq!(value["capability"]["status"], "supported");

    let query = run_json(&[
        "symbols",
        "--root",
        &root_str,
        "--language",
        "auto",
        "--page-size",
        "0",
    ]);
    assert_eq!(query["status"], "ok");
    assert_eq!(query["scope"], "single-project");
    assert_eq!(query["requestedRoot"], query["effectiveRoot"]);
    assert_eq!(
        query["effectiveLanguage"]
            .as_str()
            .unwrap_or("")
            .to_string(),
        "rust"
    );
}

#[test]
fn real_workspace_keeps_explicit_selection_flow() {
    let root = fixture("workspace/multi-project");
    let value = run_json(&[
        "analyze",
        "--root",
        &root,
        "--language",
        "auto",
        "--profile",
        "full",
    ]);
    assert_eq!(value["schemaVersion"], "codelattice.workspaceAutoEntry.v1");
    assert_eq!(value["scope"], "workspace");
    assert_eq!(value["rootKind"], "workspace");
    assert_eq!(value["requestedRoot"], value["effectiveRoot"]);
    assert!(
        value["supportedProjects"].as_array().unwrap().len() >= 2,
        "workspace must expose project candidates: {value}"
    );
    assert_eq!(value["completeness"]["complete"], true);
    assert_eq!(value["scanScope"]["respectsGitignore"], true);

    let query = run_json(&[
        "symbols",
        "--root",
        &root,
        "--language",
        "auto",
        "--page-size",
        "0",
    ]);
    assert_eq!(query["status"], "needs_project_selection");
    assert_eq!(query["scope"], "workspace");
    assert!(query["symbols"].as_array().unwrap().is_empty());
    assert!(!query["rootScope"]["candidates"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(query["match"]["status"], "not_run");
}

#[test]
fn same_name_symbols_are_not_collapsed_and_keep_file_identity() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write(&root.join("Cargo.toml"), &cargo_manifest("same-names"));
    write(&root.join("src/lib.rs"), "pub mod alpha;\npub mod beta;\n");
    write(&root.join("src/alpha.rs"), "pub fn same() -> u8 { 1 }\n");
    write(&root.join("src/beta.rs"), "pub fn same() -> u8 { 2 }\n");
    let root_str = root.to_string_lossy().to_string();

    let value = run_json(&[
        "symbols",
        "--root",
        &root_str,
        "--language",
        "rust",
        "--query",
        "same",
        "--page-size",
        "0",
    ]);
    let rows = value["symbols"].as_array().unwrap();
    assert_eq!(
        rows.len(),
        2,
        "same-name symbols must both survive: {rows:?}"
    );
    let ids: std::collections::BTreeSet<_> =
        rows.iter().map(|row| row["id"].as_str().unwrap()).collect();
    assert_eq!(ids.len(), 2, "ids must be unique");
    let files: std::collections::BTreeSet<_> = rows
        .iter()
        .map(|row| row["file"].as_str().unwrap())
        .collect();
    assert_eq!(
        files.len(),
        2,
        "file ownership must disambiguate: {files:?}"
    );
}

#[test]
fn symbols_query_reports_no_match_and_empty_page_separately() {
    let root = fixture("rust/portable-smoke");

    let no_match = run_json(&[
        "symbols",
        "--root",
        &root,
        "--language",
        "rust",
        "--query",
        "definitelyNotASymbol",
        "--page-size",
        "10",
    ]);
    assert_eq!(no_match["match"]["status"], "no_matches");
    assert_eq!(no_match["counts"]["afterFilters"].as_u64(), Some(0));
    assert_eq!(
        no_match["conclusionScope"],
        "within this complete supported analysis graph, subject to the reported filters"
    );

    let empty_page = run_json(&[
        "symbols",
        "--root",
        &root,
        "--language",
        "rust",
        "--page",
        "99",
        "--page-size",
        "10",
    ]);
    assert_eq!(empty_page["match"]["status"], "empty_page");
    assert!(empty_page["symbols"].as_array().unwrap().is_empty());
    assert!(empty_page["paging"]["totalItems"].as_u64().unwrap() > 0);
}

#[cfg(feature = "tree-sitter-cangjie")]
#[test]
fn symbols_query_visibility_filter_uses_effective_visibility() {
    let root = fixture("cangjie/portable-smoke");
    let public = run_json(&[
        "symbols",
        "--root",
        &root,
        "--language",
        "cangjie",
        "--visibility",
        "public",
        "--page-size",
        "0",
    ]);
    assert_eq!(public["status"], "ok");
    assert_eq!(public["counts"]["beforeFilters"].as_u64(), Some(22));
    assert_eq!(public["counts"]["afterFilters"].as_u64(), Some(18));
    assert_eq!(public["counts"]["unknownVisibility"].as_u64(), Some(0));
    let app = run_json(&[
        "symbols",
        "--root",
        &root,
        "--language",
        "cangjie",
        "--query",
        "App",
        "--page-size",
        "0",
    ]);
    let app_row = &app["symbols"].as_array().unwrap()[0];
    assert_eq!(app_row["visibility"], "internal");
    assert_eq!(app_row["visibilitySource"], "language-default");

    let unknown = run_json(&[
        "symbols",
        "--root",
        &root,
        "--language",
        "cangjie",
        "--visibility",
        "unknown",
        "--page-size",
        "0",
    ]);
    assert_eq!(unknown["match"]["status"], "no_matches");
    assert_eq!(unknown["counts"]["unknownVisibility"].as_u64(), Some(0));
}

#[test]
fn symbols_query_unsupported_language_is_not_masked_as_no_match() {
    let root = fixture("cangjie/portable-smoke");
    let value = run_json(&[
        "symbols",
        "--root",
        &root,
        "--language",
        "java",
        "--page-size",
        "0",
    ]);

    assert_eq!(value["status"], "unsupported");
    assert_eq!(value["capability"]["status"], "unsupported");
    assert_eq!(value["capability"]["reason"], "language-not-supported");
    assert_eq!(value["match"]["status"], "not_run");
    assert!(value["symbols"].as_array().unwrap().is_empty());
    assert!(
        value["conclusionScope"]
            .as_str()
            .unwrap_or("")
            .contains("unsupported"),
        "unsupported must not be presented as an empty result: {value}"
    );
}

#[test]
fn explicit_language_analysis_on_workspace_does_not_claim_single_project() {
    let root = fixture("workspace/multi-project");
    let value = run_json(&[
        "analyze",
        "--root",
        &root,
        "--language",
        "rust",
        "--profile",
        "symbols",
        "--profile-page-size",
        "0",
    ]);

    assert_eq!(
        value["scope"], "workspace",
        "a real workspace root must not be reported as single-project"
    );
    assert_eq!(
        value["analysisScope"], "language-wide-over-requested-root",
        "explicit-language analysis at a workspace root is not project-scoped"
    );
    assert!(
        value["rootScope"]["candidates"]
            .as_array()
            .is_some_and(|candidates| candidates.len() >= 2),
        "workspace root scope should expose candidate roots: {value}"
    );
    assert_eq!(
        Path::new(value["effectiveRoot"].as_str().unwrap()),
        Path::new(&root).canonicalize().unwrap(),
        "effective root is the root actually analyzed"
    );
}

#[cfg(feature = "tree-sitter-cangjie")]
#[test]
fn symbols_scope_key_tracks_effective_root_and_language() {
    let root = fixture("cangjie/portable-smoke");
    let direct = run_json(&[
        "symbols",
        "--root",
        &root,
        "--language",
        "rust",
        "--page-size",
        "0",
    ]);
    let auto = run_json(&[
        "symbols",
        "--root",
        &root,
        "--language",
        "auto",
        "--page-size",
        "0",
    ]);
    // explicit rust is unsupported; use cangjie for the language-equivalence leg
    let explicit = run_json(&[
        "symbols",
        "--root",
        &root,
        "--language",
        "cangjie",
        "--page-size",
        "0",
    ]);
    assert_eq!(auto["effectiveLanguage"], "cangjie");
    assert_eq!(auto["scopeKey"], explicit["scopeKey"]);
    assert_eq!(auto["effectiveRoot"], explicit["effectiveRoot"]);
    // rust 能力受支持，但该 Cangjie 项目没有 rust 文件：正常零匹配，不是 unsupported
    assert_eq!(direct["status"], "ok");
    assert_eq!(direct["match"]["status"], "no_matches");
    assert_eq!(direct["capability"]["status"], "supported");
    assert_ne!(direct["scopeKey"], explicit["scopeKey"]);

    let temp = tempfile::tempdir().unwrap();
    let link = temp.path().join("linked-fixture");
    std::os::unix::fs::symlink(&root, &link).unwrap();
    let via_link = run_json(&[
        "symbols",
        "--root",
        link.to_str().unwrap(),
        "--language",
        "cangjie",
        "--page-size",
        "0",
    ]);
    assert_eq!(via_link["effectiveRoot"], explicit["effectiveRoot"]);
    assert_eq!(via_link["requestedRoot"], explicit["effectiveRoot"]);
    assert_eq!(via_link["scopeKey"], explicit["scopeKey"]);
}
