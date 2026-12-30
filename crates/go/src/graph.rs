//! Go 图输出构建（包/文件/符号节点、`IMPORTS`/`DEFINES`/`CALLS` 边与 `callEvidence.v1` 证据）。

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::path::PathBuf;

use crate::extractors::call::{is_common_go_method, is_go_builtin, is_go_stdlib_pkg, GoCall};
use crate::extractors::import::GoImport;
use crate::extractors::symbol::{GoSymbol, GoSymbolKind, GoVisibility};
use crate::module_resolution::{pkg_rel_dir_for_file, GoImportKind, GoPackageIndex};
use crate::project::GoProject;

const MAX_EMBED_DEPTH: usize = 6;
const MAX_PREVIEW_CANDIDATES: usize = 12;
const MAX_INDEX_CANDIDATES: usize = 64;
const MAX_SITES_PER_CALLER: usize = 64;
const MAX_EXPRESSION_CHARS: usize = 160;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GoNodeKind {
    Repository,
    Package,
    SourceFile,
    Symbol,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GoGraphNode {
    pub id: String,
    pub kind: GoNodeKind,
    pub label: String,
    #[serde(skip_serializing_if = "serde_json::Value::is_null")]
    pub properties: serde_json::Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum GoEdgeKind {
    ContainsPackage,
    OwnsSource,
    Defines,
    Imports,
    Calls,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GoGraphEdge {
    #[serde(rename = "type")]
    pub kind: GoEdgeKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    pub target: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub properties: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GoGraphOutput {
    #[serde(rename = "schemaVersion")]
    pub schema_version: String,
    pub nodes: Vec<GoGraphNode>,
    pub edges: Vec<GoGraphEdge>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<serde_json::Value>,
}

#[derive(Clone)]
struct SymEntry {
    id: String,
    qualified_name: String,
    kind: GoSymbolKind,
    visibility: GoVisibility,
    start_line: usize,
    end_line: usize,
}

#[derive(Clone)]
struct TypeMeta {
    kind: GoSymbolKind,
    embedded: Vec<String>,
    fields: BTreeMap<String, String>,
    interface_methods: Vec<String>,
}

struct CallAgg {
    first_line: usize,
    lines: Vec<usize>,
    call_count: usize,
    callee: String,
    confidence: f64,
    reason: &'static str,
}

enum GoCallResolution {
    Resolved {
        target_id: String,
        confidence: f64,
        reason: &'static str,
    },
    Ambiguous {
        candidates: Vec<String>,
        reason: &'static str,
    },
    Unresolved,
    IgnoreNoise,
}

struct UnresolvedRec {
    line: usize,
    expression: String,
    reason: &'static str,
    candidate_basis: Option<&'static str>,
    candidate_ids: Vec<String>,
    receiver: Option<serde_json::Value>,
}

fn alloc_unique_node_id(base: String, used: &mut HashSet<String>) -> String {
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

/// 构建完整 Go 项目图（0 重复节点、0 重复边、0 悬空边），并挂载 `callEvidence.v1`。
pub fn build_go_graph(
    project: &GoProject,
    symbols_by_file: &BTreeMap<PathBuf, Vec<GoSymbol>>,
    imports_by_file: &BTreeMap<PathBuf, Vec<GoImport>>,
    calls_by_file: &BTreeMap<PathBuf, Vec<GoCall>>,
    pkg_index: &GoPackageIndex,
) -> GoGraphOutput {
    let mut nodes: Vec<GoGraphNode> = Vec::new();
    let mut edges: Vec<GoGraphEdge> = Vec::new();
    let mut diagnostics: Vec<serde_json::Value> = Vec::new();
    let mut used_ids: HashSet<String> = HashSet::new();

    // 1. Repository 节点
    let repo_id = format!("go:repo:{}", project.root.display());
    used_ids.insert(repo_id.clone());
    nodes.push(GoGraphNode {
        id: repo_id.clone(),
        kind: GoNodeKind::Repository,
        label: project
            .root
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("root")
            .to_string(),
        properties: serde_json::json!({
            "projectKind": format!("{:?}", project.kind),
            "modulePath": project.manifest.as_ref().map(|m| m.module_path.clone()),
        }),
    });

    // 2. Package 节点
    let mut pkg_id_map: BTreeMap<String, String> = BTreeMap::new();
    for pkg_dir in pkg_index.pkg_dir_to_files.keys() {
        let pkg_id = alloc_unique_node_id(format!("go:pkg:{pkg_dir}"), &mut used_ids);
        nodes.push(GoGraphNode {
            id: pkg_id.clone(),
            kind: GoNodeKind::Package,
            label: pkg_dir.clone(),
            properties: serde_json::json!({
                "packageDir": pkg_dir,
            }),
        });
        edges.push(GoGraphEdge {
            kind: GoEdgeKind::ContainsPackage,
            source: Some(repo_id.clone()),
            target: pkg_id.clone(),
            properties: None,
        });
        pkg_id_map.insert(pkg_dir.clone(), pkg_id);
    }

    // 3. SourceFile 节点 + OWNS_SOURCE
    let mut file_id_map: BTreeMap<PathBuf, String> = BTreeMap::new();
    let mut file_pkg_map: BTreeMap<PathBuf, String> = BTreeMap::new();
    for file in &project.source_files {
        let rel = file.strip_prefix(&project.root).unwrap_or(file);
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        let pkg_dir = pkg_rel_dir_for_file(&project.root, file);
        let file_id = alloc_unique_node_id(format!("go:file:{rel_str}"), &mut used_ids);
        let pkg_id = pkg_id_map
            .get(&pkg_dir)
            .cloned()
            .unwrap_or_else(|| repo_id.clone());

        nodes.push(GoGraphNode {
            id: file_id.clone(),
            kind: GoNodeKind::SourceFile,
            label: rel_str.clone(),
            properties: serde_json::json!({
                "sourcePath": rel_str,
                "packageDir": pkg_dir,
            }),
        });
        edges.push(GoGraphEdge {
            kind: GoEdgeKind::OwnsSource,
            source: Some(pkg_id),
            target: file_id.clone(),
            properties: None,
        });
        file_id_map.insert(file.clone(), file_id);
        file_pkg_map.insert(file.clone(), pkg_dir);
    }

    // 4. Symbol 节点 + 查询索引
    let mut entries: Vec<SymEntry> = Vec::new();
    let mut by_pkg_top_name: BTreeMap<(String, String), Vec<usize>> = BTreeMap::new();
    let mut by_pkg_recv_method: BTreeMap<(String, String, String), Vec<usize>> = BTreeMap::new();
    let mut by_global_top_fn: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let mut by_global_method: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let mut callables_by_file: BTreeMap<PathBuf, Vec<usize>> = BTreeMap::new();
    let mut types_by_pkg_name: BTreeMap<(String, String), TypeMeta> = BTreeMap::new();
    let mut types_by_name: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    let mut structs_by_method: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();

    for file in &project.source_files {
        let Some(file_id) = file_id_map.get(file).cloned() else {
            continue;
        };
        let pkg_dir = file_pkg_map.get(file).cloned().unwrap_or_default();
        let Some(syms) = symbols_by_file.get(file) else {
            continue;
        };
        for sym in syms {
            let sym_id = alloc_unique_node_id(
                format!(
                    "go:sym:{}:{}:{}:{}",
                    sym.source_path, sym.kind, sym.qualified_name, sym.start_line
                ),
                &mut used_ids,
            );
            let mut props = serde_json::json!({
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
            });
            if let Some(ref rt) = sym.receiver_type {
                props["ownerName"] = serde_json::json!(rt);
                props["receiverType"] = serde_json::json!(rt);
            }
            if !sym.embedded_types.is_empty() {
                props["embeddedTypes"] = serde_json::json!(sym.embedded_types);
            }

            nodes.push(GoGraphNode {
                id: sym_id.clone(),
                kind: GoNodeKind::Symbol,
                label: sym.name.clone(),
                properties: props,
            });
            edges.push(GoGraphEdge {
                kind: GoEdgeKind::Defines,
                source: Some(file_id.clone()),
                target: sym_id.clone(),
                properties: None,
            });

            let idx = entries.len();
            entries.push(SymEntry {
                id: sym_id,
                qualified_name: sym.qualified_name.clone(),
                kind: sym.kind,
                visibility: sym.visibility,
                start_line: sym.start_line,
                end_line: sym.end_line,
            });

            match sym.kind {
                GoSymbolKind::Function => {
                    by_pkg_top_name
                        .entry((pkg_dir.clone(), sym.name.clone()))
                        .or_default()
                        .push(idx);
                    by_global_top_fn
                        .entry(sym.name.clone())
                        .or_default()
                        .push(idx);
                    callables_by_file.entry(file.clone()).or_default().push(idx);
                }
                GoSymbolKind::Method => {
                    if let Some(ref rt) = sym.receiver_type {
                        by_pkg_recv_method
                            .entry((pkg_dir.clone(), rt.clone(), sym.name.clone()))
                            .or_default()
                            .push(idx);
                        let st = structs_by_method.entry(sym.name.clone()).or_default();
                        let key = (pkg_dir.clone(), rt.clone());
                        if !st.contains(&key) {
                            st.push(key);
                        }
                    }
                    by_global_method
                        .entry(sym.name.clone())
                        .or_default()
                        .push(idx);
                    callables_by_file.entry(file.clone()).or_default().push(idx);
                }
                GoSymbolKind::Struct | GoSymbolKind::Interface => {
                    let mut fields_map = BTreeMap::new();
                    for (k, v) in &sym.fields {
                        fields_map.insert(k.clone(), v.clone());
                    }
                    types_by_pkg_name.insert(
                        (pkg_dir.clone(), sym.name.clone()),
                        TypeMeta {
                            kind: sym.kind,
                            embedded: sym.embedded_types.clone(),
                            fields: fields_map,
                            interface_methods: sym.interface_methods.clone(),
                        },
                    );
                    let list = types_by_name.entry(sym.name.clone()).or_default();
                    let key = (pkg_dir.clone(), sym.name.clone());
                    if !list.contains(&key) {
                        list.push(key);
                    }
                    if sym.kind == GoSymbolKind::Struct {
                        by_pkg_top_name
                            .entry((pkg_dir.clone(), sym.name.clone()))
                            .or_default()
                            .push(idx);
                    }
                }
                _ => {}
            }
        }
    }

    // 5. IMPORTS 边（file -> 内部包节点），并记录文件级导入绑定表
    let mut imported_pkgs_by_file: BTreeMap<PathBuf, BTreeMap<String, GoImportKind>> =
        BTreeMap::new();
    let mut dot_imports_by_file: BTreeMap<PathBuf, Vec<String>> = BTreeMap::new();
    let mut seen_import_edges: HashSet<(String, String)> = HashSet::new();

    for file in &project.source_files {
        let Some(file_id) = file_id_map.get(file) else {
            continue;
        };
        let Some(imps) = imports_by_file.get(file) else {
            continue;
        };
        let local_map = imported_pkgs_by_file.entry(file.clone()).or_default();
        for imp in imps {
            let resolved = pkg_index.resolve_import(&imp.import_path);
            match &resolved {
                GoImportKind::InternalPackage { pkg_rel_dir } => {
                    if let Some(target_pkg_id) = pkg_id_map.get(pkg_rel_dir) {
                        if seen_import_edges.insert((file_id.clone(), target_pkg_id.clone())) {
                            edges.push(GoGraphEdge {
                                kind: GoEdgeKind::Imports,
                                source: Some(file_id.clone()),
                                target: target_pkg_id.clone(),
                                properties: Some(serde_json::json!({
                                    "importPath": imp.import_path,
                                    "line": imp.line,
                                })),
                            });
                        }
                    }
                    if imp.alias.as_deref() == Some(".") {
                        dot_imports_by_file
                            .entry(file.clone())
                            .or_default()
                            .push(pkg_rel_dir.clone());
                    }
                }
                GoImportKind::External => {
                    diagnostics.push(serde_json::json!({
                        "kind": "go-external-import",
                        "severity": "info",
                        "source": file_id,
                        "importPath": imp.import_path,
                        "line": imp.line,
                    }));
                }
                GoImportKind::Stdlib => {}
            }
            if !imp.local_name.is_empty() {
                local_map.insert(imp.local_name.clone(), resolved);
            }
        }
    }

    // 6. CALLS 边解析与聚合（保证 duplicate_edges == 0）
    let mut resolved_calls: BTreeMap<(String, String), CallAgg> = BTreeMap::new();
    let mut evidence_by_caller: BTreeMap<String, Vec<UnresolvedRec>> = BTreeMap::new();

    for file in &project.source_files {
        let Some(file_id) = file_id_map.get(file) else {
            continue;
        };
        let pkg_dir = file_pkg_map.get(file).cloned().unwrap_or_default();
        let Some(calls) = calls_by_file.get(file) else {
            continue;
        };
        let file_callables = callables_by_file
            .get(file)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let local_imports = imported_pkgs_by_file.get(file);
        let dot_imports = dot_imports_by_file
            .get(file)
            .map(Vec::as_slice)
            .unwrap_or(&[]);

        for call in calls {
            let source_id =
                find_caller_id(file_callables, &entries, call).unwrap_or_else(|| file_id.clone());

            match resolve_go_call(
                &pkg_dir,
                call,
                local_imports,
                dot_imports,
                &entries,
                &by_pkg_top_name,
                &by_pkg_recv_method,
                &by_global_top_fn,
                &by_global_method,
                &types_by_pkg_name,
                &types_by_name,
                &structs_by_method,
            ) {
                GoCallResolution::Resolved {
                    target_id,
                    confidence,
                    reason,
                } => {
                    let expr = call
                        .callee_qualified
                        .as_deref()
                        .unwrap_or(&call.callee_name);
                    let agg = resolved_calls
                        .entry((source_id, target_id))
                        .or_insert_with(|| CallAgg {
                            first_line: call.line,
                            lines: Vec::new(),
                            call_count: 0,
                            callee: expr.to_string(),
                            confidence,
                            reason,
                        });
                    agg.call_count += 1;
                    if call.line < agg.first_line {
                        agg.first_line = call.line;
                    }
                    if !agg.lines.contains(&call.line) {
                        agg.lines.push(call.line);
                    }
                    if confidence > agg.confidence {
                        agg.confidence = confidence;
                        agg.reason = reason;
                    }
                }
                GoCallResolution::Ambiguous { candidates, reason } => {
                    let expr = call
                        .callee_qualified
                        .clone()
                        .unwrap_or_else(|| call.callee_name.clone());
                    let receiver = make_receiver_evidence(call);
                    evidence_by_caller
                        .entry(source_id)
                        .or_default()
                        .push(UnresolvedRec {
                            line: call.line,
                            expression: expr,
                            reason,
                            candidate_basis: Some("ambiguous_symbol_name"),
                            candidate_ids: candidates,
                            receiver,
                        });
                }
                GoCallResolution::Unresolved => {
                    let expr = call
                        .callee_qualified
                        .clone()
                        .unwrap_or_else(|| call.callee_name.clone());
                    let receiver = make_receiver_evidence(call);
                    evidence_by_caller
                        .entry(source_id)
                        .or_default()
                        .push(UnresolvedRec {
                            line: call.line,
                            expression: expr,
                            reason: if call.receiver.is_some() {
                                "receiver-call-unresolved"
                            } else {
                                "call-target-unresolved"
                            },
                            candidate_basis: None,
                            candidate_ids: Vec::new(),
                            receiver,
                        });
                }
                GoCallResolution::IgnoreNoise => {}
            }
        }
    }

    for ((src, tgt), mut agg) in resolved_calls {
        agg.lines.sort_unstable();
        edges.push(GoGraphEdge {
            kind: GoEdgeKind::Calls,
            source: Some(src),
            target: tgt,
            properties: Some(serde_json::json!({
                "line": agg.first_line,
                "lines": agg.lines,
                "callCount": agg.call_count,
                "callee": agg.callee,
                "confidence": agg.confidence,
                "reason": agg.reason,
            })),
        });
    }

    // 7. 挂载 callEvidence.v1 未确认/歧义证据与反向索引
    attach_go_call_evidence(&mut nodes, &evidence_by_caller);

    GoGraphOutput {
        schema_version: "v0.1.0".to_string(),
        nodes,
        edges,
        diagnostics,
    }
}

fn make_receiver_evidence(call: &GoCall) -> Option<serde_json::Value> {
    let recv = call.receiver.as_ref()?;
    let mut obj = serde_json::json!({
        "kind": if call.receiver_type_hint.is_some() { "typed" } else { "unknown" },
        "member": call.callee_name,
        "name": recv,
    });
    if let Some(ref th) = call.receiver_type_hint {
        obj["typeHint"] = serde_json::json!(th);
    }
    Some(obj)
}

fn find_caller_id(file_callables: &[usize], entries: &[SymEntry], call: &GoCall) -> Option<String> {
    if let Some(ref cq) = call.caller_qualified {
        if let Some(&idx) = file_callables.iter().find(|&&idx| {
            let e = &entries[idx];
            e.qualified_name == *cq && e.start_line <= call.line && call.line <= e.end_line
        }) {
            return Some(entries[idx].id.clone());
        }
    }
    file_callables
        .iter()
        .copied()
        .filter(|&idx| entries[idx].start_line <= call.line && call.line <= entries[idx].end_line)
        .min_by_key(|&idx| {
            entries[idx]
                .end_line
                .saturating_sub(entries[idx].start_line)
        })
        .map(|idx| entries[idx].id.clone())
}

#[allow(clippy::too_many_arguments)]
fn resolve_go_call(
    pkg_dir: &str,
    call: &GoCall,
    local_imports: Option<&BTreeMap<String, GoImportKind>>,
    dot_imports: &[String],
    entries: &[SymEntry],
    by_pkg_top_name: &BTreeMap<(String, String), Vec<usize>>,
    by_pkg_recv_method: &BTreeMap<(String, String, String), Vec<usize>>,
    by_global_top_fn: &BTreeMap<String, Vec<usize>>,
    by_global_method: &BTreeMap<String, Vec<usize>>,
    types_by_pkg_name: &BTreeMap<(String, String), TypeMeta>,
    types_by_name: &BTreeMap<String, Vec<(String, String)>>,
    structs_by_method: &BTreeMap<String, Vec<(String, String)>>,
) -> GoCallResolution {
    // 1. 选择器调用：recv.Method()
    if let Some(ref recv) = call.receiver {
        let root_recv = recv.split('.').next().unwrap_or(recv);

        // 1a. 导入包调用（仅当单段 recv，如 `service.NewOrder()`）
        if !recv.contains('.') {
            if let Some(kind) = local_imports.and_then(|m| m.get(root_recv)) {
                return match kind {
                    GoImportKind::InternalPackage { pkg_rel_dir } => {
                        match by_pkg_top_name.get(&(pkg_rel_dir.clone(), call.callee_name.clone()))
                        {
                            Some(idxs) => {
                                let exported: Vec<usize> = idxs
                                    .iter()
                                    .copied()
                                    .filter(|&i| {
                                        entries[i].visibility == GoVisibility::Exported
                                            && entries[i].kind == GoSymbolKind::Function
                                    })
                                    .collect();
                                match exported.len() {
                                    1 => GoCallResolution::Resolved {
                                        target_id: entries[exported[0]].id.clone(),
                                        confidence: 0.90,
                                        reason: "go-imported-package-call",
                                    },
                                    n if n > 1 => GoCallResolution::Ambiguous {
                                        candidates: exported
                                            .into_iter()
                                            .map(|i| entries[i].id.clone())
                                            .collect(),
                                        reason: "multiple-package-symbols-match",
                                    },
                                    _ => GoCallResolution::Unresolved,
                                }
                            }
                            None => GoCallResolution::Unresolved,
                        }
                    }
                    GoImportKind::Stdlib | GoImportKind::External => GoCallResolution::IgnoreNoise,
                };
            }
        }

        // 1b. 有接收者类型提示（覆盖 `s.Run()` 与链式字段 `s.repo.Save()`）
        if let Some(ref root_ty) = call.receiver_type_hint {
            let effective_ty = resolve_chained_field_type(
                pkg_dir,
                root_ty,
                recv,
                local_imports,
                types_by_pkg_name,
                types_by_name,
            );
            if let Some((target_pkg, target_ty)) = effective_ty {
                if let Some(meta) = types_by_pkg_name.get(&(target_pkg.clone(), target_ty.clone()))
                {
                    if meta.kind == GoSymbolKind::Interface {
                        let impl_hits = find_interface_impl_methods(
                            meta,
                            &call.callee_name,
                            entries,
                            by_pkg_recv_method,
                            types_by_pkg_name,
                            structs_by_method,
                        );
                        if impl_hits.len() == 1 {
                            return GoCallResolution::Resolved {
                                target_id: impl_hits[0].clone(),
                                confidence: 0.78,
                                reason: "go-interface-impl-method",
                            };
                        }
                        if impl_hits.len() > 1 {
                            return GoCallResolution::Ambiguous {
                                candidates: impl_hits,
                                reason: "multiple-interface-implementations",
                            };
                        }
                    }
                }

                if let Some((target_id, embedded)) = find_method_on_type_or_embedded(
                    &target_pkg,
                    &target_ty,
                    &call.callee_name,
                    entries,
                    by_pkg_recv_method,
                    types_by_pkg_name,
                    types_by_name,
                ) {
                    return GoCallResolution::Resolved {
                        target_id,
                        confidence: if embedded { 0.82 } else { 0.88 },
                        reason: if embedded {
                            "go-embedded-receiver-method"
                        } else {
                            "go-typed-receiver-method"
                        },
                    };
                }
            }
        }

        // 1c. 标准库前缀与通用方法不落入跨类型盲配
        if is_go_stdlib_pkg(root_recv) || is_common_go_method(&call.callee_name) {
            return GoCallResolution::IgnoreNoise;
        }

        // 1d. 全仓唯一方法名启发式兜底；多候选报歧义
        if let Some(idxs) = by_global_method.get(&call.callee_name) {
            return match idxs.len() {
                1 => GoCallResolution::Resolved {
                    target_id: entries[idxs[0]].id.clone(),
                    confidence: 0.55,
                    reason: "go-unique-method-heuristic",
                },
                n if n > 1 => GoCallResolution::Ambiguous {
                    candidates: idxs.iter().map(|&i| entries[i].id.clone()).collect(),
                    reason: "multiple-methods-match-callee",
                },
                _ => GoCallResolution::Unresolved,
            };
        }
        return GoCallResolution::Unresolved;
    }

    // 2. 裸调用：Foo()
    if is_go_builtin(&call.callee_name) {
        return GoCallResolution::IgnoreNoise;
    }

    // 2a. 同包函数调用（跨同包多文件）
    if let Some(idxs) = by_pkg_top_name.get(&(pkg_dir.to_string(), call.callee_name.clone())) {
        let fns: Vec<usize> = idxs
            .iter()
            .copied()
            .filter(|&i| entries[i].kind == GoSymbolKind::Function)
            .collect();
        if fns.len() == 1 {
            return GoCallResolution::Resolved {
                target_id: entries[fns[0]].id.clone(),
                confidence: 0.92,
                reason: "go-same-package-call",
            };
        }
        if fns.len() > 1 {
            return GoCallResolution::Ambiguous {
                candidates: fns.into_iter().map(|i| entries[i].id.clone()).collect(),
                reason: "multiple-same-package-functions-match",
            };
        }
    }

    // 2b. dot import（`import . "pkg"`）
    for target_pkg in dot_imports {
        if let Some(idxs) = by_pkg_top_name.get(&(target_pkg.clone(), call.callee_name.clone())) {
            let exported: Vec<usize> = idxs
                .iter()
                .copied()
                .filter(|&i| {
                    entries[i].visibility == GoVisibility::Exported
                        && entries[i].kind == GoSymbolKind::Function
                })
                .collect();
            if exported.len() == 1 {
                return GoCallResolution::Resolved {
                    target_id: entries[exported[0]].id.clone(),
                    confidence: 0.88,
                    reason: "go-dot-imported-call",
                };
            }
        }
    }

    // 2c. 全仓唯一顶层函数兜底
    if let Some(idxs) = by_global_top_fn.get(&call.callee_name) {
        return match idxs.len() {
            1 => GoCallResolution::Resolved {
                target_id: entries[idxs[0]].id.clone(),
                confidence: 0.60,
                reason: "go-unique-function-match",
            },
            n if n > 1 => GoCallResolution::Ambiguous {
                candidates: idxs.iter().map(|&i| entries[i].id.clone()).collect(),
                reason: "multiple-functions-match-callee",
            },
            _ => GoCallResolution::Unresolved,
        };
    }

    GoCallResolution::Unresolved
}

fn find_type_key(
    pkg_dir: &str,
    type_name: &str,
    local_imports: Option<&BTreeMap<String, GoImportKind>>,
    types_by_pkg_name: &BTreeMap<(String, String), TypeMeta>,
    types_by_name: &BTreeMap<String, Vec<(String, String)>>,
) -> Option<(String, String)> {
    let key = (pkg_dir.to_string(), type_name.to_string());
    if types_by_pkg_name.contains_key(&key) {
        return Some(key);
    }
    if let Some(imports) = local_imports {
        for kind in imports.values() {
            if let GoImportKind::InternalPackage { pkg_rel_dir } = kind {
                let k = (pkg_rel_dir.clone(), type_name.to_string());
                if types_by_pkg_name.contains_key(&k) {
                    return Some(k);
                }
            }
        }
    }
    types_by_name
        .get(type_name)
        .filter(|list| list.len() == 1)
        .map(|list| list[0].clone())
}

fn resolve_chained_field_type(
    pkg_dir: &str,
    root_ty: &str,
    recv_chain: &str,
    local_imports: Option<&BTreeMap<String, GoImportKind>>,
    types_by_pkg_name: &BTreeMap<(String, String), TypeMeta>,
    types_by_name: &BTreeMap<String, Vec<(String, String)>>,
) -> Option<(String, String)> {
    let mut cur = find_type_key(
        pkg_dir,
        root_ty,
        local_imports,
        types_by_pkg_name,
        types_by_name,
    )?;
    let mut parts = recv_chain.split('.');
    let _ = parts.next(); // 跳过根变量名
    for field in parts {
        let field_ty = find_field_type_on_struct_or_embedded(
            &cur.0,
            &cur.1,
            field,
            types_by_pkg_name,
            types_by_name,
        )?;
        cur = find_type_key(
            &cur.0,
            &field_ty,
            local_imports,
            types_by_pkg_name,
            types_by_name,
        )?;
    }
    Some(cur)
}

fn find_field_type_on_struct_or_embedded(
    start_pkg: &str,
    start_ty: &str,
    field: &str,
    types_by_pkg_name: &BTreeMap<(String, String), TypeMeta>,
    types_by_name: &BTreeMap<String, Vec<(String, String)>>,
) -> Option<String> {
    let mut visited = HashSet::new();
    let mut queue = VecDeque::new();
    queue.push_back((start_pkg.to_string(), start_ty.to_string(), 0usize));

    while let Some((pkg, ty, depth)) = queue.pop_front() {
        if depth > MAX_EMBED_DEPTH || !visited.insert((pkg.clone(), ty.clone())) {
            continue;
        }
        let Some(meta) = types_by_pkg_name.get(&(pkg.clone(), ty)) else {
            continue;
        };
        if let Some(ft) = meta.fields.get(field) {
            return Some(ft.clone());
        }
        for emb in &meta.embedded {
            if let Some(next_key) = find_type_key(&pkg, emb, None, types_by_pkg_name, types_by_name)
            {
                queue.push_back((next_key.0, next_key.1, depth + 1));
            }
        }
    }
    None
}

/// 沿结构体匿名嵌入链执行有界 BFS（防循环嵌入）查找方法。
fn find_method_on_type_or_embedded(
    start_pkg: &str,
    start_ty: &str,
    method: &str,
    entries: &[SymEntry],
    by_pkg_recv_method: &BTreeMap<(String, String, String), Vec<usize>>,
    types_by_pkg_name: &BTreeMap<(String, String), TypeMeta>,
    types_by_name: &BTreeMap<String, Vec<(String, String)>>,
) -> Option<(String, bool)> {
    let mut visited = HashSet::new();
    let mut frontier = vec![(start_pkg.to_string(), start_ty.to_string())];
    visited.insert((start_pkg.to_string(), start_ty.to_string()));

    for depth in 0..=MAX_EMBED_DEPTH {
        if frontier.is_empty() {
            break;
        }
        let mut next = Vec::new();
        let mut hits: Vec<String> = Vec::new();
        for (pkg, ty) in frontier {
            if let Some(idxs) =
                by_pkg_recv_method.get(&(pkg.clone(), ty.clone(), method.to_string()))
            {
                if idxs.len() == 1 {
                    let id = entries[idxs[0]].id.clone();
                    if !hits.contains(&id) {
                        hits.push(id);
                    }
                    continue;
                }
            }
            if let Some(meta) = types_by_pkg_name.get(&(pkg.clone(), ty)) {
                for emb in &meta.embedded {
                    if let Some(next_key) =
                        find_type_key(&pkg, emb, None, types_by_pkg_name, types_by_name)
                    {
                        if visited.insert(next_key.clone()) {
                            next.push(next_key);
                        }
                    }
                }
            }
        }
        if hits.len() == 1 {
            return Some((hits.pop().unwrap(), depth > 0));
        }
        if hits.len() > 1 {
            return None;
        }
        frontier = next;
    }
    None
}

/// 查找实现目标 Go 接口全部直接方法的候选结构体（鸭子类型保守匹配）。
fn find_interface_impl_methods(
    iface: &TypeMeta,
    method: &str,
    entries: &[SymEntry],
    by_pkg_recv_method: &BTreeMap<(String, String, String), Vec<usize>>,
    types_by_pkg_name: &BTreeMap<(String, String), TypeMeta>,
    structs_by_method: &BTreeMap<String, Vec<(String, String)>>,
) -> Vec<String> {
    if !iface.interface_methods.iter().any(|m| m == method) {
        return Vec::new();
    }
    let Some(cands) = structs_by_method.get(method) else {
        return Vec::new();
    };
    let mut hits = Vec::new();
    for (spkg, sname) in cands {
        if !types_by_pkg_name
            .get(&(spkg.clone(), sname.clone()))
            .is_some_and(|m| m.kind == GoSymbolKind::Struct)
        {
            continue;
        }
        let satisfies_all = iface.interface_methods.iter().all(|req_m| {
            by_pkg_recv_method.contains_key(&(spkg.clone(), sname.clone(), req_m.clone()))
        });
        if !satisfies_all {
            continue;
        }
        if let Some(idxs) =
            by_pkg_recv_method.get(&(spkg.clone(), sname.clone(), method.to_string()))
        {
            for &i in idxs {
                let id = entries[i].id.clone();
                if !hits.contains(&id) {
                    hits.push(id);
                }
            }
        }
    }
    hits
}

/// 挂载 `callEvidence.v1`（`unresolvedCalls` / `possibleCallerIds` / `additionalCallerOffsets`）。
fn attach_go_call_evidence(
    nodes: &mut [GoGraphNode],
    evidence_by_caller: &BTreeMap<String, Vec<UnresolvedRec>>,
) {
    if evidence_by_caller.is_empty() {
        return;
    }
    let valid_ids: BTreeSet<String> = nodes.iter().map(|n| n.id.clone()).collect();
    let mut possible: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut overflow: BTreeMap<String, BTreeMap<String, Vec<usize>>> = BTreeMap::new();

    for node in nodes.iter_mut() {
        let Some(records) = evidence_by_caller.get(&node.id) else {
            continue;
        };
        let mut deduped: BTreeMap<(u64, String, String), (serde_json::Value, Vec<String>)> =
            BTreeMap::new();
        for rec in records {
            let expr: String = rec
                .expression
                .trim()
                .chars()
                .take(MAX_EXPRESSION_CHARS)
                .collect();
            if expr.is_empty() {
                continue;
            }
            let valid_cands: BTreeSet<String> = rec
                .candidate_ids
                .iter()
                .filter(|id| valid_ids.contains(*id))
                .cloned()
                .collect();
            let total_valid = valid_cands.len();
            let indexed: Vec<String> = valid_cands.into_iter().take(MAX_INDEX_CANDIDATES).collect();
            let preview_len = indexed.len().min(MAX_PREVIEW_CANDIDATES);

            let mut site = serde_json::json!({
                "line": rec.line as u64,
                "column": 0u64,
                "expression": expr,
                "reason": rec.reason,
                "candidateIds": &indexed[..preview_len],
                "candidateCount": total_valid as u64,
            });
            if let Some(basis) = rec.candidate_basis {
                site["candidateBasis"] = serde_json::json!(basis);
            }
            if total_valid > MAX_PREVIEW_CANDIDATES {
                site["candidatesTruncated"] = serde_json::json!(true);
            }
            if total_valid > MAX_INDEX_CANDIDATES {
                site["candidateIndexIncomplete"] = serde_json::json!(true);
            }
            if let Some(ref recv) = rec.receiver {
                site["receiver"] = recv.clone();
            }
            deduped
                .entry((rec.line as u64, expr, rec.reason.to_string()))
                .or_insert((site, indexed));
        }

        // 优先保留有候选的歧义调用点，避免 0 候选站点挤掉影响分析证据。
        let mut items: Vec<(serde_json::Value, Vec<String>)> = deduped.into_values().collect();
        items.sort_by(|(a, _), (b, _)| {
            let a_has = a["candidateCount"].as_u64().unwrap_or(0) > 0;
            let b_has = b["candidateCount"].as_u64().unwrap_or(0) > 0;
            b_has
                .cmp(&a_has)
                .then_with(|| {
                    a["line"]
                        .as_u64()
                        .unwrap_or(0)
                        .cmp(&b["line"].as_u64().unwrap_or(0))
                })
                .then_with(|| {
                    a["expression"]
                        .as_str()
                        .unwrap_or("")
                        .cmp(b["expression"].as_str().unwrap_or(""))
                })
        });
        items.truncate(MAX_SITES_PER_CALLER);
        if items.is_empty() {
            continue;
        }

        let mut sites = Vec::with_capacity(items.len());
        for (offset, (site, indexed)) in items.into_iter().enumerate() {
            let shown = indexed.len().min(MAX_PREVIEW_CANDIDATES);
            for (idx, target_id) in indexed.into_iter().enumerate() {
                possible
                    .entry(target_id.clone())
                    .or_default()
                    .insert(node.id.clone());
                if idx >= shown {
                    overflow
                        .entry(target_id)
                        .or_default()
                        .entry(node.id.clone())
                        .or_default()
                        .push(offset);
                }
            }
            sites.push(site);
        }
        node.properties["unresolvedCalls"] = serde_json::Value::Array(sites);
    }

    for node in nodes.iter_mut() {
        if let Some(callers) = possible.get(&node.id) {
            node.properties["possibleCallerIds"] =
                serde_json::json!(callers.iter().collect::<Vec<_>>());
        }
        if let Some(map) = overflow.get(&node.id) {
            node.properties["additionalCallerOffsets"] = serde_json::json!(map);
        }
    }
}
