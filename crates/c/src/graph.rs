//! Graph output for C project model and symbol extraction.
//!
//! Produces a language-agnostic graph structure (nodes + edges) compatible
//! with the project-model `GraphOutput` JSON schema.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

use crate::extractors::call::CCall;
use crate::extractors::include::CInclude;
use crate::extractors::symbol::CSymbol;
use crate::graph_calls::{append_c_call_edges, CSymEntry};
use crate::include_resolution::{CIncludeResolver, CResolvedIncludeKind};
use crate::project::CProject;

// ---------------------------------------------------------------------------
// Node types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CNodeKind {
    Repository,
    SourceFile,
    HeaderFile,
    Symbol,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CGraphNode {
    pub id: String,
    pub kind: CNodeKind,
    pub label: String,
    #[serde(skip_serializing_if = "serde_json::Value::is_null")]
    pub properties: serde_json::Value,
}

// ---------------------------------------------------------------------------
// Edge types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CEdgeKind {
    OwnsSource,
    Defines,
    Includes,
    Calls,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CGraphEdge {
    #[serde(rename = "type")]
    pub kind: CEdgeKind,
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
pub struct CGraphOutput {
    #[serde(rename = "schemaVersion")]
    pub schema_version: String,
    pub nodes: Vec<CGraphNode>,
    pub edges: Vec<CGraphEdge>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<serde_json::Value>,
}

// ---------------------------------------------------------------------------
// Build graph
// ---------------------------------------------------------------------------

/// Build a C graph without call edges (kept for backward compatibility).
pub fn build_c_graph(
    project: &CProject,
    symbols: &BTreeMap<PathBuf, Vec<CSymbol>>,
    includes: &BTreeMap<PathBuf, Vec<CInclude>>,
    include_resolver: Option<&CIncludeResolver>,
) -> CGraphOutput {
    let empty_calls = BTreeMap::new();
    build_c_graph_with_calls(project, symbols, includes, &empty_calls, include_resolver)
}

/// Build a complete C graph including header-aware, function-level `CALLS` edges.
pub fn build_c_graph_with_calls(
    project: &CProject,
    symbols: &BTreeMap<PathBuf, Vec<CSymbol>>,
    includes: &BTreeMap<PathBuf, Vec<CInclude>>,
    calls_by_file: &BTreeMap<PathBuf, Vec<CCall>>,
    include_resolver: Option<&CIncludeResolver>,
) -> CGraphOutput {
    let mut nodes = Vec::new();
    let mut edges = Vec::new();
    let mut diagnostics = Vec::new();

    // 1. Repository node
    let repo_id = "repo:root".to_string();
    let root_name = project
        .root
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("root")
        .to_string();
    nodes.push(CGraphNode {
        id: repo_id.clone(),
        kind: CNodeKind::Repository,
        label: root_name,
        properties: serde_json::json!({
            "projectKind": format!("{:?}", project.kind).to_lowercase(),
        }),
    });

    // 2. Source and header file nodes
    let mut file_ids: BTreeMap<PathBuf, String> = BTreeMap::new();
    let mut file_rels: BTreeMap<PathBuf, String> = BTreeMap::new();
    let all_files = project
        .source_files
        .iter()
        .chain(project.header_files.iter());

    for file in all_files {
        let relative = file
            .strip_prefix(&project.root)
            .unwrap_or(file)
            .to_string_lossy()
            .to_string();
        let is_header = file
            .extension()
            .map(|e| e == "h" || e == "inc")
            .unwrap_or(false);
        let kind = if is_header {
            CNodeKind::HeaderFile
        } else {
            CNodeKind::SourceFile
        };
        let file_id = format!("file:{relative}");
        nodes.push(CGraphNode {
            id: file_id.clone(),
            kind,
            label: relative.clone(),
            properties: serde_json::json!({
                "path": relative,
                "sourcePath": relative,
            }),
        });
        edges.push(CGraphEdge {
            kind: CEdgeKind::OwnsSource,
            source: Some(repo_id.clone()),
            target: file_id.clone(),
            properties: None,
        });
        file_ids.insert(file.clone(), file_id);
        file_rels.insert(file.clone(), relative);
    }

    // 3. Symbol nodes（确定性无冲突 ID + 补齐 name / symbolKind / sourcePath / 行号）
    let mut used_sym_ids: HashSet<String> = HashSet::new();
    let mut sym_entries: Vec<CSymEntry> = Vec::new();
    for (file, syms) in symbols {
        let Some(file_id) = file_ids.get(file).cloned() else {
            continue;
        };
        let relative = file_rels
            .get(file)
            .cloned()
            .unwrap_or_else(|| file.to_string_lossy().to_string());
        for (idx, sym) in syms.iter().enumerate() {
            let base_id = format!(
                "c:sym:{relative}:{}:{}:{}",
                sym.kind, sym.name, sym.start_line
            );
            let sym_id = if used_sym_ids.insert(base_id.clone()) {
                base_id
            } else {
                let disambig = format!("{base_id}:{idx}");
                used_sym_ids.insert(disambig.clone());
                disambig
            };
            let kind_str = sym.kind.to_string();
            let props = serde_json::json!({
                "name": sym.name,
                "kind": kind_str,
                "symbolKind": kind_str,
                "fileId": file_id,
                "sourcePath": relative,
                "lineStart": sym.start_line,
                "lineEnd": sym.end_line,
                "startLine": sym.start_line,
                "endLine": sym.end_line,
                "visibility": format!("{:?}", sym.visibility).to_lowercase(),
                "isDefinition": sym.is_definition,
            });
            nodes.push(CGraphNode {
                id: sym_id.clone(),
                kind: CNodeKind::Symbol,
                label: sym.name.clone(),
                properties: props,
            });
            edges.push(CGraphEdge {
                kind: CEdgeKind::Defines,
                source: Some(file_id.clone()),
                target: sym_id.clone(),
                properties: None,
            });
            sym_entries.push(CSymEntry {
                id: sym_id,
                file: file.clone(),
                name: sym.name.clone(),
                kind: sym.kind,
                start_line: sym.start_line,
                end_line: sym.end_line,
                visibility: sym.visibility,
            });
        }
    }

    // 4. Include edges（同步收集已解析的头文件边以驱动 CALLS 消歧）
    let mut resolved_include_pairs: Vec<(PathBuf, PathBuf)> = Vec::new();
    for (file, incs) in includes {
        let Some(source_file_id) = file_ids.get(file).cloned() else {
            continue;
        };

        if let Some(resolver) = include_resolver {
            for inc in incs {
                let resolved = resolver.resolve(file, inc);

                match resolved.resolution_kind {
                    CResolvedIncludeKind::SameDirectory
                    | CResolvedIncludeKind::QuoteIncludeDir
                    | CResolvedIncludeKind::ProjectIncludeDir
                    | CResolvedIncludeKind::ForcedInclude => {
                        if let Some(ref target_file) = resolved.target_file {
                            if let Some(target_id) = file_ids.get(target_file).cloned() {
                                resolved_include_pairs.push((file.clone(), target_file.clone()));
                                edges.push(CGraphEdge {
                                    kind: CEdgeKind::Includes,
                                    source: Some(source_file_id.clone()),
                                    target: target_id,
                                    properties: Some(serde_json::json!({
                                        "confidence": resolved.confidence.unwrap_or(0.0),
                                        "reason": resolved.reason,
                                    })),
                                });
                            }
                        }
                    }
                    CResolvedIncludeKind::SystemExternal => {
                        // 系统/外部头文件不出边。
                    }
                    CResolvedIncludeKind::Unresolved | CResolvedIncludeKind::Ambiguous => {
                        diagnostics.push(serde_json::json!({
                            "kind": resolved.reason,
                            "sourceFile": file.to_string_lossy(),
                            "includePath": inc.path,
                            "line": inc.line,
                            "includeKind": format!("{:?}", inc.kind),
                        }));
                    }
                }
            }

            for forced in resolver.resolve_forced_includes(file) {
                if let Some(ref target_file) = forced.target_file {
                    if let Some(target_id) = file_ids.get(target_file).cloned() {
                        resolved_include_pairs.push((file.clone(), target_file.clone()));
                        edges.push(CGraphEdge {
                            kind: CEdgeKind::Includes,
                            source: Some(source_file_id.clone()),
                            target: target_id,
                            properties: Some(serde_json::json!({
                                "confidence": forced.confidence.unwrap_or(0.0),
                                "reason": forced.reason,
                            })),
                        });
                    }
                }
            }
        } else {
            // 无 compile_commands 时仅做本地头文件文件名匹配兜底。
            for inc in incs {
                if inc.kind == crate::extractors::include::CIncludeKind::Local {
                    let target = file_ids.iter().find(|(p, _)| {
                        p.file_name()
                            .and_then(|n| n.to_str())
                            .map(|name| name == inc.path || inc.path.ends_with(name))
                            .unwrap_or(false)
                    });

                    if let Some((target_file, target_id)) = target {
                        resolved_include_pairs.push((file.clone(), target_file.clone()));
                        edges.push(CGraphEdge {
                            kind: CEdgeKind::Includes,
                            source: Some(source_file_id.clone()),
                            target: target_id.clone(),
                            properties: Some(serde_json::json!({
                                "confidence": 1.0,
                                "reason": "local-include",
                            })),
                        });
                    }
                }
            }
        }
    }

    // 5. 函数级 CALLS 边（依赖已解析 include 闭包做头文件消歧与 static 隔离）
    append_c_call_edges(
        &mut nodes,
        &file_ids,
        &file_rels,
        &sym_entries,
        &resolved_include_pairs,
        calls_by_file,
        &mut edges,
        &mut diagnostics,
    );

    // 6. 图边三元组去重，保证 duplicate_edges == 0。
    let mut seen_edges: HashSet<(CEdgeKind, Option<String>, String)> = HashSet::new();
    edges.retain(|e| seen_edges.insert((e.kind, e.source.clone(), e.target.clone())));

    CGraphOutput {
        schema_version: "v0.2.0".to_string(),
        nodes,
        edges,
        diagnostics,
    }
}
