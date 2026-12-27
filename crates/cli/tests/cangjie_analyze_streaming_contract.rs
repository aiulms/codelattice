//! Cangjie CLI `analyze` / `quality` / `summary` 流式序列化与内存瘦身后的输出契约回归。
//!
//! 验证移除整图深拷贝与 `to_string_pretty` 大字符串后：
//! - stdout 仍是与原先逐字节一致的 pretty JSON（2 空格缩进、末尾恰好一个 `\n`）；
//! - full profile 的 `graph` 与顶层 `scopeContract`（同时含 Cangjie 专属字段与通用 sourceBoundary 字段）
//!   及 `metadata` 契约完整；
//! - gitnexus-rc / compact / symbols / webui-snapshot / quality / summary 各路径均正常输出。

#![cfg(feature = "tree-sitter-cangjie")]

use assert_cmd::Command;
use serde_json::Value;
use std::path::{Path, PathBuf};

fn fixture_root(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/cangjie")
        .join(name)
}

fn run_cli(args: &[&str]) -> std::process::Output {
    Command::cargo_bin("codelattice")
        .unwrap()
        .args(args)
        .output()
        .expect("failed to run codelattice")
}

fn parse_stdout_with_single_trailing_newline(output: &std::process::Output) -> Value {
    assert!(
        output.status.success(),
        "command failed: {:?}\nstderr: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    let bytes = &output.stdout;
    assert!(bytes.len() > 2, "stdout too short");
    assert_eq!(bytes.last(), Some(&b'\n'), "stdout must end with a newline");
    assert_ne!(
        bytes[bytes.len() - 2],
        b'\n',
        "stdout must have exactly one trailing newline"
    );
    assert!(
        bytes.starts_with(b"{\n  \""),
        "pretty JSON with 2-space indent"
    );
    serde_json::from_slice(bytes).expect("stdout must be valid JSON")
}

#[test]
fn cangjie_analyze_full_profile_preserves_graph_and_scope_contract() {
    let root = fixture_root("cjpm-workspace");
    let root_str = root.to_string_lossy().to_string();
    let value = parse_stdout_with_single_trailing_newline(&run_cli(&[
        "analyze",
        "--root",
        &root_str,
        "--language",
        "cangjie",
        "--format",
        "json",
        "--profile",
        "full",
    ]));

    assert_eq!(value["language"], "cangjie");
    let nodes = value["graph"]["nodes"]
        .as_array()
        .expect("graph.nodes array");
    let edges = value["graph"]["edges"]
        .as_array()
        .expect("graph.edges array");
    assert!(!nodes.is_empty() && !edges.is_empty());
    assert_eq!(value["summary"]["nodeCount"], nodes.len());
    assert_eq!(value["summary"]["edgeCount"], edges.len());
    assert!(
        value.get("analysisTrace").is_none(),
        "cangjie analyze keeps analysisTrace omitted"
    );

    // graph 内层与顶层均带注入的 scopeContract；顶层 scopeContract 还合并了通用 sourceBoundary 字段。
    assert!(value["graph"]["scopeContract"]["indexedPackages"].is_array());
    assert!(value["graph"]["metadata"]["scopeContract"].is_object());
    assert!(value["scopeContract"]["indexedPackages"].is_array());
    assert!(value["scopeContract"]["unindexedConsumerScopes"].is_array());
    assert!(value["scopeContract"]["sourceBoundary"].is_object());
    assert!(value["scopeContract"]["excludedSourcePrefixes"].is_array());
    assert!(value["metadata"]["scopeContract"].is_object());
}

#[test]
fn cangjie_analyze_profiles_bridge_and_snapshot_stream_identically_valid_json() {
    let root = fixture_root("portable-smoke");
    let root_str = root.to_string_lossy().to_string();

    let bridge = parse_stdout_with_single_trailing_newline(&run_cli(&[
        "analyze",
        "--root",
        &root_str,
        "--language",
        "cangjie",
        "--format",
        "gitnexus-rc",
    ]));
    assert_eq!(bridge["language"], "cangjie");
    assert!(bridge["stats"]["nodeCount"].as_u64().unwrap() > 0);
    assert!(bridge["scopeContract"]["indexedPackages"].is_array());
    assert!(bridge["metadata"]["scopeContract"].is_object());

    let compact = parse_stdout_with_single_trailing_newline(&run_cli(&[
        "analyze",
        "--root",
        &root_str,
        "--language",
        "cangjie",
        "--profile",
        "compact",
    ]));
    assert_eq!(compact["schemaVersion"], "codelattice.analyzeCompact.v1");
    assert!(compact.get("graph").is_none());

    let symbols = parse_stdout_with_single_trailing_newline(&run_cli(&[
        "analyze",
        "--root",
        &root_str,
        "--language",
        "cangjie",
        "--profile",
        "symbols",
        "--profile-page-size",
        "10",
    ]));
    assert_eq!(symbols["schemaVersion"], "codelattice.analyzeSymbols.v1");
    assert!(symbols["symbols"].as_array().unwrap().len() <= 10);

    let snapshot = parse_stdout_with_single_trailing_newline(&run_cli(&[
        "analyze",
        "--root",
        &root_str,
        "--language",
        "cangjie",
        "--format",
        "webui-snapshot",
    ]));
    assert!(snapshot.is_object() && snapshot.as_object().unwrap().len() >= 3);
}

#[test]
fn cangjie_quality_and_summary_stream_valid_json() {
    let root = fixture_root("cjpm-basic");
    let root_str = root.to_string_lossy().to_string();

    let quality = parse_stdout_with_single_trailing_newline(&run_cli(&[
        "quality",
        "--root",
        &root_str,
        "--language",
        "cangjie",
    ]));
    assert!(quality["gates"].as_array().unwrap().len() >= 5);

    let summary = parse_stdout_with_single_trailing_newline(&run_cli(&[
        "summary",
        "--root",
        &root_str,
        "--language",
        "cangjie",
    ]));
    assert_eq!(summary["language"], "cangjie");
    assert!(summary["graphSummary"]["nodeCount"].as_u64().unwrap() > 0);
}

// ---------------------------------------------------------------------------
// BrokenPipe 不得直接 exit(0) 吞掉 --strict / quality 的失败门禁退出码
// ---------------------------------------------------------------------------

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// 构造一个稳定触发 `duplicate_nodes` 质量门失败的 Cangjie workspace：
/// 两个包的 `(module_dir, name)` 分别为 `("a", "b/c")` 与 `("a/b", "c")`，
/// `package_node_id` 均为 `pkg:a/b/c`（cangjie 仅校验包名非空，不禁止 `/`）。
fn write_duplicate_gate_project() -> TempDirGuard {
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "cl-brokenpipe-gate-{}-{nanos}-{seq}",
        std::process::id()
    ));
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::create_dir_all(dir.join("a/src")).unwrap();
    std::fs::create_dir_all(dir.join("a/b/src")).unwrap();
    std::fs::write(
        dir.join("cjpm.toml"),
        "[package]\nname = \"rootpkg\"\nversion = \"0.1.0\"\nsrc-dir = \"src\"\n\n[workspace]\nmembers = [\"a\", \"a/b\"]\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("a/cjpm.toml"),
        "[package]\nname = \"b/c\"\nversion = \"0.1.0\"\nsrc-dir = \"src\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("a/b/cjpm.toml"),
        "[package]\nname = \"c\"\nversion = \"0.1.0\"\nsrc-dir = \"src\"\n",
    )
    .unwrap();
    std::fs::write(dir.join("src/main.cj"), "package rootpkg\nfunc main() {}\n").unwrap();
    std::fs::write(dir.join("a/src/one.cj"), "package bc\nfunc f1() {}\n").unwrap();
    std::fs::write(dir.join("a/b/src/two.cj"), "package c\nfunc f2() {}\n").unwrap();
    TempDirGuard(dir)
}

/// 以管道连接子进程 stdout 并立即关闭父进程读端，使子进程写入时稳定收到 BrokenPipe（EPIPE）。
fn run_with_closed_stdout(args: &[&str]) -> (Option<i32>, String) {
    let bin = assert_cmd::cargo::cargo_bin("codelattice");
    let mut cmd = std::process::Command::new(bin);
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = cmd.spawn().expect("failed to spawn codelattice");
    drop(child.stdout.take());
    let output = child.wait_with_output().expect("failed to wait on child");
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

#[test]
fn broken_pipe_does_not_swallow_failing_quality_and_strict_exit_codes() {
    let fixture = write_duplicate_gate_project();
    let root = fixture.0.to_string_lossy().to_string();

    // 先确认门禁本身确实失败（正常输出管道读取时退出码为 1）。
    let quality_normal = run_cli(&["quality", "--root", &root, "--language", "cangjie"]);
    assert_eq!(
        quality_normal.status.code(),
        Some(1),
        "fixture must fail quality gate; stderr: {}",
        String::from_utf8_lossy(&quality_normal.stderr)
    );
    let quality_json: Value = serde_json::from_slice(&quality_normal.stdout).unwrap();
    assert_eq!(quality_json["overall"], "fail");
    assert!(quality_json["gates"]
        .as_array()
        .unwrap()
        .iter()
        .any(|g| g["gateName"] == "duplicate_nodes" && g["passed"] == false));

    // stdout 读端提前关闭（BrokenPipe）时，失败门禁仍必须返回非零退出码 1。
    let cases: Vec<Vec<&str>> = vec![
        vec!["quality", "--root", &root, "--language", "cangjie"],
        vec![
            "analyze",
            "--root",
            &root,
            "--language",
            "cangjie",
            "--strict",
        ],
        vec![
            "analyze",
            "--root",
            &root,
            "--language",
            "cangjie",
            "--strict",
            "--format",
            "gitnexus-rc",
        ],
    ];
    for args in cases {
        let (code, stderr) = run_with_closed_stdout(&args);
        assert_eq!(
            code,
            Some(1),
            "BrokenPipe must preserve failing gate exit code 1 for {args:?}; stderr: {stderr}"
        );
        assert!(
            !stderr.contains("panicked") && !stderr.contains("JSON 序列化失败"),
            "BrokenPipe must be handled quietly without panic or serialization error for {args:?}: {stderr}"
        );
    }

    // 对照：门禁通过的命令在 BrokenPipe 下应安静返回并正常退出 0。
    let pass_root = fixture_root("cjpm-basic").to_string_lossy().to_string();
    for args in [
        vec!["quality", "--root", &pass_root, "--language", "cangjie"],
        vec!["analyze", "--root", &pass_root, "--language", "cangjie"],
        vec![
            "analyze",
            "--root",
            &pass_root,
            "--language",
            "cangjie",
            "--profile",
            "full",
            "--format",
            "json",
        ],
    ] {
        let (code, stderr) = run_with_closed_stdout(&args);
        assert_eq!(
            code,
            Some(0),
            "passing command under BrokenPipe must exit 0 for {args:?}; stderr: {stderr}"
        );
        assert!(
            !stderr.contains("panicked") && !stderr.contains("序列化失败"),
            "passing BrokenPipe run must not panic or print serialization failure: {stderr}"
        );
    }
}
