//! 端到端 MCP 契约：统一调用证据、一页报告、FFI/生成代码、分页 cursor 与预算诊断。
#![cfg(feature = "tree-sitter-cangjie")]

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

struct Client {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl Client {
    fn new(home: &Path, extra_env: &[(&str, &str)]) -> Self {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_codelattice"));
        cmd.arg("mcp")
            .env("HOME", home)
            .env("CODELATTICE_CACHE_DIR", home.join("cache"))
            .env("CODELATTICE_MCP_DAILY", "1")
            .env_remove("CODELATTICE_MCP_TOOLSET")
            // 默认上限测试必须 hermetic：先移除调用方环境变量，再由 extra_env 显式覆盖。
            .env_remove("CODELATTICE_CALL_SITE_LIMIT")
            .env_remove("CODELATTICE_CJ_UNBOUND_LIMIT")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().expect("spawn codelattice mcp");
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let mut client = Self {
            child,
            stdin,
            stdout,
        };
        client.rpc(
            "initialize",
            json!({"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"call-evidence-test","version":"1"}}),
        );
        writeln!(
            client.stdin,
            "{}",
            json!({"jsonrpc":"2.0","method":"notifications/initialized","params":{}})
        )
        .unwrap();
        client.stdin.flush().unwrap();
        client
    }

    fn rpc(&mut self, method: &str, params: Value) -> Value {
        let msg = json!({"jsonrpc":"2.0","method":method,"params":params,"id":1});
        writeln!(self.stdin, "{msg}").unwrap();
        self.stdin.flush().unwrap();
        let mut line = String::new();
        self.stdout.read_line(&mut line).unwrap();
        serde_json::from_str::<Value>(&line).unwrap()["result"].clone()
    }

    fn call(&mut self, tool: &str, args: Value) -> (Value, usize, bool) {
        let resp = self.rpc(
            "tools/call",
            json!({"name": format!("codelattice_{tool}"), "arguments": args}),
        );
        let text = resp["content"][0]["text"]
            .as_str()
            .unwrap_or("")
            .to_string();
        let bytes = text.len();
        let parsed = serde_json::from_str::<Value>(&text).unwrap_or_else(|_| json!({"raw": text}));
        (parsed, bytes, resp["isError"].as_bool().unwrap_or(false))
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn oracle_root() -> PathBuf {
    workspace_root().join("fixtures/cangjie/call-evidence-oracle")
}

fn gui_root() -> PathBuf {
    workspace_root().join("fixtures/dev-queries/gui")
}

fn find_symbol(client: &mut Client, root: &Path, query: &str) -> Vec<Value> {
    let (res, _, err) = client.call(
        "symbol",
        json!({"root": root, "language":"cangjie", "mode":"search", "query": query, "compact": false, "pageSize": 20}),
    );
    assert!(!err, "search failed: {res}");
    res.get("result").unwrap_or(&res)["matches"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

fn impact_call(client: &mut Client, root: &Path, id: &str, compact: bool) -> (Value, usize) {
    let (res, bytes, err) = client.call(
        "change_review",
        json!({
            "root": root, "language": "cangjie", "mode": "impact",
            "symbol": id, "compact": compact
        }),
    );
    assert!(!err, "impact failed: {res}");
    let inner = res.get("result").cloned().unwrap_or(res);
    (inner, bytes)
}

#[test]
fn impact_report_exposes_evidence_platform_and_no_false_low() {
    let home = tempfile::tempdir().unwrap();
    let mut client = Client::new(home.path(), &[]);
    let root = oracle_root();

    let matches = find_symbol(&mut client, &root, "Sender.push");
    let target = matches
        .iter()
        .find(|m| m["line"] == 4)
        .expect("Sender.push(v) declaration");
    let id = target["id"].as_str().unwrap();

    let (impact, _) = impact_call(&mut client, &root, id, true);
    let report = &impact["impactReport"];
    assert_eq!(report["schemaVersion"], "callEvidence.v1");
    assert_eq!(report["target"]["id"], id);
    assert_eq!(report["contract"]["public"], true);
    assert_eq!(report["contract"]["foreign"], false);
    assert_eq!(report["snapshot"]["language"], "cangjie");
    assert_eq!(report["snapshot"]["complete"], true);
    assert!(report["snapshot"]["sourceFingerprint"].is_string());
    assert!(matches!(
        report["change"]["kind"].as_str(),
        Some("body" | "signature" | "visibility" | "condition" | "abi" | "delete" | "unknown")
    ));
    assert_eq!(report["impact"]["confirmed"]["total"], 5);
    assert_eq!(report["impact"]["candidate"]["total"], 1);
    assert_eq!(report["impact"]["unattributed"]["total"], 0);
    assert_eq!(report["impact"]["excluded"]["total"], 0);
    assert_eq!(report["impact"]["groups"]["production"], 6);
    assert_eq!(report["impact"]["byPlatform"]["confirmed"]["*"], 4);
    assert_eq!(report["impact"]["byPlatform"]["confirmed"]["Linux"], 1);
    assert_eq!(report["impact"]["byPlatform"]["candidate"]["unknown"], 1);
    assert_eq!(impact["fanInBasis"], "confirmed_edges_only");
    assert_eq!(impact["confirmedCallerCount"], 5);
    assert_eq!(impact["pendingCallerSiteCount"], 1);
    assert_eq!(report["reviewRequired"], true);
    assert_eq!(report["decisionStatus"], "needs_review");
    assert_eq!(report["tests"]["commands"].as_array().unwrap().len(), 0);
    assert_eq!(
        report["tests"]["commandBasis"],
        "no_explicit_test_configuration"
    );
    assert!(report["gaps"]
        .as_array()
        .unwrap()
        .iter()
        .any(|g| g["kind"] == "externalConsumers"));
    assert_eq!(report["reportBudget"]["tokenizer"], "not-measured");
    let limit = report["reportBudget"]["limitBytes"].as_u64().unwrap() as usize;
    let budget_bytes = report["reportBudget"]["utf8Bytes"].as_u64().unwrap() as usize;
    assert!(
        budget_bytes <= limit,
        "report bytes {budget_bytes} > {limit}"
    );
    // nextCall / truncated / staleCursor continuation state present
    assert!(report.get("truncated").is_some());
    assert!(report.get("staleCursor").is_some());
    assert!(impact["nextCall"].is_object());

    // 平台拆分：同一调用点 Linux confirmed + <other> candidate，gap 明确。
    let go_matches = find_symbol(&mut client, &root, "PlatformBox.go");
    let linux_go = go_matches
        .iter()
        .find(|m| m["line"] == 37)
        .expect("Linux PlatformBox.go");
    let (platform, _) = impact_call(&mut client, &root, linux_go["id"].as_str().unwrap(), true);
    let prep = &platform["impactReport"];
    assert_eq!(prep["impact"]["confirmed"]["total"], 1);
    assert_eq!(prep["impact"]["candidate"]["total"], 1);
    assert_eq!(prep["impact"]["byPlatform"]["confirmed"]["Linux"], 1);
    assert_eq!(prep["impact"]["byPlatform"]["candidate"]["<other>"], 1);
    assert_eq!(prep["reviewRequired"], true);
    assert!(prep["gaps"]
        .as_array()
        .unwrap()
        .iter()
        .any(|g| g["kind"] == "platformPartitionResidual" && g["blocking"] == true));

    // excluded 必须带 receiver/owner/visibility 证据。
    let secret_matches = find_symbol(&mut client, &root, "Sender.secret");
    let secret = secret_matches.first().unwrap();
    let (secret_impact, _) = impact_call(&mut client, &root, secret["id"].as_str().unwrap(), true);
    let srep = &secret_impact["impactReport"];
    assert_eq!(srep["impact"]["excluded"]["total"], 1);
    let excluded = &srep["impact"]["excluded"]["representatives"][0];
    assert_eq!(excluded["basis"], "visibility_private_mismatch");
    assert_eq!(excluded["evidence"]["targetVisibility"], "private");
    assert_eq!(excluded["evidence"]["targetOwner"], "Sender");
}

#[cfg(all(
    feature = "tree-sitter-c",
    feature = "tree-sitter-cpp",
    feature = "tree-sitter-objc",
    feature = "tree-sitter-arkts"
))]
#[test]
fn ffi_bidirectional_and_generated_provenance_in_reports() {
    let home = tempfile::tempdir().unwrap();
    let mut client = Client::new(home.path(), &[]);
    let gui = gui_root();

    let measure = find_symbol(&mut client, &gui, "measure")
        .into_iter()
        .next()
        .expect("measure foreign declaration");
    let (m_impact, _) = impact_call(&mut client, &gui, measure["id"].as_str().unwrap(), true);
    let report = &m_impact["impactReport"];
    assert_eq!(report["ffi"]["status"], "confirmed");
    assert_eq!(report["ffi"]["runtimeVerified"], false);
    assert_eq!(report["ffi"]["macroExpansion"], false);
    assert_eq!(report["ffi"]["bindings"][0]["externalName"], "gui_width");
    assert_eq!(
        report["ffi"]["bindings"][0]["definition"]["file"],
        "native/display.c"
    );
    assert_eq!(report["ffi"]["directionCounts"]["cjToNative"], 1);

    let render = find_symbol(&mut client, &gui, "render")
        .into_iter()
        .next()
        .expect("render caller");
    let (r_impact, _) = impact_call(&mut client, &gui, render["id"].as_str().unwrap(), true);
    let rrep = &r_impact["impactReport"];
    assert_eq!(rrep["ffi"]["status"], "dependency_confirmed");
    assert_eq!(rrep["ffi"]["dependencies"][0]["externalName"], "gui_width");
    assert_eq!(
        rrep["ffi"]["dependencies"][0]["direction"],
        "cj_to_native_dependency"
    );

    // generated manifest/header project
    let gen = home.path().join("genproj");
    std::fs::create_dir_all(gen.join("src")).unwrap();
    std::fs::write(
        gen.join("cjpm.toml"),
        "[package]\nname='genproj'\nversion='0.1.0'\nsrc-dir='src'\n",
    )
    .unwrap();
    std::fs::write(
        gen.join("src/gen.cj"),
        "// codelattice:generated v1 spec=spec/ui.yaml generator=cjgui-gen@1\npackage genproj\npublic func generatedApi(): Unit {}\n",
    )
    .unwrap();
    std::fs::write(
        gen.join("src/foo_generated.cj"),
        "package genproj\npublic func untraceableApi(): Unit {}\n",
    )
    .unwrap();
    let gen_matches = find_symbol(&mut client, &gen, "generatedApi");
    let generated = gen_matches
        .iter()
        .find(|m| m["name"] == "generatedApi")
        .expect("exact generatedApi symbol");
    let gen_id = generated["id"].as_str().unwrap();
    let (g_impact, _) = impact_call(&mut client, &gen, gen_id, true);
    let grep = &g_impact["impactReport"];
    assert_eq!(grep["generated"]["status"], "proven");
    assert_eq!(grep["generated"]["provenance"][0]["basis"], "file-header");
    assert_eq!(grep["generated"]["generatorExecuted"], false);
    assert_eq!(grep["generated"]["fileLevelOnly"], true);
    assert!(grep["gaps"]
        .as_array()
        .unwrap()
        .iter()
        .any(|g| g["kind"] == "generatedFileNoSymbolMapping" && g["blocking"] == true));
    assert_eq!(grep["reviewRequired"], true);

    let untraceable = find_symbol(&mut client, &gen, "untraceableApi");
    let untraceable = untraceable
        .iter()
        .find(|m| m["name"] == "untraceableApi")
        .expect("exact untraceableApi symbol");
    let (u_impact, _) = impact_call(&mut client, &gen, untraceable["id"].as_str().unwrap(), true);
    let urep = &u_impact["impactReport"];
    assert_eq!(urep["generated"]["status"], "not_configured");
    assert!(urep["generated"]["provenance"]
        .as_array()
        .unwrap()
        .is_empty());
}

#[test]
fn changed_symbols_report_pagination_change_kind_and_stale_cursor() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("proj");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("cjpm.toml"),
        "[package]\nname='demo'\nversion='0.1.0'\nsrc-dir='src'\n",
    )
    .unwrap();
    let file = root.join("src/main.cj");
    std::fs::write(
        &file,
        "package demo\npublic func a(): Unit {}\npublic func b(): Unit {}\npublic func c(): Unit {}\n",
    )
    .unwrap();
    let git = |args: &[&str]| {
        let status = Command::new("git")
            .args(args)
            .current_dir(&root)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?} failed");
    };
    git(&["init", "-q"]);
    git(&["add", "."]);
    git(&[
        "-c",
        "user.email=x@y",
        "-c",
        "user.name=x",
        "commit",
        "-qm",
        "init",
    ]);
    std::fs::write(
        &file,
        "package demo\npublic func a(): Unit { print(1) }\npublic func b(): Unit { print(2) }\npublic func c(): Unit {}\n",
    )
    .unwrap();
    git(&["add", "."]);

    let canonical = root.canonicalize().unwrap();
    let mut client = Client::new(home.path(), &[]);
    let (page1, size1, err1) = client.call(
        "change_review",
        json!({
            "root": root, "language": "cangjie", "mode": "changed_symbols",
            "diffMode": "staged", "compact": true, "pageSize": 1
        }),
    );
    assert!(!err1, "page1 failed: {page1}");
    assert!(size1 < 6500, "page1 too large: {size1}");
    assert_eq!(page1["total"], 2);
    assert_eq!(page1["changedSymbols"].as_array().unwrap().len(), 1);
    assert_eq!(page1["changedSymbols"][0]["change"]["kind"], "body");
    assert!(page1["impactReport"].is_object());
    let next = page1["nextCall"].clone();
    assert!(next["cursor"].as_str().unwrap().starts_with("v1:"));

    let (page2, size2, err2) = client.call("change_review", next.clone());
    assert!(!err2, "page2 failed: {page2}");
    assert!(size2 < 6500);
    assert_eq!(page2["changedSymbols"].as_array().unwrap().len(), 1);
    let (id1, id2) = (
        page1["changedSymbols"][0]["id"].clone(),
        page2["changedSymbols"][0]["id"].clone(),
    );
    assert_ne!(id1, id2, "pages must not repeat entries");

    // 修改暂存视图后旧 cursor 必须拒绝混用，并给出 restartCall。
    std::fs::write(
        &file,
        "package demo\npublic func a(): Unit { print(3) }\npublic func b(): Unit { print(4) }\npublic func c(): Unit {}\n",
    )
    .unwrap();
    git(&["add", "."]);
    let (stale, _, is_err) = client.call("change_review", next);
    assert!(is_err, "stale cursor must be rejected: {stale}");
    assert_eq!(stale["error"], "stale_cursor");
    assert_eq!(stale["staleCursor"], true);
    assert_eq!(stale["restartCall"]["page"], 0);
    assert_eq!(
        Path::new(stale["restartCall"]["root"].as_str().unwrap())
            .canonicalize()
            .unwrap(),
        canonical
    );
}

#[test]
fn configured_budgets_surface_truncation_and_partial_coverage() {
    // candidate scan budget
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("budget");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("cjpm.toml"),
        "[package]\nname='budget'\nversion='0.1.0'\nsrc-dir='src'\n",
    )
    .unwrap();
    let mut src = String::from("package budget\npublic class Layer {\n");
    for i in 0..20 {
        src.push_str(&format!(" public func draw(x: Int{i}): Unit {{}}\n"));
    }
    src.push_str(" public func trigger(): Unit {\n");
    for _ in 0..10 {
        src.push_str("  this.draw(1)\n");
    }
    src.push_str(" }\n}\npublic func isolated(): Unit {}\n");
    std::fs::write(root.join("src/main.cj"), src).unwrap();
    let mut client = Client::new(
        home.path(),
        &[("CODELATTICE_CJ_CANDIDATE_SCAN_BUDGET", "10")],
    );
    let matches = find_symbol(&mut client, &root, "isolated");
    let id = matches[0]["id"].as_str().unwrap();
    let (impact, _) = impact_call(&mut client, &root, id, true);
    let report = &impact["impactReport"];
    assert_eq!(report["coverageStatus"], "partial");
    assert_eq!(report["reviewRequired"], true);
    assert_eq!(report["decisionStatus"], "needs_review");
    assert!(report["gaps"]
        .as_array()
        .unwrap()
        .iter()
        .any(|g| g["kind"] == "candidateIndexIncomplete" && g["blocking"] == true));

    // oversized file admission budget via env
    let home2 = tempfile::tempdir().unwrap();
    let root2 = home2.path().join("oversize");
    std::fs::create_dir_all(root2.join("src")).unwrap();
    std::fs::write(
        root2.join("cjpm.toml"),
        "[package]\nname='oversize'\nversion='0.1.0'\nsrc-dir='src'\n",
    )
    .unwrap();
    std::fs::write(
        root2.join("src/main.cj"),
        "package oversize\npublic func keep(): Unit {}\n",
    )
    .unwrap();
    let huge = format!(
        "package oversize\npublic func huge(): Unit {{}}\n// SECRET_MARKER {}\n",
        "z".repeat(2048)
    );
    std::fs::write(root2.join("src/huge.cj"), huge).unwrap();
    let mut client2 = Client::new(home2.path(), &[("CODELATTICE_CJ_MAX_FILE_BYTES", "128")]);
    let matches2 = find_symbol(&mut client2, &root2, "keep");
    let id2 = matches2[0]["id"].as_str().unwrap();
    let (impact2, _) = impact_call(&mut client2, &root2, id2, true);
    let report2 = &impact2["impactReport"];
    assert_eq!(report2["coverageStatus"], "partial");
    assert_eq!(report2["reviewRequired"], true);
    assert!(impact2["risk"].as_str() != Some("LOW"));
    assert!(report2["gaps"]
        .as_array()
        .unwrap()
        .iter()
        .any(|g| g["kind"] == "failedFiles" && g["blocking"] == true));
    assert!(!report2.to_string().contains("SECRET_MARKER"));

    // traversal budget
    let home3 = tempfile::tempdir().unwrap();
    let root3 = home3.path().join("traverse");
    std::fs::create_dir_all(root3.join("src")).unwrap();
    std::fs::write(
        root3.join("cjpm.toml"),
        "[package]\nname='traverse'\nversion='0.1.0'\nsrc-dir='src'\n",
    )
    .unwrap();
    std::fs::write(
        root3.join("src/main.cj"),
        "package traverse\npublic func lonely(): Unit {}\n",
    )
    .unwrap();
    let mut client3 = Client::new(home3.path(), &[("CODELATTICE_GRAPH_MAX_VISITED", "1")]);
    let matches3 = find_symbol(&mut client3, &root3, "lonely");
    let id3 = matches3[0]["id"].as_str().unwrap();
    let (impact3, _) = impact_call(&mut client3, &root3, id3, true);
    let report3 = &impact3["impactReport"];
    assert_eq!(impact3["traversalTruncated"], true);
    assert_eq!(impact3["risk"], "UNKNOWN");
    assert_eq!(report3["reviewRequired"], true);
    assert_eq!(report3["coverageStatus"], "partial");
    assert!(report3["gaps"]
        .as_array()
        .unwrap()
        .iter()
        .any(|g| g["kind"] == "traversalTruncated" && g["blocking"] == true));
}

#[test]
fn cache_restart_reuses_snapshot_and_source_change_refreshes_evidence() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("proj");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("cjpm.toml"),
        "[package]\nname='restart'\nversion='0.1.0'\nsrc-dir='src'\n",
    )
    .unwrap();
    let file = root.join("src/main.cj");
    std::fs::write(
        &file,
        "package restart\npublic func target(): Unit {}\npublic func caller(): Unit { target() }\n",
    )
    .unwrap();
    let target_id;
    {
        let mut client = Client::new(home.path(), &[]);
        let matches = find_symbol(&mut client, &root, "target");
        let target = matches
            .iter()
            .find(|m| m["name"] == "target")
            .expect("exact target symbol");
        target_id = target["id"].as_str().unwrap().to_string();
        let (impact, _) = impact_call(&mut client, &root, &target_id, false);
        assert_eq!(impact["impactReport"]["impact"]["confirmed"]["total"], 1);
        assert_eq!(impact["impactReport"]["coverageStatus"], "complete");
    }
    // 新进程复用持久缓存（不重新分析也能得到相同证据），并能在改源后刷新。
    let mut client = Client::new(home.path(), &[]);
    let (impact2, _) = impact_call(&mut client, &root, &target_id, false);
    assert_eq!(impact2["impactReport"]["impact"]["confirmed"]["total"], 1);
    assert_eq!(impact2["impactReport"]["snapshot"]["complete"], true);
    assert_eq!(
        impact2["cacheHit"], true,
        "second process should hit cache: {impact2}"
    );
    std::fs::write(
        &file,
        "package restart\npublic func target(): Unit {}\npublic func caller(): Unit { target() }\npublic func caller2(): Unit { target() }\n",
    )
    .unwrap();
    let (impact3, _) = impact_call(&mut client, &root, &target_id, false);
    assert_eq!(impact3["impactReport"]["impact"]["confirmed"]["total"], 2);
    assert_eq!(
        impact3["impactReport"]["snapshot"]["freshness"],
        "fresh_snapshot"
    );
}

#[test]
fn candidate_index_byte_budget_surfaces_index_limited_gap() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("idxbudget");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("cjpm.toml"),
        "[package]\nname='idxbudget'\nversion='0.1.0'\nsrc-dir='src'\n",
    )
    .unwrap();
    let mut src = String::from("package idxbudget\npublic class Layer {\n");
    for i in 0..20 {
        src.push_str(&format!(" public func draw(x: Int{i}): Unit {{}}\n"));
    }
    src.push_str(
        " public func trigger(): Unit {\n  this.draw(1)\n }\n}\npublic func isolated(): Unit {}\n",
    );
    std::fs::write(root.join("src/main.cj"), src).unwrap();
    let mut client = Client::new(
        home.path(),
        &[
            ("CODELATTICE_CJ_CANDIDATE_BUDGET_BYTES", "1"),
            ("CODELATTICE_CJ_CANDIDATE_SCAN_BUDGET", "100000"),
        ],
    );
    let matches = find_symbol(&mut client, &root, "isolated");
    let id = matches.iter().find(|m| m["name"] == "isolated").unwrap()["id"]
        .as_str()
        .unwrap();
    let (impact, _) = impact_call(&mut client, &root, id, true);
    let report = &impact["impactReport"];
    assert_eq!(report["coverageStatus"], "partial");
    assert_eq!(report["reviewRequired"], true);
    assert!(report["gaps"]
        .as_array()
        .unwrap()
        .iter()
        .any(|g| g["kind"] == "candidateIndexIncomplete" && g["blocking"] == true));
}

#[test]
fn generated_manifest_change_invalidates_cached_snapshot() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("genmanifest");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("cjpm.toml"),
        "[package]\nname='genmanifest'\nversion='0.1.0'\nsrc-dir='src'\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/gen.cj"),
        "package genmanifest\npublic func genApi(): Unit {}\n",
    )
    .unwrap();
    let manifest = |with_symbol: bool| {
        let symbols = if with_symbol {
            r#", "symbols": [{"target": "sym:src/gen.cj:Function:genApi#0", "generatedSymbol": "Gen.api"}]"#
        } else {
            ""
        };
        format!(
            r#"{{
              "schemaVersion": "codelattice.generated.v1",
              "entries": [{{
                "generatedFile": "src/gen.cj",
                "spec": "spec/gen.yaml",
                "generator": {{"id": "gen", "version": "1"}}
                {symbols}
              }}]
            }}"#
        )
    };
    std::fs::write(root.join("codelattice.generated.json"), manifest(true)).unwrap();
    let mut client = Client::new(home.path(), &[]);
    let matches = find_symbol(&mut client, &root, "genApi");
    let target = matches
        .iter()
        .find(|m| m["name"] == "genApi")
        .expect("genApi");
    let id = target["id"].as_str().unwrap();
    let (impact1, _) = impact_call(&mut client, &root, id, true);
    let rep1 = &impact1["impactReport"]["generated"];
    assert_eq!(rep1["status"], "proven");
    assert_eq!(rep1["fileLevelOnly"], false);
    assert_eq!(rep1["provenance"][0]["symbolMapped"], true);

    // 清单变更必须使缓存快照失效并重建生成的证据。
    std::fs::write(root.join("codelattice.generated.json"), manifest(false)).unwrap();
    let (impact2, _) = impact_call(&mut client, &root, id, true);
    let rep2 = &impact2["impactReport"]["generated"];
    assert_eq!(rep2["status"], "proven");
    assert_eq!(rep2["fileLevelOnly"], true);
    assert!(impact2["impactReport"]["gaps"]
        .as_array()
        .unwrap()
        .iter()
        .any(|g| g["kind"] == "generatedFileNoSymbolMapping"));
}

#[test]
fn single_site_candidate_limits_are_configurable_and_reported() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("site-candidate-limit");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("cjpm.toml"),
        "[package]\nname='sitelimit'\nversion='0.1.0'\nsrc-dir='src'\n",
    )
    .unwrap();
    let mut src = String::from("package sitelimit\npublic class Layer {\n");
    for i in 0..20 {
        src.push_str(&format!(" public func draw(x: Int{i}): Unit {{}}\n"));
    }
    src.push_str(" public func trigger(): Unit {\n  this.draw(1)\n }\n}\n");
    std::fs::write(root.join("src/main.cj"), src).unwrap();
    let mut client = Client::new(
        home.path(),
        &[
            ("CODELATTICE_CJ_SITE_CANDIDATE_LIMIT", "3"),
            ("CODELATTICE_CJ_SITE_CANDIDATE_MAX", "4"),
        ],
    );
    let matches = find_symbol(&mut client, &root, "trigger");
    let trigger = matches
        .iter()
        .find(|m| m["name"] == "Layer.trigger")
        .expect("Layer.trigger");
    let (res, _, err) = client.call(
        "symbol",
        json!({
            "root": root, "language": "cangjie", "mode": "callees",
            "name": trigger["id"], "compact": true, "forceSync": true
        }),
    );
    assert!(!err, "{res}");
    let coverage = res
        .get("result")
        .unwrap_or(&res)
        .get("coverage")
        .cloned()
        .unwrap_or_else(|| res["coverage"].clone());
    let sites = coverage["sites"]
        .as_array()
        .expect("callees evidence sites");
    assert_eq!(sites.len(), 1, "{coverage}");
    let site = &sites[0];
    assert_eq!(site["candidateCount"], 20);
    assert_eq!(site["candidatesTruncated"], true);
    assert_eq!(site["candidateDisplayLimit"], 3);
    assert_eq!(site["siteCandidateLimit"], 4);
    assert_eq!(site["indexLimited"], true);
    assert_eq!(site["candidateIndexIncomplete"], true);
    assert_eq!(site["candidates"].as_array().unwrap().len(), 3);
}

#[test]
fn unbound_pagination_is_complete_repeatable_and_rejects_stale_cursor() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("unbound");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("cjpm.toml"),
        "[package]\nname='unbound'\nversion='0.1.0'\nsrc-dir='src'\n",
    )
    .unwrap();
    let mut src = String::from(
        "package unbound\n\npublic class Target {\n    public func push(v: Int64): Unit {}\n}\n\npublic func makeTarget(): Target { return Target() }\n\n",
    );
    for i in 0..25 {
        src.push_str(&format!(
            "public func caller{i}(): Unit {{ makeTarget().push({i}) }}\n"
        ));
    }
    let file = root.join("src/main.cj");
    std::fs::write(&file, &src).unwrap();

    let mut client = Client::new(home.path(), &[]);
    let matches = find_symbol(&mut client, &root, "Target.push");
    let target = matches
        .iter()
        .find(|m| m["name"] == "Target.push")
        .expect("Target.push target");
    let id = target["id"].as_str().unwrap().to_string();

    let page0_request = json!({
        "root": root, "language": "cangjie", "mode": "callers",
        "name": id, "unboundOnly": true, "page": 0, "pageSize": 7
    });
    let (res0, _, err0) = client.call("symbol", page0_request.clone());
    assert!(!err0, "page0 failed: {res0}");
    let first_page = res0.get("result").cloned().unwrap_or(res0);

    let mut request = page0_request.clone();
    let mut total = None;
    let mut seen = std::collections::BTreeSet::new();
    let mut page_count = 0usize;
    let mut first_next_call = None;
    loop {
        let (res, _, err) = client.call("symbol", request.clone());
        assert!(!err, "page failed: {res}");
        let page = res.get("result").cloned().unwrap_or(res);
        if page_count == 0 {
            assert_eq!(page, first_page, "repeat page must be byte-identical");
            total = page["total"].as_u64();
            first_next_call = page.get("nextCall").cloned();
        } else {
            assert_eq!(page["total"].as_u64(), total, "{page}");
        }
        for site in page["sites"].as_array().unwrap_or_else(|| panic!("{page}")) {
            let key = (
                site["file"].as_str().unwrap_or("").to_string(),
                site["line"].as_u64().unwrap_or(0),
            );
            assert!(seen.insert(key), "duplicate site in pagination: {site}");
        }
        page_count += 1;
        if !page["truncated"].as_bool().unwrap_or(false) {
            assert!(page.get("nextCall").is_none());
            break;
        }
        request = page["nextCall"].clone();
    }
    assert_eq!(total, Some(25), "all unattributed sites must be counted");
    assert_eq!(seen.len(), 25, "pagination must be complete and disjoint");
    assert_eq!(page_count, 4, "25 sites with pageSize=7 must take 4 pages");

    // 重复请求第 0 页与首次结果一致。
    let (res_again, _, err_again) = client.call("symbol", page0_request);
    assert!(!err_again, "{res_again}");
    let again = res_again.get("result").cloned().unwrap_or(res_again);
    assert_eq!(again, first_page, "repeat-page consistency");

    // 源文件变化后旧 nextCall 必须被拒绝为 stale_cursor。
    let stale_request = first_next_call.expect("page0 must have nextCall");
    std::fs::write(
        &file,
        format!("{src}public func callerExtra(): Unit {{ makeTarget().push(99) }}\n"),
    )
    .unwrap();
    let (stale, _, is_err) = client.call("symbol", stale_request);
    assert!(is_err, "stale cursor must be rejected: {stale}");
    assert_eq!(stale["error"], "stale_cursor", "{stale}");
    assert_eq!(stale["staleCursor"], true, "{stale}");
    assert_eq!(stale["restartCall"]["page"], 0, "{stale}");
}

#[test]
fn unbound_boundary_cache_invalidates_on_nested_manifest_add_and_remove() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("derived");
    std::fs::create_dir_all(root.join("src/sub")).unwrap();
    std::fs::write(
        root.join("cjpm.toml"),
        "[package]\nname='audit'\nversion='0.1.0'\nsrc-dir='src'\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/main.cj"),
        "package audit\n\npublic class Target {\n    public func push(v: Int64): Unit {}\n}\n\npublic func makeTarget(): Target { return Target() }\npublic func caller0(): Unit { makeTarget().push(0) }\npublic func caller1(): Unit { makeTarget().push(1) }\npublic func caller2(): Unit { makeTarget().push(2) }\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/sub/caller.cj"),
        "package audit\n\npublic func nestedCaller(): Unit { makeTarget().push(3) }\n",
    )
    .unwrap();
    let nested_manifest = root.join("src/sub/cjpm.toml");
    let mut client = Client::new(home.path(), &[]);
    let matches = find_symbol(&mut client, &root, "Target.push");
    let id = matches
        .iter()
        .find(|m| m["name"] == "Target.push")
        .expect("Target.push target")["id"]
        .as_str()
        .unwrap()
        .to_string();
    let page = |client: &mut Client, size: usize| {
        let (res, _, err) = client.call(
            "symbol",
            json!({
                "root": root, "language": "cangjie", "mode": "callers",
                "name": id, "unboundOnly": true, "page": 0, "pageSize": size
            }),
        );
        assert!(!err, "unbound page failed: {res}");
        res.get("result").cloned().unwrap_or(res)
    };
    let first = page(&mut client, 2);
    assert_eq!(first["total"], 4, "{first}");
    let next_call = first["nextCall"].clone();
    assert!(next_call.is_object(), "{first}");
    assert_eq!(page(&mut client, 8), page(&mut client, 8));

    // 新增嵌套 manifest：边界立即排除 src/sub，旧游标 stale。
    std::fs::write(
        &nested_manifest,
        "[package]\nname='separate'\nversion='0.1.0'\nsrc-dir='.'\n",
    )
    .unwrap();
    let live = page(&mut client, 8);
    assert_eq!(live["total"], 3, "{live}");
    let (stale, _, is_err) = client.call("symbol", next_call);
    assert!(is_err, "boundary change must reject old cursor: {stale}");
    assert_eq!(stale["error"], "stale_cursor", "{stale}");
    assert_eq!(stale["staleCursor"], true, "{stale}");
    assert_eq!(stale["restartCall"]["page"], 0, "{stale}");

    // 删除嵌套 manifest：缓存边界失效并恢复边界外调用点。
    std::fs::remove_file(&nested_manifest).unwrap();
    let restored = page(&mut client, 8);
    assert_eq!(restored["total"], 4, "{restored}");
}

#[test]
fn unbound_duplicate_qualified_name_cold_and_hot_match_inside_boundary() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("duplicates");
    std::fs::create_dir_all(root.join("src/sub")).unwrap();
    std::fs::write(
        root.join("cjpm.toml"),
        "[package]\nname='audit'\nversion='0.1.0'\nsrc-dir='src'\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/main.cj"),
        "package audit\n\npublic class Target {\n    public func push(v: Int64): Unit {}\n}\n\npublic func makeTarget(): Target { return Target() }\npublic func caller0(): Unit { makeTarget().push(0) }\npublic func caller1(): Unit { makeTarget().push(1) }\npublic func caller2(): Unit { makeTarget().push(2) }\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/sub/caller.cj"),
        "package audit\n\npublic func nestedCaller(): Unit { makeTarget().push(3) }\n\npublic class Target {\n    public func push(v: Int64): Unit {}\n}\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/sub/cjpm.toml"),
        "[package]\nname='separate'\nversion='0.1.0'\nsrc-dir='.'\n",
    )
    .unwrap();
    let mut client = Client::new(home.path(), &[]);
    let request = json!({
        "root": root, "language": "cangjie", "mode": "callers",
        "name": "Target.push", "unboundOnly": true, "page": 0, "pageSize": 8
    });
    let (cold, _, err0) = client.call("symbol", request.clone());
    assert!(!err0, "cold qualified lookup failed: {cold}");
    let cold = cold.get("result").cloned().unwrap_or(cold);
    assert_eq!(cold["total"], 3, "{cold}");
    let (warm, _, err1) = client.call("symbol", request);
    assert!(!err1, "warm qualified lookup failed: {warm}");
    let warm = warm.get("result").cloned().unwrap_or(warm);
    assert_eq!(
        cold, warm,
        "cold and hot boundary-filtered lookup must match"
    );
    // 精确 ID 仍受同一边界约束并返回相同结果。
    let id = cold["id"].as_str().unwrap();
    let (scoped, _, err2) = client.call(
        "symbol",
        json!({
            "root": root, "language": "cangjie", "mode": "callers",
            "name": id, "unboundOnly": true, "page": 0, "pageSize": 8
        }),
    );
    assert!(!err2, "exact id lookup failed: {scoped}");
    let scoped = scoped.get("result").cloned().unwrap_or(scoped);
    assert_eq!(scoped, cold);
}

#[test]
fn env_site_and_unbound_limits_override_defaults_and_trigger_gaps() {
    let make_fixture = |name: &str| {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join(name);
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(
            root.join("cjpm.toml"),
            "[package]\nname='limits'\nversion='0.1.0'\nsrc-dir='src'\n",
        )
        .unwrap();
        let mut src = String::from(
            "package limits\n\npublic class Target {\n    public func push(v: Int64): Unit {}\n}\n\npublic func makeTarget(): Target { return Target() }\n\n",
        );
        for i in 0..25 {
            src.push_str(&format!(
                "public func caller{i}(): Unit {{ makeTarget().push({i}) }}\n"
            ));
        }
        std::fs::write(root.join("src/main.cj"), src).unwrap();
        (home, root)
    };

    // 1. 默认上限（未设置任何 env）下 25 个未归属调用完整索引，不触发任何 limit gap。
    let (home_default, root_default) = make_fixture("default-limits");
    let mut default_client = Client::new(home_default.path(), &[]);
    let matches = find_symbol(&mut default_client, &root_default, "Target.push");
    let id = matches
        .iter()
        .find(|m| m["name"] == "Target.push")
        .expect("Target.push")["id"]
        .as_str()
        .unwrap()
        .to_string();
    let (default_impact, _) = impact_call(&mut default_client, &root_default, &id, true);
    let default_gaps = default_impact["impactReport"]["gaps"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        !default_gaps
            .iter()
            .any(|g| g["kind"] == "callSiteIndexLimited"),
        "{default_gaps:?}"
    );
    assert!(
        !default_gaps
            .iter()
            .any(|g| g["kind"] == "unattributedIndexLimited"),
        "{default_gaps:?}"
    );
    let (page, _, err) = default_client.call(
        "symbol",
        json!({"root": root_default, "language": "cangjie", "mode": "callers", "name": id, "unboundOnly": true, "page": 0, "pageSize": 30}),
    );
    assert!(!err, "{page}");
    let page = page.get("result").cloned().unwrap_or(page);
    assert_eq!(page["total"].as_u64(), Some(25), "{page}");

    // 2. env 覆盖为极小值：CODELATTICE_CALL_SITE_LIMIT=3、CODELATTICE_CJ_UNBOUND_LIMIT=4 必须触发对应 limit 与报告 gap。
    let (home_low, root_low) = make_fixture("low-limits");
    let mut low_client = Client::new(
        home_low.path(),
        &[
            ("CODELATTICE_CALL_SITE_LIMIT", "3"),
            ("CODELATTICE_CJ_UNBOUND_LIMIT", "4"),
        ],
    );
    let low_id = find_symbol(&mut low_client, &root_low, "Target.push")
        .into_iter()
        .find(|m| m["name"] == "Target.push")
        .expect("Target.push in low fixture")["id"]
        .as_str()
        .unwrap()
        .to_string();
    let (low_impact, _) = impact_call(&mut low_client, &root_low, &low_id, true);
    let low_gaps = low_impact["impactReport"]["gaps"]
        .as_array()
        .unwrap_or_else(|| panic!("{low_impact}"));
    assert!(
        low_gaps.iter().any(|g| g["kind"] == "callSiteIndexLimited"),
        "expected callSiteIndexLimited with env limit 3: {low_gaps:?}"
    );
    let unbound_gap = low_gaps
        .iter()
        .find(|g| g["kind"] == "unattributedIndexLimited")
        .unwrap_or_else(|| panic!("expected unattributedIndexLimited: {low_gaps:?}"));
    assert_eq!(
        unbound_gap["reason"],
        "unattributed site index hit configured limit (262144 default); total is unknown"
    );
    let (low_page, _, err2) = low_client.call(
        "symbol",
        json!({"root": root_low, "language": "cangjie", "mode": "callers", "name": low_id, "unboundOnly": true, "page": 0, "pageSize": 30}),
    );
    assert!(!err2, "{low_page}");
    let low_page = low_page.get("result").cloned().unwrap_or(low_page);
    assert_eq!(low_page["indexLimited"], true, "{low_page}");
    assert_eq!(low_page["total"], Value::Null, "{low_page}");

    // 3. env 覆盖为大值时，同一小工程不触发任何 limit gap。
    let (home_high, root_high) = make_fixture("high-limits");
    let mut high_client = Client::new(
        home_high.path(),
        &[
            ("CODELATTICE_CALL_SITE_LIMIT", "500000"),
            ("CODELATTICE_CJ_UNBOUND_LIMIT", "500000"),
        ],
    );
    let high_id = find_symbol(&mut high_client, &root_high, "Target.push")
        .into_iter()
        .find(|m| m["name"] == "Target.push")
        .expect("Target.push in high fixture")["id"]
        .as_str()
        .unwrap()
        .to_string();
    let (high_impact, _) = impact_call(&mut high_client, &root_high, &high_id, true);
    let high_gaps = high_impact["impactReport"]["gaps"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        !high_gaps.iter().any(|g| {
            g["kind"] == "callSiteIndexLimited" || g["kind"] == "unattributedIndexLimited"
        }),
        "{high_gaps:?}"
    );
}
