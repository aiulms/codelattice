//! 变更前后证据对比：缓存基线、git ref 无状态基线、缺口变化与缺失基线降级。
#![cfg(feature = "tree-sitter-cangjie")]

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

struct Client {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl Client {
    fn new(home: &Path) -> Self {
        Self::with_node_limit(home, None)
    }

    fn with_node_limit(home: &Path, limit: Option<usize>) -> Self {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_codelattice"));
        if let Some(limit) = limit {
            // 只限制本测试的 MCP 子进程，避免并行测试互相污染。
            cmd.env("CODELATTICE_FFI_MAX_NODES", limit.to_string());
        }
        cmd.arg("mcp")
            .env("HOME", home)
            .env("CODELATTICE_CACHE_DIR", home.join("cache"))
            .env("CODELATTICE_MCP_DAILY", "1")
            .env_remove("CODELATTICE_MCP_TOOLSET")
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
        };
        client.rpc(
            "initialize",
            json!({"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"change-compare-test","version":"1"}}),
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
        let inner = parsed
            .get("result")
            .filter(|value| value.is_object())
            .cloned()
            .unwrap_or(parsed);
        (inner, resp["isError"].as_bool().unwrap_or(false))
    }

    fn change_review(&mut self, args: Value) -> (Value, bool) {
        self.call("change_review", args)
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn write_project(root: &Path, files: &[(&str, &str)]) {
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("cjpm.toml"),
        "[package]\nname='compare'\nversion='0.1.0'\nsrc-dir='src'\n",
    )
    .unwrap();
    for (path, content) in files {
        let target = root.join(path);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(target, content).unwrap();
    }
}

fn git(root: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args(args)
        .current_dir(root)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?} failed");
}

fn init_git_commit(root: &Path) {
    git(root, &["init", "-q"]);
    git(root, &["add", "."]);
    git(
        root,
        &[
            "-c",
            "user.email=x@y",
            "-c",
            "user.name=x",
            "commit",
            "-qm",
            "init",
        ],
    );
}

#[test]
fn cached_baseline_compare_tracks_signature_sites_scope_and_tests() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("proj");
    write_project(
        &root,
        &[
            (
                "src/main.cj",
                "package compare\npublic func target(v: Int64): Unit {}\n",
            ),
            (
                "src/callers.cj",
                "package compare\npublic func callerA(): Unit { target(1) }\n",
            ),
            (
                "src/test_target.cj",
                "package compare\npublic func testTarget(): Unit { target(5) }\n",
            ),
            (
                "src/unrelated.cj",
                "package compare\npublic func unrelated(): Unit {}\n",
            ),
        ],
    );
    init_git_commit(&root);
    let mut client = Client::new(home.path());

    // 编辑前 impact：保存基线快照。
    let (before, err) = client.change_review(json!({
        "root": root, "language": "cangjie", "mode": "impact",
        "symbol": "target", "compact": true
    }));
    assert!(!err, "baseline impact failed: {before}");
    let baseline_fp = before["impactReport"]["snapshot"]["sourceFingerprint"]
        .as_str()
        .expect("baseline sourceFingerprint")
        .to_string();
    let before_confirmed = before["impactReport"]["impact"]["confirmed"]["total"]
        .as_u64()
        .expect("before confirmed total");
    assert_eq!(
        before["impactReport"]["tests"]["files"][0]["file"],
        "src/test_target.cj"
    );

    // 编辑：签名 arity 改变（symbolId #N 变化）、调用点位移/新增、测试文件替换、无关文件修改。
    std::fs::write(
        root.join("src/main.cj"),
        "package compare\npublic func target(v: Int64, extra: Int64): Unit {}\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/callers.cj"),
        "package compare\npublic func callerA(): Unit { target(1, 2) }\n// shifted\npublic func callerB(): Unit { target(2, 3) }\n",
    )
    .unwrap();
    std::fs::remove_file(root.join("src/test_target.cj")).unwrap();
    std::fs::write(
        root.join("src/test_extra.cj"),
        "package compare\npublic func testExtra(): Unit { target(7, 8) }\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/unrelated.cj"),
        "package compare\npublic func unrelated(): Unit { let x = 1 }\n",
    )
    .unwrap();

    let (after, err) = client.change_review(json!({
        "root": root, "language": "cangjie", "mode": "compare_impact",
        "symbol": "target", "compact": true
    }));
    assert!(!err, "compare_impact failed: {after}");
    assert_eq!(after["baseline"]["available"], true, "{after}");
    assert_eq!(after["baseline"]["source"], "cached_snapshot", "{after}");
    assert_eq!(
        after["baseline"]["identityMatch"], "canonical_signature_changed",
        "{after}"
    );
    assert_eq!(
        after["baseline"]["signature"], "(v: Int64): Unit",
        "baseline metadata keeps the pre-edit signature"
    );

    // bucketDelta：before/after/delta 与 impactReport 一致。
    let after_confirmed = after["impactReport"]["impact"]["confirmed"]["total"]
        .as_u64()
        .expect("after confirmed total");
    assert_eq!(after_confirmed, before_confirmed + 1, "{after}");
    assert_eq!(
        after["bucketDelta"]["before"]["confirmed"],
        before_confirmed
    );
    assert_eq!(after["bucketDelta"]["after"]["confirmed"], after_confirmed);
    assert_eq!(after["bucketDelta"]["delta"]["confirmed"], 1);

    // siteChanges：位移调用点 added/removed，未变调用点仍在 checklist 中。
    let changes = &after["siteChanges"];
    assert_eq!(changes["reviewChecklistOnly"], true, "{changes}");
    assert!(
        changes["added"]
            .as_array()
            .unwrap()
            .iter()
            .any(|site| site["file"] == "src/callers.cj" && site["line"] == 4),
        "{changes}"
    );
    assert!(
        changes["removed"]
            .as_array()
            .unwrap()
            .iter()
            .any(|site| site["file"] == "src/test_target.cj"),
        "{changes}"
    );
    assert!(
        changes["remainingForReview"]
            .as_array()
            .unwrap()
            .iter()
            .any(|site| site["file"] == "src/callers.cj" && site["line"] == 2),
        "{changes}"
    );
    assert!(!changes["remainingForReview"].as_array().unwrap().is_empty());

    // scopeDrift：无关文件属于预期外修改；目标/调用方/测试文件不误报。
    let drift = &after["scopeDrift"];
    assert_eq!(drift["actualChangedFilesBasis"], "git_status", "{drift}");
    assert_eq!(drift["unexpectedChangedFiles"], json!(["src/unrelated.cj"]));
    assert!(
        drift["predictedFiles"]
            .as_array()
            .unwrap()
            .iter()
            .any(|file| file == "src/callers.cj"),
        "{drift}"
    );

    // testDelta：测试文件替换。
    let tests = &after["testDelta"];
    assert_eq!(tests["before"], json!(["src/test_target.cj"]), "{tests}");
    assert_eq!(tests["after"], json!(["src/test_extra.cj"]), "{tests}");
    assert_eq!(tests["added"], json!(["src/test_extra.cj"]), "{tests}");
    assert_eq!(tests["removed"], json!(["src/test_target.cj"]), "{tests}");
    assert_eq!(after["gapDelta"]["newFfiGaps"], json!([]));

    // 显式 baselineFingerprint 命中同一条缓存基线。
    let (explicit, err) = client.change_review(json!({
        "root": root, "language": "cangjie", "mode": "compare_impact",
        "symbol": "target", "baselineFingerprint": baseline_fp, "compact": true
    }));
    assert!(!err, "explicit baselineFingerprint failed: {explicit}");
    assert_eq!(explicit["baseline"]["available"], true, "{explicit}");
    assert_eq!(explicit["baseline"]["source"], "cached_snapshot");
    assert_eq!(
        explicit["baseline"]["identityMatch"],
        "canonical_signature_changed"
    );
    assert_eq!(explicit["bucketDelta"], after["bucketDelta"]);

    // changed_symbols 也接受 compareToBaseline：变更符号行携带基线对比证据。
    let (changed, err) = client.change_review(json!({
        "root": root, "language": "cangjie", "mode": "changed_symbols",
        "diffMode": "working-tree", "compareToBaseline": true, "compact": true
    }));
    assert!(!err, "changed_symbols compare failed: {changed}");
    let rows = changed["changedSymbols"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let target_row = rows
        .iter()
        .find(|row| row["file"] == "src/main.cj")
        .unwrap_or_else(|| panic!("target row missing: {changed}"));
    assert_eq!(
        target_row["baselineComparison"]["baseline"]["available"], true,
        "{target_row}"
    );
    assert_eq!(
        target_row["baselineComparison"]["bucketDelta"]["before"]["confirmed"],
        before_confirmed
    );
}

#[cfg(all(
    feature = "tree-sitter-c",
    feature = "tree-sitter-cpp",
    feature = "tree-sitter-objc",
    feature = "tree-sitter-arkts"
))]
#[test]
fn gap_delta_surfaces_new_ffi_and_platform_gaps() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("ffi");
    write_project(
        &root,
        &[
            (
                "src/main.cj",
                "package compare\nforeign {\n    func cj_gap(value: Int32): Int32\n}\n@When[os == \"Windows\"]\npublic func plat_gap(v: Int64): Unit {}\n",
            ),
            ("native/api.h", "int32_t cj_gap(int32_t value);\n"),
            (
                "native/host.c",
                "int32_t cj_gap(int32_t value) { return value; }\n",
            ),
        ],
    );
    let mut client = Client::new(home.path());
    let (ffi_before, err) = client.change_review(json!({
        "root": root, "language": "cangjie", "mode": "impact",
        "symbol": "cj_gap", "compact": true
    }));
    assert!(!err, "ffi baseline failed: {ffi_before}");
    assert_eq!(
        ffi_before["impactReport"]["ffi"]["status"], "confirmed",
        "{ffi_before}"
    );
    let (plat_before, err) = client.change_review(json!({
        "root": root, "language": "cangjie", "mode": "impact",
        "symbol": "plat_gap","platform":"Windows", "compact": true
    }));
    assert!(!err, "platform baseline failed: {plat_before}");
    assert_eq!(plat_before["baseline"].is_null(), true);

    // FFI 签名冲突 -> ffiBindingIncomplete 新缺口。同步改一处 Cangjie 源文件，
    // 让分析快照刷新并重建 FFI 索引（否则 native 变化只会标记 snapshot stale）。
    std::fs::write(
        root.join("native/api.h"),
        "int32_t cj_gap(int64_t value);\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/main.cj"),
        "package compare\n// refreshed\nforeign {\n    func cj_gap(value: Int32): Int32\n}\n@When[os == \"Linux\"]\npublic func plat_gap(v: Int64): Unit {}\n",
    )
    .unwrap();

    let (ffi_after, err) = client.change_review(json!({
        "root": root, "language": "cangjie", "mode": "compare_impact",
        "symbol": "cj_gap", "compact": true
    }));
    assert!(!err, "ffi compare failed: {ffi_after}");
    assert_eq!(ffi_after["baseline"]["available"], true, "{ffi_after}");
    assert_eq!(
        ffi_after["impactReport"]["ffi"]["status"], "unverified",
        "{ffi_after}"
    );
    let new_ffi = ffi_after["gapDelta"]["newFfiGaps"].as_array().unwrap();
    assert!(
        new_ffi
            .iter()
            .any(|gap| gap == "ffiBindingIncomplete"
                || gap.as_str().unwrap_or("").starts_with("ffi")),
        "{ffi_after}"
    );

    // 不能把 Windows 缓存当作 Linux 证据，跨平台请求应明确降级。
    let (other, err) = client.change_review(json!({
        "root":root,"language":"cangjie","mode":"compare_impact",
        "symbol":"plat_gap","platform":"Linux","compact":true
    }));
    assert!(
        !err && other["baseline"]["available"] == false && other["gapDelta"].is_null(),
        "{other}"
    );
    // 同一 Windows 视图中，目标由 Windows-only 改为 Linux-only，产生真实平台缺口。
    let (plat_after, err) = client.change_review(json!({
        "root": root, "language": "cangjie", "mode": "compare_impact",
        "symbol": "plat_gap", "platform": "Windows", "compact": true
    }));
    assert!(!err, "platform compare failed: {plat_after}");
    assert_eq!(plat_after["baseline"]["available"], true, "{plat_after}");
    let new_platform = plat_after["gapDelta"]["newPlatformResiduals"]
        .as_array()
        .unwrap();
    assert!(
        new_platform
            .iter()
            .any(|gap| gap.as_str().unwrap_or("").contains("Platform")),
        "{plat_after}"
    );
}

#[test]
fn stateless_baseline_ref_reads_git_head_without_prior_cache() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("gitref");
    write_project(
        &root,
        &[
            (
                "src/main.cj",
                "package compare\npublic func target(v: Int64): Unit {}\n",
            ),
            (
                "src/callers.cj",
                "package compare\npublic func caller(): Unit { target(1) }\n",
            ),
        ],
    );
    init_git_commit(&root);
    std::fs::write(
        root.join("src/main.cj"),
        "package compare\npublic func target(v: Int64, extra: Int64): Unit {}\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/callers.cj"),
        "package compare\npublic func caller(): Unit { target(1, 2) }\n",
    )
    .unwrap();

    let mut client = Client::new(home.path());
    let (compared, err) = client.change_review(json!({
        "root": root, "language": "cangjie", "mode": "compare_impact",
        "symbol": "target", "baselineRef": "HEAD", "compact": false
    }));
    assert!(!err, "baselineRef compare failed: {compared}");
    assert_eq!(compared["baseline"]["available"], true, "{compared}");
    assert_eq!(compared["baseline"]["source"], "git_ref", "{compared}");
    assert_eq!(compared["baseline"]["baselineRef"], "HEAD");
    assert_eq!(
        compared["baseline"]["identityMatch"], "canonical_signature_changed",
        "{compared}"
    );
    assert_eq!(compared["bucketDelta"]["before"]["confirmed"], 1);
    assert_eq!(compared["bucketDelta"]["after"]["confirmed"], 1);
    assert!(compared["baseline"]["sourceFingerprint"].is_string());
    assert_eq!(compared["scopeDrift"]["unexpectedChangedFiles"], json!([]));

    // 同样支持在 mode=impact 上显式要求对比。
    let (impact_compare, err) = client.change_review(json!({
        "root": root, "language": "cangjie", "mode": "impact",
        "symbol": "target", "baselineRef": "HEAD", "compareToBaseline": true,
        "compact": true
    }));
    assert!(!err, "impact compare failed: {impact_compare}");
    assert_eq!(impact_compare["baseline"]["source"], "git_ref");
    assert_eq!(
        impact_compare["baseline"]["identityMatch"],
        "canonical_signature_changed"
    );
}

#[test]
fn missing_baseline_returns_unavailable_without_fabricated_deltas() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("nobase");
    write_project(
        &root,
        &[(
            "src/main.cj",
            "package compare\npublic func target(v: Int64): Unit {}\n",
        )],
    );
    let mut client = Client::new(home.path());
    let (result, err) = client.change_review(json!({
        "root": root, "language": "cangjie", "mode": "compare_impact",
        "symbol": "target", "compact": true
    }));
    assert!(!err, "missing baseline call failed: {result}");
    assert_eq!(result["baseline"]["available"], false, "{result}");
    assert_eq!(result["baseline"]["source"], "unavailable", "{result}");
    assert!(result["baseline"]["reason"].is_string(), "{result}");
    assert!(result.get("bucketDelta").is_none(), "{result}");
    assert!(result.get("siteChanges").is_none(), "{result}");
    assert!(result.get("gapDelta").is_none(), "{result}");
    assert!(result.get("scopeDrift").is_none(), "{result}");
    assert!(result.get("testDelta").is_none(), "{result}");
}

#[test]
fn derived_boundary_first_continuation_survives_eviction_and_restart() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("proj");
    write_project(
        &root,
        &[
            (
                "src/main.cj",
                r#"package compare
public class Target {
    public func push(v: Int64): Unit {}
}
public func makeTarget(): Target { return Target() }
public func caller0(): Unit { makeTarget().push(0) }
public func caller1(): Unit { makeTarget().push(1) }
public func caller2(): Unit { makeTarget().push(2) }
"#,
            ),
            (
                "src/sub/cjpm.toml",
                "[package]\nname='nested'\nversion='0.1.0'\nsrc-dir='.'\n",
            ),
            (
                "src/sub/other.cj",
                "package compare\npublic func nested(): Unit { makeTarget().push(3) }\n",
            ),
        ],
    );
    let mut client = Client::new(home.path());
    let (hits,_)=client.call("symbol",json!({"root":root,"language":"cangjie","mode":"search","query":"Target.push","compact":false}));
    let id = &hits["matches"][0]["id"];
    assert!(id.is_string(), "{hits}");
    let (first,err)=client.call("symbol",json!({"root":root,"language":"cangjie","mode":"callers","name":id,"unboundOnly":true,"page":0,"pageSize":1}));
    assert!(!err && first["nextCall"].is_object(), "{first}");
    let (clear, err) = client.call(
        "cache",
        json!({"root":root,"language":"cangjie","mode":"clear","layer":"memory"}),
    );
    assert!(!err, "{clear}");
    // 第一次续页就应成功，不能依靠失败后的重试预热缓存。
    let cold = tempfile::tempdir().unwrap();
    for c in [&mut client, &mut Client::new(cold.path())] {
        let (page, err) = c.call("symbol", first["nextCall"].clone());
        assert!(
            !err && page["page"] == 1 && page["total"] == first["total"],
            "{page}"
        );
    }
}

#[test]
fn scoped_git_comparison_ignores_display_page_and_excluded_caller() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("proj");
    write_project(
        &root,
        &[
            (
                "src/main.cj",
                "package compare\npublic func target(v: Int64): Unit {}\n",
            ),
            (
                "src/a.cj",
                "package compare\npublic func caller(): Unit { target(1) }\n",
            ),
            (
                "src/test_a.cj",
                "package compare\npublic func testA(): Unit { target(1) }\n",
            ),
            (
                "src/test_b.cj",
                "package compare\npublic func testB(): Unit { target(1) }\n",
            ),
        ],
    );
    init_git_commit(&root);
    let mut client = Client::new(home.path());
    let (response,err)=client.change_review(json!({"root":root,"language":"cangjie","mode":"compare_impact","symbol":"target","baselineRef":"HEAD","sourceBoundaryExcludedPrefixes":["src/a.cj"],"testsPageSize":1,"testsPage":1}));
    assert!(!err, "{response}");
    assert_eq!(response["bucketDelta"]["delta"]["confirmed"], 0);
    assert_eq!(response["testDelta"]["partial"], false);
    assert_eq!(
        response["testDelta"]["after"],
        json!(["src/test_a.cj", "src/test_b.cj"])
    );
}

#[cfg(all(
    feature = "tree-sitter-c",
    feature = "tree-sitter-cpp",
    feature = "tree-sitter-objc",
    feature = "tree-sitter-arkts"
))]
#[test]
fn native_only_revert_and_shadowed_cpp_calls() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("export");
    let direct = "extern \"C\" int32_t cj_push(int32_t x);\nint32_t host(){return cj_push(7);}\n";
    write_project(
        &root,
        &[
            (
                "src/main.cj",
                "package compare\n@C\npublic func cj_push(value: Int32): Int32 { return value }\n",
            ),
            ("native/api.h", "int32_t cj_push(int32_t value);\n"),
            ("native/host.cpp", direct),
        ],
    );
    let mut client = Client::new(home.path());
    let mut args = json!({"root":root,"language":"cangjie","mode":"impact","symbol":"cj_push","compact":false});
    let (first, err) = client.change_review(args.clone());
    assert!(
        !err && first["callEvidence"]["ffi"]["status"] == "confirmed",
        "{first}"
    );
    let shadow = r#"extern "C" int32_t cj_push(int32_t x);
int32_t host(int32_t (*cb)(int32_t)) {
    auto k = [cj_push = cb]() { return cj_push(2); };
    return k() + sizeof(cj_push(7));
}
"#;
    std::fs::write(root.join("native/host.cpp"), shadow).unwrap();
    let (second, err) = client.change_review(args.clone());
    assert!(
        !err && second["callEvidence"]["ffi"]["status"] != "confirmed",
        "{second}"
    );
    // 冷启动必须独立识别遮蔽，不能只靠热缓存过期拒绝确认。
    let other = tempfile::tempdir().unwrap();
    let (cold, err) = Client::new(other.path()).change_review(args.clone());
    let ffi = &cold["callEvidence"]["ffi"];
    assert!(!err && ffi["status"] == "unverified", "{ffi}");
    let sites = ffi["bindings"][0]["nativeCallers"].as_array().unwrap();
    assert_eq!(sites.len(), 1);
    assert_eq!(sites[0]["role"], "indirect");
    std::fs::write(root.join("native/host.cpp"), direct).unwrap();
    args["mode"] = json!("compare_impact");
    let (last, err) = client.change_review(args);
    assert!(
        !err && last["gapDelta"]["resolvedGaps"]
            .as_array()
            .unwrap()
            .contains(&json!("ffiBindingIncomplete")),
        "{last}"
    );
}

#[cfg(all(
    feature = "tree-sitter-c",
    feature = "tree-sitter-cpp",
    feature = "tree-sitter-objc",
    feature = "tree-sitter-arkts"
))]
mod native_regressions {
    use super::*;

    const EXPORT: &str =
        "package compare\n@C\npublic func cj_push(value: Int32): Int32 { return value }\n";
    const HEADER: &str = "int32_t cj_push(int32_t value);\n";
    const HOST: &str = "#include \"api.h\"\nint32_t host(void){return cj_push(7);}\n";

    fn project(root: &Path, host: &str) -> Value {
        write_project(
            root,
            &[
                ("src/main.cj", EXPORT),
                ("native/api.h", HEADER),
                ("native/host.c", host),
            ],
        );
        json!({"root":root,"language":"cangjie","mode":"impact","symbol":"cj_push","compact":false})
    }

    #[test]
    fn truncated_nodes_cannot_prove_unique_binding() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("limited");
        let args = project(&root, HOST);
        std::fs::write(root.join("src/zz.cj"), EXPORT.replace("cj_push", "other")).unwrap();
        let (out, err) = Client::with_node_limit(home.path(), Some(1)).change_review(args);
        let ffi = &out["callEvidence"]["ffi"];
        assert!(!err && ffi["status"] == "unverified", "{out}");
        assert_eq!(ffi["scan"]["ffiNodesPrepared"], 1);
        assert_eq!(ffi["scan"]["ffiNodesTotal"], 2);
        assert_eq!(ffi["bindings"][0]["status"], "unverified");
        assert!(!ffi["bindings"][0]["basis"]
            .as_array()
            .unwrap()
            .contains(&json!("unique_binding")));
    }

    #[test]
    fn renamed_local_extern_rejected_by_both_entry_points() {
        for host in [
            r#"int32_t host(void){extern int32_t cj_push(int32_t) __asm__("different");return cj_push(7);}"#,
            "int32_t host(void){\n#pragma redefine_extname cj_push different\nextern int32_t cj_push(int32_t);return cj_push(7);}",
        ] {
            let home = tempfile::tempdir().unwrap();
            let root = home.path().join("renamed");
            let args = project(&root, host);
            let manifest = json!({"project":".","files":["native/api.h","native/host.c"],"bindings":[{
                "name":"cj_push","marker":"@C","header":"native/api.h","definition":"src/main.cj","signature":"i32(i32)"
            }]});
            std::fs::write(root.join("bindings.json"), manifest.to_string()).unwrap();
            let mut client = Client::new(home.path());
            let (out, err) = client.change_review(args);
            assert!(
                !err && out["callEvidence"]["ffi"]["status"] == "unverified",
                "{out}"
            );
            let (out, err) = client.call(
                "symbol",
                json!({"root":root,"language":"cangjie","mode":"evidence","name":"cj_push"}),
            );
            assert!(!err && out["status"] == "unknown", "{out}");
        }
    }

    #[test]
    fn invalid_owner_and_cr_guard_conflict_block_both_entry_points() {
        for invalid_owner in [true, false] {
            let home = tempfile::tempdir().unwrap();
            let root = home.path().join("manifest");
            let args = project(&root, HOST);
            let mut manifest = json!({
                "project":".", "files":["native/api.h","native/host.c"],
                "bindings":[{"name":"cj_push","marker":"@C","header":"native/api.h",
                    "definition":"src/main.cj","signature":"i32(i32)"}]
            });
            if invalid_owner {
                manifest["bindings"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"name":null,"externalName":"cj_push"}));
            } else {
                std::fs::write(root.join("native/other.h"), "#pragma once\r#define API_H\n")
                    .unwrap();
                std::fs::write(
                    root.join("native/api.h"),
                    format!("#include \"other.h\"\n#ifndef API_H\n#define API_H\n{HEADER}#endif\n"),
                )
                .unwrap();
                manifest["files"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!("native/other.h"));
            }
            std::fs::write(root.join("bindings.json"), manifest.to_string()).unwrap();
            let mut client = Client::new(home.path());
            let (out, err) = client.change_review(args);
            assert!(
                !err && out["callEvidence"]["ffi"]["status"] == "unverified",
                "{out}"
            );
            let (out, err) = client.call(
                "symbol",
                json!({"root":root,"language":"cangjie","mode":"evidence","name":"cj_push"}),
            );
            assert!(!err && out["status"] == "unknown", "{out}");
        }
    }

    #[test]
    fn scoped_native_callers_do_not_leak_across_queries() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("scope");
        let mut args = project(&root, HOST);
        let mut client = Client::new(home.path());
        args["sourceBoundaryExcludedPrefixes"] = json!(["native/host.c", "src/run"]);
        let (first, err) = client.change_review(args.clone());
        assert!(
            !err && first["callEvidence"]["ffi"]["bindings"][0]["nativeCallers"] == json!([]),
            "{first}"
        );
        args["mode"] = json!("compare_impact");
        args["baselineFingerprint"] =
            first["impactReport"]["snapshot"]["sourceFingerprint"].clone();
        args["sourceBoundaryExcludedPrefixes"] =
            json!(["src/run/test.cj", "native/host.c", "src/run"]);
        let (out, err) = client.change_review(args);
        assert!(!err && out["baseline"]["available"] == true, "{out}");
        assert!(!out["scopeDrift"]["predictedFiles"]
            .as_array()
            .unwrap()
            .contains(&json!("native/host.c")));
        let (full, err) = client.change_review(json!({"root":root,"language":"cangjie","mode":"impact","symbol":"cj_push","compact":false}));
        assert!(
            !err && full["callEvidence"]["ffi"]["bindings"][0]["nativeCallers"][0]["file"]
                == "native/host.c",
            "{full}"
        );
    }

    #[test]
    fn revisited_native_state_is_the_latest_prior_version() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("versions");
        let mut args = project(&root, HOST);
        init_git_commit(&root);
        args["diffMode"] = json!("staged");
        let mut client = Client::new(home.path());
        let mut first_fp = Value::Null;
        for (i, arg) in ["7", "7,8", "7", "9"].iter().enumerate() {
            std::fs::write(root.join("native/host.c"), HOST.replace("7", arg)).unwrap();
            git(&root, &["add", "native/host.c"]);
            if i == 2 {
                // 用独立项目填满 64 个槽位，重访首版后插入新版本应淘汰第二版。
                let filler = home.path().join("filler");
                let functions = (0..62)
                    .map(|n| format!("public func filler{n}(): Unit {{}}"))
                    .collect::<Vec<_>>()
                    .join("\n");
                write_project(
                    &filler,
                    &[("src/main.cj", &format!("package compare\n{functions}\n"))],
                );
                for n in 0..62 {
                    let (result, err) = client.change_review(json!({"root":filler,"language":"cangjie","mode":"impact","symbol":format!("filler{n}")}));
                    assert!(
                        !err && result["impactReport"]["snapshot"]["sourceFingerprint"].is_string(),
                        "{result}"
                    );
                }
            }
            if i == 3 {
                args["mode"] = json!("compare_impact");
            }
            let (out, err) = client.change_review(args.clone());
            assert!(!err, "{out}");
            assert_eq!(
                out["callEvidence"]["ffi"]["status"],
                if i == 1 { "unverified" } else { "confirmed" },
                "{out}"
            );
            if i == 0 {
                first_fp = out["impactReport"]["snapshot"]["sourceFingerprint"].clone();
            }
            if i == 3 {
                assert_eq!(out["gapDelta"]["resolvedGaps"], json!([]));
                assert!(first_fp.is_string());
                for explicit in [false, true] {
                    if explicit {
                        args["baselineFingerprint"] = first_fp.clone();
                    }
                    let (again, err) = client.change_review(args.clone());
                    assert!(!err && again["gapDelta"] == out["gapDelta"], "{again}");
                }
            }
        }
    }
}

#[test]
fn changed_pages_reject_interleaved_baseline_and_index_changes() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("reviews");
    let initial = "package compare\npublic func first(): Int64 { return 1 }\npublic func second(): Int64 { return 1 }\n";
    write_project(&root, &[("src/main.cj", initial)]);
    init_git_commit(&root);
    std::fs::write(
        root.join("src/main.cj"),
        initial.replace("return 1", "return 2"),
    )
    .unwrap();
    let mut client = Client::new(home.path());
    let args = json!({"root":root,"language":"cangjie","mode":"changed_symbols","diffMode":"unstaged","compact":false,"page":0,"pageSize":1,"compareToBaseline":true});
    let mut scoped = args.clone();
    scoped["sourceBoundaryExcludedPrefixes"] = json!(["src/main.cj"]);
    let (empty, err) = client.change_review(scoped);
    assert!(
        !err && empty["summary"]["unknownHunkCount"] == 0 && empty["summary"]["riskLevel"] == "LOW",
        "{empty}"
    );
    for stage in [false, true] {
        let (page, err) = client.change_review(args.clone());
        assert!(!err && page["nextCall"].is_object(), "{page}");
        let (second, err) = client.change_review(page["nextCall"].clone());
        assert!(!err && second["page"] == 1, "{second}");
        if stage {
            git(&root, &["add", "src/main.cj"]);
        } else {
            let (impact, err) = client.change_review(json!({"root":root,"language":"cangjie","mode":"impact","symbol":second["changedSymbols"][0]["id"]}));
            assert!(!err, "{impact}");
        }
        let (stale, _) = client.change_review(page["nextCall"].clone());
        assert_eq!(stale["error"], "stale_cursor", "{stale}");
    }
}
