//! 有界 typedef 别名展开端到端 FFI 证据回归（经 MCP `change_review` 入口）。
//! 覆盖标量/指针 typedef 展开确认、未标定宽 C enum 诊断、非清单 include typedef 头新鲜度。
#![cfg(all(
    feature = "tree-sitter-cangjie",
    feature = "tree-sitter-c",
    feature = "tree-sitter-cpp",
    feature = "tree-sitter-objc",
    feature = "tree-sitter-arkts"
))]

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
        Self::new_with_env(home, &[])
    }

    fn new_with_env(home: &Path, extra_env: &[(&str, &str)]) -> Self {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_codelattice"));
        cmd.arg("mcp")
            .env("HOME", home)
            .env("CODELATTICE_CACHE_DIR", home.join("cache"))
            .env("CODELATTICE_MCP_DAILY", "1")
            .env_remove("CODELATTICE_MCP_TOOLSET");
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        cmd.stdin(Stdio::piped())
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
            json!({"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"ffi-typedef-test","version":"1"}}),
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

    fn impact_ffi(&mut self, root: &Path, symbol: &str) -> Value {
        let resp = self.rpc(
            "tools/call",
            json!({
                "name": "codelattice_change_review",
                "arguments": {
                    "root": root, "language": "cangjie", "mode": "impact",
                    "symbol": symbol, "compact": true
                }
            }),
        );
        let text = resp["content"][0]["text"]
            .as_str()
            .unwrap_or("")
            .to_string();
        let parsed: Value = serde_json::from_str(&text).expect("valid json text from mcp");
        let inner = parsed
            .get("result")
            .filter(|v| v.is_object())
            .cloned()
            .unwrap_or(parsed);
        assert!(
            inner["impactReport"]["ffi"].is_object(),
            "no impactReport.ffi in response: {inner:#}"
        );
        inner["impactReport"]["ffi"].clone()
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn write_file(root: &Path, rel: &str, content: &str) {
    let p = root.join(rel);
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(p, content).unwrap();
}

#[test]
fn mcp_impact_confirms_scalar_pointer_typedefs_and_tracks_included_header_staleness() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("proj_handle");
    write_file(
        &root,
        "cjpm.toml",
        "[package]\nname='demo'\nversion='0.1.0'\nsrc-dir='src'\n",
    );
    write_file(
        &root,
        "src/main.cj",
        "package demo\nforeign {\n    func cj_make(seed: UInt64, outH: CPointer<UInt64>): UInt64\n}\n",
    );
    // types.h 不在 bindings.json files 中，仅经 `#include "types.h"` 引入。
    write_file(
        &root,
        "native/types.h",
        "#ifndef E2E_TYPES_H\n#define E2E_TYPES_H\ntypedef uint64_t Handle;\n#endif\n",
    );
    write_file(
        &root,
        "native/api.h",
        "#include \"types.h\"\nuint64_t cj_make(Handle seed, Handle *outH);\n",
    );
    write_file(
        &root,
        "native/host.c",
        "#include \"api.h\"\nuint64_t cj_make(Handle seed, Handle *outH) { *outH = seed; return seed; }\n",
    );
    write_file(
        &root,
        "bindings.json",
        &json!({
            "project": ".",
            "files": ["native/api.h", "native/host.c"],
            "bindings": [{
                "name": "cj_make", "externalName": "cj_make", "marker": "foreign",
                "header": "native/api.h", "definition": "native/host.c"
            }]
        })
        .to_string(),
    );

    let mut client = Client::new(home.path());
    let ffi = client.impact_ffi(&root, "cj_make");
    assert_eq!(
        ffi["status"], "confirmed",
        "impact ffi must confirm: {ffi:#}"
    );
    assert_eq!(ffi["bindings"][0]["signature"], "u64(u64,ptr(u64))");

    // 修改未列入 manifest 的 typedef 头：MCP 新查询冷重建后绝不误确认旧 ABI。
    write_file(
        &root,
        "native/types.h",
        "#ifndef E2E_TYPES_H\n#define E2E_TYPES_H\ntypedef uint32_t Handle;\n#endif\n",
    );
    std::fs::create_dir_all(home.path().join("home2")).unwrap();
    let mut fresh_client = Client::new(&home.path().join("home2"));
    let after = fresh_client.impact_ffi(&root, "cj_make");
    assert_ne!(
        after["status"], "confirmed",
        "changed typedef header must not confirm: {after:#}"
    );
}

#[test]
fn mcp_impact_surfaces_unscoped_c_enum_abi_unknown_reason() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("proj_enum");
    write_file(
        &root,
        "cjpm.toml",
        "[package]\nname='demo'\nversion='0.1.0'\nsrc-dir='src'\n",
    );
    write_file(
        &root,
        "src/main.cj",
        "package demo\nforeign {\n    func cj_status(s: Int32): Int32\n}\n",
    );
    write_file(
        &root,
        "native/api.h",
        "typedef enum { ST_OK = 0, ST_ERR = 1 } Status;\nStatus cj_status(Status s);\n",
    );
    write_file(
        &root,
        "native/host.c",
        "#include \"api.h\"\nStatus cj_status(Status s) { return s; }\n",
    );
    write_file(
        &root,
        "bindings.json",
        &json!({
            "project": ".",
            "files": ["native/api.h", "native/host.c"],
            "bindings": [{
                "name": "cj_status", "externalName": "cj_status", "marker": "foreign",
                "header": "native/api.h", "definition": "native/host.c"
            }]
        })
        .to_string(),
    );

    let mut client = Client::new(home.path());
    let ffi = client.impact_ffi(&root, "cj_status");
    assert_eq!(
        ffi["status"], "unverified",
        "unscoped enum must stay unverified: {ffi:#}"
    );
    let reason = ffi["bindings"][0]["reason"].as_str().unwrap_or("");
    assert!(
        reason.contains("c_enum_underlying_type_abi_unknown"),
        "expected c_enum_underlying_type_abi_unknown reason, got: {reason}"
    );
}

#[test]
fn mcp_warm_process_same_session_tracks_transitive_zero_space_include_mutations() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("proj_warm_chain");
    write_file(
        &root,
        "cjpm.toml",
        "[package]\nname='demo'\nversion='0.1.0'\nsrc-dir='src'\n",
    );
    write_file(
        &root,
        "src/main.cj",
        "package demo\nforeign {\n    func cj_make(seed: UInt64): UInt64\n}\n",
    );
    write_file(&root, "native/types.h", "typedef uint64_t Handle;\n");
    // 原始字符串中的注释起始符不能吞掉零空白 include，types.h 未列入清单。
    write_file(
        &root,
        "native/mid.hpp",
        r#"const char *s=R"( " /* )";
#include"types.h"
"#,
    );
    write_file(
        &root,
        "native/api.h",
        "#include \"mid.hpp\"\nHandle cj_make(Handle h);\n",
    );
    write_file(
        &root,
        "native/host.c",
        "#include \"api.h\"\nHandle cj_make(Handle h) { return h; }\n",
    );
    write_file(
        &root,
        "bindings.json",
        &json!({
            "project": ".",
            "files": ["native/api.h", "native/host.c"],
            "bindings": [{
                "name": "cj_make", "externalName": "cj_make", "marker": "foreign",
                "header": "native/api.h", "definition": "native/host.c"
            }]
        })
        .to_string(),
    );

    // 同一 MCP server 进程反复查询（warm 内存缓存路径）。
    let mut client = Client::new(home.path());
    let initial = client.impact_ffi(&root, "cj_make");
    assert_eq!(
        initial["status"], "confirmed",
        "initial warm baseline: {initial:#}"
    );

    // 1) 编辑未列入 manifest 的传递 typedef 头 -> 不得继续 confirmed。
    write_file(&root, "native/types.h", "typedef uint32_t Handle;\n");
    let after_edit = client.impact_ffi(&root, "cj_make");
    assert_ne!(
        after_edit["status"], "confirmed",
        "warm edit must not confirm old ABI: {after_edit:#}"
    );
    assert!(matches!(
        after_edit["status"].as_str(),
        Some("stale" | "unverified")
    ));

    // 恢复原始内容 -> 内容寻址 stamp 恢复一致后允许确认。
    write_file(&root, "native/types.h", "typedef uint64_t Handle;\n");
    assert_eq!(
        client.impact_ffi(&root, "cj_make")["status"],
        "confirmed",
        "restore original content should confirm again"
    );

    // 2) 删除依赖头 -> 不得继续 confirmed。
    std::fs::remove_file(root.join("native/types.h")).unwrap();
    let after_delete = client.impact_ffi(&root, "cj_make");
    assert_ne!(
        after_delete["status"], "confirmed",
        "warm delete must not confirm: {after_delete:#}"
    );

    // 重新创建 -> 可恢复确认。
    write_file(&root, "native/types.h", "typedef uint64_t Handle;\n");
    assert_eq!(
        client.impact_ffi(&root, "cj_make")["status"],
        "confirmed",
        "recreate original content should confirm again"
    );

    // 3) 构建时尚不存在的候选头之后被创建：候选路径已入 stamp，旧快照标记 stale（绝不静默忽略创建）。
    let root_missing = home.path().join("proj_warm_missing_create");
    write_file(
        &root_missing,
        "cjpm.toml",
        "[package]\nname='demo'\nversion='0.1.0'\nsrc-dir='src'\n",
    );
    write_file(
        &root_missing,
        "src/main.cj",
        "package demo\nforeign {\n    func cj_make(seed: UInt64): UInt64\n}\n",
    );
    write_file(&root_missing, "native/mid.h", "#include\"types.h\"\n");
    write_file(
        &root_missing,
        "native/api.h",
        "#include \"mid.h\"\ntypedef uint64_t Handle;\nHandle cj_make(Handle h);\n",
    );
    write_file(
        &root_missing,
        "native/host.c",
        "#include \"api.h\"\nHandle cj_make(Handle h) { return h; }\n",
    );
    write_file(
        &root_missing,
        "bindings.json",
        &json!({
            "project": ".",
            "files": ["native/api.h", "native/host.c"],
            "bindings": [{
                "name": "cj_make", "externalName": "cj_make", "marker": "foreign",
                "header": "native/api.h", "definition": "native/host.c"
            }]
        })
        .to_string(),
    );
    assert_eq!(
        client.impact_ffi(&root_missing, "cj_make")["status"],
        "confirmed"
    );
    write_file(
        &root_missing,
        "native/types.h",
        "/* candidate header now created */\n",
    );
    let after_create = client.impact_ffi(&root_missing, "cj_make");
    assert_ne!(
        after_create["status"], "confirmed",
        "creation of missing included header must invalidate stale warm snapshot: {after_create:#}"
    );

    // 4) 256 个更早依赖头触发新鲜度闭包预算：同进程 warm 查询在编辑前后都不得确认。
    let root_many = home.path().join("proj_warm_many_files");
    write_file(
        &root_many,
        "cjpm.toml",
        "[package]\nname='demo'\nversion='0.1.0'\nsrc-dir='src'\n",
    );
    write_file(
        &root_many,
        "src/main.cj",
        "package demo\nforeign {\n    func cj_make(seed: UInt64): UInt64\n}\n",
    );
    write_file(&root_many, "native/types.h", "typedef uint64_t Handle;\n");
    let mut incs = String::new();
    for i in 0..270 {
        write_file(
            &root_many,
            &format!("native/f{i}.h"),
            &format!("typedef uint8_t F{i};\n"),
        );
        incs.push_str(&format!("#include \"f{i}.h\"\n"));
    }
    incs.push_str("#include\"types.h\"\nHandle cj_make(Handle h);\n");
    write_file(&root_many, "native/api.h", &incs);
    write_file(
        &root_many,
        "native/host.c",
        "#include \"api.h\"\nHandle cj_make(Handle h) { return h; }\n",
    );
    write_file(
        &root_many,
        "bindings.json",
        &json!({
            "project": ".",
            "files": ["native/api.h", "native/host.c"],
            "bindings": [{
                "name": "cj_make", "externalName": "cj_make", "marker": "foreign",
                "header": "native/api.h", "definition": "native/host.c"
            }]
        })
        .to_string(),
    );
    let many_before = client.impact_ffi(&root_many, "cj_make");
    assert_ne!(
        many_before["status"], "confirmed",
        "256+ deps must block confirmation: {many_before:#}"
    );
    write_file(
        &root_many,
        "native/types.h",
        "typedef uint64_t Handle;\ntypedef uint16_t ExtraT;\n",
    );
    let many_after = client.impact_ffi(&root_many, "cj_make");
    assert_ne!(
        many_after["status"], "confirmed",
        "256+ deps edit must also block confirmation: {many_after:#}"
    );
}

#[test]
fn mcp_warm_process_stamp_byte_budget_blocks_confirmation() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("proj_stamp_bytes");
    write_file(
        &root,
        "cjpm.toml",
        "[package]\nname='demo'\nversion='0.1.0'\nsrc-dir='src'\n",
    );
    write_file(
        &root,
        "src/main.cj",
        "package demo\nforeign {\n    func cj_make(seed: UInt64): UInt64\n}\n",
    );
    // types.h 约 10KB 注释填充（低于 typedef 8 MiB 读取上限，但超出 8192 字节 stamp 预算剩余额度）。
    let pad = "/* padding */ ".repeat(800);
    write_file(
        &root,
        "native/types.h",
        &format!(
            "#ifndef SB_TYPES_H\n#define SB_TYPES_H\ntypedef uint64_t Handle;\n{pad}\n#endif\n"
        ),
    );
    write_file(&root, "native/mid.h", "#include\"types.h\"\n");
    write_file(
        &root,
        "native/api.h",
        "#include \"mid.h\"\nHandle cj_make(Handle h);\n",
    );
    write_file(
        &root,
        "native/host.c",
        "#include \"api.h\"\nHandle cj_make(Handle h) { return h; }\n",
    );
    write_file(
        &root,
        "bindings.json",
        &json!({
            "project": ".",
            "files": ["native/api.h", "native/host.c"],
            "bindings": [{
                "name": "cj_make", "externalName": "cj_make", "marker": "foreign",
                "header": "native/api.h", "definition": "native/host.c"
            }]
        })
        .to_string(),
    );

    // 对照：无预算限制时正常确认（证明下面的拦截来自 stamp 预算而非 typedef 解析失败）。
    {
        let mut control = Client::new(&home.path().join("home_control"));
        let ok = control.impact_ffi(&root, "cj_make");
        assert_eq!(
            ok["status"], "confirmed",
            "control without byte limit confirms: {ok:#}"
        );
    }

    // 受限 MCP 进程：CODELATTICE_FFI_MAX_TOTAL_BYTES 仅作用于该子进程环境。
    let mut limited_client = Client::new_with_env(
        &home.path().join("home_limited"),
        &[("CODELATTICE_FFI_MAX_TOTAL_BYTES", "8192")],
    );
    let before = limited_client.impact_ffi(&root, "cj_make");
    assert_ne!(
        before["status"], "confirmed",
        "stamp byte budget limit must block confirmation: {before:#}"
    );
    assert_eq!(before["bindings"][0]["status"], "unverified", "{before:#}");

    // 编辑同一超限依赖头：warm 查询依旧不得确认。
    write_file(
        &root,
        "native/types.h",
        &format!("#ifndef SB_TYPES_H\n#define SB_TYPES_H\ntypedef uint64_t Handle;\n{pad}{pad}\n#endif\n"),
    );
    let after = limited_client.impact_ffi(&root, "cj_make");
    assert_ne!(
        after["status"], "confirmed",
        "warm edit under stamp byte budget must not confirm: {after:#}"
    );
}

#[test]
fn mcp_impact_rework_counterexamples_and_clang_equivalent_positives() {
    let home = tempfile::tempdir().unwrap();
    let mut client = Client::new(home.path());

    // 负面用例组：与 Cangjie 签名看似匹配、Clang 下 ABI/类型却不同的声明全部必须 unverified。
    // (目录名, types.h 内容, api.h 声明, host.c 定义, Cangjie 参数类型)
    let neg_cases = [
        (
            "m1_macro_from_unlisted_header",
            "typedef int32_t *P;\n#define PP *x\n",
            "void cj_op(P PP);\n",
            "void cj_op(P PP) {}\n",
            "CPointer<Int32>",
        ),
        (
            "m2_local_enum_shadows_int32_t",
            "typedef enum {A} int32_t;\ntypedef int32_t T;\n",
            "void cj_op(T x);\n",
            "void cj_op(T x) {}\n",
            "Int32",
        ),
        (
            "m2_struct_shadows_uint64_t",
            "typedef struct { uint64_t v; } uint64_t;\n",
            "void cj_op(uint64_t v);\n",
            "void cj_op(uint64_t v) {}\n",
            "UInt64",
        ),
        (
            "m7_conflicting_enum_tags",
            "typedef enum A : int32_t {X} T;\ntypedef enum B : int32_t {Y} T;\n",
            "void cj_op(T x);\n",
            "void cj_op(T x) {}\n",
            "Int32",
        ),
        (
            "m8_enum_tag_form",
            "typedef enum Tag {A} T;\n",
            "void cj_op(enum Tag x);\n",
            "void cj_op(enum Tag x) {}\n",
            "Int32",
        ),
        (
            "m8_inline_comment_form",
            "typedef enum Tag {A} T;\n",
            "void cj_op(T /*value*/ x);\n",
            "void cj_op(T x) {}\n",
            "Int32",
        ),
    ];
    for (proj, types_body, decl, def, cj_ty) in neg_cases {
        let root = home.path().join(proj);
        write_file(
            &root,
            "cjpm.toml",
            "[package]\nname='demo'\nversion='0.1.0'\nsrc-dir='src'\n",
        );
        write_file(
            &root,
            "src/main.cj",
            &format!("package demo\nforeign {{\n    func cj_op(x: {cj_ty}): Unit\n}}\n"),
        );
        write_file(&root, "native/types.h", types_body);
        write_file(
            &root,
            "native/api.h",
            &format!("#include \"types.h\"\n{decl}"),
        );
        write_file(
            &root,
            "native/host.c",
            &format!("#include \"api.h\"\n{def}"),
        );
        write_file(
            &root,
            "bindings.json",
            &json!({
                "project": ".",
                "files": ["native/api.h", "native/host.c"],
                "bindings": [{
                    "name": "cj_op", "externalName": "cj_op", "marker": "foreign",
                    "header": "native/api.h", "definition": "native/host.c"
                }]
            })
            .to_string(),
        );
        let ffi = client.impact_ffi(&root, "cj_op");
        assert_eq!(
            ffi["status"], "unverified",
            "case {proj} must be unverified: {ffi:#}"
        );
        if proj.starts_with("m8_") {
            let reason = ffi["bindings"][0]["reason"].as_str().unwrap_or("");
            assert!(
                reason.contains("c_enum_underlying_type_abi_unknown"),
                "case {proj} reason must keep c_enum_underlying_type_abi_unknown: {reason}"
            );
        }
    }

    // #3 `/* feature */ #if 0` 内 inactive 匿名 enum 不覆盖 #else 普通 enum T。
    {
        let root = home.path().join("m3_if0_feature");
        write_file(
            &root,
            "cjpm.toml",
            "[package]\nname='demo'\nversion='0.1.0'\nsrc-dir='src'\n",
        );
        write_file(
            &root,
            "src/main.cj",
            "package demo\nforeign {\n    func cj_op(x: Int32): Unit\n}\n",
        );
        write_file(&root, "native/plain.h", "typedef enum {A=0} T;\n");
        write_file(
            &root,
            "native/api.h",
            "/* feature */ #if 0\ntypedef enum : int32_t {A=0} T;\n#else\n#include \"plain.h\"\n#endif\nvoid cj_op(T x);\n",
        );
        write_file(
            &root,
            "native/host.c",
            "#include \"api.h\"\nvoid cj_op(T x) {}\n",
        );
        write_file(
            &root,
            "bindings.json",
            &json!({
                "project": ".",
                "files": ["native/api.h", "native/host.c"],
                "bindings": [{
                    "name": "cj_op", "externalName": "cj_op", "marker": "foreign",
                    "header": "native/api.h", "definition": "native/host.c"
                }]
            })
            .to_string(),
        );
        let ffi = client.impact_ffi(&root, "cj_op");
        assert_eq!(
            ffi["status"], "unverified",
            "#3 must not confirm i32: {ffi:#}"
        );
    }

    // #4 正向：FOO_H 已定义，Clang 选择 uint64_t， FFI 也必须确认 u64 而非 leaf 的 i32。
    {
        let root = home.path().join("m4_clang_u64");
        write_file(
            &root,
            "cjpm.toml",
            "[package]\nname='demo'\nversion='0.1.0'\nsrc-dir='src'\n",
        );
        write_file(
            &root,
            "src/main.cj",
            "package demo\nforeign {\n    func cj_op(x: UInt64): UInt64\n}\n",
        );
        write_file(&root, "native/leaf.h", "typedef int32_t T;\n");
        write_file(&root, "native/u64_defs.h", "typedef uint64_t T;\n");
        write_file(
            &root,
            "native/wrap.h",
            "#ifndef FOO_H\n#define FOO_H\n#include \"leaf.h\"\n#endif\n",
        );
        write_file(
            &root,
            "native/api.h",
            "#define FOO_H\n#ifdef FOO_H\n#include \"u64_defs.h\"\n#endif\n#include \"wrap.h\"\nT cj_op(T x);\n",
        );
        write_file(
            &root,
            "native/host.c",
            "#include \"api.h\"\nT cj_op(T x) { return x; }\n",
        );
        write_file(
            &root,
            "bindings.json",
            &json!({
                "project": ".",
                "files": ["native/api.h", "native/host.c"],
                "bindings": [{
                    "name": "cj_op", "externalName": "cj_op", "marker": "foreign",
                    "header": "native/api.h", "definition": "native/host.c"
                }]
            })
            .to_string(),
        );
        let ffi = client.impact_ffi(&root, "cj_op");
        assert_eq!(
            ffi["status"], "confirmed",
            "#4 Clang u64 must confirm: {ffi:#}"
        );
        assert_eq!(ffi["bindings"][0]["signature"], "u64(u64)");
    }

    // #6 正向：via.h -> actual/entry.h 符号链接，Clang 取 via.h 同级 types.h (u64)，确认 u64 而非 i32。
    #[cfg(unix)]
    {
        let root = home.path().join("m6_symlink_logical");
        write_file(
            &root,
            "cjpm.toml",
            "[package]\nname='demo'\nversion='0.1.0'\nsrc-dir='src'\n",
        );
        write_file(
            &root,
            "src/main.cj",
            "package demo\nforeign {\n    func cj_op(x: UInt64): UInt64\n}\n",
        );
        write_file(&root, "native/actual/entry.h", "#include \"types.h\"\n");
        write_file(&root, "native/actual/types.h", "typedef int32_t T;\n");
        write_file(&root, "native/types.h", "typedef uint64_t T;\n");
        std::os::unix::fs::symlink("actual/entry.h", root.join("native/via.h")).unwrap();
        write_file(&root, "native/api.h", "#include \"via.h\"\nT cj_op(T x);\n");
        write_file(
            &root,
            "native/host.c",
            "#include \"via.h\"\nT cj_op(T x) { return x; }\n",
        );
        write_file(
            &root,
            "bindings.json",
            &json!({
                "project": ".",
                "files": ["native/api.h", "native/host.c"],
                "bindings": [{
                    "name": "cj_op", "externalName": "cj_op", "marker": "foreign",
                    "header": "native/api.h", "definition": "native/host.c"
                }]
            })
            .to_string(),
        );
        let ffi = client.impact_ffi(&root, "cj_op");
        assert_eq!(
            ffi["status"], "confirmed",
            "#6 symlink Clang u64 must confirm: {ffi:#}"
        );
        assert_eq!(ffi["bindings"][0]["signature"], "u64(u64)");
    }
}
