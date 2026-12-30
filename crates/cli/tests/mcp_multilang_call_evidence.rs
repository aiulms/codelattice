//! 端到端 MCP `callEvidence.v1` 契约与并行确定性测试（Python / C / C++ / TS / JS / ArkTS / ObjC）。
//! 每个用例按对应 `tree-sitter-*` feature 门控，默认无 feature 构建亦可干净编译。

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

#[allow(dead_code)]
struct McpClient {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

#[allow(dead_code)]
impl McpClient {
    fn new(home: &Path) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_codelattice"))
            .arg("mcp")
            .env("HOME", home)
            .env("CODELATTICE_CACHE_DIR", home.join("cache"))
            .env("CODELATTICE_MCP_DAILY", "1")
            .env_remove("CODELATTICE_MCP_TOOLSET")
            .env_remove("CODELATTICE_CALL_SITE_LIMIT")
            .env_remove("CODELATTICE_CJ_UNBOUND_LIMIT")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn codelattice mcp");
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let mut client = Self {
            child,
            stdin,
            stdout,
        };
        client.rpc(
            "initialize",
            json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": {"name": "multilang-call-evidence-test", "version": "1"}
            }),
        );
        writeln!(
            client.stdin,
            "{}",
            json!({"jsonrpc": "2.0", "method": "notifications/initialized", "params": {}})
        )
        .unwrap();
        client.stdin.flush().unwrap();
        client
    }

    fn rpc(&mut self, method: &str, params: Value) -> Value {
        let msg = json!({"jsonrpc": "2.0", "method": method, "params": params, "id": 1});
        writeln!(self.stdin, "{msg}").unwrap();
        self.stdin.flush().unwrap();
        let mut line = String::new();
        self.stdout.read_line(&mut line).unwrap();
        serde_json::from_str::<Value>(&line).unwrap()["result"].clone()
    }

    fn call(&mut self, tool: &str, args: Value) -> (Value, bool) {
        let resp = self.rpc(
            "tools/call",
            json!({"name": format!("codelattice_{tool}"), "arguments": args}),
        );
        let text = resp["content"][0]["text"]
            .as_str()
            .unwrap_or("")
            .to_string();
        let parsed = serde_json::from_str::<Value>(&text).unwrap_or_else(|_| json!({"raw": text}));
        (parsed, resp["isError"].as_bool().unwrap_or(false))
    }
}

impl Drop for McpClient {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[allow(dead_code)]
fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "codelattice-mcp-ev-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[allow(dead_code)]
fn assert_honest_candidate_evidence(
    root: &Path,
    language: &str,
    target_query: &str,
    expected_caller_substr: &str,
) {
    let home = temp_dir(&format!("home-{language}"));
    let mut client = McpClient::new(&home);

    let (search_res, is_err) = client.call(
        "symbol",
        json!({
            "root": root,
            "language": language,
            "mode": "search",
            "query": target_query,
            "compact": false,
            "pageSize": 20,
        }),
    );
    assert!(!is_err, "{language} search failed: {search_res}");
    let matches = search_res
        .get("result")
        .unwrap_or(&search_res)
        .get("matches")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let target_id = matches
        .iter()
        .find_map(|m| m["id"].as_str())
        .unwrap_or_else(|| panic!("{language}: no match for '{target_query}' in {search_res}"));

    let (impact_res, is_err) = client.call(
        "change_review",
        json!({
            "root": root,
            "language": language,
            "mode": "impact",
            "symbol": target_id,
            "compact": false,
        }),
    );
    assert!(!is_err, "{language} impact failed: {impact_res}");
    let payload = impact_res.get("result").unwrap_or(&impact_res);
    let ev = payload.get("callEvidence").unwrap_or_else(|| {
        panic!("{language}: missing callEvidence in impact response: {impact_res}")
    });
    assert_eq!(ev["schemaVersion"], "callEvidence.v1", "{language}: {ev}");
    assert!(
        ev["pendingCallerSiteCount"].as_u64().unwrap_or(0) >= 1,
        "{language}: expected pendingCallerSiteCount >= 1, got {ev}"
    );
    assert_eq!(ev["reviewRequired"], true, "{language}: {ev}");
    assert_eq!(ev["decisionStatus"], "needs_review", "{language}: {ev}");

    let ev_text = serde_json::to_string(ev).unwrap();
    assert!(
        ev_text.contains(expected_caller_substr),
        "{language}: expected candidate caller '{expected_caller_substr}' in callEvidence: {ev_text}"
    );
    assert!(
        !ev_text.contains("/Users/"),
        "{language}: absolute /Users/ path leaked in callEvidence: {ev_text}"
    );

    let (callers_res, is_err) = client.call(
        "symbol",
        json!({
            "root": root,
            "language": language,
            "mode": "callers",
            "name": target_id,
            "compact": false,
            "pageSize": 10,
        }),
    );
    assert!(!is_err, "{language} callers failed: {callers_res}");
    let callers_text = serde_json::to_string(&callers_res).unwrap();
    assert!(
        callers_text.contains(expected_caller_substr),
        "{language}: expected caller '{expected_caller_substr}' in callers response: {callers_text}"
    );

    let _ = std::fs::remove_dir_all(&home);
}

#[allow(dead_code)]
fn assert_cli_analyze_deterministic(root: &Path, language: &str, strict: bool) {
    let run = || -> Value {
        let mut args = vec![
            "analyze",
            "--root",
            root.to_str().unwrap(),
            "--language",
            language,
        ];
        if strict {
            args.push("--strict");
        }
        let out = Command::new(env!("CARGO_BIN_EXE_codelattice"))
            .args(&args)
            .output()
            .expect("run codelattice analyze");
        assert!(
            out.status.success(),
            "{language} analyze failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).expect("parse analyze JSON")
    };
    let first = run();
    let second = run();
    assert_eq!(
        first["graph"]["nodes"], second["graph"]["nodes"],
        "{language}: graph nodes must be deterministic across parallel runs"
    );
    assert_eq!(
        first["graph"]["edges"], second["graph"]["edges"],
        "{language}: graph edges must be deterministic across parallel runs"
    );
}

#[test]
#[cfg(feature = "tree-sitter-python")]
fn python_mcp_call_evidence_reports_ambiguous_candidate() {
    let dir = temp_dir("py");
    std::fs::write(dir.join("pyproject.toml"), "[project]\nname = \"demo\"\n").unwrap();
    std::fs::write(
        dir.join("app.py"),
        r#"class Alpha:
    def dispatch(self):
        return 1


class Beta:
    def dispatch(self):
        return 2


def caller_py(obj):
    return obj.dispatch()
"#,
    )
    .unwrap();
    assert_honest_candidate_evidence(&dir, "python", "dispatch", "caller_py");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[cfg(feature = "tree-sitter-c")]
fn c_mcp_call_evidence_and_parallel_determinism() {
    let dir = temp_dir("c");
    std::fs::write(dir.join("Makefile"), "all:\n").unwrap();
    std::fs::write(dir.join("a.c"), "int compute(int x) { return x + 1; }\n").unwrap();
    std::fs::write(dir.join("b.c"), "int compute(int x) { return x + 2; }\n").unwrap();
    std::fs::write(
        dir.join("main.c"),
        "int compute(int x);\nint caller_c(int x) { return compute(x); }\n",
    )
    .unwrap();
    assert_honest_candidate_evidence(&dir, "c", "compute", "caller_c");
    assert_cli_analyze_deterministic(&dir, "c", true);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[cfg(feature = "tree-sitter-cpp")]
fn cpp_mcp_call_evidence_and_parallel_determinism() {
    let dir = temp_dir("cpp");
    std::fs::write(dir.join("CMakeLists.txt"), "project(demo)\n").unwrap();
    std::fs::write(
        dir.join("main.cpp"),
        r#"class Alpha {
public:
    void ping() {}
};

class Beta {
public:
    void ping() {}
};

void caller_cpp(int unknown_obj) {
    unknown_obj.ping();
}
"#,
    )
    .unwrap();
    assert_honest_candidate_evidence(&dir, "cpp", "ping", "caller_cpp");
    assert_cli_analyze_deterministic(&dir, "cpp", true);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[cfg(feature = "tree-sitter-typescript")]
fn typescript_mcp_call_evidence_reports_ambiguous_candidate() {
    let dir = temp_dir("ts");
    std::fs::write(dir.join("tsconfig.json"), r#"{"compilerOptions":{}}"#).unwrap();
    std::fs::write(
        dir.join("app.ts"),
        r#"class ServiceA {
  execute(): number {
    return 1;
  }
}

class ServiceB {
  execute(): number {
    return 2;
  }
}

export function caller_ts(svc: any): number {
  return svc.execute();
}
"#,
    )
    .unwrap();
    assert_honest_candidate_evidence(&dir, "typescript", "execute", "caller_ts");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[cfg(feature = "tree-sitter-javascript")]
fn javascript_mcp_call_evidence_reports_ambiguous_candidate() {
    let dir = temp_dir("js");
    std::fs::write(
        dir.join("package.json"),
        r#"{"name":"demo","type":"module"}"#,
    )
    .unwrap();
    std::fs::write(dir.join("a.js"), "export function ping() { return 1; }\n").unwrap();
    std::fs::write(dir.join("b.js"), "export function ping() { return 2; }\n").unwrap();
    std::fs::write(
        dir.join("main.js"),
        "export function caller_js() { return ping(); }\n",
    )
    .unwrap();
    assert_honest_candidate_evidence(&dir, "javascript", "ping", "caller_js");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[cfg(feature = "tree-sitter-arkts")]
fn arkts_mcp_call_evidence_and_parallel_determinism() {
    let dir = temp_dir("arkts");
    std::fs::create_dir_all(dir.join("entry/src/main/ets/pages")).unwrap();
    std::fs::write(dir.join("oh-package.json5"), r#"{"name":"demo"}"#).unwrap();
    std::fs::write(
        dir.join("entry/src/main/ets/pages/One.ets"),
        "export function handleEvent(): void {}\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("entry/src/main/ets/pages/Two.ets"),
        "export function handleEvent(): void {}\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("entry/src/main/ets/pages/Host.ets"),
        r#"@Component
struct Host {
  build() {
    Column() {
      handleEvent()
    }
  }
}
"#,
    )
    .unwrap();
    assert_honest_candidate_evidence(&dir, "arkts", "handleEvent", "Host");
    assert_cli_analyze_deterministic(&dir, "arkts", true);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[cfg(feature = "tree-sitter-objc")]
fn objc_parallel_analyze_is_deterministic() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("fixtures/objc/messages");
    assert!(
        fixture.exists(),
        "expected ObjC fixture directory: {}",
        fixture.display()
    );
    // ObjC CALLS 边已按 (source, target) 聚合去重，启用 --strict 与并行确定性双校验。
    assert_cli_analyze_deterministic(&fixture, "objc", true);
}

#[test]
#[cfg(feature = "tree-sitter-go")]
fn go_mcp_call_evidence_and_parallel_determinism() {
    let dir = temp_dir("go");
    std::fs::create_dir_all(dir.join("a")).unwrap();
    std::fs::create_dir_all(dir.join("b")).unwrap();
    std::fs::write(dir.join("go.mod"), "module example.com/demo\n\ngo 1.22\n").unwrap();
    std::fs::write(dir.join("a/a.go"), "package a\nfunc Ping() {}\n").unwrap();
    std::fs::write(dir.join("b/b.go"), "package b\nfunc Ping() {}\n").unwrap();
    std::fs::write(
        dir.join("main.go"),
        "package main\nfunc caller_go() { Ping() }\n",
    )
    .unwrap();
    assert_honest_candidate_evidence(&dir, "go", "Ping", "caller_go");
    assert_cli_analyze_deterministic(&dir, "go", true);
    let _ = std::fs::remove_dir_all(&dir);
}
