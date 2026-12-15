//! 分析结果 → 查询投影的单一收口点。
//!
//! 各语言 emitter 的节点形状不一致：Rust/TS 用 `label = "symbol"` +
//! `properties.symbolKind/sourcePath`，仓颉用 `kind = "symbol"` +
//! `label = <name>` + PascalCase `properties.kind` + `DEFINES` edge 才能
//! 找回所属文件。CLI profile、CLI symbol 查询与 MCP GraphView 必须共用
//! 同一套识别/归一化规则，否则会出现“完整图有符号、symbols profile 为 0”。

use serde_json::{json, Value};
use std::collections::BTreeMap;

pub(crate) const UNKNOWN_VISIBILITY: &str = "unknown";

/// 符号节点识别：kind 或 label 任一为 symbol 即可。
///
/// 不能用 symbolKind 白名单判断身份——仓颉把种类放在 PascalCase 的
/// `properties.kind`，Rust 把身份放在 label；白名单会漏掉整个语言。
pub(crate) fn is_symbol_node(node: &Value) -> bool {
    let kind_symbol = node
        .get("kind")
        .and_then(Value::as_str)
        .map(|k| k.eq_ignore_ascii_case("symbol"))
        .unwrap_or(false);
    let label_symbol = node
        .get("label")
        .and_then(Value::as_str)
        .map(|l| l.eq_ignore_ascii_case("symbol"))
        .unwrap_or(false);
    kind_symbol || label_symbol
}

/// 把各语言的 symbol kind 归一化到稳定的 kebab/lowercase 词表。
pub(crate) fn normalize_symbol_kind(raw: &str) -> String {
    let compact: String = raw
        .chars()
        .filter(|c| *c != '-' && *c != '_' && !c.is_whitespace())
        .collect::<String>()
        .to_ascii_lowercase();
    match compact.as_str() {
        "function" => "function",
        "method" => "method",
        "associatedfunction" => "associated-function",
        "constructor" | "init" => "init",
        "class" => "class",
        "struct" => "struct",
        "enum" => "enum",
        "enumarant" | "enumvariant" => "enum-variant",
        "interface" | "trait" => "interface",
        "typealias" => "type-alias",
        "const" | "constant" => "const",
        "static" => "static",
        "macro" | "macrodefinition" => "macro",
        "module" => "module",
        "impl" | "implblock" => "impl-block",
        "union" => "union",
        "typedef" => "type-alias",
        _ => return raw.trim().to_ascii_lowercase(),
    }
    .to_string()
}

/// 可见性归一化：public-only 只认 `public`。
///
/// `pub(crate)` / `internal` 都不是对外公开；未知保持 unknown，绝不
/// 默认成 public 或 private。
pub(crate) fn normalize_visibility(raw: Option<&str>) -> String {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return UNKNOWN_VISIBILITY.to_string();
    };
    match raw.to_ascii_lowercase().replace('_', "-").as_str() {
        "public" | "pub" | "exported" => "public".to_string(),
        "private" | "priv" => "private".to_string(),
        "protected" => "protected".to_string(),
        "internal" | "pub-crate" | "crate" | "package" => "internal".to_string(),
        "unknown" | "unspecified" => UNKNOWN_VISIBILITY.to_string(),
        other => other.to_string(),
    }
}

pub(crate) fn is_public_visibility(raw: &str) -> bool {
    normalize_visibility(Some(raw)) == "public"
}

fn strip_file_prefix(value: &str) -> String {
    value
        .strip_prefix("file:")
        .unwrap_or(value)
        .trim_start_matches('/')
        .to_string()
}

fn edge_kind(edge: &Value) -> &str {
    edge.get("type")
        .and_then(Value::as_str)
        .or_else(|| edge.get("kind").and_then(Value::as_str))
        .unwrap_or("")
}

fn edge_endpoint<'a>(edge: &'a Value, keys: &[&str]) -> &'a str {
    keys.iter()
        .find_map(|key| edge.get(*key).and_then(Value::as_str))
        .unwrap_or("")
}

/// 从源文件节点和 `DEFINES` edge 建立 symbol id → 相对文件路径的归属表。
fn build_file_ownership(result: &Value) -> BTreeMap<String, String> {
    let nodes = result
        .get("graph")
        .and_then(|g| g.get("nodes"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let mut file_by_id: BTreeMap<String, String> = BTreeMap::new();
    for node in &nodes {
        let kind = node.get("kind").and_then(Value::as_str).unwrap_or("");
        let label = node.get("label").and_then(Value::as_str).unwrap_or("");
        let is_file = kind.eq_ignore_ascii_case("sourceFile")
            || kind.eq_ignore_ascii_case("source-file")
            || kind.eq_ignore_ascii_case("file")
            || label.eq_ignore_ascii_case("source-file");
        if !is_file {
            continue;
        }
        let path = node["properties"]["path"]
            .as_str()
            .or_else(|| node["properties"]["sourcePath"].as_str())
            .or_else(|| node.get("path").and_then(Value::as_str))
            .map(strip_file_prefix)
            .or_else(|| {
                node.get("id")
                    .and_then(Value::as_str)
                    .map(strip_file_prefix)
            })
            .unwrap_or_default();
        if let Some(id) = node.get("id").and_then(Value::as_str) {
            file_by_id.insert(id.to_string(), path);
        }
    }

    let edges = result
        .get("graph")
        .and_then(|g| g.get("edges"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut owner_by_symbol: BTreeMap<String, String> = BTreeMap::new();
    for edge in &edges {
        if !edge_kind(edge).eq_ignore_ascii_case("defines") {
            continue;
        }
        let source = edge_endpoint(edge, &["source", "sourceId"]);
        let target = edge_endpoint(edge, &["target", "targetId"]);
        if source.is_empty() || target.is_empty() {
            continue;
        }
        let path = file_by_id
            .get(source)
            .cloned()
            .unwrap_or_else(|| strip_file_prefix(source));
        owner_by_symbol.entry(target.to_string()).or_insert(path);
    }
    owner_by_symbol
}

fn symbol_name(node: &Value) -> String {
    node["properties"]["name"]
        .as_str()
        .map(str::to_string)
        .or_else(|| {
            node.get("label").and_then(Value::as_str).and_then(|label| {
                if label.eq_ignore_ascii_case("symbol") || label.contains('/') {
                    None
                } else {
                    Some(label.to_string())
                }
            })
        })
        .or_else(|| {
            node.get("id").and_then(Value::as_str).and_then(|id| {
                id.rsplit("::")
                    .next()
                    .or_else(|| id.rsplit(':').next())
                    .map(str::to_string)
            })
        })
        .unwrap_or_default()
}

fn symbol_owner(props: &Value, kind: &str, name: &str) -> Option<String> {
    if let Some(owner) = props.get("ownerName").and_then(Value::as_str) {
        if !owner.is_empty() {
            return Some(owner.to_string());
        }
    }
    // Objective-C 节点用 `owner` 表示所属 class/protocol；category 节点
    // owner 为被扩展类。语义与 Rust 的 ownerName 相同，可直接投影。
    if let Some(owner) = props.get("owner").and_then(Value::as_str) {
        if !owner.is_empty() {
            return Some(owner.to_string());
        }
    }
    if let Some(target) = props
        .get("implDetails")
        .and_then(|d| d.get("implTarget"))
        .and_then(Value::as_str)
    {
        if !target.is_empty() {
            return Some(target.to_string());
        }
    }
    if matches!(kind, "init" | "method" | "associated-function") {
        if let Some((owner, _)) = name.rsplit_once('.') {
            return Some(owner.to_string());
        }
    }
    None
}

/// 从完整分析结果构造规整的符号集合。
///
/// 输出按 (file, line, kind, name, id) 确定性排序；同 id 只保留一条。
pub(crate) fn extract_symbols_from_result(result: &Value) -> Vec<Value> {
    let nodes = result
        .get("graph")
        .and_then(|g| g.get("nodes"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let ownership = build_file_ownership(result);

    let mut records: BTreeMap<String, Value> = BTreeMap::new();
    for node in &nodes {
        if !is_symbol_node(node) {
            continue;
        }
        let props = &node["properties"];
        let id = node
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if id.is_empty() {
            continue;
        }
        let name = symbol_name(node);
        let raw_kind = props["symbolKind"]
            .as_str()
            .or_else(|| props["kind"].as_str())
            .or_else(|| {
                let kind = node.get("kind").and_then(Value::as_str).unwrap_or("");
                if kind.eq_ignore_ascii_case("symbol") {
                    None
                } else {
                    Some(kind)
                }
            })
            .unwrap_or("symbol");
        let kind = normalize_symbol_kind(raw_kind);
        let file = props["sourcePath"]
            .as_str()
            .or_else(|| node.get("file").and_then(Value::as_str))
            .map(strip_file_prefix)
            .or_else(|| props["fileId"].as_str().map(strip_file_prefix))
            .or_else(|| ownership.get(&id).cloned())
            .unwrap_or_default();
        let line = props["lineStart"]
            .as_u64()
            .or_else(|| props["startLine"].as_u64())
            .or_else(|| node.get("startLine").and_then(Value::as_u64));
        let end_line = props["lineEnd"]
            .as_u64()
            .or_else(|| props["endLine"].as_u64())
            .or_else(|| node.get("endLine").and_then(Value::as_u64));
        let visibility_raw = props["visibility"].as_str();
        let visibility = normalize_visibility(visibility_raw);
        let declared_visibility = props["declaredVisibility"]
            .as_str()
            .map(|v| normalize_visibility(Some(v)))
            .unwrap_or_else(|| visibility.clone());
        let visibility_source =
            props["visibilitySource"]
                .as_str()
                .unwrap_or(if visibility_raw.is_some() {
                    "explicit"
                } else {
                    "unknown"
                });
        let module_path = props["modulePath"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(&file)
            .to_string();
        let owner = symbol_owner(props, &kind, &name);
        let package_name = props["packageName"]
            .as_str()
            .or_else(|| props["package"].as_str())
            .unwrap_or("");

        let mut record = json!({
            "id": id,
            "name": name,
            "kind": kind,
            "rawKind": raw_kind,
            "file": file,
            "line": line,
            "endLine": end_line,
            "modulePath": module_path,
            "visibility": visibility,
            "declaredVisibility": declared_visibility,
            "visibilitySource": visibility_source,
            "owner": owner,
            "packageName": package_name
        });
        // 保留仓颉条件与显式声明，候选关系不折算为调用。
        for key in [
            "condition",
            "declaredBases",
            "abiMarker",
            "declarationOnly",
            "signature",
            "unresolvedCalls",
            "possibleCallerIds",
        ] {
            if let Some(v) = props.get(key) {
                record[key] = v.clone();
            }
        }
        // ObjC 语言事实：selector/声明-定义关系/头文件证据。其他语言没有这些
        // 字段时不输出，保持既有投影字段兼容。
        for key in [
            "selector",
            "selectorParts",
            "isClassMethod",
            "declarationKind",
            "category",
            "pairedSymbolId",
            "ambiguous",
            "apiSurfaceEvidence",
            "superclass",
            "typeText",
            "getter",
            "setter",
            "parameterCount",
        ] {
            if let Some(value) = props.get(key) {
                if !value.is_null() {
                    record[key] = value.clone();
                }
            }
        }
        records.insert(id.clone(), record);
    }

    let mut symbols: Vec<Value> = records.into_values().collect();
    sort_symbols(&mut symbols);
    symbols
}

/// 确定性排序：file → line → kind → name → id。
pub(crate) fn sort_symbols(symbols: &mut [Value]) {
    symbols.sort_by(|a, b| {
        (
            a["file"].as_str().unwrap_or(""),
            a["line"].as_u64().unwrap_or(0),
            a["kind"].as_str().unwrap_or(""),
            a["name"].as_str().unwrap_or(""),
            a["id"].as_str().unwrap_or(""),
        )
            .cmp(&(
                b["file"].as_str().unwrap_or(""),
                b["line"].as_u64().unwrap_or(0),
                b["kind"].as_str().unwrap_or(""),
                b["name"].as_str().unwrap_or(""),
                b["id"].as_str().unwrap_or(""),
            ))
    });
}

/// 分析实际覆盖的源文件集合：优先 sourceFile 节点，缺失时回退到符号
/// 所属文件。用于与 inspect 的可见文件清单做差集解释。
pub(crate) fn extract_analyzed_files(result: &Value) -> Vec<String> {
    let mut files: BTreeMap<String, ()> = BTreeMap::new();
    if let Some(nodes) = result
        .get("graph")
        .and_then(|g| g.get("nodes"))
        .and_then(Value::as_array)
    {
        for node in nodes {
            let kind = node.get("kind").and_then(Value::as_str).unwrap_or("");
            let label = node.get("label").and_then(Value::as_str).unwrap_or("");
            let is_file = kind.eq_ignore_ascii_case("sourceFile")
                || kind.eq_ignore_ascii_case("source-file")
                || kind.eq_ignore_ascii_case("file")
                || label.eq_ignore_ascii_case("source-file");
            if !is_file {
                continue;
            }
            let path = node["properties"]["path"]
                .as_str()
                .or_else(|| node["properties"]["sourcePath"].as_str())
                .or_else(|| node.get("path").and_then(Value::as_str))
                .or_else(|| node.get("id").and_then(Value::as_str))
                .map(strip_file_prefix)
                .unwrap_or_default();
            if !path.is_empty() {
                files.insert(path, ());
            }
        }
    }
    if files.is_empty() {
        for symbol in extract_symbols_from_result(result) {
            if let Some(file) = symbol["file"].as_str().filter(|f| !f.is_empty()) {
                files.insert(file.to_string(), ());
            }
        }
    }
    files.into_keys().collect()
}

/// modules 的分组语义固定为 **file-level**：一个源文件 = 一个 module 行。
pub(crate) fn extract_modules_from_result(result: &Value) -> Vec<Value> {
    let symbols = extract_symbols_from_result(result);
    let mut module_map: BTreeMap<String, (u64, u64, u64)> = BTreeMap::new();
    for symbol in &symbols {
        let file = symbol["file"].as_str().unwrap_or("").to_string();
        if file.is_empty() {
            continue;
        }
        let entry = module_map.entry(file).or_insert((0, 0, 0));
        entry.0 += 1;
        match symbol["visibility"].as_str().unwrap_or(UNKNOWN_VISIBILITY) {
            "public" => entry.1 += 1,
            UNKNOWN_VISIBILITY => entry.2 += 1,
            _ => {}
        }
    }

    let mut modules: Vec<Value> = module_map
        .into_iter()
        .map(|(module, (symbol_count, public_count, unknown_count))| {
            json!({
                "module": module,
                "fileCount": 1,
                "symbolCount": symbol_count,
                "publicSymbolCount": public_count,
                "unknownVisibilityCount": unknown_count,
                "riskHints": [],
                "readFirst": false
            })
        })
        .collect();
    modules.sort_by(|a, b| {
        b["symbolCount"]
            .as_u64()
            .unwrap_or(0)
            .cmp(&a["symbolCount"].as_u64().unwrap_or(0))
            .then_with(|| {
                a["module"]
                    .as_str()
                    .unwrap_or("")
                    .cmp(b["module"].as_str().unwrap_or(""))
            })
    });
    modules
}

/// 把共享投影字段合并回原始节点，供 MCP GraphView 等消费者使用。
/// 只补缺失的别名字段，不删除 emitter 原始字段。
pub(crate) fn apply_projection_to_node(node: &Value, symbol: &Value) -> Value {
    let mut out = node.clone();
    let Some(obj) = out.as_object_mut() else {
        return out;
    };
    let Some(props) = obj.get_mut("properties").and_then(Value::as_object_mut) else {
        return out;
    };
    let mappings = [
        ("name", "name"),
        ("symbolKind", "kind"),
        ("sourcePath", "file"),
        ("lineStart", "line"),
        ("lineEnd", "endLine"),
        ("visibility", "visibility"),
        ("declaredVisibility", "declaredVisibility"),
        ("visibilitySource", "visibilitySource"),
        ("ownerName", "owner"),
    ];
    for (field, projected_field) in mappings {
        if props.get(field).is_none() {
            let projected = &symbol[projected_field];
            if !projected.is_null() {
                props.insert(field.to_string(), projected.clone());
            }
        }
    }
    if props.get("modulePath").is_none() {
        if let Some(module_path) = symbol["modulePath"].as_str() {
            props.insert(
                "modulePath".to_string(),
                Value::String(module_path.to_string()),
            );
        }
    }
    out
}

/// MCP/CLI 共用的查询分词；分隔符、camelCase/acronym 边界与 MCP 保持一致。
pub(crate) fn tokenize_for_match(input: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut buf = String::new();
    let chars: Vec<char> = input.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        let prev = if i == 0 {
            None
        } else {
            chars.get(i - 1).copied()
        };
        let next = chars.get(i + 1).copied();
        let is_sep = matches!(
            c,
            ' ' | '\t' | '\n' | '\r' | '_' | '-' | ':' | '.' | '/' | '\\'
        );
        let camel_split =
            c.is_ascii_uppercase() && prev.map(|p| p.is_ascii_lowercase()).unwrap_or(false);
        let acronym_split = c.is_ascii_uppercase()
            && prev.map(|p| p.is_ascii_uppercase()).unwrap_or(false)
            && next.map(|n| n.is_ascii_lowercase()).unwrap_or(false);
        if is_sep {
            if !buf.is_empty() {
                out.push(std::mem::take(&mut buf).to_lowercase());
            }
            continue;
        }
        if camel_split || acronym_split {
            if !buf.is_empty() {
                out.push(std::mem::take(&mut buf).to_lowercase());
            }
        }
        buf.push(c);
    }
    if !buf.is_empty() {
        out.push(buf.to_lowercase());
    }
    out.retain(|token| token.len() >= 2);
    out
}

/// 查询文本归一化：调用写法 `foo()` 与裸名 `foo` 等价。
pub(crate) fn normalize_query_text(query: &str) -> String {
    let mut query = query.trim();
    while let Some(stripped) = query.strip_suffix("()") {
        query = stripped.trim_end();
    }
    query.trim_end_matches('(').trim().to_string()
}

/// CLI symbols 与 MCP symbol search 共用的查询匹配。
///
/// 覆盖：裸名、调用写法 `foo()`、限定名 `Owner.method` / `module.Type`、
/// 符号 ID、多 token 覆盖。两边必须调用本函数，禁止各自实现一套。
pub(crate) fn symbol_matches_query(symbol: &Value, query: &str) -> bool {
    let query = normalize_query_text(query);
    if query.is_empty() {
        return true;
    }
    let query_lower = query.to_lowercase();
    let name = symbol["name"].as_str().unwrap_or("");
    let owner = symbol["owner"].as_str().unwrap_or("");
    let module = symbol["modulePath"].as_str().unwrap_or("");
    let package = symbol["packageName"].as_str().unwrap_or("");
    let id = symbol["id"].as_str().unwrap_or("");
    let kind = symbol["kind"].as_str().unwrap_or("");
    let file = symbol["file"].as_str().unwrap_or("");

    // 包名只参与多 token 覆盖，不参与限定名：包名常含查询子串，
    // 用它拼 `package.name` 会把无关模块也命中（如 same-names.alpha）。
    let qualified = [
        format!("{owner}.{name}"),
        format!("{module}.{name}"),
        format!("{module}::{name}"),
    ];
    if name.eq_ignore_ascii_case(&query)
        || name.to_lowercase().contains(&query_lower)
        // ID 是唯一标识，只做精确匹配；子串匹配会因包名/路径片段误伤。
        || id.eq_ignore_ascii_case(&query)
        || qualified
            .iter()
            .any(|candidate| candidate.to_lowercase().contains(&query_lower))
    {
        return true;
    }

    let tokens = tokenize_for_match(&query);
    if tokens.len() >= 2 {
        let haystack = format!(
            "{} {} {} {} {} {} {}",
            name, kind, file, owner, module, package, id
        )
        .to_lowercase();
        return tokens.iter().all(|token| haystack.contains(token));
    }
    false
}

pub(crate) fn count_unknown_visibility(symbols: &[Value]) -> u64 {
    symbols
        .iter()
        .filter(|s| s["visibility"].as_str() == Some(UNKNOWN_VISIBILITY))
        .count() as u64
}

pub(crate) fn count_public(symbols: &[Value]) -> u64 {
    symbols
        .iter()
        .filter(|s| s["visibility"].as_str() == Some("public"))
        .count() as u64
}

/// 项目边界 → 结果契约 `scopeSelection`。
///
/// 关键约束：即使 `excludedSourcePrefixes` 为空，只要派生出了项目身份，
/// 也必须显式声明作用域；`null` 会被误读为“无需边界”。无唯一项目身份时
/// 声明 repository/unknown 范围，不能冒充选中项目查询。
pub(crate) fn project_scope_selection_json(
    boundary: &gitnexus_workspace_model::ProjectSourceBoundary,
) -> Value {
    let project_scoped = boundary.project.is_some()
        && matches!(
            boundary.scope.as_str(),
            "single-project" | "workspace-root-package"
        );
    if project_scoped {
        return json!({
            "kind": "project-source-boundary",
            "scope": boundary.scope,
            "basis": boundary.basis,
            "projectIdentity": boundary.project,
            "excludedSourcePrefixes": boundary.excluded_prefixes,
            "explanation": "Query projection is restricted to the derived project's source boundary; nested independent projects are excluded even when no workspace routing occurred."
        });
    }
    json!({
        "kind": if boundary.scope == "workspace" { "repository-scope" } else { "unknown-scope" },
        "scope": boundary.scope,
        "basis": boundary.basis,
        "projectIdentity": Value::Null,
        "excludedSourcePrefixes": boundary.excluded_prefixes,
        "explanation": "No single project identity could be derived for this root; results cover the requested root as reported and do not claim a selected-project scope."
    })
}

/// 按源码边界过滤投影后的符号（或 modules 行）。返回被排除的数量。
pub(crate) fn filter_by_source_boundary(
    rows: &mut Vec<Value>,
    boundary: &gitnexus_workspace_model::ProjectSourceBoundary,
) -> u64 {
    if !boundary.has_exclusions() {
        return 0;
    }
    let before = rows.len();
    rows.retain(|row| {
        row["file"]
            .as_str()
            .is_none_or(|file| !boundary.excludes_path(file))
    });
    (before - rows.len()) as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn synthetic_cangjie_result() -> Value {
        json!({
            "root": "/tmp/project",
            "language": "cangjie",
            "summary": {"symbolCount": 1, "sourceFileCount": 1, "nodeCount": 3, "edgeCount": 1},
            "graph": {
                "nodes": [
                    {"id": "file:src/main.cj", "kind": "sourceFile", "label": "main.cj",
                     "properties": {"path": "src/main.cj"}},
                    {"id": "sym:src/main.cj:Function:foo", "kind": "symbol", "label": "foo",
                     "properties": {"kind": "Function", "startLine": 3, "endLine": 5}},
                    {"id": "sym:src/main.cj:Function:foo", "kind": "symbol", "label": "foo",
                     "properties": {"kind": "Function", "startLine": 3, "endLine": 5}}
                ],
                "edges": [
                    {"kind": "defines", "sourceId": "file:src/main.cj",
                     "targetId": "sym:src/main.cj:Function:foo"}
                ]
            }
        })
    }

    #[test]
    fn cangjie_projection_uses_kind_and_defines_edges() {
        let symbols = extract_symbols_from_result(&synthetic_cangjie_result());
        assert_eq!(symbols.len(), 1, "duplicate ids must collapse: {symbols:?}");
        let symbol = &symbols[0];
        assert_eq!(symbol["name"], "foo");
        assert_eq!(symbol["kind"], "function");
        assert_eq!(symbol["rawKind"], "Function");
        assert_eq!(symbol["file"], "src/main.cj");
        assert_eq!(symbol["line"], 3);
        assert_eq!(symbol["visibility"], "unknown");
        assert_eq!(symbol["visibilitySource"], "unknown");
    }

    #[test]
    fn rust_style_label_symbol_is_recognized_and_visibility_normalized() {
        let result = json!({
            "graph": {
                "nodes": [{
                    "id": "symbol:pkg::crate::foo",
                    "label": "symbol",
                    "properties": {
                        "name": "foo", "symbolKind": "function",
                        "sourcePath": "src/lib.rs", "lineStart": 7,
                        "visibility": "pub"
                    }
                }],
                "edges": []
            }
        });
        let symbols = extract_symbols_from_result(&result);
        assert_eq!(symbols.len(), 1);
        assert_eq!(symbols[0]["kind"], "function");
        assert_eq!(symbols[0]["visibility"], "public");
        assert_eq!(symbols[0]["visibilitySource"], "explicit");
        assert_eq!(count_unknown_visibility(&symbols), 0);
        assert_eq!(count_public(&symbols), 1);
    }

    #[test]
    fn kind_normalization_covers_pascal_case_and_kebab_case() {
        assert_eq!(normalize_symbol_kind("TypeAlias"), "type-alias");
        assert_eq!(normalize_symbol_kind("type-alias"), "type-alias");
        assert_eq!(
            normalize_symbol_kind("AssociatedFunction"),
            "associated-function"
        );
        assert_eq!(normalize_symbol_kind("Init"), "init");
        assert_eq!(normalize_symbol_kind("Interface"), "interface");
        assert_eq!(normalize_symbol_kind("CustomThing"), "customthing");
    }

    #[test]
    fn unknown_visibility_is_never_public() {
        assert_eq!(normalize_visibility(None), "unknown");
        assert_eq!(normalize_visibility(Some("")), "unknown");
        assert!(!is_public_visibility("unknown"));
        assert!(is_public_visibility("PUBLIC"));
        assert!(!is_public_visibility("internal"));
    }

    #[test]
    fn query_matching_is_multi_token_and_deterministic() {
        let symbol = json!({
            "name": "createCalculator", "kind": "function",
            "file": "src/lib.rs", "owner": null
        });
        assert!(symbol_matches_query(&symbol, "calculator"));
        assert!(symbol_matches_query(&symbol, "create calculator"));
        assert!(!symbol_matches_query(&symbol, "delete calculator"));
    }
}
