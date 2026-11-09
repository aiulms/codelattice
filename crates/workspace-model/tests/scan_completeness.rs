use gitnexus_workspace_model::{
    classify_root_scope, inspect_workspace_inventory_detailed, scan_workspace_inventory_detailed,
    ScanOptions,
};
use std::fs;
use std::path::Path;

fn write(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent");
    }
    fs::write(path, content).expect("write file");
}

fn cargo_manifest(name: &str) -> String {
    format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n")
}

#[test]
fn gitignore_applies_without_git_and_supports_nested_negation() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();

    // 非 Git 目录：没有 .git，.gitignore 仍必须生效。
    write(&root.join(".gitignore"), "ignored-project/\n*.toml\n");
    write(
        &root.join("ignored-project/Cargo.toml"),
        &cargo_manifest("ignored"),
    );
    write(&root.join("ignored-project/src/main.rs"), "fn main() {}\n");
    // 嵌套 .gitignore 的否定规则重新纳入 Cargo.toml。
    write(&root.join("app/.gitignore"), "!Cargo.toml\n");
    write(&root.join("app/Cargo.toml"), &cargo_manifest("app"));
    write(&root.join("app/src/main.rs"), "fn main() {}\n");

    let (projects, completeness) =
        scan_workspace_inventory_detailed(root, true, &ScanOptions::default()).unwrap();
    let rel: Vec<_> = projects
        .iter()
        .map(|project| project.relative_path.as_str())
        .collect();
    assert_eq!(rel, vec!["app"], "projects: {projects:?}");
    assert!(completeness.complete, "completeness: {completeness:?}");
    assert!(completeness.read_errors == 0);
}

#[test]
fn explicit_include_and_exclude_filter_during_traversal() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    for name in ["a", "b", "c"] {
        write(
            &root.join(format!("{name}/Cargo.toml")),
            &cargo_manifest(name),
        );
    }
    write(&root.join("c/ignored-heavy/file1.rs"), "fn x() {}\n");
    write(&root.join("c/ignored-heavy/file2.rs"), "fn x() {}\n");

    let options = ScanOptions {
        include: vec!["a".into(), "b".into(), "c".into()],
        exclude: vec!["b".into(), "c".into()],
        ..ScanOptions::default()
    };
    let (projects, completeness) = scan_workspace_inventory_detailed(root, true, &options).unwrap();
    assert_eq!(
        projects
            .iter()
            .map(|project| project.relative_path.as_str())
            .collect::<Vec<_>>(),
        vec!["a"]
    );
    // c 的文件不应被遍历；预算只消耗 a/b 的少量条目。
    assert!(
        completeness.visited_entries < 10,
        "excluded tree should not be traversed: {completeness:?}"
    );
}

#[test]
fn depth_limit_reports_partial_instead_of_complete_empty_result() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write(&root.join("d1/d2/d3/Cargo.toml"), &cargo_manifest("deep"));

    let options = ScanOptions {
        max_depth: 2,
        ..ScanOptions::default()
    };
    let (projects, completeness) = scan_workspace_inventory_detailed(root, true, &options).unwrap();
    assert!(projects.is_empty());
    assert!(!completeness.complete);
    assert!(completeness.partial);
    assert!(completeness.truncated);
    assert!(
        completeness
            .reasons
            .iter()
            .any(|reason| reason.starts_with("max-depth")),
        "reasons: {:?}",
        completeness.reasons
    );
}

#[test]
fn entry_limit_reports_truncated_reason() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write(&root.join("Cargo.toml"), &cargo_manifest("root"));
    for index in 0..5 {
        write(&root.join(format!("src/file{index}.rs")), "fn x() {}\n");
    }

    let options = ScanOptions {
        max_entries: 2,
        ..ScanOptions::default()
    };
    let (_projects, completeness) =
        scan_workspace_inventory_detailed(root, true, &options).unwrap();
    assert!(!completeness.complete);
    assert!(completeness.truncated);
    assert!(
        completeness
            .reasons
            .iter()
            .any(|reason| reason.starts_with("max-entries")),
        "reasons: {:?}",
        completeness.reasons
    );
}

#[test]
fn inspect_uses_same_ignore_semantics_and_reports_scan_scope() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write(&root.join(".gitignore"), "ignored/\n");
    write(&root.join("ignored/Cargo.toml"), &cargo_manifest("ignored"));
    write(&root.join("ignored/src/main.rs"), "fn main() {}\n");
    write(&root.join("app/Cargo.toml"), &cargo_manifest("app"));
    write(&root.join("app/src/main.rs"), "fn main() {}\n");

    let (inspection, completeness) =
        inspect_workspace_inventory_detailed(root, &ScanOptions::default()).unwrap();
    let projects: Vec<_> = inspection
        .projects
        .iter()
        .map(|area| area.relative_path.as_str())
        .collect();
    assert_eq!(projects, vec!["app"]);
    assert!(completeness.complete);
    assert!(inspection.scan.complete);
    let scope = inspection.scan.scope_json(root);
    assert_eq!(scope["respectsGitignore"], true);
}

#[test]
fn root_scope_keeps_single_project_with_nested_manifest() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write(&root.join("Cargo.toml"), &cargo_manifest("root"));
    write(
        &root.join("vendor-like/Cargo.toml"),
        &cargo_manifest("child"),
    );
    write(&root.join("src/main.rs"), "fn main() {}\n");

    let (inventory, _) =
        scan_workspace_inventory_detailed(root, true, &ScanOptions::default()).unwrap();
    let scope = classify_root_scope(root, &inventory);
    assert_eq!(scope.scope, "single-project");
    assert_eq!(scope.nested_project_count, 1);
    assert_eq!(
        Path::new(&scope.effective_root),
        root.canonicalize().unwrap()
    );
    assert_eq!(scope.candidates.len(), 1);
    assert!(scope.workspace_manifest.is_none());
}

#[test]
fn root_scope_recognizes_real_workspace_manifest() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write(
        &root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"a\", \"b\"]\n",
    );
    write(&root.join("a/Cargo.toml"), &cargo_manifest("a"));
    write(&root.join("b/Cargo.toml"), &cargo_manifest("b"));

    let (inventory, _) =
        scan_workspace_inventory_detailed(root, true, &ScanOptions::default()).unwrap();
    let scope = classify_root_scope(root, &inventory);
    assert_eq!(scope.scope, "workspace");
    assert_eq!(scope.workspace_manifest.as_deref(), Some("Cargo.toml"));
    assert_eq!(scope.nested_project_count, 2);
}

#[test]
fn root_scope_without_manifest_requires_selection_for_multiple_children() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write(&root.join("a/Cargo.toml"), &cargo_manifest("a"));
    write(&root.join("b/Cargo.toml"), &cargo_manifest("b"));

    let (inventory, _) =
        scan_workspace_inventory_detailed(root, true, &ScanOptions::default()).unwrap();
    let scope = classify_root_scope(root, &inventory);
    assert_eq!(scope.scope, "workspace");
    assert_eq!(scope.nested_project_count, 2);
    assert_eq!(scope.candidates.len(), 2);
}

#[test]
fn root_scope_single_child_becomes_effective_root_without_losing_requested_root() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write(&root.join("child/Cargo.toml"), &cargo_manifest("child"));

    let (inventory, _) =
        scan_workspace_inventory_detailed(root, true, &ScanOptions::default()).unwrap();
    let scope = classify_root_scope(root, &inventory);
    assert_eq!(scope.scope, "single-project");
    let canonical = root.canonicalize().unwrap();
    assert_eq!(
        Path::new(&scope.requested_root),
        canonical.as_path(),
        "requested root must stay the caller-provided root"
    );
    assert_eq!(
        Path::new(&scope.effective_root),
        canonical.join("child").as_path()
    );
}

// ---------------------------------------------------------------------------
// source-only 候选嵌套折叠（cjgui native/ 形状：父目录与子目录都被建成条目）
// ---------------------------------------------------------------------------

#[test]
fn nested_source_only_areas_collapse_to_the_outermost_area() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    // 父目录有直接 .m，子目录 tests/ 也有 ≥2 个 .m：
    // 扫描为 2 个 source-only 条目（"." 与 "tests"），但它们是同一棵树。
    write(
        &root.join("App.m"),
        "@interface App\n@end\n@implementation App\n@end\n",
    );
    write(
        &root.join("Main.m"),
        "@interface Main\n@end\n@implementation Main\n@end\n",
    );
    write(
        &root.join("tests/T1.m"),
        "@interface T1\n@end\n@implementation T1\n@end\n",
    );
    write(
        &root.join("tests/T2.m"),
        "@interface T2\n@end\n@implementation T2\n@end\n",
    );

    let (inventory, _) =
        scan_workspace_inventory_detailed(root, true, &ScanOptions::default()).unwrap();
    // 扫描层面逐目录如实显示（2 条），不因分类折叠改变 inventory 事实。
    let source_only_count = inventory
        .iter()
        .filter(|project| project.supported && project.manifest_file.is_empty())
        .count();
    assert_eq!(source_only_count, 2, "inventory 仍逐目录如实报告");

    let scope = classify_root_scope(root, &inventory);
    assert_eq!(
        scope.scope, "single-project",
        "嵌套的 source-only 条目是同一棵树，不得当成多项目歧义: {}",
        scope.reason
    );
    assert_eq!(
        Path::new(&scope.effective_root),
        root.canonicalize().unwrap(),
        "最外层条目生效，effective root 是请求根"
    );
    assert_eq!(scope.candidates.len(), 1);
}

#[test]
fn sibling_source_only_areas_still_require_selection() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    // 兄弟目录各自成 area，无嵌套关系：真实多项目歧义保护保持。
    write(
        &root.join("a/A1.m"),
        "@interface A1\n@end\n@implementation A1\n@end\n",
    );
    write(
        &root.join("a/A2.m"),
        "@interface A2\n@end\n@implementation A2\n@end\n",
    );
    write(
        &root.join("b/B1.m"),
        "@interface B1\n@end\n@implementation B1\n@end\n",
    );
    write(
        &root.join("b/B2.m"),
        "@interface B2\n@end\n@implementation B2\n@end\n",
    );

    let (inventory, _) =
        scan_workspace_inventory_detailed(root, true, &ScanOptions::default()).unwrap();
    let scope = classify_root_scope(root, &inventory);
    assert_eq!(scope.scope, "needs-project-selection");
    assert_eq!(scope.candidates.len(), 2, "兄弟歧义候选不得被折叠");
}

#[test]
fn deeply_nested_source_only_areas_collapse_to_single_area() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    // 根无直接 .m；a/ 与 a/tests/ 都有条目（a 是 a/tests 的祖先）→ 折叠后仅 a。
    write(
        &root.join("a/A1.m"),
        "@interface A1\n@end\n@implementation A1\n@end\n",
    );
    write(
        &root.join("a/A2.m"),
        "@interface A2\n@end\n@implementation A2\n@end\n",
    );
    write(
        &root.join("a/tests/T1.m"),
        "@interface T1\n@end\n@implementation T1\n@end\n",
    );
    write(
        &root.join("a/tests/T2.m"),
        "@interface T2\n@end\n@implementation T2\n@end\n",
    );

    let (inventory, _) =
        scan_workspace_inventory_detailed(root, true, &ScanOptions::default()).unwrap();
    let scope = classify_root_scope(root, &inventory);
    assert_eq!(
        scope.scope, "single-project",
        "祖先条目吸收子孙条目后只剩一个候选: {}",
        scope.reason
    );
    // 与既有单 source-only 分支语义一致：effective root 是请求根（递归覆盖该 area）。
    assert_eq!(
        Path::new(&scope.effective_root),
        root.canonicalize().unwrap()
    );
}
