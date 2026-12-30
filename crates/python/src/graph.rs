//! Graph output for Python project model and symbol extraction.
//!
//! Produces a language-agnostic graph structure (nodes + edges) compatible
//! with the project-model `GraphOutput` JSON schema.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use crate::extractors::call::{
    is_common_python_stdlib_method, is_common_python_stdlib_module_call,
    is_common_python_test_or_framework_call, is_python_builtin, PythonCall,
};
use crate::extractors::import::PythonImport;
use crate::extractors::symbol::{PythonSymbol, PythonSymbolKind};
use crate::graph_evidence::{
    PythonCallEvidenceCollector, PythonReceiverEvidence, PythonUnresolvedCallRecord,
};
use crate::module_resolution::PythonModuleIndex;
use crate::project::PythonProject;

// ---------------------------------------------------------------------------
// Node types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PythonNodeKind {
    Repository,
    SourceFile,
    Package,
    Symbol,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PythonGraphNode {
    pub id: String,
    pub kind: PythonNodeKind,
    pub label: String,
    #[serde(skip_serializing_if = "serde_json::Value::is_null")]
    pub properties: serde_json::Value,
}

// ---------------------------------------------------------------------------
// Edge types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PythonEdgeKind {
    OwnsSource,
    Defines,
    Imports,
    Contains,
    Calls,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PythonGraphEdge {
    #[serde(rename = "type")]
    pub kind: PythonEdgeKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    pub target: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub properties: Option<serde_json::Value>,
}

// ---------------------------------------------------------------------------
// Graph output
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PythonGraphOutput {
    #[serde(rename = "schemaVersion")]
    pub schema_version: String,
    pub nodes: Vec<PythonGraphNode>,
    pub edges: Vec<PythonGraphEdge>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<serde_json::Value>,
}

type ImportedSymbolMap = BTreeMap<PathBuf, BTreeMap<String, (PathBuf, String, f64)>>;
type ImportedModuleMap = BTreeMap<PathBuf, BTreeMap<String, (PathBuf, String, f64)>>;

struct CallEdgeAgg {
    first_line: usize,
    lines: Vec<usize>,
    call_count: usize,
    callee: String,
    confidence: f64,
    reason: &'static str,
}

enum CallResolution {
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
}

// ---------------------------------------------------------------------------
// Build graph
// ---------------------------------------------------------------------------

/// Build a Python graph from extracted data.
pub fn build_python_graph(
    project: &PythonProject,
    symbols_by_file: &BTreeMap<PathBuf, Vec<PythonSymbol>>,
    imports_by_file: &BTreeMap<PathBuf, Vec<PythonImport>>,
    calls_by_file: &BTreeMap<PathBuf, Vec<PythonCall>>,
    module_index: Option<&PythonModuleIndex>,
) -> PythonGraphOutput {
    let mut nodes = Vec::new();
    let mut edges = Vec::new();

    let root_path = project.root.to_string_lossy();

    // 1. Repository node
    let repo_id = format!("py:repo:{root_path}");
    nodes.push(PythonGraphNode {
        id: repo_id.clone(),
        kind: PythonNodeKind::Repository,
        label: project
            .root
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("unknown")
            .to_string(),
        properties: serde_json::json!({
            "projectKind": format!("{:?}", project.kind),
        }),
    });

    // 2. Source file nodes + OWNS_SOURCE edges
    let mut file_id_map: BTreeMap<PathBuf, String> = BTreeMap::new();
    let mut file_rel_map: BTreeMap<PathBuf, String> = BTreeMap::new();
    for file in project.source_files.iter().chain(project.stub_files.iter()) {
        let rel = file.strip_prefix(&project.root).unwrap_or(file);
        let rel_str = rel.to_string_lossy().to_string();
        let id = format!("py:src:{rel_str}");
        file_id_map.insert(file.clone(), id.clone());
        file_rel_map.insert(file.clone(), rel_str.clone());
        nodes.push(PythonGraphNode {
            id: id.clone(),
            kind: PythonNodeKind::SourceFile,
            label: rel_str.clone(),
            properties: serde_json::json!({
                "extension": file.extension().and_then(|e| e.to_str()).unwrap_or(""),
                "path": rel_str,
                "sourcePath": rel_str,
            }),
        });
        edges.push(PythonGraphEdge {
            kind: PythonEdgeKind::OwnsSource,
            source: Some(repo_id.clone()),
            target: id,
            properties: None,
        });
    }

    // 3. Symbol nodes + DEFINES / CONTAINS edges
    // 防御性去重：同一 sym.id 若重复出现则不再重复写入节点，保证 duplicate_nodes == 0。
    let mut seen_sym_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
    for (file, symbols) in symbols_by_file {
        let file_id = file_id_map.get(file).cloned().unwrap_or_default();
        for sym in symbols {
            if !seen_sym_ids.insert(sym.id.clone()) {
                continue;
            }
            let mut props = serde_json::json!({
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
            });
            if let Some((parent, _)) = sym.qualified_name.rsplit_once('.') {
                props["parentName"] = serde_json::json!(parent);
            }

            nodes.push(PythonGraphNode {
                id: sym.id.clone(),
                kind: PythonNodeKind::Symbol,
                label: sym.name.clone(),
                properties: props,
            });

            edges.push(PythonGraphEdge {
                kind: PythonEdgeKind::Defines,
                source: Some(file_id.clone()),
                target: sym.id.clone(),
                properties: None,
            });

            // CONTAINS edge: class -> method/constructor（仅限同文件查找父类，避免同名类串线）
            if matches!(
                sym.kind,
                PythonSymbolKind::Method | PythonSymbolKind::Constructor
            ) {
                if let Some((parent_name, _)) = sym.qualified_name.rsplit_once('.') {
                    if let Some(pid) = symbols
                        .iter()
                        .find(|s| {
                            s.qualified_name == parent_name && s.kind == PythonSymbolKind::Class
                        })
                        .map(|s| s.id.clone())
                    {
                        edges.push(PythonGraphEdge {
                            kind: PythonEdgeKind::Contains,
                            source: Some(pid),
                            target: sym.id.clone(),
                            properties: None,
                        });
                    }
                }
            }
        }
    }

    // 4. Import edges（按文件隔离导入作用域，避免跨文件别名串台）
    let mut diagnostics: Vec<serde_json::Value> = Vec::new();
    let mut imported_symbols_by_file: ImportedSymbolMap = BTreeMap::new();
    let mut imported_modules_by_file: ImportedModuleMap = BTreeMap::new();

    for (file, imports) in imports_by_file {
        let file_id = file_id_map.get(file).cloned().unwrap_or_default();
        let file_rel = file_rel_map
            .get(file)
            .cloned()
            .unwrap_or_else(|| file.to_string_lossy().to_string());

        for imp in imports {
            // 动态导入不做静态解析，仅记诊断。
            if imp.module_path.starts_with("importlib")
                || imp.imported_name.as_deref() == Some("import_module")
            {
                diagnostics.push(serde_json::json!({
                    "severity": "info",
                    "kind": "python-dynamic-import-not-resolved",
                    "code": "python-dynamic-import-not-resolved",
                    "sourcePath": file_rel,
                    "message": format!("dynamic import not resolved: {}", imp.module_path),
                    "line": imp.line,
                }));
                continue;
            }

            // 星号导入不展开，遵循保守静态边界。
            if imp.kind == crate::extractors::import::PythonImportKind::StarImport {
                diagnostics.push(serde_json::json!({
                    "severity": "info",
                    "kind": "python-star-import-not-expanded",
                    "code": "python-star-import-not-expanded",
                    "sourcePath": file_rel,
                    "message": format!("star import not expanded: from {} import *", imp.module_path),
                    "line": imp.line,
                }));
                continue;
            }

            if let Some(idx) = module_index {
                match idx.resolve_import(
                    &imp.module_path,
                    imp.imported_name.as_deref(),
                    imp.alias.as_deref(),
                    imp.level,
                    file,
                ) {
                    Ok(resolved) => {
                        if let Some(ref target_file) = resolved.target_file {
                            // 仅当目标文件存在于图中时才发出 Imports 边，确保零悬空边。
                            if let Some(target_id) = file_id_map.get(target_file).cloned() {
                                if let Some(ref sym_name) = resolved.target_symbol {
                                    if sym_name != "*" {
                                        let local_name =
                                            imp.alias.clone().unwrap_or_else(|| sym_name.clone());
                                        imported_symbols_by_file
                                            .entry(file.clone())
                                            .or_default()
                                            .insert(
                                                local_name,
                                                (
                                                    target_file.clone(),
                                                    sym_name.clone(),
                                                    resolved.confidence,
                                                ),
                                            );
                                    }
                                } else {
                                    let local_mod = imp
                                        .alias
                                        .clone()
                                        .or_else(|| imp.imported_name.clone())
                                        .unwrap_or_else(|| imp.module_path.clone());
                                    if !local_mod.is_empty() {
                                        imported_modules_by_file
                                            .entry(file.clone())
                                            .or_default()
                                            .insert(
                                                local_mod,
                                                (
                                                    target_file.clone(),
                                                    resolved.target_module.clone(),
                                                    resolved.confidence,
                                                ),
                                            );
                                    }
                                }

                                edges.push(PythonGraphEdge {
                                    kind: PythonEdgeKind::Imports,
                                    source: Some(file_id.clone()),
                                    target: target_id,
                                    properties: Some(serde_json::json!({
                                        "importKind": format!("{:?}", imp.kind),
                                        "importedName": imp.imported_name,
                                        "alias": imp.alias,
                                        "level": imp.level,
                                        "confidence": resolved.confidence,
                                        "reason": resolved.reason,
                                        "resolvedModule": resolved.target_module,
                                        "resolvedSymbol": resolved.target_symbol,
                                        "line": imp.line,
                                    })),
                                });

                                if let Some(ref sym_name) = resolved.target_symbol {
                                    if sym_name != "*" {
                                        if let Some(sid) = find_symbol_id_in_file(
                                            target_file,
                                            sym_name,
                                            symbols_by_file,
                                        ) {
                                            edges.push(PythonGraphEdge {
                                                kind: PythonEdgeKind::Imports,
                                                source: Some(file_id.clone()),
                                                target: sid,
                                                properties: Some(serde_json::json!({
                                                    "importKind": format!("{:?}", imp.kind),
                                                    "confidence": resolved.confidence,
                                                    "reason": resolved.reason,
                                                    "importedSymbol": sym_name,
                                                })),
                                            });
                                        }
                                    }
                                }
                            } else {
                                diagnostics.push(serde_json::json!({
                                    "severity": "info",
                                    "kind": "python-import-module-not-found",
                                    "code": "python-import-module-not-found",
                                    "sourcePath": file_rel,
                                    "message": format!("module {} not found in project graph", resolved.target_module),
                                    "line": imp.line,
                                }));
                            }
                        } else {
                            diagnostics.push(serde_json::json!({
                                "severity": "info",
                                "kind": "python-import-module-not-found",
                                "code": "python-import-module-not-found",
                                "sourcePath": file_rel,
                                "message": format!("module {} not found in project", resolved.target_module),
                                "line": imp.line,
                            }));
                        }
                    }
                    Err(diag) => {
                        diagnostics.push(serde_json::json!({
                            "severity": "info",
                            "kind": diag.reason_code,
                            "code": diag.reason_code,
                            "sourcePath": file_rel,
                            "message": diag.message,
                            "line": imp.line,
                        }));
                    }
                }
            } else {
                // 无模块索引时不再发出悬空的 py:mod:* 合成边，严格遵守 no-edge 策略，只记诊断。
                diagnostics.push(serde_json::json!({
                    "severity": "info",
                    "kind": "python-import-unindexed",
                    "code": "python-import-unindexed",
                    "sourcePath": file_rel,
                    "message": format!("import '{}' not resolved because module index is unavailable", imp.module_path),
                    "line": imp.line,
                }));
            }
        }
    }

    // 5. CALLS edges（函数/方法 -> 函数/方法；严格遵守 no-edge 策略，绝不生成 py:call-target 假节点）
    let mut resolved_calls: BTreeMap<(String, String), CallEdgeAgg> = BTreeMap::new();
    let mut unresolved_calls: BTreeMap<(String, String), (usize, usize)> = BTreeMap::new();
    let mut call_evidence = PythonCallEvidenceCollector::default();

    for (file, calls) in calls_by_file {
        let Some(file_id) = file_id_map.get(file).cloned() else {
            continue;
        };
        let file_rel = file_rel_map
            .get(file)
            .cloned()
            .unwrap_or_else(|| file.to_string_lossy().to_string());

        for call in calls {
            // caller_qualified 存在时优先映射到所属函数/方法符号；仅模块顶层调用回退到 file_id。
            let source_id =
                resolve_caller_id(file, &call, symbols_by_file).unwrap_or_else(|| file_id.clone());

            match resolve_call_target(
                file,
                &call,
                symbols_by_file,
                &imported_symbols_by_file,
                &imported_modules_by_file,
                module_index,
            ) {
                CallResolution::Resolved {
                    target_id,
                    confidence,
                    reason,
                } => {
                    let entry = resolved_calls
                        .entry((source_id, target_id))
                        .or_insert_with(|| CallEdgeAgg {
                            first_line: call.line,
                            lines: Vec::new(),
                            call_count: 0,
                            callee: call.callee_name.clone(),
                            confidence,
                            reason,
                        });
                    entry.call_count += 1;
                    if call.line < entry.first_line {
                        entry.first_line = call.line;
                    }
                    if !entry.lines.contains(&call.line) {
                        entry.lines.push(call.line);
                    }
                    // 同一 (caller, callee) 对有多处调用时，保留最高置信度及其原因。
                    if confidence > entry.confidence {
                        entry.confidence = confidence;
                        entry.reason = reason;
                    }
                }
                CallResolution::Ambiguous { candidates, reason } => {
                    diagnostics.push(serde_json::json!({
                        "severity": "info",
                        "kind": "python-call-ambiguous",
                        "code": "python-call-ambiguous",
                        "sourcePath": file_rel,
                        "caller": source_id,
                        "callee": call.callee_name,
                        "line": call.line,
                        "candidateCount": candidates.len(),
                        "reason": reason,
                    }));
                    let receiver = call.receiver.as_ref().map(|recv| {
                        let is_this = matches!(recv.as_str(), "self" | "cls" | "super");
                        PythonReceiverEvidence {
                            kind: if is_this { "this" } else { "unknown" },
                            member: call.callee_name.clone(),
                            name: (!is_this).then(|| recv.clone()),
                            type_hint: call.receiver_type_hint.clone(),
                        }
                    });
                    call_evidence.record(PythonUnresolvedCallRecord {
                        caller_id: source_id,
                        line: call.line,
                        column: 0,
                        expression: call
                            .callee_qualified
                            .clone()
                            .unwrap_or_else(|| call.callee_name.clone()),
                        reason,
                        candidate_basis: Some("ambiguous_symbol_name"),
                        candidate_ids: candidates,
                        receiver,
                    });
                }
                CallResolution::Unresolved => {
                    // 跳过裸内置函数及常见标准库容器/IO/测试/Mock/asyncio/标准库模块调用，
                    // 以及外部基类未命中的 `super().__init__()`，避免低价值噪音诊断。
                    let is_external_super_init =
                        call.receiver.as_deref() == Some("super") && call.callee_name == "__init__";
                    let is_noise = is_external_super_init
                        || is_common_python_test_or_framework_call(
                            call.callee_qualified.as_deref(),
                            &call.callee_name,
                        )
                        || is_common_python_stdlib_module_call(call.callee_qualified.as_deref())
                        || if call.receiver.is_none() {
                            is_python_builtin(&call.callee_name)
                        } else {
                            is_common_python_stdlib_method(&call.callee_name)
                        };
                    if !is_noise {
                        let callee_display = call
                            .callee_qualified
                            .clone()
                            .unwrap_or_else(|| call.callee_name.clone());
                        let entry = unresolved_calls
                            .entry((file_rel.clone(), callee_display.clone()))
                            .or_insert((call.line, 0));
                        if call.line < entry.0 {
                            entry.0 = call.line;
                        }
                        entry.1 += 1;

                        let receiver = call.receiver.as_ref().map(|recv| {
                            let is_this = matches!(recv.as_str(), "self" | "cls" | "super");
                            PythonReceiverEvidence {
                                kind: if is_this { "this" } else { "unknown" },
                                member: call.callee_name.clone(),
                                name: (!is_this).then(|| recv.clone()),
                                type_hint: call.receiver_type_hint.clone(),
                            }
                        });
                        call_evidence.record(PythonUnresolvedCallRecord {
                            caller_id: source_id,
                            line: call.line,
                            column: 0,
                            expression: callee_display,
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
                }
            }
        }
    }

    for ((source_id, target_id), mut agg) in resolved_calls {
        agg.lines.sort_unstable();
        edges.push(PythonGraphEdge {
            kind: PythonEdgeKind::Calls,
            source: Some(source_id),
            target: target_id,
            properties: Some(serde_json::json!({
                "confidence": agg.confidence,
                "reason": agg.reason,
                "line": agg.first_line,
                "lines": agg.lines,
                "callCount": agg.call_count,
                "callee": agg.callee,
            })),
        });
    }

    for ((file_rel, callee_display), (first_line, count)) in unresolved_calls {
        diagnostics.push(serde_json::json!({
            "severity": "info",
            "kind": "python-call-unresolved",
            "code": "python-call-unresolved",
            "sourcePath": file_rel,
            "callee": callee_display,
            "line": first_line,
            "callCount": count,
        }));
    }

    // 边去重：保证图边集合语义下 (kind, source, target) 三元组唯一，确保 duplicate_edges == 0。
    let mut seen_edges: HashSet<(PythonEdgeKind, Option<String>, String)> = HashSet::new();
    edges.retain(|e| seen_edges.insert((e.kind, e.source.clone(), e.target.clone())));

    // 挂载 callEvidence.v1 未确认/歧义调用证据与反向候选索引。
    call_evidence.attach_to_nodes(&mut nodes);

    PythonGraphOutput {
        schema_version: "v0.2".to_string(),
        nodes,
        edges,
        diagnostics,
    }
}

fn is_callable_kind(kind: PythonSymbolKind) -> bool {
    matches!(
        kind,
        PythonSymbolKind::Function
            | PythonSymbolKind::AsyncFunction
            | PythonSymbolKind::Method
            | PythonSymbolKind::Constructor
            | PythonSymbolKind::TestFunction
    )
}

fn is_top_level_target_kind(kind: PythonSymbolKind) -> bool {
    matches!(
        kind,
        PythonSymbolKind::Function
            | PythonSymbolKind::AsyncFunction
            | PythonSymbolKind::TestFunction
            | PythonSymbolKind::Class
    )
}

/// 将调用点映射到所属函数/方法符号节点。
/// 仅当处于模块顶层（caller_qualified 为 None）时返回 None，由调用方回退到 file_id。
fn resolve_caller_id(
    file: &Path,
    call: &PythonCall,
    symbols_by_file: &BTreeMap<PathBuf, Vec<PythonSymbol>>,
) -> Option<String> {
    let qname = call.caller_qualified.as_deref()?;
    let syms = symbols_by_file.get(file)?;

    if let Some(exact) = syms
        .iter()
        .find(|s| is_callable_kind(s.kind) && s.qualified_name == qname)
    {
        return Some(exact.id.clone());
    }

    // 兜底：若按限定名未命中，选取覆盖 call.line 的最内层可调用符号。
    syms.iter()
        .filter(|s| {
            is_callable_kind(s.kind) && s.line_start <= call.line && call.line <= s.line_end
        })
        .min_by_key(|s| s.line_end.saturating_sub(s.line_start))
        .map(|s| s.id.clone())
}

/// 若调用目标是 Class 且同文件定义了同名 `__init__` 构造器，则重定向到构造器符号。
fn maybe_redirect_constructor(
    target_file: &Path,
    sym: &PythonSymbol,
    symbols_by_file: &BTreeMap<PathBuf, Vec<PythonSymbol>>,
) -> (String, bool) {
    if sym.kind == PythonSymbolKind::Class {
        let init_qname = format!("{}.__init__", sym.qualified_name);
        if let Some(ctor) = symbols_by_file.get(target_file).and_then(|syms| {
            syms.iter()
                .find(|s| s.kind == PythonSymbolKind::Constructor && s.qualified_name == init_qname)
        }) {
            return (ctor.id.clone(), true);
        }
    }
    (sym.id.clone(), false)
}

fn find_top_level_target<'a>(
    file: &Path,
    name: &str,
    symbols_by_file: &'a BTreeMap<PathBuf, Vec<PythonSymbol>>,
) -> Option<&'a PythonSymbol> {
    symbols_by_file.get(file)?.iter().find(|s| {
        !s.qualified_name.contains('.') && is_top_level_target_kind(s.kind) && s.name == name
    })
}

fn resolve_class_ref(
    class_ref: &str,
    file: &Path,
    symbols_by_file: &BTreeMap<PathBuf, Vec<PythonSymbol>>,
    imported_symbols_by_file: &ImportedSymbolMap,
    imported_modules_by_file: &ImportedModuleMap,
    module_index: Option<&PythonModuleIndex>,
    allow_unique_project_fallback: bool,
) -> Option<(PathBuf, String)> {
    // 1. 同文件显式类匹配
    if let Some(syms) = symbols_by_file.get(file) {
        if let Some(cls) = syms.iter().find(|s| {
            s.kind == PythonSymbolKind::Class
                && (s.qualified_name == class_ref || s.name == class_ref)
        }) {
            return Some((file.to_path_buf(), cls.qualified_name.clone()));
        }
    }

    // 2. mod.Cls 形式：经本文件导入模块表定位
    if let Some((mod_part, cls_name)) = class_ref.rsplit_once('.') {
        if let Some((target_file, target_module, _)) = imported_modules_by_file
            .get(file)
            .and_then(|m| m.get(mod_part))
        {
            if let Some(sym) = find_top_level_target(target_file, cls_name, symbols_by_file) {
                if sym.kind == PythonSymbolKind::Class {
                    return Some((target_file.clone(), sym.qualified_name.clone()));
                }
            }
            if let Some(idx) = module_index {
                if let Some((re_file, re_sym)) =
                    follow_module_reexport(idx, target_file, target_module, cls_name)
                {
                    if let Some(sym) = find_top_level_target(&re_file, &re_sym, symbols_by_file) {
                        if sym.kind == PythonSymbolKind::Class {
                            return Some((re_file, sym.qualified_name.clone()));
                        }
                    }
                }
            }
        }
    }

    // 3. 本文件 from ... import Cls 符号表定位
    if let Some((target_file, target_sym, _)) = imported_symbols_by_file
        .get(file)
        .and_then(|m| m.get(class_ref))
    {
        if let Some(sym) = find_top_level_target(target_file, target_sym, symbols_by_file) {
            if sym.kind == PythonSymbolKind::Class {
                return Some((target_file.clone(), sym.qualified_name.clone()));
            }
        }
    }

    // 4. 仅限显式类型注解/构造提示场景：允许全仓唯一同名类兜底
    if allow_unique_project_fallback && !class_ref.contains('.') {
        let mut matches: Vec<(PathBuf, String)> = Vec::new();
        for (f, syms) in symbols_by_file {
            for sym in syms {
                if sym.kind == PythonSymbolKind::Class && sym.name == class_ref {
                    matches.push((f.clone(), sym.qualified_name.clone()));
                }
            }
        }
        if matches.len() == 1 {
            return matches.pop();
        }
    }

    None
}

fn find_method_on_class(
    cls_file: &Path,
    cls_qname: &str,
    method_name: &str,
    symbols_by_file: &BTreeMap<PathBuf, Vec<PythonSymbol>>,
) -> Option<String> {
    let target_qname = format!("{cls_qname}.{method_name}");
    symbols_by_file
        .get(cls_file)?
        .iter()
        .find(|s| {
            matches!(
                s.kind,
                PythonSymbolKind::Method
                    | PythonSymbolKind::Constructor
                    | PythonSymbolKind::TestFunction
            ) && s.qualified_name == target_qname
        })
        .map(|s| s.id.clone())
}

/// 继承链 BFS 最大搜索深度，防止大型或循环继承网络退化。
const MAX_INHERITANCE_DEPTH: usize = 6;

fn resolve_methods_in_bases(
    file: &Path,
    cls_qname: &str,
    method_name: &str,
    symbols_by_file: &BTreeMap<PathBuf, Vec<PythonSymbol>>,
    imported_symbols_by_file: &ImportedSymbolMap,
    imported_modules_by_file: &ImportedModuleMap,
    module_index: Option<&PythonModuleIndex>,
) -> Vec<String> {
    let mut visited: HashSet<(PathBuf, String)> = HashSet::new();
    visited.insert((file.to_path_buf(), cls_qname.to_string()));
    let mut frontier: Vec<(PathBuf, String)> = vec![(file.to_path_buf(), cls_qname.to_string())];
    let mut found: Vec<String> = Vec::new();

    // 逐层 BFS 查找基类方法：一旦某层命中定义即停止向更深祖父类扩散（符合覆写语义），
    // 并通过 visited 集合防止循环继承死循环。
    for _depth in 0..MAX_INHERITANCE_DEPTH {
        if frontier.is_empty() {
            break;
        }
        let mut next_frontier: Vec<(PathBuf, String)> = Vec::new();
        for (cur_file, cur_qname) in frontier {
            let Some(bases) = symbols_by_file
                .get(&cur_file)
                .and_then(|syms| {
                    syms.iter().find(|s| {
                        s.kind == PythonSymbolKind::Class && s.qualified_name == cur_qname
                    })
                })
                .map(|s| s.bases.clone())
            else {
                continue;
            };
            for base in bases {
                if let Some((base_file, base_qname)) = resolve_class_ref(
                    &base,
                    &cur_file,
                    symbols_by_file,
                    imported_symbols_by_file,
                    imported_modules_by_file,
                    module_index,
                    false,
                ) {
                    if !visited.insert((base_file.clone(), base_qname.clone())) {
                        continue;
                    }
                    if let Some(mid) =
                        find_method_on_class(&base_file, &base_qname, method_name, symbols_by_file)
                    {
                        if !found.contains(&mid) {
                            found.push(mid);
                        }
                    } else {
                        next_frontier.push((base_file, base_qname));
                    }
                }
            }
        }
        if !found.is_empty() {
            break;
        }
        frontier = next_frontier;
    }

    // 返回全部去重基类候选：恰好 1 个时连边，多个时交由上层报 ambiguous 并入五桶候选证据。
    found
}

fn follow_module_reexport(
    idx: &PythonModuleIndex,
    target_file: &Path,
    target_module: &str,
    name: &str,
) -> Option<(PathBuf, String)> {
    if target_file.file_name().and_then(|n| n.to_str()) != Some("__init__.py") {
        return None;
    }
    let exports = idx.re_exports.get(target_module)?;
    let re = exports.iter().find(|e| e.name == name)?;
    let src_file = idx.module_to_file.get(&re.source_module)?.clone();
    Some((src_file, re.source_symbol.clone()))
}

fn resolve_call_target(
    file: &Path,
    call: &PythonCall,
    symbols_by_file: &BTreeMap<PathBuf, Vec<PythonSymbol>>,
    imported_symbols_by_file: &ImportedSymbolMap,
    imported_modules_by_file: &ImportedModuleMap,
    module_index: Option<&PythonModuleIndex>,
) -> CallResolution {
    if let Some(ref recv) = call.receiver {
        // 1. self.foo() / cls.foo()：优先本类方法，其次显式基类唯一方法。
        if matches!(recv.as_str(), "self" | "cls") {
            if let Some(ref cls_qname) = call.caller_class {
                if let Some(mid) =
                    find_method_on_class(file, cls_qname, &call.callee_name, symbols_by_file)
                {
                    return CallResolution::Resolved {
                        target_id: mid,
                        confidence: 0.90,
                        reason: "self-or-cls-same-class-method-call",
                    };
                }
                let mut base_matches = resolve_methods_in_bases(
                    file,
                    cls_qname,
                    &call.callee_name,
                    symbols_by_file,
                    imported_symbols_by_file,
                    imported_modules_by_file,
                    module_index,
                );
                if base_matches.len() == 1 {
                    return CallResolution::Resolved {
                        target_id: base_matches.pop().expect("single base method"),
                        confidence: 0.82,
                        reason: "inherited-base-class-method-call",
                    };
                }
                if base_matches.len() > 1 {
                    return CallResolution::Ambiguous {
                        candidates: base_matches,
                        reason: "multiple-base-class-methods-match",
                    };
                }
            }
        }

        // 2. super().foo()：仅匹配显式基类唯一方法；多继承歧义时保留候选。
        if recv == "super" {
            if let Some(ref cls_qname) = call.caller_class {
                let mut base_matches = resolve_methods_in_bases(
                    file,
                    cls_qname,
                    &call.callee_name,
                    symbols_by_file,
                    imported_symbols_by_file,
                    imported_modules_by_file,
                    module_index,
                );
                if base_matches.len() == 1 {
                    return CallResolution::Resolved {
                        target_id: base_matches.pop().expect("single super base method"),
                        confidence: 0.85,
                        reason: "super-base-class-method-call",
                    };
                }
                if base_matches.len() > 1 {
                    return CallResolution::Ambiguous {
                        candidates: base_matches,
                        reason: "multiple-base-class-methods-match",
                    };
                }
            }
        }

        // 3. module.func() / alias.func()：经本文件导入模块表定位（支持 __init__.py re-export 穿透）。
        if let Some((target_file, target_module, _)) =
            imported_modules_by_file.get(file).and_then(|m| m.get(recv))
        {
            if let Some(sym) =
                find_top_level_target(target_file, &call.callee_name, symbols_by_file)
            {
                let (target_id, _) = maybe_redirect_constructor(target_file, sym, symbols_by_file);
                return CallResolution::Resolved {
                    target_id,
                    confidence: 0.90,
                    reason: "imported-module-qualified-call",
                };
            }
            if let Some(idx) = module_index {
                if let Some((re_file, re_sym)) =
                    follow_module_reexport(idx, target_file, target_module, &call.callee_name)
                {
                    if let Some(sym) = find_top_level_target(&re_file, &re_sym, symbols_by_file) {
                        let (target_id, _) =
                            maybe_redirect_constructor(&re_file, sym, symbols_by_file);
                        return CallResolution::Resolved {
                            target_id,
                            confidence: 0.90,
                            reason: "imported-module-qualified-call",
                        };
                    }
                }
            }
        }

        // 4. ClassName.method()：receiver 直接指向同文件或已导入的类（支持有界基类回退）。
        if let Some((cls_file, cls_qname)) = resolve_class_ref(
            recv,
            file,
            symbols_by_file,
            imported_symbols_by_file,
            imported_modules_by_file,
            module_index,
            false,
        ) {
            if let Some(mid) =
                find_method_on_class(&cls_file, &cls_qname, &call.callee_name, symbols_by_file)
            {
                return CallResolution::Resolved {
                    target_id: mid,
                    confidence: 0.88,
                    reason: "class-qualified-method-call",
                };
            }
            let mut inherited = resolve_methods_in_bases(
                &cls_file,
                &cls_qname,
                &call.callee_name,
                symbols_by_file,
                imported_symbols_by_file,
                imported_modules_by_file,
                module_index,
            );
            if inherited.len() == 1 {
                return CallResolution::Resolved {
                    target_id: inherited.pop().expect("single inherited method"),
                    confidence: 0.82,
                    reason: "inherited-base-class-method-call",
                };
            }
        }

        // 5. 有界接收者提示（显式参数注解、单次局部构造、`with` 绑定或 `__init__` `self.attr`）。
        if let Some(ref hint) = call.receiver_type_hint {
            if let Some((cls_file, cls_qname)) = resolve_class_ref(
                hint,
                file,
                symbols_by_file,
                imported_symbols_by_file,
                imported_modules_by_file,
                module_index,
                true,
            ) {
                if let Some(mid) =
                    find_method_on_class(&cls_file, &cls_qname, &call.callee_name, symbols_by_file)
                {
                    return CallResolution::Resolved {
                        target_id: mid,
                        confidence: 0.80,
                        reason: "typed-or-constructed-receiver-method-call",
                    };
                }
                let mut inherited = resolve_methods_in_bases(
                    &cls_file,
                    &cls_qname,
                    &call.callee_name,
                    symbols_by_file,
                    imported_symbols_by_file,
                    imported_modules_by_file,
                    module_index,
                );
                if inherited.len() == 1 {
                    return CallResolution::Resolved {
                        target_id: inherited.pop().expect("single inherited method"),
                        confidence: 0.78,
                        reason: "typed-or-constructed-receiver-inherited-method-call",
                    };
                }
                if inherited.len() > 1 {
                    return CallResolution::Ambiguous {
                        candidates: inherited,
                        reason: "multiple-base-class-methods-match",
                    };
                }
            }
        }

        // 6. 常见标准库容器/IO/Path/json/re 及测试/Mock/asyncio 调用不做盲配兜底。
        if is_common_python_stdlib_method(&call.callee_name)
            || is_common_python_test_or_framework_call(
                call.callee_qualified.as_deref(),
                &call.callee_name,
            )
        {
            return CallResolution::Unresolved;
        }

        // 7. 保守启发式：仅当全仓恰有 1 个同名 Method 时连边；多个则报 ambiguous。
        let mut method_matches: Vec<String> = Vec::new();
        for syms in symbols_by_file.values() {
            for sym in syms {
                if sym.kind == PythonSymbolKind::Method && sym.name == call.callee_name {
                    method_matches.push(sym.id.clone());
                }
            }
        }
        return match method_matches.len() {
            1 => CallResolution::Resolved {
                target_id: method_matches.pop().expect("single method match"),
                confidence: 0.55,
                reason: "unique-project-method-name-heuristic",
            },
            n if n > 1 => CallResolution::Ambiguous {
                candidates: method_matches,
                reason: "multiple-methods-match-receiver-call",
            },
            _ => CallResolution::Unresolved,
        };
    }

    // 裸调用（无 receiver）解析顺序：
    // 1. 同文件顶层函数/类
    if let Some(sym) = find_top_level_target(file, &call.callee_name, symbols_by_file) {
        let (target_id, is_ctor) = maybe_redirect_constructor(file, sym, symbols_by_file);
        return CallResolution::Resolved {
            target_id,
            confidence: 0.92,
            reason: if is_ctor {
                "same-file-constructor-call"
            } else {
                "same-file-direct-call"
            },
        };
    }

    // 2. 本文件显式导入符号（支持 `from ... import foo as bar`）
    if let Some((target_file, target_sym, imp_conf)) = imported_symbols_by_file
        .get(file)
        .and_then(|m| m.get(&call.callee_name))
    {
        if let Some(sym) = find_top_level_target(target_file, target_sym, symbols_by_file) {
            let (target_id, is_ctor) =
                maybe_redirect_constructor(target_file, sym, symbols_by_file);
            return CallResolution::Resolved {
                target_id,
                confidence: imp_conf.min(0.90),
                reason: if is_ctor {
                    "imported-constructor-call"
                } else {
                    "imported-symbol-call"
                },
            };
        }
    }

    // 3. 裸内置函数不得跨文件盲配到项目符号
    if is_python_builtin(&call.callee_name) {
        return CallResolution::Unresolved;
    }

    // 4. 全仓唯一顶层函数/类兜底（绝不匹配类方法/变量/常量）
    let mut top_matches: Vec<(PathBuf, &PythonSymbol)> = Vec::new();
    for (f, syms) in symbols_by_file {
        for sym in syms {
            if !sym.qualified_name.contains('.')
                && is_top_level_target_kind(sym.kind)
                && sym.name == call.callee_name
            {
                top_matches.push((f.clone(), sym));
            }
        }
    }
    match top_matches.len() {
        1 => {
            let (target_file, sym) = top_matches.pop().expect("single top-level match");
            let (target_id, _) = maybe_redirect_constructor(&target_file, sym, symbols_by_file);
            CallResolution::Resolved {
                target_id,
                confidence: 0.65,
                reason: "unique-project-function-name-match",
            }
        }
        n if n > 1 => CallResolution::Ambiguous {
            candidates: top_matches
                .into_iter()
                .map(|(target_file, sym)| {
                    maybe_redirect_constructor(&target_file, sym, symbols_by_file).0
                })
                .collect(),
            reason: "multiple-top-level-symbols-match",
        },
        _ => CallResolution::Unresolved,
    }
}

/// Find a symbol node ID by name in a specific file.
fn find_symbol_id_in_file(
    file: &Path,
    symbol_name: &str,
    symbols_by_file: &BTreeMap<PathBuf, Vec<PythonSymbol>>,
) -> Option<String> {
    symbols_by_file.get(file).and_then(|syms| {
        syms.iter()
            .find(|s| s.name == symbol_name)
            .map(|s| s.id.clone())
    })
}
