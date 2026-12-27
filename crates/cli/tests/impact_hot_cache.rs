//! MCP 热 impact 结果缓存端到端契约：重复命中一致、源码/FFI 头编辑立即失效、参数不串键。
#![cfg(feature = "tree-sitter-cangjie")]

use serde_json::{json, Map, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::Instant;

struct Client {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl Client {
    fn new(home: &Path) -> Self {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_codelattice"));
        cmd.arg("mcp")
            .env("HOME", home)
            .env("CODELATTICE_CACHE_DIR", home.join("cache"))
            .env_remove("CODELATTICE_MCP_TOOLSET")
            .env_remove("CODELATTICE_MCP_DAILY")
            .env_remove("CODELATTICE_CALL_SITE_LIMIT")
            .env_remove("CODELATTICE_CJ_UNBOUND_LIMIT")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = cmd.spawn().expect("spawn codelattice mcp");
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let mut client = Self {
            child,
            stdin,
            stdout,
            next_id: 1,
        };
        client.rpc(
            "initialize",
            json!({"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"impact-hot-cache-test","version":"1"}}),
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
        let id = self.next_id;
        self.next_id += 1;
        let msg = json!({"jsonrpc":"2.0","method":method,"params":params,"id":id});
        writeln!(self.stdin, "{msg}").unwrap();
        self.stdin.flush().unwrap();
        loop {
            let mut line = String::new();
            let n = self.stdout.read_line(&mut line).expect("read mcp line");
            assert!(n > 0, "MCP server closed stdout unexpectedly");
            let v: Value = serde_json::from_str(&line).expect("valid jsonrpc line");
            if v.get("id").and_then(Value::as_u64) == Some(id) {
                if let Some(err) = v.get("error") {
                    panic!("rpc error: {err}");
                }
                return v["result"].clone();
            }
        }
    }

    /// 调用 codelattice_change_review 并返回内层 result；若返回异步 analyzing 则按 resume 轮询完成。
    fn change_review(&mut self, mut args: Value) -> (Value, u128) {
        let start = Instant::now();
        let mut elapsed_ms = 0u128;
        for _ in 0..60 {
            let resp = self.rpc(
                "tools/call",
                json!({"name":"codelattice_change_review","arguments":args}),
            );
            let text = resp["content"][0]["text"]
                .as_str()
                .expect("tool content text");
            let outer: Value = serde_json::from_str(text).expect("tool text json");
            assert!(
                resp["isError"].as_bool() != Some(true) && outer.get("error").is_none(),
                "change_review failed: {outer}"
            );
            let inner = outer
                .get("result")
                .filter(|v| v.is_object())
                .cloned()
                .unwrap_or(outer);
            let is_analyzing =
                inner["status"].as_str() == Some("analyzing") && inner.get("resumeCall").is_some();
            if !is_analyzing {
                elapsed_ms += start.elapsed().as_millis();
                return (inner, elapsed_ms);
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
            if let Some(resume) = inner.get("resumeCall") {
                let mut next = resume.get("arguments").cloned().unwrap_or(args.clone());
                if next.get("symbol").is_none() && args.get("symbol").is_some() {
                    next["symbol"] = args["symbol"].clone();
                }
                next["forceSync"] = json!(true);
                args = next;
            }
        }
        panic!("change_review did not finish within polling budget");
    }

    fn impact(&mut self, root: &Path, extra: Value) -> (Value, u128) {
        let mut base = json!({
            "mode": "impact",
            "root": root.to_string_lossy(),
            "language": "cangjie",
        });
        if let (Some(b), Some(e)) = (base.as_object_mut(), extra.as_object()) {
            for (k, v) in e {
                b.insert(k.clone(), v.clone());
            }
        }
        self.change_review(base)
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn write_files(root: &Path, files: &[(&str, &str)]) {
    std::fs::create_dir_all(root).unwrap();
    for (rel, content) in files {
        let p = root.join(rel);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(p, content).unwrap();
    }
    if !root.join("cjpm.toml").exists() {
        std::fs::write(
            root.join("cjpm.toml"),
            "[package]\nname='hotimpact'\nversion='0.1.0'\nsrc-dir='src'\n",
        )
        .unwrap();
    }
}

/// 仅比较语义字段，排除 cache_meta 每次合并的时间戳字段（cachedAtMs 等）。
fn semantic_view(inner: &Value) -> Value {
    let mut obj = Map::new();
    for key in [
        "targetId",
        "direction",
        "risk",
        "impactedNodeCount",
        "impactedSymbols",
        "impactedEdgesByKind",
        "confirmedCallerCount",
        "pendingCallerSiteCount",
        "fanIn",
        "fanOut",
        "callEvidence",
        "impactReport",
        "confidence",
        "coverageStatus",
        "decisionStatus",
    ] {
        if let Some(v) = inner.get(key) {
            obj.insert(key.to_string(), v.clone());
        }
    }
    Value::Object(obj)
}

#[test]
fn repeated_hot_impact_returns_identical_semantic_json() {
    let home = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    write_files(
        repo.path(),
        &[
            (
                "src/main.cj",
                "package hotimpact\n\npublic func leafDown(): Int64 { return 1 }\n\npublic func targetFn(): Int64 { return leafDown() }\n\npublic func callerOne(): Int64 { return targetFn() + 1 }\n\npublic func callerTwo(): Int64 { return targetFn() + 2 }\n",
            ),
        ],
    );
    let mut client = Client::new(home.path());

    for compact in [false, true] {
        let mut reference: Option<Value> = None;
        let mut times = Vec::new();
        for _ in 0..4 {
            let (inner, ms) = client.impact(
                repo.path(),
                json!({"symbol": "targetFn", "compact": compact}),
            );
            assert!(inner["targetId"].is_string(), "unexpected impact: {inner}");
            times.push(ms);
            let sem = semantic_view(&inner);
            if let Some(ref r) = reference {
                assert_eq!(r, &sem, "repeated hot impact semantic JSON changed");
            } else {
                reference = Some(sem);
            }
            assert!(
                inner.get("_comparisonEvidence").is_none(),
                "internal comparison evidence must not leak"
            );
        }
        // 最后一个调用必是热缓存命中，延迟应处于毫秒级且远小于 250ms 上限（留足 CI 余量断言 < 2s，
        // 精确命中次数由 memory_tests 中 hits 计数断言保证）。
        assert!(
            *times.last().unwrap() < 2_000,
            "hot repeat latency out of expected range: {times:?}"
        );
    }
}

#[test]
fn editing_cangjie_source_invalidates_hot_impact() {
    let home = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    write_files(
        repo.path(),
        &[
            (
                "src/main.cj",
                "package hotimpact\n\npublic func targetFn(): Int64 { return 1 }\n\npublic func callerA(): Int64 { return targetFn() }\n\npublic func callerB(): Int64 { return 0 }\n",
            ),
        ],
    );
    let mut client = Client::new(home.path());

    let (r1, _) = client.impact(repo.path(), json!({"symbol": "targetFn", "compact": false}));
    let (r2, _) = client.impact(repo.path(), json!({"symbol": "targetFn", "compact": false}));
    assert_eq!(
        semantic_view(&r1),
        semantic_view(&r2),
        "warm repeats must match"
    );
    let fp1 = r1["callEvidence"]["snapshot"]["sourceFingerprint"].clone();
    let before_text = serde_json::to_string(&r1).unwrap();
    assert!(
        !before_text.contains("callerNew"),
        "unexpected callerNew before edit"
    );

    // 修改源文件：插入行移位、让 callerB 也调用 targetFn，并在新文件新增 callerNew。
    write_files(
        repo.path(),
        &[
            (
                "src/main.cj",
                "package hotimpact\n\n// shifted lines comment 1\n// shifted lines comment 2\npublic func targetFn(): Int64 { return 1 }\n\npublic func callerA(): Int64 { return targetFn() }\n\npublic func callerB(): Int64 { return targetFn() + 5 }\n",
            ),
            (
                "src/extra.cj",
                "package hotimpact\n\npublic func callerNew(): Int64 { return targetFn() }\n",
            ),
        ],
    );

    let (r_after, _) = client.impact(repo.path(), json!({"symbol": "targetFn", "compact": false}));
    let after_text = serde_json::to_string(&r_after).unwrap();
    assert_ne!(
        r1["callEvidence"]["snapshot"]["sourceFingerprint"],
        r_after["callEvidence"]["snapshot"]["sourceFingerprint"],
        "sourceFingerprint must change after source edit (before={fp1})"
    );
    assert_ne!(
        semantic_view(&r1),
        semantic_view(&r_after),
        "impact result must change after adding a caller"
    );
    assert!(
        after_text.contains("callerNew")
            || r_after["confirmedCallerCount"].as_u64().unwrap_or(0) >= 3,
        "new caller evidence must be reflected after edit, got: {after_text}"
    );

    // 重建首响应后的下一次热命中：snapshot.staleReason 不得残留上次重建原因，且与冷查询一致。
    let (r_after2, _) = client.impact(repo.path(), json!({"symbol": "targetFn", "compact": false}));
    assert_eq!(
        r_after2["callEvidence"]["snapshot"]["staleReason"],
        Value::Null,
        "warm HIT after rebuild must not retain rebuild staleReason: {}",
        r_after2["callEvidence"]["snapshot"]
    );
    assert_eq!(
        r_after2["impactReport"]["snapshot"]["staleReason"],
        Value::Null,
        "impactReport.snapshot.staleReason must also be fresh on HIT"
    );
    assert_eq!(r_after["targetId"], r_after2["targetId"]);
    assert_eq!(
        r_after["confirmedCallerCount"],
        r_after2["confirmedCallerCount"]
    );
    assert_eq!(
        r_after2["callEvidence"]["snapshot"]["sourceFingerprint"],
        r_after["callEvidence"]["snapshot"]["sourceFingerprint"]
    );
    // 热命中连续两次完全一致，并与全新冷进程结果一致（排除 snapshot.staleReason 外的核心证据一致）。
    let (r_after3, _) = client.impact(repo.path(), json!({"symbol": "targetFn", "compact": false}));
    assert_eq!(semantic_view(&r_after2), semantic_view(&r_after3));
    let home_cold = tempfile::tempdir().unwrap();
    let mut cold_client = Client::new(home_cold.path());
    let (cold_after, _) =
        cold_client.impact(repo.path(), json!({"symbol": "targetFn", "compact": false}));
    assert_eq!(
        semantic_view(&r_after2),
        semantic_view(&cold_after),
        "warm HIT after edit must equal fresh cold impact"
    );
}

#[cfg(all(
    feature = "tree-sitter-c",
    feature = "tree-sitter-cpp",
    feature = "tree-sitter-objc",
    feature = "tree-sitter-arkts"
))]
#[test]
fn editing_native_ffi_header_bypasses_cache_and_flags_stale() {
    let home = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    write_files(
        repo.path(),
        &[
            (
                "bindings.json",
                r#"{
  "project": ".",
  "files": ["native/gui.h", "native/display.c"],
  "bindings": [
    {"name":"measure","externalName":"gui_width","marker":"foreign","signature":"i32(i32)","header":"native/gui.h","definition":"native/display.c"}
  ]
}
"#,
            ),
            ("native/gui.h", "int32_t gui_width(int32_t value);\n"),
            ("native/display.c", "int32_t gui_width(int32_t value) { return value; }\n"),
            (
                "src/main.cj",
                "package hotimpact\n\nforeign {\n    func measure(value: Int32): Int32\n}\n\npublic func render(): Int32 { return unsafe { measure(12) } }\n",
            ),
        ],
    );
    let mut client = Client::new(home.path());

    let (w1, _) = client.impact(repo.path(), json!({"symbol": "measure", "compact": false}));
    let (w2, _) = client.impact(repo.path(), json!({"symbol": "measure", "compact": false}));
    assert_eq!(
        w1["callEvidence"]["ffi"]["snapshotCurrent"], true,
        "initial ffi snapshot must be current: {w1}"
    );
    assert_eq!(
        w1["callEvidence"]["ffi"]["status"], "confirmed",
        "ffi status: {w1}"
    );
    assert_eq!(
        semantic_view(&w1),
        semantic_view(&w2),
        "warm FFI impact must match cache"
    );

    // 修改 native 头文件（.h 不在 Cangjie .cj 源 mtime 列表内，但 native_snapshot_stamp 必须捕获）。
    std::fs::write(
        repo.path().join("native/gui.h"),
        "int32_t gui_width(int32_t value, int32_t extra_arg);\n",
    )
    .unwrap();

    let (after, _) = client.impact(repo.path(), json!({"symbol": "measure", "compact": false}));
    assert_eq!(
        after["callEvidence"]["ffi"]["snapshotCurrent"], false,
        "native header edit must invalidate ffi snapshotCurrent: {after}"
    );
    let ffi_gaps = after["callEvidence"]["ffi"]["gaps"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        ffi_gaps.iter().any(|g| g["kind"] == "ffiSnapshotStale"),
        "ffiSnapshotStale gap must surface, got gaps: {ffi_gaps:?}"
    );
}

#[test]
fn parameter_variations_do_not_collide_in_hot_cache() {
    let home = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    write_files(
        repo.path(),
        &[
            (
                "src/main.cj",
                "package hotimpact\n\npublic func leafDown(): Int64 { return 1 }\n\npublic func midCaller(): Int64 { return targetFn() + leafDown() }\n\npublic func targetFn(): Int64 { return 7 }\n\npublic func topCaller(): Int64 { return midCaller() }\n",
            ),
            (
                "src/linux_caller.cj",
                "package hotimpact\n\n@When[os == \"Linux\"]\npublic func linuxCaller(): Int64 { return targetFn() }\n",
            ),
            (
                "src/win_caller.cj",
                "package hotimpact\n\n@When[os == \"Windows\"]\npublic func winCaller(): Int64 { return targetFn() }\n",
            ),
        ],
    );
    let mut client = Client::new(home.path());

    // 先预热一组基准调用，建立缓存条目。
    let base = json!({"symbol": "targetFn", "compact": false});
    let (base1, _) = client.impact(repo.path(), base.clone());
    let (base2, _) = client.impact(repo.path(), base.clone());
    assert_eq!(semantic_view(&base1), semantic_view(&base2));

    // 校验器：对每个变体分别跑 (1) 独立键参考调用（不同 asyncOnMiss 键强制独立计算）、
    // (2) 首次 MISS 填充、(3) 第二次 HIT，三者语义输出必须完全一致；再验证变体确实改变输出。
    let variants = [
        ("compact", json!({"compact": true})),
        ("platform", json!({"platform": "Linux"})),
        ("direction", json!({"direction": "upstream"})),
        ("depth", json!({"depth": 1})),
        (
            "sourceBoundaryExcludedPrefixes",
            json!({"sourceBoundaryExcludedPrefixes": ["nonexistent_prefix"]}),
        ),
        (
            "sourceBoundaryExcludedPrefixes_src",
            json!({"sourceBoundaryExcludedPrefixes": ["src"]}),
        ),
        ("change", json!({"change": "signature"})),
    ];

    let mut outputs: Vec<(&str, Value)> = Vec::new();
    for (name, patch) in variants {
        let mut merged = base.clone();
        for (k, v) in patch.as_object().unwrap() {
            merged[k.clone()] = v.clone();
        }
        // 参考调用：附带 asyncOnMiss=false 使其 params_key 不同，绝不命中变体自身的缓存项。
        let mut ref_params = merged.clone();
        ref_params["asyncOnMiss"] = json!(false);
        let (ref_inner, _) = client.impact(repo.path(), ref_params);

        let (miss_inner, _) = client.impact(repo.path(), merged.clone());
        let (hit_inner, _) = client.impact(repo.path(), merged.clone());

        assert_eq!(
            semantic_view(&miss_inner),
            semantic_view(&hit_inner),
            "variant {name}: MISS fill and HIT must match"
        );
        assert_eq!(
            semantic_view(&ref_inner),
            semantic_view(&hit_inner),
            "variant {name}: cached HIT must equal uncached reference computation"
        );
        outputs.push((name, hit_inner));
    }

    let get = |name: &str| -> &Value { &outputs.iter().find(|(n, _)| *n == name).unwrap().1 };

    // compact=true 与 compact=false 的详情/证据投影不同。
    assert_ne!(
        semantic_view(get("compact")),
        semantic_view(&base1),
        "compact variation must not return full-mode cached result"
    );
    // platform=Linux 标签变化。
    assert_eq!(get("platform")["callEvidence"]["platform"], "Linux");
    assert_eq!(base1["callEvidence"]["platform"], "all");
    // direction=upstream 改变 direction 字段。
    assert_eq!(get("direction")["direction"], "upstream");
    assert_ne!(get("direction")["direction"], base1["direction"]);
    // depth=1 比 depth 默认 2 少包含顶层调用方（链 targetFn <- midCaller <- topCaller）。
    assert!(
        get("depth")["impactedNodeCount"].as_u64().unwrap_or(0)
            < base1["impactedNodeCount"].as_u64().unwrap_or(0),
        "depth=1 should traverse fewer nodes than default depth=2: d1={} base={}",
        get("depth")["impactedNodeCount"],
        base1["impactedNodeCount"]
    );
    // 排除 src 后目标不存在，绝不能命中之前无边界排除的缓存。
    assert_eq!(
        get("sourceBoundaryExcludedPrefixes_src")["reasons"][0],
        "Symbol not found in graph"
    );
    // change=signature 体现在 impactReport.change.kind。
    assert_eq!(get("change")["impactReport"]["change"]["kind"], "signature");
    assert_ne!(
        get("change")["impactReport"]["change"]["kind"],
        base1["impactReport"]["change"]["kind"]
    );
}

fn tool_inner_or_err(resp: &Value) -> (Option<Value>, bool) {
    let is_err = resp["isError"].as_bool() == Some(true);
    if is_err {
        return (None, true);
    }
    let text = resp["content"][0]["text"]
        .as_str()
        .expect("tool content text");
    let outer: Value = serde_json::from_str(text).expect("tool text json");
    if outer.get("error").is_some() {
        return (Some(outer), true);
    }
    let inner = outer
        .get("result")
        .filter(|v| v.is_object())
        .cloned()
        .unwrap_or(outer);
    (Some(inner), false)
}

fn impact_with_args(client: &mut Client, root: &Path, lang: &str, args: Value) -> (Value, u128) {
    let start = Instant::now();
    let mut base = json!({
        "mode": "impact",
        "root": root.to_string_lossy(),
        "language": lang,
        "forceSync": true,
        "asyncOnMiss": false,
    });
    for (k, v) in args.as_object().into_iter().flatten() {
        base[k.clone()] = v.clone();
    }
    let resp = client.rpc(
        "tools/call",
        json!({"name": "codelattice_change_review", "arguments": base}),
    );
    let (inner, is_err) = tool_inner_or_err(&resp);
    assert!(!is_err, "impact_with_args failed: {resp}");
    (inner.unwrap(), start.elapsed().as_millis())
}

fn set_mtime(path: &Path, t: std::time::SystemTime) {
    std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(t))
        .unwrap();
}

fn snippet_text(inner: &Value) -> String {
    let mut out = String::new();
    for (key, field) in [
        ("topImpactedFiles", "contextSnippet"),
        ("impactedSymbols", "sourceSnippet"),
    ] {
        if let Some(arr) = inner[key].as_array() {
            for item in arr {
                if let Some(s) = item[field]["lines"].as_str() {
                    out.push_str(s);
                    out.push('\n');
                }
            }
        }
    }
    out
}

/// P1 #1 E2E：暖 12+ 文件仓颉项目上，失败的 impact 与失败的 symbol_context 请求之后立即重命名目标，
/// forceSync 必须在首次请求就返回新符号（绝不残留跨请求 fresh_once 返回旧 fresh_snapshot）。
#[test]
fn failed_requests_do_not_leak_fresh_token_across_rename_force_sync() {
    let home = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("cjpm.toml"),
        "[package]\nname='hotimpact'\nversion='0.1.0'\nsrc-dir='src'\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/mod_target.cj"),
        "package hotimpact\n\npublic func oldNameTarget(): Int64 { return 11 }\n",
    )
    .unwrap();
    for i in 1..=12 {
        let body = if i == 1 {
            format!("package hotimpact\n\npublic func filler{i}(): Int64 {{ return oldNameTarget() + {i} }}\n")
        } else {
            format!("package hotimpact\n\npublic func filler{i}(): Int64 {{ return {i} }}\n")
        };
        std::fs::write(root.join(format!("src/filler_{i}.cj")), body).unwrap();
    }

    let mut client = Client::new(home.path());
    let (warm, _) = client.impact(
        root,
        json!({"symbol": "oldNameTarget", "compact": false, "forceSync": true}),
    );
    assert_eq!(
        warm["freshness"], "fresh_snapshot",
        "initial warm must be fresh: {warm}"
    );
    assert!(
        warm["targetId"].is_string(),
        "warm impact must find oldNameTarget: {warm}"
    );

    let call_tool = |client: &mut Client, name: &str, args: Value| -> Value {
        client.rpc("tools/call", json!({"name": name, "arguments": args}))
    };

    // 失败请求 1：mode=impact 缺 symbol（12 个 .cj 文件超过 cold_start::direct 阈值，facade_auto_job_check 会 probe）。
    let r_fail1 = call_tool(
        &mut client,
        "codelattice_change_review",
        json!({"mode": "impact", "root": root.to_string_lossy(), "language": "cangjie", "asyncOnMiss": true}),
    );
    let (_, is_err1) = tool_inner_or_err(&r_fail1);
    assert!(
        is_err1,
        "impact without symbol must return tool error: {r_fail1}"
    );

    // 紧接着重命名目标文件与函数名（无任何 sleep，远小于 8ms 量级）。
    let t_rename = Instant::now();
    std::fs::rename(
        root.join("src/mod_target.cj"),
        root.join("src/renamed_target.cj"),
    )
    .unwrap();
    std::fs::write(
        root.join("src/renamed_target.cj"),
        "package hotimpact\n\npublic func brandNewTarget(): Int64 { return 22 }\n",
    )
    .unwrap();
    let (after1, _) = impact_with_args(
        &mut client,
        root,
        "cangjie",
        json!({"symbol": "brandNewTarget", "compact": true, "forceSync": true}),
    );
    let dt1 = t_rename.elapsed().as_millis();
    assert!(
        after1["targetId"].is_string(),
        "first forceSync impact after failed impact + rename must find brandNewTarget (rename->done {dt1}ms): {after1}"
    );
    let (old_missing, _) = impact_with_args(
        &mut client,
        root,
        "cangjie",
        json!({"symbol": "oldNameTarget", "compact": true, "forceSync": true}),
    );
    assert_eq!(
        old_missing["reasons"][0], "Symbol not found in graph",
        "renamed-away oldNameTarget must not be served from stale token: {old_missing}"
    );

    // 失败请求 2：codelattice_symbol mode=context 缺 name（handler 参数校验在 get_or_analyze 之前失败）。
    let r_fail2 = call_tool(
        &mut client,
        "codelattice_symbol",
        json!({"mode": "context", "root": root.to_string_lossy(), "language": "cangjie", "asyncOnMiss": true}),
    );
    let (_, is_err2) = tool_inner_or_err(&r_fail2);
    assert!(
        is_err2,
        "symbol context without name must return tool error: {r_fail2}"
    );

    // 再次立即重命名回来，forceSync 首次调用必须立即命中旧名字的新快照。
    let t_rename2 = Instant::now();
    std::fs::rename(
        root.join("src/renamed_target.cj"),
        root.join("src/mod_target.cj"),
    )
    .unwrap();
    std::fs::write(
        root.join("src/mod_target.cj"),
        "package hotimpact\n\npublic func oldNameTarget(): Int64 { return 33 }\n",
    )
    .unwrap();
    let (after2, _) = impact_with_args(
        &mut client,
        root,
        "cangjie",
        json!({"symbol": "oldNameTarget", "compact": true, "forceSync": true}),
    );
    let dt2 = t_rename2.elapsed().as_millis();
    assert!(
        after2["targetId"].is_string(),
        "first forceSync impact after failed symbol_context + rename must find oldNameTarget (rename->done {dt2}ms): {after2}"
    );
    assert_eq!(after2["freshness"], "fresh_snapshot");
}

#[cfg(all(
    feature = "tree-sitter-c",
    feature = "tree-sitter-cpp",
    feature = "tree-sitter-objc",
    feature = "tree-sitter-arkts"
))]
#[test]
fn ffi_header_abab_restore_never_serves_cached_confirmed() {
    let home = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    write_files(
        repo.path(),
        &[
            (
                "bindings.json",
                r#"{
  "project": ".",
  "files": ["native/gui.h", "native/display.c"],
  "bindings": [
    {"name":"measure","externalName":"gui_width","marker":"foreign","signature":"i32(i32)","header":"native/gui.h","definition":"native/display.c"}
  ]
}
"#,
            ),
            ("native/gui.h", "int32_t gui_width(int32_t value);\n"),
            ("native/display.c", "int32_t gui_width(int32_t value) { return value; }\n"),
            (
                "src/main.cj",
                "package hotimpact\n\nforeign {\n    func measure(value: Int32): Int32\n}\n\npublic func render(): Int32 { return unsafe { measure(12) } }\n",
            ),
        ],
    );
    let mut client = Client::new(home.path());
    let hdr = repo.path().join("native/gui.h");
    let header_a = "int32_t gui_width(int32_t value);\n";
    let header_b = "int32_t gui_width(int32_t value, int32_t extra_arg);\n";

    // 图 A 预热缓存 confirmed。
    for _ in 0..3 {
        let (r, _) = impact_with_args(
            &mut client,
            repo.path(),
            "cangjie",
            json!({"symbol": "measure", "compact": false}),
        );
        assert_eq!(
            r["callEvidence"]["ffi"]["snapshotCurrent"], true,
            "A snapshotCurrent"
        );
        assert_eq!(r["callEvidence"]["ffi"]["status"], "confirmed", "A status");
    }

    let assert_stale_b = |client: &mut Client, label: &str| {
        let (r, _) = impact_with_args(
            client,
            repo.path(),
            "cangjie",
            json!({"symbol": "measure", "compact": false}),
        );
        assert_eq!(
            r["callEvidence"]["ffi"]["snapshotCurrent"], false,
            "{label}: snapshotCurrent must be false at header B, got {r}"
        );
        assert_ne!(
            r["callEvidence"]["ffi"]["status"], "confirmed",
            "{label}: must NEVER report cached confirmed at header B"
        );
        let gaps = r["callEvidence"]["ffi"]["gaps"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert!(
            gaps.iter().any(|g| g["kind"] == "ffiSnapshotStale"),
            "{label}: ffiSnapshotStale gap required at header B, got {gaps:?}"
        );
    };

    // A → B → A → B
    std::fs::write(&hdr, header_b).unwrap();
    assert_stale_b(&mut client, "B#1");

    std::fs::write(&hdr, header_a).unwrap();
    let (back_a, _) = impact_with_args(
        &mut client,
        repo.path(),
        "cangjie",
        json!({"symbol": "measure", "compact": false}),
    );
    assert_eq!(
        back_a["callEvidence"]["ffi"]["snapshotCurrent"], true,
        "restored A snapshotCurrent"
    );
    assert_eq!(
        back_a["callEvidence"]["ffi"]["status"], "confirmed",
        "restored A confirmed"
    );

    std::fs::write(&hdr, header_b).unwrap();
    assert_stale_b(&mut client, "B#2 (restored B)");
}

/// P1 #4 E2E：codelattice.test.json 换成同内容 symlink 立即失效；snapshot.staleReason 在重建后热命中不残留。
#[test]
fn live_test_json_symlink_and_stale_reason_match_cold_e2e() {
    let home = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    write_files(
        root,
        &[(
            "src/main.cj",
            "package hotimpact\n\npublic func targetFn(): Int64 { return 1 }\n\npublic func callerA(): Int64 { return targetFn() }\n",
        )],
    );
    let cfg = root.join("codelattice.test.json");
    let cfg_body = "{\"testCommands\":[\"cjpm test\"]}\n";
    std::fs::write(&cfg, cfg_body).unwrap();

    let mut client = Client::new(home.path());
    let params = json!({"symbol": "targetFn", "compact": false, "includeSnippet": true});
    let (w1, _) = impact_with_args(&mut client, root, "cangjie", params.clone());
    let (w2, _) = impact_with_args(&mut client, root, "cangjie", params.clone());
    assert_eq!(
        w1["callEvidence"]["tests"]["commands"][0]["command"], "cjpm test",
        "explicit test commands present: {}",
        w1["callEvidence"]["tests"]
    );
    assert_eq!(
        w2["callEvidence"]["tests"]["commands"],
        w1["callEvidence"]["tests"]["commands"]
    );

    let cold_home = tempfile::tempdir().unwrap();
    let mut cold = Client::new(cold_home.path());

    // (a) 常规文件 -> 指向相同内容的外部 symlink：热查询立即拒绝，commands 清空并与冷查询一致。
    let target = outside.path().join("identical.json");
    std::fs::write(&target, cfg_body).unwrap();
    std::fs::remove_file(&cfg).unwrap();
    std::os::unix::fs::symlink(&target, &cfg).unwrap();

    let (after_link, _) = impact_with_args(&mut client, root, "cangjie", params.clone());
    let (cold_link, _) = impact_with_args(&mut cold, root, "cangjie", params.clone());
    assert_eq!(
        after_link["callEvidence"]["tests"]["commands"]
            .as_array()
            .map(Vec::len),
        Some(0),
        "symlink codelattice.test.json must not list test commands: {}",
        after_link["callEvidence"]["tests"]
    );
    assert_eq!(
        after_link["callEvidence"]["tests"]["commandBasis"],
        "test_config_rejected"
    );
    assert_eq!(
        after_link["callEvidence"]["tests"], cold_link["callEvidence"]["tests"],
        "warm after symlink swap must match cold"
    );

    // 恢复常规文件 → 热查询恢复命令并与冷查询一致。
    std::fs::remove_file(&cfg).unwrap();
    std::fs::write(&cfg, cfg_body).unwrap();
    let (restored_cfg, _) = impact_with_args(&mut client, root, "cangjie", params.clone());
    let (cold_cfg, _) = impact_with_args(&mut cold, root, "cangjie", params.clone());
    assert_eq!(
        restored_cfg["callEvidence"]["tests"],
        cold_cfg["callEvidence"]["tests"]
    );
    assert_eq!(
        restored_cfg["callEvidence"]["tests"]["commands"][0]["command"],
        "cjpm test"
    );

    // (b) 修改源文件触发全量重建（meta 带 staleReason）→ 随后热命中必须返回新鲜 staleReason(null) 而非旧值。
    let main_cj = root.join("src/main.cj");
    let prev_mtime = std::fs::metadata(&main_cj).unwrap().modified().unwrap();
    std::fs::write(
        &main_cj,
        "package hotimpact\n\n// shifted for rebuild\npublic func targetFn(): Int64 { return 1 }\n\npublic func callerA(): Int64 { return targetFn() }\n",
    )
    .unwrap();
    set_mtime(
        &main_cj,
        prev_mtime + std::time::Duration::from_millis(2500),
    );

    let (rebuilt, _) = impact_with_args(&mut client, root, "cangjie", params.clone());
    assert_eq!(
        rebuilt["freshness"], "fresh_snapshot",
        "rebuild must produce fresh_snapshot: {rebuilt}"
    );
    assert!(
        rebuilt["callEvidence"]["snapshot"]["staleReason"].is_string(),
        "rebuild response should record staleReason of rebuild trigger: {}",
        rebuilt["callEvidence"]["snapshot"]
    );

    let (next_hit, _) = impact_with_args(&mut client, root, "cangjie", params.clone());
    let (next_hit2, _) = impact_with_args(&mut client, root, "cangjie", params.clone());
    assert_eq!(
        next_hit["callEvidence"]["snapshot"]["staleReason"],
        Value::Null,
        "warm HIT must not retain rebuild snapshot.staleReason: {}",
        next_hit["callEvidence"]["snapshot"]
    );
    assert_eq!(
        next_hit["impactReport"]["snapshot"]["staleReason"],
        Value::Null
    );
    assert_eq!(
        next_hit["callEvidence"]["snapshot"]["freshness"],
        "fresh_snapshot"
    );
    assert_eq!(semantic_view(&next_hit), semantic_view(&next_hit2));

    // 用全新冷进程做首次分析（无旧内存条目，因此 uncached base_meta 为干净 fresh_snapshot 无 staleReason），
    // 热 HIT 的 snapshot 与整体语义输出必须与该未缓存实时计算逐字段一致。
    let clean_cold_home = tempfile::tempdir().unwrap();
    let mut clean_cold = Client::new(clean_cold_home.path());
    let (cold_clean, _) = impact_with_args(&mut clean_cold, root, "cangjie", params.clone());
    assert_eq!(
        cold_clean["callEvidence"]["snapshot"]["staleReason"],
        Value::Null
    );
    assert_eq!(
        next_hit["callEvidence"]["snapshot"],
        cold_clean["callEvidence"]["snapshot"]
    );
    assert_eq!(
        next_hit["impactReport"]["snapshot"],
        cold_clean["impactReport"]["snapshot"]
    );
    assert_eq!(
        semantic_view(&next_hit),
        semantic_view(&cold_clean),
        "warm HIT must equal uncached fresh computation field-for-field (semantic view)"
    );
}

/// P1 #4 E2E（Rust 同尺寸 + 保留 mtime 编辑）：snippet 与 generated header 证据立即刷新并与冷查询一致。
#[test]
fn rust_same_size_mtime_preserving_edit_refreshes_snippet_and_header_e2e() {
    let home = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"rustlive\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    let lib_rs = root.join("src/lib.rs");
    let v1 = concat!(
        "// codelattice:generated v1 spec=spec/ui.yaml generator=gen_a1\n",
        "pub fn alpha() -> u32 { 1 }\n",
        "// snippet_v1\n",
        "pub fn target_fn() -> u32 { alpha() }\n",
        "pub fn caller_a() -> u32 { target_fn() }\n",
        "pub fn caller_b() -> u32 { target_fn() + alpha() }\n"
    );
    std::fs::write(&lib_rs, v1).unwrap();

    let params = json!({
        "symbol": "target_fn", "compact": false, "includeSnippet": true, "snippetContext": 10
    });
    let mut client = Client::new(home.path());
    let (w1, _) = impact_with_args(&mut client, root, "rust", params.clone());
    let (w2, _) = impact_with_args(&mut client, root, "rust", params.clone());
    assert_eq!(w1["freshness"], "fresh_snapshot", "rust warm fresh: {w1}");
    assert_eq!(semantic_view(&w1), semantic_view(&w2));
    assert!(
        snippet_text(&w2).contains("snippet_v1"),
        "initial snippet: {}",
        snippet_text(&w2)
    );
    let prov1 = w2["callEvidence"]["generated"]["provenance"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        prov1.iter().any(|p| p["generator"] == "gen_a1"),
        "initial header provenance: {prov1:?}"
    );

    // 同尺寸 + 保留 mtime 编辑。
    let m0 = std::fs::metadata(&lib_rs).unwrap();
    let v2 = v1
        .replace("gen_a1", "gen_b2")
        .replace("snippet_v1", "snippet_v2");
    assert_eq!(v1.len(), v2.len());
    std::fs::write(&lib_rs, &v2).unwrap();
    set_mtime(&lib_rs, m0.modified().unwrap());
    assert_eq!(std::fs::metadata(&lib_rs).unwrap().len(), m0.len());

    let (after, _) = impact_with_args(&mut client, root, "rust", params.clone());
    let (after2, _) = impact_with_args(&mut client, root, "rust", params.clone());
    let text = snippet_text(&after);
    assert!(
        text.contains("snippet_v2") && text.contains("gen_b2"),
        "edited snippet must be live: {text}"
    );
    assert!(!text.contains("snippet_v1"));
    let prov = after["callEvidence"]["generated"]["provenance"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        prov.iter().any(|p| p["generator"] == "gen_b2"),
        "generated header provenance must reflect gen_b2, got: {prov:?}"
    );

    let cold_home = tempfile::tempdir().unwrap();
    let mut cold = Client::new(cold_home.path());
    let (cold_r, _) = impact_with_args(&mut cold, root, "rust", params.clone());
    assert_eq!(
        after["callEvidence"]["generated"], cold_r["callEvidence"]["generated"],
        "warm generated evidence must equal cold after edit"
    );
    assert_eq!(
        snippet_text(&after),
        snippet_text(&cold_r),
        "warm snippets must equal cold"
    );
    assert_eq!(snippet_text(&after2), snippet_text(&cold_r));
}

/// P1 #2 E2E（仓颉）：嵌套 package.json / Cargo.toml / 嵌套 ignore 规则增删后，热 impact 与全新冷进程结果一致。
#[test]
fn cangjie_nested_manifest_and_ignore_changes_match_cold_impact() {
    let home = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    write_files(
        root,
        &[
            (
                "src/main.cj",
                "package hotimpact\n\npublic func targetFn(): Int64 { return 5 }\n\npublic func callerA(): Int64 { return targetFn() }\n",
            ),
            (
                "nested_tool/extra.cj",
                "package nested_tool\n\npublic func nestedHelper(): Int64 { return 1 }\n",
            ),
        ],
    );

    let mut warm = Client::new(home.path());
    let cold_home = tempfile::tempdir().unwrap();
    let mut cold = Client::new(cold_home.path());

    let compare_warm_cold = |warm: &mut Client, cold: &mut Client, label: &str| {
        for symbol in ["targetFn", "nestedHelper"] {
            let args = json!({"symbol": symbol, "compact": false, "forceSync": true, "asyncOnMiss": false});
            let (w1, _) = impact_with_args(warm, root, "cangjie", args.clone());
            let (w2, _) = impact_with_args(warm, root, "cangjie", args.clone());
            let (c, _) = impact_with_args(cold, root, "cangjie", args.clone());
            assert_eq!(
                w1["freshness"], "fresh_snapshot",
                "{label} {symbol} w1 freshness"
            );
            assert_eq!(
                semantic_view(&w1),
                semantic_view(&c),
                "{label} {symbol} warm w1 must equal cold\nwarm={w1}\ncold={c}"
            );
            assert_eq!(
                semantic_view(&w2),
                semantic_view(&c),
                "{label} {symbol} warm w2 must equal cold"
            );
        }
    };

    compare_warm_cold(&mut warm, &mut cold, "initial");

    std::fs::write(
        root.join("nested_tool/package.json"),
        "{\"name\":\"nested_tool_pkg\"}\n",
    )
    .unwrap();
    compare_warm_cold(&mut warm, &mut cold, "after nested package.json");

    std::fs::write(
        root.join("nested_tool/Cargo.toml"),
        "[package]\nname = \"nt\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    compare_warm_cold(&mut warm, &mut cold, "after nested Cargo.toml");

    // 嵌套 ignore 隐藏嵌套清单。
    std::fs::write(
        root.join("nested_tool/.gitignore"),
        "package.json\nCargo.toml\n",
    )
    .unwrap();
    compare_warm_cold(
        &mut warm,
        &mut cold,
        "after nested .gitignore hiding manifests",
    );

    std::fs::remove_file(root.join("nested_tool/.gitignore")).unwrap();
    std::fs::remove_file(root.join("nested_tool/Cargo.toml")).unwrap();
    std::fs::remove_file(root.join("nested_tool/package.json")).unwrap();
    compare_warm_cold(&mut warm, &mut cold, "after removing nested manifests");
}

#[test]
fn rust_large_generated_header_refreshes_without_snippets_at_same_size_and_mtime() {
    let home = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"rustlive\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    let path = root.join("src/lib.rs");
    let source = format!(
        "// codelattice:generated v1 spec=spec/ui.yaml generator=gen_a1\n\
         pub fn target_fn() -> u32 {{ 1 }}\n\
         pub fn caller() -> u32 {{ target_fn() }}\n// {}\n",
        "x".repeat(6000)
    );
    std::fs::write(&path, &source).unwrap();
    let original = path.metadata().unwrap();
    let query = |client: &mut Client| {
        let args = json!({"symbol":"target_fn", "compact":false, "includeSnippet":false});
        impact_with_args(client, root, "rust", args).0["callEvidence"]["generated"].clone()
    };
    let mut warm = Client::new(home.path());
    for _ in 0..2 {
        assert_eq!(query(&mut warm)["provenance"][0]["generator"], "gen_a1");
    }

    std::fs::write(&path, source.replace("gen_a1", "gen_b2")).unwrap();
    set_mtime(&path, original.modified().unwrap());
    let edited = path.metadata().unwrap();
    assert_eq!(edited.len(), original.len());
    assert_eq!(edited.modified().unwrap(), original.modified().unwrap());
    let after = query(&mut warm);
    let cold_home = tempfile::tempdir().unwrap();
    let cold = query(&mut Client::new(cold_home.path()));
    assert_eq!(cold["provenance"][0]["generator"], "gen_b2");
    assert_eq!(after, cold);
}

#[test]
fn rust_generated_manifest_changes_refresh_warm_impact() {
    for rel in ["codelattice.generated.json", ".codelattice/generated.json"] {
        for compact in [false, true] {
            let home = tempfile::tempdir().unwrap();
            let repo = tempfile::tempdir().unwrap();
            let root = repo.path();
            let path = root.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::create_dir_all(root.join("src")).unwrap();
            std::fs::write(
                root.join("Cargo.toml"),
                "[package]\nname='rustlive'\nversion='0.1.0'\nedition='2021'\n",
            )
            .unwrap();
            std::fs::write(
                root.join("src/lib.rs"),
                "pub fn target_fn() -> u32 { 1 }\npub fn caller() -> u32 { target_fn() }\n",
            )
            .unwrap();
            let body = json!({"schemaVersion":"codelattice.generated.v1","entries":[{
                "generatedFile":"src/lib.rs","spec":"spec/ui.yaml","generator":{"id":"gen_a1"}
            }]})
            .to_string();
            for size in [body.len(), 70_000, 512 * 1024 - 1, 512 * 1024] {
                let mut warm = Client::new(home.path());
                let check = |client: &mut Client, expected: Option<&str>| {
                    let args =
                        json!({"symbol":"target_fn","compact":compact,"includeSnippet":false});
                    let inner = impact_with_args(client, root, "rust", args).0;
                    let generated = &inner["impactReport"]["generated"];
                    assert_eq!(
                        generated["manifestLoaded"],
                        expected.is_some(),
                        "{rel} compact={compact} size={size} {generated}"
                    );
                    assert_eq!(
                        generated["provenance"][0]["generator"].as_str(),
                        expected,
                        "{rel} compact={compact} size={size} {generated}"
                    );
                    if !compact {
                        assert_eq!(
                            inner["callEvidence"]["generated"]["provenance"],
                            generated["provenance"]
                        );
                    }
                };
                // 前置空格让等长修改落在清单末尾，恢复 mtime 排除元数据失效。
                let manifest = " ".repeat(size - body.len()) + &body;
                std::fs::write(&path, &manifest).unwrap();
                let original = path.metadata().unwrap().modified().unwrap();
                check(&mut warm, Some("gen_a1"));
                check(&mut warm, Some("gen_a1"));
                std::fs::write(&path, manifest.replace("gen_a1", "gen_b2")).unwrap();
                set_mtime(&path, original);
                assert_eq!(path.metadata().unwrap().modified().unwrap(), original);
                check(&mut warm, Some("gen_b2"));
                std::fs::remove_file(&path).unwrap();
                check(&mut warm, None);
                // 另起进程在清单缺失时预热，覆盖首次创建时的缓存失效。
                let empty_home = tempfile::tempdir().unwrap();
                let mut empty = Client::new(empty_home.path());
                check(&mut empty, None);
                check(&mut empty, None);
                std::fs::write(&path, &manifest).unwrap();
                check(&mut warm, Some("gen_a1"));
                check(&mut empty, Some("gen_a1"));
                #[cfg(unix)]
                {
                    // 清单加载器跳过符号链接，即使它指向有效清单。
                    let moved = root.join("other.json");
                    std::fs::rename(&path, &moved).unwrap();
                    std::os::unix::fs::symlink(&moved, &path).unwrap();
                    check(&mut warm, None);
                    std::fs::remove_file(moved).unwrap();
                }
                std::fs::remove_file(&path).unwrap();
            }
        }
    }
}
