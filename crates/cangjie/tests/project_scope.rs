//! Wave 2 项目模型范围测试：path dependency 闭包、默认排除、consumer scope 检测与显式启用。
#![cfg(feature = "tree-sitter-cangjie")]

use gitnexus_cangjie::project::{
    build_project_model_with_consumer_scopes, build_project_model_with_options,
    discover_project_source_files, discover_source_files, CangjiePackageOrigin,
    CangjieProjectOptions, CONSUMER_SCOPE_DIRS, DEFAULT_EXCLUDED_DIRS,
};
use std::path::{Path, PathBuf};

fn temp_root(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "cl-project-scope-{}-{name}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    root
}

fn write(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, content).unwrap();
}

fn manifest(name: &str, extra: &str) -> String {
    format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nsrc-dir = \"src\"\n{extra}")
}

#[test]
fn path_dependency_closure_is_transitive_and_cycle_safe() {
    let base = temp_root("path-deps");
    let app = base.join("app");
    let lib_a = base.join("libs/a");
    let lib_b = base.join("libs/b");
    let lib_c = base.join("libs/c");
    write(
        &app.join("cjpm.toml"),
        &manifest("app", "\n[dependencies]\na = { path = \"../libs/a\" }\n"),
    );
    write(&app.join("src/main.cj"), "package app\n");
    write(
        &lib_a.join("cjpm.toml"),
        &manifest(
            "lib_a",
            "\n[dependencies]\nb = { path = \"../b\" }\nc = { path = \"../c\" }\n",
        ),
    );
    write(&lib_a.join("src/a.cj"), "package lib_a\n");
    write(
        &lib_b.join("cjpm.toml"),
        &manifest("lib_b", "\n[dependencies]\na = { path = \"../a\" }\n"),
    );
    write(&lib_b.join("src/b.cj"), "package lib_b\n");
    // 无 cjpm.toml 的 path dependency 回退到 <dep_dir>/src 并使用依赖声明名。
    write(&lib_c.join("src/c.cj"), "package lib_c\n");

    let project =
        build_project_model_with_options(&app, &CangjieProjectOptions::default()).unwrap();
    let names: Vec<&str> = project.packages.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(project.packages.len(), 4, "packages: {names:?}");
    assert!(names.contains(&"app"));
    assert!(names.contains(&"lib_a"));
    assert!(names.contains(&"lib_b"));
    assert!(names.contains(&"c"));
    assert_eq!(project.packages[0].origin, CangjiePackageOrigin::Root);
    for name in ["lib_a", "lib_b", "c"] {
        let pkg = project
            .packages
            .iter()
            .find(|p| p.name == name)
            .unwrap_or_else(|| panic!("missing package {name}"));
        assert_eq!(pkg.origin, CangjiePackageOrigin::PathDependency);
    }
    assert_eq!(project.source_files.len(), 4);
    let discovery = discover_project_source_files(&project);
    assert!(discovery.errors.is_empty(), "{:?}", discovery.errors);
    assert_eq!(discovery.files.len(), 4);
    let resolved: Vec<String> = project
        .source_files
        .iter()
        .map(|p| p.canonicalize().unwrap().to_string_lossy().into_owned())
        .collect();
    assert!(resolved.iter().any(|p| p.ends_with("libs/c/src/c.cj")));
    let _ = std::fs::remove_dir_all(base);
}

#[test]
fn default_exclusions_skip_generated_evidence_and_platform_snapshots() {
    let root = temp_root("exclusions");
    write(&root.join("cjpm.toml"), &manifest("excl", ""));
    write(&root.join("src/main.cj"), "package excl\n");
    write(&root.join("src/keep/k.cj"), "package excl.keep\n");
    for (dir, file) in [
        ("evidence", "e.cj"),
        ("artifacts", "a.cj"),
        ("snapshot", "s.cj"),
        ("target", "t.cj"),
        ("node_modules", "n.cj"),
        (".git", "g.cj"),
        ("platforms/ohos/snapshot", "ps.cj"),
        ("platforms/linux/evidence", "pe.cj"),
    ] {
        write(&root.join("src").join(dir).join(file), "package skipped\n");
    }
    let discovery = discover_source_files(&root.join("src"));
    assert!(discovery.errors.is_empty(), "{:?}", discovery.errors);
    let names: Vec<String> = discovery
        .files
        .iter()
        .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .collect();
    assert_eq!(names.len(), 2, "unexpected files: {names:?}");
    assert!(names.contains(&"main.cj".to_string()));
    assert!(names.contains(&"k.cj".to_string()));
    // 显式请求该目录本身时仍可扫描（除非明确请求，默认只跳过递归子目录）。
    let explicit = discover_source_files(&root.join("src/evidence"));
    assert!(explicit.files.iter().any(|p| p.ends_with("e.cj")));
    for excluded in DEFAULT_EXCLUDED_DIRS {
        assert!(matches!(
            *excluded,
            "evidence" | "artifacts" | "snapshot" | "target" | "node_modules" | ".git"
        ));
    }
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn consumer_scopes_are_detected_but_unindexed_by_default() {
    let root = temp_root("consumers");
    write(&root.join("cjpm.toml"), &manifest("mainlib", ""));
    write(&root.join("src/main.cj"), "package mainlib\n");
    write(
        &root.join("examples/app/cjpm.toml"),
        &manifest("example_app", ""),
    );
    write(
        &root.join("examples/app/src/main.cj"),
        "package example_app\n",
    );
    write(&root.join("examples/loose.cj"), "package examples_loose\n");
    write(
        &root.join("templates/template.cj"),
        "package template_pkg\n",
    );
    write(&root.join("probe/probe.cj"), "package probe_pkg\n");

    let project =
        build_project_model_with_options(&root, &CangjieProjectOptions::default()).unwrap();
    assert_eq!(project.packages.len(), 1);
    assert_eq!(project.packages[0].origin, CangjiePackageOrigin::Root);
    assert_eq!(project.source_files.len(), 1);
    assert!(project.source_files[0].ends_with("src/main.cj"));
    assert_eq!(project.unindexed_consumers.len(), 3);
    let paths: Vec<&str> = project
        .unindexed_consumers
        .iter()
        .map(|consumer| consumer.path.as_str())
        .collect();
    assert_eq!(paths, CONSUMER_SCOPE_DIRS);
    let examples = project
        .unindexed_consumers
        .iter()
        .find(|consumer| consumer.path == "examples")
        .unwrap();
    assert!(examples.has_manifest);
    assert_eq!(examples.nested_manifest_count, 1);
    assert_eq!(examples.source_file_count, 2);
    assert_eq!(
        examples.manifest_path.as_deref(),
        Some("examples/app/cjpm.toml")
    );
    let templates = project
        .unindexed_consumers
        .iter()
        .find(|consumer| consumer.path == "templates")
        .unwrap();
    assert!(!templates.has_manifest);
    assert_eq!(templates.source_file_count, 1);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn opt_in_consumer_scope_indexes_selected_scope_only() {
    let root = temp_root("consumer-opt-in");
    write(&root.join("cjpm.toml"), &manifest("mainlib", ""));
    write(&root.join("src/main.cj"), "package mainlib\n");
    write(
        &root.join("examples/app/cjpm.toml"),
        &manifest("example_app", ""),
    );
    write(
        &root.join("examples/app/src/main.cj"),
        "package example_app\n",
    );
    write(
        &root.join("templates/template.cj"),
        "package template_pkg\n",
    );
    write(&root.join("probe/probe.cj"), "package probe_pkg\n");

    let project = build_project_model_with_consumer_scopes(&root, &["examples"]).unwrap();
    let names: Vec<&str> = project.packages.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, vec!["mainlib", "example_app"]);
    assert_eq!(project.packages[1].origin, CangjiePackageOrigin::Consumer);
    assert_eq!(project.consumer_scopes, vec!["examples"]);
    assert_eq!(project.unindexed_consumers.len(), 2);
    let unindexed: Vec<&str> = project
        .unindexed_consumers
        .iter()
        .map(|consumer| consumer.path.as_str())
        .collect();
    assert_eq!(unindexed, vec!["templates", "probe"]);
    assert!(project
        .source_files
        .iter()
        .any(|p| p.ends_with("examples/app/src/main.cj")));
    assert!(!project
        .source_files
        .iter()
        .any(|p| p.ends_with("templates/template.cj")));
    let discovery = discover_project_source_files(&project);
    assert!(discovery.errors.is_empty(), "{:?}", discovery.errors);
    assert_eq!(discovery.files.len(), 2);

    let all = build_project_model_with_consumer_scopes(&root, &["all"]).unwrap();
    assert!(all
        .packages
        .iter()
        .any(|pkg| pkg.origin == CangjiePackageOrigin::Consumer && pkg.name == "example_app"));
    assert!(all.unindexed_consumers.is_empty());
    assert!(all
        .source_files
        .iter()
        .any(|p| p.ends_with("templates/template.cj")));
    assert!(all
        .source_files
        .iter()
        .any(|p| p.ends_with("probe/probe.cj")));
    assert_eq!(all.consumer_scopes, vec!["examples", "templates", "probe"]);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn src_dir_dot_skips_unselected_consumer_roots_in_model_and_discovery() {
    let root = temp_root("src-dot");
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("examples", root.join("alias")).unwrap();
        std::os::unix::fs::symlink(".", root.join("cycle")).unwrap();
    }
    write(
        &root.join("cjpm.toml"),
        "[package]\nname = \"app\"\nversion = \"1.0.0\"\nsrc-dir = \".\"\n",
    );
    write(&root.join("lib.cj"), "package app\n");
    write(
        &root.join("examples/app/cjpm.toml"),
        &manifest("sample", ""),
    );
    write(&root.join("examples/app/src/lib.cj"), "package sample\n");
    write(&root.join("templates/test.cj"), "package templates\n");
    write(&root.join("probe/test.cj"), "package probe\n");

    let project =
        build_project_model_with_options(&root, &CangjieProjectOptions::default()).unwrap();
    assert_eq!(
        project.source_files.len(),
        1,
        "default scope must only index root package: {:?}",
        project.source_files
    );
    let discovery = discover_project_source_files(&project);
    assert!(discovery.errors.is_empty(), "{:?}", discovery.errors);
    assert_eq!(discovery.files.len(), 1);
    let unknown: Vec<&str> = project
        .unindexed_consumers
        .iter()
        .map(|consumer| consumer.path.as_str())
        .collect();
    assert_eq!(unknown, vec!["examples", "templates", "probe"]);

    let all = build_project_model_with_consumer_scopes(&root, &["all"]).unwrap();
    assert!(all
        .source_files
        .iter()
        .any(|file| file.ends_with("examples/app/src/lib.cj")));
    assert!(all.source_files.iter().any(|file| file.ends_with("lib.cj")));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn external_path_dependency_unifies_identity_ownership_and_calls() {
    let base = temp_root("outside-dep");
    let app = base.join("app");
    let addon = base.join("addon");
    write(
        &app.join("cjpm.toml"),
        &manifest("app", "\n[dependencies]\naddon = { path = \"../addon\" }\n"),
    );
    write(
        &app.join("src/lib.cj"),
        "package app\nimport addon.f\nimport addon.W\nfunc use(w: W): Unit { f(w); w.hi() }\n",
    );
    write(&addon.join("cjpm.toml"), &manifest("addon", ""));
    write(
        &addon.join("src/lib.cj"),
        "package addon\npublic class W { public func hi(): Unit {} }\npublic func f(w: W): Unit { w.hi() }\n",
    );

    let project =
        build_project_model_with_options(&app, &CangjieProjectOptions::default()).unwrap();
    assert!(project
        .packages
        .iter()
        .any(|package| package.module_dir == "../addon"));
    assert_eq!(project.source_files.len(), 2);
    let discovery = discover_project_source_files(&project);
    assert!(discovery.errors.is_empty(), "{:?}", discovery.errors);
    let model_set: std::collections::BTreeSet<PathBuf> =
        project.source_files.iter().cloned().collect();
    let discovery_set: std::collections::BTreeSet<PathBuf> =
        discovery.files.iter().cloned().collect();
    assert_eq!(model_set, discovery_set, "file identity must match");

    let graph = gitnexus_cangjie::graph::inspect_cangjie_project(&app).unwrap();
    assert!(graph.analysis.complete, "{:?}", graph.analysis);
    assert_eq!(graph.analysis.discovered_files.len(), 2);
    assert_eq!(graph.analysis.analyzed_files.len(), 2);
    assert!(
        graph
            .analysis
            .analyzed_files
            .iter()
            .any(|file| file == "../addon/src/lib.cj"),
        "{:?}",
        graph.analysis.analyzed_files
    );
    let call_count = graph
        .edges
        .iter()
        .filter(|edge| edge.kind == gitnexus_cangjie::graph::EdgeKind::Calls)
        .count();
    assert_eq!(call_count, 3, "expected use->f, use->W.hi, f->W.hi");
    let owners: std::collections::BTreeSet<&str> = graph
        .edges
        .iter()
        .filter(|edge| edge.kind == gitnexus_cangjie::graph::EdgeKind::OwnsSource)
        .map(|edge| edge.source_id.as_str())
        .collect();
    assert_eq!(owners.len(), 2, "two packages must own one file each");
    for name in ["addon.cj", "addon_client.cj"] {
        let file = app.join("src").join(name);
        std::fs::rename(app.join("src/lib.cj"), &file).unwrap();
        let renamed = gitnexus_cangjie::graph::inspect_cangjie_project(&app).unwrap();
        assert_eq!(
            renamed
                .edges
                .iter()
                .filter(|e| e.kind == gitnexus_cangjie::graph::EdgeKind::Calls)
                .count(),
            call_count
        );
        std::fs::rename(file, app.join("src/lib.cj")).unwrap();
    }
    let _ = std::fs::remove_dir_all(base);
}

#[cfg(unix)]
#[test]
fn symlinked_root_normalizes_to_same_graph_paths_and_calls() {
    let base = temp_root("symlink-root");
    let inside = base.join("inside");
    write(
        &inside.join("cjpm.toml"),
        &manifest("app", "\n[dependencies]\naddon = { path = \"addon\" }\n"),
    );
    write(
        &inside.join("src/lib.cj"),
        "package app\nimport addon.f\nimport addon.W\nfunc use(w: W): Unit { f(w); w.hi() }\n",
    );
    write(&inside.join("addon/cjpm.toml"), &manifest("addon", ""));
    write(
        &inside.join("addon/src/lib.cj"),
        "package addon\npublic class W { public func hi(): Unit {} }\npublic func f(w: W): Unit { w.hi() }\n",
    );
    let alias = base.join("root-alias");
    std::os::unix::fs::symlink(&inside, &alias).unwrap();

    let graph = gitnexus_cangjie::graph::inspect_cangjie_project(&alias).unwrap();
    assert!(graph.analysis.complete, "{:?}", graph.analysis);
    assert_eq!(
        graph.analysis.discovered_files,
        vec!["src/lib.cj".to_string(), "addon/src/lib.cj".to_string()]
    );
    let method_edges = graph
        .edges
        .iter()
        .filter(|edge| {
            edge.kind == gitnexus_cangjie::graph::EdgeKind::Calls
                && edge.properties["reason"] == "cangjie-method-call"
        })
        .count();
    assert_eq!(method_edges, 2);
    let _ = std::fs::remove_dir_all(base);
}

#[test]
fn selected_consumer_closure_follows_path_dependencies_and_deep_nesting() {
    let base = temp_root("consumer-closure");
    write(&base.join("cjpm.toml"), &manifest("app", ""));
    write(&base.join("src/lib.cj"), "package app\n");
    write(
        &base.join("examples/app/cjpm.toml"),
        &manifest(
            "sample",
            "\n[dependencies]\naddon = { path = \"../../addon\" }\n",
        ),
    );
    write(&base.join("examples/app/src/lib.cj"), "package sample\n");
    write(&base.join("addon/cjpm.toml"), &manifest("addon", ""));
    write(&base.join("addon/src/lib.cj"), "package addon\n");
    let deep = base.join("examples").join("a".repeat(1));
    let mut deep_dir = deep.clone();
    for _ in 0..9 {
        deep_dir = deep_dir.join("a");
    }
    write(&deep_dir.join("main.cj"), "package deep\n");

    let project = build_project_model_with_consumer_scopes(&base, &["examples"]).unwrap();
    let origins: Vec<(&str, CangjiePackageOrigin)> = project
        .packages
        .iter()
        .map(|package| (package.name.as_str(), package.origin))
        .collect();
    assert!(origins.contains(&("sample", CangjiePackageOrigin::Consumer)));
    assert!(
        origins.contains(&("addon", CangjiePackageOrigin::PathDependency)),
        "selected consumer dependencies must join the same closure: {origins:?}"
    );
    assert!(
        project.discovery_errors.is_empty(),
        "{:?}",
        project.discovery_errors
    );

    let deep_root = temp_root("deep-consumer");
    write(&deep_root.join("cjpm.toml"), &manifest("app", ""));
    write(&deep_root.join("src/lib.cj"), "package app\n");
    let mut nested = deep_root.join("examples");
    for _ in 0..9 {
        nested = nested.join("a");
    }
    write(&nested.join("main.cj"), "package sample\n");
    let default =
        build_project_model_with_options(&deep_root, &CangjieProjectOptions::default()).unwrap();
    assert_eq!(default.unindexed_consumers.len(), 1);
    assert_eq!(default.unindexed_consumers[0].path, "examples");
    assert_eq!(
        default.unindexed_consumers[0].source_file_count, 1,
        "deep files must not be truncated by a fixed depth limit"
    );
    let all = build_project_model_with_consumer_scopes(&deep_root, &["all"]).unwrap();
    assert_eq!(all.source_files.len(), 2);
    let _ = std::fs::remove_dir_all(base);
    let _ = std::fs::remove_dir_all(deep_root);
}

#[cfg(unix)]
#[test]
fn canonical_scan_boundaries_cover_manifests_and_source_files() {
    use std::os::unix::fs::symlink;
    let root = temp_root("scope-links");
    write(
        &root.join("cjpm.toml"),
        "[package]\nname='app'\nsrc-dir='.'\n",
    );
    write(&root.join("app.cj"), "package app\n");
    write(&root.join("examples/demo.cj"), "package demo\n");
    write(&root.join("templates/lib/cjpm.toml"), &manifest("lib", ""));
    write(&root.join("templates/lib/src/a.cj"), "package lib\n");
    symlink("../templates", root.join("examples/alias")).unwrap();
    for dir in [
        "evidence",
        "artifacts",
        "snapshot",
        "target",
        "node_modules",
    ] {
        write(&root.join(dir).join("inner/a.cj"), "package hidden\n");
        symlink(format!("{dir}/inner"), root.join(format!("alias_{dir}"))).unwrap();
    }
    let project = build_project_model_with_consumer_scopes(&root, &["examples"]).unwrap();
    assert_eq!(project.source_files.len(), 2);
    assert_eq!(
        discover_project_source_files(&project).files,
        project.source_files
    );
    assert!(!project.packages.iter().any(|p| p.name == "lib"));
    assert_eq!(project.unindexed_consumers[0].path, "templates");
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn invalid_active_dependency_workspace_member_is_a_discovery_error() {
    let root = temp_root("member-name");
    write(
        &root.join("cjpm.toml"),
        &manifest("app", "[dependencies]\naddon={path='work'}\n"),
    );
    write(&root.join("src/main.cj"), "package app\n");
    write(
        &root.join("work/cjpm.toml"),
        "[workspace]\nmembers=['ok','bad']\n",
    );
    write(&root.join("work/ok/cjpm.toml"), &manifest("ok", ""));
    write(&root.join("work/ok/src/lib.cj"), "package ok\n");
    write(
        &root.join("work/bad/cjpm.toml"),
        "[package]\nversion='1.0.0'\n",
    );
    let project = build_project_model_with_options(&root, &Default::default()).unwrap();
    assert!(discover_project_source_files(&project)
        .errors
        .iter()
        .any(|e| e.path.ends_with("work/bad/cjpm.toml")));
    let _ = std::fs::remove_dir_all(root);
}
