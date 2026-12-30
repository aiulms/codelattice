//! Graph output for C++ project model and symbol extraction.
//!
//! Produces a language-agnostic graph structure (nodes + edges) compatible
//! with the project-model `GraphOutput` JSON schema.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

use crate::extractors::call::CppCall;
use crate::extractors::include::CppInclude;
use crate::extractors::symbol::{CppStorageClass, CppSymbol, CppSymbolKind};
use crate::graph_calls::{append_cpp_call_edges, CppSymEntry};
use crate::include_resolution::{CppIncludeResolver, CppResolvedIncludeKind};
use crate::project::CppProject;

// ---------------------------------------------------------------------------
// Node types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CppNodeKind {
    Repository,
    SourceFile,
    HeaderFile,
    Namespace,
    Symbol,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CppGraphNode {
    pub id: String,
    pub kind: CppNodeKind,
    pub label: String,
    #[serde(skip_serializing_if = "serde_json::Value::is_null")]
    pub properties: serde_json::Value,
}

// ---------------------------------------------------------------------------
// Edge types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CppEdgeKind {
    OwnsSource,
    Defines,
    Includes,
    Contains,
    Calls,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CppGraphEdge {
    #[serde(rename = "type")]
    pub kind: CppEdgeKind,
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
pub struct CppGraphOutput {
    #[serde(rename = "schemaVersion")]
    pub schema_version: String,
    pub nodes: Vec<CppGraphNode>,
    pub edges: Vec<CppGraphEdge>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<serde_json::Value>,
}

// ---------------------------------------------------------------------------
// Build graph
// ---------------------------------------------------------------------------

/// Build the C++ graph from project model, per-file symbols, includes, and calls.
pub fn build_cpp_graph(
    project: &CppProject,
    symbols_by_file: &BTreeMap<PathBuf, Vec<CppSymbol>>,
    includes_by_file: &BTreeMap<PathBuf, Vec<CppInclude>>,
    calls_by_file: &BTreeMap<PathBuf, Vec<CppCall>>,
    include_resolver: Option<&CppIncludeResolver>,
) -> CppGraphOutput {
    let mut nodes = Vec::new();
    let mut edges = Vec::new();
    let mut id_counter: u64 = 0;
    let mut diagnostics = Vec::new();
    let root = &project.root;

    // 1. Repository node
    let repo_id = format!("repo:{}", root.display());
    nodes.push(CppGraphNode {
        id: repo_id.clone(),
        kind: CppNodeKind::Repository,
        label: root
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "unknown".to_string()),
        properties: serde_json::json!({
            "root": root.to_string_lossy(),
            "projectKind": format!("{:?}", project.kind),
        }),
    });

    // 2. Source and header file nodes
    let mut file_ids: BTreeMap<PathBuf, String> = BTreeMap::new();
    let mut file_rels: BTreeMap<PathBuf, String> = BTreeMap::new();

    for (files, node_kind, edge_kind) in [
        (
            &project.source_files,
            CppNodeKind::SourceFile,
            CppEdgeKind::OwnsSource,
        ),
        (
            &project.header_files,
            CppNodeKind::HeaderFile,
            CppEdgeKind::OwnsSource,
        ),
    ] {
        for file in files {
            id_counter += 1;
            let rel = file.strip_prefix(root).unwrap_or(file);
            let rel_str = rel.to_string_lossy().to_string();
            let file_id = format!("file:{id_counter}:{rel_str}");
            nodes.push(CppGraphNode {
                id: file_id.clone(),
                kind: node_kind,
                label: rel_str.clone(),
                properties: serde_json::json!({
                    "path": rel_str,
                    "sourcePath": rel_str,
                }),
            });
            edges.push(CppGraphEdge {
                kind: edge_kind,
                source: Some(repo_id.clone()),
                target: file_id.clone(),
                properties: None,
            });
            file_ids.insert(file.clone(), file_id);
            file_rels.insert(file.clone(), rel_str);
        }
    }

    // 3. Namespace nodes
    let mut namespace_ids: BTreeMap<String, String> = BTreeMap::new();
    let mut seen_namespaces = HashSet::new();

    for symbols in symbols_by_file.values() {
        for sym in symbols {
            if sym.kind == CppSymbolKind::Namespace
                && !seen_namespaces.contains(&sym.qualified_name)
            {
                seen_namespaces.insert(sym.qualified_name.clone());
                id_counter += 1;
                let ns_id = format!("ns:{id_counter}:{}", sym.name);
                nodes.push(CppGraphNode {
                    id: ns_id.clone(),
                    kind: CppNodeKind::Namespace,
                    label: sym.name.clone(),
                    properties: serde_json::json!({
                        "name": sym.name,
                        "qualifiedName": sym.qualified_name,
                        "lineStart": sym.start_line,
                        "lineEnd": sym.end_line,
                    }),
                });

                if let Some(ref parent) = sym.parent_name {
                    if let Some(parent_id) = namespace_ids.get(parent) {
                        edges.push(CppGraphEdge {
                            kind: CppEdgeKind::Contains,
                            source: Some(parent_id.clone()),
                            target: ns_id.clone(),
                            properties: None,
                        });
                    }
                }

                namespace_ids.insert(sym.qualified_name.clone(), ns_id);
            }
        }
    }

    // 4. Symbol nodes（确定性无冲突 ID + 重载安全记录）
    let mut used_sym_ids: HashSet<String> = HashSet::new();
    let mut class_ids: BTreeMap<String, String> = BTreeMap::new();
    let mut sym_entries: Vec<CppSymEntry> = Vec::new();
    let mut pending_member_contains: Vec<(String, String)> = Vec::new();

    for (file, symbols) in symbols_by_file {
        let Some(file_id) = file_ids.get(file).cloned() else {
            continue;
        };
        let rel_str = file_rels
            .get(file)
            .cloned()
            .unwrap_or_else(|| file.to_string_lossy().to_string());

        for (idx, sym) in symbols.iter().enumerate() {
            if sym.kind == CppSymbolKind::Namespace {
                continue;
            }

            let kind_str = sym.kind.to_string();
            let base_id = format!(
                "cpp:sym:{rel_str}:{kind_str}:{}:{}",
                sym.qualified_name, sym.start_line
            );
            let sym_id = if used_sym_ids.insert(base_id.clone()) {
                base_id
            } else {
                let disambig = format!("{base_id}:{idx}");
                used_sym_ids.insert(disambig.clone());
                disambig
            };

            let mut props = serde_json::json!({
                "name": sym.name,
                "kind": kind_str,
                "symbolKind": kind_str,
                "fileId": file_id,
                "sourcePath": rel_str,
                "lineStart": sym.start_line,
                "lineEnd": sym.end_line,
                "startLine": sym.start_line,
                "endLine": sym.end_line,
                "isDefinition": sym.is_definition,
                "visibility": sym.visibility.to_string(),
                "storageClass": sym.storage_class.to_string(),
            });

            if !sym.qualified_name.is_empty() {
                props["qualifiedName"] = serde_json::json!(sym.qualified_name);
            }
            if let Some(ref parent) = sym.parent_name {
                props["parentName"] = serde_json::json!(parent);
            }

            nodes.push(CppGraphNode {
                id: sym_id.clone(),
                kind: CppNodeKind::Symbol,
                label: sym.name.clone(),
                properties: props,
            });

            edges.push(CppGraphEdge {
                kind: CppEdgeKind::Defines,
                source: Some(file_id.clone()),
                target: sym_id.clone(),
                properties: None,
            });

            if matches!(sym.kind, CppSymbolKind::Class | CppSymbolKind::Struct) {
                class_ids
                    .entry(sym.qualified_name.clone())
                    .or_insert_with(|| sym_id.clone());
            }

            if let Some(ref parent) = sym.parent_name {
                if let Some(ns_id) = namespace_ids.get(parent) {
                    edges.push(CppGraphEdge {
                        kind: CppEdgeKind::Contains,
                        source: Some(ns_id.clone()),
                        target: sym_id.clone(),
                        properties: None,
                    });
                } else {
                    pending_member_contains.push((parent.clone(), sym_id.clone()));
                }
            }

            sym_entries.push(CppSymEntry {
                id: sym_id,
                file: file.clone(),
                name: sym.name.clone(),
                qualified_name: sym.qualified_name.clone(),
                parent_name: sym.parent_name.clone(),
                kind: sym.kind,
                start_line: sym.start_line,
                end_line: sym.end_line,
                is_definition: sym.is_definition,
                is_static: sym.storage_class == CppStorageClass::Static,
                base_classes: sym.base_classes.clone(),
                field_type: sym.field_type.clone(),
            });
        }
    }

    // 补充 Class/Struct -> 成员方法/构造/析构的 CONTAINS 边。
    for (parent_qname, member_id) in pending_member_contains {
        if let Some(cls_id) = class_ids.get(&parent_qname) {
            edges.push(CppGraphEdge {
                kind: CppEdgeKind::Contains,
                source: Some(cls_id.clone()),
                target: member_id,
                properties: None,
            });
        }
    }

    // 5. Include edges（同步收集已解析边供 CALLS 消歧）
    let mut resolved_include_pairs: Vec<(PathBuf, PathBuf)> = Vec::new();
    for (file, includes) in includes_by_file {
        let Some(file_id) = file_ids.get(file).cloned() else {
            continue;
        };

        if let Some(resolver) = include_resolver {
            for inc in includes {
                let resolved = resolver.resolve(file, inc);

                match resolved.resolution_kind {
                    CppResolvedIncludeKind::SameDirectory
                    | CppResolvedIncludeKind::QuoteIncludeDir
                    | CppResolvedIncludeKind::ProjectIncludeDir
                    | CppResolvedIncludeKind::ForcedInclude => {
                        if let Some(ref target_file) = resolved.target_file {
                            if let Some(target_id) = file_ids.get(target_file).cloned() {
                                resolved_include_pairs.push((file.clone(), target_file.clone()));
                                edges.push(CppGraphEdge {
                                    kind: CppEdgeKind::Includes,
                                    source: Some(file_id.clone()),
                                    target: target_id,
                                    properties: Some(serde_json::json!({
                                        "includePath": inc.path,
                                        "includeKind": format!("{:?}", inc.kind),
                                        "line": inc.line,
                                        "confidence": resolved.confidence.unwrap_or(0.0),
                                        "reason": resolved.reason,
                                    })),
                                });
                            }
                        }
                    }
                    CppResolvedIncludeKind::SystemExternal => {}
                    CppResolvedIncludeKind::Unresolved | CppResolvedIncludeKind::Ambiguous => {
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
                        edges.push(CppGraphEdge {
                            kind: CppEdgeKind::Includes,
                            source: Some(file_id.clone()),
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
            for inc in includes {
                if let Some(tf) = find_include_target(file, &inc.path, project) {
                    if let Some(tid) = file_ids.get(&tf).cloned() {
                        resolved_include_pairs.push((file.clone(), tf));
                        edges.push(CppGraphEdge {
                            kind: CppEdgeKind::Includes,
                            source: Some(file_id.clone()),
                            target: tid,
                            properties: Some(serde_json::json!({
                                "includePath": inc.path,
                                "includeKind": format!("{:?}", inc.kind),
                                "line": inc.line,
                            })),
                        });
                    }
                }
            }
        }
    }

    // 6. 重载安全、头文件感知的函数级 CALLS 边
    append_cpp_call_edges(
        &mut nodes,
        &file_ids,
        &file_rels,
        &sym_entries,
        &resolved_include_pairs,
        calls_by_file,
        &mut edges,
        &mut diagnostics,
    );

    // 7. 边三元组去重，确保 duplicate_edges == 0。
    let mut seen_edges: HashSet<(CppEdgeKind, Option<String>, String)> = HashSet::new();
    edges.retain(|e| seen_edges.insert((e.kind, e.source.clone(), e.target.clone())));

    CppGraphOutput {
        schema_version: "v0.2.0".to_string(),
        nodes,
        edges,
        diagnostics,
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn find_include_target(
    from_file: &PathBuf,
    include_path: &str,
    project: &CppProject,
) -> Option<PathBuf> {
    let from_dir = from_file.parent()?;
    let candidate = from_dir.join(include_path);
    if candidate.is_file() {
        return Some(candidate);
    }

    let root_candidate = project.root.join(include_path);
    if root_candidate.is_file() {
        return Some(root_candidate);
    }

    let filename = std::path::Path::new(include_path)
        .file_name()
        .and_then(|n| n.to_str())?;

    for header in &project.header_files {
        if header
            .file_name()
            .and_then(|n| n.to_str())
            .map(|n| n == filename)
            .unwrap_or(false)
        {
            return Some(header.clone());
        }
    }

    None
}

#[cfg(test)]
fn unique_method(index: &BTreeMap<String, Vec<String>>, name: &str) -> Option<String> {
    let [id] = index.get(name)?.as_slice() else {
        return None;
    };
    Some(id.clone())
}

#[test]
fn receiver_requires_one_method() {
    let methods = BTreeMap::from([
        ("write".into(), vec!["A".into(), "B".into()]),
        ("read".into(), vec!["A".into()]),
    ]);
    assert!(unique_method(&methods, "log").is_none());
    assert!(unique_method(&methods, "write").is_none());
    assert_eq!(unique_method(&methods, "read").as_deref(), Some("A"));
}
