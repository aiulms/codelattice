//! Review5 R1 — 显式分析根是边界，不得向上扩大。
//!
//! 反例：empty-child 没有 `.m`，父目录有 Sibling.m。旧实现从 empty-child
//! 向上搜索并把父目录符号当成分析结果，scopeContract 声称覆盖 requested root。
//! 契约：按指定根分析（`discover_objc_project`，不回溯）与"找根建议"
//! （`find_objc_project_root`）分离；空目录不触发向上扫描。
#![cfg(feature = "tree-sitter-objc")]

use gitnexus_objc::{
    analyze_objc_project, analyze_objc_project_typed, discover_objc_project,
    find_objc_project_root, ObjcAnalysisError,
};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

struct TempTree {
    root: PathBuf,
}

impl TempTree {
    fn new(tag: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let unique = format!(
            "codelattice-objc-root-{tag}-{}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::SeqCst),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("system clock")
                .as_nanos()
        );
        let root = std::env::temp_dir().join(unique);
        fs::create_dir_all(&root).expect("create temp root");
        Self { root }
    }
}

impl Drop for TempTree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn explicit_root_does_not_climb_to_parent() {
    let tree = TempTree::new("climb");
    fs::write(
        tree.root.join("Sibling.m"),
        "int outsideOnly(void) { return 1; }\n",
    )
    .expect("write Sibling.m");
    let empty_child = tree.root.join("empty-child");
    fs::create_dir_all(&empty_child).expect("create empty-child");

    // 按显式根分析：empty-child 下无 ObjC 源 → 如实失败，不返回父目录符号。
    let error = analyze_objc_project_typed(&empty_child).expect_err("空目录不得返回成功分析");
    assert!(
        matches!(error, ObjcAnalysisError::ProjectNotFound(_)),
        "{error}"
    );
    assert!(
        error
            .to_string()
            .contains(&empty_child.display().to_string()),
        "错误信息应指向请求根：{error}"
    );

    // 发现模型同样只在请求根之下。
    let project = discover_objc_project(&empty_child);
    assert!(project.source_files.is_empty());
    assert!(project.objective_cpp_files.is_empty());
    assert_eq!(
        project.root.canonicalize().unwrap(),
        empty_child.canonicalize().unwrap()
    );

    // 对照：父目录作为显式根时 Sibling.m 正常入图，root == 父目录。
    let parent_analysis = analyze_objc_project(&tree.root).expect("父根分析成功");
    assert_eq!(
        parent_analysis.root.canonicalize().unwrap(),
        tree.root.canonicalize().unwrap()
    );
    assert!(
        parent_analysis
            .symbols()
            .any(|symbol| symbol.name == "outsideOnly"),
        "父根应包含 Sibling.m 符号"
    );
}

#[test]
fn find_root_suggestion_still_climbs_but_analysis_does_not() {
    let tree = TempTree::new("suggest");
    fs::write(
        tree.root.join("App.m"),
        "@interface App\n@end\n@implementation App\n@end\n",
    )
    .expect("write App.m");
    let child = tree.root.join("sub");
    fs::create_dir_all(&child).expect("create sub");

    // 找根建议：从子目录向上能找到含 .m 的根（独立能力，供语言检测使用）。
    let suggested = find_objc_project_root(&child).expect("建议根存在");
    assert_eq!(
        suggested.root.canonicalize().unwrap(),
        tree.root.canonicalize().unwrap()
    );

    // 但显式分析子目录：不消费建议，直接按请求根扫描（空 → 失败）。
    assert!(matches!(
        analyze_objc_project_typed(&child).expect_err("子目录分析应失败"),
        ObjcAnalysisError::ProjectNotFound(_)
    ));
}

// ---------------------------------------------------------------------------
// Review6 S3 — symlink 根边界
// ---------------------------------------------------------------------------

#[cfg(unix)]
#[test]
fn symlink_to_outside_root_is_not_scanned() {
    use std::os::unix::fs::symlink;

    let external = TempTree::new("external");
    fs::write(
        external.root.join("Escape.m"),
        "int outsideOnly(void) { return 1; }\n",
    )
    .expect("write Escape.m");

    let root = TempTree::new("symlinkroot");
    fs::write(
        root.root.join("Local.m"),
        "int localOnly(void) { return 0; }\n",
    )
    .expect("write Local.m");
    symlink(&external.root, root.root.join("linked")).expect("symlink -> ../external");

    // 显式根分析：根外 Escape.m 不得被扫描（目录链接目标在 canonical root 之外）。
    let analysis = analyze_objc_project(&root.root).expect("分析成功");
    assert!(
        analysis.symbols().all(|symbol| symbol.file == "Local.m"),
        "根外文件不得入图: {:?}",
        analysis
            .symbols()
            .map(|s| s.file.clone())
            .collect::<Vec<_>>()
    );
    assert!(
        !analysis
            .symbols()
            .any(|symbol| symbol.name == "outsideOnly"),
        "根外 outsideOnly 不得被发现"
    );
    // 排除有诊断（link/target/reason），且不降低 complete。
    assert_eq!(analysis.project.excluded_symlinks.len(), 1);
    assert_eq!(analysis.project.excluded_symlinks[0].link, "linked");
    assert_eq!(
        analysis.project.excluded_symlinks[0].reason,
        "symlink-target-outside-root"
    );
    assert!(analysis.report.complete, "边界排除不是失败");
    assert!(
        analysis
            .graph
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.get("kind").and_then(|v| v.as_str())
                == Some("symlink-target-outside-root")),
        "诊断必须记录排除"
    );

    // 文件链接指向根外同样不纳入。
    let root2 = TempTree::new("symlinkfile");
    fs::write(root2.root.join("Real.m"), "int real(void) { return 0; }\n").expect("write Real.m");
    symlink(external.root.join("Escape.m"), root2.root.join("Linked.m")).expect("symlink file");
    let analysis2 = analyze_objc_project(&root2.root).expect("分析成功");
    assert!(
        !analysis2
            .symbols()
            .any(|symbol| symbol.name == "outsideOnly"),
        "根外文件链接不得被发现"
    );
    assert_eq!(analysis2.project.excluded_symlinks.len(), 1);
}

#[cfg(unix)]
#[test]
fn in_root_symlink_alias_dedups_and_root_symlink_works() {
    use std::os::unix::fs::symlink;

    let root = TempTree::new("alias");
    fs::write(
        root.root.join("App.m"),
        "@interface App\n@end\n@implementation App\n@end\n",
    )
    .expect("write App.m");
    // 根内目录别名：alias -> .（同一物理目录）。canonical 去重后 App.m 只出现一次，
    // 不会重复分析，也不构成越界。
    symlink(&root.root.canonicalize().unwrap(), root.root.join("alias")).expect("symlink alias");

    let analysis = analyze_objc_project(&root.root).expect("分析成功");
    let app_files: Vec<String> = analysis
        .symbols()
        .filter(|symbol| symbol.owner.as_deref() == Some("App"))
        .map(|symbol| symbol.file.clone())
        .collect();
    // @interface + @implementation 是两条符号，但都必须来自同一物理文件
    // （别名目录不得造成重复分析/重复文件路径）。
    let unique_files: std::collections::BTreeSet<&str> =
        app_files.iter().map(String::as_str).collect();
    assert_eq!(
        unique_files,
        ["App.m"]
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>(),
        "根内别名按 canonical 去重: {app_files:?}"
    );
    assert_eq!(
        analysis.project.source_files.len(),
        1,
        "别名目录不得使同一文件被重复发现"
    );
    assert!(analysis.project.excluded_symlinks.is_empty());

    // 根本身是符号链接：canonicalize 后正常工作。
    let linked_root = TempTree::new("linkedroot");
    let real_root = linked_root.root.join("real");
    fs::create_dir_all(&real_root).unwrap();
    fs::write(real_root.join("Real.m"), "int realFn(void) { return 1; }\n").expect("write Real.m");
    let entry = linked_root.root.join("entry");
    symlink(&real_root, &entry).expect("root symlink");
    let analysis3 = analyze_objc_project(&entry).expect("符号链接根可正常分析");
    assert!(
        analysis3.symbols().any(|symbol| symbol.name == "realFn"),
        "根本身为符号链接时应正常分析"
    );
    assert!(analysis3.project.excluded_symlinks.is_empty());
}

#[cfg(unix)]
#[test]
fn symlink_cycle_does_not_hang() {
    use std::os::unix::fs::symlink;

    let root = TempTree::new("cycle");
    fs::write(
        root.root.join("App.m"),
        "@interface App\n@end\n@implementation App\n@end\n",
    )
    .expect("write App.m");
    fs::create_dir_all(root.root.join("a")).unwrap();
    fs::create_dir_all(root.root.join("b")).unwrap();
    symlink(&root.root.join("b"), root.root.join("a").join("to-b")).expect("a -> b");
    symlink(&root.root.join("a"), root.root.join("b").join("to-a")).expect("b -> a");

    // 链接环由 canonical visited 防护：分析终止且结果正常。
    let analysis = analyze_objc_project(&root.root).expect("环不应导致挂起或失败");
    assert!(analysis
        .symbols()
        .any(|symbol| symbol.owner.as_deref() == Some("App")));
}

// ---------------------------------------------------------------------------
// 目录排除表（cjgui 实测反例：artifacts/ 副本污染）
// ---------------------------------------------------------------------------

#[test]
fn snapshot_and_evidence_dirs_are_excluded_from_discovery() {
    let tree = TempTree::new("exclude");
    fs::create_dir_all(tree.root.join("src")).unwrap();
    fs::write(
        tree.root.join("src").join("Real.m"),
        "@interface Real\n- (void)realWork;\n@end\n@implementation Real\n- (void)realWork {}\n@end\n",
    )
    .expect("write Real.m");
    // 快照/证据目录里的旧副本：不得进入项目（cjgui 实测 92.8% 副本污染反例）。
    fs::create_dir_all(tree.root.join("artifacts").join("snap-20261001")).unwrap();
    fs::copy(
        tree.root.join("src").join("Real.m"),
        tree.root
            .join("artifacts")
            .join("snap-20261001")
            .join("Real.m"),
    )
    .unwrap();
    fs::create_dir_all(tree.root.join("evidence")).unwrap();
    fs::copy(
        tree.root.join("src").join("Real.m"),
        tree.root.join("evidence").join("Real.m"),
    )
    .unwrap();
    // 点前缀目录（.cjgui）本来就由隐藏目录规则排除，作为对照一并断言。
    fs::create_dir_all(tree.root.join(".cjgui").join("idx")).unwrap();
    fs::copy(
        tree.root.join("src").join("Real.m"),
        tree.root.join(".cjgui").join("idx").join("Real.m"),
    )
    .unwrap();

    let analysis = analyze_objc_project(&tree.root).expect("分析成功");
    let files: Vec<String> = analysis
        .symbols()
        .map(|symbol| symbol.file.clone())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    assert_eq!(
        files,
        vec!["src/Real.m".to_string()],
        "artifacts/evidence/.cjgui 副本不得入图: {files:?}"
    );
    // 头文件候选池同样排除（同一 walk 策略）。
    assert!(
        analysis
            .project
            .header_pool
            .iter()
            .all(|path| !path.to_string_lossy().contains("artifacts")
                && !path.to_string_lossy().contains("evidence")),
        "header_pool 不得包含排除目录"
    );
}
