//! Cangjie CangjieGraphOutput → Bridge 格式转换
//!
//! 将 Cangjie cangjie crate 产出的 graph JSON 转换为 GitNexus-RC 兼容格式。
//! 处理：
//! 1. Node 分类：repository / package / sourceFile / symbol / callableSource / diagnostic
//! 2. Cangjie graph 已使用 sourceId/targetId 端点字段，无需归一化
//! 3. 统计 diagnostic nodes 数量
//!
//! Stop-line: 不修改 GitNexus-RC，不修改 GitNexus-RC-Tool。

#[cfg(feature = "tree-sitter-cangjie")]
use gitnexus_cangjie::project::{
    build_project_model_with_options, CangjiePackageOrigin, CangjieProject, CangjieProjectOptions,
    CONSUMER_SCOPE_DIRS, DEFAULT_EXCLUDED_DIRS,
};
#[cfg(feature = "tree-sitter-cangjie")]
use serde_json::json;
use serde_json::Value;
use std::collections::HashMap;
#[cfg(feature = "tree-sitter-cangjie")]
use std::path::Path;

use crate::bridge_format::{
    BridgeEdge, BridgeEdges, BridgeGraphOutput, BridgePackage, BridgeRepository, BridgeSourceFile,
    BridgeStats, BridgeSymbol,
};

/// 将 Cangjie CangjieGraphOutput JSON 转换为 Bridge 格式
pub fn convert_cangjie_graph(
    graph_json: &Value,
    language: &str,
    root_path: &str,
    analyzed_at: &str,
) -> Result<BridgeGraphOutput, String> {
    let nodes = graph_json
        .get("nodes")
        .and_then(|n| n.as_array())
        .ok_or("Cangjie graph JSON 缺少 nodes 数组")?;

    let edges = graph_json
        .get("edges")
        .and_then(|e| e.as_array())
        .ok_or("Cangjie graph JSON 缺少 edges 数组")?;

    let schema_version = graph_json
        .get("schemaVersion")
        .and_then(|v| v.as_str())
        .unwrap_or("v1.0.0")
        .to_string();

    let (repo_id, packages, mut source_files, symbols) = partition_cangjie_nodes(nodes)?;
    // ownsSource 保留同名文件各自的包归属。
    let owners: HashMap<_, _> = edges
        .iter()
        .filter(|e| e["kind"] == "ownsSource")
        .filter_map(|e| Some((e["targetId"].as_str()?, e["sourceId"].as_str()?)))
        .collect();
    for file in &mut source_files {
        if let Some(owner) = owners.get(file.id.as_str()) {
            file.package_id = Some((*owner).to_owned());
        }
    }

    let repository = BridgeRepository {
        id: repo_id.unwrap_or_else(|| "repo:unknown".to_string()),
        path: root_path.to_string(),
    };

    let bridge_edges = convert_cangjie_edges(edges);

    let stats = BridgeStats {
        node_count: nodes.len() as u32,
        edge_count: bridge_edges.total_count() as u32,
        symbol_count: symbols.len() as u32,
        source_file_count: source_files.len() as u32,
        package_count: packages.len() as u32,
        diagnostic_count: 0, // 下面从 nodes 重新统计
        call_edge_count: bridge_edges.calls.len() as u32,
    };

    // 统计 diagnostics from nodes
    let diag_count = nodes
        .iter()
        .filter(|n| n.get("kind").and_then(|v| v.as_str()) == Some("diagnostic"))
        .count();

    Ok(BridgeGraphOutput {
        schema_version,
        generated_at: analyzed_at.to_string(),
        language: language.to_string(),
        root: root_path.to_string(),
        repository,
        packages,
        source_files,
        symbols,
        edges: bridge_edges,
        diagnostics: Vec::new(),
        stats: BridgeStats {
            diagnostic_count: diag_count as u32,
            ..stats
        },
    })
}

/// 从 Cangjie nodes 按 kind 分类；只借用 properties，避免每个节点先深拷贝一份 properties 再逐键拷贝。
fn partition_cangjie_nodes(
    nodes: &[Value],
) -> Result<
    (
        Option<String>,
        Vec<BridgePackage>,
        Vec<BridgeSourceFile>,
        Vec<BridgeSymbol>,
    ),
    String,
> {
    let mut repo_id: Option<String> = None;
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
        let label = node.get("label").and_then(|v| v.as_str()).unwrap_or("");
        let props = node.get("properties");

        match kind {
            "repository" => {
                repo_id = node.get("id").and_then(|v| v.as_str()).map(str::to_string);
            }
            "package" => {
                let manifest_path = props
                    .and_then(|p| p.get("manifestPath"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                packages.push(BridgePackage {
                    id,
                    name: label.to_string(),
                    manifest_path,
                });
            }
            "sourceFile" => {
                let path = props
                    .and_then(|p| p.get("path"))
                    .and_then(Value::as_str)
                    .unwrap_or(label)
                    .to_owned();
                let package_id = props
                    .and_then(|p| p.get("packageId"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
                source_files.push(BridgeSourceFile {
                    id,
                    path,
                    package_id,
                });
            }
            "symbol" | "callableSource" => {
                let mut extra_props = HashMap::new();
                if let Some(map) = props.and_then(Value::as_object) {
                    extra_props.reserve(map.len());
                    for (k, v) in map {
                        extra_props.insert(k.clone(), v.clone());
                    }
                }
                let symbol_kind = props
                    .and_then(|p| p.get("kind"))
                    .and_then(Value::as_str)
                    .unwrap_or(kind)
                    .to_string();
                // Cangjie 没有 file_id/parent_id 顶层字段
                symbols.push(BridgeSymbol {
                    id,
                    name: label.to_string(),
                    kind: symbol_kind,
                    package_id: None,
                    file_id: None,
                    source_path: None,
                    parent_id: None,
                    properties: extra_props,
                });
            }
            _ => {
                // diagnostic / 其他类型跳过符号列表
            }
        }
    }

    Ok((repo_id, packages, source_files, symbols))
}

/// 转换 Cangjie edges：Cangjie 已使用 sourceId/targetId，无需归一化端点字段。
/// 直接按桶转移 BridgeEdge 所有权，避免先收集 Vec<BridgeEdge> 再经 group_edges_by_kind 整体克隆一遍；
/// match 分支与桶内 push 顺序严格对齐 bridge_format::group_edges_by_kind，输出完全一致。
fn convert_cangjie_edges(edges: &[Value]) -> BridgeEdges {
    let mut grouped = BridgeEdges {
        calls: Vec::new(),
        defines: Vec::new(),
        uses: Vec::new(),
        accesses: Vec::new(),
        designations: Vec::new(),
        imports: Vec::new(),
        contains: Vec::new(),
        owns: Vec::new(),
        annotates: Vec::new(),
        other: Vec::new(),
    };
    for edge in edges {
        let bridge_edge = BridgeEdge {
            source_id: edge
                .get("sourceId")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            target_id: edge
                .get("targetId")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            kind: edge
                .get("kind")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            confidence: edge["properties"]["confidence"].as_f64(),
            reason: edge["properties"]["reason"].as_str().map(str::to_string),
            properties: HashMap::new(),
        };
        match bridge_edge.kind.as_str() {
            "CALLS" | "calls" => grouped.calls.push(bridge_edge),
            "DEFINES" | "defines" => grouped.defines.push(bridge_edge),
            "USES" | "uses" => grouped.uses.push(bridge_edge),
            "ACCESSES" | "accesses" => grouped.accesses.push(bridge_edge),
            "DESIGNATION" | "designations" => grouped.designations.push(bridge_edge),
            "IMPORTS" | "imports" => grouped.imports.push(bridge_edge),
            "CONTAINS_PACKAGE" | "CONTAINS_WORKSPACE" | "HAS_TARGET" | "containsPackage"
            | "containsWorkspace" | "hasTarget" => grouped.contains.push(bridge_edge),
            "OWNS_SOURCE" | "ownsSource" => grouped.owns.push(bridge_edge),
            "ANNOTATES" | "annotates" => grouped.annotates.push(bridge_edge),
            _ => grouped.other.push(bridge_edge),
        }
    }
    grouped
}

/// 与 `gitnexus_cangjie` 一致的 consumer scope 环境变量名。
#[cfg(feature = "tree-sitter-cangjie")]
#[allow(dead_code)]
pub const CJ_CONSUMER_SCOPES_ENV: &str = gitnexus_cangjie::project::CONSUMER_SCOPES_ENV;

#[cfg(feature = "tree-sitter-cangjie")]
fn origin_name(origin: CangjiePackageOrigin) -> &'static str {
    match origin {
        CangjiePackageOrigin::Root => "root",
        CangjiePackageOrigin::WorkspaceMember => "workspaceMember",
        CangjiePackageOrigin::PathDependency => "pathDependency",
        CangjiePackageOrigin::Consumer => "consumer",
    }
}

/// 构造 Cangjie 项目范围契约与未索引 consumer 列表（不修改图节点/边）。
#[cfg(feature = "tree-sitter-cangjie")]
pub fn cangjie_project_scope_metadata(project: &CangjieProject) -> Value {
    let packages: Vec<Value> = project
        .packages
        .iter()
        .map(|pkg| {
            json!({
                "name": pkg.name,
                "moduleDir": pkg.module_dir,
                "srcDir": pkg.src_dir,
                "origin": origin_name(pkg.origin),
            })
        })
        .collect();
    let unindexed_consumers: Vec<Value> = project
        .unindexed_consumers
        .iter()
        .map(|consumer| {
            json!({
                "path": consumer.path,
                "manifestPath": consumer.manifest_path,
                "hasManifest": consumer.has_manifest,
                "sourceFileCount": consumer.source_file_count,
                "nestedManifestCount": consumer.nested_manifest_count,
            })
        })
        .collect();
    let unindexed_paths: Vec<&str> = project
        .unindexed_consumers
        .iter()
        .map(|consumer| consumer.path.as_str())
        .collect();
    json!({
        "scopeContract": {
            "scope": "cangjie-project",
            "analysisScope": "root-workspace-path-dependencies-and-opt-in-consumers",
            "queryScope": "indexed-packages-in-scope",
            "projectIdentity": {
                "root": project.root.to_string_lossy(),
            },
            "defaultExcludedDirs": DEFAULT_EXCLUDED_DIRS,
            "knownConsumerScopes": CONSUMER_SCOPE_DIRS,
            "consumerScopes": project.consumer_scopes,
            "unindexedConsumerScopes": unindexed_paths,
            "indexedPackages": packages,
            "note": "默认索引 root package、workspace members 与本地 path dependencies；examples/templates/probe 仅登记为 unindexedConsumers，需经 CODELATTICE_CJ_CONSUMER_SCOPES 或显式 API 启用。",
        },
        "unindexedConsumers": unindexed_consumers,
    })
}

/// 按显式选项构建项目模型并返回 scope metadata；根目录无有效 cjpm.toml 时返回 None。
#[cfg(feature = "tree-sitter-cangjie")]
#[allow(dead_code)]
pub fn cangjie_scope_metadata_with_options(
    root_path: &str,
    options: &CangjieProjectOptions,
) -> Option<Value> {
    let project = build_project_model_with_options(Path::new(root_path), options).ok()?;
    Some(cangjie_project_scope_metadata(&project))
}

/// 使用环境变量 `CODELATTICE_CJ_CONSUMER_SCOPES` 解析 consumer scope 并返回 scope metadata。
#[cfg(feature = "tree-sitter-cangjie")]
#[allow(dead_code)]
pub fn cangjie_scope_metadata(root_path: &str) -> Option<Value> {
    cangjie_scope_metadata_with_options(root_path, &CangjieProjectOptions::from_env())
}

/// 把 scope metadata 的顶层字段注入任意 JSON 对象（不重新扫描磁盘）。
pub(crate) fn inject_scope_metadata(value: &mut Value, metadata: Option<Value>) {
    let Some(metadata) = metadata else {
        return;
    };
    let Some(object) = value.as_object_mut() else {
        return;
    };
    if let Some(scope_contract) = metadata.get("scopeContract") {
        object.insert("scopeContract".to_string(), scope_contract.clone());
    }
    if let Some(consumers) = metadata.get("unindexedConsumers") {
        object.insert("unindexedConsumers".to_string(), consumers.clone());
    }
    object.insert("metadata".to_string(), metadata);
}

/// 使用本次分析产出的 scope metadata 做 Bridge 转换（不重新扫描磁盘）。
pub fn convert_cangjie_graph_with_metadata(
    graph_json: &Value,
    language: &str,
    root_path: &str,
    analyzed_at: &str,
    metadata: Value,
) -> Result<Value, String> {
    let output = convert_cangjie_graph(graph_json, language, root_path, analyzed_at)?;
    let mut value = serde_json::to_value(&output)
        .map_err(|error| format!("Bridge JSON 序列化失败: {error}"))?;
    // 先释放 BridgeGraphOutput 结构体，再注入 metadata / 包装输出，降低同时驻留的副本数。
    drop(output);
    inject_scope_metadata(&mut value, Some(metadata));
    Ok(value)
}

/// Bridge 转换并在顶层附上 `scopeContract` / `unindexedConsumers` / `metadata`。
#[cfg(feature = "tree-sitter-cangjie")]
#[allow(dead_code)]
pub fn convert_cangjie_graph_with_scope(
    graph_json: &Value,
    language: &str,
    root_path: &str,
    analyzed_at: &str,
) -> Result<Value, String> {
    let output = convert_cangjie_graph(graph_json, language, root_path, analyzed_at)?;
    let mut value = serde_json::to_value(&output)
        .map_err(|error| format!("Bridge JSON 序列化失败: {error}"))?;
    drop(output);
    inject_scope_metadata(&mut value, cangjie_scope_metadata(root_path));
    Ok(value)
}

/// 显式指定 consumer scopes 的 Bridge 转换入口（不依赖进程环境变量）。
#[cfg(feature = "tree-sitter-cangjie")]
#[allow(dead_code)]
pub fn convert_cangjie_graph_with_consumer_scopes(
    graph_json: &Value,
    language: &str,
    root_path: &str,
    analyzed_at: &str,
    consumer_scopes: &[&str],
) -> Result<Value, String> {
    let output = convert_cangjie_graph(graph_json, language, root_path, analyzed_at)?;
    let mut value = serde_json::to_value(&output)
        .map_err(|error| format!("Bridge JSON 序列化失败: {error}"))?;
    drop(output);
    let options = CangjieProjectOptions::with_consumer_scopes(consumer_scopes.to_vec());
    inject_scope_metadata(
        &mut value,
        cangjie_scope_metadata_with_options(root_path, &options),
    );
    Ok(value)
}

/// 仓颉项目的本地 `path` 依赖与已选定的 `consumer` 属于当前分析闭包，
/// 不应被通用 workspace 边界推导误放进 `excludedSourcePrefixes`。
#[cfg(feature = "tree-sitter-cangjie")]
pub(crate) fn retain_cangjie_unindexed_exclusions(
    root: &Path,
    excluded_prefixes: &mut Vec<String>,
) {
    if excluded_prefixes.is_empty() || !root.join("cjpm.toml").is_file() {
        return;
    }
    let Ok(project) = build_project_model_with_options(root, &CangjieProjectOptions::from_env())
    else {
        return;
    };
    let included_dirs: Vec<String> = project
        .packages
        .iter()
        .map(|pkg| pkg.module_dir.trim_matches('/').to_string())
        .filter(|dir| !dir.is_empty() && dir != "." && !dir.starts_with(".."))
        .collect();
    if included_dirs.is_empty() {
        return;
    }
    excluded_prefixes.retain(|prefix| {
        let norm = prefix.trim_matches('/');
        !included_dirs
            .iter()
            .any(|dir| norm == dir || norm.starts_with(&format!("{dir}/")))
    });
}

#[cfg(not(feature = "tree-sitter-cangjie"))]
pub(crate) fn retain_cangjie_unindexed_exclusions(
    _root: &std::path::Path,
    _excluded_prefixes: &mut Vec<String>,
) {
}

#[cfg(all(test, feature = "tree-sitter-cangjie"))]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_project(name: &str) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("cl-bridge-scope-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(
            root.join("cjpm.toml"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nsrc-dir = \"src\"\n",
        )
        .unwrap();
        std::fs::write(root.join("src/main.cj"), "package app\n").unwrap();
        std::fs::create_dir_all(root.join("examples/demo/src")).unwrap();
        std::fs::write(
            root.join("examples/demo/cjpm.toml"),
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nsrc-dir = \"src\"\n",
        )
        .unwrap();
        std::fs::write(root.join("examples/demo/src/main.cj"), "package demo\n").unwrap();
        root
    }

    #[test]
    fn same_basename_keeps_external_path_and_owner() {
        let mut graph = minimal_graph();
        for (pkg, path) in [
            ("pkg:app", "src/lib.cj"),
            ("pkg:addon", "../addon/src/lib.cj"),
        ] {
            let file = format!("file:{path}");
            graph["nodes"].as_array_mut().unwrap().push(
                json!({"id":file,"kind":"sourceFile","label":"lib.cj","properties":{"path":path}}),
            );
            graph["edges"]
                .as_array_mut()
                .unwrap()
                .push(json!({"kind":"ownsSource","sourceId":pkg,"targetId":file}));
        }
        let result = convert_cangjie_graph(&graph, "cangjie", "/app", "").unwrap();
        let files: HashMap<_, _> = result
            .source_files
            .into_iter()
            .filter_map(|f| Some((f.path, f.package_id?)))
            .collect();
        assert_eq!(files["src/lib.cj"], "pkg:app");
        assert_eq!(files["../addon/src/lib.cj"], "pkg:addon");
    }

    fn minimal_graph() -> Value {
        json!({
            "nodes": [
                {"id": "repo:cangjie", "kind": "repository", "label": "repo", "properties": null},
                {"id": "pkg:app", "kind": "package", "label": "app", "properties": {"manifestPath": "cjpm.toml"}},
                {"id": "file:src/main.cj", "kind": "sourceFile", "label": "src/main.cj", "properties": {}},
            ],
            "edges": []
        })
    }

    #[test]
    fn scope_metadata_reports_unindexed_consumers_and_opt_in_packages() {
        let root = temp_project("metadata");
        let root_str = root.to_string_lossy().to_string();
        let default_meta =
            cangjie_scope_metadata_with_options(&root_str, &CangjieProjectOptions::default())
                .expect("metadata for valid project");
        assert_eq!(default_meta["scopeContract"]["consumerScopes"], json!([]));
        let consumers = default_meta["unindexedConsumers"].as_array().unwrap();
        assert_eq!(consumers.len(), 1);
        assert_eq!(consumers[0]["path"], "examples");
        assert_eq!(consumers[0]["hasManifest"], true);

        let opt_in_options = CangjieProjectOptions::with_consumer_scopes(["examples"]);
        let opt_in = cangjie_scope_metadata_with_options(&root_str, &opt_in_options).unwrap();
        assert_eq!(
            opt_in["scopeContract"]["consumerScopes"],
            json!(["examples"])
        );
        assert!(opt_in["unindexedConsumers"].as_array().unwrap().is_empty());
        let packages = opt_in["scopeContract"]["indexedPackages"]
            .as_array()
            .unwrap();
        assert!(packages
            .iter()
            .any(|pkg| pkg["origin"] == "consumer" && pkg["name"] == "demo"));

        let converted = convert_cangjie_graph_with_consumer_scopes(
            &minimal_graph(),
            "cangjie",
            &root_str,
            "2026-12-16T00:00:00Z",
            &["examples"],
        )
        .unwrap();
        assert!(converted.get("scopeContract").is_some());
        assert!(converted.get("unindexedConsumers").is_some());
        assert_eq!(
            converted["scopeContract"]["consumerScopes"],
            json!(["examples"])
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn retain_cangjie_unindexed_exclusions_keeps_path_deps_in_scope() {
        let root = temp_project("path-dep-boundary");
        std::fs::write(
            root.join("cjpm.toml"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nsrc-dir = \"src\"\n\n[dependencies]\nshared_core = { path = \"./shared_core\" }\n",
        )
        .unwrap();
        std::fs::create_dir_all(root.join("shared_core/src")).unwrap();
        std::fs::write(
            root.join("shared_core/cjpm.toml"),
            "[package]\nname = \"shared_core\"\nversion = \"0.1.0\"\nsrc-dir = \"src\"\n",
        )
        .unwrap();
        std::fs::write(
            root.join("shared_core/src/core.cj"),
            "package shared_core\n",
        )
        .unwrap();

        let mut excluded = vec!["shared_core".to_string(), "examples/demo".to_string()];
        retain_cangjie_unindexed_exclusions(&root, &mut excluded);
        assert_eq!(excluded, vec!["examples/demo".to_string()]);
        let _ = std::fs::remove_dir_all(root);
    }
}
