//! 统一增量叠加层（Delta Overlay）子模块。
//!
//! 从 `mcp_server.rs` 的 Layer 1（内存 stale）与 Layer 2（持久 stale）两条重复路径
//! 抽出收口：负责源码路径过滤、canonical root 逃逸防护、旧节点/边清理、各语言
//! 全图同构单文件符号提取、轻量调用边刷新与混合快照完整性记账。
//!
//! 边界契约：
//! - 仅服务于 `ReadMode::Query` 下的单类文件变更（Review / MixedFiles / Cangjie
//!   仍由 `freshness::requires_full` 强制走完整快照）。
//! - 每条增量边（DEFINES / CONTAINS / INCLUDES / CALLS）写入前必须校验两端点
//!   均已存在于 `gv.nodes_by_id`，确保零悬空边。
//! - 读失败、越界 symlink 或解析失败的文件在 purge 旧符号后记入 `entry.delta.failures`，
//!   绝不保留陈旧幽灵符号。

use super::*;
use std::collections::HashSet;

/// 单轮增量叠加层的执行摘要，供 Layer 1 / Layer 2 统一构建响应 `meta`。
#[derive(Debug, Default)]
pub(super) struct DeltaApplySummary {
    pub(super) delta_symbol_count: u32,
    pub(super) delta_call_count: u32,
    pub(super) delta_files: Vec<String>,
}

/// 唯一节点 ID 分配器：与 TS/JS/Go 全量图 `alloc_unique_node_id` 规则一致。
#[allow(dead_code)]
fn alloc_unique_id(base: String, used: &mut HashSet<String>) -> String {
    if used.insert(base.clone()) {
        return base;
    }
    let mut seq = 2usize;
    loop {
        let candidate = format!("{base}#{seq}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
        seq += 1;
    }
}

/// 判断文件路径是否为 TypeScript / JavaScript 源文件（含 ESM/CJS 扩展名）。
pub(super) fn is_tsjs_path(path: &str) -> bool {
    is_ts_path(path) || is_js_path(path)
}

fn is_ts_path(path: &str) -> bool {
    path.ends_with(".ts")
        || path.ends_with(".tsx")
        || path.ends_with(".mts")
        || path.ends_with(".cts")
}

fn is_js_path(path: &str) -> bool {
    let is_ext = path.ends_with(".js")
        || path.ends_with(".jsx")
        || path.ends_with(".mjs")
        || path.ends_with(".cjs");
    if !is_ext {
        return false;
    }
    // 跳过压缩产物（*.min.js 等），与 `gitnexus_javascript::project::is_js_source_file` 一致。
    let stem = Path::new(path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    !stem.to_ascii_lowercase().ends_with(".min")
}

fn is_py_path(path: &str) -> bool {
    path.ends_with(".py") || path.ends_with(".pyi")
}

fn is_go_path(path: &str) -> bool {
    path.ends_with(".go")
}

fn is_c_path(path: &str) -> bool {
    path.ends_with(".c") || path.ends_with(".h")
}

fn is_cpp_path(path: &str) -> bool {
    path.ends_with(".cpp")
        || path.ends_with(".cc")
        || path.ends_with(".cxx")
        || path.ends_with(".hpp")
        || path.ends_with(".hh")
        || path.ends_with(".hxx")
        || path.ends_with(".h")
}

#[cfg(any(feature = "tree-sitter-c", feature = "tree-sitter-cpp"))]
fn is_header_path(path: &str) -> bool {
    path.ends_with(".h")
        || path.ends_with(".hpp")
        || path.ends_with(".hh")
        || path.ends_with(".hxx")
}

/// stale delta 只能摄入当前分析语言的源码扩展名。
///
/// 这既避免跨语言伪符号，也防止把前端 bundle 送入 Rust grammar 的错误恢复路径。
pub(super) fn is_delta_source_path(path: &str, language: &str) -> bool {
    match language {
        "rust" => path.ends_with(".rs"),
        "typescript" | "ts" => is_ts_path(path),
        "javascript" | "js" => is_js_path(path),
        "python" | "py" => is_py_path(path),
        "go" | "golang" => is_go_path(path),
        "c" => is_c_path(path),
        "cpp" | "c++" => is_cpp_path(path),
        "arkts" => path.ends_with(".ets"),
        "objc" => path.ends_with(".m") || path.ends_with(".h") || path.ends_with(".mm"),
        // auto 保留跨语言兼容，但后续 extractor 仍严格按扩展名分流。
        "auto" => {
            path.ends_with(".rs")
                || is_tsjs_path(path)
                || is_py_path(path)
                || is_go_path(path)
                || is_c_path(path)
                || is_cpp_path(path)
                || path.ends_with(".ets")
        }
        _ => false,
    }
}

/// 根目录逃逸防护：读文件前校验 `canonicalize(root.join(rel_path))` 位于 canonical root 内。
/// 越界 symlink 或不可解析路径直接拒绝读取，防止把仓库外文件带入增量快照。
fn delta_path_within_root(root_canonical: &Path, rel_path: &str) -> Result<PathBuf, String> {
    let abs = root_canonical.join(rel_path);
    match std::fs::canonicalize(&abs) {
        Ok(target) if target.starts_with(root_canonical) => Ok(target),
        Ok(target) => Err(format!(
            "symlink-target-outside-root: {} resolves outside the canonical analysis root",
            target.display()
        )),
        Err(error) => Err(format!("path-unresolvable: {error}")),
    }
}

/// delta 符号身份：优先同文件既有符号（package/module），其次 package node
/// 前缀。禁止用空 package 生成 `::crate::name` —— 那会丢失 owner 身份。
pub(super) fn delta_symbol_identity(
    entry: &CacheEntry,
    rel_path: &str,
) -> Option<(String, Option<String>)> {
    let graph = entry.baseline_analyze_result.get("graph")?;
    let nodes = graph.get("nodes")?.as_array()?;
    for node in nodes {
        if !crate::graph_projection::is_symbol_node(node) {
            continue;
        }
        let props = &node["properties"];
        let same_file =
            props["sourcePath"].as_str() == Some(rel_path) || node_source_path(node) == rel_path;
        if !same_file {
            continue;
        }
        let package = props["packageName"]
            .as_str()
            .or_else(|| props["package"].as_str())
            .filter(|package| !package.is_empty());
        if let Some(package) = package {
            return Some((
                package.to_string(),
                props["modulePath"].as_str().map(str::to_string),
            ));
        }
    }
    // package node 前缀匹配（新文件/删除后重建时没有同文件基线符号）。
    let mut best: Option<(usize, String)> = None;
    for node in nodes {
        let kind = node["kind"].as_str().unwrap_or("");
        let label = node["label"].as_str().unwrap_or("");
        if kind != "package" && label != "package" {
            continue;
        }
        let name = node["properties"]["name"]
            .as_str()
            .or_else(|| node["properties"]["packageName"].as_str())
            .or_else(|| (label != "package").then_some(label))
            .filter(|name| !name.is_empty())?;
        let package_root = node["properties"]["packageRoot"].as_str().unwrap_or(".");
        let package_root = package_root.trim_end_matches('/');
        let matched = if package_root.is_empty() || package_root == "." {
            Some(0usize)
        } else {
            rel_path
                .strip_prefix(package_root)
                .filter(|rest| rest.starts_with('/'))
                .map(|_| package_root.len())
        };
        if let Some(length) = matched {
            if best.as_ref().is_none_or(|(current, _)| length > *current) {
                best = Some((length, name.to_string()));
            }
        }
    }
    best.map(|(_, package)| (package, delta_module_path(rel_path)))
}

/// 由相对路径派生 Rust module path（仅 `src/` 下的确定性规则；非 src 返回 None）。
fn delta_module_path(rel_path: &str) -> Option<String> {
    let without_extension = rel_path.strip_suffix(".rs")?;
    let rest = without_extension.strip_prefix("src/")?;
    let segments: Vec<&str> = rest.split('/').collect();
    let (last, parents) = segments.split_last()?;
    let mut modules: Vec<&str> = parents.to_vec();
    if !matches!(*last, "lib" | "main" | "mod") {
        modules.push(last);
    }
    if modules.is_empty() {
        Some("crate".to_string())
    } else {
        Some(format!("crate::{}", modules.join("::")))
    }
}

/// Review7 A：ObjC 增量源码准入——与全量 discovery 同一 canonical root 边界。
#[cfg(feature = "tree-sitter-objc")]
fn objc_delta_path_within_root(root: &Path, rel_path: &str) -> Result<String, String> {
    let root_canonical = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    match std::fs::canonicalize(root.join(rel_path)) {
        Ok(target) if target.starts_with(&root_canonical) => {
            Ok(gitnexus_objc::relative_path(&root_canonical, &target))
        }
        Ok(target) => Err(format!(
            "symlink-target-outside-root: {} resolves outside the canonical analysis root",
            target.display()
        )),
        Err(error) => Err(format!("path-unresolvable: {error}")),
    }
}

/// ObjC 增量提取：只解析变更文件，不重跑整个项目。
///
/// 返回 `(file, nodes)`、失败 `(file, (stage, reason))`、notices、
/// 以及实际产出符号的文件列表。`.mm` 记 unsupported，不产符号。
#[cfg(feature = "tree-sitter-objc")]
pub(super) fn extract_objc_delta_files(
    files: &[String],
    root: &Path,
    admission: &gitnexus_objc::ObjcHeaderAdmission,
) -> (
    Vec<(String, Vec<Value>)>,
    Vec<(String, (String, String))>,
    Vec<String>,
    Vec<String>,
) {
    let mut nodes_by_file = Vec::new();
    let mut failures = Vec::new();
    let mut notices = Vec::new();
    let mut files_with_symbols = Vec::new();
    let mut visited = BTreeSet::new();
    for requested_path in files {
        let identity = match objc_delta_path_within_root(root, requested_path) {
            Ok(identity) => identity,
            Err(reason) => {
                notices.push(format!(
                    "{requested_path}: excluded by canonical root boundary ({reason}); matches full analysis"
                ));
                continue;
            }
        };
        if !visited.insert(identity.clone()) {
            continue;
        }
        let rel_path = &identity;
        let is_objc =
            rel_path.ends_with(".m") || rel_path.ends_with(".mm") || rel_path.ends_with(".h");
        if !is_objc {
            continue;
        }
        if rel_path.ends_with(".mm") {
            failures.push((
                rel_path.clone(),
                (
                    "unsupported".to_string(),
                    "objective-cpp-unsupported".to_string(),
                ),
            ));
            continue;
        }
        if rel_path.ends_with(".h") && !admission.is_admitted(rel_path) {
            notices.push(format!(
                "{rel_path}: not a project-relevant header (no .m import resolves to it); excluded to match full analysis"
            ));
            continue;
        }
        let source = match std::fs::read_to_string(root.join(rel_path)) {
            Ok(source) => source,
            Err(error) => {
                failures.push((rel_path.clone(), ("read".to_string(), error.to_string())));
                continue;
            }
        };
        let extraction = gitnexus_objc::extract_objc_file(&source, rel_path);
        if !extraction.parsed || extraction.health.parse_status.as_str() == "failed" {
            failures.push((
                rel_path.clone(),
                (
                    "parse".to_string(),
                    format!(
                        "objc parse failed (errors={}, missing={})",
                        extraction.health.error_count, extraction.health.missing_count
                    ),
                ),
            ));
            continue;
        }
        if extraction.health.parse_status.as_str() == "recovered" {
            notices.push(format!(
                "{}: objc parse recovered (errors={}, missing={}); recovered declarations kept",
                rel_path, extraction.health.error_count, extraction.health.missing_count
            ));
        }
        let nodes: Vec<Value> = extraction
            .symbols
            .iter()
            .map(objc_delta_symbol_node)
            .collect();
        if !nodes.is_empty() {
            files_with_symbols.push(rel_path.clone());
        }
        nodes_by_file.push((rel_path.clone(), nodes));
    }
    (nodes_by_file, failures, notices, files_with_symbols)
}

/// ObjC 符号 → 与完整图一致的 symbol 节点 JSON。
#[cfg(feature = "tree-sitter-objc")]
fn objc_delta_symbol_node(symbol: &gitnexus_objc::ObjcSymbol) -> Value {
    let mut properties = json!({
        "name": symbol.name,
        "language": "objc",
        "kind": symbol.kind.as_str(),
        "declarationKind": symbol.declaration_kind.as_str(),
        "visibility": symbol.visibility.as_str(),
        "visibilitySource": symbol.visibility_source.as_str(),
        "lineStart": symbol.line_start,
        "lineEnd": symbol.line_end,
        "column": symbol.column,
        "file": symbol.file,
        "sourcePath": symbol.file,
        "isClassMethod": symbol.is_class_method,
    });
    if let Some(owner) = &symbol.owner {
        properties["owner"] = json!(owner);
    }
    if let Some(category) = &symbol.category {
        properties["category"] = json!(category);
    }
    if let Some(selector) = &symbol.selector {
        properties["selector"] = json!(selector);
        properties["selectorParts"] = json!(symbol.selector_parts);
    }
    if let Some(getter) = &symbol.property_getter {
        properties["getter"] = json!(getter);
    }
    if let Some(setter) = &symbol.property_setter {
        properties["setter"] = json!(setter);
    }
    if let Some(superclass) = &symbol.superclass {
        properties["superclass"] = json!(superclass);
    }
    if let Some(type_text) = &symbol.type_text {
        properties["typeText"] = json!(type_text);
    }
    if let Some(pair) = &symbol.paired_symbol_id {
        properties["pairedSymbolId"] = json!(pair);
    }
    if symbol.ambiguous {
        properties["ambiguous"] = json!(true);
    }
    if let Some(evidence) = symbol.api_surface_evidence {
        properties["apiSurfaceEvidence"] = json!(evidence.as_str());
    }
    if symbol.kind == gitnexus_objc::ObjcSymbolKind::Function {
        properties["isStatic"] = json!(symbol.is_static);
        properties["parameterCount"] = json!(symbol.parameter_count);
        if let Some(return_type) = &symbol.return_type {
            properties["returnType"] = json!(return_type);
        }
    }
    json!({
        "id": symbol.id,
        "kind": "symbol",
        "label": symbol.node_label(),
        "properties": properties,
    })
}

/// 在 purge 之前快照待更新文件既有的 file 节点 ID（C++ 使用 `file:{counter}:{rel}`，
/// TS/JS/ArkTS 使用绝对路径 `file:<abs>`，保留原 ID 可避免替换后与基线边失配）。
fn snapshot_existing_file_ids(entry: &CacheEntry, files: &[String]) -> HashMap<String, String> {
    let mut map = HashMap::new();
    if files.is_empty() {
        return map;
    }
    let files_set: BTreeSet<&str> = files.iter().map(String::as_str).collect();
    for (id, node) in &entry.graph_view.nodes_by_id {
        let kind = node["kind"].as_str().unwrap_or("");
        let label = node["label"].as_str().unwrap_or("");
        let is_file_node = matches!(kind, "source-file" | "header-file" | "sourceFile")
            || matches!(label, "source-file" | "header-file");
        if !is_file_node {
            continue;
        }
        let path = node_source_path(node);
        let props_path = node["properties"]["path"].as_str().unwrap_or("");
        if files_set.contains(path.as_str()) {
            map.insert(path, id.clone());
        } else if files_set.contains(props_path) {
            map.insert(props_path.to_string(), id.clone());
        }
    }
    map
}

/// 删除指定文件的全部旧节点与相关边（替换/删除/失败统一走这里）。
pub(super) fn purge_delta_nodes(
    entry: &mut CacheEntry,
    files: &[String],
    root_canonical: &Path,
    extra_file_ids: &HashMap<String, String>,
) {
    if files.is_empty() {
        return;
    }
    let files_set: BTreeSet<&str> = files.iter().map(String::as_str).collect();
    let gv = graph_view_arc_mut(&mut entry.graph_view);
    let mut removed_ids: BTreeSet<String> = BTreeSet::new();
    for (id, node) in gv.nodes_by_id.iter() {
        let path = node_source_path(node);
        let props_path = node["properties"]["sourcePath"].as_str().unwrap_or("");
        if files_set.contains(path.as_str()) || files_set.contains(props_path) {
            removed_ids.insert(id.clone());
        }
    }
    // 各语言 file 节点 ID 前缀兜底清理：即使 sourcePath 取不到也不能留残留文件节点。
    for file in files {
        let norm = file.replace('\\', "/");
        removed_ids.insert(format!("file:{file}"));
        removed_ids.insert(format!("file:{norm}"));
        removed_ids.insert(format!("file:{}", root_canonical.join(file).display()));
        removed_ids.insert(format!("file:delta:{file}"));
        removed_ids.insert(format!("py:src:{file}"));
        removed_ids.insert(format!("go:file:{norm}"));
        if let Some(existing_id) = extra_file_ids.get(file) {
            removed_ids.insert(existing_id.clone());
        }
    }
    gv.nodes_by_id.retain(|id, _| !removed_ids.contains(id));
    for nodes in gv.symbols_by_name.values_mut() {
        nodes.retain(|node| {
            node["id"]
                .as_str()
                .is_none_or(|id| !removed_ids.contains(id))
        });
    }
    gv.symbols_by_name.retain(|_, nodes| !nodes.is_empty());
    let filter_edges = |edges: HashMap<String, Vec<Arc<Value>>>| {
        edges
            .into_iter()
            .filter_map(|(key, list)| {
                let kept: Vec<Arc<Value>> = list
                    .into_iter()
                    .filter(|edge| {
                        !edge["source"]
                            .as_str()
                            .is_some_and(|id| removed_ids.contains(id))
                            && !edge["target"]
                                .as_str()
                                .is_some_and(|id| removed_ids.contains(id))
                    })
                    .collect();
                (!kept.is_empty()).then_some((key, kept))
            })
            .collect::<HashMap<_, _>>()
    };
    gv.outgoing = filter_edges(std::mem::take(&mut gv.outgoing));
    gv.incoming = filter_edges(std::mem::take(&mut gv.incoming));
    gv.diagnostics.retain(|diagnostic| {
        diagnostic["sourcePath"]
            .as_str()
            .or_else(|| diagnostic["file"].as_str())
            .is_none_or(|path| !files_set.contains(path))
    });
}

/// Review5 R5：把增量图的头文件集合同步到与全量一致的准入集合。
#[cfg(feature = "tree-sitter-objc")]
fn sync_objc_header_admission(
    entry: &mut CacheEntry,
    root: &Path,
    admission: &gitnexus_objc::ObjcHeaderAdmission,
) -> (u32, Vec<String>) {
    let mut added: u32 = 0;
    let mut notices = Vec::new();

    let existing_headers: Vec<String> = {
        let gv = graph_view_arc_mut(&mut entry.graph_view);
        let mut headers: Vec<String> = gv
            .nodes_by_id
            .values()
            .filter(|node| node["kind"].as_str() == Some("header-file"))
            .filter_map(|node| {
                node["properties"]["sourcePath"]
                    .as_str()
                    .or_else(|| node["properties"]["file"].as_str())
                    .map(str::to_string)
            })
            .collect();
        headers.sort();
        headers.dedup();
        headers
    };

    let admitted: BTreeSet<&str> = admission
        .headers
        .iter()
        .map(|header| header.relative_path.as_str())
        .collect();

    let dropped: Vec<String> = existing_headers
        .iter()
        .filter(|path| !admitted.contains(path.as_str()))
        .cloned()
        .collect();
    if !dropped.is_empty() {
        let root_canonical = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        purge_delta_nodes(entry, &dropped, &root_canonical, &HashMap::new());
        for path in &dropped {
            notices.push(format!(
                "{path}: header no longer referenced by any .m; removed from incremental graph"
            ));
        }
    }

    for header in &admission.headers {
        let node_exists = existing_headers.contains(&header.relative_path);
        if !node_exists {
            let source = match std::fs::read_to_string(root.join(&header.relative_path)) {
                Ok(source) => source,
                Err(error) => {
                    entry.delta.failures.insert(
                        header.relative_path.clone(),
                        ("read".to_string(), error.to_string()),
                    );
                    continue;
                }
            };
            let extraction = gitnexus_objc::extract_objc_file(&source, &header.relative_path);
            if !extraction.parsed || extraction.health.parse_status.as_str() == "failed" {
                entry.delta.failures.insert(
                    header.relative_path.clone(),
                    (
                        "parse".to_string(),
                        format!(
                            "objc parse failed (errors={}, missing={})",
                            extraction.health.error_count, extraction.health.missing_count
                        ),
                    ),
                );
                continue;
            }
            let nodes: Vec<Value> = extraction
                .symbols
                .iter()
                .map(objc_delta_symbol_node)
                .collect();
            insert_delta_symbol_values(entry, &header.relative_path, "header-file", &nodes);
            added += nodes.len() as u32;
            notices.push(format!(
                "{}: header newly referenced by .m import(s); added to incremental graph",
                header.relative_path
            ));
        }
        refresh_objc_header_properties(entry, header);
        insert_objc_includes_edges(entry, header);
    }

    (added, notices)
}

/// 刷新头文件节点上的归属事实（ownerSources / ownershipEvidence）。
#[cfg(feature = "tree-sitter-objc")]
fn refresh_objc_header_properties(
    entry: &mut CacheEntry,
    header: &gitnexus_objc::ObjcHeaderOwnership,
) {
    let gv = graph_view_arc_mut(&mut entry.graph_view);
    let file_id = format!("file:{}", header.relative_path);
    let Some(node) = gv.nodes_by_id.get_mut(&file_id) else {
        return;
    };
    let mut updated = (**node).clone();
    updated["properties"]["ownerSources"] = json!(header.owner_sources);
    updated["properties"]["ownershipEvidence"] =
        serde_json::to_value(&header.ownership_evidence).unwrap_or(Value::Null);
    *node = Arc::new(updated);
}

/// 补一条与全量同构的 INCLUDES 边（file:<owner .m> -> file:<header>）。
#[cfg(feature = "tree-sitter-objc")]
fn insert_objc_includes_edges(entry: &mut CacheEntry, header: &gitnexus_objc::ObjcHeaderOwnership) {
    let gv = graph_view_arc_mut(&mut entry.graph_view);
    let target_id = format!("file:{}", header.relative_path);
    for owner in &header.owner_sources {
        let source_id = format!("file:{owner}");
        if !gv.nodes_by_id.contains_key(&source_id) || !gv.nodes_by_id.contains_key(&target_id) {
            continue;
        }
        let already = gv
            .outgoing
            .get(&source_id)
            .map(|edges| {
                edges.iter().any(|edge| {
                    edge["type"].as_str() == Some("INCLUDES")
                        && edge["target"].as_str() == Some(target_id.as_str())
                })
            })
            .unwrap_or(false);
        if already {
            continue;
        }
        let evidence = header
            .ownership_evidence
            .iter()
            .find(|evidence| &evidence.source_file == owner);
        let mut properties = json!({
            "reason": "project-header",
            "sourcePath": owner,
            "evidenceSource": "fresh_delta",
        });
        if let Some(evidence) = evidence {
            properties["line"] = json!(evidence.line);
            properties["directive"] = json!(evidence.directive);
        }
        push_checked_edge(
            gv,
            json!({
                "id": format!("includes:{owner}:{}", header.relative_path),
                "type": "INCLUDES",
                "source": source_id,
                "target": target_id,
                "properties": properties,
            }),
        );
    }
}

/// 插入增量边前强制校验两端点均存在于 `gv.nodes_by_id`，结构性杜绝悬空边。
fn push_checked_edge(gv: &mut GraphView, edge_json: Value) -> bool {
    let Some(source) = edge_json["source"].as_str().map(str::to_string) else {
        return false;
    };
    let Some(target) = edge_json["target"].as_str().map(str::to_string) else {
        return false;
    };
    if !gv.nodes_by_id.contains_key(&source) || !gv.nodes_by_id.contains_key(&target) {
        return false;
    }
    let edge = Arc::new(edge_json);
    gv.outgoing.entry(source).or_default().push(edge.clone());
    gv.incoming.entry(target).or_default().push(edge);
    true
}

/// 写入增量符号节点（指定 `file_id`）与 DEFINES 边。
///
/// 若 `nodes` 附带 `parent_edges`（如 Python `CONTAINS` 或 ArkTS 组件成员 `DEFINES`），
/// 在所有符号节点落表后统一校验端点并写入，保证零悬空边。
fn insert_delta_symbol_values_with_file_id(
    entry: &mut CacheEntry,
    rel_path: &str,
    file_id: &str,
    file_kind: &str,
    nodes: &[Value],
    owned_by_parent: &BTreeMap<String, String>,
    extra_edges: &[(String, String, String)],
) {
    let gv = graph_view_arc_mut(&mut entry.graph_view);
    if !gv.nodes_by_id.contains_key(file_id) {
        gv.nodes_by_id.insert(
            file_id.to_string(),
            Arc::new(json!({
                "id": file_id,
                "kind": file_kind,
                "label": rel_path,
                "properties": {"path": rel_path, "sourcePath": rel_path, "file": rel_path}
            })),
        );
    }
    for node in nodes {
        let Some(sym_node_id) = node["id"].as_str().map(str::to_string) else {
            continue;
        };
        let shared = Arc::new(node.clone());
        gv.nodes_by_id.insert(sym_node_id.clone(), shared.clone());
        if let Some(name) = node["properties"]["name"]
            .as_str()
            .or_else(|| node["label"].as_str())
        {
            gv.symbols_by_name
                .entry(name.to_lowercase())
                .or_default()
                .push(shared);
        }
    }
    for node in nodes {
        let Some(sym_node_id) = node["id"].as_str().map(str::to_string) else {
            continue;
        };
        let owner_id = owned_by_parent
            .get(&sym_node_id)
            .map(String::as_str)
            .unwrap_or(file_id);
        push_checked_edge(
            gv,
            json!({
                "id": format!("defines:{}:{}", rel_path, sym_node_id),
                "type": "DEFINES",
                "source": owner_id,
                "target": sym_node_id,
                "properties": {"sourcePath": rel_path, "evidenceSource": "fresh_delta"}
            }),
        );
    }
    for (edge_type, source_id, target_id) in extra_edges {
        push_checked_edge(
            gv,
            json!({
                "id": format!(
                    "{}:{}:{}:{}",
                    edge_type.to_lowercase(),
                    rel_path,
                    source_id,
                    target_id
                ),
                "type": edge_type,
                "source": source_id,
                "target": target_id,
                "properties": {"sourcePath": rel_path, "evidenceSource": "fresh_delta"}
            }),
        );
    }
}

/// ObjC 兼容薄包装（沿用 `file:{rel_path}` 身份）。
#[cfg(feature = "tree-sitter-objc")]
fn insert_delta_symbol_values(
    entry: &mut CacheEntry,
    rel_path: &str,
    file_kind: &str,
    nodes: &[Value],
) {
    let file_id = format!("file:{rel_path}");
    insert_delta_symbol_values_with_file_id(
        entry,
        rel_path,
        &file_id,
        file_kind,
        nodes,
        &BTreeMap::new(),
        &[],
    );
}

/// 把成功提取的新符号写入 GraphView（Rust 符号 → 节点 + DEFINES 边）。
fn insert_delta_symbol_nodes(
    entry: &mut CacheEntry,
    rel_path: &str,
    symbols: &[gitnexus_project_model::model::Symbol],
) {
    let gv = graph_view_arc_mut(&mut entry.graph_view);
    let file_id = format!("file:{rel_path}");
    if !gv.nodes_by_id.contains_key(&file_id) {
        gv.nodes_by_id.insert(
            file_id.clone(),
            Arc::new(json!({
                "id": file_id,
                "kind": "source-file",
                "label": "source-file",
                "properties": {"sourcePath": rel_path}
            })),
        );
    }
    for sym in symbols {
        let sym_node_id = format!("symbol:{}", sym.id);
        let node = Arc::new(json!({
            "id": sym_node_id,
            "label": "symbol",
            "evidenceSource": "fresh_delta",
            "properties": {
                "name": sym.name,
                "symbolKind": sym.symbol_kind,
                "sourcePath": sym.source_path,
                "packageName": sym.package_name,
                "targetName": sym.target_name,
                "modulePath": sym.module_path,
                "visibility": sym.visibility,
                "lineStart": sym.line_start,
                "lineEnd": sym.line_end,
                "genericParams": sym.generic_params,
                "isAsync": sym.is_async,
                "isUnsafe": sym.is_unsafe,
                "isConstFn": sym.is_const_fn,
                "isPub": sym.is_pub,
                "implDetails": sym.impl_details,
                "evidenceSource": "fresh_delta",
            }
        }));
        gv.nodes_by_id.insert(sym_node_id.clone(), node.clone());
        gv.symbols_by_name
            .entry(sym.name.to_lowercase())
            .or_default()
            .push(node);
        push_checked_edge(
            gv,
            json!({
                "id": format!("defines:{}:{}", rel_path, sym.id),
                "type": "DEFINES",
                "source": file_id,
                "target": sym_node_id,
                "properties": {"sourcePath": rel_path, "evidenceSource": "fresh_delta"}
            }),
        );
    }
}

/// 单文件提取产出结构：统一携带文件 ID、节点列表、父级归属边与附加关系边。
#[allow(dead_code)]
struct FileDeltaResult {
    file_id: String,
    file_kind: &'static str,
    nodes: Vec<Value>,
    owned_by_parent: BTreeMap<String, String>,
    extra_edges: Vec<(String, String, String)>,
    callers: Vec<(String, u32, u32, String)>,
}

/// 按文件扩展名或显式语言分派单个变更文件的全图同构提取。
fn extract_lang_delta_file(
    rel_path: &str,
    content: &str,
    language: &str,
    root_canonical: &Path,
    existing_file_id: Option<&str>,
) -> Result<Option<FileDeltaResult>, (String, String)> {
    let target = match language {
        "typescript" | "ts" => "typescript",
        "javascript" | "js" => "javascript",
        "python" | "py" => "python",
        "go" | "golang" => "go",
        "c" => "c",
        "cpp" | "c++" => "cpp",
        "arkts" => "arkts",
        "auto" => {
            if is_ts_path(rel_path) {
                "typescript"
            } else if is_js_path(rel_path) {
                "javascript"
            } else if is_py_path(rel_path) {
                "python"
            } else if is_go_path(rel_path) {
                "go"
            } else if rel_path.ends_with(".ets") {
                "arkts"
            } else if rel_path.ends_with(".cpp")
                || rel_path.ends_with(".cc")
                || rel_path.ends_with(".cxx")
                || rel_path.ends_with(".hpp")
                || rel_path.ends_with(".hh")
                || rel_path.ends_with(".hxx")
            {
                "cpp"
            } else if is_c_path(rel_path) {
                "c"
            } else {
                return Ok(None);
            }
        }
        _ => return Ok(None),
    };

    let _ = (content, root_canonical, existing_file_id);

    match target {
        #[cfg(feature = "tree-sitter-typescript")]
        "typescript" => extract_ts_delta_file(rel_path, content, root_canonical, existing_file_id),
        #[cfg(feature = "tree-sitter-javascript")]
        "javascript" => extract_js_delta_file(rel_path, content, root_canonical, existing_file_id),
        #[cfg(feature = "tree-sitter-python")]
        "python" => extract_py_delta_file(rel_path, content),
        #[cfg(feature = "tree-sitter-go")]
        "go" => extract_go_delta_file(rel_path, content),
        #[cfg(feature = "tree-sitter-c")]
        "c" => extract_c_delta_file(rel_path, content),
        #[cfg(feature = "tree-sitter-cpp")]
        "cpp" => extract_cpp_delta_file(rel_path, content, existing_file_id),
        #[cfg(feature = "tree-sitter-arkts")]
        "arkts" => extract_arkts_delta_file(rel_path, content, root_canonical, existing_file_id),
        _ => Ok(None),
    }
}

#[cfg(feature = "tree-sitter-typescript")]
fn extract_ts_delta_file(
    rel_path: &str,
    content: &str,
    root_canonical: &Path,
    existing_file_id: Option<&str>,
) -> Result<Option<FileDeltaResult>, (String, String)> {
    let lang = if rel_path.ends_with(".tsx") {
        gitnexus_typescript::extractors::TsLanguage::Tsx
    } else {
        gitnexus_typescript::extractors::TsLanguage::TypeScript
    };
    let mut parser = gitnexus_typescript::extractors::try_init_ts_parser(lang)
        .ok_or_else(|| ("parse".to_string(), "ts parser unavailable".to_string()))?;
    let tree = parser
        .parse(content, None)
        .ok_or_else(|| ("parse".to_string(), "tree-sitter returned None".to_string()))?;
    let extraction =
        gitnexus_typescript::extractors::extract_ts_file_from_root(&tree.root_node(), content);

    let file_id = existing_file_id
        .map(str::to_string)
        .unwrap_or_else(|| format!("file:{}", root_canonical.join(rel_path).display()));
    let mut used = HashSet::new();
    used.insert(file_id.clone());
    let mut nodes = Vec::with_capacity(extraction.symbols.len());
    let mut callers = Vec::new();
    for sym in &extraction.symbols {
        let kind_str = sym.kind.to_string();
        let sym_id = alloc_unique_id(
            format!("sym:{rel_path}:{kind_str}:{}:{}", sym.name, sym.start_line),
            &mut used,
        );
        if matches!(kind_str.as_str(), "function" | "method") {
            callers.push((
                sym.name.clone(),
                sym.start_line as u32,
                sym.end_line as u32,
                sym_id.clone(),
            ));
        }
        nodes.push(json!({
            "id": sym_id,
            "kind": "symbol",
            "label": "symbol",
            "evidenceSource": "fresh_delta",
            "properties": {
                "name": sym.name,
                "symbolKind": kind_str,
                "sourcePath": rel_path,
                "fileId": file_id,
                "lineStart": sym.start_line,
                "lineEnd": sym.end_line,
                "ownerName": sym.owner_name,
                "evidenceSource": "fresh_delta",
            }
        }));
    }
    Ok(Some(FileDeltaResult {
        file_id,
        file_kind: "source-file",
        nodes,
        owned_by_parent: BTreeMap::new(),
        extra_edges: Vec::new(),
        callers,
    }))
}

#[cfg(feature = "tree-sitter-javascript")]
fn extract_js_delta_file(
    rel_path: &str,
    content: &str,
    root_canonical: &Path,
    existing_file_id: Option<&str>,
) -> Result<Option<FileDeltaResult>, (String, String)> {
    let lang = if rel_path.ends_with(".jsx") {
        gitnexus_javascript::extractors::JsLanguage::Jsx
    } else {
        gitnexus_javascript::extractors::JsLanguage::JavaScript
    };
    let extraction = gitnexus_javascript::extractors::extract_js_file(content, lang);
    let file_id = existing_file_id
        .map(str::to_string)
        .unwrap_or_else(|| format!("file:{}", root_canonical.join(rel_path).display()));
    let mut used = HashSet::new();
    used.insert(file_id.clone());
    let mut nodes = Vec::with_capacity(extraction.symbols.len());
    let mut callers = Vec::new();
    for sym in &extraction.symbols {
        let kind_str = format!("{:?}", sym.kind).to_lowercase();
        let sym_id = alloc_unique_id(
            format!("sym:{rel_path}:{kind_str}:{}:{}", sym.name, sym.start_line),
            &mut used,
        );
        if matches!(kind_str.as_str(), "function" | "method") {
            callers.push((
                sym.name.clone(),
                sym.start_line as u32,
                sym.end_line as u32,
                sym_id.clone(),
            ));
        }
        nodes.push(json!({
            "id": sym_id,
            "kind": "symbol",
            "label": "symbol",
            "evidenceSource": "fresh_delta",
            "properties": {
                "name": sym.name,
                "symbolKind": kind_str,
                "sourcePath": rel_path,
                "fileId": file_id,
                "lineStart": sym.start_line,
                "lineEnd": sym.end_line,
                "ownerName": sym.owner_name,
                "isAsync": sym.is_async,
                "isExport": sym.is_export,
                "isDefaultExport": sym.is_default_export,
                "evidenceSource": "fresh_delta",
            }
        }));
    }
    Ok(Some(FileDeltaResult {
        file_id,
        file_kind: "source-file",
        nodes,
        owned_by_parent: BTreeMap::new(),
        extra_edges: Vec::new(),
        callers,
    }))
}

#[cfg(feature = "tree-sitter-python")]
fn extract_py_delta_file(
    rel_path: &str,
    content: &str,
) -> Result<Option<FileDeltaResult>, (String, String)> {
    let symbols = gitnexus_python::extractors::symbol::extract_python_symbols(content, rel_path);
    let file_id = format!("py:src:{rel_path}");
    let mut seen_ids = HashSet::new();
    let mut nodes = Vec::with_capacity(symbols.len());
    let mut class_ids: HashMap<String, String> = HashMap::new();
    for sym in &symbols {
        if sym.kind == gitnexus_python::PythonSymbolKind::Class {
            class_ids
                .entry(sym.qualified_name.clone())
                .or_insert_with(|| sym.id.clone());
        }
    }
    let mut extra_edges = Vec::new();
    for sym in &symbols {
        if !seen_ids.insert(sym.id.clone()) {
            continue;
        }
        let mut props = json!({
            "name": sym.name,
            "fileId": file_id,
            "sourcePath": sym.source_path,
            "qualifiedName": sym.qualified_name,
            "symbolKind": sym.kind.to_string(),
            "visibility": sym.visibility.to_string(),
            "isAsync": sym.is_async,
            "isTest": sym.is_test,
            "decorators": sym.decorators,
            "bases": sym.bases,
            "lineStart": sym.line_start,
            "lineEnd": sym.line_end,
            "evidenceSource": "fresh_delta",
        });
        if let Some((parent, _)) = sym.qualified_name.rsplit_once('.') {
            props["parentName"] = json!(parent);
            if matches!(
                sym.kind,
                gitnexus_python::PythonSymbolKind::Method
                    | gitnexus_python::PythonSymbolKind::Constructor
            ) {
                if let Some(pid) = class_ids.get(parent) {
                    extra_edges.push(("CONTAINS".to_string(), pid.clone(), sym.id.clone()));
                }
            }
        }
        nodes.push(json!({
            "id": sym.id,
            "kind": "symbol",
            "label": sym.name,
            "evidenceSource": "fresh_delta",
            "properties": props,
        }));
    }
    Ok(Some(FileDeltaResult {
        file_id,
        file_kind: "source-file",
        nodes,
        owned_by_parent: BTreeMap::new(),
        extra_edges,
        callers: Vec::new(),
    }))
}

#[cfg(feature = "tree-sitter-go")]
fn extract_go_delta_file(
    rel_path: &str,
    content: &str,
) -> Result<Option<FileDeltaResult>, (String, String)> {
    let rel_str = rel_path.replace('\\', "/");
    let pkg_dir = Path::new(&rel_str)
        .parent()
        .and_then(|p| p.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(".");
    let file_id = format!("go:file:{rel_str}");

    let mut parser = gitnexus_go::try_init_go_parser()
        .ok_or_else(|| ("parse".to_string(), "go parser unavailable".to_string()))?;
    if parser.parse(content, None).is_none() {
        return Err(("parse".to_string(), "tree-sitter returned None".to_string()));
    }
    let ext = gitnexus_go::extract_go_file_with_parser(&mut parser, content, &rel_str);
    let mut used = HashSet::new();
    used.insert(file_id.clone());
    let mut nodes = Vec::with_capacity(ext.symbols.len());
    for sym in &ext.symbols {
        let sym_id = alloc_unique_id(
            format!(
                "go:sym:{}:{}:{}:{}",
                sym.source_path, sym.kind, sym.qualified_name, sym.start_line
            ),
            &mut used,
        );
        let mut props = json!({
            "name": sym.name,
            "qualifiedName": sym.qualified_name,
            "symbolKind": sym.kind.to_string(),
            "visibility": sym.visibility.to_string(),
            "fileId": file_id,
            "sourcePath": sym.source_path,
            "packageDir": pkg_dir,
            "packageName": sym.package_name,
            "isTest": sym.is_test,
            "lineStart": sym.start_line,
            "lineEnd": sym.end_line,
            "evidenceSource": "fresh_delta",
        });
        if let Some(ref rt) = sym.receiver_type {
            props["ownerName"] = json!(rt);
            props["receiverType"] = json!(rt);
        }
        if !sym.embedded_types.is_empty() {
            props["embeddedTypes"] = json!(sym.embedded_types);
        }
        nodes.push(json!({
            "id": sym_id,
            "kind": "symbol",
            "label": sym.name,
            "evidenceSource": "fresh_delta",
            "properties": props,
        }));
    }
    Ok(Some(FileDeltaResult {
        file_id,
        file_kind: "source-file",
        nodes,
        owned_by_parent: BTreeMap::new(),
        extra_edges: Vec::new(),
        callers: Vec::new(),
    }))
}

#[cfg(feature = "tree-sitter-c")]
fn extract_c_delta_file(
    rel_path: &str,
    content: &str,
) -> Result<Option<FileDeltaResult>, (String, String)> {
    let mut parser = gitnexus_c::extractors::try_init_c_parser()
        .ok_or_else(|| ("parse".to_string(), "c parser unavailable".to_string()))?;
    let tree = gitnexus_c::extractors::parse_c_source(&mut parser, content)
        .map_err(|e| ("parse".to_string(), e.to_string()))?;
    let syms =
        gitnexus_c::extractors::symbol::extract_c_symbols_from_root(&tree.root_node(), content);
    let file_id = format!("file:{rel_path}");
    let file_kind = if is_header_path(rel_path) {
        "header-file"
    } else {
        "source-file"
    };
    let mut used = HashSet::new();
    let mut nodes = Vec::with_capacity(syms.len());
    for (idx, sym) in syms.iter().enumerate() {
        let base_id = format!(
            "c:sym:{rel_path}:{}:{}:{}",
            sym.kind, sym.name, sym.start_line
        );
        let sym_id = if used.insert(base_id.clone()) {
            base_id
        } else {
            let disambig = format!("{base_id}:{idx}");
            used.insert(disambig.clone());
            disambig
        };
        let kind_str = sym.kind.to_string();
        nodes.push(json!({
            "id": sym_id,
            "kind": "symbol",
            "label": sym.name,
            "evidenceSource": "fresh_delta",
            "properties": {
                "name": sym.name,
                "kind": kind_str,
                "symbolKind": kind_str,
                "fileId": file_id,
                "sourcePath": rel_path,
                "lineStart": sym.start_line,
                "lineEnd": sym.end_line,
                "startLine": sym.start_line,
                "endLine": sym.end_line,
                "visibility": format!("{:?}", sym.visibility).to_lowercase(),
                "isDefinition": sym.is_definition,
                "evidenceSource": "fresh_delta",
            }
        }));
    }
    Ok(Some(FileDeltaResult {
        file_id,
        file_kind,
        nodes,
        owned_by_parent: BTreeMap::new(),
        extra_edges: Vec::new(),
        callers: Vec::new(),
    }))
}

#[cfg(feature = "tree-sitter-cpp")]
fn extract_cpp_delta_file(
    rel_path: &str,
    content: &str,
    existing_file_id: Option<&str>,
) -> Result<Option<FileDeltaResult>, (String, String)> {
    let mut parser = gitnexus_cpp::extractors::try_init_cpp_parser()
        .ok_or_else(|| ("parse".to_string(), "cpp parser unavailable".to_string()))?;
    let tree = gitnexus_cpp::extractors::parse_cpp_source(&mut parser, content)
        .map_err(|e| ("parse".to_string(), e.to_string()))?;
    let syms = gitnexus_cpp::extract_cpp_symbols_from_root(&tree.root_node(), content);
    let file_id = existing_file_id
        .map(str::to_string)
        .unwrap_or_else(|| format!("file:delta:{rel_path}"));
    let file_kind = if is_header_path(rel_path) {
        "header-file"
    } else {
        "source-file"
    };
    let mut used = HashSet::new();
    let mut nodes = Vec::new();
    for (idx, sym) in syms.iter().enumerate() {
        // 与全量图一致：Namespace 作为独立容器节点，不作为 symbol 节点写入。
        if sym.kind == gitnexus_cpp::CppSymbolKind::Namespace {
            continue;
        }
        let kind_str = sym.kind.to_string();
        let base_id = format!(
            "cpp:sym:{rel_path}:{kind_str}:{}:{}",
            sym.qualified_name, sym.start_line
        );
        let sym_id = if used.insert(base_id.clone()) {
            base_id
        } else {
            let disambig = format!("{base_id}:{idx}");
            used.insert(disambig.clone());
            disambig
        };
        let mut props = json!({
            "name": sym.name,
            "kind": kind_str,
            "symbolKind": kind_str,
            "fileId": file_id,
            "sourcePath": rel_path,
            "lineStart": sym.start_line,
            "lineEnd": sym.end_line,
            "startLine": sym.start_line,
            "endLine": sym.end_line,
            "isDefinition": sym.is_definition,
            "visibility": sym.visibility.to_string(),
            "storageClass": sym.storage_class.to_string(),
            "evidenceSource": "fresh_delta",
        });
        if !sym.qualified_name.is_empty() {
            props["qualifiedName"] = json!(sym.qualified_name);
        }
        if let Some(ref parent) = sym.parent_name {
            props["parentName"] = json!(parent);
        }
        nodes.push(json!({
            "id": sym_id,
            "kind": "symbol",
            "label": sym.name,
            "evidenceSource": "fresh_delta",
            "properties": props,
        }));
    }
    Ok(Some(FileDeltaResult {
        file_id,
        file_kind,
        nodes,
        owned_by_parent: BTreeMap::new(),
        extra_edges: Vec::new(),
        callers: Vec::new(),
    }))
}

#[cfg(feature = "tree-sitter-arkts")]
fn extract_arkts_delta_file(
    rel_path: &str,
    content: &str,
    root_canonical: &Path,
    existing_file_id: Option<&str>,
) -> Result<Option<FileDeltaResult>, (String, String)> {
    let mut parser = gitnexus_arkts::try_init_ts_parser(gitnexus_arkts::TsLanguage::TypeScript)
        .ok_or_else(|| ("parse".to_string(), "arkts parser unavailable".to_string()))?;
    let tree = parser
        .parse(content, None)
        .ok_or_else(|| ("parse".to_string(), "tree-sitter returned None".to_string()))?;
    let root = tree.root_node();
    let base = gitnexus_arkts::extract_ts_file_from_root(&root, content);
    let components = gitnexus_arkts::extract_arkts_components_from_root(&root, content);
    let decorated_fns = gitnexus_arkts::extract_arkts_decorated_fns(content);

    let file_id = existing_file_id
        .map(str::to_string)
        .unwrap_or_else(|| format!("file:{}", root_canonical.join(rel_path).display()));
    let mut used = HashSet::new();
    used.insert(file_id.clone());
    let mut nodes = Vec::new();
    let mut owned_by_parent = BTreeMap::new();

    // 1. TS 基础符号（裁剪 struct ERROR 恢复产生的 ArkUI 内置组件伪 method）。
    for sym in &base.symbols {
        let kind_str = sym.kind.to_string();
        let inside_component = components
            .iter()
            .any(|c| sym.start_line >= c.start_line && sym.start_line <= c.end_line);
        if kind_str == "method"
            && inside_component
            && gitnexus_arkts::is_arkui_builtin_component(&sym.name)
        {
            continue;
        }
        let sym_id = alloc_unique_id(
            format!("sym:{rel_path}:{kind_str}:{}:{}", sym.name, sym.start_line),
            &mut used,
        );
        nodes.push(json!({
            "id": sym_id,
            "kind": "symbol",
            "label": "symbol",
            "evidenceSource": "fresh_delta",
            "properties": {
                "name": sym.name,
                "symbolKind": kind_str,
                "sourcePath": rel_path,
                "fileId": file_id,
                "lineStart": sym.start_line,
                "lineEnd": sym.end_line,
                "ownerName": sym.owner_name,
                "evidenceSource": "fresh_delta",
            }
        }));
    }

    // 2. ArkTS 组件、状态属性、build() 与组件方法（与 `crates/arkts/src/graph.rs` 同构）。
    for comp in &components {
        let comp_id = format!("arkts:component:{rel_path}:{}", comp.name);
        nodes.push(json!({
            "id": comp_id,
            "kind": "symbol",
            "label": comp.name,
            "evidenceSource": "fresh_delta",
            "properties": {
                "name": comp.name,
                "symbolKind": "component",
                "arktsKind": "component",
                "fileId": file_id,
                "sourcePath": rel_path,
                "decorators": comp.decorators,
                "isEntry": comp.is_entry,
                "isExported": comp.is_exported,
                "lineStart": comp.start_line,
                "lineEnd": comp.end_line,
                "startLine": comp.start_line,
                "endLine": comp.end_line,
                "evidenceSource": "fresh_delta",
            }
        }));
        for prop in &comp.state_properties {
            let state_id = format!(
                "arkts:state:{rel_path}:{}:{}:{}",
                comp.name, prop.name, prop.line
            );
            owned_by_parent.insert(state_id.clone(), comp_id.clone());
            nodes.push(json!({
                "id": state_id,
                "kind": "symbol",
                "label": prop.name,
                "evidenceSource": "fresh_delta",
                "properties": {
                    "name": prop.name,
                    "symbolKind": "stateProperty",
                    "arktsKind": "stateProperty",
                    "fileId": file_id,
                    "sourcePath": rel_path,
                    "parentName": comp.name,
                    "decorator": prop.decorator,
                    "typeName": prop.type_name,
                    "lineStart": prop.line,
                    "lineEnd": prop.line,
                    "startLine": prop.line,
                    "endLine": prop.line,
                    "evidenceSource": "fresh_delta",
                }
            }));
        }
        if let Some(ref build) = comp.build_method {
            let build_id = format!(
                "arkts:build:{rel_path}:{}:build:{}",
                comp.name, build.start_line
            );
            owned_by_parent.insert(build_id.clone(), comp_id.clone());
            nodes.push(json!({
                "id": build_id,
                "kind": "symbol",
                "label": "build",
                "evidenceSource": "fresh_delta",
                "properties": {
                    "name": "build",
                    "symbolKind": "buildMethod",
                    "arktsKind": "buildMethod",
                    "fileId": file_id,
                    "sourcePath": rel_path,
                    "parentName": comp.name,
                    "uiCalls": build.ui_calls,
                    "lineStart": build.start_line,
                    "lineEnd": build.end_line,
                    "startLine": build.start_line,
                    "endLine": build.end_line,
                    "evidenceSource": "fresh_delta",
                }
            }));
        }
        for method in &comp.methods {
            let method_id = format!(
                "arkts:method:{rel_path}:{}:{}:{}",
                comp.name, method.name, method.start_line
            );
            owned_by_parent.insert(method_id.clone(), comp_id.clone());
            nodes.push(json!({
                "id": method_id,
                "kind": "symbol",
                "label": method.name,
                "evidenceSource": "fresh_delta",
                "properties": {
                    "name": method.name,
                    "symbolKind": "componentMethod",
                    "arktsKind": "componentMethod",
                    "fileId": file_id,
                    "sourcePath": rel_path,
                    "parentName": comp.name,
                    "decorators": method.decorators,
                    "isBuilder": method.is_builder,
                    "isStyles": method.is_styles,
                    "isLifecycle": method.is_lifecycle,
                    "uiCalls": method.ui_calls,
                    "lineStart": method.start_line,
                    "lineEnd": method.end_line,
                    "startLine": method.start_line,
                    "endLine": method.end_line,
                    "evidenceSource": "fresh_delta",
                }
            }));
        }
    }

    // 3. 顶层装饰器函数（@Builder / @Extend / @Styles / @Concurrent）：
    //    若已存在同文件同名同行区间 TS 节点则原地补充属性，否则新建 arkts:* 节点。
    for dfn in &decorated_fns {
        let kind_str = dfn.kind.to_string();
        if let Some(existing) = nodes.iter_mut().find(|n| {
            n["properties"]["name"].as_str() == Some(dfn.name.as_str())
                && n["properties"]["lineStart"]
                    .as_u64()
                    .map(|l| l as usize)
                    .is_some_and(|l| l >= dfn.start_line && l <= dfn.end_line)
        }) {
            existing["properties"]["arktsKind"] = json!(kind_str);
            existing["properties"]["decorators"] = json!(dfn.decorators);
            existing["properties"]["isExported"] = json!(dfn.is_exported);
            if let Some(ref ext_target) = dfn.extend_target {
                existing["properties"]["extendTarget"] = json!(ext_target);
            }
            if !dfn.ui_calls.is_empty() {
                existing["properties"]["uiCalls"] = json!(dfn.ui_calls);
            }
            continue;
        }
        let fn_id = format!(
            "arkts:{kind_str}:{rel_path}:{}:{}",
            dfn.name, dfn.start_line
        );
        nodes.push(json!({
            "id": fn_id,
            "kind": "symbol",
            "label": dfn.name,
            "evidenceSource": "fresh_delta",
            "properties": {
                "name": dfn.name,
                "symbolKind": kind_str,
                "arktsKind": kind_str,
                "fileId": file_id,
                "sourcePath": rel_path,
                "decorators": dfn.decorators,
                "extendTarget": dfn.extend_target,
                "isExported": dfn.is_exported,
                "uiCalls": dfn.ui_calls,
                "lineStart": dfn.start_line,
                "lineEnd": dfn.end_line,
                "startLine": dfn.start_line,
                "endLine": dfn.end_line,
                "evidenceSource": "fresh_delta",
            }
        }));
    }

    Ok(Some(FileDeltaResult {
        file_id,
        file_kind: "source-file",
        nodes,
        owned_by_parent,
        extra_edges: Vec::new(),
        callers: Vec::new(),
    }))
}

/// Rust 变更文件的轻量 CALLS 边扫描（两端点均做存在性校验）。
fn scan_rust_delta_calls(
    entry: &mut CacheEntry,
    rel_path: &str,
    content: &str,
    callers: &[(String, u32, u32, String)],
) -> u32 {
    if callers.is_empty() {
        return 0;
    }
    let mut added = 0u32;
    for (line_idx, line) in content.lines().enumerate() {
        let line_num = (line_idx + 1) as u32;
        let trimmed = line.trim();
        if trimmed.starts_with("//")
            || trimmed.starts_with("/*")
            || trimmed.is_empty()
            || trimmed.starts_with("use ")
            || trimmed.starts_with("#[")
            || trimmed.starts_with("struct ")
            || trimmed.starts_with("impl ")
            || trimmed.starts_with("trait ")
            || trimmed.starts_with("enum ")
            || trimmed.starts_with('}')
            || trimmed.starts_with('{')
            || trimmed.starts_with(',')
        {
            continue;
        }
        let scan_text = if trimmed.starts_with("pub fn ")
            || trimmed.starts_with("pub async fn ")
            || trimmed.starts_with("fn ")
            || trimmed.starts_with("async fn ")
            || trimmed.starts_with("pub const fn ")
        {
            if let Some(brace_pos) = trimmed.find('{') {
                &trimmed[brace_pos + 1..]
            } else {
                continue;
            }
        } else if (trimmed.starts_with("return") || trimmed.starts_with("let "))
            && !trimmed.contains('(')
        {
            continue;
        } else {
            trimmed
        };
        if scan_text.trim().is_empty() {
            continue;
        }
        let Some((caller_name, _, _, caller_id)) = callers
            .iter()
            .find(|(_, ls, le, _)| line_num >= *ls && line_num <= *le)
        else {
            continue;
        };
        let bytes = scan_text.as_bytes();
        let mut pos = 0;
        while pos < bytes.len() {
            if bytes[pos] == b'(' && pos > 0 {
                let mut start = pos;
                while start > 0 && (bytes[start - 1] == b'.' || bytes[start - 1] == b':') {
                    start -= 1;
                }
                let id_end = start;
                while start > 0
                    && (bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_')
                {
                    start -= 1;
                }
                if start < id_end {
                    let callee_name = &scan_text[start..id_end];
                    if callee_name == caller_name.as_str()
                        || [
                            "if",
                            "for",
                            "while",
                            "match",
                            "Some",
                            "None",
                            "Ok",
                            "Err",
                            "Vec",
                            "Box",
                            "Arc",
                            "Rc",
                            "String",
                            "println",
                            "format",
                            "panic",
                            "assert",
                            "unwrap",
                            "expect",
                            "clone",
                            "to_string",
                            "new",
                            "default",
                        ]
                        .contains(&callee_name)
                    {
                        pos += 1;
                        continue;
                    }
                    let target_node_id = entry
                        .graph_view
                        .symbols_by_name
                        .get(&callee_name.to_lowercase())
                        .and_then(|syms| syms.first())
                        .and_then(|n| n["id"].as_str().map(str::to_string));
                    if let Some(target_nid) = target_node_id {
                        let source_key = format!("symbol:{caller_id}");
                        let gv = graph_view_arc_mut(&mut entry.graph_view);
                        if push_checked_edge(
                            gv,
                            json!({
                                "id": format!("{rel_path}::delta_call::{line_num}::{callee_name}"),
                                "type": "CALLS",
                                "source": source_key,
                                "target": target_nid,
                                "properties": {
                                    "calleeName": callee_name,
                                    "callKind": "free-function",
                                    "confidence": 0.60,
                                    "reason": "delta_call_extracted_from_modified_file",
                                    "sourcePath": rel_path,
                                    "lineStart": line_num,
                                    "rawText": trimmed,
                                    "evidenceSource": "fresh_delta",
                                }
                            }),
                        ) {
                            added += 1;
                        }
                    }
                }
            }
            pos += 1;
        }
    }
    added
}

/// TS/JS 变更文件的轻量 CALLS 边扫描（直接使用真实节点 ID，禁止盲拼 `symbol:` 前缀）。
fn scan_tsjs_delta_calls(
    entry: &mut CacheEntry,
    rel_path: &str,
    content: &str,
    callers: &[(String, u32, u32, String)],
) -> u32 {
    if callers.is_empty() {
        return 0;
    }
    let mut added = 0u32;
    for (line_idx, line) in content.lines().enumerate() {
        let line_num = (line_idx + 1) as u32;
        let trimmed = line.trim();
        if trimmed.is_empty()
            || trimmed.starts_with("//")
            || trimmed.starts_with("/*")
            || trimmed.starts_with('*')
        {
            continue;
        }
        let Some((caller_name, _, _, caller_node_id)) = callers
            .iter()
            .find(|(_, ls, le, _)| line_num >= *ls && line_num <= *le)
        else {
            continue;
        };
        let bytes = trimmed.as_bytes();
        let mut pos = 0;
        while pos < bytes.len() {
            if bytes[pos] != b'(' || pos == 0 {
                pos += 1;
                continue;
            }
            let mut start = pos;
            while start > 0 && (bytes[start - 1] == b'.' || bytes[start - 1] == b'?') {
                start -= 1;
            }
            let id_end = start;
            while start > 0
                && (bytes[start - 1].is_ascii_alphanumeric()
                    || bytes[start - 1] == b'_'
                    || bytes[start - 1] == b'$')
            {
                start -= 1;
            }
            if start < id_end {
                let callee_name = &trimmed[start..id_end];
                if [
                    "if", "for", "while", "switch", "catch", "return", "typeof", "void", "delete",
                    "new", "throw", "console", "Math", "JSON", "Object", "Array", "Promise",
                    "String", "Number", "Boolean",
                ]
                .contains(&callee_name)
                    || callee_name == caller_name.as_str()
                {
                    pos += 1;
                    continue;
                }
                let target_node_id = entry
                    .graph_view
                    .symbols_by_name
                    .get(&callee_name.to_lowercase())
                    .and_then(|syms| syms.first())
                    .and_then(|n| n["id"].as_str().map(str::to_string));
                if let Some(target_nid) = target_node_id {
                    let gv = graph_view_arc_mut(&mut entry.graph_view);
                    if push_checked_edge(
                        gv,
                        json!({
                            "id": format!("{rel_path}::tsjs_delta_call::{line_num}::{callee_name}"),
                            "type": "CALLS",
                            "source": caller_node_id,
                            "target": target_nid,
                            "properties": {
                                "calleeName": callee_name,
                                "callKind": "tsjs-member-or-call",
                                "confidence": 0.55,
                                "reason": "tsjs_delta_call_extracted_from_modified_file",
                                "sourcePath": rel_path,
                                "lineStart": line_num,
                                "evidenceSource": "fresh_delta",
                            }
                        }),
                    ) {
                        added += 1;
                    }
                }
            }
            pos += 1;
        }
    }
    added
}

/// Layer 1（内存 stale）与 Layer 2（持久 stale）共用的单一增量 overlay 入口。
pub(super) fn apply_stale_delta_overlay(
    entry: &mut CacheEntry,
    root_path: &Path,
    language: &str,
    file_stale_reason: Option<&StaleReason>,
) -> DeltaApplySummary {
    let mut summary = DeltaApplySummary::default();
    let root_canonical = root_path
        .canonicalize()
        .unwrap_or_else(|_| root_path.to_path_buf());

    let files_to_extract: Vec<String> = match file_stale_reason {
        Some(StaleReason::FileAdded(files)) | Some(StaleReason::FileModified(files)) => files
            .iter()
            .filter(|f| is_delta_source_path(f, language))
            .cloned()
            .collect(),
        _ => Vec::new(),
    };
    let removed_source_files: Vec<String> = match file_stale_reason {
        Some(StaleReason::FileRemoved(files)) => files
            .iter()
            .filter(|f| is_delta_source_path(f, language))
            .cloned()
            .collect(),
        _ => Vec::new(),
    };

    // purge 前记录既有 file_id（保护 C++/TS/ArkTS 既有基线边与文件节点身份）。
    let existing_file_ids = snapshot_existing_file_ids(entry, &files_to_extract);

    purge_delta_nodes(
        entry,
        &files_to_extract,
        &root_canonical,
        &existing_file_ids,
    );
    purge_delta_nodes(
        entry,
        &removed_source_files,
        &root_canonical,
        &HashMap::new(),
    );
    for file in &removed_source_files {
        entry.delta.removed_files.insert(file.clone());
        entry.delta.replaced_files.remove(file);
        entry.delta.failures.remove(file);
    }
    for file in &files_to_extract {
        entry.delta.replaced_files.insert(file.clone());
        entry.delta.removed_files.remove(file);
        entry.delta.failures.remove(file);
    }

    if files_to_extract.is_empty() {
        return summary;
    }

    // 1. Rust 增量提取（严格限定 .rs，防止把前端 bundle 送入 Rust grammar）。
    let rust_files: Vec<String> = files_to_extract
        .iter()
        .filter(|path| path.ends_with(".rs"))
        .cloned()
        .collect();
    if !rust_files.is_empty() {
        let extractor = gitnexus_project_model::item::create_best_extractor();
        let mut rust_call_inputs: Vec<(String, String, Vec<(String, u32, u32, String)>)> =
            Vec::new();
        for rel_path in &rust_files {
            let safe_path = match delta_path_within_root(&root_canonical, rel_path) {
                Ok(p) => p,
                Err(reason) => {
                    entry
                        .delta
                        .failures
                        .insert(rel_path.clone(), ("boundary".to_string(), reason));
                    continue;
                }
            };
            let content = match std::fs::read_to_string(&safe_path) {
                Ok(c) => c,
                Err(error) => {
                    entry
                        .delta
                        .failures
                        .insert(rel_path.clone(), ("read".to_string(), error.to_string()));
                    continue;
                }
            };
            let Some((package, module_path)) = delta_symbol_identity(entry, rel_path) else {
                entry.delta.failures.insert(
                    rel_path.clone(),
                    (
                        "identity".to_string(),
                        "package-ownership-unknown".to_string(),
                    ),
                );
                continue;
            };
            let input = gitnexus_project_model::item::ItemExtractionInput {
                source_path: rel_path.clone(),
                source_text: content.clone(),
                package_name: package,
                target_name: None,
                module_path,
            };
            let output = gitnexus_project_model::item::extract_symbols_from_files(
                extractor.as_ref(),
                std::slice::from_ref(&input),
            );
            let parse_error = output.diagnostics.iter().find(|diagnostic| {
                diagnostic.code
                    == gitnexus_project_model::diagnostic::codes::TREE_SITTER_PARSE_ERROR
                    && diagnostic.source_path == *rel_path
            });
            if let Some(diagnostic) = parse_error {
                entry.delta.failures.insert(
                    rel_path.clone(),
                    ("parse".to_string(), diagnostic.message.clone()),
                );
                continue;
            }
            insert_delta_symbol_nodes(entry, rel_path, &output.symbols);
            summary.delta_symbol_count += output.symbols.len() as u32;
            summary.delta_files.push(rel_path.clone());
            let callers: Vec<(String, u32, u32, String)> = output
                .symbols
                .iter()
                .filter(|s| s.symbol_kind == "function" || s.symbol_kind == "method")
                .map(|s| (s.name.clone(), s.line_start, s.line_end, s.id.clone()))
                .collect();
            rust_call_inputs.push((rel_path.clone(), content, callers));
        }
        for (rel_path, content, callers) in &rust_call_inputs {
            summary.delta_call_count += scan_rust_delta_calls(entry, rel_path, content, callers);
        }
    }

    // 2. ObjC 增量提取（复用全量头文件准入与 canonical 边界）。
    #[cfg(feature = "tree-sitter-objc")]
    if language == "objc" {
        let admission = gitnexus_objc::project_header_admission(root_path);
        let (objc_nodes, objc_failures, objc_notices, objc_files) =
            extract_objc_delta_files(&files_to_extract, root_path, &admission);
        for (file, failure) in objc_failures {
            entry.delta.failures.insert(file, failure);
        }
        entry.delta.notices.extend(objc_notices);
        for (file, nodes) in &objc_nodes {
            let file_kind = if file.ends_with(".h") {
                "header-file"
            } else {
                "source-file"
            };
            insert_delta_symbol_values(entry, file, file_kind, nodes);
            summary.delta_symbol_count += nodes.len() as u32;
        }
        summary.delta_files.extend(objc_files);
        let (synced, sync_notices) = sync_objc_header_admission(entry, root_path, &admission);
        summary.delta_symbol_count += synced;
        entry.delta.notices.extend(sync_notices);
    }

    // 3. TS / JS / Python / Go / C / C++ / ArkTS 全图同构增量提取。
    if language != "rust" && language != "objc" {
        let mut tsjs_call_inputs: Vec<(String, String, Vec<(String, u32, u32, String)>)> =
            Vec::new();
        for rel_path in &files_to_extract {
            if rel_path.ends_with(".rs") {
                continue;
            }
            let safe_path = match delta_path_within_root(&root_canonical, rel_path) {
                Ok(p) => p,
                Err(reason) => {
                    entry
                        .delta
                        .failures
                        .insert(rel_path.clone(), ("boundary".to_string(), reason));
                    continue;
                }
            };
            let content = match std::fs::read_to_string(&safe_path) {
                Ok(c) => c,
                Err(error) => {
                    entry
                        .delta
                        .failures
                        .insert(rel_path.clone(), ("read".to_string(), error.to_string()));
                    continue;
                }
            };
            let existing_fid = existing_file_ids.get(rel_path).map(String::as_str);
            match extract_lang_delta_file(
                rel_path,
                &content,
                language,
                &root_canonical,
                existing_fid,
            ) {
                Ok(Some(file_delta)) => {
                    let count = file_delta.nodes.len() as u32;
                    insert_delta_symbol_values_with_file_id(
                        entry,
                        rel_path,
                        &file_delta.file_id,
                        file_delta.file_kind,
                        &file_delta.nodes,
                        &file_delta.owned_by_parent,
                        &file_delta.extra_edges,
                    );
                    summary.delta_symbol_count += count;
                    if count > 0 || !file_delta.callers.is_empty() {
                        summary.delta_files.push(rel_path.clone());
                    }
                    if is_tsjs_path(rel_path) && !file_delta.callers.is_empty() {
                        tsjs_call_inputs.push((rel_path.clone(), content, file_delta.callers));
                    }
                }
                Ok(None) => {}
                Err((stage, reason)) => {
                    entry
                        .delta
                        .failures
                        .insert(rel_path.clone(), (stage, reason));
                }
            }
        }
        for (rel_path, content, callers) in &tsjs_call_inputs {
            summary.delta_call_count += scan_tsjs_delta_calls(entry, rel_path, content, callers);
        }
    }

    summary
}

/// 用当前 GraphView 生成有效结果快照：节点/边/诊断 + 混合快照完整性契约。
///
/// `complete` 恒为 false：混合快照由“未变文件的旧分析 + 变更文件的新提取”组成，
/// 不能声称整体重新分析过；旧证据只能在 `historicalFiles` 中作为历史身份出现。
pub(super) fn finalize_delta_snapshot(entry: &mut CacheEntry, reason_code: &str) {
    let baseline_analysis = entry
        .baseline_analyze_result
        .get("graph")
        .and_then(|graph| graph.get("analysis"))
        .cloned()
        .unwrap_or(Value::Null);
    let mut nodes: Vec<Value> = entry
        .graph_view
        .nodes_by_id
        .values()
        .map(|node| node.as_ref().clone())
        .collect();
    nodes.sort_by(|left, right| {
        left["id"]
            .as_str()
            .unwrap_or("")
            .cmp(right["id"].as_str().unwrap_or(""))
    });
    let mut edge_map: BTreeMap<String, Value> = BTreeMap::new();
    for edges in entry.graph_view.outgoing.values() {
        for edge in edges {
            let key = edge["id"].as_str().map(str::to_string).unwrap_or_else(|| {
                format!(
                    "{}|{}|{}",
                    edge["type"].as_str().unwrap_or(""),
                    edge["source"].as_str().unwrap_or(""),
                    edge["target"].as_str().unwrap_or("")
                )
            });
            edge_map.entry(key).or_insert_with(|| edge.as_ref().clone());
        }
    }
    let edges: Vec<Value> = edge_map.into_values().collect();
    let diagnostics: Vec<Value> = entry
        .graph_view
        .diagnostics
        .iter()
        .map(|diagnostic| diagnostic.as_ref().clone())
        .collect();
    let symbol_count = nodes
        .iter()
        .filter(|node| crate::graph_projection::is_symbol_node(node))
        .count();

    let delta = entry.delta.clone();
    let baseline_complete = baseline_analysis.get("complete").and_then(Value::as_bool);
    let baseline_analyzed: Vec<String> = baseline_analysis
        .get("analyzedFiles")
        .and_then(Value::as_array)
        .map(|files| {
            files
                .iter()
                .filter_map(|file| file.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let baseline_failed: Vec<Value> = baseline_analysis
        .get("failedFiles")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let baseline_skipped: Vec<Value> = baseline_analysis
        .get("skippedFiles")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut reasons: Vec<Value> = baseline_analysis
        .get("reasons")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    reasons.push(json!(format!(
        "incremental-overlay:{}: mixed snapshot (baseline analysis + fresh delta)",
        reason_code
    )));
    if !delta.replaced_files.is_empty() {
        reasons.push(json!(format!(
            "incremental-overlay: replaced {} file(s)",
            delta.replaced_files.len()
        )));
    }
    if !delta.removed_files.is_empty() {
        reasons.push(json!(format!(
            "incremental-overlay: tombstoned {} deleted file(s)",
            delta.removed_files.len()
        )));
    }
    for notice in &delta.notices {
        reasons.push(json!(notice.clone()));
    }
    let mut failed_files = baseline_failed;
    for (file, (stage, reason)) in &delta.failures {
        failed_files.push(json!({"file": file, "stage": stage, "reason": reason}));
        reasons.push(json!(format!(
            "{file}: incremental {stage} failed: {reason}"
        )));
    }
    // 失败/删除的文件不再计入 analyzed：当前状态未验证。
    let analyzed_files: Vec<String> = baseline_analyzed
        .into_iter()
        .filter(|file| !delta.removed_files.contains(file) && !delta.failures.contains_key(file))
        .collect();
    let mut discarded_files: BTreeSet<String> = delta.replaced_files.clone();
    discarded_files.extend(delta.removed_files.iter().cloned());
    discarded_files.extend(delta.failures.keys().cloned());
    let discarded_files: Vec<String> = discarded_files.into_iter().collect();
    let analysis = json!({
        "complete": false,
        "snapshotKind": "mixed_delta_baseline",
        "baselineComplete": baseline_complete,
        "staleReason": reason_code,
        "analyzedFiles": analyzed_files,
        "failedFiles": failed_files,
        "skippedFiles": baseline_skipped,
        "replacedFiles": delta.replaced_files.iter().cloned().collect::<Vec<_>>(),
        "removedFiles": delta.removed_files.iter().cloned().collect::<Vec<_>>(),
        // 旧证据已被丢弃（不保留），因此 historicalFiles 为空；丢弃清单单独声明。
        "historicalFiles": Vec::<String>::new(),
        "discardedFromBaseline": discarded_files,
        "reasons": reasons,
        "coverageScope": "changed-files-refreshed; unchanged-files-from-stale-baseline",
    });

    let node_count = nodes.len();
    let edge_count = edges.len();
    let mut effective = (*entry.baseline_analyze_result).clone();
    if let Some(graph) = effective.get_mut("graph").and_then(Value::as_object_mut) {
        graph.insert("nodes".to_string(), Value::Array(nodes));
        graph.insert("edges".to_string(), Value::Array(edges));
        graph.insert("diagnostics".to_string(), Value::Array(diagnostics));
        graph.insert("analysis".to_string(), analysis);
    }
    if let Some(summary) = effective.get_mut("summary").and_then(Value::as_object_mut) {
        if summary.contains_key("symbolCount") {
            summary.insert("symbolCount".to_string(), json!(symbol_count));
        }
        if summary.contains_key("nodeCount") {
            summary.insert("nodeCount".to_string(), json!(node_count));
        }
        if summary.contains_key("edgeCount") {
            summary.insert("edgeCount".to_string(), json!(edge_count));
        }
    }
    entry.analyze_result = Arc::new(effective);
    entry.delta.applied = true;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delta_overlay_modify_and_delete_produce_zero_dangling_edges() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("sib.c"), "int keep_fn(void) { return 1; }\n").unwrap();
        std::fs::write(root.join("a.c"), "int old_fn(void) { return 1; }\n").unwrap();
        let baseline = json!({
            "graph": {
                "nodes": [
                    {"id": "file:sib.c", "kind": "source-file", "label": "sib.c", "properties": {"sourcePath": "sib.c"}},
                    {"id": "c:sym:sib.c:function:keep_fn:1", "kind": "symbol", "label": "keep_fn", "properties": {"name": "keep_fn", "symbolKind": "function", "sourcePath": "sib.c"}},
                    {"id": "file:a.c", "kind": "source-file", "label": "a.c", "properties": {"sourcePath": "a.c"}},
                    {"id": "c:sym:a.c:function:old_fn:1", "kind": "symbol", "label": "old_fn", "properties": {"name": "old_fn", "symbolKind": "function", "sourcePath": "a.c"}}
                ],
                "edges": [
                    {"id": "def:sib", "type": "DEFINES", "source": "file:sib.c", "target": "c:sym:sib.c:function:keep_fn:1", "properties": {}},
                    {"id": "def:a", "type": "DEFINES", "source": "file:a.c", "target": "c:sym:a.c:function:old_fn:1", "properties": {}},
                    {"id": "call:sib_to_a", "type": "CALLS", "source": "c:sym:sib.c:function:keep_fn:1", "target": "c:sym:a.c:function:old_fn:1", "properties": {}}
                ],
                "diagnostics": [],
                "analysis": {"complete": true, "analyzedFiles": ["sib.c", "a.c"]}
            },
            "summary": {"symbolCount": 2, "nodeCount": 4, "edgeCount": 3}
        });
        let gv = Arc::new(GraphView::build(&baseline));
        let mut entry = CacheEntry {
            analyze_result: Arc::new(baseline.clone()),
            graph_view: gv,
            created_at: Instant::now(),
            last_used_at: Instant::now(),
            hit_count: 0,
            analysis_duration_ms: 1,
            estimated_bytes: 0,
            scheduler: json!({}),
            scheduler_files: Vec::new(),
            file_mtimes: HashMap::new(),
            manifest_hashes: HashMap::new(),
            docs_mtimes: HashMap::new(),
            root_canonical: root.canonicalize().unwrap().to_string_lossy().to_string(),
            stale_reason: None,
            initial_native_stamp: None,
            baseline_analyze_result: Arc::new(baseline),
            delta: DeltaState::default(),
        };

        // 校验 push_checked_edge 拒绝悬空目标
        let pushed = push_checked_edge(
            graph_view_arc_mut(&mut entry.graph_view),
            json!({"id": "bad", "type": "CALLS", "source": "c:sym:sib.c:function:keep_fn:1", "target": "missing:node"}),
        );
        assert!(!pushed, "dangling edge must be rejected");

        // 修改 a.c 并通过统一入口刷新
        std::fs::write(root.join("a.c"), "int new_fn(void) { return 2; }\n").unwrap();
        let reason = StaleReason::FileModified(vec!["a.c".to_string()]);
        let _ = apply_stale_delta_overlay(&mut entry, root, "c", Some(&reason));
        finalize_delta_snapshot(&mut entry, "file_modified");

        // 删除 a.c 并再次 finalize
        std::fs::remove_file(root.join("a.c")).unwrap();
        let del = StaleReason::FileRemoved(vec!["a.c".to_string()]);
        let _ = apply_stale_delta_overlay(&mut entry, root, "c", Some(&del));
        finalize_delta_snapshot(&mut entry, "file_removed");

        let nodes = entry.analyze_result["graph"]["nodes"].as_array().unwrap();
        let edges = entry.analyze_result["graph"]["edges"].as_array().unwrap();
        let ids: HashSet<&str> = nodes.iter().filter_map(|n| n["id"].as_str()).collect();
        for edge in edges {
            let s = edge["source"].as_str().unwrap_or("");
            let t = edge["target"].as_str().unwrap_or("");
            assert!(ids.contains(s), "dangling source {s} in edge {edge}");
            assert!(ids.contains(t), "dangling target {t} in edge {edge}");
        }
        assert_eq!(entry.analyze_result["graph"]["analysis"]["complete"], false);
        assert_eq!(
            entry.analyze_result["graph"]["analysis"]["snapshotKind"],
            "mixed_delta_baseline"
        );
    }
}
