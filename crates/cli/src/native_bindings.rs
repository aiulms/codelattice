use gitnexus_cangjie::graph::{inspect_cangjie_project, EdgeKind};
use serde_json::{json, Value};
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
fn scalar(t: &str, cj: bool) -> Option<&'static str> {
    match (t.trim(), cj) {
        ("Int32", true) | ("int32_t", false) => Some("i32"),
        ("Int64", true) | ("int64_t", false) => Some("i64"),
        ("UInt32", true) | ("uint32_t", false) => Some("u32"),
        _ => None,
    }
}
fn signature(ret: &str, list: &str, cj: bool) -> Option<String> {
    let mut args = Vec::new();
    for arg in list.strip_prefix('(')?.strip_suffix(')')?.split(',') {
        let ty = if cj {
            arg.split_once(':')?.1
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
    Some(format!("{}({})", scalar(ret, cj)?, args.join(",")))
}

fn native(file: &str, source: &str, name: &str) -> Result<Vec<Value>> {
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
fn declaration_mismatch(decl: &[&Value], binding: &Value) -> bool {
    !one(decl).is_some_and(|d| d["file"] == binding["header"])
}
