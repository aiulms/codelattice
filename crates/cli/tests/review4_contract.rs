//! Review4 反例契约：项目边界、执行阶段、发现完整性、增量替换。
//!
//! 每条断言都是精确集合/状态，不以“返回非空”代替语义。反例来源：
//! `/var/folders/ky/.../codelattice-review4-frozen-20261023-yg90_t7m`。

use assert_cmd::Command;
use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command as ProcessCommand, Stdio};

fn run_json(args: &[&str]) -> Value {
    run_json_with_env(args, &[])
}

fn run_json_with_env(args: &[&str], envs: &[(&str, String)]) -> Value {
    let mut cmd = Command::cargo_bin("codelattice").expect("codelattice binary");
    cmd.args(args);
    for (key, value) in envs {
        cmd.env(key, value);
    }
    let assert = cmd.assert().success();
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

fn fixture(relative: &str) -> String {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| ".".to_string());
    format!("{manifest_dir}/../../fixtures/{relative}")
}

/// 单项目根 + 独立嵌套 package（两个 rootEntry）。
fn single_project_fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(&root.join("Cargo.toml"), &cargo_manifest("rootpkg"));
    write(
        &root.join("src/lib.rs"),
        "pub fn rootEntry() { rootHelper(); }\nfn rootHelper() {}\n",
    );
    write(
        &root.join("artifacts/snapshot/Cargo.toml"),
        &cargo_manifest("snapshot"),
    );
    write(
        &root.join("artifacts/snapshot/src/lib.rs"),
        "pub fn rootEntry() {}\npub fn ghostOnly() {}\n",
    );
    dir
}

fn rust_stray_fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(&root.join("Cargo.toml"), &cargo_manifest("validroot"));
    write(&root.join("src/lib.rs"), "pub fn okay() {}\n");
    write(&root.join("outside.rs"), "pub fn Lost( { @@@\n");
    dir
}

// ---------------------------------------------------------------------------
// Minimal MCP session (independent from the large mcp_server test harness).
// ---------------------------------------------------------------------------

struct McpSession {
    child: Child,
    stdin: ChildStdin,
    reader: BufReader<ChildStdout>,
    next_id: u64,
}

impl McpSession {
    fn start(extra_env: &[(&str, String)]) -> Self {
        let cache = tempfile::tempdir().unwrap();
        let mut cmd = ProcessCommand::new(cli_binary());
        cmd.arg("mcp")
            .env("CODELATTICE_MCP_TOOLSET", "full")
            .env("CODELATTICE_CACHE_DIR", cache.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for (key, value) in extra_env {
            cmd.env(key, value);
        }
        let mut child = cmd.spawn().expect("start mcp server");
        let stdin = child.stdin.take().expect("mcp stdin");
        let stdout = child.stdout.take().expect("mcp stdout");
        let mut session = McpSession {
            child,
            stdin,
            reader: BufReader::new(stdout),
            next_id: 1,
        };
        session.request(
            "initialize",
            json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": {"name": "review4", "version": "1"}
            }),
        );
        session.notify("notifications/initialized", json!({}));
        session
    }

    fn notify(&mut self, method: &str, params: Value) {
        let line = json!({"jsonrpc": "2.0", "method": method, "params": params});
        writeln!(self.stdin, "{line}").unwrap();
        self.stdin.flush().unwrap();
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let line = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        writeln!(self.stdin, "{line}").unwrap();
        self.stdin.flush().unwrap();
        let mut buf = String::new();
        self.reader.read_line(&mut buf).expect("mcp response");
        let value: Value = serde_json::from_str(buf.trim()).expect("json response");
        assert_eq!(value["id"], json!(id), "response id mismatch: {value}");
        value
    }

    fn call(&mut self, tool: &str, arguments: Value) -> Value {
        let resp = self.request("tools/call", json!({"name": tool, "arguments": arguments}));
        let text = resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_else(|| panic!("tool result has no text content: {resp}"));
        serde_json::from_str(text).unwrap_or_else(|e| panic!("tool text not JSON: {e}: {text}"))
    }
}

impl Drop for McpSession {
    fn drop(&mut self) {
        let _ = writeln!(
            self.stdin,
            "{{\"jsonrpc\":\"2.0\",\"method\":\"shutdown\"}}"
        );
        let _ = self.stdin.flush();
        let _ = self.child.wait();
    }
}

fn cli_binary() -> PathBuf {
    std::env::current_exe()
        .expect("current test exe")
        .parent()
        .expect("deps dir")
        .parent()
        .expect("debug dir")
        .join("codelattice")
}

fn inner<'a>(tool: &'a Value) -> &'a Value {
    tool.get("result").unwrap_or(tool)
}

fn symbol_names(rows: &[Value]) -> Vec<String> {
    rows.iter()
        .map(|row| row["name"].as_str().unwrap_or("").to_string())
        .collect()
}

// ---------------------------------------------------------------------------
// T — 项目边界不依赖 workspace 路由
// ---------------------------------------------------------------------------

#[test]
fn single_project_boundary_is_derived_without_workspace_routing() {
    let dir = single_project_fixture();
    let root = dir.path().to_string_lossy().to_string();

    // 1) CLI analyze --profile symbols：只保留根 package 源码。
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
    assert_eq!(symbols["scope"], "single-project");
    let rows = symbols["symbols"].as_array().unwrap();
    assert_eq!(symbol_names(rows), vec!["rootEntry", "rootHelper"]);
    for row in rows {
        assert_eq!(row["file"], "src/lib.rs", "boundary leak: {row}");
    }
    let selection = &symbols["scopeSelection"];
    assert_eq!(selection["kind"], "project-source-boundary");
    assert_eq!(
        selection["excludedSourcePrefixes"],
        json!(["artifacts/snapshot"]),
        "nested independent package must be excluded: {selection}"
    );
    assert_eq!(selection["projectIdentity"]["name"], "rootpkg");
    // 分析图覆盖 requested root 下全部已发现源码（含嵌套独立 package），
    // 查询投影才被限制到项目边界；两者必须分开声明。
    assert_eq!(symbols["analysisScope"], "requested-root-all-sources");
    assert_eq!(symbols["projectionScope"], "project");
    assert_eq!(symbols["queryScope"], "single-project");

    // 2) CLI symbols 查询走同一边界。
    let query = run_json(&[
        "symbols",
        "--root",
        &root,
        "--language",
        "rust",
        "--query",
        "rootEntry",
        "--page-size",
        "0",
    ]);
    assert_eq!(query["match"]["status"], "matches");
    let query_rows = query["symbols"].as_array().unwrap();
    assert_eq!(query_rows.len(), 1, "boundary leak: {query_rows:?}");
    assert_eq!(query_rows[0]["file"], "src/lib.rs");
    assert_eq!(
        query["scopeSelection"]["excludedSourcePrefixes"],
        json!(["artifacts/snapshot"])
    );

    // 3) MCP 所有分析型 mode 复用同一边界（routed=false 也必须派生）。
    let mut session = McpSession::start(&[]);
    let search = session.call(
        "codelattice_symbol",
        json!({
            "root": root, "language": "rust", "mode": "search",
            "query": "rootEntry", "forceSync": true, "asyncOnMiss": false
        }),
    );
    let search_inner = inner(&search);
    assert_eq!(search_inner["matchCount"], 1, "search leak: {search_inner}");
    assert_eq!(search_inner["matches"][0]["file"], "src/lib.rs");
    let search_scope = &search_inner["resultContract"]["scopeSelection"];
    assert_eq!(search_scope["kind"], "project-source-boundary");
    assert_eq!(
        search_scope["excludedSourcePrefixes"],
        json!(["artifacts/snapshot"])
    );

    let context = session.call(
        "codelattice_symbol",
        json!({
            "root": root, "language": "rust", "mode": "context",
            "name": "rootEntry", "forceSync": true, "asyncOnMiss": false
        }),
    );
    let context_inner = inner(&context);
    assert_eq!(
        context_inner["matchCount"], 1,
        "context leak: {context_inner}"
    );
    let candidates = context_inner["candidates"].as_array().unwrap();
    assert_eq!(candidates.len(), 1, "context leak: {candidates:?}");
    assert_eq!(candidates[0]["file"], "src/lib.rs");

    for (mode, extra) in [
        ("callers", json!({"name": "rootHelper"})),
        ("callees", json!({"name": "rootEntry"})),
        ("graph", json!({"name": "rootEntry"})),
    ] {
        let mut args = json!({
            "root": root, "language": "rust", "mode": mode,
            "forceSync": true, "asyncOnMiss": false
        });
        for (key, value) in extra.as_object().unwrap() {
            args[key] = value.clone();
        }
        let result = session.call("codelattice_symbol", args);
        // scopeSelection 允许声明排除前缀；结果载荷本身不得含边界外符号。
        let mut payload = inner(&result).clone();
        if let Some(object) = payload.as_object_mut() {
            object.remove("scopeSelection");
        }
        let text = serde_json::to_string(&payload).unwrap();
        assert!(
            !text.contains("artifacts/snapshot"),
            "{mode} leaked excluded project: {text}"
        );
        assert!(
            !text.contains("ghostOnly"),
            "{mode} leaked excluded symbol: {text}"
        );
    }

    // 4) 建议（typo）先限界再评分。
    let suggestions = session.call(
        "codelattice_symbol",
        json!({
            "root": root, "language": "rust", "mode": "search",
            "query": "root enty", "forceSync": true, "asyncOnMiss": false
        }),
    );
    let suggestions_inner = inner(&suggestions);
    let suggestion_files: Vec<String> = suggestions_inner["suggestions"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .map(|item| item["file"].as_str().unwrap_or("").to_string())
                .collect()
        })
        .unwrap_or_default();
    assert_eq!(suggestion_files, vec!["src/lib.rs".to_string()]);
}

// ---------------------------------------------------------------------------
// U — Rust 分析报告来自真实阶段结果
// ---------------------------------------------------------------------------

#[test]
fn rust_analysis_reports_skipped_inputs_instead_of_analyzed() {
    let dir = rust_stray_fixture();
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
    assert_eq!(
        symbols["completeness"]["complete"], false,
        "readable-but-not-extracted source must not yield complete=true: {symbols}"
    );
    assert_eq!(symbols["completeness"]["analysisStatus"], "partial");
    assert_eq!(
        symbols["fileScope"]["analyzedFiles"],
        json!(["src/lib.rs"]),
        "outside.rs never entered symbol extraction: {symbols}"
    );
    assert_eq!(symbols["fileScope"]["failedFiles"], json!([]));
    assert_eq!(
        symbols["fileScope"]["skippedFiles"],
        json!([{
            "file": "outside.rs",
            "stage": "extract",
            "reason": "no-package-ownership"
        }])
    );
    assert_eq!(
        symbol_names(symbols["symbols"].as_array().unwrap()),
        vec!["okay"]
    );

    // 空结果必须受完整性限制，不能宣称为完整范围的否定。
    let lost = run_json(&[
        "symbols",
        "--root",
        &root,
        "--language",
        "rust",
        "--query",
        "Lost",
        "--page-size",
        "0",
    ]);
    assert_eq!(lost["match"]["status"], "no_matches_incomplete_analysis");
    assert!(
        lost["conclusionScope"]
            .as_str()
            .unwrap_or("")
            .contains("partial"),
        "incomplete conclusion must be explicit: {lost}"
    );

    // 完整图的分析报告同样分阶段记账。
    let full = run_json(&[
        "analyze",
        "--root",
        &root,
        "--language",
        "rust",
        "--profile",
        "full",
    ]);
    let report = &full["graph"]["analysis"];
    assert_eq!(report["complete"], false, "full report: {report}");
    assert_eq!(report["analyzedFiles"], json!(["src/lib.rs"]));
    assert_eq!(
        report["skippedFiles"],
        json!([{
            "file": "outside.rs",
            "stage": "extract",
            "reason": "no-package-ownership"
        }])
    );
    let discovered: Vec<&str> = report["discoveredFiles"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(discovered, vec!["outside.rs", "src/lib.rs"]);
    // 阶段清单必须自洽：skipped 文件从未被读取/解析/提取。
    assert_eq!(report["readFiles"], json!(["src/lib.rs"]));
    assert_eq!(report["parsedFiles"], json!(["src/lib.rs"]));
    assert_eq!(report["extractedFiles"], json!(["src/lib.rs"]));
    assert_eq!(report["failedFiles"], json!([]));

    // 普通单 package 项目保持完整（不因新增记账误报 partial）。
    let normal = run_json(&[
        "analyze",
        "--root",
        &fixture("rust/portable-smoke"),
        "--language",
        "rust",
        "--profile",
        "symbols",
        "--profile-page-size",
        "0",
    ]);
    assert_eq!(normal["completeness"]["complete"], true);
    assert_eq!(normal["fileScope"]["skippedFiles"], json!([]));
}

// ---------------------------------------------------------------------------
// V — 发现失败进入共享完整性契约
// ---------------------------------------------------------------------------

#[cfg(feature = "tree-sitter-cangjie")]
fn cangjie_unreadable_fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("cjpm.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nsrc-dir = \"src\"\noutput-type = \"static\"\n",
    );
    write(
        &root.join("src/main.cj"),
        "package demo\npublic func present(): Int64 { 1 }\n",
    );
    write(
        &root.join("src/blocked/hidden.cj"),
        "package demo.blocked\npublic func Lost(): Int64 { 1 }\n",
    );
    dir
}

#[cfg(feature = "tree-sitter-cangjie")]
#[test]
fn cangjie_discovery_failure_is_part_of_shared_completeness() {
    let dir = cangjie_unreadable_fixture();
    let root = dir.path().to_string_lossy().to_string();
    let blocked = dir.path().join("src/blocked");
    let mut permissions = fs::metadata(&blocked).unwrap().permissions();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        permissions.set_mode(0o000);
    }
    fs::set_permissions(&blocked, permissions).unwrap();

    // 确认本机确实拒绝读取；特权环境才退回确定性 I/O 故障注入。
    let denied = fs::read_dir(&blocked).is_err();
    let mut envs: Vec<(&str, String)> = Vec::new();
    if !denied {
        envs.push(("CODELATTICE_TEST_FAIL_READ_DIR", "src/blocked".to_string()));
    }

    let restore = || {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut permissions = fs::metadata(&blocked).unwrap().permissions();
            permissions.set_mode(0o755);
            fs::set_permissions(&blocked, permissions).unwrap();
        }
    };

    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let cli = run_json_with_env(
            &[
                "analyze",
                "--root",
                &root,
                "--language",
                "cangjie",
                "--profile",
                "symbols",
                "--profile-page-size",
                "0",
            ],
            &envs,
        );
        assert_eq!(cli["completeness"]["complete"], false, "cli: {cli}");
        assert_eq!(cli["completeness"]["analysisStatus"], "partial");
        let failed = cli["fileScope"]["failedFiles"].as_array().unwrap();
        assert!(
            failed.iter().any(|failure| {
                failure["stage"] == "discovery"
                    && failure["file"]
                        .as_str()
                        .is_some_and(|file| file.contains("blocked"))
            }),
            "CLI must record discovery failure: {failed:?}"
        );

        let mut session = McpSession::start(&envs);
        let search = session.call(
            "codelattice_symbol",
            json!({
                "root": root, "language": "cangjie", "mode": "search",
                "query": "Lost", "forceSync": true, "asyncOnMiss": false
            }),
        );
        drop(session);
        let search_inner = inner(&search);
        let completeness = &search_inner["resultContract"]["completeness"];
        assert_eq!(
            completeness["analysisStatus"], "partial",
            "MCP must share discovery completeness: {search_inner}"
        );
        assert_eq!(completeness["analysisComplete"], false);
        assert!(
            completeness["failedFiles"]
                .as_array()
                .map(|files| files.iter().any(|failure| failure["stage"] == "discovery"))
                .unwrap_or(false),
            "MCP failedFiles must include discovery stage: {completeness}"
        );
        assert_eq!(
            search_inner["resultContract"]["match"]["status"],
            "no_matches_incomplete_analysis"
        );
    }));

    restore();
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}

// ---------------------------------------------------------------------------
// W — 增量投影必须替换/删除/失败记账
// ---------------------------------------------------------------------------

fn delta_fixture(package: &str, source: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    write(&dir.path().join("Cargo.toml"), &cargo_manifest(package));
    write(&dir.path().join("src/lib.rs"), source);
    dir
}

#[test]
fn incremental_overlay_replaces_visibility_and_keeps_owner_identity() {
    let dir = delta_fixture("delta-ident", "pub fn stableName() {}\n");
    let root = dir.path().to_string_lossy().to_string();
    let mut session = McpSession::start(&[]);

    let before = session.call(
        "codelattice_symbol",
        json!({
            "root": root, "language": "rust", "mode": "search",
            "query": "stableName", "forceSync": true, "asyncOnMiss": false
        }),
    );
    let before_inner = inner(&before);
    assert_eq!(before_inner["matchCount"], 1, "warmup: {before_inner}");
    assert_eq!(
        before_inner["matches"][0]["id"],
        "symbol:delta-ident::crate::stableName"
    );
    assert_eq!(before_inner["matches"][0]["visibility"], "public");

    // 可见性改变 + 内容改变：必须替换同文件旧版本，而不是追加。
    write(
        &dir.path().join("src/lib.rs"),
        "fn stableName() { let value = 12; }\n",
    );
    let after = session.call(
        "codelattice_symbol",
        json!({
            "root": root, "language": "rust", "mode": "search",
            "query": "stableName", "forceSync": true, "asyncOnMiss": false
        }),
    );
    let after_inner = inner(&after);
    assert_eq!(
        after_inner["matchCount"], 1,
        "modified file must replace old snapshot, not append: {after_inner}"
    );
    let row = &after_inner["matches"][0];
    assert_eq!(row["visibility"], "private", "row: {row}");
    assert_eq!(row["line"], 1);
    assert_eq!(
        row["id"], "symbol:delta-ident::crate::stableName",
        "delta identity must retain package ownership: {row}"
    );

    let contract = &after_inner["resultContract"];
    assert_eq!(
        contract["completeness"]["snapshotKind"], "mixed_delta_baseline",
        "mixed snapshot must be declared: {contract}"
    );
    assert_eq!(contract["completeness"]["analysisStatus"], "partial");
    assert_eq!(
        contract["scopeSelection"]["kind"],
        "project-source-boundary"
    );
    assert!(
        contract["completeness"]["replacedFiles"]
            .as_array()
            .map(|files| files.iter().any(|file| file == "src/lib.rs"))
            .unwrap_or(false),
        "replacedFiles must name the refreshed file: {contract}"
    );

    // 重复查询必须幂等（同一精确集合，不累积）。
    let again = session.call(
        "codelattice_symbol",
        json!({
            "root": root, "language": "rust", "mode": "search",
            "query": "stableName", "forceSync": true, "asyncOnMiss": false
        }),
    );
    let again_inner = inner(&again);
    assert_eq!(again_inner["matchCount"], 1);
    assert_eq!(
        again_inner["matches"], after_inner["matches"],
        "repeated query must be idempotent: {again_inner}"
    );
    assert_eq!(again_inner["matches"][0]["visibility"], "private");
}

#[test]
fn incremental_overlay_tombstones_deletions_and_accounts_parse_failures() {
    // A) 语法错误：不得沿用旧 complete，不得用旧证据支撑当前不存在。
    let broken = delta_fixture("delta-parse", "pub fn good() {}\n");
    let broken_root = broken.path().to_string_lossy().to_string();
    let mut session = McpSession::start(&[]);
    let warm = session.call(
        "codelattice_symbol",
        json!({
            "root": broken_root, "language": "rust", "mode": "search",
            "query": "good", "forceSync": true, "asyncOnMiss": false
        }),
    );
    assert_eq!(inner(&warm)["matchCount"], 1, "warmup: {warm}");
    write(&broken.path().join("src/lib.rs"), "pub fn Lost( { @@@\n");
    let after = session.call(
        "codelattice_symbol",
        json!({
            "root": broken_root, "language": "rust", "mode": "search",
            "query": "Lost", "forceSync": true, "asyncOnMiss": false
        }),
    );
    let after_inner = inner(&after);
    assert_eq!(
        after_inner["matchCount"], 0,
        "parse-failed delta must not resurrect stale symbols: {after_inner}"
    );
    let contract = &after_inner["resultContract"];
    assert_eq!(contract["completeness"]["analysisStatus"], "partial");
    assert_eq!(contract["completeness"]["analysisComplete"], false);
    assert_eq!(
        contract["match"]["status"], "no_matches_incomplete_analysis",
        "cannot claim complete-scope absence from a stale baseline: {contract}"
    );
    let failed = contract["completeness"]["failedFiles"].as_array().unwrap();
    assert!(
        failed
            .iter()
            .any(|failure| { failure["file"] == "src/lib.rs" && failure["stage"] == "parse" }),
        "parse failure must be accounted in the delta overlay: {failed:?}"
    );
    assert_eq!(
        contract["completeness"]["historicalFiles"],
        json!([]),
        "旧证据已被丢弃，不应伪装成仍可引用的历史证据: {contract}"
    );
    assert!(
        contract["completeness"]["discardedFromBaseline"]
            .as_array()
            .map(|files| files.iter().any(|file| file == "src/lib.rs"))
            .unwrap_or(false),
        "discarded baseline symbols must be declared: {contract}"
    );
    // 旧符号不得在失败后继续返回：当前文件内容没有 good()。
    let stale = session.call(
        "codelattice_symbol",
        json!({
            "root": broken_root, "language": "rust", "mode": "search",
            "query": "good", "forceSync": true, "asyncOnMiss": false
        }),
    );
    let stale_inner = inner(&stale);
    assert_eq!(
        stale_inner["matchCount"], 0,
        "parse-failed file must discard stale symbols: {stale_inner}"
    );
    assert_eq!(
        stale_inner["resultContract"]["match"]["status"],
        "no_matches_incomplete_analysis"
    );
    drop(session);

    // B) 删除：tombstone 后旧符号不再返回；重新创建文件后按 root package 身份恢复。
    let dir = tempfile::tempdir().unwrap();
    write(
        &dir.path().join("Cargo.toml"),
        &cargo_manifest("delta-tomb"),
    );
    write(&dir.path().join("src/lib.rs"), "pub fn goneName() {}\n");
    write(&dir.path().join("src/keep.rs"), "pub fn keepName() {}\n");
    let root = dir.path().to_string_lossy().to_string();
    let mut session = McpSession::start(&[]);
    let warm = session.call(
        "codelattice_symbol",
        json!({
            "root": root, "language": "rust", "mode": "search",
            "query": "goneName", "forceSync": true, "asyncOnMiss": false
        }),
    );
    assert_eq!(inner(&warm)["matchCount"], 1, "warmup: {warm}");

    fs::remove_file(dir.path().join("src/lib.rs")).unwrap();
    let after_delete = session.call(
        "codelattice_symbol",
        json!({
            "root": root, "language": "rust", "mode": "search",
            "query": "goneName", "forceSync": true, "asyncOnMiss": false
        }),
    );
    let after_delete_inner = inner(&after_delete);
    assert_eq!(
        after_delete_inner["matchCount"], 0,
        "deleted file symbols must be tombstoned: {after_delete_inner}"
    );
    let delete_contract = &after_delete_inner["resultContract"];
    assert_eq!(
        delete_contract["completeness"]["removedFiles"],
        json!(["src/lib.rs"])
    );
    assert_eq!(delete_contract["completeness"]["analysisStatus"], "partial");
    assert_eq!(
        delete_contract["match"]["status"],
        "no_matches_incomplete_analysis"
    );

    // 重新创建：新增文件必须派生 root package 身份，不能产生 `::crate::`。
    write(&dir.path().join("src/lib.rs"), "pub fn returnedName() {}\n");
    let readded = session.call(
        "codelattice_symbol",
        json!({
            "root": root, "language": "rust", "mode": "search",
            "query": "returnedName", "forceSync": true, "asyncOnMiss": false
        }),
    );
    let readded_inner = inner(&readded);
    assert_eq!(readded_inner["matchCount"], 1, "re-added: {readded_inner}");
    assert_eq!(
        readded_inner["matches"][0]["id"], "symbol:delta-tomb::crate::returnedName",
        "re-added file identity must retain package ownership: {readded_inner}"
    );
    assert_eq!(readded_inner["matches"][0]["file"], "src/lib.rs");
}
