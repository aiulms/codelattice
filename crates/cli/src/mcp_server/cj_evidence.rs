//! 在选定项目的静态图上按需核实声明，绝不写回 CALLS。
use super::*;

fn unknown(reason: &str) -> Value {
    json!({"status":"unknown","missing":reason,"runtimeVerified":false})
}

fn named<'a>(gv: &'a GraphView, name: &str) -> Vec<&'a Value> {
    gv.symbols_by_name
        .get(&name.to_lowercase())
        .into_iter()
        .flatten()
        .map(Arc::as_ref)
        .filter(|n| node_display_name(n) == name)
        .collect()
}

pub(super) fn query(
    cache: &mut McpCache,
    root: &Path,
    lang: &str,
    params: &Value,
) -> Result<Value, Value> {
    if lang != "cangjie" {
        return Ok(unknown("Use language=cangjie with an exact name or ID"));
    }
    let q = ["name", "symbol", "query"]
        .iter()
        .find_map(|k| params[*k].as_str())
        .unwrap_or("");
    let (gv, raw, meta, _) = get_scoped_analysis(cache, root, lang, params)?;
    let report = raw.get("analysis").unwrap_or(&raw["graph"]["analysis"]);
    if meta["freshness"] != "fresh_snapshot" {
        return Ok(unknown("Stale graph. Retry project job"));
    }
    let targets = if q.starts_with("sym:") {
        gv.nodes_by_id.get(q).map(Arc::as_ref).into_iter().collect()
    } else {
        named(&gv, q)
    };
    let [node] = targets.as_slice() else {
        let mut answer = unknown("Use one exact declaration ID");
        answer["total"] = json!(targets.len());
        answer["candidates"] = json!(targets
            .iter()
            .take(10)
            .map(|n| symbol_candidate_card(n))
            .collect::<Vec<_>>());
        return Ok(answer);
    };
    let mut answer = if named(&gv, &node_display_name(node)).len() != 1 {
        unknown("Conflicting names. No unique static association")
    } else if node_symbol_kind(node) == "interface" {
        implementations(root, &gv, node)
    } else if node["properties"]["abiMarker"].is_string() {
        binding(root, node, &gv)
    } else {
        registrations(root, &gv, node)
    };
    answer["analysisComplete"] = report["complete"].clone();
    if report["complete"] != true {
        // 部分图还能定位声明和注册表达式，但缺失文件可能包含冲突。
        answer["status"] = json!("unknown");
        answer["coverageGap"] = json!({"reason":"Partial graph. Check failed files for conflicting declarations.","failedFileCount":report["failedFiles"].as_array().map_or(0,Vec::len),"examples":report["failedFiles"].as_array().into_iter().flatten().take(3).collect::<Vec<_>>()});
    }
    answer["symbol"] = symbol_candidate_card(node);
    answer["runtimeVerified"] = json!(false);
    answer["freshness"] = meta["freshness"].clone();
    Ok(answer)
}

fn local<'a>(gv: &'a GraphView, node: &'a Value) -> impl Iterator<Item = &'a Value> {
    gv.nodes_by_id
        .values()
        .map(Arc::as_ref)
        .filter(move |n| n["properties"]["sourcePath"] == node["properties"]["sourcePath"])
}

#[cfg_attr(not(feature = "tree-sitter-cangjie"), allow(unused_variables))]
fn implementations(root: &Path, gv: &GraphView, interface: &Value) -> Value {
    let name = node_display_name(interface);
    let mut classes = Vec::new();
    let mut methods: HashMap<String, Vec<&Value>> = HashMap::new();
    // 跨文件只列单模块内声明同包的候选，不能把同名类型推成已验证的实现。
    #[cfg(feature = "tree-sitter-cangjie")]
    let single = gitnexus_cangjie::manifest::resolve_workspace_manifest(root)
        .is_ok_and(|w| w.root.package.is_some() && w.root.workspace.is_none());
    #[cfg(not(feature = "tree-sitter-cangjie"))]
    let single = false;
    let ip = &interface["properties"];
    for n in gv.nodes_by_id.values().map(Arc::as_ref).filter(|n| {
        let p = &n["properties"];
        p["sourcePath"] == ip["sourcePath"]
            || (single
                && ip["package"].is_string()
                && p["package"] == ip["package"]
                && ip["visibility"] == "public")
    }) {
        let p = &n["properties"];
        if let Some(owner) = p["ownerName"].as_str() {
            methods.entry(owner.to_string()).or_default().push(n);
        } else if p["declaredBases"]
            .as_array()
            .is_some_and(|v| v.iter().any(|b| b == &name))
        {
            classes.push(n)
        }
    }
    classes.sort_by_key(|n| (node_source_path(n), node_line_start(n)));
    let Some(required) = methods.get_mut(&name) else {
        return unknown("No interface method declarations in this file");
    };
    required.sort_by_key(|n| node_line_start(n));
    let required = required.clone();
    let mut rows = Vec::new();
    let total = classes.len() * required.len();
    if total == 0 {
        return unknown("No explicit base in scope. Check imports and other files");
    }
    for class in classes {
        let owner = node_display_name(class);
        let members = methods.get(&owner);
        for decl in &required {
            if rows.len() == 24 {
                break;
            }
            let method = node_display_name(decl);
            let expected = format!("{owner}.{}", method.rsplit('.').next().unwrap());
            let mut found: Vec<_> = members
                .into_iter()
                .flatten()
                .copied()
                .filter(|n| node_display_name(n) == expected)
                .collect();
            found.sort_by_key(|n| node_line_start(n));
            let sig = &decl["properties"]["signature"];
            // 只对比原文，不猜条件是否相交，不把未声明说成未继承。
            let status = if named(gv, &owner).len() != 1
                || !sig.is_string()
                || !decl["properties"]["condition"].is_null()
            {
                "unknown"
            } else {
                match found.as_slice() {
                    [] => "missing_declared_method",
                    [m] if m["properties"]["condition"] != class["properties"]["condition"]
                        || m["properties"]["declarationOnly"] == true
                        || !m["properties"]["signature"].is_string() =>
                    {
                        "unknown"
                    }
                    [m] if m["properties"]["signature"] == *sig => "signature_match",
                    [_] => "signature_mismatch",
                    _ => "unknown",
                }
            };
            rows.push(json!({"status":status,"type":symbol_candidate_card(class),"required":symbol_candidate_card(decl),
                "candidateCount":found.len(),"methods":found.iter().take(4).map(|n|symbol_candidate_card(n)).collect::<Vec<_>>()}));
        }
    }
    json!({"status":"possible","scope":"Explicit bases in file or public interface in same package of single module. Literal signatures only. Check inheritance, conditions and overloads manually.","implementations":rows,"total":total,"truncated":rows.len()<total})
}

#[cfg(all(
    feature = "tree-sitter-cangjie",
    feature = "tree-sitter-c",
    feature = "tree-sitter-cpp",
    feature = "tree-sitter-objc",
    feature = "tree-sitter-arkts"
))]
fn binding(root: &Path, node: &Value, gv: &GraphView) -> Value {
    let file = root.join("bindings.json");
    let Ok(m) = file.symlink_metadata() else {
        return unknown("Provide bindings.json in this project root");
    };
    if !m.is_file() || m.len() > 262144 {
        return unknown("Expected regular bindings.json up to 256 KiB");
    }
    let Some(manifest) = std::fs::read(file)
        .ok()
        .and_then(|v| serde_json::from_slice::<Value>(&v).ok())
    else {
        return unknown("Invalid bindings.json");
    };
    if manifest["project"] != "." {
        return unknown("bindings.json project must be . for this root");
    }
    let mut answer = match crate::native_bindings::resolve(
        root,
        &manifest,
        &node_display_name(node),
        &node["properties"],
    ) {
        Ok(v) => v,
        Err(e) => return unknown(&e.to_string()),
    };
    answer.as_object_mut().unwrap().remove("cangjie");
    answer["basis"] = json!(
        "bindings.json + source declarations, external name mapping is manifest evidence only"
    );
    let callers = gv
        .incoming
        .get(node["id"].as_str().unwrap_or(""))
        .into_iter()
        .flatten()
        .filter(|e| e["type"] == "CALLS")
        .filter_map(|e| gv.nodes_by_id.get(e["source"].as_str()?))
        .collect::<Vec<_>>();
    answer["callerCount"] = json!(callers.len());
    answer["callers"] = json!(callers
        .iter()
        .take(8)
        .map(|n| symbol_candidate_card(n))
        .collect::<Vec<_>>());
    answer
}
#[cfg(not(all(
    feature = "tree-sitter-cangjie",
    feature = "tree-sitter-c",
    feature = "tree-sitter-cpp",
    feature = "tree-sitter-objc",
    feature = "tree-sitter-arkts"
)))]
fn binding(_: &Path, _: &Value, _: &GraphView) -> Value {
    unknown("Build with the development native language features")
}

fn registrations(root: &Path, gv: &GraphView, node: &Value) -> Value {
    let path = root.join(node_source_path(node));
    if !path.canonicalize().is_ok_and(|p| p.starts_with(root))
        || !path
            .metadata()
            .is_ok_and(|m| m.is_file() && m.len() <= 262144)
    {
        return unknown("Expected project source up to 256 KiB");
    }
    let Ok(source) = std::fs::read_to_string(path) else {
        return unknown("Cannot read source");
    };
    let lines: Vec<_> = source.lines().collect();
    let mut rows = Vec::new();
    let mut total = 0;
    // 限定无参数顶层函数的单语句体，排除局部变量、形参遮蔽、字符串、成员调用与闭包。
    // 只证明实参传递。注册者保存或执行该函数均未经验证。
    let plain = |n: &Value| {
        node_symbol_kind(n) == "function"
            && n["properties"]["condition"].is_null()
            && n["properties"]["declarationOnly"] != true
            && n["properties"]["abiMarker"].is_null()
            && named(gv, &node_display_name(n)).len() == 1
    };
    let unit = |n: &Value| n["properties"]["signature"] == "(): Unit" && plain(n);
    for site in local(gv, node).filter(|s| unit(s)) {
        let start = node_line_start(site) as usize;
        let end = site["properties"]["endLine"].as_u64().unwrap_or(0) as usize;
        if start == 0 || end < start || end > lines.len() || end - start > 16 {
            continue;
        }
        let text = lines[start - 1..end].join("\n");
        let Some((header, body)) = text.split_once('{') else {
            continue;
        };
        if !header
            .trim_end()
            .ends_with(&format!("func {}(): Unit", node_display_name(site)))
        {
            continue;
        }
        let Some(expr) = body.trim().strip_suffix('}').map(str::trim) else {
            continue;
        };
        let Some((reg, arg)) = expr.strip_suffix(')').and_then(|s| s.split_once('(')) else {
            continue;
        };
        let (reg, arg) = (reg.trim(), arg.trim());
        if arg.is_empty()
            || !reg.starts_with("register")
            || !arg.chars().all(|c| c.is_alphanumeric() || c == '_')
        {
            continue;
        }
        let a = named(gv, reg);
        let b = named(gv, arg);
        let ([registrar], [callback]) = (a.as_slice(), b.as_slice()) else {
            continue;
        };
        if node_source_path(registrar) != node_source_path(site)
            || !plain(registrar)
            || !unit(callback)
            || node_source_path(callback) != node_source_path(site)
            || !registrar["properties"]["signature"]
                .as_str()
                .is_some_and(|s| s.ends_with(": () -> Unit): Unit") && !s.contains(','))
        {
            continue;
        }
        if ![site, *registrar, *callback]
            .iter()
            .any(|n| n["id"] == node["id"])
        {
            continue;
        }
        let edges = gv.edges_from(site["id"].as_str().unwrap_or(""), Some("CALLS"));
        if edges.len() != 1 || edges[0]["target"] != registrar["id"] {
            continue;
        }
        total += 1;
        rows.push(json!({"line":start+text[..text.find(expr).unwrap()].matches('\n').count(),
            "site":symbol_candidate_card(site),"registrar":symbol_candidate_card(registrar),"callback":symbol_candidate_card(callback)}));
    }
    if total == 0 {
        return unknown("No proven direct registration. Check same-file register*(callback), signatures, shadowing and conditions");
    }
    rows.sort_by_key(|r| r["line"].as_u64());
    rows.truncate(16);
    json!({"status":"static_argument","registrations":rows,"total":total,"truncated":total>16,"scope":"Same-file single-statement register*(callback) only. Storage and invocation unknown"})
}
