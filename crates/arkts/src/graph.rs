//! ArkTS graph output — extends TypeScript graph with ArkTS-specific nodes/edges.
//!
//! Adds Component, StateProperty, BuildMethod, ComponentMethod, Builder, Extend,
//! Styles, and Concurrent nodes plus component/builder/lifecycle `CALLS` edges
//! on top of the base TypeScript graph.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

use gitnexus_typescript::graph::{TsEdgeKind, TsGraphEdge, TsGraphNode, TsGraphOutput, TsNodeKind};
use gitnexus_typescript::TsReference;

use crate::extractors::builder::ArkTsDecoratedFn;
use crate::extractors::component::ArkTsComponent;
use crate::extractors::ui::is_arkui_builtin_component;
use crate::graph_calls::append_arkts_call_edges;

// ---------------------------------------------------------------------------
// ArkTS-specific node kinds (serialized as properties)
// ---------------------------------------------------------------------------

/// ArkTS-specific symbol kinds that extend the base TypeScript types.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ArkTsNodeKind {
    /// An ArkTS struct component (@Component / @ComponentV2 / @Entry).
    Component,
    /// A state-decorated property (@State, @Local, @Prop, etc.).
    StateProperty,
    /// A build() method inside a component.
    BuildMethod,
    /// A non-build method inside a component (lifecycle, @Builder, @Styles, helper).
    ComponentMethod,
    /// A top-level @Builder function.
    Builder,
    /// A top-level @Extend(Target) function.
    Extend,
    /// A top-level @Styles function.
    Styles,
    /// A top-level @Concurrent function.
    Concurrent,
}

/// Augment a TypeScript graph with ArkTS component nodes (backward-compatible entry).
pub fn augment_graph_with_arkts(
    base: &mut TsGraphOutput,
    components_by_file: &BTreeMap<PathBuf, Vec<ArkTsComponent>>,
) {
    let empty_fns = BTreeMap::new();
    let empty_refs = BTreeMap::new();
    augment_graph_with_arkts_full(base, components_by_file, &empty_fns, &empty_refs);
}

/// Augment a TypeScript graph with ArkTS components, state properties, methods,
/// top-level decorated functions, and component/builder/lifecycle `CALLS` edges.
pub fn augment_graph_with_arkts_full(
    base: &mut TsGraphOutput,
    components_by_file: &BTreeMap<PathBuf, Vec<ArkTsComponent>>,
    decorated_fns_by_file: &BTreeMap<PathBuf, Vec<ArkTsDecoratedFn>>,
    references_by_file: &BTreeMap<PathBuf, Vec<TsReference>>,
) {
    // 复用 base 中 SourceFile 节点的相对 sourcePath，避免在 ArkTS 节点 ID/属性里泄漏绝对路径。
    let mut file_source_paths: BTreeMap<String, String> = BTreeMap::new();
    for node in &base.nodes {
        if node.kind == TsNodeKind::SourceFile {
            if let Some(sp) = node.properties.get("sourcePath").and_then(|v| v.as_str()) {
                file_source_paths.insert(node.id.clone(), sp.to_string());
            }
        }
    }

    // 0. 清理 tree-sitter-typescript 在 struct ERROR 节点内把 `Column() {}` / `Row() {}`
    // 误识别为 method 定义的伪符号及关联边，防止污染调用图与调用者区间。
    let mut pruned_ids: HashSet<String> = HashSet::new();
    for (file, components) in components_by_file {
        let file_id = format!("file:{}", file.display());
        for node in &base.nodes {
            if node.kind != TsNodeKind::Symbol {
                continue;
            }
            if node.properties.get("fileId").and_then(|v| v.as_str()) != Some(file_id.as_str()) {
                continue;
            }
            let Some(name) = node.properties.get("name").and_then(|v| v.as_str()) else {
                continue;
            };
            let sym_kind = node
                .properties
                .get("symbolKind")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let line = node
                .properties
                .get("lineStart")
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as usize;
            let inside_component = components
                .iter()
                .any(|c| line >= c.start_line && line <= c.end_line);
            if sym_kind == "method" && inside_component && is_arkui_builtin_component(name) {
                pruned_ids.insert(node.id.clone());
            }
        }
    }
    if !pruned_ids.is_empty() {
        base.nodes.retain(|n| !pruned_ids.contains(&n.id));
        base.edges.retain(|e| {
            !pruned_ids.contains(&e.target)
                && e.source
                    .as_ref()
                    .map(|s| !pruned_ids.contains(s))
                    .unwrap_or(true)
        });
        // 同步清理已裁剪伪节点在 candidateIds / possibleCallerIds 中的悬空引用。
        gitnexus_typescript::call_evidence::prune_invalid_evidence_ids(
            &mut base.nodes,
            |n| n.id.as_str(),
            |n| &mut n.properties,
        );
    }

    // 1. 组件、状态属性、build() 与组件方法节点
    for (file, components) in components_by_file {
        let file_id = format!("file:{}", file.display());
        let source_path = file_source_paths
            .get(&file_id)
            .cloned()
            .unwrap_or_else(|| file.display().to_string());

        for comp in components {
            let comp_id = format!("arkts:component:{source_path}:{}", comp.name);
            base.nodes.push(TsGraphNode {
                id: comp_id.clone(),
                kind: TsNodeKind::Symbol,
                label: comp.name.clone(),
                properties: serde_json::json!({
                    "name": comp.name,
                    "symbolKind": "component",
                    "arktsKind": "component",
                    "fileId": file_id,
                    "sourcePath": source_path,
                    "decorators": comp.decorators,
                    "isEntry": comp.is_entry,
                    "isExported": comp.is_exported,
                    "lineStart": comp.start_line,
                    "lineEnd": comp.end_line,
                    "startLine": comp.start_line,
                    "endLine": comp.end_line,
                }),
            });

            base.edges.push(TsGraphEdge {
                kind: TsEdgeKind::Defines,
                source: Some(file_id.clone()),
                target: comp_id.clone(),
                properties: None,
            });

            for prop in &comp.state_properties {
                let state_id = format!(
                    "arkts:state:{source_path}:{}:{}:{}",
                    comp.name, prop.name, prop.line
                );
                base.nodes.push(TsGraphNode {
                    id: state_id.clone(),
                    kind: TsNodeKind::Symbol,
                    label: prop.name.clone(),
                    properties: serde_json::json!({
                        "name": prop.name,
                        "symbolKind": "stateProperty",
                        "arktsKind": "stateProperty",
                        "fileId": file_id,
                        "sourcePath": source_path,
                        "parentName": comp.name,
                        "decorator": prop.decorator,
                        "typeName": prop.type_name,
                        "lineStart": prop.line,
                        "lineEnd": prop.line,
                        "startLine": prop.line,
                        "endLine": prop.line,
                    }),
                });
                base.edges.push(TsGraphEdge {
                    kind: TsEdgeKind::Defines,
                    source: Some(comp_id.clone()),
                    target: state_id,
                    properties: None,
                });
            }

            if let Some(ref build) = comp.build_method {
                let build_id = format!(
                    "arkts:build:{source_path}:{}:build:{}",
                    comp.name, build.start_line
                );
                base.nodes.push(TsGraphNode {
                    id: build_id.clone(),
                    kind: TsNodeKind::Symbol,
                    label: "build".to_string(),
                    properties: serde_json::json!({
                        "name": "build",
                        "symbolKind": "buildMethod",
                        "arktsKind": "buildMethod",
                        "fileId": file_id,
                        "sourcePath": source_path,
                        "parentName": comp.name,
                        "uiCalls": build.ui_calls,
                        "lineStart": build.start_line,
                        "lineEnd": build.end_line,
                        "startLine": build.start_line,
                        "endLine": build.end_line,
                    }),
                });
                base.edges.push(TsGraphEdge {
                    kind: TsEdgeKind::Defines,
                    source: Some(comp_id.clone()),
                    target: build_id,
                    properties: None,
                });
            }

            for method in &comp.methods {
                let method_id = format!(
                    "arkts:method:{source_path}:{}:{}:{}",
                    comp.name, method.name, method.start_line
                );
                base.nodes.push(TsGraphNode {
                    id: method_id.clone(),
                    kind: TsNodeKind::Symbol,
                    label: method.name.clone(),
                    properties: serde_json::json!({
                        "name": method.name,
                        "symbolKind": "componentMethod",
                        "arktsKind": "componentMethod",
                        "fileId": file_id,
                        "sourcePath": source_path,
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
                    }),
                });
                base.edges.push(TsGraphEdge {
                    kind: TsEdgeKind::Defines,
                    source: Some(comp_id.clone()),
                    target: method_id,
                    properties: None,
                });
            }
        }
    }

    // 2. 顶层装饰器函数（@Builder / @Extend / @Styles / @Concurrent）：
    // 若 base 已提取同文件同名同行 TS 符号，则原地补充 arktsKind/decorators 而非重复建节点。
    for (file, fns) in decorated_fns_by_file {
        let file_id = format!("file:{}", file.display());
        let source_path = file_source_paths
            .get(&file_id)
            .cloned()
            .unwrap_or_else(|| file.display().to_string());

        for dfn in fns {
            let kind_str = dfn.kind.to_string();
            let enriched = base.nodes.iter_mut().find(|n| {
                n.kind == TsNodeKind::Symbol
                    && n.properties.get("fileId").and_then(|v| v.as_str()) == Some(file_id.as_str())
                    && n.properties.get("name").and_then(|v| v.as_str()) == Some(dfn.name.as_str())
                    && n.properties
                        .get("lineStart")
                        .and_then(|v| v.as_u64())
                        .map(|l| l as usize)
                        .is_some_and(|l| l >= dfn.start_line && l <= dfn.end_line)
            });

            if let Some(existing) = enriched {
                existing.properties["arktsKind"] = serde_json::json!(kind_str);
                existing.properties["decorators"] = serde_json::json!(dfn.decorators);
                existing.properties["isExported"] = serde_json::json!(dfn.is_exported);
                if let Some(ref ext_target) = dfn.extend_target {
                    existing.properties["extendTarget"] = serde_json::json!(ext_target);
                }
                if !dfn.ui_calls.is_empty() {
                    existing.properties["uiCalls"] = serde_json::json!(dfn.ui_calls);
                }
                continue;
            }

            let fn_id = format!(
                "arkts:{kind_str}:{source_path}:{}:{}",
                dfn.name, dfn.start_line
            );
            base.nodes.push(TsGraphNode {
                id: fn_id.clone(),
                kind: TsNodeKind::Symbol,
                label: dfn.name.clone(),
                properties: serde_json::json!({
                    "name": dfn.name,
                    "symbolKind": kind_str,
                    "arktsKind": kind_str,
                    "fileId": file_id,
                    "sourcePath": source_path,
                    "decorators": dfn.decorators,
                    "extendTarget": dfn.extend_target,
                    "isExported": dfn.is_exported,
                    "uiCalls": dfn.ui_calls,
                    "lineStart": dfn.start_line,
                    "lineEnd": dfn.end_line,
                    "startLine": dfn.start_line,
                    "endLine": dfn.end_line,
                }),
            });
            base.edges.push(TsGraphEdge {
                kind: TsEdgeKind::Defines,
                source: Some(file_id.clone()),
                target: fn_id,
                properties: None,
            });
        }
    }

    // 3. ArkTS 组件 / @Builder / 生命周期调用边解析
    append_arkts_call_edges(base, components_by_file, references_by_file);

    // 4. 边三元组去重，确保 duplicate_edges == 0。
    let mut seen_edges: HashSet<(TsEdgeKind, Option<String>, String)> = HashSet::new();
    base.edges
        .retain(|e| seen_edges.insert((e.kind, e.source.clone(), e.target.clone())));
}
