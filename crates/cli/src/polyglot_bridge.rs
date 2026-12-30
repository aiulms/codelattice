//! 跨语言静态调用桥（Polyglot Bridge）发现引擎。
//!
//! 只连接代码中**白纸黑字写明**的显式 ABI 边界，宁缺毋滥、零悬空边：
//! 1. **Cangjie FFI (`cangjie-ffi`)**：`foreign func` ↔ 同工作区 C / ObjC 非 `static` 定义、
//!    或 C++ 显式 `extern "C"` 定义。
//! 2. **Go CGO (`go-cgo`)**：`import "C"` 且显式调用 `C.<fn>()` ↔ 同工作区 C / C++（`extern "C"`）
//!    非 `static` 定义（跳过 `CString`/`malloc`/`free` 等内置伪函数）。
//! 3. **ArkTS / TS / JS NAPI (`napi`)**：C++ `DECLARE_NAPI_*` / `napi_property_descriptor` /
//!    `napi_create_function` 显式注册表（允许 `static napi_value` 处理函数）↔ ArkTS / TS / JS
//!    显式模块导入调用或 `.d.ts` / `declare function` 声明。
//!
//! 链接与歧义原则：
//! - 多候选同名原生定义一律不发硬边，记入 `polyglotBridges.ambiguous`。
//! - 每条 `BRIDGES` 边发出前强制校验两端点 ID 均存在于合并图节点集合。
//! - 动态 HTTP / RPC / 反射 / 宏生成名称不在本模块猜测范围内。

use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;

const MAX_READ_BYTES: u64 = 2 * 1024 * 1024;
const MAX_SUMMARY_EDGES: usize = 100;
const MAX_HINT_SCAN_FILES: usize = 512;
const MAX_HINT_SCAN_BYTES: u64 = 8 * 1024 * 1024;
const MAX_HINTS_OUT: usize = 30;

const HINT_SKIP_DIRS: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    "dist",
    "build",
    "out",
    "vendor",
    "3rdparty",
    "third_party",
    ".codelattice",
    ".cache",
];

/// CGO 内置伪函数 / 基础 C 类型转换名，绝不映射到用户 C 函数定义。
const CGO_BUILTINS: &[&str] = &[
    "CString",
    "CBytes",
    "GoString",
    "GoStringN",
    "GoBytes",
    "free",
    "malloc",
    "calloc",
    "realloc",
    "sizeof",
    "uint",
    "int",
    "char",
    "uchar",
    "short",
    "ushort",
    "long",
    "ulong",
    "float",
    "double",
    "size_t",
    "ssize_t",
    "void",
];

/// NAPI 无模块名匹配时的通用短词黑名单，防止把普通 `arr.push` / `obj.get` 误连到原生 handler。
const NAPI_GENERIC_STOPWORDS: &[&str] = &[
    "get", "set", "on", "off", "init", "run", "push", "pop", "back", "clear", "open", "close",
    "read", "write", "start", "stop", "create", "delete", "update", "load", "save", "add",
    "remove", "reset", "check", "parse", "format", "log", "info", "warn", "error", "debug", "test",
    "main", "name", "type", "size", "list", "find", "copy", "move", "send", "recv", "call",
];

/// 跨语言桥发现结果。
#[derive(Debug, Default)]
pub(crate) struct PolyglotBridgeOutcome {
    pub(crate) edges: Vec<Value>,
    pub(crate) summary: Value,
    pub(crate) edge_count: usize,
    #[allow(dead_code)]
    pub(crate) ambiguous_count: usize,
}

#[derive(Debug, Clone)]
struct NativeTarget {
    id: String,
    lang: &'static str,
    source_path: String,
    namespace: String,
    name: String,
    qualified_name: String,
}

#[derive(Debug, Clone)]
struct SourceSymbolSpan {
    id: String,
    name: String,
    line_start: usize,
    line_end: usize,
}

#[derive(Debug, Clone)]
struct NapiRegistration {
    mod_name: Option<String>,
    js_name: String,
    cpp_file: String,
    line: usize,
    target: NativeTarget,
}

#[derive(Debug, Clone)]
struct PendingBridge {
    source_id: String,
    target_id: String,
    bridge_kind: &'static str,
    source_language: &'static str,
    target_language: &'static str,
    external_name: String,
    confidence: f64,
    reason: &'static str,
    source_file: String,
    target_file: String,
    line: Option<usize>,
}

fn node_namespace(id: &str) -> String {
    id.split("::").next().unwrap_or("root").to_string()
}

fn prop_str<'a>(node: &'a Value, key: &str) -> Option<&'a str> {
    node.get("properties")
        .and_then(|p| p.get(key))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

fn prop_bool(node: &Value, key: &str) -> Option<bool> {
    node.get("properties")
        .and_then(|p| p.get(key))
        .and_then(Value::as_bool)
}

fn prop_usize(node: &Value, keys: &[&str]) -> Option<usize> {
    let props = node.get("properties")?;
    for k in keys {
        if let Some(v) = props.get(*k).and_then(Value::as_u64) {
            return Some(v as usize);
        }
    }
    None
}

fn is_symbol_node(node: &Value) -> bool {
    node.get("kind")
        .and_then(Value::as_str)
        .is_some_and(|k| k.eq_ignore_ascii_case("symbol"))
        || node
            .get("label")
            .and_then(Value::as_str)
            .is_some_and(|l| l.eq_ignore_ascii_case("symbol"))
}

fn is_file_node(node: &Value) -> bool {
    let kind = node.get("kind").and_then(Value::as_str).unwrap_or("");
    let label = node.get("label").and_then(Value::as_str).unwrap_or("");
    matches!(kind, "source-file" | "header-file" | "sourceFile")
        || matches!(label, "source-file" | "header-file")
}

fn is_cpp_source_ext(path: &str) -> bool {
    path.ends_with(".cpp") || path.ends_with(".cc") || path.ends_with(".cxx")
}

fn is_cpp_header_ext(path: &str) -> bool {
    path.ends_with(".hpp") || path.ends_with(".hh") || path.ends_with(".hxx")
}

fn is_js_ts_arkts_ext(path: &str) -> bool {
    path.ends_with(".ets")
        || path.ends_with(".ts")
        || path.ends_with(".tsx")
        || path.ends_with(".mts")
        || path.ends_with(".cts")
        || path.ends_with(".js")
        || path.ends_with(".jsx")
        || path.ends_with(".mjs")
        || path.ends_with(".cjs")
}

fn lang_for_script_ext(path: &str) -> &'static str {
    if path.ends_with(".ets") {
        "arkts"
    } else if path.ends_with(".ts")
        || path.ends_with(".tsx")
        || path.ends_with(".mts")
        || path.ends_with(".cts")
    {
        "typescript"
    } else {
        "javascript"
    }
}

fn read_text_bounded(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_READ_BYTES {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

/// 可选读取工作区根目录 `bindings.json` 中的 `name -> externalName` 映射。
fn load_optional_bindings_external_names(workspace_root: &Path) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Some(raw) = read_text_bounded(&workspace_root.join("bindings.json")) else {
        return map;
    };
    let Ok(doc) = serde_json::from_str::<Value>(&raw) else {
        return map;
    };
    let entries = doc
        .get("bindings")
        .and_then(Value::as_array)
        .or_else(|| doc.as_array());
    if let Some(items) = entries {
        for item in items {
            let name = item.get("name").and_then(Value::as_str);
            let ext = item.get("externalName").and_then(Value::as_str);
            if let (Some(n), Some(e)) = (name, ext) {
                if !n.is_empty() && !e.is_empty() {
                    map.insert(n.to_string(), e.to_string());
                }
            }
        }
    }
    map
}

/// 剥离 C/C++/Go/TS 源码中的行注释与块注释（保留换行符以维持行号对齐）。
fn strip_comments_keep_lines(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    let mut in_str: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = in_str {
            out.push(b as char);
            if b == b'\\' && i + 1 < bytes.len() {
                i += 1;
                out.push(bytes[i] as char);
            } else if b == q {
                in_str = None;
            }
            i += 1;
            continue;
        }
        if b == b'"' || b == b'\'' {
            in_str = Some(b);
            out.push(b as char);
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                if bytes[i] == b'\n' {
                    out.push('\n');
                }
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        out.push(b as char);
        i += 1;
    }
    out
}

/// 判断 C++ 源码中指定行（1-indexed）的函数定义是否处于 `extern "C"` 链接语境中。
/// 同时支持单行/换行前缀 `extern "C" int foo()` 与块作用域 `extern "C" { ... }`。
fn is_cpp_line_extern_c(content: &str, target_line: usize) -> bool {
    if target_line == 0 {
        return false;
    }
    let cleaned = strip_comments_keep_lines(content);
    let lines: Vec<&str> = cleaned.lines().collect();
    if target_line > lines.len() {
        return false;
    }

    // 1. 直接修饰：本行或前一条非空行含 `extern "C"` 且不带 `{` 块头（或同行直接写声明）。
    let cur = lines[target_line - 1].trim();
    if cur.contains("extern \"C\"") {
        return true;
    }
    for back in 1..=2 {
        if target_line > back {
            let prev = lines[target_line - 1 - back].trim();
            if prev.is_empty() {
                continue;
            }
            if prev.contains("extern \"C\"") && !prev.contains(';') {
                return true;
            }
            break;
        }
    }

    // 2. 块作用域：`extern "C" { ... }` 花括号栈追踪到 target_line。
    let mut depth: i32 = 0;
    let mut extern_c_depths: Vec<i32> = Vec::new();
    let mut pending_extern_c = false;
    for (idx, line) in lines.iter().enumerate() {
        let line_no = idx + 1;
        if line_no == target_line && !extern_c_depths.is_empty() {
            return true;
        }
        let mut rest = *line;
        if rest.contains("extern \"C\"") {
            pending_extern_c = true;
        }
        while let Some(pos) = rest.find(['{', '}', ';']) {
            let ch = rest.as_bytes()[pos];
            match ch {
                b'{' => {
                    depth += 1;
                    if pending_extern_c {
                        extern_c_depths.push(depth);
                        pending_extern_c = false;
                    }
                }
                b'}' => {
                    if extern_c_depths.last().copied() == Some(depth) {
                        extern_c_depths.pop();
                    }
                    depth = (depth - 1).max(0);
                }
                b';' => {
                    // `extern "C" int foo();` 语句结束后清除挂起标记。
                    pending_extern_c = false;
                }
                _ => {}
            }
            rest = &rest[pos + 1..];
        }
    }
    false
}

/// 在文件内定位包含 `line` 的最内层函数/方法节点；若无则回退文件节点 ID。
fn enclosing_symbol_or_file(
    spans: &[SourceSymbolSpan],
    file_node_id: Option<&str>,
    line: usize,
) -> Option<String> {
    let best = spans
        .iter()
        .filter(|s| {
            s.line_start > 0 && line >= s.line_start && line <= s.line_end.max(s.line_start)
        })
        .min_by_key(|s| s.line_end.saturating_sub(s.line_start));
    best.map(|s| s.id.clone())
        .or_else(|| file_node_id.map(str::to_string))
}

/// 剥离引号字面量，提取从 `start` 开始的第一个 C 字符串字面量。
fn parse_c_string_literal(s: &str) -> Option<(String, &str)> {
    let trimmed = s.trim_start();
    let rest = trimmed.strip_prefix('"')?;
    let mut out = String::new();
    let bytes = rest.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && i + 1 < bytes.len() {
            i += 1;
            out.push(bytes[i] as char);
        } else if b == b'"' {
            return Some((out, &rest[i + 1..]));
        } else {
            out.push(b as char);
        }
        i += 1;
    }
    None
}

/// 提取紧接在 `,` 之后的 C++ 函数标识（自动去掉 `&` 修饰符和空白）。
fn parse_cpp_handler_ident(s: &str) -> Option<String> {
    let trimmed = s.trim().trim_start_matches('&').trim();
    let mut end = 0usize;
    for (i, ch) in trimmed.char_indices() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == ':' {
            end = i + ch.len_utf8();
        } else {
            break;
        }
    }
    if end == 0 {
        return None;
    }
    let ident = trimmed[..end].trim_matches(':').to_string();
    if ident.is_empty() || matches!(ident.as_str(), "nullptr" | "NULL" | "0" | "void") {
        return None;
    }
    Some(ident)
}

/// 从单个 C++ 文件内容提取模块名（`.nm_modname = "..."`）与显式 NAPI 注册项。
fn extract_napi_registrations_from_cpp(
    content: &str,
) -> (Option<String>, Vec<(String, String, usize)>) {
    let cleaned = strip_comments_keep_lines(content);
    // 1. 提取可选的模块名：`.nm_modname = "router"` 或 `nm_modname: "router"`。
    let mut mod_name: Option<String> = None;
    for marker in [".nm_modname", "nm_modname"] {
        if let Some(pos) = cleaned.find(marker) {
            let after = &cleaned[pos + marker.len()..];
            let after = after.trim_start();
            if let Some(rhs) = after.strip_prefix('=').or_else(|| after.strip_prefix(':')) {
                if let Some((name, _)) = parse_c_string_literal(rhs) {
                    if !name.is_empty() {
                        mod_name = Some(name);
                        break;
                    }
                }
            }
        }
    }

    let mut regs: Vec<(String, String, usize)> = Vec::new();
    const MACROS: &[&str] = &[
        "DECLARE_NAPI_DEFAULT_PROPERTY_FUNCTION",
        "DECLARE_NAPI_STATIC_FUNCTION",
        "DECLARE_NAPI_FUNCTION",
        "DECLARE_NAPI_GETTER",
        "DECLARE_NAPI_SETTER",
    ];

    for (idx, line) in cleaned.lines().enumerate() {
        let line_no = idx + 1;
        // 2a. OpenHarmony 常见宏：DECLARE_NAPI_FUNCTION("pushRoute", JSRouterPush)
        for m in MACROS {
            let mut cursor = line;
            while let Some(pos) = cursor.find(m) {
                let after = cursor[pos + m.len()..].trim_start();
                if let Some(args) = after.strip_prefix('(') {
                    if let Some((js_name, rem)) = parse_c_string_literal(args) {
                        if let Some(after_comma) = rem.trim_start().strip_prefix(',') {
                            if let Some(handler) = parse_cpp_handler_ident(after_comma) {
                                regs.push((js_name, handler, line_no));
                            }
                        }
                    }
                }
                cursor = &cursor[pos + m.len()..];
            }
        }

        // 2b. 标准 Node-API / OHOS napi_property_descriptor 字面量：
        //     { "jsName", nullptr, Handler, nullptr, nullptr, nullptr, napi_default, nullptr }
        if let Some(brace_pos) = line.find('{') {
            let inside = &line[brace_pos + 1..];
            if let Some((js_name, rem)) = parse_c_string_literal(inside) {
                let parts: Vec<&str> = rem.split(',').collect();
                // parts[0] 是逗号前残留空串；parts[1] 是 name 字段后的 utf8name/name=nullptr；
                // parts[2] 是 method 回调函数指针。
                if parts.len() >= 4 {
                    let second = parts[1].trim();
                    if matches!(second, "nullptr" | "NULL" | "0") {
                        if let Some(handler) = parse_cpp_handler_ident(parts[2]) {
                            regs.push((js_name, handler, line_no));
                        }
                    }
                }
            }
        }

        // 2c. napi_create_function(env, "jsName", NAPI_AUTO_LENGTH, Handler, ...)
        if let Some(pos) = line.find("napi_create_function") {
            let after = line[pos + "napi_create_function".len()..].trim_start();
            if let Some(args) = after.strip_prefix('(') {
                let parts: Vec<&str> = args.split(',').collect();
                if parts.len() >= 4 {
                    if let Some((js_name, _)) = parse_c_string_literal(parts[1]) {
                        if let Some(handler) = parse_cpp_handler_ident(parts[3]) {
                            regs.push((js_name, handler, line_no));
                        }
                    }
                }
            }
        }
    }

    (mod_name, regs)
}

/// 归一化模块名用于对比 `.nm_modname` 与 TS/ArkTS import specifier。
/// 例如 `"@ohos.router"` → `"router"`，`"libnative.so"` → `"native"`。
fn normalize_module_token(raw: &str) -> String {
    let base = raw.rsplit('/').next().unwrap_or(raw).trim();
    let base = base
        .rsplit('.')
        .nth(1)
        .filter(|_| base.ends_with(".so") || base.ends_with(".node"))
        .unwrap_or(base);
    let base = base
        .strip_prefix("lib")
        .filter(|s| !s.is_empty())
        .unwrap_or(base);
    let base = base.rsplit('.').next().unwrap_or(base);
    base.to_ascii_lowercase()
}

/// 检查 TS/ArkTS/JS import specifier 是否命中 C++ NAPI 模块名。
fn import_matches_mod(specifier: &str, mod_name: &str) -> bool {
    let spec_lower = specifier.trim().to_ascii_lowercase();
    let mod_lower = mod_name.trim().to_ascii_lowercase();
    if spec_lower.is_empty() || mod_lower.is_empty() {
        return false;
    }
    if spec_lower == mod_lower
        || spec_lower.ends_with(&format!(".{mod_lower}"))
        || spec_lower.ends_with(&format!("/{mod_lower}"))
    {
        return true;
    }
    let norm_spec = normalize_module_token(specifier);
    let norm_mod = normalize_module_token(mod_name);
    !norm_mod.is_empty() && norm_spec == norm_mod
}

#[derive(Debug, Default)]
struct ScriptImports {
    /// default / namespace import 局部别名 -> specifier
    namespace_aliases: Vec<(String, String)>,
    /// named import `(local_name, exported_name, specifier)`
    named_imports: Vec<(String, String, String)>,
}

/// 从 TS/ArkTS/JS 文本提取轻量 import/require 绑定，供 NAPI 模块配对使用。
fn extract_script_imports(content: &str) -> ScriptImports {
    let cleaned = strip_comments_keep_lines(content);
    let mut out = ScriptImports::default();
    for line in cleaned.lines() {
        let t = line.trim();
        // import foo from 'spec' / import * as foo from 'spec' / import { a, b as c } from 'spec'
        if let Some(rest) = t.strip_prefix("import ") {
            if let Some(from_idx) = rest.find(" from ") {
                let lhs = rest[..from_idx].trim();
                let rhs = rest[from_idx + 6..].trim().trim_end_matches(';').trim();
                let spec = rhs.trim_matches('"').trim_matches('\'').to_string();
                if spec.is_empty() {
                    continue;
                }
                if let Some(brace_start) = lhs.find('{') {
                    if let Some(brace_end) = lhs[brace_start..].find('}') {
                        let inner = &lhs[brace_start + 1..brace_start + brace_end];
                        for item in inner.split(',') {
                            let item = item.trim();
                            if item.is_empty() {
                                continue;
                            }
                            if let Some((orig, alias)) = item.split_once(" as ") {
                                out.named_imports.push((
                                    alias.trim().to_string(),
                                    orig.trim().to_string(),
                                    spec.clone(),
                                ));
                            } else {
                                out.named_imports.push((
                                    item.to_string(),
                                    item.to_string(),
                                    spec.clone(),
                                ));
                            }
                        }
                    }
                    // 同时支持 `import def, { a } from 'spec'`
                    let before_brace = lhs[..brace_start].trim().trim_end_matches(',').trim();
                    if !before_brace.is_empty() && !before_brace.starts_with('*') {
                        out.namespace_aliases.push((before_brace.to_string(), spec));
                    }
                } else if let Some(star) = lhs.strip_prefix("* as ") {
                    out.namespace_aliases.push((star.trim().to_string(), spec));
                } else if !lhs.is_empty() && lhs != "type" {
                    let alias = lhs.strip_prefix("type ").unwrap_or(lhs).trim();
                    if !alias.is_empty()
                        && alias
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'$')
                    {
                        out.namespace_aliases.push((alias.to_string(), spec));
                    }
                }
            }
        } else if t.contains("require(") {
            // const foo = require('spec')
            if let Some(eq_idx) = t.find('=') {
                let lhs = t[..eq_idx]
                    .trim()
                    .trim_start_matches("const ")
                    .trim_start_matches("let ")
                    .trim_start_matches("var ")
                    .trim();
                let rhs = t[eq_idx + 1..].trim();
                if let Some(req_idx) = rhs.find("require(") {
                    let after = &rhs[req_idx + 8..];
                    let spec = after
                        .split(')')
                        .next()
                        .unwrap_or("")
                        .trim()
                        .trim_matches('"')
                        .trim_matches('\'');
                    if !lhs.is_empty()
                        && !spec.is_empty()
                        && lhs
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'$')
                    {
                        out.namespace_aliases
                            .push((lhs.to_string(), spec.to_string()));
                    }
                }
            }
        }
    }
    out
}

/// 在单行中查找 `receiver.method(` 或 `receiver?.method(` 调用。
fn line_has_member_call(line: &str, receiver: &str, method: &str) -> bool {
    for sep in [".", "?."] {
        let needle = format!("{receiver}{sep}{method}");
        let mut cursor = line;
        while let Some(pos) = cursor.find(&needle) {
            let before_ok = pos == 0
                || !cursor.as_bytes()[pos - 1].is_ascii_alphanumeric()
                    && cursor.as_bytes()[pos - 1] != b'_'
                    && cursor.as_bytes()[pos - 1] != b'$';
            let after = cursor[pos + needle.len()..].trim_start();
            let after_ok = after.starts_with('(');
            if before_ok && after_ok {
                return true;
            }
            cursor = &cursor[pos + needle.len()..];
        }
    }
    false
}

/// 在单行中查找独立函数调用 `fn_name(`（排除 `.fn_name(` 成员调用）。
fn line_has_bare_call(line: &str, fn_name: &str) -> bool {
    let mut cursor = line;
    while let Some(pos) = cursor.find(fn_name) {
        let before_ok = pos == 0
            || !cursor.as_bytes()[pos - 1].is_ascii_alphanumeric()
                && cursor.as_bytes()[pos - 1] != b'_'
                && cursor.as_bytes()[pos - 1] != b'$'
                && cursor.as_bytes()[pos - 1] != b'.';
        let after = cursor[pos + fn_name.len()..].trim_start();
        let after_ok = after.starts_with('(');
        if before_ok && after_ok {
            return true;
        }
        cursor = &cursor[pos + fn_name.len()..];
    }
    false
}

/// 在工作区合并图中提取 CGO `C.<fn>()` 调用点（优先使用 `tree-sitter-go`）。
fn extract_go_cgo_calls(content: &str, rel_path: &str) -> Vec<(String, usize)> {
    if !content.contains("\"C\"") {
        return Vec::new();
    }
    #[cfg(feature = "tree-sitter-go")]
    {
        let ext = gitnexus_go::extract_go_file(content, rel_path);
        if !ext.imports.iter().any(|i| i.import_path == "C") {
            return Vec::new();
        }
        return ext
            .calls
            .into_iter()
            .filter(|c| c.receiver.as_deref() == Some("C"))
            .filter(|c| !CGO_BUILTINS.contains(&c.callee_name.as_str()))
            .map(|c| (c.callee_name, c.line))
            .collect();
    }
    #[cfg(not(feature = "tree-sitter-go"))]
    {
        let _ = rel_path;
        let cleaned = strip_comments_keep_lines(content);
        let has_c_import = cleaned.lines().any(|l| {
            let t = l.trim();
            t == "import \"C\"" || t == "\"C\"" || t.starts_with("import \"C\"")
        });
        if !has_c_import {
            return Vec::new();
        }
        let mut out = Vec::new();
        for (idx, line) in cleaned.lines().enumerate() {
            let mut cursor = line;
            while let Some(pos) = cursor.find("C.") {
                let before_ok = pos == 0
                    || !cursor.as_bytes()[pos - 1].is_ascii_alphanumeric()
                        && cursor.as_bytes()[pos - 1] != b'_';
                let rest = &cursor[pos + 2..];
                if before_ok {
                    let mut end = 0;
                    for (i, ch) in rest.char_indices() {
                        if ch.is_ascii_alphanumeric() || ch == '_' {
                            end = i + ch.len_utf8();
                        } else {
                            break;
                        }
                    }
                    if end > 0 && rest[end..].trim_start().starts_with('(') {
                        let name = &rest[..end];
                        if !CGO_BUILTINS.contains(&name) {
                            out.push((name.to_string(), idx + 1));
                        }
                    }
                }
                cursor = &cursor[pos + 2..];
            }
        }
        out
    }
}

/// 合并图跨语言调用桥发现主入口。
pub(crate) fn discover_polyglot_bridges(
    workspace_root: &Path,
    merged_nodes: &[Value],
    _merged_edges: &[Value],
) -> PolyglotBridgeOutcome {
    let mut all_node_ids: HashSet<String> = HashSet::with_capacity(merged_nodes.len());
    let mut c_abi_defs: BTreeMap<String, Vec<NativeTarget>> = BTreeMap::new();
    let mut cpp_defs_by_file: BTreeMap<String, Vec<NativeTarget>> = BTreeMap::new();
    let mut cpp_defs_by_ns: BTreeMap<String, Vec<NativeTarget>> = BTreeMap::new();
    let mut cpp_extern_c_cache: HashMap<String, Option<String>> = HashMap::new();
    let mut cj_foreign_nodes: Vec<(String, String, String)> = Vec::new();
    let mut go_files: BTreeSet<String> = BTreeSet::new();
    let mut go_spans: BTreeMap<String, Vec<SourceSymbolSpan>> = BTreeMap::new();
    let mut file_node_by_path: HashMap<String, String> = HashMap::new();
    let mut script_files: BTreeSet<String> = BTreeSet::new();
    let mut script_spans: BTreeMap<String, Vec<SourceSymbolSpan>> = BTreeMap::new();
    let mut cpp_files: BTreeSet<String> = BTreeSet::new();

    for node in merged_nodes {
        let Some(id) = node.get("id").and_then(Value::as_str) else {
            continue;
        };
        all_node_ids.insert(id.to_string());
        let sp = prop_str(node, "sourcePath").unwrap_or("");
        if is_file_node(node) && !sp.is_empty() {
            file_node_by_path.insert(sp.to_string(), id.to_string());
            if sp.ends_with(".go") {
                go_files.insert(sp.to_string());
            } else if is_cpp_source_ext(sp) {
                cpp_files.insert(sp.to_string());
            } else if is_js_ts_arkts_ext(sp) {
                script_files.insert(sp.to_string());
            }
            continue;
        }
        if !is_symbol_node(node) || sp.is_empty() {
            continue;
        }

        let name = prop_str(node, "name")
            .or_else(|| {
                let lbl = node.get("label").and_then(Value::as_str)?;
                (lbl != "symbol").then_some(lbl)
            })
            .unwrap_or("")
            .to_string();
        let sym_kind = prop_str(node, "symbolKind")
            .or_else(|| prop_str(node, "kind"))
            .unwrap_or("")
            .to_ascii_lowercase();
        let line_start = prop_usize(node, &["lineStart", "startLine", "line"]).unwrap_or(0);
        let line_end = prop_usize(node, &["lineEnd", "endLine"]).unwrap_or(line_start);
        let ns = node_namespace(id);

        if sp.ends_with(".cj") {
            if prop_str(node, "abiMarker") == Some("foreign") && !name.is_empty() {
                let ext_name = prop_str(node, "externalName").unwrap_or(&name).to_string();
                cj_foreign_nodes.push((id.to_string(), sp.to_string(), ext_name));
            }
        } else if sp.ends_with(".go") {
            go_files.insert(sp.to_string());
            if matches!(sym_kind.as_str(), "function" | "method") {
                go_spans
                    .entry(sp.to_string())
                    .or_default()
                    .push(SourceSymbolSpan {
                        id: id.to_string(),
                        name,
                        line_start,
                        line_end,
                    });
            }
        } else if sp.ends_with(".c") {
            // 严禁把头文件声明或 static 内部链接函数暴露为跨语言 C ABI 目标。
            // 注意：crates/c 输出 camelCase `functionDefinition`，lowercased 为 `functiondefinition`。
            let is_def = prop_bool(node, "isDefinition").unwrap_or(false);
            let vis = prop_str(node, "visibility").unwrap_or("");
            if matches!(
                sym_kind.as_str(),
                "functiondefinition" | "function-definition" | "function"
            ) && is_def
                && !vis.eq_ignore_ascii_case("static")
                && !name.is_empty()
            {
                c_abi_defs
                    .entry(name.clone())
                    .or_default()
                    .push(NativeTarget {
                        id: id.to_string(),
                        lang: "c",
                        source_path: sp.to_string(),
                        namespace: ns,
                        name: name.clone(),
                        qualified_name: name,
                    });
            }
        } else if sp.ends_with(".m") {
            let decl_kind = prop_str(node, "declarationKind").unwrap_or("");
            let is_static = prop_bool(node, "isStatic").unwrap_or(false);
            if prop_str(node, "kind") == Some("function")
                && decl_kind == "definition"
                && !is_static
                && !name.is_empty()
            {
                c_abi_defs
                    .entry(name.clone())
                    .or_default()
                    .push(NativeTarget {
                        id: id.to_string(),
                        lang: "objc",
                        source_path: sp.to_string(),
                        namespace: ns,
                        name: name.clone(),
                        qualified_name: name,
                    });
            }
        } else if is_cpp_source_ext(sp) || is_cpp_header_ext(sp) {
            if is_cpp_source_ext(sp) {
                cpp_files.insert(sp.to_string());
            }
            // 注意：crates/cpp 输出 camelCase `functionDefinition`，lowercased 为 `functiondefinition`。
            let is_fn_def = matches!(
                sym_kind.as_str(),
                "functiondefinition" | "function-definition"
            ) || (sym_kind == "function"
                && prop_bool(node, "isDefinition").unwrap_or(false));
            if is_fn_def && !name.is_empty() {
                let qualified_name = prop_str(node, "qualifiedName").unwrap_or(&name).to_string();
                let target = NativeTarget {
                    id: id.to_string(),
                    lang: "cpp",
                    source_path: sp.to_string(),
                    namespace: ns.clone(),
                    name: name.clone(),
                    qualified_name,
                };
                // NAPI handler 允许 static，必须全量收录到 cpp_defs_by_file/ns。
                if is_cpp_source_ext(sp) {
                    cpp_defs_by_file
                        .entry(sp.to_string())
                        .or_default()
                        .push(target.clone());
                    cpp_defs_by_ns.entry(ns).or_default().push(target.clone());
                }
                // C ABI 仅收录非 static、无父类的自由函数且显式验证 extern "C"。
                let storage = prop_str(node, "storageClass").unwrap_or("");
                let has_parent = prop_str(node, "parentName").is_some();
                if is_cpp_source_ext(sp) && storage != "static" && !has_parent {
                    let explicit_prop = prop_str(node, "linkage") == Some("extern-c");
                    let file_extern_c = if explicit_prop {
                        true
                    } else {
                        let content_opt = cpp_extern_c_cache
                            .entry(sp.to_string())
                            .or_insert_with(|| read_text_bounded(&workspace_root.join(sp)));
                        content_opt
                            .as_deref()
                            .is_some_and(|c| is_cpp_line_extern_c(c, line_start))
                    };
                    if file_extern_c {
                        c_abi_defs.entry(name).or_default().push(target);
                    }
                }
            }
        } else if is_js_ts_arkts_ext(sp) {
            script_files.insert(sp.to_string());
            script_spans
                .entry(sp.to_string())
                .or_default()
                .push(SourceSymbolSpan {
                    id: id.to_string(),
                    name,
                    line_start,
                    line_end,
                });
        }
    }

    let bindings_overrides = load_optional_bindings_external_names(workspace_root);
    // 按物理路径+符号名去重（如父子重叠目录把同一 .c 扫入两个命名空间），
    // 优先保留与文件扩展名最匹配的短相对路径条目，避免假性歧义。
    for list in c_abi_defs.values_mut() {
        let mut seen_phys: HashSet<(String, String)> = HashSet::new();
        list.sort_by_key(|t| t.source_path.len());
        list.retain(|t| seen_phys.insert((t.source_path.clone(), t.name.clone())));
    }
    let mut pending: Vec<PendingBridge> = Vec::new();
    let mut ambiguous: Vec<Value> = Vec::new();

    // 1. 仓颉 foreign func ↔ C / C++(extern "C") / ObjC
    for (cj_id, cj_file, raw_ext) in cj_foreign_nodes {
        let ext_name = bindings_overrides.get(&raw_ext).cloned().unwrap_or(raw_ext);
        match c_abi_defs.get(&ext_name) {
            Some(cands) if cands.len() == 1 => {
                let target = &cands[0];
                pending.push(PendingBridge {
                    source_id: cj_id,
                    target_id: target.id.clone(),
                    bridge_kind: "cangjie-ffi",
                    source_language: "cangjie",
                    target_language: target.lang,
                    external_name: ext_name,
                    confidence: 0.90,
                    reason: "cangjie-foreign-to-native-unique-def",
                    source_file: cj_file,
                    target_file: target.source_path.clone(),
                    line: None,
                });
            }
            Some(cands) if cands.len() > 1 => {
                ambiguous.push(json!({
                    "bridgeKind": "cangjie-ffi",
                    "sourceId": cj_id,
                    "sourceFile": cj_file,
                    "externalName": ext_name,
                    "candidateIds": cands.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
                    "reason": "multiple-native-definitions",
                }));
            }
            _ => {}
        }
    }

    // 2. Go CGO (`import "C"` + `C.foo()`) ↔ C / C++(extern "C") / ObjC
    for go_rel in &go_files {
        let Some(content) = read_text_bounded(&workspace_root.join(go_rel)) else {
            continue;
        };
        let calls = extract_go_cgo_calls(&content, go_rel);
        if calls.is_empty() {
            continue;
        }
        let spans = go_spans.get(go_rel).map(Vec::as_slice).unwrap_or(&[]);
        let file_id = file_node_by_path.get(go_rel).map(String::as_str);
        for (callee, line) in calls {
            let Some(src_id) = enclosing_symbol_or_file(spans, file_id, line) else {
                continue;
            };
            match c_abi_defs.get(&callee) {
                Some(cands) if cands.len() == 1 => {
                    let target = &cands[0];
                    pending.push(PendingBridge {
                        source_id: src_id,
                        target_id: target.id.clone(),
                        bridge_kind: "go-cgo",
                        source_language: "go",
                        target_language: target.lang,
                        external_name: callee,
                        confidence: 0.90,
                        reason: "go-cgo-to-native-unique-def",
                        source_file: go_rel.clone(),
                        target_file: target.source_path.clone(),
                        line: Some(line),
                    });
                }
                Some(cands) if cands.len() > 1 => {
                    ambiguous.push(json!({
                        "bridgeKind": "go-cgo",
                        "sourceId": src_id,
                        "sourceFile": go_rel,
                        "externalName": callee,
                        "line": line,
                        "candidateIds": cands.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
                        "reason": "multiple-native-definitions",
                    }));
                }
                _ => {}
            }
        }
    }

    // 3. ArkTS / TS / JS ↔ C++ NAPI 显式注册表
    if !cpp_files.is_empty() && !script_files.is_empty() {
        let mut napi_regs: Vec<NapiRegistration> = Vec::new();
        for cpp_rel in &cpp_files {
            let content = match cpp_extern_c_cache.get(cpp_rel) {
                Some(Some(c)) => c.clone(),
                _ => match read_text_bounded(&workspace_root.join(cpp_rel)) {
                    Some(c) => c,
                    None => continue,
                },
            };
            if !content.contains("DECLARE_NAPI_")
                && !content.contains("napi_define_properties")
                && !content.contains("napi_create_function")
                && !content.contains("napi_module_register")
            {
                continue;
            }
            let (mod_name, raw_regs) = extract_napi_registrations_from_cpp(&content);
            if raw_regs.is_empty() {
                continue;
            }
            let file_defs = cpp_defs_by_file
                .get(cpp_rel)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let cpp_ns = file_defs
                .first()
                .map(|t| t.namespace.clone())
                .unwrap_or_else(|| "root".to_string());
            let ns_defs = cpp_defs_by_ns
                .get(&cpp_ns)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            for (js_name, handler_raw, line) in raw_regs {
                let short = handler_raw.rsplit("::").next().unwrap_or(&handler_raw);
                let matched_same_file: Vec<&NativeTarget> = file_defs
                    .iter()
                    .filter(|d| d.qualified_name == handler_raw || d.name == short)
                    .collect();
                let target_opt = if matched_same_file.len() == 1 {
                    Some(matched_same_file[0].clone())
                } else if matched_same_file.is_empty() {
                    let matched_ns: Vec<&NativeTarget> = ns_defs
                        .iter()
                        .filter(|d| d.qualified_name == handler_raw || d.name == short)
                        .collect();
                    (matched_ns.len() == 1).then(|| matched_ns[0].clone())
                } else {
                    None
                };
                if let Some(target) = target_opt {
                    napi_regs.push(NapiRegistration {
                        mod_name: mod_name.clone(),
                        js_name,
                        cpp_file: cpp_rel.clone(),
                        line,
                        target,
                    });
                }
            }
        }

        // 按 js_name 建索引
        let mut regs_by_js_name: BTreeMap<String, Vec<&NapiRegistration>> = BTreeMap::new();
        for reg in &napi_regs {
            regs_by_js_name
                .entry(reg.js_name.clone())
                .or_default()
                .push(reg);
        }

        if !regs_by_js_name.is_empty() {
            // 标记重复注册（同模块或无模块下出现多条不同 handler），禁止硬连。
            let mut reported_amb_keys: HashSet<String> = HashSet::new();
            for (js_name, list) in &regs_by_js_name {
                let unique_targets: BTreeSet<&str> =
                    list.iter().map(|r| r.target.id.as_str()).collect();
                if unique_targets.len() > 1 {
                    // 只有在同一模块名冲突时标记歧义
                    let mut by_mod: BTreeMap<Option<&str>, BTreeSet<&str>> = BTreeMap::new();
                    for r in list {
                        by_mod
                            .entry(r.mod_name.as_deref())
                            .or_default()
                            .insert(r.target.id.as_str());
                    }
                    for (m, tset) in by_mod {
                        if tset.len() > 1 {
                            let key = format!("{:?}:{js_name}", m);
                            if reported_amb_keys.insert(key) {
                                ambiguous.push(json!({
                                    "bridgeKind": "napi",
                                    "moduleName": m,
                                    "externalName": js_name,
                                    "candidateIds": tset.into_iter().collect::<Vec<_>>(),
                                    "reason": "multiple-napi-handlers",
                                }));
                            }
                        }
                    }
                }
            }

            let all_js_names: Vec<&str> = regs_by_js_name.keys().map(String::as_str).collect();
            for script_rel in &script_files {
                let Some(content) = read_text_bounded(&workspace_root.join(script_rel)) else {
                    continue;
                };
                if !all_js_names.iter().any(|n| content.contains(n)) {
                    continue;
                }
                let src_lang = lang_for_script_ext(script_rel);
                let imports = extract_script_imports(&content);
                let cleaned = strip_comments_keep_lines(&content);
                let spans = script_spans
                    .get(script_rel)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                let file_id = file_node_by_path.get(script_rel).map(String::as_str);
                let is_dts = script_rel.ends_with(".d.ts");

                for (js_name, regs) in &regs_by_js_name {
                    if !cleaned.contains(js_name.as_str()) {
                        continue;
                    }
                    // 路径 A：模块导入名命中 `.nm_modname`，置信度 0.85。
                    let mut matched_via_module = false;
                    for (line_idx, line) in cleaned.lines().enumerate() {
                        let line_no = line_idx + 1;
                        if !line.contains(js_name.as_str()) {
                            continue;
                        }
                        // A1: alias.jsName(...)
                        for (alias, spec) in &imports.namespace_aliases {
                            if line_has_member_call(line, alias, js_name) {
                                let matching: Vec<&&NapiRegistration> = regs
                                    .iter()
                                    .filter(|r| {
                                        r.mod_name
                                            .as_deref()
                                            .is_some_and(|m| import_matches_mod(spec, m))
                                    })
                                    .collect();
                                let unique: BTreeSet<&str> =
                                    matching.iter().map(|r| r.target.id.as_str()).collect();
                                if unique.len() == 1 {
                                    let reg = matching[0];
                                    if let Some(src_id) =
                                        enclosing_symbol_or_file(spans, file_id, line_no)
                                    {
                                        pending.push(PendingBridge {
                                            source_id: src_id,
                                            target_id: reg.target.id.clone(),
                                            bridge_kind: "napi",
                                            source_language: src_lang,
                                            target_language: "cpp",
                                            external_name: js_name.clone(),
                                            confidence: 0.85,
                                            reason: "napi-module-import-and-registration",
                                            source_file: script_rel.clone(),
                                            target_file: reg.cpp_file.clone(),
                                            line: Some(line_no),
                                        });
                                        matched_via_module = true;
                                    }
                                }
                            }
                        }
                        // A2: import { jsName } from 'mod' 且调用 jsName(...)
                        for (local, orig, spec) in &imports.named_imports {
                            if orig == js_name && line_has_bare_call(line, local) {
                                let matching: Vec<&&NapiRegistration> = regs
                                    .iter()
                                    .filter(|r| {
                                        r.mod_name
                                            .as_deref()
                                            .is_some_and(|m| import_matches_mod(spec, m))
                                    })
                                    .collect();
                                let unique: BTreeSet<&str> =
                                    matching.iter().map(|r| r.target.id.as_str()).collect();
                                if unique.len() == 1 {
                                    let reg = matching[0];
                                    if let Some(src_id) =
                                        enclosing_symbol_or_file(spans, file_id, line_no)
                                    {
                                        pending.push(PendingBridge {
                                            source_id: src_id,
                                            target_id: reg.target.id.clone(),
                                            bridge_kind: "napi",
                                            source_language: src_lang,
                                            target_language: "cpp",
                                            external_name: js_name.clone(),
                                            confidence: 0.85,
                                            reason: "napi-module-import-and-registration",
                                            source_file: script_rel.clone(),
                                            target_file: reg.cpp_file.clone(),
                                            line: Some(line_no),
                                        });
                                        matched_via_module = true;
                                    }
                                }
                            }
                        }
                    }

                    // 路径 B：无模块匹配时，仅对 .d.ts / `declare function` / 非通用唯一符号配对。
                    if !matched_via_module {
                        let unique_targets: BTreeSet<&str> =
                            regs.iter().map(|r| r.target.id.as_str()).collect();
                        if unique_targets.len() != 1 {
                            continue;
                        }
                        let lower = js_name.to_ascii_lowercase();
                        if js_name.len() < 4 || NAPI_GENERIC_STOPWORDS.contains(&lower.as_str()) {
                            continue;
                        }
                        let reg = regs[0];
                        let has_declare = is_dts
                            || cleaned.lines().any(|l| {
                                let t = l.trim();
                                t.contains("declare ")
                                    && t.contains("function ")
                                    && t.contains(js_name.as_str())
                            });
                        if has_declare {
                            let decl_span = spans.iter().find(|s| s.name == *js_name);
                            let src_id = decl_span
                                .map(|s| s.id.clone())
                                .or_else(|| file_id.map(str::to_string));
                            if let Some(src_id) = src_id {
                                pending.push(PendingBridge {
                                    source_id: src_id,
                                    target_id: reg.target.id.clone(),
                                    bridge_kind: "napi",
                                    source_language: src_lang,
                                    target_language: "cpp",
                                    external_name: js_name.clone(),
                                    confidence: 0.80,
                                    reason: "napi-declare-to-unique-registration",
                                    source_file: script_rel.clone(),
                                    target_file: reg.cpp_file.clone(),
                                    line: Some(reg.line),
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    // 去重并强制零悬空边校验
    let mut seen_edges: HashSet<(String, String, &'static str, String)> = HashSet::new();
    let mut edges: Vec<Value> = Vec::new();
    let mut summary_edges: Vec<Value> = Vec::new();
    let (mut cj_count, mut go_count, mut napi_count) = (0usize, 0usize, 0usize);
    let mut truncated = false;

    for b in pending {
        if !all_node_ids.contains(&b.source_id) || !all_node_ids.contains(&b.target_id) {
            continue;
        }
        let dedup_key = (
            b.source_id.clone(),
            b.target_id.clone(),
            b.bridge_kind,
            b.external_name.clone(),
        );
        if !seen_edges.insert(dedup_key) {
            continue;
        }
        match b.bridge_kind {
            "cangjie-ffi" => cj_count += 1,
            "go-cgo" => go_count += 1,
            "napi" => napi_count += 1,
            _ => {}
        }
        let mut props = json!({
            "bridgeKind": b.bridge_kind,
            "sourceLanguage": b.source_language,
            "targetLanguage": b.target_language,
            "externalName": b.external_name,
            "confidence": b.confidence,
            "reason": b.reason,
            "sourceFile": b.source_file,
            "targetFile": b.target_file,
        });
        if let Some(line) = b.line {
            props["line"] = json!(line);
        }
        edges.push(json!({
            "type": "BRIDGES",
            "source": b.source_id,
            "target": b.target_id,
            "properties": props,
        }));
        if summary_edges.len() < MAX_SUMMARY_EDGES {
            summary_edges.push(json!({
                "source": b.source_id,
                "target": b.target_id,
                "bridgeKind": b.bridge_kind,
                "sourceLanguage": b.source_language,
                "targetLanguage": b.target_language,
                "externalName": b.external_name,
                "confidence": b.confidence,
                "reason": b.reason,
                "sourceFile": b.source_file,
                "targetFile": b.target_file,
            }));
        } else {
            truncated = true;
        }
    }

    let edge_count = edges.len();
    let ambiguous_count = ambiguous.len();
    let summary = json!({
        "schemaVersion": "codelattice.polyglotBridges.v1",
        "edgeCount": edge_count,
        "ambiguousCount": ambiguous_count,
        "byKind": {
            "cangjieFfi": cj_count,
            "goCgo": go_count,
            "napi": napi_count,
        },
        "truncated": truncated,
        "edges": summary_edges,
        "ambiguous": ambiguous,
    });

    PolyglotBridgeOutcome {
        edges,
        summary,
        edge_count,
        ambiguous_count,
    }
}

/// 轻量扫描单个工作区目录（受文件数与总字节预算硬限制），收集潜在跨语言桥线索。
fn walk_bounded_files(
    root: &Path,
    dir: &Path,
    out: &mut Vec<std::path::PathBuf>,
    bytes_acc: &mut u64,
) {
    if out.len() >= MAX_HINT_SCAN_FILES || *bytes_acc >= MAX_HINT_SCAN_BYTES {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= MAX_HINT_SCAN_FILES || *bytes_acc >= MAX_HINT_SCAN_BYTES {
            return;
        }
        let path = entry.path();
        if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
            if HINT_SKIP_DIRS.contains(&name) || name.starts_with('.') {
                continue;
            }
        }
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            walk_bounded_files(root, &path, out, bytes_acc);
        } else if meta.is_file() {
            let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
            if matches!(
                ext,
                "cj" | "go"
                    | "c"
                    | "m"
                    | "cpp"
                    | "cc"
                    | "cxx"
                    | "ets"
                    | "ts"
                    | "tsx"
                    | "js"
                    | "jsx"
            ) {
                if meta.len() <= MAX_READ_BYTES && path.starts_with(root) {
                    *bytes_acc += meta.len();
                    out.push(path);
                }
            }
        }
    }
}

/// 从轻量 C/C++/ObjC 源码中提取可供跨语言桥提示的非 `static` 函数定义名。
fn extract_c_abi_def_names_light(rel: &str, content: &str) -> Vec<(&'static str, String)> {
    let cleaned = strip_comments_keep_lines(content);
    let is_cpp = is_cpp_source_ext(rel);
    let lang = if rel.ends_with(".m") {
        "objc"
    } else if is_cpp {
        "cpp"
    } else {
        "c"
    };
    let mut out = Vec::new();
    let lines: Vec<&str> = cleaned.lines().collect();
    for (idx, line) in lines.iter().enumerate() {
        let t = line.trim();
        if t.is_empty()
            || t.starts_with('#')
            || t.starts_with("static ")
            || t.contains(" static ")
            || t.ends_with(';')
            || !t.contains('(')
            || !t.contains(')')
        {
            continue;
        }
        // 只接受定义行（含 `{` 或下一非空行以 `{` 开头）
        let has_body = t.contains('{')
            || lines
                .get(idx + 1)
                .is_some_and(|n| n.trim_start().starts_with('{'));
        if !has_body {
            continue;
        }
        if is_cpp && !is_cpp_line_extern_c(content, idx + 1) {
            continue;
        }
        let before_paren = t.split('(').next().unwrap_or("").trim();
        let ident = before_paren
            .split(|c: char| c.is_whitespace() || c == '*')
            .rfind(|s| !s.is_empty())
            .unwrap_or("");
        if ident.is_empty()
            || matches!(
                ident,
                "if" | "for" | "while" | "switch" | "return" | "catch" | "sizeof"
            )
            || ident.contains("::")
            || !ident
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            continue;
        }
        out.push((lang, ident.to_string()));
    }
    out
}

/// 从仓颉源码提取 `foreign func <name>(` 声明名（轻量按需提示用）。
fn extract_cj_foreign_names_light(content: &str) -> Vec<String> {
    let cleaned = strip_comments_keep_lines(content);
    let mut out = Vec::new();
    let mut in_foreign_block = false;
    let mut block_depth: i32 = 0;
    for line in cleaned.lines() {
        let t = line.trim();
        if t.starts_with("foreign") && t.contains('{') && !t.contains("func ") {
            in_foreign_block = true;
            block_depth = 1;
            continue;
        }
        if in_foreign_block {
            for b in t.bytes() {
                if b == b'{' {
                    block_depth += 1;
                } else if b == b'}' {
                    block_depth -= 1;
                }
            }
            if block_depth <= 0 {
                in_foreign_block = false;
                continue;
            }
        }
        let rest = if let Some(r) = t.strip_prefix("foreign func ") {
            Some(r)
        } else if in_foreign_block {
            t.strip_prefix("func ")
        } else {
            None
        };
        if let Some(r) = rest {
            let name = r
                .split(|c: char| c == '(' || c == '<' || c.is_whitespace())
                .next()
                .unwrap_or("")
                .trim();
            if !name.is_empty() {
                out.push(name.to_string());
            }
        }
    }
    out
}

/// 在 `codelattice_cross_project_impact`（非受保护工作区）上挂载有界跨语言桥提示。
/// 若工作区不包含任何可桥接语言对，则立即返回（0 次源码文件读取）。
pub(crate) fn attach_cross_project_bridge_hints(
    workspace_root: &Path,
    target: &gitnexus_workspace_model::impact::ImpactTarget,
    out: &mut Value,
) {
    let Ok(inventory) = gitnexus_workspace_model::inspect_workspace_inventory(workspace_root)
    else {
        return;
    };
    let mut langs: HashSet<String> = HashSet::new();
    for item in inventory
        .projects
        .iter()
        .chain(inventory.source_only_areas.iter())
    {
        if let Some(l) = item.language.as_deref() {
            langs.insert(l.to_ascii_lowercase());
        }
    }
    let has_native_c = langs.contains("c") || langs.contains("cpp") || langs.contains("objc");
    let has_cj_pair = langs.contains("cangjie") && has_native_c;
    let has_go_pair = langs.contains("go") && (langs.contains("c") || langs.contains("cpp"));
    let has_napi_pair = langs.contains("cpp")
        && (langs.contains("arkts")
            || langs.contains("typescript")
            || langs.contains("javascript"));
    if !has_cj_pair && !has_go_pair && !has_napi_pair {
        return;
    }

    let mut files = Vec::new();
    let mut bytes_acc = 0u64;
    walk_bounded_files(workspace_root, workspace_root, &mut files, &mut bytes_acc);
    let truncated = files.len() >= MAX_HINT_SCAN_FILES || bytes_acc >= MAX_HINT_SCAN_BYTES;

    let mut native_defs: BTreeMap<String, Vec<(&'static str, String)>> = BTreeMap::new();
    let mut cj_callers: Vec<(String, String)> = Vec::new();
    let mut go_callers: Vec<(String, String)> = Vec::new();
    let mut napi_regs: Vec<(Option<String>, String, String, String)> = Vec::new();
    let mut scripts: Vec<(String, &'static str, String)> = Vec::new();

    for path in &files {
        let Ok(rel_p) = path.strip_prefix(workspace_root) else {
            continue;
        };
        let rel = rel_p.to_string_lossy().replace('\\', "/");
        let Some(content) = read_text_bounded(path) else {
            continue;
        };
        if rel.ends_with(".c") || rel.ends_with(".m") || is_cpp_source_ext(&rel) {
            for (lang, name) in extract_c_abi_def_names_light(&rel, &content) {
                native_defs
                    .entry(name)
                    .or_default()
                    .push((lang, rel.clone()));
            }
            if is_cpp_source_ext(&rel)
                && (content.contains("DECLARE_NAPI_")
                    || content.contains("napi_define_properties")
                    || content.contains("napi_create_function"))
            {
                let (mod_name, regs) = extract_napi_registrations_from_cpp(&content);
                for (js_name, handler, _) in regs {
                    napi_regs.push((mod_name.clone(), js_name, handler, rel.clone()));
                }
            }
        } else if rel.ends_with(".cj") && has_cj_pair {
            for name in extract_cj_foreign_names_light(&content) {
                cj_callers.push((rel.clone(), name));
            }
        } else if rel.ends_with(".go") && has_go_pair {
            for (callee, _) in extract_go_cgo_calls(&content, &rel) {
                go_callers.push((rel.clone(), callee));
            }
        } else if is_js_ts_arkts_ext(&rel) && has_napi_pair {
            scripts.push((rel.clone(), lang_for_script_ext(&rel), content));
        }
    }

    let mut all_hints: Vec<Value> = Vec::new();
    let mut seen: HashSet<(String, String, String)> = HashSet::new();

    for (cj_file, name) in cj_callers {
        if let Some(cands) = native_defs.get(&name) {
            if cands.len() == 1 {
                let (t_lang, t_file) = &cands[0];
                if seen.insert(("cangjie-ffi".to_string(), cj_file.clone(), name.clone())) {
                    all_hints.push(json!({
                        "bridgeKind": "cangjie-ffi",
                        "sourceLanguage": "cangjie",
                        "targetLanguage": t_lang,
                        "sourceFile": cj_file,
                        "targetFile": t_file,
                        "externalName": name,
                        "confidence": 0.90,
                    }));
                }
            }
        }
    }
    for (go_file, name) in go_callers {
        if let Some(cands) = native_defs.get(&name) {
            if cands.len() == 1 {
                let (t_lang, t_file) = &cands[0];
                if seen.insert(("go-cgo".to_string(), go_file.clone(), name.clone())) {
                    all_hints.push(json!({
                        "bridgeKind": "go-cgo",
                        "sourceLanguage": "go",
                        "targetLanguage": t_lang,
                        "sourceFile": go_file,
                        "targetFile": t_file,
                        "externalName": name,
                        "confidence": 0.90,
                    }));
                }
            }
        }
    }
    for (mod_name, js_name, _handler, cpp_file) in napi_regs {
        for (s_file, s_lang, s_content) in &scripts {
            if !s_content.contains(&js_name) {
                continue;
            }
            let imports = extract_script_imports(s_content);
            let mod_hit = mod_name.as_deref().is_some_and(|m| {
                imports
                    .namespace_aliases
                    .iter()
                    .any(|(_, spec)| import_matches_mod(spec, m))
                    || imports
                        .named_imports
                        .iter()
                        .any(|(_, orig, spec)| orig == &js_name && import_matches_mod(spec, m))
            });
            if mod_hit && seen.insert(("napi".to_string(), s_file.clone(), js_name.clone())) {
                all_hints.push(json!({
                    "bridgeKind": "napi",
                    "sourceLanguage": s_lang,
                    "targetLanguage": "cpp",
                    "sourceFile": s_file,
                    "targetFile": cpp_file,
                    "externalName": js_name,
                    "confidence": 0.85,
                }));
            }
        }
    }

    if all_hints.is_empty() {
        return;
    }

    let total = all_hints.len();
    let needles: Vec<String> = [
        target.project_id.as_deref(),
        target.path.as_deref(),
        target.node_id.as_deref(),
        target.query.as_deref(),
    ]
    .into_iter()
    .flatten()
    .map(|s| s.trim().replace('\\', "/").to_ascii_lowercase())
    .filter(|s| !s.is_empty())
    .collect();

    let matched: Vec<Value> = if needles.is_empty() {
        all_hints.into_iter().take(MAX_HINTS_OUT).collect()
    } else {
        all_hints
            .into_iter()
            .filter(|h| {
                let sf = h["sourceFile"].as_str().unwrap_or("").to_ascii_lowercase();
                let tf = h["targetFile"].as_str().unwrap_or("").to_ascii_lowercase();
                let en = h["externalName"]
                    .as_str()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                needles.iter().any(|n| {
                    let clean = n.trim_start_matches("proj:").trim_start_matches("project:");
                    sf.contains(clean) || tf.contains(clean) || en == clean
                })
            })
            .take(MAX_HINTS_OUT)
            .collect()
    };

    if !matched.is_empty() {
        if let Some(obj) = out.as_object_mut() {
            obj.insert(
                "polyglotBridgeHints".to_string(),
                json!({
                    "schemaVersion": "codelattice.polyglotBridgeHints.v1",
                    "matchedCount": matched.len(),
                    "totalWorkspaceBridges": total,
                    "truncated": truncated || total > MAX_HINTS_OUT,
                    "hints": matched,
                }),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpp_extern_c_block_and_single_line_detection() {
        let src = r#"
int cpp_mangled(int x) { return x; }
extern "C" int single_line_c(int x) { return x; }
extern "C" {
int block_c_fn(int x) { return x; }
}
int after_block_cpp(int x) { return x; }
"#;
        assert!(!is_cpp_line_extern_c(src, 2));
        assert!(is_cpp_line_extern_c(src, 3));
        assert!(is_cpp_line_extern_c(src, 5));
        assert!(!is_cpp_line_extern_c(src, 7));
    }

    #[test]
    fn napi_extracts_macro_descriptor_and_create_function() {
        let src = r#"
DECLARE_NAPI_FUNCTION("pushRoute", JSRouterPush),
{ "getTitle", nullptr, JSGetTitle, nullptr, nullptr, nullptr, napi_default, nullptr },
napi_create_function(env, "computeMetric", NAPI_AUTO_LENGTH, JSComputeMetric, nullptr, &fn);
static napi_module routerModule = {
    .nm_modname = "router",
};
"#;
        let (mod_name, regs) = extract_napi_registrations_from_cpp(src);
        assert_eq!(mod_name.as_deref(), Some("router"));
        let names: Vec<(&str, &str)> = regs
            .iter()
            .map(|(j, h, _)| (j.as_str(), h.as_str()))
            .collect();
        assert_eq!(
            names,
            vec![
                ("pushRoute", "JSRouterPush"),
                ("getTitle", "JSGetTitle"),
                ("computeMetric", "JSComputeMetric"),
            ]
        );
    }
}
