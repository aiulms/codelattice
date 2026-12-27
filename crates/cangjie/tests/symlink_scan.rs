//! 符号链接与 canonical 路径扫描回归测试。
//!
//! 验证“扫描根 canonicalize 一次 + 非符号链接直接拼接 canonical 父目录 + 仅符号链接走 canonicalize”
//! 的遍历优化与原有 `std::fs::canonicalize` 逐路径解析语义完全一致：
//! - 普通嵌套目录与经符号链接根进入时返回的路径等于 `std::fs::canonicalize`；
//! - 符号链接 `.cj` 文件与子目录解析到真实目标路径（不保留链接路径），并正确去重；
//! - 链接环 / 自环 / 断链不死循环、不伪装成 read-dir 错误；
//! - 指向扫描根外或排除目录（target/.hidden 等）的链接仍被拒绝，consumer scope 边界不被链接穿透。

use gitnexus_cangjie::project::{
    build_project_model_with_options, discover_source_files, CangjieProjectOptions,
};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

fn temp_root(name: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "cl-symlink-scan-{}-{name}-{nanos}-{seq}",
        std::process::id()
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

fn canonical_set<I>(paths: I) -> BTreeSet<PathBuf>
where
    I: IntoIterator<Item = PathBuf>,
{
    paths.into_iter().collect()
}

fn assert_all_canonical(paths: &[PathBuf]) {
    for path in paths {
        let real = path
            .canonicalize()
            .unwrap_or_else(|e| panic!("returned path {:?} must exist: {e}", path));
        assert_eq!(
            path, &real,
            "discovery/project path must already be canonical: {:?} vs {:?}",
            path, real
        );
    }
}

#[test]
fn nested_directories_produce_std_canonicalize_paths() {
    let base = temp_root("nested");
    let src = base.join("real_project/src");
    write(&src.join("main.cj"), "package app\n");
    write(&src.join("a/b/c/deep.cj"), "package app.a\n");
    write(&src.join("a/other.cj"), "package app.a\n");
    write(&src.join("notes.txt"), "not cangjie\n");
    write(&src.join(".hidden/secret.cj"), "package hidden\n");
    write(&src.join("target/skip.cj"), "package target\n");
    write(&src.join("evidence/skip.cj"), "package evidence\n");

    // 经符号链接别名传入扫描根（macOS 的 /var -> /private/var 也同样被覆盖），
    // 期望输出与 std::fs::canonicalize 完全一致。
    #[cfg(unix)]
    let entry_root = {
        let alias = base.join("alias_src");
        std::os::unix::fs::symlink(&src, &alias).unwrap();
        alias
    };
    #[cfg(not(unix))]
    let entry_root = src.clone();

    let discovery = discover_source_files(&entry_root);
    assert!(discovery.errors.is_empty(), "{:?}", discovery.errors);
    assert_all_canonical(&discovery.files);

    let expected: BTreeSet<PathBuf> = ["main.cj", "a/b/c/deep.cj", "a/other.cj"]
        .iter()
        .map(|rel| src.join(rel).canonicalize().unwrap())
        .collect();
    assert_eq!(canonical_set(discovery.files), expected);
    let _ = std::fs::remove_dir_all(base);
}

#[cfg(unix)]
#[test]
fn symlinked_files_and_dirs_resolve_to_canonical_targets_and_dedup_in_model() {
    use std::os::unix::fs::symlink;
    let root = temp_root("link-resolve");
    write(
        &root.join("cjpm.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nsrc-dir = \"src\"\n",
    );
    let src = root.join("src");
    write(&src.join("pkg/one.cj"), "package pkg\nfunc one() {}\n");
    write(&src.join("pkg/sub/two.cj"), "package pkg\nfunc two() {}\n");
    write(
        &src.join("other/three.cj"),
        "package pkg\nfunc three() {}\n",
    );

    // 目录链接指向扫描根内子目录、文件链接指向已能到达的 .cj 文件。
    symlink("pkg/sub", src.join("alias_sub")).unwrap();
    symlink("pkg/one.cj", src.join("alias_one.cj")).unwrap();
    symlink("pkg/sub/two.cj", src.join("pkg/alias_two.cj")).unwrap();

    let discovery = discover_source_files(&src);
    assert!(discovery.errors.is_empty(), "{:?}", discovery.errors);
    assert_all_canonical(&discovery.files);

    let expected_targets: BTreeSet<PathBuf> = ["pkg/one.cj", "pkg/sub/two.cj", "other/three.cj"]
        .iter()
        .map(|rel| src.join(rel).canonicalize().unwrap())
        .collect();
    let got_set: BTreeSet<PathBuf> = discovery.files.iter().cloned().collect();
    assert_eq!(
        got_set, expected_targets,
        "symlink entries must surface canonical target paths, never alias paths: {:?}",
        discovery.files
    );

    // build_project_model 按 canonical 真实路径去重，source_files 不含重复项或链接别名路径。
    let project =
        build_project_model_with_options(&root, &CangjieProjectOptions::default()).unwrap();
    assert!(
        project.discovery_errors.is_empty(),
        "{:?}",
        project.discovery_errors
    );
    assert_all_canonical(&project.source_files);
    let unique: BTreeSet<&PathBuf> = project.source_files.iter().collect();
    assert_eq!(
        unique.len(),
        project.source_files.len(),
        "source_files must be deduped"
    );
    assert_eq!(
        canonical_set(project.source_files.clone()),
        expected_targets,
        "project model source_files must be exactly the canonical targets"
    );
    let _ = std::fs::remove_dir_all(root);
}

#[cfg(unix)]
#[test]
fn symlink_cycles_and_dangling_links_terminate_without_errors() {
    use std::os::unix::fs::symlink;
    let root = temp_root("link-cycles");
    write(
        &root.join("cjpm.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nsrc-dir = \".\"\n",
    );
    write(&root.join("main.cj"), "package app\nfunc main() {}\n");
    write(&root.join("sub/lib.cj"), "package app\nfunc lib() {}\n");

    // 1) 指向 "." 的自环目录链接（与 project_scope 既有语义一致）；
    // 2) 指回上层的环；3) 互相指向的 ELOOP 死链环；4) 断链文件与断链目录。
    symlink(".", root.join("self_loop")).unwrap();
    symlink("..", root.join("sub/up_loop")).unwrap();
    symlink("loop_b", root.join("loop_a")).unwrap();
    symlink("loop_a", root.join("loop_b")).unwrap();
    symlink("missing_target.cj", root.join("sub/dangling.cj")).unwrap();
    symlink("missing_dir", root.join("dangling_dir")).unwrap();

    let discovery = discover_source_files(&root);
    assert!(discovery.errors.is_empty(), "{:?}", discovery.errors);
    assert_all_canonical(&discovery.files);
    let expected: BTreeSet<PathBuf> = ["main.cj", "sub/lib.cj"]
        .iter()
        .map(|rel| root.join(rel).canonicalize().unwrap())
        .collect();
    assert_eq!(canonical_set(discovery.files.clone()), expected);

    let project =
        build_project_model_with_options(&root, &CangjieProjectOptions::default()).unwrap();
    assert!(
        project.discovery_errors.is_empty(),
        "{:?}",
        project.discovery_errors
    );
    assert_eq!(canonical_set(project.source_files), expected);
    let _ = std::fs::remove_dir_all(root);
}

#[cfg(unix)]
#[test]
fn symlinks_cannot_escape_scan_root_or_reach_excluded_targets() {
    use std::os::unix::fs::symlink;
    let base = temp_root("link-confinement");
    let project = base.join("project");
    let outside = base.join("outside");
    write(
        &project.join("cjpm.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nsrc-dir = \"src\"\n",
    );
    write(&project.join("src/main.cj"), "package app\n");
    write(&outside.join("secret.cj"), "package secret\n");
    write(&outside.join("cjpm.toml"), "[package]\nname = \"secret\"\n");

    let src = project.join("src");
    symlink("../../outside", src.join("escape_dir")).unwrap();
    symlink("../../outside/secret.cj", src.join("escape_file.cj")).unwrap();

    // 指向扫描根内部但被排除目录（target / 点开头的隐藏目录）的符号链接同样必须拒绝。
    write(&src.join("target/hidden/h.cj"), "package h\n");
    write(&src.join(".cache_hidden/h2.cj"), "package h2\n");
    symlink("target/hidden", src.join("alias_target")).unwrap();
    symlink(".cache_hidden", src.join("alias_hidden")).unwrap();

    let discovery = discover_source_files(&src);
    assert!(discovery.errors.is_empty(), "{:?}", discovery.errors);
    let expected: BTreeSet<PathBuf> = [src.join("main.cj").canonicalize().unwrap()]
        .into_iter()
        .collect();
    assert_eq!(
        canonical_set(discovery.files),
        expected,
        "escape links and excluded-dir links must both be rejected"
    );

    let model =
        build_project_model_with_options(&project, &CangjieProjectOptions::default()).unwrap();
    assert_eq!(canonical_set(model.source_files), expected);
    let _ = std::fs::remove_dir_all(base);
}

#[cfg(unix)]
#[test]
fn consumer_scope_scans_reject_links_pointing_outside_scope_root() {
    use std::os::unix::fs::symlink;
    let root = temp_root("consumer-scope-links");
    write(
        &root.join("cjpm.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nsrc-dir = \"src\"\n",
    );
    write(&root.join("src/main.cj"), "package app\n");
    write(&root.join("examples/consumer.cj"), "package consumer\n");
    write(
        &root.join("templates/cjpm.toml"),
        "[package]\nname = \"tpl\"\nversion = \"0.1.0\"\nsrc-dir = \".\"\n",
    );
    write(&root.join("templates/other.cj"), "package tpl\n");

    // 若被跟随，examples 扫描会把项目根 cjpm.toml / src/main.cj / templates 全部算进 consumer。
    symlink("..", root.join("examples/to_project_root")).unwrap();
    symlink("../templates", root.join("examples/to_templates")).unwrap();

    // 默认未启用 consumer：只统计 examples 自身内容，不被跨 scope 链接污染。
    let default_model =
        build_project_model_with_options(&root, &CangjieProjectOptions::default()).unwrap();
    let examples = default_model
        .unindexed_consumers
        .iter()
        .find(|c| c.path == "examples")
        .expect("examples consumer must be reported");
    assert_eq!(examples.source_file_count, 1, "{examples:?}");
    assert_eq!(examples.nested_manifest_count, 0, "{examples:?}");
    assert_eq!(examples.manifest_path, None);
    let templates = default_model
        .unindexed_consumers
        .iter()
        .find(|c| c.path == "templates")
        .expect("templates consumer must be reported");
    assert_eq!(templates.source_file_count, 1, "{templates:?}");
    assert_eq!(templates.nested_manifest_count, 1, "{templates:?}");

    // 显式启用 examples：只索引 consumer.cj，不索引 templates/other.cj 或根目录其它散落文件。
    let opted = build_project_model_with_options(
        &root,
        &CangjieProjectOptions::with_consumer_scopes(["examples"]),
    )
    .unwrap();
    assert!(
        opted.discovery_errors.is_empty(),
        "{:?}",
        opted.discovery_errors
    );
    assert_all_canonical(&opted.source_files);
    let expected: BTreeSet<PathBuf> = ["src/main.cj", "examples/consumer.cj"]
        .iter()
        .map(|rel| root.join(rel).canonicalize().unwrap())
        .collect();
    assert_eq!(canonical_set(opted.source_files), expected);
    let _ = std::fs::remove_dir_all(root);
}

// ---------------------------------------------------------------------------
// 无 search(+x) 权限的可列目录与超长路径（ENAMETOOLONG）跳过行为对齐 canonicalize 基线
// ---------------------------------------------------------------------------

#[cfg(unix)]
fn baseline_excluded_name(name: &str) -> bool {
    name.starts_with('.')
        || matches!(
            name,
            "target" | "evidence" | "artifacts" | "snapshot" | "node_modules"
        )
}

/// 逐路径 `canonicalize()` 的原始基线遍历（无任何快速路径），用于断言优化后扫描结果完全一致。
#[cfg(unix)]
fn baseline_canonicalize_scan(root_dir: &Path) -> (BTreeSet<PathBuf>, Vec<String>) {
    let root = root_dir
        .canonicalize()
        .unwrap_or_else(|_| root_dir.to_path_buf());
    let mut files = BTreeSet::new();
    let mut errors = Vec::new();
    let mut visited = BTreeSet::new();
    baseline_canonicalize_walk(&root, &root, &mut files, &mut errors, &mut visited);
    (files, errors)
}

#[cfg(unix)]
fn baseline_canonicalize_walk(
    root: &Path,
    dir: &Path,
    files: &mut BTreeSet<PathBuf>,
    errors: &mut Vec<String>,
    visited: &mut BTreeSet<PathBuf>,
) {
    if !visited.insert(dir.to_path_buf()) {
        return;
    }
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) => {
            errors.push(format!("read-dir-error: {error}"));
            return;
        }
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                errors.push(format!("dir-entry-error: {error}"));
                continue;
            }
        };
        let entry_path = entry.path();
        let name = entry_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if baseline_excluded_name(&name) {
            continue;
        }
        let Some(real) = entry_path.canonicalize().ok() else {
            continue;
        };
        let Ok(relative) = real.strip_prefix(root) else {
            continue;
        };
        if relative
            .iter()
            .any(|part| baseline_excluded_name(&part.to_string_lossy()))
        {
            continue;
        }
        if real.is_dir() {
            baseline_canonicalize_walk(root, &real, files, errors, visited);
        } else if real.extension().map(|e| e == "cj").unwrap_or(false) {
            files.insert(real);
        }
    }
}

/// Drop 守卫：无论测试正常结束还是断言 panic，都先恢复目录权限再清理临时目录。
#[cfg(unix)]
struct LockedDirCleanup {
    locked_dir: PathBuf,
    temp_base: PathBuf,
}

#[cfg(unix)]
impl Drop for LockedDirCleanup {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&self.locked_dir, std::fs::Permissions::from_mode(0o755));
        let _ = std::fs::remove_dir_all(&self.temp_base);
    }
}

#[cfg(unix)]
#[test]
fn listable_directory_without_search_permission_skips_entries_like_canonicalize() {
    use std::os::unix::fs::PermissionsExt;

    extern "C" {
        fn geteuid() -> u32;
    }

    let base = temp_root("no-search-perm");
    let locked_dir = base.join("src/locked");
    let cleanup = LockedDirCleanup {
        locked_dir: locked_dir.clone(),
        temp_base: base.clone(),
    };

    write(
        &base.join("cjpm.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nsrc-dir = \".\"\n",
    );
    write(&base.join("main.cj"), "package app\nfunc main() {}\n");
    write(&base.join("src/keep/ok.cj"), "package keep\nfunc ok() {}\n");
    write(&locked_dir.join("secret.cj"), "package secret\n");
    write(&locked_dir.join("nested/deep.cj"), "package deep\n");

    // root（geteuid == 0）绕过目录 search 权限位，不会触发 EACCES，直接跳过。
    if unsafe { geteuid() } == 0 {
        drop(cleanup);
        return;
    }

    std::fs::set_permissions(&locked_dir, std::fs::Permissions::from_mode(0o444)).unwrap();

    // 前置条件核实：目录本身可读可列（read_dir 成功），但其子项 stat 与 canonicalize 都失败（EACCES）。
    let listed: Vec<_> = std::fs::read_dir(&locked_dir)
        .expect("0444 directory is still listable")
        .collect();
    assert_eq!(
        listed.len(),
        2,
        "readdir must still list entries inside 0444 dir"
    );
    let secret_path = locked_dir.join("secret.cj");
    assert!(std::fs::metadata(&secret_path).is_err());
    assert!(secret_path.canonicalize().is_err());

    let discovery = discover_source_files(&base);
    let (expected_files, expected_errors) = baseline_canonicalize_scan(&base);
    assert!(
        discovery.errors.is_empty(),
        "0444 directory is listable so no discovery errors expected: {:?}",
        discovery.errors
    );
    assert!(expected_errors.is_empty(), "{expected_errors:?}");
    assert_eq!(canonical_set(discovery.files.clone()), expected_files);
    assert_all_canonical(&discovery.files);

    let expected_model_files: BTreeSet<PathBuf> = ["main.cj", "src/keep/ok.cj"]
        .iter()
        .map(|rel| base.join(rel).canonicalize().unwrap())
        .collect();
    assert_eq!(
        canonical_set(discovery.files.clone()),
        expected_model_files,
        "entries without search permission must be skipped, matching canonicalize baseline"
    );

    let model = build_project_model_with_options(&base, &CangjieProjectOptions::default()).unwrap();
    assert!(
        model.discovery_errors.is_empty(),
        "{:?}",
        model.discovery_errors
    );
    assert_eq!(canonical_set(model.source_files), expected_model_files);

    let mut report = gitnexus_cangjie::graph::CangjieAnalysisReport::default();
    gitnexus_cangjie::graph::merge_discovery_into_analysis(&mut report, &discovery, &base);
    assert!(
        report.complete,
        "no discovery errors => analysis.complete == true"
    );

    #[cfg(feature = "tree-sitter-cangjie")]
    {
        let output = gitnexus_cangjie::graph::inspect_cangjie_project(&base).unwrap();
        assert!(
            output.analysis.complete,
            "analysis.complete must remain true like baseline: {:?}",
            output.analysis
        );
        let source_nodes = output
            .nodes
            .iter()
            .filter(|n| n.kind == gitnexus_cangjie::graph::NodeKind::SourceFile)
            .count();
        assert_eq!(
            source_nodes, 2,
            "locked directory must not add sourceFile nodes"
        );
    }

    drop(cleanup);
}

#[cfg(unix)]
#[test]
fn overlong_nested_paths_are_skipped_like_canonicalize() {
    let base = temp_root("enametoolong");
    let base_canon = base.canonicalize().unwrap();
    let src = base_canon.join("src");
    write(&src.join("keep.cj"), "package app\nfunc keep() {}\n");

    // macOS MAXPATHLEN=1024，Linux PATH_MAX=4096。
    let path_max: usize = if cfg!(target_os = "macos") {
        1024
    } else {
        4096
    };

    // 单次绝对路径 mkdir 会 ENAMETOOLONG；改用子 shell 逐级相对路径 mkdir && cd 创建超深目录。
    // 每个目录名不以 '.' 开头且非排除目录，避免排除规则干扰断言。
    let mut rel_script = String::from("mkdir deep_root && cd deep_root");
    let mut levels = Vec::new();
    let mut projected_len = src.join("deep_root").as_os_str().len();
    let mut idx = 0usize;
    while projected_len < path_max + 128 {
        let name = format!("lv{idx:03}_{}", "x".repeat(60));
        projected_len += 1 + name.len();
        rel_script.push_str(&format!(" && mkdir '{name}' && cd '{name}'"));
        levels.push(name);
        idx += 1;
    }
    rel_script.push_str(" && printf 'package deep\\n' > overlong.cj");
    let status = std::process::Command::new("sh")
        .arg("-c")
        .arg(&rel_script)
        .current_dir(&src)
        .status()
        .expect("failed to spawn sh for deep dir creation");
    assert!(status.success(), "deep directory creation failed: {status}");

    // 第一层放一个浅而可达的 .cj，验证扫描并未在深层中途整体放弃。
    write(
        &src.join("deep_root").join(&levels[0]).join("mid.cj"),
        "package mid\nfunc mid() {}\n",
    );

    let mut deep_dir = src.join("deep_root");
    for level in &levels {
        deep_dir.push(level);
    }
    let overlong_file = deep_dir.join("overlong.cj");
    assert!(
        overlong_file.as_os_str().len() >= path_max,
        "constructed path must exceed PATH_MAX ({})",
        path_max
    );
    assert!(std::fs::metadata(&overlong_file).is_err());
    assert!(
        overlong_file.canonicalize().is_err(),
        "canonicalize on overlong path must fail with ENAMETOOLONG"
    );

    // 通过相对路径逐层 cd 验证 overlong.cj 确实真实存在于磁盘上。
    let mut verify_script = String::from("cd deep_root");
    for level in &levels {
        verify_script.push_str(&format!(" && cd '{level}'"));
    }
    verify_script.push_str(" && test -f overlong.cj");
    let verified = std::process::Command::new("sh")
        .arg("-c")
        .arg(&verify_script)
        .current_dir(&src)
        .status()
        .expect("failed to spawn sh for deep file verification");
    assert!(
        verified.success(),
        "overlong.cj must really exist on disk inside deep dirs"
    );

    let discovery = discover_source_files(&src);
    let (expected_files, expected_errors) = baseline_canonicalize_scan(&src);
    assert!(
        discovery.errors.is_empty(),
        "overlong entries must be skipped silently like canonicalize: {:?}",
        discovery.errors
    );
    assert!(expected_errors.is_empty(), "{expected_errors:?}");
    assert_eq!(canonical_set(discovery.files.clone()), expected_files);
    assert_all_canonical(&discovery.files);

    let expected_set: BTreeSet<PathBuf> = [
        src.join("keep.cj").canonicalize().unwrap(),
        src.join("deep_root")
            .join(&levels[0])
            .join("mid.cj")
            .canonicalize()
            .unwrap(),
    ]
    .into_iter()
    .collect();
    assert_eq!(
        canonical_set(discovery.files.clone()),
        expected_set,
        "only keep.cj and shallow mid.cj should be discovered; overlong.cj must be skipped"
    );

    let _ = std::fs::remove_dir_all(&base);
}
