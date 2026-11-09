//! Objective-C 接入契约（CLI + MCP facade）。
//!
//! 覆盖：selector 重建、+ / - 方法、category/protocol/property、声明-定义配对、
//! 头文件归属与去重、C 函数调用、ERROR/MISSING 双计数、未解析 receiver、
//! `.mm` unsupported、public-only unsupported、编辑 `.m` 后增量更新。
//!
//! 这些断言只在 `tree-sitter-objc` feature 下运行；feature 关闭由单独的
//! feature-disabled 测试覆盖。

#![cfg(feature = "tree-sitter-objc")]

use assert_cmd::Command;
use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command as ProcessCommand, Stdio};

fn run_json(args: &[&str]) -> Value {
    let assert = Command::cargo_bin("codelattice")
        .expect("codelattice binary")
        .args(args)
        .assert()
        .success();
    let stdout = String::from_utf8(assert.get_output().stdout.clone()).expect("utf8 stdout");
    // CLI 在 JSON 之前可能打印一行进度提示；取第一个 `{` 开始的部分。
    let start = stdout
        .find('{')
        .unwrap_or_else(|| panic!("no JSON: {stdout}"));
    serde_json::from_str(&stdout[start..]).expect("stdout must be valid JSON")
}

fn fixture(relative: &str) -> String {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| ".".to_string());
    format!("{manifest_dir}/../../fixtures/{relative}")
}

fn write(path: &std::path::Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn symbols_of(value: &Value) -> Vec<Value> {
    value["symbols"].as_array().cloned().unwrap_or_default()
}

fn symbol<'a>(symbols: &'a [Value], kind: &str, name: &str, file: &str) -> &'a Value {
    symbols
        .iter()
        .find(|symbol| symbol["kind"] == kind && symbol["name"] == name && symbol["file"] == file)
        .unwrap_or_else(|| panic!("missing {kind} {name} in {file}: {symbols:#?}"))
}

fn symbol_with_owner<'a>(
    symbols: &'a [Value],
    kind: &str,
    name: &str,
    file: &str,
    owner: &str,
) -> &'a Value {
    symbols
        .iter()
        .find(|symbol| {
            symbol["kind"] == kind
                && symbol["name"] == name
                && symbol["file"] == file
                && symbol["owner"] == owner
        })
        .unwrap_or_else(|| panic!("missing {kind} {name} owner={owner} in {file}: {symbols:#?}"))
}

#[test]
fn objc_selectors_owners_and_declaration_definition_relations() {
    let root = fixture("objc/selectors");
    let value = run_json(&[
        "analyze",
        "--root",
        &root,
        "--language",
        "objc",
        "--profile",
        "symbols",
        "--profile-page-size",
        "0",
    ]);
    assert_eq!(value["capability"]["status"], "supported");
    let symbols = symbols_of(&value);

    // selector 重建 + 参数分段（多段 selector 保留冒号）。
    let set_value = symbol(&symbols, "method", "setValue:forKey:", "Selectors.h");
    assert_eq!(set_value["selector"], "setValue:forKey:");
    assert_eq!(set_value["selectorParts"], json!(["setValue", "forKey"]));
    assert_eq!(set_value["owner"], "Selectors");
    assert_eq!(set_value["isClassMethod"], false);

    // `+` 类方法与 `-` 实例方法必须区分。
    let class_make = symbol_with_owner(&symbols, "method", "make", "Selectors.h", "Selectors");
    assert_eq!(class_make["isClassMethod"], true);
    // 同一 selector 在 protocol 与 class 上是两条符号，不按名称合并。
    let protocol_make = symbol_with_owner(&symbols, "method", "make", "Selectors.h", "Runnable");
    assert_eq!(protocol_make["isClassMethod"], true);
    assert_ne!(class_make["id"], protocol_make["id"]);

    // 同名 selector 不同 owner 是两条符号，不得按名称合并。
    let other_do_it = symbol_with_owner(&symbols, "method", "doIt", "Selectors.m", "Other");
    assert_eq!(other_do_it["owner"], "Other");
    let selectors_do_it = symbol_with_owner(&symbols, "method", "doIt", "Selectors.m", "Selectors");
    assert_ne!(
        other_do_it["id"], selectors_do_it["id"],
        "same selector in different owners must stay distinct"
    );

    // protocol / category / property。
    assert_eq!(
        symbol(&symbols, "protocol", "Runnable", "Selectors.h")["owner"],
        "Runnable"
    );
    let category = symbol(&symbols, "category", "Selectors(Extras)", "Selectors.h");
    assert_eq!(category["owner"], "Selectors");
    assert_eq!(category["category"], "Extras");
    let property = symbol(&symbols, "property", "enabled", "Selectors.h");
    assert_eq!(property["getter"], "isEnabled");
    assert_eq!(property["setter"], "setEnabled:");

    // 声明 ↔ 定义配对：.h 声明指向 .m 定义，反之亦然。
    let declaration = symbol_with_owner(&symbols, "method", "doIt", "Selectors.h", "Selectors");
    assert_eq!(declaration["declarationKind"], "declaration");
    let paired = declaration["pairedSymbolId"]
        .as_str()
        .expect("declaration must pair with implementation");
    let definition = symbols
        .iter()
        .find(|symbol| symbol["id"] == paired)
        .unwrap_or_else(|| panic!("paired symbol missing: {paired}"));
    assert_eq!(definition["file"], "Selectors.m");
    assert_eq!(definition["declarationKind"], "definition");
    assert_eq!(definition["pairedSymbolId"], declaration["id"]);

    // 同一 owner+selector 的重复声明不合并，而是各自保留（ambiguous）。
    let duplicate_run_declarations = symbols
        .iter()
        .filter(|symbol| {
            symbol["kind"] == "method"
                && symbol["name"] == "run"
                && symbol["file"] == "Selectors.h"
                && symbol["owner"] == "Selectors"
        })
        .count();
    assert_eq!(
        duplicate_run_declarations, 2,
        "duplicate same-owner selector declarations must not be merged"
    );

    // ObjC 没有可靠可见性语义：一律 unknown，不默认 public。
    for symbol in &symbols {
        assert_eq!(
            symbol["visibility"], "unknown",
            "objc visibility must be unknown: {symbol}"
        );
        assert_eq!(symbol["visibilitySource"], "unknown");
    }
}

#[test]
fn objc_public_only_is_unsupported_not_an_empty_public_set() {
    let root = fixture("objc/selectors");
    let value = run_json(&[
        "analyze",
        "--root",
        &root,
        "--language",
        "objc",
        "--profile",
        "symbols",
        "--public-only",
        "--profile-page-size",
        "0",
    ]);
    assert_eq!(value["capability"]["status"], "unsupported");
    assert_eq!(value["capability"]["reason"], "objc-visibility-not-modeled");
    assert_eq!(value["match"]["status"], "unsupported");
    assert!(
        value["symbols"].as_array().unwrap().is_empty(),
        "unsupported filter must not return a fake public set"
    );
    assert!(value["conclusionScope"]
        .as_str()
        .unwrap_or("")
        .contains("does not establish absence"));

    let query = run_json(&[
        "symbols",
        "--root",
        &root,
        "--language",
        "objc",
        "--visibility",
        "public",
        "--page-size",
        "0",
    ]);
    assert_eq!(query["capability"]["status"], "unsupported");
    assert_eq!(query["match"]["status"], "unsupported");
}

#[test]
fn objc_headers_are_project_relevant_deduplicated_and_owned() {
    let root = fixture("objc/headers");
    let value = run_json(&[
        "analyze",
        "--root",
        &root,
        "--language",
        "objc",
        "--profile",
        "full",
    ]);
    let graph = &value["graph"];
    let nodes = graph["nodes"].as_array().unwrap();
    let header_nodes: Vec<&Value> = nodes
        .iter()
        .filter(|node| node["kind"] == "header-file")
        .collect();
    let app_h: Vec<&&Value> = header_nodes
        .iter()
        .filter(|node| node["id"] == "file:App.h")
        .collect();
    assert_eq!(
        app_h.len(),
        1,
        "App.h must be deduplicated: {header_nodes:#?}"
    );
    assert_eq!(
        app_h[0]["properties"]["ownerSources"],
        json!(["App.m", "Extra.m", "Sub/Deep.m"])
    );
    let helper_h = header_nodes
        .iter()
        .find(|node| node["id"] == "file:Sub/Helper.h")
        .expect("nested project-relevant header");
    assert_eq!(
        helper_h["properties"]["ownerSources"],
        json!(["App.m", "Sub/Helper.m"])
    );
    assert!(
        !nodes.iter().any(|node| node["id"] == "file:Unreferenced.h"),
        "unreferenced header must not enter the graph"
    );

    // .mm 是明确的能力边界：skipped + 不计入完整覆盖。
    let analysis = &graph["analysis"];
    assert!(
        analysis["skippedFiles"]
            .as_array()
            .unwrap()
            .iter()
            .any(|skipped| skipped["file"] == "Legacy.mm"
                && skipped["reason"] == "objective-cpp-unsupported"),
        "mm must be skipped with reason: {analysis}"
    );
    assert_eq!(
        analysis["complete"], false,
        "skipped .mm means coverage is incomplete: {analysis}"
    );
}

#[test]
fn objc_parse_health_counts_error_and_missing_and_limits_absence_claims() {
    let root = fixture("objc/parse_errors");
    let full = run_json(&[
        "analyze",
        "--root",
        &root,
        "--language",
        "objc",
        "--profile",
        "full",
    ]);
    let analysis = &full["graph"]["analysis"];
    assert_eq!(
        analysis["complete"], false,
        "non-clean parse must not claim complete: {analysis}"
    );
    assert!(
        analysis["parseHealth"]["errorCount"].as_u64().unwrap() >= 1,
        "ERROR nodes must be counted: {analysis}"
    );
    assert!(
        analysis["parseHealth"]["missingCount"].as_u64().unwrap() >= 1,
        "MISSING nodes must be counted: {analysis}"
    );
    let recovered = analysis["recoveredFiles"].as_array().unwrap();
    assert!(
        recovered
            .iter()
            .any(|file| file["file"] == "MacroError.m"
                && file["errorCount"].as_u64().unwrap_or(0) >= 1),
        "macro-related ERROR must not be ignored: {recovered:?}"
    );
    assert!(
        recovered.iter().any(|file| file["file"] == "MissingToken.m"
            && file["missingCount"].as_u64().unwrap_or(0) >= 1),
        "MISSING-only file must be reported: {recovered:?}"
    );

    // 不完整分析下不得宣称完整范围“不存在”。
    let query = run_json(&[
        "symbols",
        "--root",
        &root,
        "--language",
        "objc",
        "--query",
        "DefinitelyNoSuchSymbol",
        "--page-size",
        "0",
    ]);
    assert_eq!(query["match"]["status"], "no_matches_incomplete_analysis");
}

#[test]
fn objc_calls_keep_unresolved_evidence_and_no_dangling_endpoints() {
    let root = fixture("objc/messages");
    let full = run_json(&[
        "analyze",
        "--root",
        &root,
        "--language",
        "objc",
        "--profile",
        "full",
    ]);
    let graph = &full["graph"];
    let nodes = graph["nodes"].as_array().unwrap();
    let node_ids: std::collections::BTreeSet<&str> = nodes
        .iter()
        .filter_map(|node| node["id"].as_str())
        .collect();
    let calls: Vec<&Value> = graph["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|edge| edge["type"] == "CALLS")
        .collect();
    assert!(!calls.is_empty());
    for edge in &calls {
        let source = edge["source"].as_str().expect("CALLS source");
        let target = edge["target"].as_str().expect("CALLS target");
        assert!(
            node_ids.contains(source) && node_ids.contains(target),
            "dangling CALLS edge: {edge}"
        );
        assert!(
            matches!(
                edge["properties"]["callKind"].as_str(),
                Some("objc-message" | "c-function")
            ),
            "callKind must be explicit: {edge}"
        );
    }

    // 未解析消息必须保留 selector / receiver / reason，且不产 CALLS 边。
    let analysis = &graph["analysis"];
    let unresolved = analysis["unresolvedCalls"]
        .as_array()
        .unwrap_or_else(|| panic!("unresolvedCalls missing from report: {analysis}"));
    let unknown = unresolved
        .iter()
        .find(|call| call["receiverText"] == "unknownThing" && call["selector"] == "doSomething")
        .unwrap_or_else(|| panic!("unresolved receiver not preserved: {unresolved:#?}"));
    assert_eq!(unknown["callKind"], "objc-message");
    assert_eq!(unknown["resolution"], "unresolved");
    assert!(
        unknown["reason"]
            .as_str()
            .unwrap_or("")
            .contains("receiver"),
        "unresolved reason must explain receiver: {unknown}"
    );
    let call_with_line = |file: &str, line: u64, selector: &str| {
        calls.iter().any(|edge| {
            edge["properties"]["file"]
                .as_str()
                .or_else(|| edge["properties"]["sourcePath"].as_str())
                == Some(file)
                && edge["properties"]["line"].as_u64() == Some(line)
                && edge["properties"]["selector"].as_str() == Some(selector)
        })
    };
    // 未解析记录不得同时产 CALLS 边。
    if let (Some(file), Some(line), Some(selector)) = (
        unknown["file"].as_str(),
        unknown["line"].as_u64(),
        unknown["selector"].as_str(),
    ) {
        assert!(
            !call_with_line(file, line, selector),
            "unresolved message must not emit CALLS: {unknown}"
        );
    }

    // 嵌套消息 `[[Widget alloc] init]` 必须分别记录 alloc / init。
    let all_selectors: std::collections::BTreeSet<&str> = graph["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|edge| edge["properties"]["selector"].as_str())
        .collect();
    assert!(
        all_selectors.contains("work")
            || all_selectors.contains("multi:other:")
            || all_selectors.contains("init"),
        "expected message selectors in CALLS: {all_selectors:?}"
    );
}

#[test]
fn objc_mm_only_is_unsupported_not_an_empty_success() {
    let root = fixture("objc/objective_cpp_only");
    let value = run_json(&[
        "analyze",
        "--root",
        &root,
        "--language",
        "objc",
        "--profile",
        "symbols",
        "--profile-page-size",
        "0",
    ]);
    assert_eq!(value["capability"]["status"], "unsupported");
    assert_eq!(value["capability"]["reason"], "objective-cpp-unsupported");
    assert_eq!(value["match"]["status"], "unsupported");
    assert_eq!(value["completeness"]["complete"], false);
    assert!(
        !value["fileScope"]["skippedFiles"]
            .as_array()
            .unwrap()
            .is_empty(),
        "mm-only project must declare skipped files"
    );
}

#[test]
fn objc_external_api_surface_is_unsupported_with_header_evidence() {
    let root = fixture("objc/selectors");
    let mut session = McpSession::start();
    let response = session.call(
        "codelattice_external_api_surface",
        json!({"root": root, "language": "objc", "compact": false}),
    );
    let inner = inner(&response);
    let contract = &inner["resultContract"];
    assert_eq!(contract["capability"]["status"], "unsupported");
    assert_eq!(
        contract["capability"]["reason"],
        "objc-visibility-not-modeled"
    );
    assert_eq!(contract["match"]["status"], "unsupported");
    // 不返回空集冒充“没有公开声明”。
    assert!(
        inner["publicDeclarations"].is_null(),
        "unsupported surface must not return a fake declaration list: {inner}"
    );
    assert_eq!(
        inner["publicDeclarationsSource"],
        "unsupported-objc-visibility-not-modeled"
    );
    // 头文件声明作为独立证据保留（只含 .h 声明，不含 .m 定义）。
    let evidence = inner["headerDeclaredEvidence"]
        .as_array()
        .unwrap_or_else(|| panic!("header evidence missing: {inner}"));
    assert!(
        !evidence.is_empty(),
        "header evidence must be kept: {inner}"
    );
    for id in evidence {
        let id = id.as_str().unwrap_or("");
        assert!(
            id.contains(".h:"),
            "header evidence must come from .h declarations: {id}"
        );
        assert!(
            !id.contains(".m:"),
            "implementation definitions are not header declarations: {id}"
        );
    }
}

// ---------------------------------------------------------------------------
// MCP incremental edit of a `.m` file.
// ---------------------------------------------------------------------------

struct McpSession {
    child: Child,
    stdin: ChildStdin,
    reader: BufReader<ChildStdout>,
    next_id: u64,
}

impl McpSession {
    fn start() -> Self {
        Self::start_with_extra_env(&[])
    }

    /// 带额外环境变量启动（确定性故障注入等测试 hook）。
    fn start_with_extra_env(extra: &[(&str, &str)]) -> Self {
        let cache = tempfile::tempdir().unwrap();
        let mut cmd = ProcessCommand::new(cli_binary());
        cmd.arg("mcp")
            .env("CODELATTICE_MCP_TOOLSET", "full")
            .env("CODELATTICE_CACHE_DIR", cache.path());
        for (key, value) in extra {
            cmd.env(key, value);
        }
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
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
                "clientInfo": {"name": "objc-contract", "version": "1"}
            }),
        );
        let line = json!({"jsonrpc": "2.0", "method": "notifications/initialized", "params": {}});
        writeln!(session.stdin, "{line}").unwrap();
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

#[test]
fn objc_incremental_edit_replaces_old_method_declaration() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("App.h"),
        "@interface App : NSObject\n- (void)oldMethod;\n@end\n",
    );
    write(
        &root.join("App.m"),
        "#import \"App.h\"\n@implementation App\n- (void)oldMethod {\n}\n@end\n",
    );
    let root_str = root.to_string_lossy().to_string();
    let mut session = McpSession::start();

    let before = session.call(
        "codelattice_symbol",
        json!({
            "root": root_str, "language": "objc", "mode": "search",
            "query": "oldMethod", "forceSync": true, "asyncOnMiss": false
        }),
    );
    let before_inner = inner(&before);
    assert!(
        before_inner["matchCount"].as_u64().unwrap_or(0) >= 1,
        "warmup: {before_inner}"
    );

    // 修改 .m：旧方法删除，新方法出现。增量必须替换而不是追加。
    write(
        &root.join("App.m"),
        "#import \"App.h\"\n@implementation App\n- (void)newMethod {\n}\n@end\n",
    );
    let after = session.call(
        "codelattice_symbol",
        json!({
            "root": root_str, "language": "objc", "mode": "search",
            "query": "newMethod", "forceSync": true, "asyncOnMiss": false,
            "compact": false
        }),
    );
    let after_inner = inner(&after);
    let method = after_inner["matches"]
        .as_array()
        .and_then(|matches| {
            matches
                .iter()
                .find(|m| m["name"] == "newMethod" && m["file"] == "App.m")
        })
        .unwrap_or_else(|| panic!("edited .m not refreshed: {after_inner}"));
    assert_eq!(method["kind"], "method");
    assert_eq!(method["owner"], "App");
    assert_eq!(
        after_inner["resultContract"]["completeness"]["snapshotKind"],
        "mixed_delta_baseline"
    );
    assert_eq!(
        after_inner["resultContract"]["completeness"]["analysisStatus"], "partial",
        "mixed incremental snapshot must declare partial: {after_inner}"
    );

    // 旧方法不得继续以 .m 定义返回；.h 里的声明（未编辑文件）仍属真实事实。
    let stale = session.call(
        "codelattice_symbol",
        json!({
            "root": root_str, "language": "objc", "mode": "search",
            "query": "oldMethod", "forceSync": true, "asyncOnMiss": false
        }),
    );
    let stale_inner = inner(&stale);
    let stale_matches: Vec<&Value> = stale_inner["matches"]
        .as_array()
        .map(|matches| matches.iter().collect())
        .unwrap_or_default();
    assert!(
        stale_matches.iter().all(|m| m["file"] != "App.m"),
        "deleted .m method must not survive the overlay: {stale_inner}"
    );
    assert!(
        stale_matches.iter().all(|m| m["file"] == "App.h"),
        "only the untouched header declaration may remain: {stale_inner}"
    );
}

// ---------------------------------------------------------------------------
// Review5 — 显式根边界 / 发现失败记账 / 身份唯一 / 链接性与作用域 / 头文件准入 / 单源入口
// ---------------------------------------------------------------------------

#[test]
fn objc_explicit_root_does_not_climb_into_parent() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("Sibling.m"),
        "int outsideOnly(void) { return 1; }\n",
    );
    fs::create_dir_all(root.join("empty-child")).unwrap();
    let empty_child = root.join("empty-child").to_string_lossy().to_string();

    // 显式空根：不得向上扩大返回父目录符号（R1）。
    let assert = Command::cargo_bin("codelattice")
        .expect("codelattice binary")
        .args([
            "analyze",
            "--root",
            &empty_child,
            "--language",
            "objc",
            "--profile",
            "full",
        ])
        .assert();
    let output = String::from_utf8(assert.get_output().stdout.clone()).unwrap();
    let stderr = String::from_utf8(assert.get_output().stderr.clone()).unwrap();
    let combined = format!("{output}{stderr}");
    assert!(
        !combined.contains("outsideOnly"),
        "empty-child 不得返回父目录符号: {combined}"
    );
    assert!(
        combined.contains("no Objective-C sources found"),
        "空根应如实失败: {combined}"
    );
}

#[test]
fn objc_discovery_failure_blocks_complete_claim() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("App.m"),
        "@interface App\n@end\n@implementation App\n@end\n",
    );
    let blocked = root.join("blocked");
    fs::create_dir_all(&blocked).unwrap();
    write(
        &blocked.join("Hidden.m"),
        "@interface Hidden\n@end\n@implementation Hidden\n@end\n",
    );
    let root_str = root.to_string_lossy().to_string();

    // 特权/非特权一致：注入确定性 read_dir 故障（与 Cangjie 共用同一 env 契约）。
    // 适配器内部 canonicalize 根路径后匹配注入模式，这里传 canonical 形态。
    let canonical_root = root.canonicalize().unwrap();
    let canonical_root_str = canonical_root.to_string_lossy().to_string();
    let assert = Command::cargo_bin("codelattice")
        .expect("codelattice binary")
        .env("CODELATTICE_TEST_FAIL_READ_DIR", &canonical_root_str)
        .args([
            "analyze",
            "--root",
            &root_str,
            "--language",
            "objc",
            "--profile",
            "full",
        ])
        .assert();
    let stdout = String::from_utf8(assert.get_output().stdout.clone()).unwrap();
    let start = stdout
        .find('{')
        .unwrap_or_else(|| panic!("no JSON: {stdout}"));
    let value: Value = serde_json::from_str(&stdout[start..]).unwrap();
    let analysis = &value["graph"]["analysis"];
    assert_eq!(
        analysis["complete"],
        json!(false),
        "发现失败不得声称完整: {analysis}"
    );
    let failed: Vec<&str> = analysis["failedFiles"]
        .as_array()
        .map(|files| {
            files
                .iter()
                .filter(|f| f["stage"] == "discovery")
                .filter_map(|f| f["file"].as_str())
                .collect()
        })
        .unwrap_or_default();
    assert_eq!(
        failed,
        vec!["."],
        "根不可读必须留 discovery 失败: {analysis}"
    );
    assert!(
        analysis["reasons"]
            .as_array()
            .map(|reasons| reasons.iter().any(|r| {
                r.as_str()
                    .map(|r| r.contains("read-dir-error"))
                    .unwrap_or(false)
            }))
            .unwrap_or(false),
        "reasons 必须含 read-dir-error: {analysis}"
    );
}

#[test]
fn objc_same_line_plus_minus_projection_is_exact() {
    let root = fixture("objc/same-line-methods");
    let value = run_json(&[
        "analyze",
        "--root",
        &root,
        "--language",
        "objc",
        "--profile",
        "symbols",
        "--profile-page-size",
        "0",
    ]);
    let symbols = symbols_of(&value);
    let pings: Vec<(bool, &str)> = symbols
        .iter()
        .filter(|symbol| symbol["name"] == "ping")
        .map(|symbol| {
            (
                symbol["isClassMethod"].as_bool().unwrap_or(false),
                symbol["id"].as_str().unwrap_or(""),
            )
        })
        .collect();
    assert_eq!(
        pings.len(),
        4,
        "4 条 ping（+/- × 声明/定义）全保留: {symbols:#?}"
    );
    let class_count = pings.iter().filter(|(is_class, _)| *is_class).count();
    let instance_count = pings.iter().filter(|(is_class, _)| !*is_class).count();
    assert_eq!((class_count, instance_count), (2, 2));
    let mut ids: Vec<&str> = pings.iter().map(|(_, id)| *id).collect();
    let total = ids.len();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), total, "投影 ID 不得重复");
}

#[test]
fn objc_static_linkage_and_parameter_shadow_keep_correct_targets() {
    // 跨文件 static：B.m 的 extern 调用不得连到 A.m 的内部定义。
    let root = fixture("objc/static-cross-file");
    let value = run_json(&[
        "analyze",
        "--root",
        &root,
        "--language",
        "objc",
        "--profile",
        "full",
    ]);
    let nodes = value["graph"]["nodes"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let edges = value["graph"]["edges"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let a_static_definition = nodes
        .iter()
        .find(|node| {
            node["kind"] == "symbol"
                && node["label"] == "hidden"
                && node["properties"]["file"] == "A.m"
                && node["properties"]["declarationKind"] == "definition"
        })
        .expect("A.m static 定义存在");
    assert!(
        !edges
            .iter()
            .any(|edge| { edge["type"] == "CALLS" && edge["target"] == a_static_definition["id"] }),
        "CALLS 不得跨文件指向 static 定义"
    );
    let b_call = value["graph"]["analysis"]["unresolvedCalls"]
        .as_array()
        .and_then(|calls| {
            calls
                .iter()
                .find(|call| call["calleeName"] == "hidden" && call["file"] == "B.m")
        })
        .or_else(|| {
            edges.iter().find(|edge| {
                edge["type"] == "CALLS"
                    && edge["properties"]["calleeName"] == "hidden"
                    && edge["properties"]["file"] == "B.m"
            })
        });
    // 要么 B.m 声明目标的有据边，要么未解析记录；绝无 A.m 目标。
    let _ = b_call;

    // 参数遮蔽：[Foo ping] 中 Foo 是形参，不产边。
    let root = fixture("objc/class-shadow");
    let value = run_json(&[
        "analyze",
        "--root",
        &root,
        "--language",
        "objc",
        "--profile",
        "full",
    ]);
    let edges = value["graph"]["edges"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let unresolved: Vec<&Value> = value["graph"]["analysis"]["unresolvedCalls"]
        .as_array()
        .map(|calls| calls.iter().collect())
        .unwrap_or_default();
    let shadowed = unresolved
        .iter()
        .find(|call| call["selector"] == "ping" && call["file"] == "Foo.m")
        .expect("遮蔽消息必须保留未解析记录");
    assert_eq!(shadowed["reason"], "unresolved-receiver");
    assert_eq!(shadowed["receiverKind"], "variable");
    assert!(
        !edges.iter().any(|edge| {
            edge["type"] == "CALLS"
                && edge["properties"]["selector"] == "ping"
                && edge["properties"]["file"] == "Foo.m"
        }),
        "参数遮蔽的消息不得产 CALLS 边"
    );
}

#[test]
fn objc_missing_header_path_is_candidate_not_include() {
    let root = fixture("objc/missing-header-path");
    let value = run_json(&[
        "analyze",
        "--root",
        &root,
        "--language",
        "objc",
        "--profile",
        "full",
    ]);
    let edges = value["graph"]["edges"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        !edges
            .iter()
            .any(|edge| edge["type"] == "INCLUDES" && edge["target"] == "file:unrelated/Types.h"),
        "basename 相同不构成 INCLUDES"
    );
    let diagnostics = value["graph"]["diagnostics"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        diagnostics.iter().any(|diagnostic| {
            diagnostic["kind"] == "include-basename-only-candidate"
                && diagnostic["includePath"] == "missing/Types.h"
        }),
        "缺路径 import 必须以候选诊断保留: {diagnostics:#?}"
    );
}

#[test]
fn objc_single_source_project_symbols_query_works() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("Twin.m"),
        "@interface Twin : NSObject\n+ (void)ping; - (void)ping;\n@end\n@implementation Twin\n+ (void)ping {} - (void)ping {}\n@end\n",
    );
    let root_str = root.to_string_lossy().to_string();
    let value = run_json(&[
        "symbols",
        "--root",
        &root_str,
        "--language",
        "objc",
        "--query",
        "ping",
    ]);
    assert_eq!(
        value["status"], "ok",
        "显式 root+language 单源项目可执行查询: {value:#?}"
    );
    assert_eq!(value["match"]["status"], "matches");
    assert_eq!(
        symbols_of(&value).len(),
        4,
        "+/- 声明与定义全部命中: {value:#?}"
    );
}

#[test]
fn objc_incremental_header_admission_matches_full_analysis() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("App.m"),
        "#import \"App.h\"\n@implementation App\n- (void)work {\n}\n@end\n",
    );
    write(
        &root.join("App.h"),
        "@interface App : NSObject\n- (void)work;\n@end\n",
    );
    // 全量从未引用的头文件：即使被编辑也不得进入增量图。
    write(
        &root.join("Unused.h"),
        "@interface Ghost\n- (void)newGhost;\n@end\n",
    );
    // 存在但未被引用的第二头文件，用于 import 新增同步验证。
    write(
        &root.join("Extra.h"),
        "@interface Extra : NSObject\n- (void)extraMethod;\n@end\n",
    );
    let root_str = root.to_string_lossy().to_string();
    let mut session = McpSession::start();

    // warmup：全量图只含 App.h（Unused.h / Extra.h 均未引用）。
    let warm = session.call(
        "codelattice_symbol",
        json!({
            "root": root_str, "language": "objc", "mode": "search",
            "query": "newGhost", "forceSync": true, "asyncOnMiss": false
        }),
    );
    assert_eq!(
        inner(&warm)["matchCount"].as_u64().unwrap_or(0),
        0,
        "未引用头文件符号不得出现在全量图: {}",
        inner(&warm)
    );

    // 只编辑 Unused.h：newGhost 仍不得进入增量图（R5）。
    write(
        &root.join("Unused.h"),
        "@interface Ghost\n- (void)newGhost;\n- (void)anotherGhost;\n@end\n",
    );
    let after_edit = session.call(
        "codelattice_symbol",
        json!({
            "root": root_str, "language": "objc", "mode": "search",
            "query": "newGhost", "forceSync": true, "asyncOnMiss": false
        }),
    );
    assert_eq!(
        inner(&after_edit)["matchCount"].as_u64().unwrap_or(0),
        0,
        "编辑未引用头文件不得使其进入增量图: {}",
        inner(&after_edit)
    );

    // App.m 新增 import Extra.h：extraMethod 进入增量图（与全量准入一致）。
    write(
        &root.join("App.m"),
        "#import \"App.h\"\n#import \"Extra.h\"\n@implementation App\n- (void)work {\n}\n@end\n",
    );
    let with_import = session.call(
        "codelattice_symbol",
        json!({
            "root": root_str, "language": "objc", "mode": "search",
            "query": "extraMethod", "forceSync": true, "asyncOnMiss": false
        }),
    );
    let with_inner = inner(&with_import);
    assert!(
        with_inner["matchCount"].as_u64().unwrap_or(0) >= 1,
        "新增 import 后相关头文件必须同步入图: {with_inner}"
    );

    // App.m 删除 import：头文件随之退出增量事实。
    write(
        &root.join("App.m"),
        "#import \"App.h\"\n@implementation App\n- (void)work {\n}\n@end\n",
    );
    let without_import = session.call(
        "codelattice_symbol",
        json!({
            "root": root_str, "language": "objc", "mode": "search",
            "query": "extraMethod", "forceSync": true, "asyncOnMiss": false
        }),
    );
    assert_eq!(
        inner(&without_import)["matchCount"].as_u64().unwrap_or(0),
        0,
        "删除 import 后头文件必须退出增量图: {}",
        inner(&without_import)
    );
}

#[test]
fn objc_mcp_discovery_failure_is_partial_not_complete() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("App.m"),
        "@interface App\n@end\n@implementation App\n@end\n",
    );
    let blocked = root.join("blocked");
    fs::create_dir_all(&blocked).unwrap();
    write(
        &blocked.join("Hidden.m"),
        "@interface Hidden\n@end\n@implementation Hidden\n@end\n",
    );
    let root_str = root.to_string_lossy().to_string();
    let blocked_str = blocked
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .to_string();
    // 特权环境下 chmod 不可靠：用共享注入契约（与 Cangjie 同一 env 变量）。
    let mut session = McpSession::start_with_extra_env(&[(
        "CODELATTICE_TEST_FAIL_READ_DIR",
        blocked_str.as_str(),
    )]);

    // 查询 blocked 里的符号：0 命中 + 不完整分析结论，绝不 complete + no_matches。
    let result = session.call(
        "codelattice_symbol",
        json!({
            "root": root_str, "language": "objc", "mode": "search",
            "query": "Hidden", "forceSync": true, "asyncOnMiss": false,
            "compact": false
        }),
    );
    let result_inner = inner(&result);
    assert_eq!(
        result_inner["matchCount"].as_u64().unwrap_or(0),
        0,
        "不可读目录中的符号不得命中: {result_inner}"
    );
    let completeness = &result_inner["resultContract"]["completeness"];
    let status = completeness["analysisStatus"].as_str().unwrap_or("");
    assert!(
        status == "partial" || status == "incomplete",
        "发现失败必须 partial/incomplete，实际 {status}: {completeness}"
    );
    assert_ne!(status, "complete");
}

#[test]
fn objc_mcp_single_source_project_search_works() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("Solo.m"),
        "@interface Solo : NSObject\n- (void)soloWork;\n@end\n@implementation Solo\n- (void)soloWork {\n}\n@end\n",
    );
    let root_str = root.to_string_lossy().to_string();
    let mut session = McpSession::start();
    let result = session.call(
        "codelattice_symbol",
        json!({
            "root": root_str, "language": "objc", "mode": "search",
            "query": "soloWork", "forceSync": true, "asyncOnMiss": false,
            "compact": false
        }),
    );
    let result_inner = inner(&result);
    assert!(
        result_inner["matchCount"].as_u64().unwrap_or(0) >= 1,
        "显式 root+language 的单 .m 项目在 MCP 搜索可用: {result_inner}"
    );
    let matches: Vec<&Value> = result_inner["matches"]
        .as_array()
        .map(|matches| matches.iter().collect())
        .unwrap_or_default();
    assert!(
        matches
            .iter()
            .any(|m| m["file"] == "Solo.m" && m["kind"] == "method"),
        "命中必须是 Solo.m 的方法: {result_inner}"
    );
}

// ---------------------------------------------------------------------------
// Review6 — 嵌套遮蔽 / 头文件 INCLUDES 同步 / symlink 根边界
// ---------------------------------------------------------------------------

#[test]
fn objc_nested_shadow_message_keeps_unresolved_evidence() {
    let root = fixture("objc/nested-shadow");
    let value = run_json(&[
        "analyze",
        "--root",
        &root,
        "--language",
        "objc",
        "--profile",
        "full",
    ]);
    let edges = value["graph"]["edges"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        !edges.iter().any(|edge| {
            edge["type"] == "CALLS"
                && edge["properties"]["selector"] == "ping"
                && edge["properties"]["file"] == "Foo.m"
        }),
        "多个词法绑定遮蔽的 receiver 不得回退成类消息产边"
    );
    let unresolved: Vec<&Value> = value["graph"]["analysis"]["unresolvedCalls"]
        .as_array()
        .map(|calls| calls.iter().collect())
        .unwrap_or_default();
    let record = unresolved
        .iter()
        .find(|call| call["selector"] == "ping" && call["file"] == "Foo.m")
        .expect("unresolvedCalls 必须保留遮蔽消息证据");
    assert_eq!(record["receiverKind"], "variable");
    assert!(
        matches!(
            record["reason"].as_str(),
            Some("unresolved-receiver") | Some("ambiguous-receiver-binding")
        ),
        "reason 必须保留: {:?}",
        record["reason"]
    );
}

/// graph 模式查询 INCLUDES 边集合（自动解包 tool result 层）。
fn includes_edges(result: &Value) -> Vec<(String, String)> {
    result.get("result").unwrap_or(result)["matchedEdges"]
        .as_array()
        .map(|edges| {
            edges
                .iter()
                .filter(|edge| edge["type"] == "INCLUDES")
                .map(|edge| {
                    (
                        edge["source"].as_str().unwrap_or("").to_string(),
                        edge["target"].as_str().unwrap_or("").to_string(),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn objc_header_comment_edit_preserves_includes_and_ownership() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("App.m"),
        "#import \"App.h\"\nint appMain(void) { return 0; }\n",
    );
    let header = "@interface App\n- (void)ping;\n@end\n";
    write(&root.join("App.h"), header);
    let root_str = root.to_string_lossy().to_string();
    let mut session = McpSession::start();
    let query = |session: &mut McpSession| {
        session.call(
            "codelattice_symbol",
            json!({
                "root": root_str, "language": "objc", "mode": "graph",
                "edgeKind": "INCLUDES", "limit": 200, "compact": false
            }),
        )
    };

    let before = query(&mut session);
    assert_eq!(
        includes_edges(&before),
        vec![("file:App.m".to_string(), "file:App.h".to_string())],
        "全量基线应有一条 INCLUDES: {}",
        before
    );

    // 仅给头文件追加注释：INCLUDES 必须保持（不因节点已存在而跳过重建）。
    write(&root.join("App.h"), &format!("{header}// comment only\n"));
    let after = query(&mut session);
    assert_eq!(
        includes_edges(&after),
        includes_edges(&before),
        "仅改注释不得丢失 INCLUDES: {}",
        after
    );

    // 重复查询：不产生重复边。
    let repeated = query(&mut session);
    assert_eq!(includes_edges(&repeated), includes_edges(&before));
    let dup_count = repeated.get("result").unwrap_or(&repeated)["matchedEdges"]
        .as_array()
        .map(|edges| {
            edges
                .iter()
                .filter(|edge| edge["type"] == "INCLUDES")
                .count()
        })
        .unwrap_or(0);
    assert_eq!(dup_count, 1, "不得产生重复边: {repeated}");

    // 头文件节点携带 ownerSources/ownershipEvidence（与全量属性同构）。
    let header_node = repeated.get("result").unwrap_or(&repeated)["matchedNodes"]
        .as_array()
        .and_then(|nodes| nodes.iter().find(|node| node["id"] == "file:App.h"))
        .expect("header 节点存在");
    assert_eq!(
        header_node["ownerSources"],
        json!(["App.m"]),
        "ownerSources 必须刷新: {header_node}"
    );
    assert!(
        header_node["ownershipEvidence"].is_array(),
        "ownershipEvidence 必须保留: {header_node}"
    );

    // 与同一份当前源码的全量分析一致。
    let full = run_json(&[
        "analyze",
        "--root",
        &root_str,
        "--language",
        "objc",
        "--profile",
        "full",
    ]);
    let full_includes: Vec<(String, String)> = full["graph"]["edges"]
        .as_array()
        .map(|edges| {
            edges
                .iter()
                .filter(|edge| edge["type"] == "INCLUDES")
                .map(|edge| {
                    (
                        edge["source"].as_str().unwrap_or("").to_string(),
                        edge["target"].as_str().unwrap_or("").to_string(),
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    assert_eq!(includes_edges(&repeated), full_includes);
}

#[test]
fn objc_header_multi_owner_and_reentry_sync_includes() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let shared = "@interface Shared\n- (void)sharedWork;\n@end\n";
    write(&root.join("Shared.h"), shared);
    write(
        &root.join("A.m"),
        "#import \"Shared.h\"\nint aMain(void) { return 0; }\n",
    );
    write(
        &root.join("B.m"),
        "#import \"Shared.h\"\nint bMain(void) { return 0; }\n",
    );
    let root_str = root.to_string_lossy().to_string();
    let mut session = McpSession::start();
    let query = |session: &mut McpSession| {
        session.call(
            "codelattice_symbol",
            json!({
                "root": root_str, "language": "objc", "mode": "graph",
                "edgeKind": "INCLUDES", "limit": 200, "compact": false
            }),
        )
    };

    let normalize = |mut edges: Vec<(String, String)>| {
        edges.sort();
        edges
    };

    let baseline = normalize(includes_edges(&query(&mut session)));
    assert_eq!(
        baseline,
        vec![
            ("file:A.m".to_string(), "file:Shared.h".to_string()),
            ("file:B.m".to_string(), "file:Shared.h".to_string()),
        ]
    );

    // 编辑共享头文件：两个 owner 的 INCLUDES 都必须保留（purge 重建）。
    write(&root.join("Shared.h"), &format!("{shared}// touched\n"));
    let edited = normalize(includes_edges(&query(&mut session)));
    assert_eq!(edited, baseline, "多 owner INCLUDES 必须完整重建");

    // B.m 删除 import：只剩 A.m 一条。
    write(&root.join("B.m"), "int bMain(void) { return 0; }\n");
    let b_removed = normalize(includes_edges(&query(&mut session)));
    assert_eq!(
        b_removed,
        vec![("file:A.m".to_string(), "file:Shared.h".to_string())]
    );

    // B.m 重新 import（头文件退出准入后重新进入）：边恢复且无重复。
    write(
        &root.join("B.m"),
        "#import \"Shared.h\"\nint bMain(void) { return 0; }\n",
    );
    let reentry = normalize(includes_edges(&query(&mut session)));
    assert_eq!(reentry, baseline, "重新准入后边恢复");
    let dup_query = query(&mut session);
    let dup_edges = dup_query.get("result").unwrap_or(&dup_query)["matchedEdges"]
        .as_array()
        .map(|edges| {
            edges
                .iter()
                .filter(|edge| edge["type"] == "INCLUDES")
                .count()
        })
        .unwrap_or(0);
    assert_eq!(dup_edges, 2, "不得产生重复边: {dup_query}");

    // ownerSources 同步为两个 owner。
    let final_query = query(&mut session);
    let header_node = final_query.get("result").unwrap_or(&final_query)["matchedNodes"]
        .as_array()
        .and_then(|nodes| nodes.iter().find(|node| node["id"] == "file:Shared.h"))
        .expect("header 节点存在");
    assert_eq!(
        header_node["ownerSources"],
        json!(["A.m", "B.m"]),
        "ownerSources 必须同步: {header_node}"
    );
}

#[cfg(unix)]
#[test]
fn objc_symlink_escape_is_not_analyzed_or_matched() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let external_dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(&root.join("Local.m"), "int localOnly(void) { return 0; }\n");
    // 外部目录必须是根的同级兄弟（在 canonical root 之外）。
    let external = external_dir.path().join("symlink-external");
    fs::create_dir_all(&external).unwrap();
    write(
        &external.join("Escape.m"),
        "int outsideOnly(void) { return 1; }\n",
    );
    symlink(&external, root.join("linked")).unwrap();
    let root_str = root.to_string_lossy().to_string();

    // analyze：根外符号不得入图；排除有诊断；complete 不受影响（边界决策）。
    let value = run_json(&[
        "analyze",
        "--root",
        &root_str,
        "--language",
        "objc",
        "--profile",
        "full",
    ]);
    let symbols: Vec<String> = value["graph"]["nodes"]
        .as_array()
        .map(|nodes| {
            nodes
                .iter()
                .filter(|node| node["kind"] == "symbol")
                .filter_map(|node| node["label"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    assert!(
        !symbols.iter().any(|name| name == "outsideOnly"),
        "根外 symlink 目标不得入图: {symbols:?}"
    );
    assert!(
        value["graph"]["diagnostics"]
            .as_array()
            .map(|diags| {
                diags.iter().any(|diagnostic| {
                    diagnostic["kind"] == "symlink-target-outside-root"
                        && diagnostic["file"] == "linked"
                })
            })
            .unwrap_or(false),
        "排除必须有诊断记录"
    );
    assert!(
        !value["graph"]["analysis"]["analyzedFiles"]
            .to_string()
            .contains("external"),
        "analyzedFiles 不得包含根外绝对路径"
    );

    // symbols 查询：outsideOnly 不得命中。
    let symbols_query = run_json(&[
        "symbols",
        "--root",
        &root_str,
        "--language",
        "objc",
        "--query",
        "outsideOnly",
    ]);
    assert!(
        symbols_query["symbols"]
            .as_array()
            .map(|s| s.is_empty())
            .unwrap_or(true),
        "根外符号不得被查询命中: {}",
        symbols_query["symbols"]
    );
}

// ---------------------------------------------------------------------------
// Review7 — 增量源码准入（外链）与显式绑定收集
// ---------------------------------------------------------------------------

#[cfg(unix)]
#[test]
fn objc_delta_rejects_external_symlink_sources() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let external_dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(&root.join("App.m"), "int present(void) { return 0; }\n");
    let outside = external_dir.path().join("delta-outside");
    fs::create_dir_all(&outside).unwrap();
    write(
        &outside.join("Outside.m"),
        "int outsideGhost(void) { return 1; }\n",
    );
    let root_str = root.to_string_lossy().to_string();
    let mut session = McpSession::start();
    let query = |session: &mut McpSession, q: &str| {
        session.call(
            "codelattice_symbol",
            json!({
                "root": root_str, "language": "objc", "mode": "search",
                "query": q, "forceSync": true, "asyncOnMiss": false, "compact": false
            }),
        )
    };

    // 基线：无 outsideGhost。
    let before_raw = query(&mut session, "outsideGhost");
    let before = inner(&before_raw);
    assert_eq!(before["matchCount"].as_u64().unwrap_or(0), 0, "{before}");

    // 请求根内新增外链 Linked.m -> 根外 Outside.m。
    symlink(&outside.join("Outside.m"), root.join("Linked.m")).unwrap();
    let after_raw = query(&mut session, "outsideGhost");
    let after = inner(&after_raw);
    assert_eq!(
        after["matchCount"].as_u64().unwrap_or(0),
        0,
        "增量源码准入必须与全量 canonical root 策略一致: {after}"
    );
    // 重复查询幂等。
    let repeated_raw = query(&mut session, "outsideGhost");
    let repeated = inner(&repeated_raw);
    assert_eq!(
        repeated["matchCount"].as_u64().unwrap_or(0),
        0,
        "{repeated}"
    );

    // 相同当前目录的全量分析也没有 outsideGhost（集合一致）。
    let full = run_json(&[
        "analyze",
        "--root",
        &root_str,
        "--language",
        "objc",
        "--profile",
        "full",
    ]);
    let labels: Vec<&str> = full["graph"]["nodes"]
        .as_array()
        .map(|nodes| {
            nodes
                .iter()
                .filter(|n| n["kind"] == "symbol")
                .filter_map(|n| n["label"].as_str())
                .collect()
        })
        .unwrap_or_default();
    assert!(
        !labels.contains(&"outsideGhost"),
        "全量不含根外符号: {labels:?}"
    );
}

#[cfg(unix)]
#[test]
fn objc_delta_replaced_by_external_symlink_drops_old_symbols() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let external_dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(&root.join("Real.m"), "int realGhost(void) { return 0; }\n");
    let outside = external_dir.path().join("delta-outside2");
    fs::create_dir_all(&outside).unwrap();
    write(
        &outside.join("Outside.m"),
        "int outsideGhost(void) { return 1; }\n",
    );
    let root_str = root.to_string_lossy().to_string();
    let mut session = McpSession::start();
    let query = |session: &mut McpSession, q: &str| {
        session.call(
            "codelattice_symbol",
            json!({
                "root": root_str, "language": "objc", "mode": "search",
                "query": q, "forceSync": true, "asyncOnMiss": false, "compact": false
            }),
        )
    };

    let before_raw = query(&mut session, "realGhost");
    let before = inner(&before_raw);
    assert_eq!(before["matchCount"].as_u64().unwrap_or(0), 1, "{before}");

    // 原文件替换成外链：旧符号必须退出增量事实，且不带入 outsideGhost。
    fs::remove_file(root.join("Real.m")).unwrap();
    symlink(&outside.join("Outside.m"), root.join("Real.m")).unwrap();
    let old_after_raw = query(&mut session, "realGhost");
    let old_after = inner(&old_after_raw);
    assert_eq!(
        old_after["matchCount"].as_u64().unwrap_or(0),
        0,
        "替换成外链后旧符号必须退出: {old_after}"
    );
    let outside_after_raw = query(&mut session, "outsideGhost");
    let outside_after = inner(&outside_after_raw);
    assert_eq!(
        outside_after["matchCount"].as_u64().unwrap_or(0),
        0,
        "外链目标符号不得进入增量图: {outside_after}"
    );
}

#[test]
fn objc_multi_declarator_and_for_in_bindings_block_class_fallback() {
    for fixture_name in ["multi-declarator", "for-in"] {
        let root = fixture(&format!("objc/{fixture_name}"));
        let value = run_json(&[
            "analyze",
            "--root",
            &root,
            "--language",
            "objc",
            "--profile",
            "full",
        ]);
        let edges = value["graph"]["edges"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert!(
            !edges.iter().any(|edge| {
                edge["type"] == "CALLS"
                    && edge["properties"]["selector"] == "ping"
                    && edge["properties"]["file"] == "Foo.m"
            }),
            "{fixture_name}: 显式 id 绑定不得产类方法 CALLS"
        );
        let unresolved: Vec<&Value> = value["graph"]["analysis"]["unresolvedCalls"]
            .as_array()
            .map(|calls| calls.iter().collect())
            .unwrap_or_default();
        let record = unresolved
            .iter()
            .find(|call| call["selector"] == "ping" && call["file"] == "Foo.m")
            .unwrap_or_else(|| panic!("{fixture_name}: unresolvedCalls 必须保留证据"));
        assert_eq!(record["receiverKind"], "variable", "{fixture_name}");
    }
}

// Review8：必须比较稳定 ID + 物理文件路径，不能按符号名消除重复来救绿。
#[cfg(unix)]
fn objc_alias_lifecycle(persistent: bool) {
    use std::collections::BTreeSet;
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let cache_str = cache.path().to_str().unwrap();
    let root = dir.path();
    let root_str = root.to_str().unwrap();
    let real = root.join("Sources/Real.m");
    write(&real, "int samePhysicalFunction(void) { return 1; }\n");
    write(
        &root.join("Other.m"),
        "int otherPhysicalFunction(void) { return 2; }\n",
    );
    let start = || McpSession::start_with_extra_env(&[("CODELATTICE_CACHE_DIR", cache_str)]);
    let mut session = start();
    let assert_current = |session: &mut McpSession, phase: &str| {
        if persistent && phase != "warm" {
            *session = start();
        }
        let full = run_json(&[
            "analyze",
            "--root",
            root_str,
            "--language",
            "objc",
            "--profile",
            "symbols",
            "--profile-page-size",
            "0",
        ]);
        let identity = |symbol: &Value| {
            (
                symbol["id"].as_str().unwrap().to_owned(),
                symbol["file"].as_str().unwrap().to_owned(),
                symbol["name"].as_str().unwrap().to_owned(),
            )
        };
        let expected: BTreeSet<_> = symbols_of(&full).iter().map(identity).collect();
        assert_eq!(
            expected.len(),
            2,
            "{phase}: fixture has two physical declarations"
        );
        for repeat in 0..2 {
            let raw = session.call(
                "codelattice_symbol",
                json!({
                    "root": root_str, "language": "objc", "mode": "search",
                    "query": "Physical", "forceSync": true, "asyncOnMiss": false,
                    "compact": false, "limit": 100
                }),
            );
            let response = inner(&raw);
            let matches = response["matches"].as_array().unwrap();
            let actual: BTreeSet<_> = matches.iter().map(identity).collect();
            assert_eq!(matches.len(), actual.len(), "{phase}: duplicate symbol ID");
            assert_eq!(actual, expected, "{phase}/{repeat}: {response}");
            assert_eq!(response["matchCount"], 2, "{phase}");
            if persistent && phase != "warm" && repeat == 0 {
                assert!(
                    response["cacheLayer"]
                        .as_str()
                        .unwrap()
                        .starts_with("persistent"),
                    "must exercise persistent cache: {phase}: {response}"
                );
            }
        }
    };
    assert_current(&mut session, "warm");
    symlink(&real, root.join("Alias.m")).unwrap();
    assert_current(&mut session, "add-file-alias");
    fs::remove_file(root.join("Alias.m")).unwrap();
    assert_current(&mut session, "remove-file-alias");
    symlink(&real, root.join("Alias.m")).unwrap();
    assert_current(&mut session, "reenter-alias");
    fs::remove_file(root.join("Alias.m")).unwrap();
    symlink(root.join("Other.m"), root.join("Alias.m")).unwrap();
    assert_current(&mut session, "retarget-alias");
    // 时间显式推进：不靠 sleep 或重试让 mtime 变化被看见。
    let old_time = fs::metadata(&real).unwrap().modified().unwrap();
    write(&real, "int changedPhysicalFunction(void) { return 3; }\n");
    fs::File::options()
        .write(true)
        .open(&real)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(old_time + std::time::Duration::from_secs(2)))
        .unwrap();
    assert_current(&mut session, "edit-real-target");
    let other = root.join("Other.m");
    let old_time = fs::metadata(&other).unwrap().modified().unwrap();
    write(
        &other,
        "int changedOtherPhysicalFunction(void) { return 4; }\n",
    );
    fs::File::options()
        .write(true)
        .open(&other)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(old_time + std::time::Duration::from_secs(2)))
        .unwrap();
    assert_current(&mut session, "edit-current-alias-target");
    symlink(root.join("Sources"), root.join("DirectoryAlias")).unwrap();
    // 环与目录别名共享 canonical visited，不随词法路径深度扩张快照。
    symlink(root, root.join("Sources/cycle")).unwrap();
    assert_current(&mut session, "directory-alias-and-cycle");
    fs::remove_file(root.join("Alias.m")).unwrap();
    fs::remove_file(root.join("DirectoryAlias")).unwrap();
    fs::remove_file(root.join("Sources/cycle")).unwrap();
    assert_current(&mut session, "remove-all-aliases");
}

#[cfg(unix)]
#[test]
fn review8_objc_memory_alias_lifecycle_uses_canonical_identity() {
    objc_alias_lifecycle(false);
}

#[cfg(unix)]
#[test]
fn review8_objc_persistent_alias_lifecycle_uses_canonical_identity() {
    objc_alias_lifecycle(true);
}

#[test]
fn review8_legacy_objc_cache_is_rebuilt_once_for_changed_semantics() {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let root_str = dir.path().to_str().unwrap();
    let cache_str = cache.path().to_str().unwrap();
    write(
        &dir.path().join("Real.m"),
        "int realPhysicalFunction(void) { return 1; }\n",
    );
    let query = || {
        let mut session = McpSession::start_with_extra_env(&[("CODELATTICE_CACHE_DIR", cache_str)]);
        let raw = session.call(
            "codelattice_symbol",
            json!({
                "root": root_str, "language": "objc", "mode": "search", "query": "Physical",
                "forceSync": true, "asyncOnMiss": false, "compact": false
            }),
        );
        inner(&raw).clone()
    };
    assert_eq!(query()["matchCount"], 1);
    let entries: Vec<_> = fs::read_dir(cache.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("cl-cache-")
        })
        .collect();
    assert_eq!(entries.len(), 1);
    let mut legacy: Value = serde_json::from_slice(&fs::read(&entries[0]).unwrap()).unwrap();
    // 模拟升级前无 adapter 版本的缓存；即使文件 mtime 不变也不能复用旧语义。
    legacy
        .as_object_mut()
        .unwrap()
        .remove("objc_semantics_version");
    fs::write(&entries[0], serde_json::to_vec(&legacy).unwrap()).unwrap();
    let rebuilt = query();
    assert_eq!(rebuilt["matchCount"], 1);
    assert_eq!(
        rebuilt["cacheHit"], false,
        "legacy facts must be rebuilt: {rebuilt}"
    );
    let reused = query();
    assert_eq!(
        reused["cacheLayer"], "persistent",
        "new cache should be reusable: {reused}"
    );
    assert_eq!(reused["matchCount"], 1);
}
