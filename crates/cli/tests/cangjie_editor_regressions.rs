#![cfg(feature = "tree-sitter-cangjie")]

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/cangjie/editor-analysis-regression")
        .canonicalize()
        .unwrap()
}

fn cli_json(format: &str) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_codelattice"))
        .args([
            "analyze",
            "--language",
            "cangjie",
            "--format",
            format,
            "--root",
        ])
        .arg(fixture())
        .env_remove("CANGJIE_HOME")
        .env_remove("CANGJIE_SDK_HOME")
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", output.stderr);
    serde_json::from_slice(&output.stdout).unwrap()
}

struct Mcp {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    id: u64,
}

impl Mcp {
    fn new() -> Self {
        Self::with_cache(None)
    }

    fn with_cache(cache: Option<&std::path::Path>) -> Self {
        Self::with_scopes(cache, "")
    }

    fn with_scopes(cache: Option<&std::path::Path>, scopes: &str) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_codelattice"));
        command.env("CODELATTICE_CJ_CONSUMER_SCOPES", scopes);
        command
            .arg("mcp")
            .env("CODELATTICE_MCP_TOOLSET", "full")
            .env_remove("CANGJIE_HOME")
            .env_remove("CANGJIE_SDK_HOME")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if let Some(cache) = cache {
            command
                .env("CODELATTICE_CACHE", "on")
                .env("CODELATTICE_CACHE_DIR", cache);
        } else {
            command.env("CODELATTICE_CACHE", "off");
        }
        let mut child = command.spawn().unwrap();
        let input = child.stdin.take().unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        let mut client = Self {
            child,
            input,
            output,
            id: 0,
        };
        client.request("initialize", json!({"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"cangjie-regression","version":"1"}}));
        client
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        writeln!(
            self.input,
            "{}",
            json!({"jsonrpc":"2.0","id":self.id,"method":method,"params":params})
        )
        .unwrap();
        self.input.flush().unwrap();
        loop {
            let mut line = String::new();
            assert!(
                self.output.read_line(&mut line).unwrap() > 0,
                "MCP closed stdout"
            );
            let response: Value = serde_json::from_str(&line).unwrap();
            if response["id"].as_u64() == Some(self.id) {
                assert!(response.get("error").is_none(), "{response}");
                return response["result"].clone();
            }
        }
    }

    fn call(&mut self, name: &str, args: Value) -> Value {
        let result = self.request("tools/call", json!({"name":name,"arguments":args}));
        assert_ne!(result["isError"], true, "{result}");
        serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap()
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        // 只清理测试自己启动的子进程，不触碰用户运行的 MCP 实例。
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn cangjie_cli_call_counts_exclude_type_references_in_json_and_bridge() {
    let full = cli_json("json");
    assert_eq!(full["summary"]["callEdgeCount"], 3);
    assert_eq!(full["summary"]["sourceFileCount"], 2);
    let calls: Vec<_> = full["graph"]["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|edge| edge["kind"] == "calls")
        .collect();
    assert_eq!(calls.len(), 3);
    let bridge = cli_json("gitnexus-rc");
    assert_eq!(bridge["stats"]["callEdgeCount"], 3);
    assert_eq!(bridge["edges"]["calls"].as_array().unwrap().len(), 3);
    assert!(!bridge["edges"]["uses"].as_array().unwrap().is_empty());
    for call in bridge["edges"]["calls"].as_array().unwrap() {
        match call["reason"].as_str().unwrap() {
            "cangjie-function-call" => assert_eq!(call["confidence"], 0.8),
            "cangjie-method-call" => assert_eq!(call["confidence"], 0.85),
            other => panic!("unexpected call reason: {other}"),
        }
    }
}

#[test]
fn cangjie_snapshot_does_not_turn_type_uses_into_calls() {
    let snapshot = cli_json("webui-snapshot");
    let edges = snapshot["graph"]["edges"].as_array().unwrap();
    let calls: Vec<_> = edges
        .iter()
        .filter(|edge| edge["kind"] == "calls")
        .collect();
    assert_eq!(calls.len(), 3, "{edges:?}");
    assert!(edges.iter().any(|edge| {
        edge["kind"] != "calls"
            && edge["source"] == "sym:src/main.cj:Function:typed#1"
            && edge["target"] == "sym:src/main.cj:Class:Value"
    }));
}

#[test]
fn cangjie_mcp_direct_calls_are_queryable_without_type_reference_pollution() {
    let mut mcp = Mcp::new();
    let root = fixture();
    let from = mcp.call(
        "codelattice_symbol",
        json!({"root":root,"language":"cangjie","mode":"callees","name":"caller","compact":true}),
    );
    assert_eq!(from["result"]["totalEdges"], 1, "{from}");
    assert!(from["result"]["edges"][0]
        .to_string()
        .contains("Function:target#0"));
    let to = mcp.call(
        "codelattice_symbol",
        json!({"root":root,"language":"cangjie","mode":"callers","name":"target","compact":true}),
    );
    assert_eq!(to["result"]["totalEdges"], 1, "{to}");
    assert!(to["result"]["edges"][0]
        .to_string()
        .contains("Function:caller#0"));
    for name in ["typed", "methodOnly"] {
        let from = mcp.call(
            "codelattice_symbol",
            json!({"root":root,"language":"cangjie","mode":"callees","name":name,"compact":true}),
        );
        let expected = if name == "methodOnly" { 1 } else { 0 };
        assert_eq!(from["result"]["totalEdges"], expected, "{from}");
        if name == "methodOnly" {
            assert!(from["result"]["edges"][0]
                .to_string()
                .contains("Function:Value.method#0"));
        }
    }
}

#[test]
fn cangjie_job_digest_counts_symbols_and_files_without_symbols() {
    let mut mcp = Mcp::new();
    let job = mcp.call(
        "codelattice_project",
        json!({"root":fixture(),"language":"cangjie","mode":"job","compact":true}),
    );
    let job_id = job["jobId"].as_str().expect("job id");
    let deadline = Instant::now() + Duration::from_secs(20);
    let finished = loop {
        let status = mcp.call(
            "codelattice_project",
            json!({"mode":"job_status","jobId":job_id,"compact":true}),
        );
        match status["status"].as_str() {
            Some("succeeded") => break status,
            Some("failed" | "cancelled") => panic!("{status}"),
            _ => assert!(Instant::now() < deadline, "{status}"),
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let summary = &finished["summary"];
    assert_eq!(summary["engineDigest"]["symbolCount"], 8, "{summary}");
    assert_eq!(summary["facadeDigest"]["symbolCount"], 8, "{summary}");
    assert_eq!(summary["engineDigest"]["sourceFileCount"], 2, "{summary}");
    assert_eq!(summary["facadeDigest"]["sourceFileCount"], 2, "{summary}");
    assert_eq!(summary["facadeDigest"]["callEdgeCount"], 3, "{summary}");
    assert_eq!(summary["engineDigest"]["callEdgeCount"], 3, "{summary}");
    assert_eq!(summary["analysisTrace"]["callEdgeCount"], 3, "{summary}");
    assert_eq!(summary["facadeCacheReady"], true, "{summary}");
}

#[test]
fn cangjie_persistent_cache_with_old_edge_semantics_is_rebuilt() {
    verify_rebuild(None);
}

#[test]
fn cangjie_v9_persistent_cache_is_rebuilt_once() {
    verify_rebuild(Some(9));
}

fn verify_rebuild(previous: Option<u32>) {
    let cache = tempfile::tempdir().unwrap();
    let request = json!({"root":fixture(),"language":"cangjie","mode":"callees","name":"caller","compact":true});
    let first = Mcp::with_cache(Some(cache.path())).call("codelattice_symbol", request.clone());
    assert_eq!(first["result"]["totalEdges"], 1, "{first}");
    let (path, mut entry) = std::fs::read_dir(cache.path())
        .unwrap()
        .filter_map(Result::ok)
        .filter_map(|file| {
            let data: Value = serde_json::from_slice(&std::fs::read(file.path()).ok()?).ok()?;
            data.get("analyze_result")
                .map(|_| (file.path(), data.clone()))
        })
        .next()
        .expect("persistent facade entry");
    // 模拟源码完全没变、但旧分析器把调用混在 Uses 中的持久缓存。
    entry
        .as_object_mut()
        .unwrap()
        .remove("cangjie_semantics_version");
    if let Some(version) = previous {
        entry["cangjie_semantics_version"] = json!(version);
    }
    let mut rewritten = 0;
    for edge in entry["analyze_result"]["graph"]["edges"]
        .as_array_mut()
        .unwrap()
    {
        if edge["kind"] == "calls" || edge["type"] == "CALLS" {
            rewritten += 1;
            edge["kind"] = json!("uses");
            edge["type"] = json!("REFERENCES");
        }
    }
    assert_eq!(rewritten, 3, "old-cache simulation must replace real calls");
    // 缓存写入契约要求小头部先出现；Value 的键排序会把 header 挤到大图之后，
    // 那会误测成“损坏缓存被拒绝”，无法证明 adapter 旧语义的失效策略。
    let schema = entry
        .as_object_mut()
        .unwrap()
        .remove("schema_version")
        .unwrap();
    let version = entry.as_object_mut().unwrap().remove("version").unwrap();
    let body = serde_json::to_string(&entry).unwrap();
    let legacy = format!(
        "{{\"schema_version\":{schema},\"version\":{version},{}",
        &body[1..]
    );
    std::fs::write(&path, legacy).unwrap();
    let rebuilt = Mcp::with_cache(Some(cache.path())).call("codelattice_symbol", request.clone());
    assert_eq!(rebuilt["result"]["totalEdges"], 1, "{rebuilt}");
    assert_eq!(rebuilt["result"]["cacheHit"], false, "{rebuilt}");
    let saved: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved["cangjie_semantics_version"], 10);
    let cached = Mcp::with_cache(Some(cache.path())).call("codelattice_symbol", request);
    assert_eq!(cached["result"]["totalEdges"], 1, "{cached}");
    assert_eq!(cached["result"]["cacheHit"], true, "{cached}");
}

#[test]
fn cangjie_cache_tracks_consumer_selection_and_external_content() {
    let temp = tempfile::tempdir().unwrap();
    let cache = temp.path().join("cache");
    let app = temp.path().join("app");
    for (dir, name, deps) in [
        (
            app.clone(),
            "app",
            "[dependencies]\naddon={path=\"../addon\"}\n",
        ),
        (app.join("examples/sample"), "sample", ""),
        (temp.path().join("addon"), "addon", ""),
    ] {
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(
            dir.join("cjpm.toml"),
            format!("[package]\nname=\"{name}\"\nversion=\"1.0.0\"\nsrc-dir=\"src\"\n{deps}"),
        )
        .unwrap();
        std::fs::write(
            dir.join("src/lib.cj"),
            format!("package {name}\npublic func f(): Unit {{}}\n"),
        )
        .unwrap();
    }
    let analyze = |client: &mut Mcp| {
        client.call(
            "codelattice_analyze",
            json!({"root":app,"language":"cangjie","includeGraph":true,"strict":false}),
        )
    };
    let files = |data: &Value| {
        data["graph"]["analysis"]["discoveredFiles"]
            .as_array()
            .unwrap()
            .len()
    };
    assert_eq!(files(&analyze(&mut Mcp::with_cache(Some(&cache)))), 2);
    assert_eq!(
        files(&analyze(&mut Mcp::with_scopes(
            Some(&cache),
            "examples, EXAMPLES "
        ))),
        3
    );
    let mut client = Mcp::with_scopes(Some(&cache), "examples");
    let warm = analyze(&mut client);
    assert_eq!(warm["cacheLayer"], "persistent");
    assert_eq!(files(&warm), 3);
    // 同长度且恢复 mtime 的修改必须使内存和持久图同时失效。
    let path = temp.path().join("addon/src/lib.cj");
    let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
    std::fs::write(&path, "package addon\npublic func g(): Unit {}\n").unwrap();
    std::fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    let updated = analyze(&mut client);
    assert!(updated["graph"]["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .any(|n| n["label"] == "g" && n["properties"]["sourcePath"] == "../addon/src/lib.cj"));
    assert_eq!(files(&analyze(&mut Mcp::with_cache(Some(&cache)))), 2);
}
