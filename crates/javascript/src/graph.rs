//! Graph output for JavaScript project analysis.
//!
//! Produces a language-agnostic graph structure (nodes + edges) compatible
//! with the project-model `GraphOutput` JSON schema.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

use crate::extractors::imports::JsImport;
use crate::extractors::references::{JsReference, JsReferenceKind};
use crate::extractors::symbol::JsSymbol;
use crate::manifest::detect_framework_hints;
use crate::module_resolution::JsModuleResolver;
use crate::project::JsProject;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum JsNodeKind {
    Repository,
    Package,
    SourceFile,
    Symbol,
    EntryPoint,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JsGraphNode {
    pub id: String,
    pub kind: JsNodeKind,
    pub label: String,
    #[serde(skip_serializing_if = "serde_json::Value::is_null")]
    pub properties: serde_json::Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum JsEdgeKind {
    ContainsPackage,
    OwnsSource,
    Defines,
    Imports,
    Requires,
    Calls,
    Exports,
    EntryPointFor,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JsGraphEdge {
    #[serde(rename = "type")]
    pub kind: JsEdgeKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    pub target: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub properties: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JsGraphOutput {
    pub nodes: Vec<JsGraphNode>,
    pub edges: Vec<JsGraphEdge>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub framework_hints: Vec<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub public_surface: Vec<serde_json::Value>,
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub summary: serde_json::Value,
}

pub fn build_js_graph(
    project: &JsProject,
    symbols: &BTreeMap<PathBuf, Vec<JsSymbol>>,
    imports: &BTreeMap<PathBuf, Vec<JsImport>>,
    references: &BTreeMap<PathBuf, Vec<JsReference>>,
    module_resolver: Option<&JsModuleResolver>,
) -> JsGraphOutput {
    let mut nodes = Vec::new();
    let mut edges = Vec::new();
    let mut diagnostics = Vec::new();
    // 维护已分配节点 ID 集合，防止同行同名声明触发 duplicate_nodes 门禁。
    let mut used_node_ids: std::collections::HashSet<String> = std::collections::HashSet::new();

    let repo_id = format!("repo:{}", project.root.display());
    used_node_ids.insert(repo_id.clone());
    nodes.push(JsGraphNode {
        id: repo_id.clone(),
        kind: JsNodeKind::Repository,
        label: "repository".to_string(),
        properties: serde_json::json!({
            "name": project
                .root
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("root")
                .to_string(),
            "language": format!("{:?}", project.kind),
        }),
    });

    let pkg_id = if let Some(ref manifest) = project.manifest {
        let pkg_id = format!("pkg:{}", manifest.name);
        used_node_ids.insert(pkg_id.clone());
        let mut pkg_props = serde_json::json!({
            "name": manifest.name.clone(),
            "manifestPath": "package.json",
        });
        if let Some(ref main) = manifest.main {
            pkg_props["main"] = serde_json::json!(main);
        }
        if let Some(ref module) = manifest.module {
            pkg_props["module"] = serde_json::json!(module);
        }
        if let Some(ref browser) = manifest.browser {
            pkg_props["browser"] = serde_json::json!(browser);
        }
        if !manifest.entry_points.is_empty() {
            pkg_props["entryPoints"] = serde_json::json!(manifest.entry_points);
        }
        nodes.push(JsGraphNode {
            id: pkg_id.clone(),
            kind: JsNodeKind::Package,
            label: "package".to_string(),
            properties: pkg_props,
        });
        edges.push(JsGraphEdge {
            kind: JsEdgeKind::ContainsPackage,
            source: Some(repo_id.clone()),
            target: pkg_id.clone(),
            properties: None,
        });

        for ep in &manifest.entry_points {
            let ep_path = project.root.join(&ep.path);
            if ep_path.exists() {
                let ep_id = alloc_unique_node_id(
                    format!("entry:{}:{}", ep.field, ep.path),
                    &mut used_node_ids,
                );
                nodes.push(JsGraphNode {
                    id: ep_id.clone(),
                    kind: JsNodeKind::EntryPoint,
                    label: "entry-point".to_string(),
                    properties: serde_json::json!({
                        "field": ep.field,
                        "path": ep.path,
                        "kind": format!("{:?}", ep.kind).to_lowercase(),
                        "heuristic": true,
                        "runtimeVerified": false,
                    }),
                });
                edges.push(JsGraphEdge {
                    kind: JsEdgeKind::EntryPointFor,
                    source: Some(ep_id),
                    target: pkg_id.clone(),
                    properties: Some(serde_json::json!({
                        "confidence": 0.80,
                        "reason": "package-json-field",
                    })),
                });
            } else {
                diagnostics.push(serde_json::json!({
                    "kind": "javascript-entry-point-not-found",
                    "severity": "warning",
                    "field": ep.field,
                    "path": ep.path,
                    "reason": "package-json-field-target-missing",
                }));
            }
        }

        Some(pkg_id)
    } else {
        None
    };

    let mut file_ids: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut canonical_to_file_id: BTreeMap<PathBuf, String> = BTreeMap::new();
    let mut canonical_to_source_file: BTreeMap<PathBuf, PathBuf> = BTreeMap::new();
    let mut symbol_ids_by_name: BTreeMap<String, Vec<JsSymbolCandidate>> = BTreeMap::new();
    let mut symbol_ids_by_file_name: BTreeMap<(PathBuf, String), Vec<JsSymbolCandidate>> =
        BTreeMap::new();
    let mut symbol_ranges_by_file: BTreeMap<PathBuf, Vec<(usize, usize, String, Option<String>)>> =
        BTreeMap::new();
    let mut import_target_by_file_name: BTreeMap<(PathBuf, String), PathBuf> = BTreeMap::new();
    let mut resolved_calls: BTreeMap<(String, String), JsCallEdgeAgg> = BTreeMap::new();
    let mut call_evidence = gitnexus_typescript::call_evidence::CallEvidenceCollector::default();
    let mut exported_symbols: Vec<serde_json::Value> = Vec::new();

    for file in &project.source_files {
        let file_id = format!("file:{}", file.display());
        let rel = file.strip_prefix(&project.root).unwrap_or(file);
        file_ids.insert(file_id.clone());
        used_node_ids.insert(file_id.clone());
        if let Ok(canonical) = std::fs::canonicalize(file) {
            canonical_to_file_id.insert(canonical.clone(), file_id.clone());
            canonical_to_source_file.insert(canonical, file.clone());
        } else {
            canonical_to_file_id.insert(file.clone(), file_id.clone());
            canonical_to_source_file.insert(file.clone(), file.clone());
        }
        nodes.push(JsGraphNode {
            id: file_id.clone(),
            kind: JsNodeKind::SourceFile,
            label: "source-file".to_string(),
            properties: serde_json::json!({
                "sourcePath": rel.to_string_lossy().to_string(),
                "packageId": pkg_id,
            }),
        });
        edges.push(JsGraphEdge {
            kind: JsEdgeKind::OwnsSource,
            source: Some(repo_id.clone()),
            target: file_id.clone(),
            properties: None,
        });

        if let Some(syms) = symbols.get(file) {
            for sym in syms {
                let sym_id = alloc_unique_node_id(
                    format!(
                        "sym:{}:{}:{}:{}",
                        rel.display(),
                        format!("{:?}", sym.kind).to_lowercase(),
                        sym.name,
                        sym.start_line
                    ),
                    &mut used_node_ids,
                );
                nodes.push(JsGraphNode {
                    id: sym_id.clone(),
                    kind: JsNodeKind::Symbol,
                    label: "symbol".to_string(),
                    properties: serde_json::json!({
                        "name": sym.name,
                        "symbolKind": format!("{:?}", sym.kind).to_lowercase(),
                        "sourcePath": rel.display().to_string(),
                        "fileId": file_id,
                        "lineStart": sym.start_line,
                        "lineEnd": sym.end_line,
                        "ownerName": sym.owner_name,
                        "isAsync": sym.is_async,
                        "isExport": sym.is_export,
                        "isDefaultExport": sym.is_default_export,
                    }),
                });
                let cand = JsSymbolCandidate {
                    id: sym_id.clone(),
                    owner_name: sym.owner_name.clone(),
                };
                symbol_ids_by_name
                    .entry(sym.name.clone())
                    .or_default()
                    .push(cand.clone());
                symbol_ids_by_file_name
                    .entry((file.clone(), sym.name.clone()))
                    .or_default()
                    .push(cand);
                // 仅将可调用符号纳入调用起点区间，防止函数体内的局部 `const x = foo()`
                // 抢占所属函数的 caller 归属。
                if matches!(
                    sym.kind,
                    crate::extractors::symbol::JsSymbolKind::Function
                        | crate::extractors::symbol::JsSymbolKind::ArrowFunction
                        | crate::extractors::symbol::JsSymbolKind::Method
                        | crate::extractors::symbol::JsSymbolKind::Component
                ) {
                    symbol_ranges_by_file
                        .entry(file.clone())
                        .or_default()
                        .push((
                            sym.start_line,
                            sym.end_line,
                            sym_id.clone(),
                            sym.owner_name.clone(),
                        ));
                }
                edges.push(JsGraphEdge {
                    kind: JsEdgeKind::Defines,
                    source: Some(file_id.clone()),
                    target: sym_id.clone(),
                    properties: None,
                });

                if sym.is_export {
                    if let Some(ref package_id) = pkg_id {
                        edges.push(JsGraphEdge {
                            kind: JsEdgeKind::Exports,
                            source: Some(sym_id.clone()),
                            target: package_id.clone(),
                            properties: None,
                        });
                    }
                    let is_index = rel
                        .file_name()
                        .and_then(|n| n.to_str())
                        .map(|n| n.starts_with("index."))
                        .unwrap_or(false);
                    exported_symbols.push(serde_json::json!({
                        "name": sym.name,
                        "symbolKind": format!("{:?}", sym.kind).to_lowercase(),
                        "sourcePath": rel.display().to_string(),
                        "isDefault": sym.is_default_export,
                        "isBarrelExport": is_index,
                        "externalUsageVerified": false,
                        "staticOnly": true,
                    }));
                }
            }
        }
    }

    for file in &project.source_files {
        let file_id = format!("file:{}", file.display());
        if let Some(imps) = imports.get(file) {
            for imp in imps {
                match imp.kind {
                    crate::extractors::imports::JsImportKind::EsmDynamicImport => {
                        diagnostics.push(serde_json::json!({
                            "kind": "javascript-dynamic-import",
                            "severity": "info",
                            "message": format!("dynamic import() at line {} cannot be statically resolved", imp.line),
                            "source": file_id,
                            "specifier": imp.module_path,
                            "line": imp.line,
                            "reason": "dynamic-import-not-statically-resolvable",
                        }));
                    }
                    crate::extractors::imports::JsImportKind::CommonJsRequire => {
                        if let Some(resolver) = module_resolver {
                            let resolved = resolver.resolve_import(file, &imp.module_path);
                            match resolved.kind {
                                crate::module_resolution::JsResolutionKind::External => {
                                    diagnostics.push(serde_json::json!({
                                        "kind": "javascript-external-require",
                                        "severity": "info",
                                        "source": file_id,
                                        "specifier": imp.module_path,
                                        "line": imp.line,
                                        "reason": resolved.reason,
                                    }));
                                }
                                crate::module_resolution::JsResolutionKind::Unresolved => {
                                    diagnostics.push(serde_json::json!({
                                        "kind": "javascript-require-unresolved",
                                        "severity": "warning",
                                        "source": file_id,
                                        "specifier": imp.module_path,
                                        "line": imp.line,
                                        "reason": resolved.reason,
                                    }));
                                }
                                crate::module_resolution::JsResolutionKind::Resolved => {
                                    if let Some(target) = resolved.target_file {
                                        let target_id = canonical_to_file_id
                                            .get(&target)
                                            .cloned()
                                            .unwrap_or_else(|| {
                                                format!("file:{}", target.display())
                                            });
                                        let target_src = canonical_to_source_file
                                            .get(&target)
                                            .cloned()
                                            .unwrap_or_else(|| target.clone());
                                        if file_ids.contains(&target_id) {
                                            for name in &imp.imported_names {
                                                import_target_by_file_name.insert(
                                                    (file.clone(), name.clone()),
                                                    target_src.clone(),
                                                );
                                            }
                                            if let Some(ref alias) = imp.namespace_alias {
                                                import_target_by_file_name.insert(
                                                    (file.clone(), alias.clone()),
                                                    target_src.clone(),
                                                );
                                            }
                                            edges.push(JsGraphEdge {
                                                kind: JsEdgeKind::Requires,
                                                source: Some(file_id.clone()),
                                                target: target_id,
                                                properties: Some(serde_json::json!({
                                                    "line": imp.line,
                                                    "confidence": resolved.confidence,
                                                    "reason": resolved.reason,
                                                })),
                                            });
                                        }
                                    }
                                }
                            }
                        }
                    }
                    crate::extractors::imports::JsImportKind::CommonJsModuleExports
                    | crate::extractors::imports::JsImportKind::CommonJsExportsAccess => {
                        if let Some(ref package_id) = pkg_id {
                            edges.push(JsGraphEdge {
                                kind: JsEdgeKind::Exports,
                                source: Some(file_id.clone()),
                                target: package_id.clone(),
                                properties: Some(serde_json::json!({
                                    "line": imp.line,
                                    "kind": "commonjs",
                                })),
                            });
                        }
                    }
                    crate::extractors::imports::JsImportKind::EsmImport => {
                        if let Some(resolver) = module_resolver {
                            let resolved = resolver.resolve_import(file, &imp.module_path);
                            match resolved.kind {
                                crate::module_resolution::JsResolutionKind::External => {
                                    diagnostics.push(serde_json::json!({
                                        "kind": "javascript-external-import",
                                        "severity": "info",
                                        "source": file_id,
                                        "specifier": imp.module_path,
                                        "line": imp.line,
                                        "reason": resolved.reason,
                                    }));
                                }
                                crate::module_resolution::JsResolutionKind::Unresolved => {
                                    diagnostics.push(serde_json::json!({
                                        "kind": "javascript-import-unresolved",
                                        "severity": "warning",
                                        "source": file_id,
                                        "specifier": imp.module_path,
                                        "line": imp.line,
                                        "reason": resolved.reason,
                                    }));
                                }
                                crate::module_resolution::JsResolutionKind::Resolved => {
                                    if let Some(target) = resolved.target_file {
                                        let target_id = canonical_to_file_id
                                            .get(&target)
                                            .cloned()
                                            .unwrap_or_else(|| {
                                                format!("file:{}", target.display())
                                            });
                                        let target_src = canonical_to_source_file
                                            .get(&target)
                                            .cloned()
                                            .unwrap_or_else(|| target.clone());
                                        if file_ids.contains(&target_id) {
                                            for name in &imp.imported_names {
                                                import_target_by_file_name.insert(
                                                    (file.clone(), name.clone()),
                                                    target_src.clone(),
                                                );
                                            }
                                            if let Some(ref alias) = imp.namespace_alias {
                                                import_target_by_file_name.insert(
                                                    (file.clone(), alias.clone()),
                                                    target_src.clone(),
                                                );
                                            }
                                            edges.push(JsGraphEdge {
                                                kind: JsEdgeKind::Imports,
                                                source: Some(file_id.clone()),
                                                target: target_id,
                                                properties: Some(serde_json::json!({
                                                    "names": imp.imported_names,
                                                    "line": imp.line,
                                                    "confidence": resolved.confidence,
                                                    "reason": resolved.reason,
                                                })),
                                            });
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        if let Some(refs) = references.get(file) {
            // JS 调用解析：支持 this.method()、已解析 import/require 作用域绑定、
            // 内置/原型方法防误绑，按 (caller, callee) 聚合保证 duplicate_edges == 0。
            for reference in refs {
                if reference.kind != JsReferenceKind::Call {
                    continue;
                }
                let Some((source_id, caller_owner)) =
                    source_symbol_for_call(file, reference.line, &symbol_ranges_by_file)
                else {
                    continue;
                };
                let target = resolve_call_target(
                    file,
                    &reference.name,
                    caller_owner.as_deref(),
                    &import_target_by_file_name,
                    &symbol_ids_by_file_name,
                    &symbol_ids_by_name,
                );
                match target {
                    CallTargetResolution::Resolved {
                        target_id,
                        confidence,
                        reason,
                    } => {
                        let agg =
                            resolved_calls
                                .entry((source_id, target_id))
                                .or_insert_with(|| JsCallEdgeAgg {
                                    first_line: reference.line,
                                    lines: Vec::new(),
                                    call_count: 0,
                                    callee: reference.name.clone(),
                                    confidence,
                                    reason,
                                });
                        agg.call_count += 1;
                        if reference.line < agg.first_line {
                            agg.first_line = reference.line;
                        }
                        if !agg.lines.contains(&reference.line) {
                            agg.lines.push(reference.line);
                        }
                        if confidence > agg.confidence {
                            agg.confidence = confidence;
                            agg.reason = reason;
                        }
                    }
                    CallTargetResolution::Ambiguous { candidates, reason } => {
                        diagnostics.push(serde_json::json!({
                            "kind": "javascript-call-ambiguous",
                            "severity": "info",
                            "source": file_id,
                            "callee": reference.name,
                            "line": reference.line,
                            "candidateCount": candidates.len(),
                            "reason": reason,
                        }));
                        call_evidence.record(
                            gitnexus_typescript::call_evidence::UnresolvedCallRecord {
                                caller_id: source_id,
                                line: reference.line,
                                column: 0,
                                expression: reference.name.clone(),
                                reason,
                                candidate_basis: Some("ambiguous_symbol_name"),
                                candidate_ids: candidates,
                                receiver:
                                    gitnexus_typescript::call_evidence::receiver_from_dotted_callee(
                                        &reference.name,
                                    ),
                            },
                        );
                    }
                    CallTargetResolution::Unresolved => {
                        // 过滤内置/原型噪音，仅上报真实未确认调用供五桶证据计量。
                        let trimmed = reference.name.trim();
                        if !trimmed.is_empty()
                            && !trimmed.starts_with('.')
                            && !is_js_builtin_or_stdlib_call(trimmed)
                        {
                            call_evidence
                                .record(gitnexus_typescript::call_evidence::UnresolvedCallRecord {
                                caller_id: source_id,
                                line: reference.line,
                                column: 0,
                                expression: trimmed.to_string(),
                                reason: if trimmed.contains('.') {
                                    "receiver-call-unresolved"
                                } else {
                                    "call-target-unresolved"
                                },
                                candidate_basis: None,
                                candidate_ids: Vec::new(),
                                receiver:
                                    gitnexus_typescript::call_evidence::receiver_from_dotted_callee(
                                        trimmed,
                                    ),
                            });
                        }
                    }
                }
            }
        }
    }

    for ((source_id, target_id), mut agg) in resolved_calls {
        agg.lines.sort_unstable();
        edges.push(JsGraphEdge {
            kind: JsEdgeKind::Calls,
            source: Some(source_id),
            target: target_id,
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

    // 边三元组去重，确保 duplicate_edges == 0；summary 统计在去重后实算。
    let mut seen_edges: std::collections::HashSet<(JsEdgeKind, Option<String>, String)> =
        std::collections::HashSet::new();
    edges.retain(|e| seen_edges.insert((e.kind, e.source.clone(), e.target.clone())));

    let framework_hints = if let Some(ref manifest) = project.manifest {
        detect_framework_hints(manifest)
            .into_iter()
            .map(|h| {
                serde_json::json!({
                    "framework": h.framework,
                    "confidence": h.confidence,
                    "reason": h.reason,
                    "heuristic": true,
                    "runtimeVerified": false,
                })
            })
            .collect()
    } else {
        vec![]
    };

    let source_file_count = project.source_files.len();
    let symbol_count: usize = symbols.values().map(|v| v.len()).sum();
    let import_edge_count = edges
        .iter()
        .filter(|e| matches!(e.kind, JsEdgeKind::Imports | JsEdgeKind::Requires))
        .count();
    let export_edge_count = edges
        .iter()
        .filter(|e| matches!(e.kind, JsEdgeKind::Exports))
        .count();
    let call_edge_count = edges
        .iter()
        .filter(|e| matches!(e.kind, JsEdgeKind::Calls))
        .count();
    let dynamic_import_count = diagnostics
        .iter()
        .filter(|d| d["kind"].as_str() == Some("javascript-dynamic-import"))
        .count();
    let unresolved_count = diagnostics
        .iter()
        .filter(|d| {
            d["kind"].as_str() == Some("javascript-import-unresolved")
                || d["kind"].as_str() == Some("javascript-require-unresolved")
        })
        .count();
    let external_import_count = diagnostics
        .iter()
        .filter(|d| {
            d["kind"].as_str() == Some("javascript-external-import")
                || d["kind"].as_str() == Some("javascript-external-require")
        })
        .count();
    let entry_point_count = nodes
        .iter()
        .filter(|n| matches!(n.kind, JsNodeKind::EntryPoint))
        .count();

    let summary = serde_json::json!({
        "language": "javascript",
        "sourceFileCount": source_file_count,
        "symbolCount": symbol_count,
        "edgeCount": edges.len(),
        "callEdgeCount": call_edge_count,
        "importEdgeCount": import_edge_count,
        "exportEdgeCount": export_edge_count,
        "diagnosticCount": diagnostics.len(),
        "unresolvedImportCount": unresolved_count,
        "dynamicImportCount": dynamic_import_count,
        "externalImportCount": external_import_count,
        "publicSurfaceCandidateCount": exported_symbols.len(),
        "frameworkHintCount": framework_hints.len(),
        "entryPointCount": entry_point_count,
        "staticOnly": true,
    });

    // 挂载 callEvidence.v1 未确认/歧义调用证据与反向候选索引。
    call_evidence.attach_to_properties(&mut nodes, |n| n.id.as_str(), |n| &mut n.properties);

    JsGraphOutput {
        nodes,
        edges,
        diagnostics,
        framework_hints,
        public_surface: exported_symbols,
        summary,
    }
}

#[derive(Clone)]
struct JsSymbolCandidate {
    id: String,
    owner_name: Option<String>,
}

struct JsCallEdgeAgg {
    first_line: usize,
    lines: Vec<usize>,
    call_count: usize,
    callee: String,
    confidence: f64,
    reason: &'static str,
}

enum CallTargetResolution {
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

fn alloc_unique_node_id(base: String, used: &mut std::collections::HashSet<String>) -> String {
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

fn source_symbol_for_call(
    file: &PathBuf,
    line: usize,
    symbol_ranges_by_file: &BTreeMap<PathBuf, Vec<(usize, usize, String, Option<String>)>>,
) -> Option<(String, Option<String>)> {
    symbol_ranges_by_file.get(file).and_then(|ranges| {
        ranges
            .iter()
            .filter(|(start, end, _, _)| *start <= line && line <= *end)
            .min_by_key(|(start, end, _, _)| end.saturating_sub(*start))
            .map(|(_, _, id, owner)| (id.clone(), owner.clone()))
    })
}

fn is_js_builtin_or_stdlib_call(callee: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "console.",
        "Math.",
        "JSON.",
        "Object.",
        "Array.",
        "Promise.",
        "Number.",
        "Date.",
        "Reflect.",
        "Symbol.",
        "process.",
        "window.",
        "document.",
        "globalThis.",
        "Buffer.",
        "hilog.",
        "router.",
        "AppStorage.",
        "LocalStorage.",
        "PersistentStorage.",
        "fs.",
        "path.",
        "os.",
        "http.",
        "https.",
        "util.",
        "crypto.",
        "child_process.",
        "Response.",
        "Request.",
        "URL.",
    ];
    if PREFIXES.iter().any(|p| callee.starts_with(p)) {
        return true;
    }
    if matches!(
        callee,
        "parseInt"
            | "parseFloat"
            | "isNaN"
            | "isFinite"
            | "setTimeout"
            | "setInterval"
            | "clearTimeout"
            | "clearInterval"
            | "fetch"
            | "require"
            | "Number"
            | "String"
            | "Boolean"
            | "Array"
            | "Object"
            | "Error"
            | "TypeError"
            | "RangeError"
            | "Map"
            | "Set"
            | "WeakMap"
            | "WeakSet"
            | "RegExp"
            | "Promise"
            | "Date"
            | "Symbol"
            | "BigInt"
            | "encodeURIComponent"
            | "decodeURIComponent"
            | "atob"
            | "btoa"
            | "URLSearchParams"
            | "URL"
            | "Headers"
            | "Request"
            | "Response"
            | "FormData"
            | "AbortController"
            | "TextEncoder"
            | "TextDecoder"
            | "Blob"
            | "File"
            | "Uint8Array"
            | "Int32Array"
            | "ArrayBuffer"
            | "DataView"
            | "structuredClone"
            | "queueMicrotask"
            | "requestAnimationFrame"
            | "cancelAnimationFrame"
            | "useState"
            | "useEffect"
            | "useCallback"
            | "useMemo"
            | "useRef"
            | "useContext"
            | "useReducer"
            | "useLayoutEffect"
            | "useImperativeHandle"
            | "useDebugValue"
            | "useId"
            | "useTransition"
            | "useDeferredValue"
            | "useSyncExternalStore"
            | "super"
            | "expect"
            | "describe"
            | "it"
            | "test"
            | "beforeEach"
            | "afterEach"
            | "beforeAll"
            | "afterAll"
            | "Int8Array"
            | "Uint8ClampedArray"
            | "Int16Array"
            | "Uint16Array"
            | "Uint32Array"
            | "Float32Array"
            | "Float64Array"
            | "BigInt64Array"
            | "BigUint64Array"
    ) {
        return true;
    }
    if callee.contains('.') && (!callee.starts_with("this.") || callee.matches('.').count() >= 2) {
        if let Some(method) = callee.rsplit('.').next() {
            return matches!(
                method,
                "map"
                    | "filter"
                    | "forEach"
                    | "reduce"
                    | "reduceRight"
                    | "flatMap"
                    | "flat"
                    | "push"
                    | "pop"
                    | "shift"
                    | "unshift"
                    | "slice"
                    | "splice"
                    | "concat"
                    | "join"
                    | "split"
                    | "trim"
                    | "trimStart"
                    | "trimEnd"
                    | "replace"
                    | "replaceAll"
                    | "match"
                    | "includes"
                    | "indexOf"
                    | "lastIndexOf"
                    | "startsWith"
                    | "endsWith"
                    | "find"
                    | "findIndex"
                    | "some"
                    | "every"
                    | "sort"
                    | "reverse"
                    | "fill"
                    | "get"
                    | "set"
                    | "has"
                    | "delete"
                    | "clear"
                    | "keys"
                    | "values"
                    | "entries"
                    | "add"
                    | "then"
                    | "catch"
                    | "finally"
                    | "toString"
                    | "valueOf"
                    | "toLowerCase"
                    | "toUpperCase"
                    | "substring"
                    | "substr"
                    | "padStart"
                    | "padEnd"
                    | "bind"
                    | "call"
                    | "apply"
                    | "charCodeAt"
                    | "codePointAt"
                    | "fromCharCode"
                    | "fromCodePoint"
                    | "charAt"
                    | "repeat"
                    | "localeCompare"
                    | "test"
                    | "exec"
                    | "toFixed"
                    | "toPrecision"
                    | "json"
                    | "text"
                    | "arrayBuffer"
                    | "blob"
                    | "clone"
                    | "abort"
                    | "emit"
                    | "on"
                    | "off"
                    | "once"
                    | "addEventListener"
                    | "removeEventListener"
                    | "preventDefault"
                    | "stopPropagation"
                    | "focus"
                    | "blur"
            );
        }
    }
    false
}

fn resolve_call_target(
    file: &PathBuf,
    callee: &str,
    caller_owner: Option<&str>,
    import_target_by_file_name: &BTreeMap<(PathBuf, String), PathBuf>,
    symbol_ids_by_file_name: &BTreeMap<(PathBuf, String), Vec<JsSymbolCandidate>>,
    symbol_ids_by_name: &BTreeMap<String, Vec<JsSymbolCandidate>>,
) -> CallTargetResolution {
    // 0) `this.method()`：优先匹配同文件同 owner_name 方法。
    if let Some(member) = callee.strip_prefix("this.") {
        let method = member.split('.').next().unwrap_or(member);
        if let Some(owner) = caller_owner {
            if let Some(cands) = symbol_ids_by_file_name.get(&(file.clone(), method.to_string())) {
                let owned: Vec<&JsSymbolCandidate> = cands
                    .iter()
                    .filter(|c| c.owner_name.as_deref() == Some(owner))
                    .collect();
                if owned.len() == 1 {
                    return CallTargetResolution::Resolved {
                        target_id: owned[0].id.clone(),
                        confidence: 0.90,
                        reason: "this-same-class-method",
                    };
                }
            }
        }
    }

    // 1) 显式 import/require 绑定。
    let lookup_pair = if let Some((prefix, last)) = callee.split_once('.') {
        (
            prefix.to_string(),
            last.rsplit('.').next().unwrap_or(last).to_string(),
        )
    } else {
        (callee.to_string(), callee.to_string())
    };
    if let Some(target_file) =
        import_target_by_file_name.get(&(file.clone(), lookup_pair.0.clone()))
    {
        if let Some(cands) = symbol_ids_by_file_name.get(&(target_file.clone(), lookup_pair.1)) {
            if callee.contains('.') {
                let owned: Vec<&JsSymbolCandidate> = cands
                    .iter()
                    .filter(|c| c.owner_name.as_deref() == Some(lookup_pair.0.as_str()))
                    .collect();
                if owned.len() == 1 {
                    return CallTargetResolution::Resolved {
                        target_id: owned[0].id.clone(),
                        confidence: 0.88,
                        reason: "imported-callee-name",
                    };
                }
            }
            if cands.len() == 1 {
                return CallTargetResolution::Resolved {
                    target_id: cands[0].id.clone(),
                    confidence: 0.88,
                    reason: "imported-callee-name",
                };
            }
            if !cands.is_empty() {
                return CallTargetResolution::Ambiguous {
                    candidates: cands.iter().map(|c| c.id.clone()).collect(),
                    reason: "multiple-symbols-match-callee",
                };
            }
        }
    }

    // 2) 内置/标准库/通用原型方法不落入同文件或全仓盲配。
    if is_js_builtin_or_stdlib_call(callee) {
        return CallTargetResolution::Unresolved;
    }

    let mut candidate_names = vec![callee.to_string()];
    if let Some(last) = callee.rsplit('.').next() {
        if last != callee {
            candidate_names.push(last.to_string());
        }
    }

    for name in &candidate_names {
        if let Some(cands) = symbol_ids_by_file_name.get(&(file.clone(), name.clone())) {
            if cands.len() == 1 {
                return CallTargetResolution::Resolved {
                    target_id: cands[0].id.clone(),
                    confidence: 0.85,
                    reason: "same-file-callee-name",
                };
            }
            if !cands.is_empty() {
                return CallTargetResolution::Ambiguous {
                    candidates: cands.iter().map(|c| c.id.clone()).collect(),
                    reason: "multiple-symbols-match-callee",
                };
            }
        }
    }

    for name in &candidate_names {
        if let Some(cands) = symbol_ids_by_name.get(name) {
            if cands.len() == 1 {
                return CallTargetResolution::Resolved {
                    target_id: cands[0].id.clone(),
                    confidence: 0.55,
                    reason: "project-unique-callee-name",
                };
            }
            if !cands.is_empty() {
                return CallTargetResolution::Ambiguous {
                    candidates: cands.iter().map(|c| c.id.clone()).collect(),
                    reason: "multiple-symbols-match-callee",
                };
            }
        }
    }

    CallTargetResolution::Unresolved
}
