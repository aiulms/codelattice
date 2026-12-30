//! Go GraphOutput → Bridge 格式转换。

use serde_json::Value;
use std::collections::HashMap;

use crate::bridge_format::{
    group_edges_by_kind, BridgeEdge, BridgeGraphOutput, BridgePackage, BridgeRepository,
    BridgeSourceFile, BridgeStats, BridgeSymbol,
};

/// 将 Go GraphOutput JSON 转换为 Bridge 格式。
pub fn convert_go_graph(
    graph_json: &Value,
    language: &str,
    root_path: &str,
    analyzed_at: &str,
) -> Result<BridgeGraphOutput, String> {
    let nodes = graph_json
        .get("nodes")
        .and_then(|n| n.as_array())
        .ok_or("Go graph JSON 缺少 nodes 数组")?;
    let edges = graph_json
        .get("edges")
        .and_then(|e| e.as_array())
        .ok_or("Go graph JSON 缺少 edges 数组")?;
    let schema_version = graph_json
        .get("schemaVersion")
        .and_then(|v| v.as_str())
        .unwrap_or("v0.1.0")
        .to_string();

    let mut repo_id = "go:repo:unknown".to_string();
    let mut packages = Vec::new();
    let mut source_files = Vec::new();
    let mut symbols = Vec::new();

    for node in nodes {
        let kind = node
            .get("kind")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown");
        let id = node
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let props = node.get("properties").cloned().unwrap_or(Value::Null);
        match kind {
            "repository" => {
                repo_id = id;
            }
            "package" => {
                let name = node
                    .get("label")
                    .and_then(|v| v.as_str())
                    .unwrap_or(".")
                    .to_string();
                packages.push(BridgePackage {
                    id,
                    name,
                    manifest_path: "go.mod".to_string(),
                });
            }
            "source-file" => {
                let path = props
                    .get("sourcePath")
                    .and_then(|v| v.as_str())
                    .or_else(|| node.get("label").and_then(|v| v.as_str()))
                    .unwrap_or("")
                    .to_string();
                let package_id = props
                    .get("packageDir")
                    .and_then(|v| v.as_str())
                    .map(|p| format!("go:pkg:{p}"));
                source_files.push(BridgeSourceFile {
                    id,
                    path,
                    package_id,
                });
            }
            "symbol" => {
                let name = props
                    .get("name")
                    .and_then(|v| v.as_str())
                    .or_else(|| node.get("label").and_then(|v| v.as_str()))
                    .unwrap_or("unknown")
                    .to_string();
                let sym_kind = props
                    .get("symbolKind")
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown")
                    .to_string();
                let file_id = props
                    .get("fileId")
                    .and_then(|v| v.as_str())
                    .map(str::to_string);
                let source_path = props
                    .get("sourcePath")
                    .and_then(|v| v.as_str())
                    .map(str::to_string);
                let package_id = props
                    .get("packageDir")
                    .and_then(|v| v.as_str())
                    .map(|p| format!("go:pkg:{p}"));
                let properties: HashMap<String, Value> = props
                    .as_object()
                    .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
                    .unwrap_or_default();
                symbols.push(BridgeSymbol {
                    id,
                    name,
                    kind: sym_kind,
                    package_id,
                    file_id,
                    source_path,
                    parent_id: None,
                    properties,
                });
            }
            _ => {}
        }
    }

    let flat_edges: Vec<BridgeEdge> = edges
        .iter()
        .filter_map(|e| {
            let kind = e.get("type")?.as_str()?.to_string();
            let target_id = e.get("target")?.as_str()?.to_string();
            let source_id = e
                .get("source")
                .and_then(|v| v.as_str())
                .unwrap_or(&repo_id)
                .to_string();
            let props = e.get("properties").and_then(|v| v.as_object());
            let confidence = props
                .and_then(|m| m.get("confidence"))
                .and_then(|v| v.as_f64());
            let reason = props
                .and_then(|m| m.get("reason"))
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let properties: HashMap<String, Value> = props
                .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
                .unwrap_or_default();
            Some(BridgeEdge {
                source_id,
                target_id,
                kind,
                confidence,
                reason,
                properties,
            })
        })
        .collect();
    let bridge_edges = group_edges_by_kind(&flat_edges);

    let stats = BridgeStats {
        node_count: nodes.len() as u32,
        edge_count: bridge_edges.total_count() as u32,
        symbol_count: symbols.len() as u32,
        source_file_count: source_files.len() as u32,
        package_count: packages.len() as u32,
        diagnostic_count: 0,
        call_edge_count: bridge_edges.calls.len() as u32,
    };

    Ok(BridgeGraphOutput {
        schema_version,
        generated_at: analyzed_at.to_string(),
        language: language.to_string(),
        root: root_path.to_string(),
        repository: BridgeRepository {
            id: repo_id,
            path: root_path.to_string(),
        },
        packages,
        source_files,
        symbols,
        edges: bridge_edges,
        diagnostics: Vec::new(),
        stats,
    })
}
