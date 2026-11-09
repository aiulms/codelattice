//! 发现阶段错误可见性回归测试。
//!
//! 背景：`collect_cj_files` 曾用 `Err(_) => return Ok(())` 吞掉 `read_dir`
//! 失败、用 `entries.flatten()` 吞掉 DirEntry 失败，导致 `chmod 000` 子目录
//! 被当成"不存在"，分析报告仍声称 `complete=true`（部分扫描伪装完整）。
//!
//! 本文件同时覆盖：
//! - 真实内核 EACCES（普通用户）与特权环境下的确定性故障注入；
//! - 发现错误进入 `analysis.failedFiles[stage="discovery"]` 且 `complete=false`；
//! - 同一文件不会既算 `analyzedFiles` 又算 `failedFiles`；
//! - 完全可读项目的负向对照（无发现错误、完整性不变）。
//!
//! # 运行
//!
//! ```sh
//! cargo test -p gitnexus-cangjie --features tree-sitter-cangjie --test discovery_errors -- --nocapture
//! ```

#![cfg(feature = "tree-sitter-cangjie")]

use gitnexus_cangjie::graph::inspect_cangjie_project;
use gitnexus_cangjie::project::{
    build_project_model, discover_project_source_files, discover_source_files, list_source_files,
    TEST_FAIL_READ_DIR_ENV,
};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

const BLOCKED_RELATIVE: &str = "src/blocked";
const MAIN_RELATIVE: &str = "src/main.cj";
const HIDDEN_RELATIVE: &str = "src/blocked/hidden.cj";

fn fixture_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("fixtures")
        .join("cangjie")
        .join(name)
}

/// 同一测试二进制内的 env 变更串行化；两个 env 场景合并在一个 `#[test]` 里，
/// 该锁只是防御后续再拆测试时出现并发写环境变量。
fn env_lock() -> MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 临时项目，Drop 时尽力恢复权限并递归删除（panic 路径也能清理）。
struct TempProject {
    root: PathBuf,
}

impl TempProject {
    fn new(tag: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let unique = format!(
            "codelattice-cangjie-discovery-{tag}-{}-{}-{}",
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
        // chmod 000 会让递归删除失败；先兜底恢复该用例用到的目录。
        set_dir_mode(&self.root.join(BLOCKED_RELATIVE), 0o755);
        let _ = fs::remove_dir_all(&self.root);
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
        // 本仓 edition 为 2021，set_var 仍是安全函数；仅作用于测试进程。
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

#[cfg(unix)]
fn set_dir_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    if path.exists() {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("chmod");
    }
}

#[cfg(not(unix))]
fn set_dir_mode(_path: &Path, _mode: u32) {}

#[cfg(unix)]
fn dir_mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path)
        .expect("metadata for mode guard")
        .permissions()
        .mode()
        & 0o777
}

/// `chmod 000` 守卫：构造时切到目标模式，Drop 时恢复原模式。
#[cfg(unix)]
struct DirModeGuard {
    path: PathBuf,
    original_mode: u32,
}

#[cfg(unix)]
impl DirModeGuard {
    fn new(path: &Path, mode: u32) -> Self {
        let original_mode = dir_mode(path);
        set_dir_mode(path, mode);
        Self {
            path: path.to_path_buf(),
            original_mode,
        }
    }
}

#[cfg(unix)]
impl Drop for DirModeGuard {
    fn drop(&mut self) {
        set_dir_mode(&self.path, self.original_mode);
    }
}

fn write_temp_project(root: &Path) {
    fs::write(
        root.join("cjpm.toml"),
        "[package]\nname = \"discovery_errors\"\nversion = \"0.1.0\"\nsrc-dir = \"src\"\n",
    )
    .expect("write cjpm.toml");
    fs::create_dir_all(root.join(BLOCKED_RELATIVE)).expect("create blocked dir");
    fs::write(
        root.join(MAIN_RELATIVE),
        "package discovery_errors\n\npublic func main(): Int64 {\n    return 0\n}\n",
    )
    .expect("write main.cj");
    fs::write(
        root.join(HIDDEN_RELATIVE),
        "package discovery_errors.blocked\n\npublic func hidden(): Int64 {\n    return 1\n}\n",
    )
    .expect("write hidden.cj");
}

/// 断言发现 API 记录了 blocked 目录错误，且没有把不可读树当成空目录。
fn assert_discovery_reports_blocked(root: &Path, branch: &str) {
    let discovery = discover_source_files(&root.join("src"));
    assert!(
        !discovery.errors.is_empty(),
        "[{branch}] blocked dir must produce discovery errors, got {:?}",
        discovery.errors
    );
    assert!(
        discovery
            .errors
            .iter()
            .any(|error| error.path.contains("blocked")),
        "[{branch}] expected an error for src/blocked: {:?}",
        discovery.errors
    );
    assert!(
        discovery
            .errors
            .iter()
            .all(|error| error.reason.starts_with("read-dir-error:")),
        "[{branch}] discovery reasons must be prefixed: {:?}",
        discovery.errors
    );
    // 部分可读树：main.cj 仍被发现，blocked 里的文件不得被报告为已发现。
    assert!(
        discovery.files.iter().any(|file| file.ends_with("main.cj")),
        "[{branch}] main.cj should still be discovered: {:?}",
        discovery.files
    );
    assert!(
        !discovery
            .files
            .iter()
            .any(|file| file.ends_with("hidden.cj")),
        "[{branch}] hidden.cj must not be silently reported: {:?}",
        discovery.files
    );

    // 项目级汇总 API 与包模型遍历口径一致；`build_project_model` 保持
    // 旧行为（忽略错误），错误只从带回报的 API 暴露。
    let project = build_project_model(root).expect("build project model");
    assert!(
        project
            .source_files
            .iter()
            .any(|file| file.ends_with("main.cj")),
        "[{branch}] project model should keep readable files"
    );
    let combined = discover_project_source_files(&project);
    assert!(
        combined
            .errors
            .iter()
            .any(|error| error.path.contains("blocked")),
        "[{branch}] project-level discovery must surface blocked dir: {:?}",
        combined.errors
    );
}

/// 断言分析报告把发现错误并入 failedFiles，并保持 analyzed/failed 不相交。
fn assert_analysis_reports_discovery_failure(root: &Path, branch: &str) {
    let graph = inspect_cangjie_project(root).expect("inspect should still succeed");
    let analysis = &graph.analysis;

    assert!(
        !analysis.complete,
        "[{branch}] partial scan must not report complete: {analysis:?}"
    );
    assert!(
        analysis
            .failed_files
            .iter()
            .any(|failure| failure.stage == "discovery" && failure.file == BLOCKED_RELATIVE),
        "[{branch}] expected failedFiles[stage=discovery] for {BLOCKED_RELATIVE}: {:?}",
        analysis.failed_files
    );
    assert!(
        analysis
            .reasons
            .iter()
            .any(|reason| reason.contains(BLOCKED_RELATIVE) && reason.contains("discovery")),
        "[{branch}] reasons must mention the discovery failure: {:?}",
        analysis.reasons
    );
    assert!(
        analysis
            .analyzed_files
            .iter()
            .any(|file| file == MAIN_RELATIVE),
        "[{branch}] readable main.cj should be analyzed: {:?}",
        analysis.analyzed_files
    );
    assert!(
        !analysis
            .analyzed_files
            .iter()
            .any(|file| file.ends_with("hidden.cj")),
        "[{branch}] unreadable hidden.cj must not be reported as analyzed: {:?}",
        analysis.analyzed_files
    );
    assert!(
        analysis
            .discovered_files
            .iter()
            .any(|file| file == MAIN_RELATIVE),
        "[{branch}] discoveredFiles must include readable files: {:?}",
        analysis.discovered_files
    );
    // 同一路径不得既算 analyzed 又算 failed。
    for failure in &analysis.failed_files {
        assert!(
            !analysis
                .analyzed_files
                .iter()
                .any(|analyzed| analyzed == &failure.file),
            "[{branch}] {} counted as both analyzed and failed",
            failure.file
        );
    }

    // 下游（MCP）只信任该 JSON 报告，字段名与 stage 值必须稳定。
    let json = serde_json::to_value(analysis).expect("serialize analysis report");
    assert_eq!(json["complete"], false, "[{branch}] JSON complete");
    let failed = json["failedFiles"]
        .as_array()
        .unwrap_or_else(|| panic!("[{branch}] failedFiles must be an array: {json}"));
    assert!(
        failed
            .iter()
            .any(|entry| entry["stage"] == "discovery" && entry["file"] == BLOCKED_RELATIVE),
        "[{branch}] JSON failedFiles contract: {json}"
    );
}

/// 真实 EACCES 与确定性注入合并为一个测试，避免并发写环境变量。
#[test]
fn discovery_errors_are_reported_and_reach_analysis_report() {
    let _serial = env_lock();
    let temp = TempProject::new("eacces");
    write_temp_project(&temp.root);
    let blocked = temp.root.join(BLOCKED_RELATIVE);

    // --- 分支 1：真实内核 EACCES（普通用户）---
    #[cfg(unix)]
    let real_denied = {
        let mode_guard = DirModeGuard::new(&blocked, 0o000);
        let denied = fs::read_dir(&blocked).is_err();
        if denied {
            println!("[discovery_errors] branch=real-EACCES（内核确实拒绝 read_dir(chmod 000)）");
            assert_discovery_reports_blocked(&temp.root, "real-EACCES");
            assert_analysis_reports_discovery_failure(&temp.root, "real-EACCES");
        } else {
            println!(
                "[discovery_errors] branch=real-EACCES probe=readable（特权环境仍可读，将改用注入）"
            );
        }
        drop(mode_guard); // 恢复权限，进入可读目录的注入场景
        denied
    };
    #[cfg(not(unix))]
    let real_denied = false;

    // --- 分支 2：确定性注入（目录此时可读，错误只能来自注入）---
    println!(
        "[discovery_errors] branch=injection env={TEST_FAIL_READ_DIR_ENV} real_eacces={real_denied}"
    );
    {
        let needle = blocked.to_string_lossy().to_string();
        let env_guard = EnvGuard::set(TEST_FAIL_READ_DIR_ENV, &needle);

        // 直接证明 hook 生效：目录可读，但 read_dir 被合成为失败。
        let injected = discover_source_files(&blocked);
        assert!(
            injected.files.is_empty(),
            "injected dir must not yield files: {:?}",
            injected.files
        );
        assert!(
            injected
                .errors
                .iter()
                .any(|error| error.reason.contains("injected")),
            "fault injection did not fire: {:?}",
            injected.errors
        );

        assert_discovery_reports_blocked(&temp.root, "injection");
        assert_analysis_reports_discovery_failure(&temp.root, "injection");

        // 旧 API 保持兼容：仍返回可发现的文件，只是不暴露错误。
        let legacy = list_source_files(&temp.root.join("src")).expect("legacy list_source_files");
        assert!(legacy.iter().any(|file| file.ends_with("main.cj")));
        assert!(!legacy.iter().any(|file| file.ends_with("hidden.cj")));

        drop(env_guard);
    }

    // --- 负向对照：权限/环境恢复后，同一项目必须回到完整分析 ---
    let restored = inspect_cangjie_project(&temp.root).expect("inspect after restore");
    assert!(
        restored.analysis.complete,
        "restored project must be complete: {:?}",
        restored.analysis
    );
    assert!(
        restored.analysis.failed_files.is_empty(),
        "restored project must have no failures: {:?}",
        restored.analysis.failed_files
    );
    assert!(
        restored
            .analysis
            .analyzed_files
            .iter()
            .any(|file| file == HIDDEN_RELATIVE),
        "restored project should analyze hidden.cj too: {:?}",
        restored.analysis.analyzed_files
    );
}

/// 完全可读项目：发现错误为空，完整性保持 complete。
#[test]
fn readable_project_has_empty_discovery_errors_and_complete_analysis() {
    let root = fixture_path("cjpm-basic");
    let discovery = discover_source_files(&root.join("src"));
    assert!(
        discovery.errors.is_empty(),
        "readable fixture must have no discovery errors: {:?}",
        discovery.errors
    );
    assert!(discovery.files.iter().any(|file| file.ends_with("main.cj")));

    let graph = inspect_cangjie_project(&root).expect("inspect readable fixture");
    assert!(
        graph.analysis.complete,
        "readable fixture must stay complete: {:?}",
        graph.analysis
    );
    assert!(
        graph.analysis.failed_files.is_empty(),
        "readable fixture must have no failed files: {:?}",
        graph.analysis.failed_files
    );
    assert!(
        !graph
            .analysis
            .reasons
            .iter()
            .any(|reason| reason.contains("discovery")),
        "no discovery reason expected: {:?}",
        graph.analysis.reasons
    );
    assert!(
        graph
            .analysis
            .analyzed_files
            .iter()
            .any(|file| file == MAIN_RELATIVE),
        "main.cj should be analyzed: {:?}",
        graph.analysis.analyzed_files
    );
}
