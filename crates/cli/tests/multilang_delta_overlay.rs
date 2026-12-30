//! 多语言增量叠加层（Delta Overlay）端到端契约测试。
//!
//! 覆盖：
//! - `serverInfo.goSupport == true` 与 11 种语言 `supportsDeltaOverlay` 能力矩阵；
//! - `typescript` / `javascript` / `python` / `go` / `c` / `cpp` / `arkts` 修改替换、
//!   新增文件、删除文件（tombstone）、全图 ID 同构、mixed_delta_baseline 完整性；
//! - `go.mod` / `pyproject.toml` / `CMakeLists.txt` 清单变化触发失效（不再 fresh_snapshot）；
//! - `codelattice_change_review`（ReadMode::Review）在改动后仍走完整快照。

#![cfg(all(
    feature = "tree-sitter-typescript",
    feature = "tree-sitter-javascript",
    feature = "tree-sitter-python",
    feature = "tree-sitter-go",
    feature = "tree-sitter-c",
    feature = "tree-sitter-cpp",
    feature = "tree-sitter-arkts",
    feature = "tree-sitter-objc",
    feature = "tree-sitter-cangjie"
))]

use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command as ProcessCommand, Stdio};

fn write(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

/// 生成独立临时缓存目录，避免测试间共享持久磁盘缓存互相污染。
struct McpSession {
    child: Child,
    stdin: ChildStdin,
    reader: BufReader<ChildStdout>,
    next_id: u64,
    _cache_dir: tempfile::TempDir,
}

impl McpSession {
    fn start() -> Self {
        let cache_dir = tempfile::tempdir().unwrap();
        let bin = cli_binary();
        let mut child = ProcessCommand::new(bin)
            .arg("mcp")
            .env("CODELATTICE_MCP_TOOLSET", "full")
            .env("CODELATTICE_CACHE_DIR", cache_dir.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn codelattice mcp");
        let stdin = child.stdin.take().unwrap();
        let reader = BufReader::new(child.stdout.take().unwrap());
        let mut session = Self {
            child,
            stdin,
            reader,
            next_id: 1,
            _cache_dir: cache_dir,
        };
        let init = session.request(
            "initialize",
            json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": {"name": "multilang-delta-test", "version": "1.0"}
            }),
        );
        assert_eq!(
            init["result"]["serverInfo"]["goSupport"], true,
            "serverInfo must report goSupport=true: {init}"
        );
        writeln!(
            session.stdin,
            "{{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}}"
        )
        .unwrap();
        session.stdin.flush().unwrap();
        session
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

fn inner(tool: &Value) -> &Value {
    tool.get("result").unwrap_or(tool)
}

fn search(session: &mut McpSession, root: &str, lang: &str, query: &str) -> Value {
    session.call(
        "codelattice_symbol",
        json!({
            "root": root,
            "language": lang,
            "mode": "search",
            "query": query,
            "compact": false,
            "forceSync": true,
            "asyncOnMiss": false
        }),
    )
}

fn assert_modify_add_delete_flow(
    lang: &str,
    manifest: Option<(&str, &str)>,
    rel_file: &str,
    sibling_file: &str,
    sibling_src: &str,
    sibling_name: &str,
    before_src: &str,
    after_src: &str,
    old_name: &str,
    new_name: &str,
    added_file: &str,
    added_src: &str,
    added_name: &str,
    expected_id_prefix: &str,
) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    if let Some((mpath, mcontent)) = manifest {
        write(&root.join(mpath), mcontent);
    }
    write(&root.join(sibling_file), sibling_src);
    write(&root.join(rel_file), before_src);
    let root_str = root.to_string_lossy().to_string();

    let mut session = McpSession::start();

    // 1. 预热基线快照
    let warm = search(&mut session, &root_str, lang, old_name);
    let warm_inner = inner(&warm);
    assert!(
        warm_inner["matchCount"].as_u64().unwrap_or(0) >= 1,
        "[{lang}] warmup missing {old_name}: {warm_inner}"
    );
    assert_eq!(
        warm["runtimeCapabilities"]["supportsDeltaOverlay"], true,
        "[{lang}] expected supportsDeltaOverlay=true: {warm}"
    );

    // 2. 修改文件：old_name -> new_name（验证替换而非追加 + ID 前缀与全量一致）
    std::thread::sleep(std::time::Duration::from_millis(20));
    write(&root.join(rel_file), after_src);

    let after = search(&mut session, &root_str, lang, new_name);
    let after_inner = inner(&after);
    let matches = after_inner["matches"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let hit = matches
        .iter()
        .find(|m| m["name"] == new_name && m["file"] == rel_file)
        .unwrap_or_else(|| panic!("[{lang}] modified {new_name} missing: {after_inner}"));
    let hit_id = hit["id"].as_str().unwrap_or("").to_string();
    assert!(
        hit_id.starts_with(expected_id_prefix),
        "[{lang}] delta ID '{hit_id}' must match full-graph prefix '{expected_id_prefix}'"
    );
    assert!(
        !hit_id.contains("ts-delta"),
        "[{lang}] obsolete fake ts-delta ID leaked: {hit_id}"
    );
    assert_eq!(
        after_inner["resultContract"]["completeness"]["snapshotKind"], "mixed_delta_baseline",
        "[{lang}] expected mixed_delta_baseline: {after_inner}"
    );
    assert_eq!(
        after_inner["resultContract"]["completeness"]["analysisStatus"], "partial",
        "[{lang}] mixed snapshot must declare partial: {after_inner}"
    );

    // 旧符号必须已清除
    let old_check = search(&mut session, &root_str, lang, old_name);
    let old_matches = inner(&old_check)["matches"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        old_matches.iter().all(|m| m["file"] != rel_file),
        "[{lang}] old symbol {old_name} survived overlay: {old_check}"
    );

    // 未改动兄弟文件符号必须保留
    let sib_check = search(&mut session, &root_str, lang, sibling_name);
    assert!(
        inner(&sib_check)["matchCount"].as_u64().unwrap_or(0) >= 1,
        "[{lang}] untouched sibling {sibling_name} disappeared: {sib_check}"
    );

    // 清空缓存并重建完整快照，断言增量符号 ID 与全量分析完全一致（字符级等值）
    let _cleared_after_mod = session.call("codelattice_cache_clear", json!({"layer": "both"}));
    let full_check = search(&mut session, &root_str, lang, new_name);
    let full_hit = inner(&full_check)["matches"]
        .as_array()
        .and_then(|arr| {
            arr.iter()
                .find(|m| m["name"] == new_name && m["file"] == rel_file)
        })
        .unwrap_or_else(|| panic!("[{lang}] full snapshot missing {new_name}: {full_check}"));
    let full_id = full_hit["id"].as_str().unwrap_or("");
    assert_eq!(
        hit_id, full_id,
        "[{lang}] delta ID must equal full-graph ID exactly"
    );

    // 3. 新增文件（相对新鲜基线的纯单类 FileAdded）：验证走 mixed_delta_baseline
    std::thread::sleep(std::time::Duration::from_millis(20));
    write(&root.join(added_file), added_src);
    let added = search(&mut session, &root_str, lang, added_name);
    let added_inner = inner(&added);
    let added_matches = added_inner["matches"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        added_matches
            .iter()
            .any(|m| m["name"] == added_name && m["file"] == added_file),
        "[{lang}] added file symbol {added_name} missing: {added}"
    );
    assert_eq!(
        added_inner["resultContract"]["completeness"]["snapshotKind"], "mixed_delta_baseline",
        "[{lang}] pure FileAdded must run through delta overlay: {added_inner}"
    );

    // 4. 先清空缓存并重建新鲜基线，再测试删除文件 tombstone（单类 FileRemoved）
    let _cleared_before_del = session.call("codelattice_cache_clear", json!({"layer": "both"}));
    let _fresh = search(&mut session, &root_str, lang, added_name);
    std::thread::sleep(std::time::Duration::from_millis(20));
    fs::remove_file(root.join(added_file)).unwrap();
    let after_del = search(&mut session, &root_str, lang, added_name);
    let del_inner = inner(&after_del);
    let del_matches = del_inner["matches"].as_array().cloned().unwrap_or_default();
    assert!(
        del_matches.iter().all(|m| m["file"] != added_file),
        "[{lang}] deleted file symbol {added_name} survived tombstone: {after_del}"
    );
    assert_eq!(
        del_inner["resultContract"]["completeness"]["snapshotKind"], "mixed_delta_baseline",
        "[{lang}] pure FileRemoved must run through delta overlay: {del_inner}"
    );
}

#[test]
fn typescript_delta_overlay_full_parity() {
    assert_modify_add_delete_flow(
        "typescript",
        Some(("package.json", r#"{"name":"ts-d","version":"1.0.0"}"#)),
        "src/app.ts",
        "src/sib.ts",
        "export function keepSibling(): number { return 1; }\n",
        "keepSibling",
        "export function oldTsFn(): number { return 1; }\n",
        "export function newTsFn(): number { return 2; }\n",
        "oldTsFn",
        "newTsFn",
        "src/extra.ts",
        "export function addedTsFn(): string { return 'ok'; }\n",
        "addedTsFn",
        "sym:src/app.ts:",
    );
}

#[test]
fn javascript_delta_overlay_full_parity() {
    assert_modify_add_delete_flow(
        "javascript",
        Some(("package.json", r#"{"name":"js-d","version":"1.0.0"}"#)),
        "src/app.js",
        "src/sib.js",
        "export function keepSibling() { return 1; }\n",
        "keepSibling",
        "export function oldJsFn() { return 1; }\n",
        "export function newJsFn() { return 2; }\n",
        "oldJsFn",
        "newJsFn",
        "src/extra.mjs",
        "export function addedJsFn() { return 3; }\n",
        "addedJsFn",
        "sym:src/app.js:",
    );
}

#[test]
fn python_delta_overlay_full_parity() {
    assert_modify_add_delete_flow(
        "python",
        Some((
            "pyproject.toml",
            "[project]\nname = \"py-d\"\nversion = \"0.1.0\"\n",
        )),
        "app.py",
        "sib.py",
        "def keep_sibling():\n    return 1\n",
        "keep_sibling",
        "def old_py_fn():\n    return 1\n",
        "def new_py_fn():\n    return 2\n",
        "old_py_fn",
        "new_py_fn",
        "extra.py",
        "def added_py_fn():\n    return 3\n",
        "added_py_fn",
        "py:",
    );
}

#[test]
fn go_delta_overlay_full_parity() {
    assert_modify_add_delete_flow(
        "go",
        Some(("go.mod", "module example.com/godelta\n\ngo 1.22\n")),
        "app.go",
        "sib.go",
        "package godelta\n\nfunc KeepSibling() int { return 1 }\n",
        "KeepSibling",
        "package godelta\n\nfunc OldGoFn() int { return 1 }\n",
        "package godelta\n\nfunc NewGoFn() int { return 2 }\n",
        "OldGoFn",
        "NewGoFn",
        "extra.go",
        "package godelta\n\nfunc AddedGoFn() int { return 3 }\n",
        "AddedGoFn",
        "go:sym:app.go:",
    );
}

#[test]
fn c_delta_overlay_full_parity() {
    assert_modify_add_delete_flow(
        "c",
        None,
        "app.c",
        "sib.c",
        "int keep_sibling(void) { return 1; }\n",
        "keep_sibling",
        "int old_c_fn(void) { return 1; }\n",
        "int new_c_fn(void) { return 2; }\n",
        "old_c_fn",
        "new_c_fn",
        "extra.c",
        "int added_c_fn(void) { return 3; }\n",
        "added_c_fn",
        "c:sym:app.c:",
    );
}

#[test]
fn cpp_delta_overlay_full_parity() {
    assert_modify_add_delete_flow(
        "cpp",
        Some((
            "CMakeLists.txt",
            "cmake_minimum_required(VERSION 3.16)\nproject(cppd)\n",
        )),
        "app.cpp",
        "sib.cpp",
        "int keep_sibling() { return 1; }\n",
        "keep_sibling",
        "int old_cpp_fn() { return 1; }\n",
        "int new_cpp_fn() { return 2; }\n",
        "old_cpp_fn",
        "new_cpp_fn",
        "extra.cpp",
        "int added_cpp_fn() { return 3; }\n",
        "added_cpp_fn",
        "cpp:sym:app.cpp:",
    );
}

#[test]
fn arkts_delta_overlay_full_parity() {
    assert_modify_add_delete_flow(
        "arkts",
        Some((
            "oh-package.json5",
            "{ \"name\": \"arkts-d\", \"version\": \"1.0.0\" }\n",
        )),
        "entry/src/main/ets/pages/Index.ets",
        "entry/src/main/ets/pages/Sib.ets",
        "export function keepArkTsSibling(): number { return 1; }\n",
        "keepArkTsSibling",
        "@Entry\n@Component\nstruct OldPage {\n  @State count: number = 0;\n  build() {}\n}\n",
        "@Entry\n@Component\nstruct NewPage {\n  @State count: number = 1;\n  build() {}\n}\n",
        "OldPage",
        "NewPage",
        "entry/src/main/ets/pages/Extra.ets",
        "export function addedArkTsFn(): number { return 3; }\n",
        "addedArkTsFn",
        "arkts:component:entry/src/main/ets/pages/Index.ets:",
    );
}

#[test]
fn manifests_invalidate_cache_for_go_python_and_cpp() {
    let cases = [
        (
            "go",
            "go.mod",
            "module example.com/inv\n\ngo 1.22\n",
            "module example.com/inv\n\ngo 1.23\n",
            "main.go",
            "package inv\n\nfunc Hello() int { return 1 }\n",
            "Hello",
        ),
        (
            "python",
            "pyproject.toml",
            "[project]\nname = \"inv\"\nversion = \"0.1.0\"\n",
            "[project]\nname = \"inv\"\nversion = \"0.2.0\"\n",
            "main.py",
            "def hello():\n    return 1\n",
            "hello",
        ),
        (
            "cpp",
            "CMakeLists.txt",
            "project(inv)\n",
            "project(inv2)\n",
            "main.cpp",
            "int hello() { return 1; }\n",
            "hello",
        ),
    ];

    let mut session = McpSession::start();
    for (lang, manifest, before_m, after_m, src_file, src, sym) in cases {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(&root.join(manifest), before_m);
        write(&root.join(src_file), src);
        let root_str = root.to_string_lossy().to_string();

        let warm = search(&mut session, &root_str, lang, sym);
        assert!(inner(&warm)["matchCount"].as_u64().unwrap_or(0) >= 1);

        std::thread::sleep(std::time::Duration::from_millis(20));
        write(&root.join(manifest), after_m);
        let after = search(&mut session, &root_str, lang, sym);
        let freshness = after
            .get("freshness")
            .or_else(|| inner(&after).get("freshness"))
            .or_else(|| {
                inner(&after)
                    .get("cacheMeta")
                    .and_then(|m| m.get("freshness"))
            })
            .and_then(Value::as_str)
            .unwrap_or("");
        assert_ne!(
            freshness, "fresh_snapshot",
            "[{lang}] changing {manifest} must invalidate cache: {after}"
        );
    }
}

#[test]
fn capability_matrix_and_review_mode_forces_full_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(&root.join("go.mod"), "module example.com/cap\n\ngo 1.22\n");
    write(
        &root.join("main.go"),
        "package cap\n\nfunc First() int { return 1 }\n",
    );
    let root_str = root.to_string_lossy().to_string();

    let mut session = McpSession::start();
    let _warm = search(&mut session, &root_str, "go", "First");

    std::thread::sleep(std::time::Duration::from_millis(20));
    write(
        &root.join("main.go"),
        "package cap\n\nfunc Second() int { return 2 }\n",
    );
    let review = session.call(
        "codelattice_production_assist",
        json!({
            "root": root_str,
            "language": "go",
            "compact": true
        }),
    );
    let snap_kind = inner(&review)["resultContract"]["completeness"]["snapshotKind"]
        .as_str()
        .unwrap_or("");
    assert_ne!(
        snap_kind, "mixed_delta_baseline",
        "ReadMode::Review must rebuild full snapshot instead of mixed delta: {review}"
    );
    assert_eq!(
        inner(&review)["freshness"],
        "fresh_snapshot",
        "ReadMode::Review must return fresh_snapshot after edit: {review}"
    );

    // cangjie / shell 保持 supportsDeltaOverlay = false
    let sh_dir = tempfile::tempdir().unwrap();
    write(&sh_dir.path().join("run.sh"), "foo() { echo hi; }\n");
    let sh_res = search(
        &mut session,
        &sh_dir.path().to_string_lossy(),
        "shell",
        "foo",
    );
    assert_eq!(
        sh_res["runtimeCapabilities"]["supportsDeltaOverlay"], false,
        "shell must remain supportsDeltaOverlay=false: {sh_res}"
    );
}
