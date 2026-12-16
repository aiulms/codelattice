use gitnexus_cangjie::graph::{inspect_cangjie_project, EdgeKind};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn one<T>(v: &[T]) -> Option<&T> {
    if let [x] = v {
        Some(x)
    } else {
        None
    }
}
fn relative(root: &Path, v: &Value) -> Result<std::path::PathBuf> {
    let file = root
        .join(v.as_str().ok_or("missing path")?)
        .canonicalize()?;
    if !file.starts_with(root) {
        return Err("path outside manifest directory".into());
    }
    Ok(file)
}

// 只接受可逐项核对的定宽整数签名。指针、别名、缺失返回类型均不猜。
pub(crate) fn scalar(t: &str, cj: bool) -> Option<&'static str> {
    match (t.trim(), cj) {
        ("Int32", true) | ("int32_t", false) => Some("i32"),
        ("Int64", true) | ("int64_t", false) => Some("i64"),
        ("UInt32", true) | ("uint32_t", false) => Some("u32"),
        _ => None,
    }
}
pub(crate) fn signature(ret: &str, list: &str, cj: bool) -> Option<String> {
    let inner = list.trim().strip_prefix('(')?.strip_suffix(')')?.trim();
    let mut args = Vec::new();
    if inner.is_empty() {
        // 仓颉空参数列表 `()` 合法；C/ObjC 裸 `()` 不视为已证明 `(void)`。
        if !cj {
            return None;
        }
    } else if !cj && inner == "void" {
        // C/ObjC 显式 `(void)` 才是零参数兼容证明。
    } else {
        for arg in inner.split(',') {
            let ty = if cj {
                arg.split_once(':')?.1.trim()
            } else {
                let mut words = arg.split_whitespace();
                let ty = words.next()?;
                if let Some(n) = words.next() {
                    if !n.chars().all(|c| c == '_' || c.is_ascii_alphanumeric())
                        || words.next().is_some()
                    {
                        return None;
                    }
                }
                ty
            };
            args.push(scalar(ty, cj)?);
        }
    }
    Some(format!("{}({})", scalar(ret, cj)?, args.join(",")))
}

/// 单文件 partial parse 诊断与按名称隔离的结果。
/// 文件级语法错误只记录位置；只有目标声明自身受影响、目标名称落入 ERROR/MISSING
/// 区域、或目标在坏文件中没有干净声明可核验时才阻断该名称。
pub(crate) struct NativeIndexOutcome {
    pub(crate) facts: HashMap<String, Vec<Value>>,
    pub(crate) name_errors: HashMap<String, String>,
    pub(crate) parse_errors: Vec<Value>,
    pub(crate) parse_error_count: usize,
}

/// 跳过注释与字符串/字符字面量后收集目标 token 出现位置（行号）。
/// 只用于坏文件中目标可能被吞掉的保守检测，不承担完整 C 词法分析。
fn code_token_occurrences(source: &str, names: &HashSet<String>) -> HashMap<String, Vec<usize>> {
    let bytes = source.as_bytes();
    let mut out: HashMap<String, Vec<usize>> = HashMap::new();
    let mut i = 0usize;
    let mut line = 1usize;
    let mut state = 0u8; // 0 code, 1 line comment, 2 block comment, 3 string, 4 char
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\n' {
            line += 1;
            if state == 1 || state == 4 || state == 3 {
                state = 0;
            }
            i += 1;
            continue;
        }
        match state {
            0 => {
                if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                    state = 1;
                    i += 2;
                    continue;
                }
                if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
                    state = 2;
                    i += 2;
                    continue;
                }
                if b == b'"' {
                    state = 3;
                    i += 1;
                    continue;
                }
                if b == b'\'' {
                    state = 4;
                    i += 1;
                    continue;
                }
                if b.is_ascii_alphabetic() || b == b'_' {
                    let start = i;
                    i += 1;
                    while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_')
                    {
                        i += 1;
                    }
                    if let Ok(tok) = std::str::from_utf8(&bytes[start..i]) {
                        if names.contains(tok) {
                            out.entry(tok.to_string()).or_default().push(line);
                        }
                    }
                    continue;
                }
            }
            1 => {
                if b == b'\n' {
                    state = 0;
                }
            }
            2 => {
                if b == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                    state = 0;
                    i += 2;
                    continue;
                }
            }
            3 => {
                if b == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if b == b'"' {
                    state = 0;
                }
            }
            4 => {
                if b == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if b == b'\'' {
                    state = 0;
                }
            }
            _ => {}
        }
        i += 1;
        let _ = b;
    }
    out
}

fn identifier_tokens_in(source: &str, names: &HashSet<String>) -> Vec<String> {
    let bytes = source.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            if let Ok(tok) = std::str::from_utf8(&bytes[start..i]) {
                if names.contains(tok) && !out.iter().any(|v| v == tok) {
                    out.push(tok.to_string());
                }
            }
        } else {
            i += 1;
        }
    }
    out
}

fn overlaps_parse_error(
    start: usize,
    end: usize,
    errors: &[(usize, usize, usize, usize, String)],
) -> Option<(usize, usize)> {
    errors.iter().find_map(|(es, ee, line, col, _)| {
        let missing = es == ee;
        let hit = if missing {
            start <= *es && *es <= end
        } else {
            start < *ee && *es < end
        };
        hit.then_some((*line, *col))
    })
}

/// 仅把标准 include guard / __cplusplus extern "C" 包装视为可证明的透明外层；
/// 其他条件编译仍按 no-full-cfg-evaluator stop-line 阻断目标声明。
fn safe_preproc_wrapper(kind: &str, text: &str) -> bool {
    if !matches!(kind, "preproc_ifdef" | "preproc_if" | "preproc_elif") {
        return false;
    }
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .take(3)
        .collect();
    let Some(first) = lines.first() else {
        return false;
    };
    if let Some(rest) = first.strip_prefix("#ifndef") {
        let guard = rest.trim();
        if !guard.is_empty()
            && guard.chars().all(|c| c == '_' || c.is_ascii_alphanumeric())
            && lines
                .get(1)
                .is_some_and(|l| l.strip_prefix("#define").map(str::trim) == Some(guard))
        {
            return true;
        }
    }
    if (first.starts_with("#ifdef") || first.starts_with("#if")) && first.contains("__cplusplus") {
        return true;
    }
    false
}

pub(crate) fn native_index(
    file: &str,
    source: &str,
    names: &HashSet<String>,
) -> std::result::Result<NativeIndexOutcome, String> {
    use gitnexus_typescript::extractors::{try_init_ts_parser, TsLanguage};
    let ext = file.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    let mut parser = match ext.as_str() {
        "c" | "h" => gitnexus_c::extractors::try_init_c_parser(),
        "cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx" => {
            gitnexus_cpp::extractors::try_init_cpp_parser()
        }
        "m" | "mm" => gitnexus_objc::extractors::try_init_objc_parser(),
        "ets" => try_init_ts_parser(TsLanguage::TypeScript),
        _ => None,
    }
    .ok_or("unsupported native file")?;
    let tree = parser.parse(source, None).ok_or("parse failed")?;
    let root = tree.root_node();
    let mut error_ranges: Vec<(usize, usize, usize, usize, String)> = Vec::new();
    if root.is_error() || root.is_missing() {
        error_ranges.push((
            root.start_byte(),
            root.end_byte(),
            root.start_position().row + 1,
            root.start_position().column + 1,
            root.kind().to_string(),
        ));
    }
    let mut scan_stack = vec![root];
    while let Some(node) = scan_stack.pop() {
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            if child.is_error() || child.is_missing() {
                error_ranges.push((
                    child.start_byte(),
                    child.end_byte(),
                    child.start_position().row + 1,
                    child.start_position().column + 1,
                    child.kind().to_string(),
                ));
            }
            scan_stack.push(child);
        }
    }
    error_ranges.sort_by_key(|(s, e, _, _, _)| (*s, *e));
    error_ranges.dedup_by_key(|(s, e, _, _, _)| (*s, *e));
    let parse_errors: Vec<Value> = error_ranges
        .iter()
        .take(16)
        .map(|(_, _, line, col, kind)| json!({"line": line, "column": col, "kind": kind}))
        .collect();
    let parse_error_count = error_ranges.len();
    let mut facts: HashMap<String, Vec<Value>> = HashMap::new();
    let mut errors: HashMap<String, String> = HashMap::new();
    let mut clean_names: HashSet<String> = HashSet::new();
    // ERROR/MISSING 节点内出现的目标名称直接视为目标相关解析错误。
    for (s, e, line, col, _) in &error_ranges {
        if let Ok(text) = std::str::from_utf8(&source.as_bytes()[*s..*e]) {
            for name in identifier_tokens_in(text, names) {
                errors.entry(name.clone()).or_insert_with(|| {
                    format!("target token in partial parse error at {file}:{line}:{col}")
                });
            }
        }
    }
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        let line = n.start_position().row + 1;
        if n.kind() == "import_statement" {
            if n.children(&mut n.walk()).any(|part| part.kind() == "type") {
                continue;
            }
            let module = n
                .child_by_field_name("source")
                .and_then(|s| s.utf8_text(source.as_bytes()).ok())
                .unwrap_or("")
                .trim_matches(['\'', '"']);
            let mut todo = vec![n];
            while let Some(part) = todo.pop() {
                if part.kind() == "import_specifier" {
                    if let Ok(name) = part.utf8_text(source.as_bytes()) {
                        if names.contains(name) {
                            facts.entry(name.to_string()).or_default().push(
                                json!({"file":file,"line":line,"role":"namedImport","module":module}),
                            );
                        }
                    }
                }
                todo.extend(part.named_children(&mut part.walk()));
            }
            continue;
        }
        if matches!(n.kind(), "function_definition" | "declaration") {
            for decl in n.children_by_field_name("declarator", &mut n.walk()) {
                let mut ident = decl;
                while let Some(child) = ident.child_by_field_name("declarator").or_else(|| {
                    (ident.kind() == "parenthesized_declarator")
                        .then(|| ident.named_child(0))
                        .flatten()
                }) {
                    ident = child;
                }
                let Ok(name) = ident.utf8_text(source.as_bytes()) else {
                    continue;
                };
                if !names.contains(name) {
                    continue;
                }
                let name = name.to_string();
                let mut set_err = |reason: String, errors: &mut HashMap<String, String>| {
                    errors.entry(name.clone()).or_insert(reason);
                };
                // 目标声明节点自身含 ERROR/MISSING，或声明范围与文件内解析错误重叠，
                // 或祖先节点本身处于错误恢复区域：按目标相关解析错误阻断。
                let node_start = n.start_byte();
                let node_end = n.end_byte();
                let mut ancestor_bad = false;
                let mut p = n.parent();
                while let Some(parent) = p {
                    if parent.is_error() || parent.is_missing() {
                        ancestor_bad = true;
                        break;
                    }
                    p = parent.parent();
                }
                let overlapping = overlaps_parse_error(node_start, node_end, &error_ranges);
                if ancestor_bad || n.has_error() || overlapping.is_some() {
                    let where_pos = overlapping
                        .map(|(l, c)| format!("{file}:{l}:{c}"))
                        .unwrap_or_else(|| format!("{file}:{line}"));
                    set_err(
                        format!("target declaration affected by partial parse at {where_pos}"),
                        &mut errors,
                    );
                    continue;
                }
                if decl.kind() != "function_declarator"
                    || decl.child_by_field_name("declarator") != Some(ident)
                {
                    set_err(
                        format!(
                            "unsupported declarator: {file}:{}",
                            ident.start_position().row + 1
                        ),
                        &mut errors,
                    );
                    continue;
                }
                let line = ident.start_position().row + 1;
                let mut parent = n.parent();
                let mut linkage = false;
                let mut nested_bad = false;
                while let Some(p) = parent {
                    match p.kind() {
                        "translation_unit" | "declaration_list" => {}
                        "linkage_specification"
                            if p.child_by_field_name("value")
                                .and_then(|x| x.utf8_text(source.as_bytes()).ok())
                                == Some("\"C\"") =>
                        {
                            linkage = true
                        }
                        kind if safe_preproc_wrapper(
                            kind,
                            p.utf8_text(source.as_bytes()).unwrap_or(""),
                        ) => {}
                        _ => {
                            set_err(
                                format!("conditional or nested symbol: {file}:{line}"),
                                &mut errors,
                            );
                            nested_bad = true;
                            break;
                        }
                    }
                    parent = p.parent();
                }
                if nested_bad {
                    continue;
                }
                if matches!(ext.as_str(), "cpp" | "cc" | "cxx") && !linkage {
                    set_err("C++ linkage unproven".into(), &mut errors);
                    continue;
                }
                if n.named_children(&mut n.walk()).any(|k| {
                    k.kind() == "storage_class_specifier"
                        && k.utf8_text(source.as_bytes()) == Ok("static")
                }) {
                    set_err("internal linkage".into(), &mut errors);
                    continue;
                }
                let Some(ret) = n.child_by_field_name("type") else {
                    set_err("return type".into(), &mut errors);
                    continue;
                };
                let Ok(ret_text) = ret.utf8_text(source.as_bytes()) else {
                    set_err("return type".into(), &mut errors);
                    continue;
                };
                let Some(args) = decl.child_by_field_name("parameters") else {
                    set_err("parameters".into(), &mut errors);
                    continue;
                };
                let Ok(args_text) = args.utf8_text(source.as_bytes()) else {
                    set_err("parameters".into(), &mut errors);
                    continue;
                };
                let Some(sig) = signature(ret_text, args_text, false) else {
                    set_err("unsupported native signature".into(), &mut errors);
                    continue;
                };
                clean_names.insert(name.clone());
                facts.entry(name).or_default().push(json!({
                    "file": file,
                    "line": line,
                    "role": if n.kind() == "function_definition" { "definition" } else { "declaration" },
                    "signature": sig,
                    "externC": linkage,
                }));
            }
            continue;
        }
        stack.extend(n.named_children(&mut n.walk()));
    }
    // 坏文件中目标名称出现在代码区但没有取得任何干净声明/定义：无法排除目标
    // 声明被解析错误吞掉，按名称记录可定位错误，避免静默缺声明。
    if parse_error_count > 0 {
        let occurrences = code_token_occurrences(source, names);
        for (name, lines) in occurrences {
            if !clean_names.contains(&name) && !errors.contains_key(&name) {
                if let Some(line) = lines.first() {
                    errors.insert(
                        name.clone(),
                        format!(
                            "partial parse may hide target occurrence at {file}:{line} ({} error nodes)",
                            parse_error_count
                        ),
                    );
                }
            }
        }
    }
    Ok(NativeIndexOutcome {
        facts,
        name_errors: errors,
        parse_errors,
        parse_error_count,
    })
}

pub(crate) fn native(file: &str, source: &str, name: &str) -> Result<Vec<Value>> {
    use gitnexus_typescript::extractors::{try_init_ts_parser, TsLanguage};
    let ext = file.rsplit('.').next().unwrap_or("");
    let mut parser = match ext {
        "c" | "h" => gitnexus_c::extractors::try_init_c_parser(),
        "cpp" | "cc" => gitnexus_cpp::extractors::try_init_cpp_parser(),
        "m" => gitnexus_objc::extractors::try_init_objc_parser(),
        "ets" => try_init_ts_parser(TsLanguage::TypeScript),
        _ => None,
    }
    .ok_or("unsupported native file")?;
    let tree = parser.parse(source, None).ok_or("parse failed")?;
    if tree.root_node().has_error() {
        return Err(format!("partial parse: {file}").into());
    }
    let mut found = vec![];
    let mut stack = vec![tree.root_node()];
    while let Some(n) = stack.pop() {
        let line = n.start_position().row + 1;
        if n.kind() == "import_statement" {
            // 类型导入不会提供运行时值，按 AST 关键字排除。
            if n.children(&mut n.walk()).any(|part| part.kind() == "type") {
                continue;
            }
            // 仅证明命名导入，未取得运行时注册表，不能声称已动态绑定。
            let module = n
                .child_by_field_name("source")
                .and_then(|s| s.utf8_text(source.as_bytes()).ok())
                .unwrap_or("")
                .trim_matches(['\'', '"']);
            let mut todo = vec![n];
            while let Some(part) = todo.pop() {
                if part.kind() == "import_specifier" && part.utf8_text(source.as_bytes())? == name {
                    found.push(
                        json!({"file":file,"line":line,"role":"namedImport","module":module}),
                    );
                }
                todo.extend(part.named_children(&mut part.walk()));
            }
            continue;
        }
        if matches!(n.kind(), "function_definition" | "declaration") {
            // 同一条声明可有多个声明符，共享返回类型与存储修饰符。不能只看首项。
            for decl in n.children_by_field_name("declarator", &mut n.walk()) {
                let mut ident = decl;
                while let Some(child) = ident.child_by_field_name("declarator").or_else(|| {
                    (ident.kind() == "parenthesized_declarator")
                        .then(|| ident.named_child(0))
                        .flatten()
                }) {
                    ident = child;
                }
                if ident.utf8_text(source.as_bytes())? != name {
                    continue;
                }
                // 指针返回值、变量及复杂嵌套不能当成定宽整数函数。
                if decl.kind() != "function_declarator"
                    || decl.child_by_field_name("declarator") != Some(ident)
                {
                    return Err(format!(
                        "unsupported declarator: {file}:{}",
                        ident.start_position().row + 1
                    )
                    .into());
                }
                let line = ident.start_position().row + 1;
                let mut parent = n.parent();
                let mut linkage = false;
                while let Some(p) = parent {
                    match p.kind() {
                        "translation_unit" | "declaration_list" => {}
                        "linkage_specification"
                            if p.child_by_field_name("value")
                                .and_then(|x| x.utf8_text(source.as_bytes()).ok())
                                == Some("\"C\"") =>
                        {
                            linkage = true
                        }
                        _ => {
                            return Err(
                                format!("conditional or nested symbol: {file}:{line}").into()
                            )
                        }
                    }
                    parent = p.parent();
                }
                if matches!(ext, "cpp" | "cc") && !linkage {
                    return Err("C++ linkage unproven".into());
                }
                if n.named_children(&mut n.walk()).any(|k| {
                    k.kind() == "storage_class_specifier"
                        && k.utf8_text(source.as_bytes()) == Ok("static")
                }) {
                    return Err("internal linkage".into());
                }
                let ret = n
                    .child_by_field_name("type")
                    .ok_or("return type")?
                    .utf8_text(source.as_bytes())?;
                let args = decl
                    .child_by_field_name("parameters")
                    .ok_or("parameters")?
                    .utf8_text(source.as_bytes())?;
                let sig = signature(ret, args, false).ok_or("unsupported native signature")?;
                found.push(json!({"file":file,"line":line,"role":if n.kind()=="function_definition"{"definition"}else{"declaration"},"signature":sig,"externC":linkage}));
            }
            continue;
        }
        stack.extend(n.named_children(&mut n.walk()));
    }
    Ok(found)
}

pub fn run(path: &Path, name: &str) -> Result<Value> {
    let manifest: Value = serde_json::from_slice(&fs::read(path)?)?;
    let root = path
        .canonicalize()?
        .parent()
        .ok_or("manifest directory")?
        .to_owned();
    let graph = inspect_cangjie_project(&relative(&root, &manifest["project"])?)?;
    if !graph.analysis.complete {
        return Err("incomplete Cangjie project".into());
    }
    let candidates: Vec<_> = graph
        .nodes
        .iter()
        .filter(|n| n.label == name && n.properties["symbolKind"] == "function")
        .collect();
    let node = one(&candidates).ok_or("missing or ambiguous Cangjie function")?;
    let callers: Vec<_> = graph
        .edges
        .iter()
        .filter(|e| e.kind == EdgeKind::Calls && e.target_id == node.id)
        .map(|e| &e.source_id)
        .collect();
    let locations: Vec<_> = graph.nodes.iter().filter(|n| callers.contains(&&n.id))
        .map(|n|json!({"id":n.id,"file":n.properties["sourcePath"],"line":n.properties["startLine"]})).collect();
    let mut answer = resolve(&root, &manifest, name, &node.properties)?;
    answer["callers"] = json!(locations);
    answer["callerIds"] = json!(callers);
    Ok(answer)
}

/// 只核实清单范围内的外部符号和签名。清单映射不等于真实链接成功。
pub(crate) fn resolve(root: &Path, manifest: &Value, name: &str, props: &Value) -> Result<Value> {
    let links: Vec<_> = manifest["bindings"]
        .as_array()
        .ok_or("missing bindings")?
        .iter()
        .filter(|b| b["name"] == name)
        .collect();
    let binding = one(&links).ok_or("missing or ambiguous explicit binding")?;
    let external = match binding.get("externalName") {
        None => name,
        Some(v) => v
            .as_str()
            .filter(|n| !n.is_empty() && n.chars().all(|c| c == '_' || c.is_ascii_alphanumeric()))
            .ok_or("invalid external name")?,
    };
    if manifest["bindings"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|b| b.get("externalName").unwrap_or(&b["name"]) == external)
        .count()
        != 1
    {
        return Err("ambiguous external name".into());
    }
    let marker = props["abiMarker"].as_str().ok_or("missing foreign/@C")?;
    if !props["condition"].is_null()
        || marker != binding["marker"]
        || (marker == "foreign") != (props["declarationOnly"] == true)
    {
        return Err("conditional or mismatched ABI marker/body".into());
    }
    let (params, ret) = props["signature"]
        .as_str()
        .and_then(|s| s.split_once(")"))
        .ok_or("signature")?;
    let sig = signature(
        ret.trim().strip_prefix(':').ok_or("result")?,
        &format!("{params})"),
        true,
    )
    .ok_or("unsupported Cangjie signature")?;
    let mut facts = Vec::new();
    let files = manifest["files"].as_array().ok_or("missing files")?;
    if files.len() > 64 {
        return Err("binding scope exceeds 64 files".into());
    }
    let mut remaining = 8 * 1024 * 1024u64;
    for f in files {
        let path = relative(root, f)?;
        let meta = path.metadata()?;
        if !meta.is_file() {
            return Err("expected native file".into());
        }
        remaining = remaining
            .checked_sub(meta.len())
            .ok_or("native scope exceeds 8 MiB")?;
        facts.extend(native(
            f.as_str().ok_or("path")?,
            &fs::read_to_string(path)?,
            external,
        )?);
    }
    let by_role = |r: &str| facts.iter().filter(|f| f["role"] == r).collect::<Vec<_>>();
    let decl = by_role("declaration");
    let defs = by_role("definition");
    let definition = if marker == "foreign" {
        one(&defs).map(|d| &d["file"])
    } else if defs.is_empty() {
        Some(&props["sourcePath"])
    } else {
        None
    };
    if declaration_mismatch(&decl, binding)
        || definition != Some(&binding["definition"])
        || binding["signature"] != sig
        || decl.iter().chain(&defs).any(|f| f["signature"] != sig)
    {
        return Ok(
            json!({"status":"unknown","name":name,"missing":"unique matching declaration, definition and signature","native":facts,"cangjie":props}),
        );
    }
    let imports = by_role("namedImport");
    if let Some(mapping) = binding.get("arkts") {
        if !one(&imports)
            .is_some_and(|i| i["module"] == mapping["module"] && i["file"] == mapping["file"])
        {
            return Err("ArkTS named import not proven".into());
        }
    }
    Ok(
        json!({"status":"static_binding","externalName":external,"name":name,"binding":binding,"cangjie":props,"native":facts,
        "scope":"manifest files only","runtimeVerified":false,"unverified":["actual linker inputs","ArkTS runtime registration and conversion"]}),
    )
}
pub(crate) fn declaration_mismatch(decl: &[&Value], binding: &Value) -> bool {
    !one(decl).is_some_and(|d| d["file"] == binding["header"])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signature_supports_empty_single_multi_and_whitespace() {
        assert_eq!(signature("Int32", "()", true), Some("i32()".into()));
        assert_eq!(signature("Int32", "(   )", true), Some("i32()".into()));
        assert_eq!(
            signature("Int32", "(x: Int64)", true),
            Some("i32(i64)".into())
        );
        assert_eq!(
            signature("UInt32", "(a: Int32, b: Int64)", true),
            Some("u32(i32,i64)".into())
        );
        assert_eq!(signature("Int32", "(x: CPointer<UInt64>)", true), None);
        assert_eq!(signature("Int32", "(x: UInt64)", true), None);
        // C/ObjC: explicit (void) is zero args; bare () is not proven.
        assert_eq!(signature("int32_t", "(void)", false), Some("i32()".into()));
        assert_eq!(
            signature("int32_t", "( void )", false),
            Some("i32()".into())
        );
        assert_eq!(signature("int32_t", "()", false), None);
        assert_eq!(signature("int32_t", "(   )", false), None);
        assert_eq!(
            signature("int32_t", "(int64_t window_number)", false),
            Some("i32(i64)".into())
        );
        assert_eq!(signature("int32_t", "(uint64_t x)", false), None);
        assert_eq!(
            signature("int32_t", "(int64_t  window_number )", false),
            Some("i32(i64)".into())
        );
        // 指针、结构体、别名和未知返回类型保持 unsupported。
        assert_eq!(signature("int32_t", "(int32_t *p)", false), None);
        assert_eq!(signature("int32_t", "(MyAlias x)", false), None);
        assert_eq!(signature("int32_t", "(struct Widget x)", false), None);
        assert_eq!(signature("void", "(void)", false), None);
    }
}
