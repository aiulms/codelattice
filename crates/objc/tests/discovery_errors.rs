//! Review5 R2 — ObjC 发现阶段错误进入统一完整性报告。
//!
//! 反例：`blocked/` 子目录在请求期间不可读（或注入等效故障），App.m 可读。
//! 旧实现 `read_dir Err => continue` / `entries.flatten()` 把错误吞掉，
//! 报告仍声称 `complete=true`、`failedFiles=[]`，MCP 返回 complete + no_matches。
//!
//! 契约（与 Cangjie `failedFiles[stage=discovery]` 一致）：
//! - read_dir / 目录项错误保留在 `ObjcProject::discovery_errors`；
//! - 进入报告 `failedFiles[stage="discovery"]`，`complete=false`；
//! - 空结果结论只能是 `no_matches_incomplete_analysis`；
//! - 特权环境下用 `CODELATTICE_TEST_FAIL_READ_DIR` 注入确定性故障。
#![cfg(feature = "tree-sitter-objc")]

use gitnexus_objc::{analyze_objc_project, discover_objc_project, TEST_FAIL_READ_DIR_ENV};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

const BLOCKED_RELATIVE: &str = "blocked";

/// 同一测试二进制内的 env 变更串行化。
fn env_lock() -> MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

struct TempProject {
    root: PathBuf,
}

impl TempProject {
    fn new(tag: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let unique = format!(
            "codelattice-objc-discovery-{tag}-{}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::SeqCst),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("system clock")
                .as_nanos()
        );
        let root = std::env::temp_dir().join(unique);
        fs::create_dir_all(&root).expect("create temp project root");
        Self { root }
    }
}

impl Drop for TempProject {
    fn drop(&mut self) {
        #[cfg(unix)]
        restore_mode(&self.root.join(BLOCKED_RELATIVE));
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[cfg(unix)]
fn restore_mode(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if path.exists() {
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o755));
    }
}

/// 环境变量守卫：测试结束（含 panic）时恢复原值或删除。
struct EnvGuard {
    key: &'static str,
    previous: Option<String>,
}

impl EnvGuard {
    fn set(key: &'static str, value: &str) -> Self {
        let previous = std::env::var(key).ok();
        std::env::set_var(key, value);
        Self { key, previous }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        match &self.previous {
            Some(value) => std::env::set_var(self.key, value),
            None => std::env::remove_var(self.key),
        }
    }
}

#[test]
fn unreadable_subdir_is_recorded_not_swallowed() {
    let _guard = env_lock();
    let project = TempProject::new("blocked");

    // App.m 可读；blocked/ 内有另一个 .m，请求期间不可达。
    fs::write(
        project.root.join("App.m"),
        "@interface App\n@end\n@implementation App\n@end\n",
    )
    .expect("write App.m");
    let blocked = project.root.join(BLOCKED_RELATIVE);
    fs::create_dir_all(&blocked).expect("create blocked");
    fs::write(
        blocked.join("Hidden.m"),
        "@interface Hidden\n@end\n@implementation Hidden\n@end\n",
    )
    .expect("write Hidden.m");

    // 双通道故障：普通用户下真实 chmod 000 生效；特权环境由注入兜底。
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&blocked, fs::Permissions::from_mode(0o000)).expect("chmod 000");
    }
    let _env = EnvGuard::set(
        TEST_FAIL_READ_DIR_ENV,
        &blocked
            .canonicalize()
            .unwrap_or(blocked.clone())
            .display()
            .to_string(),
    );

    let analysis = analyze_objc_project(&project.root).expect("分析不因部分失败而中断");

    // App.m 正常入图（部分可读不等于全部放弃）。
    assert!(
        analysis
            .symbols()
            .any(|symbol| symbol.owner.as_deref() == Some("App")),
        "可读文件必须照常分析"
    );

    // 发现错误进入统一完整性报告：failedFiles[stage=discovery] + complete=false。
    let discovery_failures: Vec<_> = analysis
        .report
        .failed_files
        .iter()
        .filter(|failure| failure.stage == "discovery")
        .collect();
    assert_eq!(
        discovery_failures.len(),
        1,
        "不可读目录必须留 failedFiles 记录"
    );
    assert_eq!(discovery_failures[0].file, BLOCKED_RELATIVE);
    assert!(discovery_failures[0].reason.starts_with("read-dir-error:"));
    assert!(!analysis.report.complete, "发现不完整不得声称 complete");

    // 发现模型本身也保留错误证据。
    let discovered = discover_objc_project(&project.root);
    assert_eq!(discovered.discovery_errors.len(), 1);
    assert_eq!(discovered.discovery_errors[0].path, BLOCKED_RELATIVE);
}

#[test]
fn unreadable_root_yields_incomplete_empty_analysis() {
    let _guard = env_lock();
    let project = TempProject::new("rootblocked");

    // 根目录整体不可读（注入）：无符号 + 不完整 -> no_matches_incomplete_analysis，
    // 而不是"干净的空项目"。
    let _env = EnvGuard::set(
        TEST_FAIL_READ_DIR_ENV,
        &project
            .root
            .canonicalize()
            .unwrap_or_else(|_| project.root.clone())
            .display()
            .to_string(),
    );

    let analysis = analyze_objc_project(&project.root).expect("空项目不是错误");
    assert!(analysis.symbols().count() == 0);
    assert!(!analysis.report.complete);
    assert_eq!(
        analysis.report.no_matches_reason.as_deref(),
        Some("no_matches_incomplete_analysis")
    );
    assert!(
        analysis
            .report
            .failed_files
            .iter()
            .any(|failure| failure.stage == "discovery"),
        "根不可读必须留 discovery 失败"
    );
}

#[test]
fn readable_project_has_no_discovery_failures() {
    // 负向对照：完全可读项目不产生 discovery 错误，完整性不受影响。
    let analysis = analyze("selectors");
    assert!(analysis
        .report
        .failed_files
        .iter()
        .all(|failure| failure.stage != "discovery"));
    assert!(analysis.project.discovery_errors.is_empty());
}

/// fixture 定位（与 common 一致，但本文件不引 mod 以保持独立）。
fn analyze(name: &str) -> gitnexus_objc::ObjcAnalysis {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/objc")
        .join(name);
    analyze_objc_project(&path).unwrap_or_else(|error| panic!("fixture {name} 分析失败: {error}"))
}
