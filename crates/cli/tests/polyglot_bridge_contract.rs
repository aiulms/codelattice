//! 跨语言调用桥（Polyglot Bridge）端到端契约测试。
//!
//! 覆盖三族显式静态 ABI 桥接与严格边界：
//! - 仓颉 `foreign func` ↔ C 非 `static` 定义 / C++ `extern "C"` / ObjC 非 `static` 定义
//!   （排除 `static` 内部函数、头文件声明与非 `extern "C"` C++ 符号；多定义进 `ambiguous`）
//! - Go CGO `import "C"` + `C.<fn>()` ↔ C 定义（排除 CGO 内置函数与无 `import "C"` 文件）
//! - ArkTS / TypeScript ↔ C++ NAPI（`DECLARE_NAPI_FUNCTION` / `nm_modname` 模块导入调用、
//!   `.d.ts` `declare function`；排除无模块匹配的泛型短词）
//! - MCP `codelattice_cross_project_impact` 挂载 `polyglotBridgeHints`
//! - 全程零悬空边 + `relationKey` 合法性

#![cfg(all(
    feature = "tree-sitter-cangjie",
    feature = "tree-sitter-arkts",
    feature = "tree-sitter-typescript",
    feature = "tree-sitter-javascript",
    feature = "tree-sitter-c",
    feature = "tree-sitter-cpp",
    feature = "tree-sitter-python",
    feature = "tree-sitter-go",
    feature = "tree-sitter-objc"
))]

use assert_cmd::Command;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command as ProcessCommand, Stdio};

fn write(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn run_analyze_workspace(root: &Path) -> Value {
    let output = Command::cargo_bin("codelattice")
        .unwrap()
        .args([
            "analyze-workspace",
            "--root",
            &root.to_string_lossy(),
            "--format",
            "webui-snapshot",
        ])
        .output()
        .expect("run codelattice analyze-workspace");
    assert!(
        output.status.success(),
        "analyze-workspace failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("valid webui-snapshot JSON")
}

fn assert_zero_dangling_and_keys(snap: &Value) {
    let ids: HashSet<&str> = snap["graph"]["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["id"].as_str().unwrap())
        .collect();
    for e in snap["graph"]["edges"].as_array().unwrap() {
        let src = e["source"].as_str().unwrap();
        let tgt = e["target"].as_str().unwrap();
        assert!(ids.contains(src), "dangling source: {src} in {e}");
        assert!(ids.contains(tgt), "dangling target: {tgt} in {e}");
        assert!(
            e["relationKey"]
                .as_str()
                .unwrap_or("")
                .starts_with("rel:sha256:"),
            "invalid relationKey in {e}"
        );
    }
}

#[test]
fn cangjie_ffi_bridges_c_cpp_extern_c_and_objc_with_strict_guards() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();

    // 仓颉侧：声明 5 个 foreign（合法 C、static C、header-only、C++ extern "C"、非 extern "C" C++、ObjC、歧义 C）
    write(
        &root.join("cj-app/cjpm.toml"),
        "[package]\nname = \"cjapp\"\nversion = \"0.1.0\"\ncjc-version = \"1.0.0\"\noutput-type = \"executable\"\n",
    );
    write(
        &root.join("cj-app/src/main.cj"),
        r#"package cjapp

foreign func native_compute(x: Int32): Int32
foreign func hidden_static_fn(x: Int32): Int32
foreign func header_decl_only(x: Int32): Int32
foreign func cpp_c_api(x: Int32): Int32
foreign func cpp_mangled_api(x: Int32): Int32
foreign func objc_native_fn(): Int32
foreign func dup_native_fn(x: Int32): Int32

main() {}
"#,
    );

    // C 侧
    write(&root.join("c-lib/api.h"), "int header_decl_only(int x);\n");
    write(
        &root.join("c-lib/lib1.c"),
        "int native_compute(int x) { return x + 1; }\nstatic int hidden_static_fn(int x) { return x; }\nint dup_native_fn(int x) { return x; }\n",
    );
    write(
        &root.join("c-lib/lib2.c"),
        "int dup_native_fn(int x) { return x + 2; }\n",
    );

    // C++ 侧
    write(
        &root.join("cpp-lib/CMakeLists.txt"),
        "cmake_minimum_required(VERSION 3.16)\nproject(cpplib)\n",
    );
    write(
        &root.join("cpp-lib/bridge.cpp"),
        r#"extern "C" {
int cpp_c_api(int x) { return x * 2; }
}
int cpp_mangled_api(int x) { return x * 3; }
"#,
    );

    // ObjC 侧（≥2 个 .m 文件满足 sourceOnlyAreas 发现阈值）
    write(
        &root.join("objc-lib/helper.h"),
        "int objc_native_fn(void);\n",
    );
    write(
        &root.join("objc-lib/helper.m"),
        "#import \"helper.h\"\nint objc_native_fn(void) { return 7; }\n",
    );
    write(
        &root.join("objc-lib/extra.m"),
        "int objc_unused_helper(void) { return 0; }\n",
    );

    let snap = run_analyze_workspace(root);
    assert_zero_dangling_and_keys(&snap);

    let bridges = &snap["polyglotBridges"];
    let edges = bridges["edges"].as_array().unwrap();
    let names: HashSet<&str> = edges
        .iter()
        .filter(|e| e["bridgeKind"] == "cangjie-ffi")
        .map(|e| e["externalName"].as_str().unwrap())
        .collect();

    assert!(names.contains("native_compute"), "missing C FFI: {bridges}");
    assert!(
        names.contains("cpp_c_api"),
        "missing C++ extern C FFI: {bridges}"
    );
    assert!(
        names.contains("objc_native_fn"),
        "missing ObjC FFI: {bridges}"
    );
    assert!(
        !names.contains("hidden_static_fn"),
        "static C function must NOT bridge: {bridges}"
    );
    assert!(
        !names.contains("header_decl_only"),
        "header declaration must NOT bridge: {bridges}"
    );
    assert!(
        !names.contains("cpp_mangled_api"),
        "non-extern-C C++ function must NOT bridge: {bridges}"
    );
    assert!(
        !names.contains("dup_native_fn"),
        "ambiguous C function must NOT emit hard edge: {bridges}"
    );

    let amb = bridges["ambiguous"].as_array().unwrap();
    assert!(
        amb.iter().any(|a| a["externalName"] == "dup_native_fn"),
        "ambiguous duplicate definition must be recorded: {bridges}"
    );

    // limitations 保留兼容子串且诚实反映已解析桥接
    let notes = snap["limitations"]["notes"].as_array().unwrap();
    assert!(
        notes.iter().any(|n| n
            .as_str()
            .unwrap()
            .contains("Cross-language calls are NOT resolved")),
        "must preserve compatibility phrase in limitations: {notes:?}"
    );
    assert!(
        snap["graph"]["summary"]["bridgeEdgeCount"]
            .as_u64()
            .unwrap_or(0)
            >= 3,
        "graph.summary.bridgeEdgeCount must include bridges: {}",
        snap["graph"]["summary"]
    );
    assert!(
        snap["graph"]["edges"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "bridges" && e["bridgeKind"] == "cangjie-ffi"),
        "snapshot graph.edges must carry normalized kind=bridges"
    );
}

#[test]
fn go_cgo_bridges_c_and_ignores_builtins_and_non_cgo_files() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();

    write(
        &root.join("go-svc/go.mod"),
        "module example.com/gosvc\n\ngo 1.22\n",
    );
    write(
        &root.join("go-svc/with_cgo.go"),
        r#"package gosvc

/*
#include "hash.h"
*/
import "C"

func RunHash(x C.int) int {
	s := C.CString("ok")
	C.free(s)
	return int(C.cgo_hash(x))
}
"#,
    );
    write(
        &root.join("go-svc/without_cgo.go"),
        r#"package gosvc

type fakeC struct{}

func (fakeC) cgo_hash(x int) int { return x }

func NoCgo() int {
	var C fakeC
	return C.cgo_hash(1)
}
"#,
    );
    write(&root.join("c-hash/hash.h"), "int cgo_hash(int x);\n");
    write(
        &root.join("c-hash/hash.c"),
        "int cgo_hash(int x) { return x * 31; }\n",
    );

    let snap = run_analyze_workspace(root);
    assert_zero_dangling_and_keys(&snap);

    let go_edges: Vec<&Value> = snap["polyglotBridges"]["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["bridgeKind"] == "go-cgo")
        .collect();
    assert_eq!(
        go_edges.len(),
        1,
        "expected exactly 1 go-cgo bridge: {snap}"
    );
    assert_eq!(go_edges[0]["externalName"], "cgo_hash");
    assert_eq!(go_edges[0]["confidence"], 0.9);
    assert!(
        go_edges[0]["source"].as_str().unwrap().contains("RunHash"),
        "bridge source must be enclosing RunHash fn: {}",
        go_edges[0]
    );
    assert!(
        !go_edges[0]["source"].as_str().unwrap().contains("NoCgo"),
        "non-CGO file must NOT bridge"
    );
}

#[test]
fn arkts_and_typescript_napi_bridge_static_cpp_handlers() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();

    write(
        &root.join("native-mod/CMakeLists.txt"),
        "cmake_minimum_required(VERSION 3.16)\nproject(nativemod)\n",
    );
    write(
        &root.join("native-mod/js_router.cpp"),
        r#"static void* JSRouterPush(void* env, void* info) {
    return 0;
}
static void* JSComputeNativeMetric(void* env, void* info) {
    return 0;
}
static void* JSPushGeneric(void* env, void* info) {
    return 0;
}
static void Init() {
    const int desc[] = {
        DECLARE_NAPI_FUNCTION("pushRoute", JSRouterPush),
        DECLARE_NAPI_FUNCTION("computeNativeMetric", JSComputeNativeMetric),
        DECLARE_NAPI_FUNCTION("push", JSPushGeneric),
    };
    napi_define_properties(0, 0, 3, desc);
}
static int routerModule = {
    .nm_modname = "router",
};
void Reg() { napi_module_register(&routerModule); }
"#,
    );

    // ArkTS 侧：显式 import router 并调用 pushRoute
    write(
        &root.join("ohos-app/oh-package.json5"),
        "{\"name\":\"ohos-app\",\"version\":\"1.0.0\"}\n",
    );
    write(
        &root.join("ohos-app/entry/src/main/ets/pages/Index.ets"),
        r#"import router from '@ohos.router';

export function goHome(): void {
  router.pushRoute('/home');
}

export function touchArray(): void {
  const arr = [1, 2];
  arr.push(3);
}
"#,
    );

    // TS 侧：declare function 显式声明非通用名 computeNativeMetric
    write(
        &root.join("ts-sdk/package.json"),
        "{\"name\":\"ts-sdk\",\"version\":\"1.0.0\"}\n",
    );
    write(
        &root.join("ts-sdk/src/native.d.ts"),
        "export declare function computeNativeMetric(): number;\n",
    );

    let snap = run_analyze_workspace(root);
    assert_zero_dangling_and_keys(&snap);

    let napi_edges: Vec<&Value> = snap["polyglotBridges"]["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["bridgeKind"] == "napi")
        .collect();
    let names: HashSet<&str> = napi_edges
        .iter()
        .map(|e| e["externalName"].as_str().unwrap())
        .collect();
    assert!(
        names.contains("pushRoute"),
        "ArkTS router.pushRoute must link to static JSRouterPush: {}",
        snap["polyglotBridges"]
    );
    assert!(
        names.contains("computeNativeMetric"),
        "TS declare function must link to JSComputeNativeMetric: {}",
        snap["polyglotBridges"]
    );
    assert!(
        !names.contains("push"),
        "generic unimported arr.push must NOT falsely link to NAPI handler: {}",
        snap["polyglotBridges"]
    );
}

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
        let bin = std::env::current_exe()
            .unwrap()
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("codelattice");
        let mut child = ProcessCommand::new(bin)
            .arg("mcp")
            .env("CODELATTICE_MCP_TOOLSET", "full")
            .env("CODELATTICE_CACHE_DIR", cache_dir.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let reader = BufReader::new(child.stdout.take().unwrap());
        let mut s = Self {
            child,
            stdin,
            reader,
            next_id: 1,
            _cache_dir: cache_dir,
        };
        let _ = s.request(
            "initialize",
            json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": {"name": "polyglot-test", "version": "1.0"}
            }),
        );
        writeln!(
            s.stdin,
            "{{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}}"
        )
        .unwrap();
        s.stdin.flush().unwrap();
        s
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let line = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        writeln!(self.stdin, "{line}").unwrap();
        self.stdin.flush().unwrap();
        let mut buf = String::new();
        self.reader.read_line(&mut buf).unwrap();
        serde_json::from_str(buf.trim()).unwrap()
    }

    fn call(&mut self, tool: &str, arguments: Value) -> Value {
        let resp = self.request("tools/call", json!({"name": tool, "arguments": arguments}));
        let text = resp["result"]["content"][0]["text"].as_str().unwrap();
        serde_json::from_str(text).unwrap()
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

#[test]
fn mcp_cross_project_impact_surfaces_polyglot_bridge_hints() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();

    write(
        &root.join("go-client/go.mod"),
        "module example.com/goclient\n\ngo 1.22\n",
    );
    write(
        &root.join("go-client/main.go"),
        "package main\n\nimport \"C\"\n\nfunc main() { C.fast_crc32(1) }\n",
    );
    write(&root.join("c-core/crc.h"), "int fast_crc32(int v);\n");
    write(
        &root.join("c-core/crc.c"),
        "int fast_crc32(int v) { return v ^ 42; }\n",
    );

    let mut session = McpSession::start();
    let resp = session.call(
        "codelattice_cross_project_impact",
        json!({
            "root": root.to_string_lossy(),
            "target": {"query": "fast_crc32"},
            "direction": "both"
        }),
    );
    let hints = &resp["polyglotBridgeHints"];
    assert_eq!(
        hints["schemaVersion"], "codelattice.polyglotBridgeHints.v1",
        "expected polyglotBridgeHints on cross_project_impact: {resp}"
    );
    assert!(
        hints["matchedCount"].as_u64().unwrap_or(0) >= 1,
        "expected at least 1 matched bridge hint: {resp}"
    );
    assert_eq!(hints["hints"][0]["bridgeKind"], "go-cgo");
}
