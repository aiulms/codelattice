//! Graph output for Cangjie project model and symbol extraction.
//!
//! Produces a language-agnostic graph structure (nodes + edges) compatible
//! with the project-model `GraphOutput` JSON schema.
//!
//! The symbol-to-graph path requires tree-sitter-cangjie and is gated behind
//! the `tree-sitter-cangjie` feature.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::diagnostics::CangjieDiagnostic;
use crate::extractors::imports::CangjieImport;
use crate::extractors::references::{CangjieReference, ReferenceKind};
use crate::project::{CangjiePackageInfo, CangjieProject, CjDiscovery, CjDiscoveryError};
use crate::CangjieSymbol;

// ---------------------------------------------------------------------------
// Node types
// ---------------------------------------------------------------------------

/// Kind of a graph node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NodeKind {
    Repository,
    Package,
    SourceFile,
    Symbol,
    /// Compiler or linter diagnostic (cjc / cjlint).
    Diagnostic,
    /// Synthetic callable source node (Constructor/Method/Function).
    /// Emitted to fix dangling source endpoints in reference edges.
    /// Marked with `synthetic = true` in properties.
    CallableSource,
}

/// A node in the Cangjie graph.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphNode {
    pub id: String,
    pub kind: NodeKind,
    pub label: String,
    #[serde(skip_serializing_if = "serde_json::Value::is_null")]
    pub properties: serde_json::Value,
}

// ---------------------------------------------------------------------------
// Edge types
// ---------------------------------------------------------------------------

/// Kind of a graph edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EdgeKind {
    ContainsPackage,
    OwnsSource,
    Defines,
    /// Diagnostic → Symbol (linter/compiler annotation).
    Annotates,
    /// 已解析的直接函数/构造调用；类型注解仍为 Uses，不推断 receiver 类型。
    Calls,
    /// Reference → Symbol (type annotation).
    Uses,
    /// Reference → Symbol (field read).
    Accesses,
    /// Reference → Symbol (write/mutation).
    Modifies,
    /// SourceFile → Package or SourceFile → SourceFile (import dependency).
    Imports,
}

/// An edge in the Cangjie graph.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphEdge {
    pub kind: EdgeKind,
    #[serde(rename = "sourceId")]
    pub source_id: String,
    #[serde(rename = "targetId")]
    pub target_id: String,
    /// 引用/调用保留提取时的 confidence/reason；结构边不伪造解析证据。
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub properties: serde_json::Value,
}

// ---------------------------------------------------------------------------
// Top-level output
// ---------------------------------------------------------------------------

/// 单个源文件的失败阶段。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CangjieFileFailure {
    pub file: String,
    pub stage: String,
    pub reason: String,
}

/// 执行结果完整性：discovered / successfully analyzed / failed。
///
/// `analyzed_files` 只包含读取、解析、符号抽取均成功的文件；失败文件不得
/// 冒充 analyzed。`complete=false` 时调用方不得给出完整范围的否定结论。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CangjieAnalysisReport {
    pub complete: bool,
    pub discovered_files: Vec<String>,
    pub analyzed_files: Vec<String>,
    pub failed_files: Vec<CangjieFileFailure>,
    pub reasons: Vec<String>,
}

impl Default for CangjieAnalysisReport {
    fn default() -> Self {
        Self {
            complete: false,
            discovered_files: Vec::new(),
            analyzed_files: Vec::new(),
            failed_files: Vec::new(),
            reasons: vec!["analysis report was not produced".to_string()],
        }
    }
}

/// 把发现阶段的结果并入分析报告。
///
/// - `discoveredFiles`：补入发现到的文件（去重，保持既有顺序）；
/// - `errors`：转成 `failedFiles[stage="discovery"]`；同一路径已有失败记录、
///   或已被成功分析时不重复记账；
/// - `complete` / `reasons`：按合并后的失败列表统一重算。
///
/// 发现错误先按路径排序再合并，避免 read_dir 顺序影响报告稳定性。CLI/MCP
/// 侧若另行构造报告，应复用本函数以保证口径一致。
pub fn merge_discovery_into_analysis(
    analysis: &mut CangjieAnalysisReport,
    discovery: &CjDiscovery,
    root: &Path,
) {
    let mut discovered: HashSet<String> = analysis.discovered_files.iter().cloned().collect();
    for file in &discovery.files {
        let relative = analysis_relative_path(root, file);
        if discovered.insert(relative.clone()) {
            analysis.discovered_files.push(relative);
        }
    }

    let mut errors: Vec<&CjDiscoveryError> = discovery.errors.iter().collect();
    errors.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.reason.cmp(&b.reason)));
    for error in errors {
        let relative = analysis_relative_path(root, Path::new(&error.path));
        let already_failed = analysis
            .failed_files
            .iter()
            .any(|failure| failure.file == relative);
        let already_analyzed = analysis.analyzed_files.iter().any(|file| file == &relative);
        // 同一路径不能既算 analyzed 又算 failed：目录级发现错误与文件级
        // 分析结果正常不会重叠，重叠时保留更具体的分析结论，不重复计数。
        if already_failed || already_analyzed {
            continue;
        }
        analysis.failed_files.push(CangjieFileFailure {
            file: relative,
            stage: "discovery".to_string(),
            reason: error.reason.clone(),
        });
    }

    analysis.complete = analysis.failed_files.is_empty();
    analysis.reasons = analysis
        .failed_files
        .iter()
        .map(|failure| {
            format!(
                "{}: {} failed: {}",
                failure.file, failure.stage, failure.reason
            )
        })
        .collect();
}

fn analysis_relative_path(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .to_string()
}

/// Cangjie graph output — a set of nodes and edges.
///
/// JSON structure is compatible with project-model `GraphOutput`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CangjieGraphOutput {
    pub nodes: Vec<GraphNode>,
    pub edges: Vec<GraphEdge>,
    #[serde(default)]
    pub analysis: CangjieAnalysisReport,
}

// ---------------------------------------------------------------------------
// Node ID builders
// ---------------------------------------------------------------------------

fn repo_node_id() -> String {
    "repo:cangjie".to_string()
}

fn package_node_id(pkg: &CangjiePackageInfo) -> String {
    if pkg.module_dir.is_empty() {
        format!("pkg:{}", pkg.name)
    } else {
        format!("pkg:{}/{}", pkg.module_dir, pkg.name)
    }
}

fn source_file_node_id(file_path: &Path, project_root: &Path) -> String {
    let rel = file_path.strip_prefix(project_root).unwrap_or(file_path);
    format!("file:{}", rel.to_string_lossy())
}

fn symbol_node_id(file_path: &Path, project_root: &Path, symbol: &CangjieSymbol) -> String {
    let rel = file_path.strip_prefix(project_root).unwrap_or(file_path);
    let kind_str = format!("{:?}", symbol.kind);
    // Init 和 Function symbol node id 添加 #arity 后缀以保证多定义时的 node id 唯一性。
    // Init 格式：sym:<rel-path>:Init:<Owner>.init#<arity>
    // Function 格式：sym:<rel-path>:Function:<[Owner.]name>#<arity>
    match symbol.kind {
        crate::CangjieSymbolKind::Init | crate::CangjieSymbolKind::Function => {
            if let Some(arity) = symbol.arity {
                return format!(
                    "sym:{}:{}:{}#{}",
                    rel.to_string_lossy(),
                    kind_str,
                    symbol.name,
                    arity
                );
            }
        }
        _ => {}
    }
    format!("sym:{}:{}:{}", rel.to_string_lossy(), kind_str, symbol.name)
}

// 只对碰撞组加位置后缀。相同行的重载再按声明顺序区分，保留唯一符号的旧 ID。
pub(crate) fn symbol_ids<'a>(
    file: &Path,
    root: &Path,
    symbols: &'a [CangjieSymbol],
) -> Vec<(&'a CangjieSymbol, String, String)> {
    let mut counts = HashMap::new();
    let ids: Vec<_> = symbols
        .iter()
        .map(|sym| {
            let base = symbol_node_id(file, root, sym);
            *counts.entry(base.clone()).or_insert(0usize) += 1;
            base
        })
        .collect();
    let mut occurrences = HashMap::new();
    symbols
        .iter()
        .zip(ids)
        .map(|(sym, mut id)| {
            let mut suffix = String::new();
            if counts[&id] > 1 {
                let line = sym.start_line;
                let n = occurrences.entry((id.clone(), line)).or_insert(0usize);
                *n += 1;
                suffix = format!("@L{line}.{n}");
                id.push_str(&suffix);
            }
            (sym, id, suffix)
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Graph emitter
// ---------------------------------------------------------------------------

/// Build graph output from a Cangjie project model and per-file symbol
/// extraction results.
///
/// Produces:
/// - Repository node
/// - Package nodes + ContainsPackage edges
/// - SourceFile nodes + OwnsSource edges
/// - Symbol nodes + Defines edges
///
/// Nodes and edges are emitted in deterministic order (sorted by id / kind+source+target).
pub fn emit_cangjie_graph(
    project: &CangjieProject,
    symbols_by_file: &BTreeMap<PathBuf, Vec<CangjieSymbol>>,
) -> CangjieGraphOutput {
    let mut nodes: Vec<GraphNode> = Vec::new();
    let mut edges: Vec<GraphEdge> = Vec::new();

    // Repository node
    let repo_id = repo_node_id();
    nodes.push(GraphNode {
        id: repo_id.clone(),
        kind: NodeKind::Repository,
        label: "cangjie-repo".to_string(),
        properties: serde_json::json!({}),
    });

    for pkg in &project.packages {
        let pkg_id = package_node_id(pkg);
        nodes.push(GraphNode {
            id: pkg_id.clone(),
            kind: NodeKind::Package,
            label: pkg.name.clone(),
            properties: serde_json::json!({
                "name": pkg.name,
                "moduleDir": pkg.module_dir,
                "srcDir": pkg.src_dir,
                "version": pkg.version,
                "cjcVersion": pkg.cjc_version,
                "outputType": pkg.output_type,
            }),
        });

        edges.push(GraphEdge {
            kind: EdgeKind::ContainsPackage,
            source_id: repo_id.clone(),
            target_id: pkg_id,
            properties: serde_json::Value::Null,
        });
    }

    // Source files and symbols — we iterate project.source_files (the deduped
    // list from build_project_model) and cross-reference with symbols_by_file.
    let mut file_nodes: Vec<&PathBuf> = project.source_files.iter().collect();
    // Sort for determinism
    file_nodes.sort_by_key(|p| p.to_string_lossy().to_string());

    for file_path in &file_nodes {
        let file_id = source_file_node_id(file_path, &project.root);

        nodes.push(GraphNode {
            id: file_id.clone(),
            kind: NodeKind::SourceFile,
            label: file_path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default(),
            properties: serde_json::json!({
                "path": file_id.strip_prefix("file:").unwrap_or(&file_id),
            }),
        });

        // OwnsSource: link to the owning package
        let pkg_id = infer_owning_package(file_path, &project.root, &project.packages);
        edges.push(GraphEdge {
            kind: EdgeKind::OwnsSource,
            source_id: pkg_id,
            target_id: file_id.clone(),
            properties: serde_json::Value::Null,
        });

        // Symbols for this file
        if let Some(symbols) = symbols_by_file.get(*file_path) {
            let rel_path = file_path
                .strip_prefix(&project.root)
                .unwrap_or(file_path)
                .to_string_lossy()
                .to_string();
            for (sym, sym_id, _) in symbol_ids(file_path, &project.root, symbols) {
                // 消费者（MCP/CLI/诊断）用 lowercase symbolKind；原始 PascalCase
                // kind 保留兼容。owner 为类型成员时对外 kind 归一为 method。
                let symbol_kind = match sym.kind {
                    crate::CangjieSymbolKind::Function => {
                        if sym.owner_name.is_some() {
                            "method"
                        } else {
                            "function"
                        }
                    }
                    crate::CangjieSymbolKind::Class => "class",
                    crate::CangjieSymbolKind::Struct => "struct",
                    crate::CangjieSymbolKind::Enum => "enum",
                    crate::CangjieSymbolKind::Interface => "interface",
                    crate::CangjieSymbolKind::TypeAlias => "type-alias",
                    crate::CangjieSymbolKind::Macro => "macro",
                    crate::CangjieSymbolKind::Init => "init",
                };
                nodes.push(GraphNode {
                    id: sym_id.clone(),
                    kind: NodeKind::Symbol,
                    label: sym.name.clone(),
                    properties: serde_json::json!({
                        "kind": format!("{:?}", sym.kind),
                        "symbolKind": symbol_kind,
                        "name": sym.name,
                        "ownerName": sym.owner_name,
                        "arity": sym.arity,
                        "sourcePath": rel_path,
                        "startLine": sym.start_line,
                        "endLine": sym.end_line,
                        "lineStart": sym.start_line,
                        "lineEnd": sym.end_line,
                        "visibility": sym.effective_visibility.as_str(),
                        "declaredVisibility": sym.declared_visibility.as_str(),
                        "declaredVisibilitySource": sym.declared_visibility_source.as_str(),
                        "visibilitySource": sym.visibility_source.as_str(),
                    }),
                });

                edges.push(GraphEdge {
                    kind: EdgeKind::Defines,
                    source_id: file_id.clone(),
                    target_id: sym_id,
                    properties: serde_json::Value::Null,
                });
            }
        }
    }

    // Deterministic sort
    nodes.sort_by(|a, b| a.id.cmp(&b.id));
    edges.sort_by(|a, b| {
        a.kind
            .cmp(&b.kind)
            .then_with(|| a.source_id.cmp(&b.source_id))
            .then_with(|| a.target_id.cmp(&b.target_id))
    });

    CangjieGraphOutput {
        nodes,
        edges,
        analysis: CangjieAnalysisReport::default(),
    }
}

/// Infer which package owns a source file (longest matching module_dir prefix).
fn infer_owning_package(
    file_path: &Path,
    project_root: &Path,
    packages: &[CangjiePackageInfo],
) -> String {
    let rel = file_path
        .strip_prefix(project_root)
        .unwrap_or(file_path)
        .to_string_lossy();

    // Find the package whose module_dir is the longest prefix of the relative path
    let mut best: Option<&CangjiePackageInfo> = None;
    let mut best_len = 0;

    for pkg in packages {
        let prefix = if pkg.module_dir.is_empty() {
            String::new()
        } else {
            let mut p = pkg.module_dir.clone();
            if !p.ends_with('/') {
                p.push('/');
            }
            p
        };

        if rel.starts_with(&prefix) && prefix.len() >= best_len {
            best = Some(pkg);
            best_len = prefix.len();
        }
    }

    match best {
        Some(pkg) => package_node_id(pkg),
        None => package_node_id(&packages[0]), // fallback to first package
    }
}

// ---------------------------------------------------------------------------
// Diagnostics graph emission
// ---------------------------------------------------------------------------

/// Build diagnostic nodes and ANNOTATES edges from a diagnostics list.
///
/// Each diagnostic becomes a `Diagnostic` node. When a diagnostic's file path
/// matches a known source file, ANNOTATES edges are created from the diagnostic
/// to the symbols in that file that overlap with the diagnostic's line range.
///
/// Returns `(nodes, edges)` that should be merged into the graph output.
pub fn emit_cangjie_diagnostics(
    diagnostics: &[CangjieDiagnostic],
    symbols_by_file: &BTreeMap<PathBuf, Vec<CangjieSymbol>>,
    project_root: &Path,
) -> (Vec<GraphNode>, Vec<GraphEdge>) {
    let mut nodes = Vec::new();
    let mut edges = Vec::new();

    for (idx, diag) in diagnostics.iter().enumerate() {
        let diag_id = format!("diag:{}:{}", diag.source, idx);

        nodes.push(GraphNode {
            id: diag_id.clone(),
            kind: NodeKind::Diagnostic,
            label: diag.message.clone(),
            properties: serde_json::json!({
                "filePath": diag.file_path,
                "severity": diag.severity,
                "source": diag.source,
                "rule": diag.rule,
                "startLine": diag.start_line,
                "startColumn": diag.start_column,
                "endLine": diag.end_line,
                "endColumn": diag.end_column,
            }),
        });

        // Find symbols in the same file whose line range overlaps the diagnostic.
        // Build a PathBuf key that matches symbols_by_file keys.
        for (file_path, symbols) in symbols_by_file {
            let file_str = file_path.to_string_lossy();
            let diag_file = &diag.file_path;

            // Match by suffix (diag.file_path may be relative or absolute)
            if !file_str.ends_with(diag_file) && !diag_file.ends_with(&*file_str) {
                // Also try matching by filename alone
                let diag_name = Path::new(diag_file)
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string());
                let file_name = Path::new(&*file_str)
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string());
                if diag_name != file_name {
                    continue;
                }
            }

            for (sym, sym_id, _) in symbol_ids(file_path, project_root, symbols) {
                // Check line range overlap
                if sym.start_line <= diag.end_line && sym.end_line >= diag.start_line {
                    edges.push(GraphEdge {
                        kind: EdgeKind::Annotates,
                        source_id: diag_id.clone(),
                        target_id: sym_id,
                        properties: serde_json::Value::Null,
                    });
                }
            }
        }
    }

    (nodes, edges)
}

// ---------------------------------------------------------------------------
// Synthetic source node emission
// ---------------------------------------------------------------------------

/// Emit synthetic callable source nodes to fix dangling source endpoints.
///
/// Reference extraction creates source IDs for Constructor/Method/Function
/// scopes (e.g., `Constructor:/path/to/file:ClassName.init#arity`),
/// but symbol extraction may not emit corresponding nodes for these scopes.
/// This function creates synthetic nodes for all unique source IDs
/// that are not already covered by real symbol nodes (via resolved_source_ids),
/// to ensure endpoint integrity.
///
/// Returns nodes that should be merged into the graph output.
pub fn emit_synthetic_source_nodes(
    references: &[CangjieReference],
    resolved_source_ids: &std::collections::HashSet<String>,
) -> Vec<GraphNode> {
    // Collect unique source IDs
    let unique_source_ids: std::collections::HashSet<_> =
        references.iter().map(|r| r.source_id.clone()).collect();

    let mut nodes = Vec::new();

    for source_id in unique_source_ids {
        // 跳过已被真实 init symbol 覆盖的 source IDs
        if resolved_source_ids.contains(&source_id) {
            continue;
        }

        // Parse source_id to determine kind and extract label
        let (kind, label) = if source_id.starts_with("Constructor:") {
            ("Constructor", extract_constructor_label(&source_id))
        } else if source_id.starts_with("Method:") {
            ("Method", extract_method_label(&source_id))
        } else if source_id.starts_with("Function:") {
            ("Function", extract_function_label(&source_id))
        } else {
            // Skip unknown source ID formats (e.g., SourceFile IDs should already exist)
            continue;
        };

        nodes.push(GraphNode {
            id: source_id.clone(),
            kind: NodeKind::CallableSource,
            label: label.to_string(),
            properties: serde_json::json!({
                "synthetic": true,
                "kind": kind,
            }),
        });
    }

    nodes
}

/// Extract a readable label from a Constructor source ID.
///
/// Example: `Constructor:/path/to/file:ClassName.init#arity` → `ClassName.init`
fn extract_constructor_label(source_id: &str) -> &str {
    // Format: `Constructor:/path/to/file:ClassName.init#arity`
    // Extract the part after the last ':' and before '#'
    if let Some(pos) = source_id.rfind(':') {
        if let Some(hash_pos) = source_id.find('#') {
            &source_id[pos + 1..hash_pos]
        } else {
            &source_id[pos + 1..]
        }
    } else {
        source_id
    }
}

/// Extract a readable label from a Method source ID.
///
/// Example: `Method:/path/to/file:ClassName.methodName#arity` → `ClassName.methodName`
fn extract_method_label(source_id: &str) -> &str {
    // Format: `Method:/path/to/file:ClassName.methodName#arity`
    // Extract the part after the last ':' and before '#'
    if let Some(pos) = source_id.rfind(':') {
        if let Some(hash_pos) = source_id.find('#') {
            &source_id[pos + 1..hash_pos]
        } else {
            &source_id[pos + 1..]
        }
    } else {
        source_id
    }
}

/// Extract a readable label from a Function source ID.
///
/// Example: `Function:/path/to/file:funcName#0` → `funcName`
fn extract_function_label(source_id: &str) -> &str {
    // Format: `Function:/path/to/file:funcName#arity`
    // Extract the part after the last ':' and before '#'
    let after_colon = if let Some(pos) = source_id.rfind(':') {
        &source_id[pos + 1..]
    } else {
        source_id
    };
    if let Some(hash_pos) = after_colon.find('#') {
        &after_colon[..hash_pos]
    } else {
        after_colon
    }
}

// ---------------------------------------------------------------------------
// Reference edge emission
// ---------------------------------------------------------------------------

/// Emit graph edges from extracted references.
///
/// Each [`CangjieReference`] maps to a Calls/Uses/Accesses/Modifies edge.
/// The source is the enclosing Method/Constructor/Function node ID;
/// the target is the resolved symbol node ID.
///
/// 当 source_id 格式为 `Constructor:<abs-path>:<Owner>.init#arity` 且
/// 存在对应的 Init symbol 时，将 source_id 映射为 init symbol 的 node_id，
/// 使 edge source 指向真实 definition 而非 synthetic node。
///
/// Returns (edges, resolved_source_ids) — edges 应合并到 graph，
/// resolved_source_ids 是已被真实 init symbol 覆盖的 source ID 集合。
pub fn emit_cangjie_reference_edges(
    references: &[CangjieReference],
    symbols_by_file: &BTreeMap<PathBuf, Vec<CangjieSymbol>>,
    project_root: &Path,
) -> (Vec<GraphEdge>, std::collections::HashSet<String>) {
    // 保留所有定义。名称和类型筛选后仍有歧义时，不允许最后写入者胜出。
    let mut symbol_id_lookup: HashMap<_, Vec<_>> = HashMap::new();

    // 构建 Constructor source_id → init symbol node_id 映射
    // 格式：Constructor:<abs-path>:<Owner>.init#arity → sym:<rel-path>:Init:<Owner>.init#arity
    let mut constructor_to_symbol_id: HashMap<String, String> = HashMap::new();
    // 构建 Method source_id → Function symbol node_id 映射
    // 格式：Method:<abs-path>:<Owner>.<funcName>#arity → sym:<rel-path>:Function:<Owner>.<funcName>#arity
    let mut method_to_symbol_id: HashMap<String, String> = HashMap::new();
    // 构建 Function source_id → Function symbol node_id 映射
    // 格式：Function:<abs-path>:<funcName>#arity → sym:<rel-path>:Function:<funcName>#arity
    let mut function_to_symbol_id: HashMap<String, String> = HashMap::new();
    for (file_path, symbols) in symbols_by_file {
        let abs_path = file_path.to_string_lossy();
        for (sym, sym_id, suffix) in symbol_ids(file_path, project_root, symbols) {
            symbol_id_lookup
                .entry((abs_path.to_string(), sym.name.clone()))
                .or_default()
                .push((sym.kind, sym_id.clone()));
            let (prefix, map) = match sym.kind {
                crate::CangjieSymbolKind::Init if sym.owner_name.is_some() => {
                    ("Constructor", &mut constructor_to_symbol_id)
                }
                crate::CangjieSymbolKind::Function if sym.owner_name.is_some() => {
                    ("Method", &mut method_to_symbol_id)
                }
                crate::CangjieSymbolKind::Function => ("Function", &mut function_to_symbol_id),
                _ => continue,
            };
            map.insert(
                format!(
                    "{prefix}:{abs_path}:{}#{}{suffix}",
                    sym.name,
                    sym.arity.unwrap_or(0)
                ),
                sym_id,
            );
        }
    }

    let mut edges = Vec::new();
    let mut resolved_source_ids: std::collections::HashSet<String> =
        std::collections::HashSet::new();

    for r in references {
        let edge_kind = match r.kind {
            ReferenceKind::Calls => EdgeKind::Calls,
            ReferenceKind::Uses => EdgeKind::Uses,
            ReferenceKind::Accesses => EdgeKind::Accesses,
            ReferenceKind::Modifies => EdgeKind::Modifies,
        };

        // 解析 source_id：优先使用真实 symbol node_id（Init/Function）
        let effective_source_id = resolve_source_id(
            &r.source_id,
            &constructor_to_symbol_id,
            &method_to_symbol_id,
            &function_to_symbol_id,
        );
        if effective_source_id != r.source_id {
            resolved_source_ids.insert(r.source_id.clone());
        }

        // Resolve target symbol node ID:
        // 1. Cross-file: use target_file if set
        // 2. Same-file: use reference's own file_path
        let lookup_file = r.target_file.as_deref().unwrap_or(&r.file_path);
        let target_id = symbol_id_lookup
            .get(&(lookup_file.to_string(), r.target_name.clone()))
            .and_then(|matches| {
                let mut allowed = matches
                    .iter()
                    .filter(|(kind, _)| r.target_kinds.contains(kind));
                let (_, id) = allowed.next()?;
                allowed.next().is_none().then_some(id)
            });

        if let Some(tid) = target_id {
            edges.push(GraphEdge {
                kind: edge_kind,
                source_id: effective_source_id,
                target_id: tid.clone(),
                properties: serde_json::json!({
                    "confidence": r.confidence,
                    "reason": r.reason,
                }),
            });
        }
        // If target not found, skip (no edge)
    }

    (edges, resolved_source_ids)
}

/// 解析 source_id：如果存在对应的真实 symbol node_id，返回 node_id；否则返回原始 source_id。
///
/// 支持 Constructor: / Method: / Function: 前缀的 source_id 映射。
/// 格式可能包含 #arity 后缀（如 `Constructor:/path:Foo.init#3`），
/// 映射时先尝试精确匹配，再尝试去掉 #arity 后缀匹配。
fn resolve_source_id(
    source_id: &str,
    constructor_to_symbol_id: &HashMap<String, String>,
    method_to_symbol_id: &HashMap<String, String>,
    function_to_symbol_id: &HashMap<String, String>,
) -> String {
    // Constructor: 前缀 → Init symbol node_id
    if source_id.starts_with("Constructor:") {
        if let Some(sym_id) = constructor_to_symbol_id.get(source_id) {
            return sym_id.clone();
        }
        if let Some(hash_pos) = source_id.find('#') {
            let without_arity = &source_id[..hash_pos];
            if let Some(sym_id) = constructor_to_symbol_id.get(without_arity) {
                return sym_id.clone();
            }
        }
    }
    // Method: 前缀 → Function symbol node_id (方法，有 owner)
    if source_id.starts_with("Method:") {
        if let Some(sym_id) = method_to_symbol_id.get(source_id) {
            return sym_id.clone();
        }
        if let Some(hash_pos) = source_id.find('#') {
            let without_arity = &source_id[..hash_pos];
            if let Some(sym_id) = method_to_symbol_id.get(without_arity) {
                return sym_id.clone();
            }
        }
    }
    // Function: 前缀 → Function symbol node_id (顶级函数，无 owner)
    if source_id.starts_with("Function:") {
        if let Some(sym_id) = function_to_symbol_id.get(source_id) {
            return sym_id.clone();
        }
        if let Some(hash_pos) = source_id.find('#') {
            let without_arity = &source_id[..hash_pos];
            if let Some(sym_id) = function_to_symbol_id.get(without_arity) {
                return sym_id.clone();
            }
        }
    }

    // 无匹配，返回原始 source_id（synthetic node 会覆盖）
    source_id.to_string()
}

// ---------------------------------------------------------------------------
// Import edge emission
// ---------------------------------------------------------------------------

/// Emit graph edges from extracted imports.
///
/// Each [`CangjieImport`] maps to an Imports edge.
/// For same-project imports that resolve to a known package, the edge connects
/// the SourceFile to the target Package. For unresolved imports (external),
/// no edge is emitted.
///
/// Returns edges that should be merged into the graph output.
pub fn emit_cangjie_import_edges(
    imports_by_file: &std::collections::BTreeMap<PathBuf, Vec<CangjieImport>>,
    project: &CangjieProject,
) -> Vec<GraphEdge> {
    use crate::extractors::imports::{parse_named_import_candidates, resolve_import_target};

    let mut edges = Vec::new();

    for (file_path, imports) in imports_by_file {
        let file_id = source_file_node_id(file_path, &project.root);

        for import in imports {
            // Skip wildcard imports for now (no specific symbol target)
            if import.is_wildcard {
                continue;
            }

            // Parse import candidates from raw path
            let candidates = parse_named_import_candidates(&import.raw_path);
            for candidate in candidates {
                // Try to resolve the package
                if let Some(resolved) = resolve_import_target(&candidate, project) {
                    match resolved.resolution {
                        crate::extractors::imports::ResolutionKind::External => {
                            // Skip external packages
                            continue;
                        }
                        _ => {
                            // Emit Imports edge from source file to target package
                            let target_pkg = project
                                .packages
                                .iter()
                                .find(|p| p.name == resolved.target_package_name);

                            let target_pkg_id = if let Some(pkg) = target_pkg {
                                package_node_id(pkg)
                            } else if let Some(ref target_dir) = resolved.target_dir {
                                // Sub-package within the same project — use owning package
                                infer_owning_package(target_dir, &project.root, &project.packages)
                            } else {
                                continue;
                            };

                            edges.push(GraphEdge {
                                kind: EdgeKind::Imports,
                                source_id: file_id.clone(),
                                target_id: target_pkg_id,
                                properties: serde_json::Value::Null,
                            });
                        }
                    }
                }
            }
        }
    }

    edges
}

// ---------------------------------------------------------------------------
// Convenience: one-shot inspect
// ---------------------------------------------------------------------------

/// Build project model, extract symbols from all source files, run
/// diagnostics (cjc + cjlint), and emit graph output in a single call.
///
/// Requires the `tree-sitter-cangjie` feature.
///
/// When the Cangjie SDK is not available, diagnostics are skipped gracefully
/// (empty `Vec`), so the graph output still contains repository, package,
/// source-file, and symbol nodes.
#[cfg(feature = "tree-sitter-cangjie")]
pub fn inspect_cangjie_project(
    root: &Path,
) -> Result<CangjieGraphOutput, crate::CangjieManifestError> {
    use crate::extractors::symbol::extract_cangjie_symbols_from_tree;

    let project = crate::project::build_project_model(root)?;

    let mut symbols_by_file: BTreeMap<PathBuf, Vec<CangjieSymbol>> = BTreeMap::new();
    let mut packages_by_file: BTreeMap<PathBuf, String> = BTreeMap::new();
    let mut file_trees: BTreeMap<PathBuf, tree_sitter::Tree> = BTreeMap::new();
    let mut discovered_files = Vec::new();
    let mut analyzed_files = Vec::new();
    let mut failed_files = Vec::new();

    for file_path in &project.source_files {
        let relative = file_path
            .strip_prefix(&project.root)
            .unwrap_or(file_path)
            .to_string_lossy()
            .to_string();
        discovered_files.push(relative.clone());

        let source = match std::fs::read_to_string(file_path) {
            Ok(source) => source,
            Err(error) => {
                failed_files.push(CangjieFileFailure {
                    file: relative,
                    stage: "read".to_string(),
                    reason: error.to_string(),
                });
                continue;
            }
        };
        let tree = match crate::extractors::parse_cangjie_source(&source) {
            Ok(tree) => tree,
            Err(error) => {
                failed_files.push(CangjieFileFailure {
                    file: relative,
                    stage: "parse".to_string(),
                    reason: error.to_string(),
                });
                continue;
            }
        };
        // 恢复树里的 ERROR/MISSING 节点不能当成功解析；否则残缺声明会
        // 作为真实符号进入图，完整性却仍报告 complete。
        if crate::extractors::tree_has_material_error_nodes(&tree, &source) {
            failed_files.push(CangjieFileFailure {
                file: relative,
                stage: "parse".to_string(),
                reason: "tree-sitter recovery contains ERROR/MISSING nodes".to_string(),
            });
            continue;
        }
        let symbols = match extract_cangjie_symbols_from_tree(&source, &tree) {
            Ok(symbols) => symbols,
            Err(error) => {
                failed_files.push(CangjieFileFailure {
                    file: relative,
                    stage: "extract".to_string(),
                    reason: error.to_string(),
                });
                continue;
            }
        };
        if let Some(package) = crate::extractors::imports::extract_package_name(&source) {
            packages_by_file.insert(file_path.clone(), package);
        }
        symbols_by_file.insert(file_path.clone(), symbols);
        file_trees.insert(file_path.clone(), tree);
        analyzed_files.push(relative);
    }

    // extend / 跨文件成员的有效可见性需要全项目 owner 索引。
    crate::extractors::symbol::apply_project_effective_visibility(&mut symbols_by_file);

    let mut analysis = CangjieAnalysisReport {
        complete: failed_files.is_empty(),
        discovered_files,
        analyzed_files,
        reasons: failed_files
            .iter()
            .map(|failure| {
                format!(
                    "{}: {} failed: {}",
                    failure.file, failure.stage, failure.reason
                )
            })
            .collect(),
        failed_files,
    };

    // 发现阶段（read_dir / DirEntry）失败同样意味着扫描不完整，必须并入
    // failedFiles；否则部分扫描会被下游当作完整分析。
    let discovery = crate::project::discover_project_source_files(&project);
    merge_discovery_into_analysis(&mut analysis, &discovery, &project.root);

    // Extract imports first — needed to build the cross-file import binding table
    let mut imports_by_file: BTreeMap<PathBuf, Vec<CangjieImport>> = BTreeMap::new();
    for file_path in &project.source_files {
        if let Some(tree) = file_trees.get(file_path) {
            if let Ok(source) = std::fs::read_to_string(file_path) {
                let imports =
                    crate::extractors::imports::extract_cangjie_imports(&source, file_path, tree);
                if !imports.is_empty() {
                    imports_by_file.insert(file_path.clone(), imports);
                }
            }
        }
    }

    // Build cross-file import binding table for reference resolution
    let import_bindings = crate::extractors::references::ImportBindingTable::build_with_packages(
        &symbols_by_file,
        &imports_by_file,
        &project,
        &packages_by_file,
    );

    // Extract references (same-file + cross-file via import bindings)
    let mut all_references: Vec<CangjieReference> = Vec::new();
    let mut facts = HashMap::new();
    for file_path in &project.source_files {
        if let (Some(symbols), Some(tree)) =
            (symbols_by_file.get(file_path), file_trees.get(file_path))
        {
            if let Ok(source) = std::fs::read_to_string(file_path) {
                if let Ok(refs) = crate::extractors::references::extract_with_facts(
                    &source,
                    file_path,
                    symbols,
                    tree,
                    Some(&import_bindings),
                    &project.root,
                    &mut facts,
                ) {
                    all_references.extend(refs);
                }
            }
        }
    }

    let mut output = emit_cangjie_graph(&project, &symbols_by_file);
    output.analysis = analysis;
    attach_declaration_facts(
        &mut output,
        facts,
        &packages_by_file,
        &project,
        &import_bindings,
    );

    // Reference edges (Uses/Accesses/Modifies) + resolved source IDs
    let (ref_edges, resolved_source_ids) =
        emit_cangjie_reference_edges(&all_references, &symbols_by_file, &project.root);
    output.edges.extend(ref_edges);

    // Synthetic source nodes (fix dangling source endpoints, skip resolved)
    let synthetic_nodes = emit_synthetic_source_nodes(&all_references, &resolved_source_ids);
    output.nodes.extend(synthetic_nodes);

    // Import edges (Imports)
    let import_edges = emit_cangjie_import_edges(&imports_by_file, &project);
    output.edges.extend(import_edges);

    // Diagnostics: graceful degrade when SDK absent (empty Vec)
    let diagnostics = crate::diagnostics::run_all_diagnostics(&project.root, &project.source_files);
    let (diag_nodes, diag_edges) =
        emit_cangjie_diagnostics(&diagnostics, &symbols_by_file, &project.root);
    output.nodes.extend(diag_nodes);
    output.edges.extend(diag_edges);

    // 去重：同一 source file 中同一函数引用同一 struct 多次会产重复 (kind, sourceId, targetId) edge。
    // 这些 edge 代表不同的 reference occurrence，但在 graph identity 层面构成 multigraph 噪音，
    // 因此做确定性去重（保留首次出现）。
    {
        let mut seen_edges: HashSet<(EdgeKind, String, String)> = HashSet::new();
        output
            .edges
            .retain(|e| seen_edges.insert((e.kind, e.source_id.clone(), e.target_id.clone())));
    }

    // Re-sort for determinism after merging
    output.nodes.sort_by(|a, b| a.id.cmp(&b.id));
    output.edges.sort_by(|a, b| {
        a.kind
            .cmp(&b.kind)
            .then_with(|| a.source_id.cmp(&b.source_id))
            .then_with(|| a.target_id.cmp(&b.target_id))
    });

    Ok(output)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// 同步 CLI 与后台 project-once 必须保留相同的条件、歧义和调用点。
#[cfg(feature = "tree-sitter-cangjie")]
mod package_calls;

#[cfg(feature = "tree-sitter-cangjie")]
pub fn attach_declaration_facts(
    output: &mut CangjieGraphOutput,
    mut facts: HashMap<String, serde_json::Map<String, serde_json::Value>>,
    packages_by_file: &BTreeMap<PathBuf, String>,
    project: &CangjieProject,
    imports: &crate::extractors::references::ImportBindingTable,
) {
    let root = &project.root;
    package_calls::resolve(output, &mut facts, packages_by_file, project, imports);
    // 反向候选索引只作查询提示，绝非已确认调用。
    let mut possible: BTreeMap<String, std::collections::BTreeSet<String>> = BTreeMap::new();
    for (caller, props) in &facts {
        for site in props
            .get("unresolvedCalls")
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
        {
            for id in site["candidateIds"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str())
            {
                possible
                    .entry(id.into())
                    .or_default()
                    .insert(caller.clone());
            }
        }
    }
    for node in &mut output.nodes {
        if let Some(ids) = possible.remove(&node.id) {
            node.properties["possibleCallerIds"] = serde_json::json!(ids);
        }
        if let Some(fact) = facts.remove(&node.id) {
            node.properties.as_object_mut().unwrap().extend(fact);
        }
        if let Some(package) = node.properties["sourcePath"]
            .as_str()
            .and_then(|f| packages_by_file.get(&root.join(f)))
        {
            node.properties["package"] = serde_json::json!(package);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CangjieSymbolKind;

    fn make_project() -> CangjieProject {
        CangjieProject {
            root: PathBuf::from("/fake/project"),
            manifest: crate::CangjieManifest {
                package: Some(crate::CangjiePackage {
                    name: Some("test".to_string()),
                    version: Some("1.0.0".to_string()),
                    src_dir: "src".to_string(),
                    cjc_version: None,
                    output_type: None,
                }),
                workspace: None,
                dependencies: vec![],
            },
            packages: vec![CangjiePackageInfo {
                name: "test".to_string(),
                module_dir: String::new(),
                src_dir: "src".to_string(),
                version: Some("1.0.0".to_string()),
                cjc_version: None,
                output_type: None,
            }],
            source_files: vec![
                PathBuf::from("/fake/project/src/main.cj"),
                PathBuf::from("/fake/project/src/lib.cj"),
            ],
        }
    }

    #[test]
    fn empty_project_produces_repo_and_package_nodes() {
        let project = make_project();
        let symbols = BTreeMap::new();
        let output = emit_cangjie_graph(&project, &symbols);

        // Repository + 1 package + 2 source files
        assert_eq!(output.nodes.len(), 4);

        let repo = output.nodes.iter().find(|n| n.kind == NodeKind::Repository);
        assert!(repo.is_some());
        assert_eq!(repo.unwrap().id, "repo:cangjie");

        let pkg = output.nodes.iter().find(|n| n.kind == NodeKind::Package);
        assert!(pkg.is_some());
        assert_eq!(pkg.unwrap().label, "test");

        // ContainsPackage edge
        let cp_edges: Vec<_> = output
            .edges
            .iter()
            .filter(|e| e.kind == EdgeKind::ContainsPackage)
            .collect();
        assert_eq!(cp_edges.len(), 1);
        assert_eq!(cp_edges[0].source_id, "repo:cangjie");
        assert_eq!(cp_edges[0].target_id, "pkg:test");

        // OwnsSource edges
        let os_edges: Vec<_> = output
            .edges
            .iter()
            .filter(|e| e.kind == EdgeKind::OwnsSource)
            .collect();
        assert_eq!(os_edges.len(), 2);
    }

    #[test]
    fn symbols_produce_defines_edges() {
        let project = make_project();
        let mut symbols = BTreeMap::new();
        symbols.insert(
            PathBuf::from("/fake/project/src/main.cj"),
            vec![CangjieSymbol {
                kind: CangjieSymbolKind::Function,
                name: "main".to_string(),
                start_line: 1,
                end_line: 3,
                owner_name: None,
                arity: None,
                declared_visibility: crate::CangjieVisibility::Internal,
                declared_visibility_source: crate::VisibilitySource::LanguageDefault,
                effective_visibility: crate::CangjieVisibility::Internal,
                visibility_source: crate::VisibilitySource::LanguageDefault,
            }],
        );

        let output = emit_cangjie_graph(&project, &symbols);

        // Should have 5 nodes: repo + pkg + 2 files + 1 symbol
        assert_eq!(output.nodes.len(), 5);

        let sym_node = output.nodes.iter().find(|n| n.kind == NodeKind::Symbol);
        assert!(sym_node.is_some());
        assert_eq!(sym_node.unwrap().label, "main");

        // Defines edge
        let def_edges: Vec<_> = output
            .edges
            .iter()
            .filter(|e| e.kind == EdgeKind::Defines)
            .collect();
        assert_eq!(def_edges.len(), 1);
        assert!(def_edges[0].source_id.starts_with("file:"));
        assert!(def_edges[0].target_id.starts_with("sym:"));
    }

    #[test]
    fn output_is_deterministic() {
        let project = make_project();
        let mut symbols = BTreeMap::new();
        symbols.insert(
            PathBuf::from("/fake/project/src/main.cj"),
            vec![
                CangjieSymbol {
                    kind: CangjieSymbolKind::Function,
                    name: "main".to_string(),
                    start_line: 1,
                    end_line: 3,
                    owner_name: None,
                    arity: None,
                    declared_visibility: crate::CangjieVisibility::Internal,
                    declared_visibility_source: crate::VisibilitySource::LanguageDefault,
                    effective_visibility: crate::CangjieVisibility::Internal,
                    visibility_source: crate::VisibilitySource::LanguageDefault,
                },
                CangjieSymbol {
                    kind: CangjieSymbolKind::Class,
                    name: "App".to_string(),
                    start_line: 5,
                    end_line: 10,
                    owner_name: None,
                    arity: None,
                    declared_visibility: crate::CangjieVisibility::Internal,
                    declared_visibility_source: crate::VisibilitySource::LanguageDefault,
                    effective_visibility: crate::CangjieVisibility::Internal,
                    visibility_source: crate::VisibilitySource::LanguageDefault,
                },
            ],
        );

        let a = emit_cangjie_graph(&project, &symbols);
        let b = emit_cangjie_graph(&project, &symbols);

        let json_a = serde_json::to_string_pretty(&a).unwrap();
        let json_b = serde_json::to_string_pretty(&b).unwrap();
        assert_eq!(json_a, json_b);
    }

    #[test]
    fn graph_output_serializes_to_json() {
        let project = make_project();
        let symbols = BTreeMap::new();
        let output = emit_cangjie_graph(&project, &symbols);

        let json = serde_json::to_string_pretty(&output).unwrap();
        assert!(json.contains("\"nodes\""));
        assert!(json.contains("\"edges\""));
        assert!(json.contains("\"repo:cangjie\""));
        assert!(json.contains("\"containsPackage\""));
    }

    #[test]
    fn package_node_id_with_module_dir() {
        let pkg = CangjiePackageInfo {
            name: "mylib".to_string(),
            module_dir: "libs/mylib".to_string(),
            src_dir: "src".to_string(),
            version: None,
            cjc_version: None,
            output_type: None,
        };
        assert_eq!(package_node_id(&pkg), "pkg:libs/mylib/mylib");
    }

    #[test]
    fn package_node_id_root_package() {
        let pkg = CangjiePackageInfo {
            name: "root".to_string(),
            module_dir: String::new(),
            src_dir: "src".to_string(),
            version: None,
            cjc_version: None,
            output_type: None,
        };
        assert_eq!(package_node_id(&pkg), "pkg:root");
    }

    #[test]
    fn function_source_id_maps_to_symbol_node_id() {
        use std::collections::HashMap;

        let mut function_to_symbol_id: HashMap<String, String> = HashMap::new();
        function_to_symbol_id.insert(
            "Function:/abs/path/src/main.cj:greet#1".to_string(),
            "sym:src/main.cj:Function:greet#1".to_string(),
        );
        let empty = HashMap::new();

        // 精确匹配
        let result = resolve_source_id(
            "Function:/abs/path/src/main.cj:greet#1",
            &empty,
            &empty,
            &function_to_symbol_id,
        );
        assert_eq!(result, "sym:src/main.cj:Function:greet#1");

        // 无匹配 → 返回原始 source_id
        let result = resolve_source_id(
            "Function:/abs/path/src/main.cj:unknown#0",
            &empty,
            &empty,
            &function_to_symbol_id,
        );
        assert_eq!(result, "Function:/abs/path/src/main.cj:unknown#0");
    }

    #[test]
    fn function_source_id_maps_without_arity_fallback() {
        use std::collections::HashMap;

        let mut function_to_symbol_id: HashMap<String, String> = HashMap::new();
        // 映射键不带 arity（fallback）
        function_to_symbol_id.insert(
            "Function:/abs/path/src/main.cj:greet".to_string(),
            "sym:src/main.cj:Function:greet#0".to_string(),
        );
        let empty = HashMap::new();

        // 输入带 #arity → 去掉 #arity 后匹配
        let result = resolve_source_id(
            "Function:/abs/path/src/main.cj:greet#0",
            &empty,
            &empty,
            &function_to_symbol_id,
        );
        assert_eq!(result, "sym:src/main.cj:Function:greet#0");
    }

    #[test]
    fn constructor_and_method_mapping_still_works() {
        use std::collections::HashMap;

        let mut constructor_to_symbol_id: HashMap<String, String> = HashMap::new();
        constructor_to_symbol_id.insert(
            "Constructor:/abs/path/src/main.cj:Foo.init#0".to_string(),
            "sym:src/main.cj:Init:Foo.init#0".to_string(),
        );
        let mut method_to_symbol_id: HashMap<String, String> = HashMap::new();
        method_to_symbol_id.insert(
            "Method:/abs/path/src/main.cj:Foo.bar#1".to_string(),
            "sym:src/main.cj:Function:Foo.bar#1".to_string(),
        );
        let empty = HashMap::new();

        // Constructor 映射
        assert_eq!(
            resolve_source_id(
                "Constructor:/abs/path/src/main.cj:Foo.init#0",
                &constructor_to_symbol_id,
                &empty,
                &empty,
            ),
            "sym:src/main.cj:Init:Foo.init#0"
        );

        // Method 映射
        assert_eq!(
            resolve_source_id(
                "Method:/abs/path/src/main.cj:Foo.bar#1",
                &empty,
                &method_to_symbol_id,
                &empty,
            ),
            "sym:src/main.cj:Function:Foo.bar#1"
        );
    }
}
