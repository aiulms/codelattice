//! 2026-10-23 审查反例回归：执行完整性、导入可访问性与查询一致性。
//!
//! 断言使用精确集合/状态，不以“返回非空”代替语义。

use assert_cmd::Command;
use serde_json::Value;
use std::fs;
use std::path::Path;
use tempfile::TempDir;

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

fn cangjie_project() -> TempDir {
    let dir = TempDir::new().unwrap();
    write(
        &dir.path().join("cjpm.toml"),
        r#"[package]
cjc-version = "1.1.0"
name = "basic"
version = "0.1.0"
output-type = "static"
src-dir = "src"
"#,
    );
    write(
        &dir.path().join("src/main.cj"),
        "package demo\npublic func present(): Int64 { 1 }\n",
    );
    dir
}

#[test]
fn invalid_utf8_file_is_discovered_but_not_analyzed() {
    let dir = cangjie_project();
    fs::write(
        dir.path().join("src/broken.cj"),
        b"public func Lost() {}\n\xff\xfe\n",
    )
    .unwrap();
    let root = dir.path().to_string_lossy().to_string();

    let symbols = run_json(&[
        "analyze",
        "--root",
        &root,
        "--language",
        "cangjie",
        "--profile",
        "symbols",
        "--profile-page-size",
        "0",
    ]);
    assert_eq!(symbols["completeness"]["complete"], false);
    assert_eq!(symbols["completeness"]["partial"], true);
    let analyzed = symbols["fileScope"]["analyzedFiles"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(analyzed, vec!["src/main.cj"]);
    let failed = symbols["fileScope"]["failedFiles"].as_array().unwrap();
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0]["file"], "src/broken.cj");
    assert_eq!(failed[0]["stage"], "read");

    // 零匹配不得被表述为“完整范围内不存在”。
    let missing = run_json(&[
        "symbols",
        "--root",
        &root,
        "--language",
        "cangjie",
        "--query",
        "Lost",
    ]);
    assert_eq!(missing["completeness"]["complete"], false);
    assert_eq!(missing["match"]["status"], "no_matches_incomplete_analysis");
    assert_ne!(
        missing["conclusionScope"],
        "within this complete supported analysis graph, subject to the reported filters"
    );
}

#[test]
fn protected_explicit_import_keeps_reference_edge() {
    let dir = TempDir::new().unwrap();
    write(
        &dir.path().join("cjpm.toml"),
        "[package]\nname=\"demo\"\nversion=\"0.1.0\"\nsrc-dir=\"src\"\noutput-type=\"static\"\n",
    );
    write(
        &dir.path().join("src/main.cj"),
        "package demo\nimport demo.mathpkg.add\npublic func run(): Int64 { add(1, 2) }\n",
    );
    write(
        &dir.path().join("src/mathpkg/ops.cj"),
        "package demo.mathpkg\nprotected func add(a: Int64, b: Int64): Int64 { a + b }\n",
    );
    let root = dir.path().to_string_lossy().to_string();
    let full = run_json(&[
        "analyze",
        "--root",
        &root,
        "--language",
        "cangjie",
        "--profile",
        "full",
    ]);
    let edges = full["graph"]["edges"].as_array().unwrap();
    let has_edge = edges.iter().any(|edge| {
        let kind = edge["kind"].as_str().unwrap_or("");
        kind.eq_ignore_ascii_case("calls")
            && edge["sourceId"]
                .as_str()
                .is_some_and(|s| s.contains("Function:run"))
            && edge["targetId"]
                .as_str()
                .is_some_and(|t| t.contains("Function:add"))
    });
    assert!(
        has_edge,
        "protected same-module explicit import must resolve: {edges:?}"
    );
}

#[test]
fn wildcard_import_does_not_reach_subpackage_members() {
    let dir = TempDir::new().unwrap();
    write(
        &dir.path().join("cjpm.toml"),
        "[package]\nname=\"demo\"\nversion=\"0.1.0\"\nsrc-dir=\"src\"\n",
    );
    write(
        &dir.path().join("src/main.cj"),
        "package demo\nimport mathpkg.*\nfunc callWrong(): Int64 { nestedOnly() }\n",
    );
    write(
        &dir.path().join("src/mathpkg/ops.cj"),
        "package mathpkg\npublic func add(a: Int64, b: Int64): Int64 { a + b }\n",
    );
    write(
        &dir.path().join("src/mathpkg/child/ghost.cj"),
        "package mathpkg.child\npublic func nestedOnly(): Int64 { 1 }\n",
    );
    let root = dir.path().to_string_lossy().to_string();
    let full = run_json(&[
        "analyze",
        "--root",
        &root,
        "--language",
        "cangjie",
        "--profile",
        "full",
    ]);
    let edges = full["graph"]["edges"].as_array().unwrap();
    assert!(
        !edges.iter().any(|edge| {
            matches!(edge["kind"].as_str(), Some("uses" | "calls"))
                && edge["targetId"]
                    .as_str()
                    .is_some_and(|t| t.contains("Function:nestedOnly"))
        }),
        "pkg.* must not bind subpackage member (root={root}, analysis={}): {edges:?}",
        full["graph"]["analysis"]
    );
}

#[test]
fn rust_non_utf8_file_is_discovered_but_not_analyzed() {
    let dir = TempDir::new().unwrap();
    write(
        &dir.path().join("Cargo.toml"),
        "[package]\nname=\"rust-read-error\"\nversion=\"0.1.0\"\nedition=\"2021\"\n",
    );
    write(
        &dir.path().join("src/lib.rs"),
        "pub fn present() {}\nmod broken;\n",
    );
    fs::write(
        dir.path().join("src/broken.rs"),
        b"pub fn Lost() {}\n\xff\xfe\n",
    )
    .unwrap();
    let root = dir.path().to_string_lossy().to_string();

    let symbols = run_json(&[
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
    assert_eq!(symbols["completeness"]["analysisReported"], true);
    assert_eq!(symbols["completeness"]["analysisStatus"], "partial");
    assert_eq!(symbols["completeness"]["complete"], false);
    assert_eq!(symbols["completeness"]["partial"], true);
    let analyzed = symbols["completeness"]["analyzedFiles"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(analyzed, vec!["src/lib.rs"]);
    let failed = symbols["completeness"]["failedFiles"].as_array().unwrap();
    assert!(failed.iter().any(|failure| {
        failure["file"] == "src/broken.rs"
            && failure["stage"] == "read"
            && failure["reason"].as_str().unwrap_or("").contains("UTF-8")
    }));

    // 不可读文件里的符号不得被当成“完整范围内不存在/存在”。
    let missing = run_json(&[
        "symbols",
        "--root",
        &root,
        "--language",
        "rust",
        "--query",
        "Lost",
    ]);
    assert_eq!(missing["completeness"]["analysisStatus"], "partial");
    assert_eq!(missing["match"]["status"], "no_matches_incomplete_analysis");
    assert!(missing["completeness"]["failedFiles"]
        .as_array()
        .unwrap()
        .iter()
        .any(|failure| failure["file"] == "src/broken.rs"));
}

#[test]
fn cangjie_syntax_error_recovery_is_parse_failure_not_analyzed() {
    let dir = TempDir::new().unwrap();
    write(
        &dir.path().join("cjpm.toml"),
        "[package]\nname=\"demo\"\nversion=\"0.1.0\"\nsrc-dir=\"src\"\noutput-type=\"static\"\n",
    );
    write(
        &dir.path().join("src/main.cj"),
        "package demo\npublic func present(): Int64 { 1 }\npublic func Lost( { @@@\n",
    );
    let root = dir.path().to_string_lossy().to_string();

    let symbols = run_json(&[
        "analyze",
        "--root",
        &root,
        "--language",
        "cangjie",
        "--profile",
        "symbols",
        "--profile-page-size",
        "0",
    ]);
    assert_eq!(symbols["completeness"]["analysisStatus"], "partial");
    assert_eq!(symbols["completeness"]["complete"], false);
    assert_eq!(
        symbols["completeness"]["analyzedFiles"],
        serde_json::json!([])
    );
    let failed = symbols["completeness"]["failedFiles"].as_array().unwrap();
    assert!(failed.iter().any(|failure| {
        failure["file"] == "src/main.cj"
            && failure["stage"] == "parse"
            && failure["reason"]
                .as_str()
                .unwrap_or("")
                .contains("ERROR/MISSING")
    }));
    assert!(
        symbols["symbols"].as_array().unwrap().is_empty(),
        "recovery tree symbols must not be treated as analyzed: {}",
        symbols["symbols"]
    );
}

#[test]
fn cross_file_public_extend_keeps_declared_and_effective_public() {
    let dir = TempDir::new().unwrap();
    write(
        &dir.path().join("cjpm.toml"),
        "[package]\nname=\"demo\"\nversion=\"0.1.0\"\nsrc-dir=\"src\"\noutput-type=\"static\"\n",
    );
    write(
        &dir.path().join("src/type.cj"),
        "package demo\npublic class Box { public init() {} }\n",
    );
    write(
        &dir.path().join("src/extension.cj"),
        "package demo\nextend Box {\n public func expanded(): Int64 { 1 }\n private func secret(): Int64 { 2 }\n}\n",
    );
    let root = dir.path().to_string_lossy().to_string();

    let all = run_json(&[
        "analyze",
        "--root",
        &root,
        "--language",
        "cangjie",
        "--profile",
        "symbols",
        "--profile-page-size",
        "0",
    ]);
    let symbols = all["symbols"].as_array().unwrap();
    let expanded = symbols
        .iter()
        .find(|symbol| symbol["name"] == "Box.expanded")
        .expect("Box.expanded");
    assert_eq!(expanded["declaredVisibility"], "public");
    assert_eq!(expanded["visibility"], "public");
    assert_eq!(expanded["visibilitySource"], "explicit");
    let secret = symbols
        .iter()
        .find(|symbol| symbol["name"] == "Box.secret")
        .expect("Box.secret");
    assert_eq!(secret["declaredVisibility"], "private");
    assert_eq!(secret["visibility"], "private");

    let public = run_json(&[
        "analyze",
        "--root",
        &root,
        "--language",
        "cangjie",
        "--profile",
        "symbols",
        "--public-only",
        "--profile-page-size",
        "0",
    ]);
    let names = public["symbols"]
        .as_array()
        .unwrap()
        .iter()
        .map(|symbol| symbol["name"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert!(names.contains(&"Box.expanded"), "{names:?}");
    assert!(!names.contains(&"Box.secret"), "{names:?}");
}

#[test]
fn cross_module_protected_import_requires_same_cjpm_module() {
    let dir = TempDir::new().unwrap();
    write(
        &dir.path().join("cjpm.toml"),
        "[workspace]\nmembers=[\"a\",\"b\"]\n",
    );
    for package in ["a", "b"] {
        write(
            &dir.path().join(package).join("cjpm.toml"),
            &format!(
                "[package]\nname=\"{package}\"\nversion=\"0.1.0\"\nsrc-dir=\"src\"\noutput-type=\"static\"\n"
            ),
        );
    }
    write(
        &dir.path().join("a/src/main.cj"),
        "package a\nimport b.secret\nimport b.allowed\npublic func run(): Int64 { secret() + allowed() }\n",
    );
    write(
        &dir.path().join("b/src/main.cj"),
        "package b\nprotected func secret(): Int64 { 1 }\npublic func allowed(): Int64 { 2 }\n",
    );
    let root = dir.path().to_string_lossy().to_string();
    let uses = cangjie_uses(&root);
    assert!(
        uses.iter()
            .any(|target| target.contains("Function:allowed")),
        "cross-module public explicit import must resolve: {uses:?}"
    );
    assert!(
        !uses.iter().any(|target| target.contains("Function:secret")),
        "cross-module protected explicit import must not resolve: {uses:?}"
    );

    // 通配导入也必须使用同一模块判定：public 可绑定，protected 不可绑定。
    write(
        &dir.path().join("a/src/main.cj"),
        "package a\nimport b.*\npublic func run(): Int64 { secret() + allowed() }\n",
    );
    let wildcard_uses = cangjie_uses(&root);
    assert!(
        wildcard_uses
            .iter()
            .any(|target| target.contains("Function:allowed")),
        "cross-module public wildcard import must resolve: {wildcard_uses:?}"
    );
    assert!(
        !wildcard_uses
            .iter()
            .any(|target| target.contains("Function:secret")),
        "cross-module protected wildcard import must not resolve: {wildcard_uses:?}"
    );
}

#[test]
fn same_module_protected_wildcard_import_still_resolves() {
    let dir = TempDir::new().unwrap();
    write(
        &dir.path().join("cjpm.toml"),
        "[package]\nname=\"demo\"\nversion=\"0.1.0\"\nsrc-dir=\"src\"\n",
    );
    write(
        &dir.path().join("src/main.cj"),
        "package demo\nimport mathpkg.*\npublic func run(): Int64 { add(1, 2) }\n",
    );
    write(
        &dir.path().join("src/mathpkg/ops.cj"),
        "package mathpkg\nprotected func add(a: Int64, b: Int64): Int64 { a + b }\n",
    );
    let root = dir.path().to_string_lossy().to_string();
    let uses = cangjie_uses(&root);
    assert!(
        uses.iter().any(|target| target.contains("Function:add")),
        "protected in the same cjpm module must stay importable: {uses:?}"
    );
}

fn cangjie_uses(root: &str) -> Vec<String> {
    let full = run_json(&[
        "analyze",
        "--root",
        root,
        "--language",
        "cangjie",
        "--profile",
        "full",
    ]);
    full["graph"]["edges"]
        .as_array()
        .unwrap()
        .iter()
        // 导入访问性回归同时覆盖类型引用和直接调用；不把二者当成同一种边。
        .filter(|edge| matches!(edge["kind"].as_str(), Some("uses" | "calls")))
        .filter_map(|edge| edge["targetId"].as_str().map(str::to_string))
        .collect()
}

#[test]
fn ambiguous_cross_package_owner_keeps_declared_but_unknown_effective_visibility() {
    let dir = TempDir::new().unwrap();
    write(
        &dir.path().join("cjpm.toml"),
        "[package]\nname=\"demo\"\nversion=\"0.1.0\"\nsrc-dir=\"src\"\noutput-type=\"static\"\n",
    );
    write(
        &dir.path().join("src/alpha/type.cj"),
        "package demo.alpha\npublic class Box { public init() {} }\n",
    );
    write(
        &dir.path().join("src/beta/type.cj"),
        "package demo.beta\npublic class Box { public init() {} }\n",
    );
    write(
        &dir.path().join("src/main.cj"),
        "package demo\nextend Box { public func candidate(): Int64 { 1 } }\n",
    );
    let root = dir.path().to_string_lossy().to_string();

    let all = run_json(&[
        "analyze",
        "--root",
        &root,
        "--language",
        "cangjie",
        "--profile",
        "symbols",
        "--profile-page-size",
        "0",
    ]);
    let candidate = all["symbols"]
        .as_array()
        .unwrap()
        .iter()
        .find(|symbol| symbol["name"] == "Box.candidate")
        .expect("Box.candidate");
    assert_eq!(candidate["declaredVisibility"], "public");
    assert_eq!(candidate["visibility"], "unknown");
    assert_eq!(candidate["visibilitySource"], "unknown");
    // 两个不同包里的同名 public class 仍是两个定义，不得被去重成一个 owner。
    let box_definitions: Vec<&Value> = all["symbols"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|symbol| symbol["name"] == "Box")
        .collect();
    assert_eq!(box_definitions.len(), 2, "{box_definitions:?}");

    let public = run_json(&[
        "analyze",
        "--root",
        &root,
        "--language",
        "cangjie",
        "--profile",
        "symbols",
        "--public-only",
        "--profile-page-size",
        "0",
    ]);
    assert!(
        !public["symbols"]
            .as_array()
            .unwrap()
            .iter()
            .any(|symbol| symbol["name"] == "Box.candidate"),
        "unknown effective visibility must not enter public-only: {}",
        public["symbols"]
    );
}

#[test]
fn cli_query_matches_call_syntax_qualified_name_id_and_normalizes_trait() {
    let dir = TempDir::new().unwrap();
    write(
        &dir.path().join("Cargo.toml"),
        "[package]\nname=\"query\"\nversion=\"0.1.0\"\nedition=\"2021\"\n",
    );
    write(
        &dir.path().join("src/lib.rs"),
        "pub fn foo() {}\npub trait Drawable { fn draw(&self); }\n",
    );
    let root = dir.path().to_string_lossy().to_string();
    let plain = run_json(&[
        "symbols",
        "--root",
        &root,
        "--language",
        "rust",
        "--query",
        "foo",
    ]);
    let call = run_json(&[
        "symbols",
        "--root",
        &root,
        "--language",
        "rust",
        "--query",
        "foo()",
    ]);
    assert_eq!(plain["counts"]["afterFilters"], 1);
    assert_eq!(call["counts"]["afterFilters"], 1);
    assert_eq!(plain["symbols"][0]["id"], call["symbols"][0]["id"]);

    let qualified = run_json(&[
        "symbols",
        "--root",
        &root,
        "--language",
        "rust",
        "--query",
        "Drawable.draw",
    ]);
    assert_eq!(qualified["counts"]["afterFilters"], 1);

    let by_id = run_json(&[
        "symbols",
        "--root",
        &root,
        "--language",
        "rust",
        "--query",
        "symbol:query::crate::foo",
    ]);
    assert_eq!(by_id["counts"]["afterFilters"], 1);
    assert_eq!(by_id["symbols"][0]["name"], "foo");

    let trait_q = run_json(&[
        "symbols",
        "--root",
        &root,
        "--language",
        "rust",
        "--query",
        "Drawable",
    ]);
    assert_eq!(trait_q["symbols"][0]["kind"], "interface");
    assert_eq!(trait_q["symbols"][0]["rawKind"], "trait");
    let kind_filter = run_json(&[
        "symbols",
        "--root",
        &root,
        "--language",
        "rust",
        "--kind",
        "trait",
    ]);
    assert_eq!(kind_filter["counts"]["afterFilters"], 1);
    assert_eq!(
        kind_filter["symbols"][0]["id"],
        "symbol:query::crate::Drawable"
    );
}
