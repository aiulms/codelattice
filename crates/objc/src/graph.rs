//! Graph 输出与 analysis 报告。
//!
//! 节点：`repository` / `source-file` / `header-file` / `symbol`
//! 边：`OWNS_SOURCE` / `DEFINES` / `INCLUDES` / `CALLS`
//!
//! CALLS 端点完整性（stop-line）：每条 CALLS 的 source/target 必须已存在于
//! 节点集合中；本模块在发射边时校验，端点缺失的调用只进 diagnostics，不产边。

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

use crate::extractors::health::{FileParseHealth, ParseHealthSummary, ParseStatus};
use crate::extractors::symbol::ObjcSymbolKind;
use crate::extractors::{ObjcSymbol, TypeHints};
use crate::project::{
    ObjcHeaderOwnership, ObjcImport, ObjcProject, ObjcSkippedFile, ObjcUnresolvedImport,
};
use crate::resolve::{CallResolution, ObjcCCall, ObjcMessage};

/// Graph schema 版本（与 C/C++ 适配一致）。
pub const SCHEMA_VERSION: &str = "v0.2.0";

// ---------------------------------------------------------------------------
// Node / edge types
// ---------------------------------------------------------------------------

/// Graph 节点种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ObjcNodeKind {
    Repository,
    SourceFile,
    HeaderFile,
    Symbol,
}

/// Graph 边种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ObjcEdgeKind {
    OwnsSource,
    Defines,
    Includes,
    Calls,
}

/// Graph 节点。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ObjcGraphNode {
    pub id: String,
    pub kind: ObjcNodeKind,
    pub label: String,
    #[serde(skip_serializing_if = "serde_json::Value::is_null")]
    pub properties: serde_json::Value,
}

/// Graph 边。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ObjcGraphEdge {
    #[serde(rename = "type")]
    pub kind: ObjcEdgeKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    pub target: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub properties: Option<serde_json::Value>,
}

/// Graph 输出。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ObjcGraphOutput {
    #[serde(rename = "schemaVersion")]
    pub schema_version: String,
    pub language: String,
    pub nodes: Vec<ObjcGraphNode>,
    pub edges: Vec<ObjcGraphEdge>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<serde_json::Value>,
}

// ---------------------------------------------------------------------------
// Analysis report
// ---------------------------------------------------------------------------

/// 失败文件记录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FailedFile {
    pub file: String,
    /// `read` / `parse` / `extract`。
    pub stage: String,
    pub reason: String,
}

/// 恢复文件记录（部分失败不隐藏）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveredFile {
    pub file: String,
    pub parse_status: String,
    pub error_count: usize,
    pub missing_count: usize,
    pub error_ranges: Vec<crate::extractors::ParseErrorRange>,
}

/// 调用统计（不改变"无依据不产边"的结论，只给可复核计数）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CallStats {
    pub c_calls_total: usize,
    pub c_calls_resolved: usize,
    pub messages_total: usize,
    pub messages_resolved: usize,
    pub messages_ambiguous: usize,
    pub calls_without_edge: usize,
}

/// 未产 CALLS 边的调用记录。
///
/// stop-line 配套：preflight §6 要求"未解析消息保留 selector、receiver、reason
/// （且不产 CALLS 边）"。CALLS 边只表达有依据的调用，未解析/歧义/端点缺失的
/// 调用必须在这里保留证据，不能只计数或只写日志。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnresolvedCall {
    /// 相对路径。
    pub file: String,
    /// `objc-message` / `c-function`。
    pub call_kind: String,
    /// 消息 selector（C 调用为 None）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selector: Option<String>,
    /// 消息 selector 分段。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub selector_parts: Vec<String>,
    /// C 调用的 callee 原文（消息为 None）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub callee_name: Option<String>,
    /// 消息 receiver 原文。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub receiver_text: Option<String>,
    /// 消息 receiver 种类（self/super/class/variable/expression/unknown）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub receiver_kind: Option<String>,
    /// 外层容器（类 / protocol / 类扩展）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub container_owner: Option<String>,
    /// 实参个数（消息为冒号数；C 调用为参数列表实参个数）。
    pub argument_count: usize,
    /// 记录本身的解析结论：`unresolved` / `ambiguous`（端点缺失时可能为 `resolved`）。
    pub resolution: String,
    /// 语义原因：`unresolved-receiver` / `unknown-class` / `ambiguous-selector` /
    /// `selector-not-found` / `call-target-unresolved` / `function-pointer` 等。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// 命中的解析依据（未解析时通常为空）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolution_rule: Option<String>,
    /// 未产边的结构性原因：`no-target-symbol` / `missing-source-symbol` /
    /// `endpoint-symbol-missing`。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub drop_reason: Option<String>,
    pub line: usize,
    pub column: usize,
}

impl UnresolvedCall {
    /// 报告/诊断共用的身份键：`selector` 或 `calleeName`。
    pub fn call_name(&self) -> &str {
        self.selector
            .as_deref()
            .or(self.callee_name.as_deref())
            .unwrap_or("")
    }
}

/// 分析报告（字段名与 preflight 契约一致）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjcAnalysisReport {
    pub language: String,
    pub schema_version: String,
    pub discovered_files: usize,
    pub parsed_files: usize,
    pub analyzed_files: usize,
    pub failed_files: Vec<FailedFile>,
    pub skipped_files: Vec<ObjcSkippedFile>,
    pub parse_health: ParseHealthSummary,
    pub recovered_files: Vec<RecoveredFile>,
    /// 任一文件 non-clean 或任何失败 => false；空结果只能是
    /// `no_matches_incomplete_analysis`。
    pub complete: bool,
    /// 非完整分析且无符号时的结论码：`no_matches_incomplete_analysis`。
    pub no_matches_reason: Option<String>,
    /// `.mm`-only 等 unsupported 结论：`objective-cpp-unsupported`。
    pub unsupported_reason: Option<String>,
    /// 头文件声明符号 ID（apiSurfaceEvidence 的独立证据，不影响 visibility）。
    pub header_declared_symbols: Vec<String>,
    /// 项目相关头文件归属（ownerSources + ownershipEvidence）。
    pub headers: Vec<ObjcHeaderOwnership>,
    pub call_stats: CallStats,
    /// 未产 CALLS 边的调用（未解析 / 歧义 / 端点缺失）：保留 selector/receiver/reason。
    pub unresolved_calls: Vec<UnresolvedCall>,
}

impl ObjcAnalysisReport {
    /// 语言能力结论：unsupported 时附原因，绝不返回"空集冒充没有"。
    pub fn capability(&self) -> ObjcCapability {
        match &self.unsupported_reason {
            Some(reason) => ObjcCapability {
                language: "objc".to_string(),
                status: "unsupported".to_string(),
                reason: Some(reason.clone()),
            },
            None => ObjcCapability {
                language: "objc".to_string(),
                status: "supported".to_string(),
                reason: None,
            },
        }
    }
}

/// 语言能力声明。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjcCapability {
    pub language: String,
    /// `supported` / `unsupported`。
    pub status: String,
    /// `feature-disabled` / `objective-cpp-unsupported`。
    pub reason: Option<String>,
}

// ---------------------------------------------------------------------------
// Build inputs
// ---------------------------------------------------------------------------

/// 单文件提取数据（graph 构建输入）。
#[derive(Debug, Clone, Default)]
pub struct FileExtraction {
    pub file: String,
    pub symbols: Vec<ObjcSymbol>,
    pub includes: Vec<ObjcImport>,
    pub messages: Vec<ObjcMessage>,
    pub c_calls: Vec<ObjcCCall>,
    pub health: FileParseHealth,
    pub type_hints: TypeHints,
    /// 读取或解析失败时的原因（stage, reason）。
    pub failure: Option<(String, String)>,
    /// 是否成功解析（tree-sitter 产出树）。
    pub parsed: bool,
}

/// Graph 构建结果。
#[derive(Debug, Clone)]
pub struct BuiltGraph {
    pub graph: ObjcGraphOutput,
    pub report: ObjcAnalysisReport,
    pub symbols_by_file: BTreeMap<String, Vec<ObjcSymbol>>,
    pub messages_by_file: BTreeMap<String, Vec<ObjcMessage>>,
    pub c_calls_by_file: BTreeMap<String, Vec<ObjcCCall>>,
    pub type_hints_by_file: BTreeMap<String, TypeHints>,
}

/// 构建 graph + 报告。
///
/// `files`：已排序的分析文件（`.m` + 项目相关 `.h`）；`headers`：头文件归属；
/// `unresolved_imports`：无法解析的项目内 import（只进 diagnostics）。
pub fn build_objc_graph(
    project: &ObjcProject,
    headers: &[ObjcHeaderOwnership],
    unresolved_imports: &[ObjcUnresolvedImport],
    files: &[FileExtraction],
) -> BuiltGraph {
    let mut nodes: Vec<ObjcGraphNode> = Vec::new();
    let mut edges: Vec<ObjcGraphEdge> = Vec::new();
    let mut diagnostics: Vec<serde_json::Value> = Vec::new();

    // 1. Repository 节点
    let repo_id = "repo:root".to_string();
    let root_name = project
        .root
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("root")
        .to_string();
    nodes.push(ObjcGraphNode {
        id: repo_id.clone(),
        kind: ObjcNodeKind::Repository,
        label: root_name,
        properties: serde_json::json!({
            "language": "objc",
            "projectKind": "plain",
        }),
    });

    // 2. 文件节点（.m 源文件 + 项目相关 .h 头文件）
    let header_by_rel: BTreeMap<&str, &ObjcHeaderOwnership> = headers
        .iter()
        .map(|header| (header.relative_path.as_str(), header))
        .collect();
    let mut file_ids: BTreeSet<String> = BTreeSet::new();
    for file in files {
        let is_header = is_header_path(&file.file);
        let file_id = format!("file:{}", file.file);
        let mut properties = serde_json::json!({
            "path": file.file,
            "language": "objc",
            "parseStatus": file.health.parse_status.as_str(),
            "errorCount": file.health.error_count,
            "missingCount": file.health.missing_count,
        });
        if is_header {
            if let Some(header) = header_by_rel.get(file.file.as_str()) {
                properties["ownerSources"] = serde_json::json!(header.owner_sources);
                properties["ownershipEvidence"] = serde_json::to_value(&header.ownership_evidence)
                    .unwrap_or(serde_json::Value::Null);
            }
        }
        nodes.push(ObjcGraphNode {
            id: file_id.clone(),
            kind: if is_header {
                ObjcNodeKind::HeaderFile
            } else {
                ObjcNodeKind::SourceFile
            },
            label: file.file.clone(),
            properties,
        });
        edges.push(ObjcGraphEdge {
            kind: ObjcEdgeKind::OwnsSource,
            source: Some(repo_id.clone()),
            target: file_id.clone(),
            properties: None,
        });
        file_ids.insert(file_id);
    }

    // 3. 符号节点 + DEFINES 边
    let mut symbol_ids: BTreeSet<String> = BTreeSet::new();
    let symbols_by_file: BTreeMap<String, Vec<ObjcSymbol>> = files
        .iter()
        .filter(|file| !file.symbols.is_empty())
        .map(|file| (file.file.clone(), file.symbols.clone()))
        .collect();

    for (file, symbols) in &symbols_by_file {
        let file_id = format!("file:{file}");
        if !file_ids.contains(&file_id) {
            continue;
        }
        for symbol in symbols {
            let mut properties = serde_json::json!({
                "language": "objc",
                "kind": symbol.kind.as_str(),
                "declarationKind": symbol.declaration_kind.as_str(),
                "visibility": symbol.visibility.as_str(),
                "visibilitySource": symbol.visibility_source.as_str(),
                "lineStart": symbol.line_start,
                "lineEnd": symbol.line_end,
                "column": symbol.column,
                "file": symbol.file,
                "isClassMethod": symbol.is_class_method,
            });
            if let Some(owner) = &symbol.owner {
                properties["owner"] = serde_json::json!(owner);
            }
            if let Some(category) = &symbol.category {
                properties["category"] = serde_json::json!(category);
            }
            if let Some(selector) = &symbol.selector {
                properties["selector"] = serde_json::json!(selector);
                properties["selectorParts"] = serde_json::json!(symbol.selector_parts);
            }
            if let Some(getter) = &symbol.property_getter {
                properties["getter"] = serde_json::json!(getter);
            }
            if let Some(setter) = &symbol.property_setter {
                properties["setter"] = serde_json::json!(setter);
            }
            if let Some(superclass) = &symbol.superclass {
                properties["superclass"] = serde_json::json!(superclass);
            }
            if let Some(type_text) = &symbol.type_text {
                properties["typeText"] = serde_json::json!(type_text);
            }
            if let Some(pair) = &symbol.paired_symbol_id {
                properties["pairedSymbolId"] = serde_json::json!(pair);
            }
            if symbol.ambiguous {
                properties["ambiguous"] = serde_json::json!(true);
            }
            if let Some(evidence) = symbol.api_surface_evidence {
                properties["apiSurfaceEvidence"] = serde_json::json!(evidence.as_str());
            }
            if symbol.kind == ObjcSymbolKind::Function {
                properties["isStatic"] = serde_json::json!(symbol.is_static);
                properties["parameterCount"] = serde_json::json!(symbol.parameter_count);
                if let Some(return_type) = &symbol.return_type {
                    properties["returnType"] = serde_json::json!(return_type);
                }
            }

            nodes.push(ObjcGraphNode {
                id: symbol.id.clone(),
                kind: ObjcNodeKind::Symbol,
                label: symbol.node_label(),
                properties,
            });
            edges.push(ObjcGraphEdge {
                kind: ObjcEdgeKind::Defines,
                source: Some(file_id.clone()),
                target: symbol.id.clone(),
                properties: None,
            });
            symbol_ids.insert(symbol.id.clone());
        }
    }

    // 4. INCLUDES 边（.m -> 项目相关 .h；target 必须是已建头文件节点）
    // 同一条 import 只产一条边；(source,target) 去重，重复 import 不重复计数。
    let mut include_pairs: BTreeSet<(String, String)> = BTreeSet::new();
    for file in files {
        let source_id = format!("file:{}", file.file);
        if !file_ids.contains(&source_id) {
            continue;
        }
        for import in &file.includes {
            let Some(header) = headers.iter().find(|header| {
                header.owner_sources.iter().any(|owner| owner == &file.file)
                    && header.ownership_evidence.iter().any(|evidence| {
                        evidence.source_file == file.file
                            && evidence.line == import.line
                            && evidence.imported_path == import.path
                    })
            }) else {
                continue;
            };
            let target_id = format!("file:{}", header.relative_path);
            if !file_ids.contains(&target_id) {
                continue;
            }
            if !include_pairs.insert((source_id.clone(), target_id.clone())) {
                continue;
            }
            edges.push(ObjcGraphEdge {
                kind: ObjcEdgeKind::Includes,
                source: Some(source_id.clone()),
                target: target_id,
                properties: Some(serde_json::json!({
                    "reason": "project-header",
                    "line": import.line,
                    "directive": import.directive,
                })),
            });
        }
    }

    // 5. CALLS 边：C 直接调用 + Objective-C 消息
    // 按 (source, target) 聚合去重（保留最高置信度属性及全部调用行号与次数），保证 duplicate_edges == 0。
    // 未产边的调用不得被丢弃：保留到 `unresolvedCalls` 并逐条写诊断（preflight §6）。
    let mut call_stats = CallStats::default();
    let mut unresolved_calls: Vec<UnresolvedCall> = Vec::new();
    let mut resolved_calls: BTreeMap<(String, String), ObjcCallEdgeAgg> = BTreeMap::new();
    let mut messages_by_file: BTreeMap<String, Vec<ObjcMessage>> = BTreeMap::new();
    let mut c_calls_by_file: BTreeMap<String, Vec<ObjcCCall>> = BTreeMap::new();

    for file in files {
        for message in &file.messages {
            call_stats.messages_total += 1;
            if message.resolution == CallResolution::Resolved {
                call_stats.messages_resolved += 1;
            } else if message.resolution == CallResolution::Ambiguous {
                call_stats.messages_ambiguous += 1;
            }
            let emitted = emit_calls_edge(
                &mut resolved_calls,
                &symbol_ids,
                message.enclosing_symbol_id.as_deref(),
                message.target_symbol_id.as_deref(),
                message.line,
                message.confidence.unwrap_or(0.0),
                serde_json::json!({
                    "callKind": "objc-message",
                    "selector": message.selector,
                    "selectorParts": message.selector_parts,
                    "receiverText": message.receiver_text,
                    "receiverKind": message.receiver_kind.as_str(),
                    "containerOwner": message.container_owner,
                    "argumentCount": message.argument_count,
                    "line": message.line,
                    "column": message.column,
                    "confidence": message.confidence,
                    "resolution": message.resolution.as_str(),
                    "reason": message.reason,
                    "resolutionRule": message.resolution_rule,
                }),
                &mut call_stats,
            );
            if let CallEmit::Dropped(drop_reason) = emitted {
                let record = UnresolvedCall {
                    file: file.file.clone(),
                    call_kind: "objc-message".to_string(),
                    selector: Some(message.selector.clone()),
                    selector_parts: message.selector_parts.clone(),
                    callee_name: None,
                    receiver_text: Some(message.receiver_text.clone()),
                    receiver_kind: Some(message.receiver_kind.as_str().to_string()),
                    container_owner: message.container_owner.clone(),
                    argument_count: message.argument_count,
                    resolution: message.resolution.as_str().to_string(),
                    reason: message
                        .reason
                        .clone()
                        .or_else(|| Some(drop_reason.to_string())),
                    resolution_rule: message.resolution_rule.clone(),
                    drop_reason: Some(drop_reason.to_string()),
                    line: message.line,
                    column: message.column,
                };
                diagnostics.push(unresolved_call_diagnostic(&record));
                unresolved_calls.push(record);
            }
        }
        if !file.messages.is_empty() {
            messages_by_file.insert(file.file.clone(), file.messages.clone());
        }

        for call in &file.c_calls {
            call_stats.c_calls_total += 1;
            if call.resolution == CallResolution::Resolved {
                call_stats.c_calls_resolved += 1;
            }
            let emitted = emit_calls_edge(
                &mut resolved_calls,
                &symbol_ids,
                call.enclosing_symbol_id.as_deref(),
                call.target_symbol_id.as_deref(),
                call.line,
                call.confidence.unwrap_or(0.0),
                serde_json::json!({
                    "callKind": "c-function",
                    "calleeName": call.callee_name,
                    "argumentCount": call.argument_count,
                    "line": call.line,
                    "column": call.column,
                    "confidence": call.confidence,
                    "resolution": call.resolution.as_str(),
                    "reason": call.reason,
                    "resolutionRule": call.resolution_rule,
                }),
                &mut call_stats,
            );
            if let CallEmit::Dropped(drop_reason) = emitted {
                let record = UnresolvedCall {
                    file: file.file.clone(),
                    call_kind: "c-function".to_string(),
                    selector: None,
                    selector_parts: Vec::new(),
                    callee_name: Some(call.callee_name.clone()),
                    receiver_text: None,
                    receiver_kind: None,
                    container_owner: None,
                    argument_count: call.argument_count,
                    resolution: call.resolution.as_str().to_string(),
                    reason: call
                        .reason
                        .clone()
                        .or_else(|| Some(drop_reason.to_string())),
                    resolution_rule: call.resolution_rule.clone(),
                    drop_reason: Some(drop_reason.to_string()),
                    line: call.line,
                    column: call.column,
                };
                diagnostics.push(unresolved_call_diagnostic(&record));
                unresolved_calls.push(record);
            }
        }
        if !file.c_calls.is_empty() {
            c_calls_by_file.insert(file.file.clone(), file.c_calls.clone());
        }
    }

    for ((source, target), mut agg) in resolved_calls {
        agg.lines.sort_unstable();
        if let Some(object) = agg.properties.as_object_mut() {
            object.insert("language".to_string(), serde_json::json!("objc"));
            object.insert("callCount".to_string(), serde_json::json!(agg.call_count));
            object.insert("lines".to_string(), serde_json::json!(agg.lines));
        }
        edges.push(ObjcGraphEdge {
            kind: ObjcEdgeKind::Calls,
            source: Some(source),
            target,
            properties: Some(agg.properties),
        });
    }

    // 稳定顺序：文件 -> 行 -> 列 -> 调用种类 -> 名字（同一行可有嵌套消息）。
    unresolved_calls.sort_by(|a, b| {
        (&a.file, a.line, a.column, &a.call_kind, a.call_name()).cmp(&(
            &b.file,
            b.line,
            b.column,
            &b.call_kind,
            b.call_name(),
        ))
    });

    // 6. 诊断：解析错误（含宏相关）、未解析 import、unsupported 文件
    let mut parse_health = ParseHealthSummary::default();
    let mut recovered_files: Vec<RecoveredFile> = Vec::new();
    let mut failed_files: Vec<FailedFile> = Vec::new();

    // 发现阶段错误（不可读目录 / 目录项失败）必须进入统一完整性报告
    // （Review5 R2，与 Cangjie `failedFiles[stage=discovery]` 契约一致）：
    // 非空时 complete=false，空结果结论只能是 no_matches_incomplete_analysis。
    for error in &project.discovery_errors {
        failed_files.push(FailedFile {
            file: error.path.clone(),
            stage: "discovery".to_string(),
            reason: error.reason.clone(),
        });
        diagnostics.push(serde_json::json!({
            "kind": "discovery-error",
            "file": error.path,
            "reason": error.reason,
        }));
    }

    // Review6 S3：根外 symlink 排除是边界决策（不是失败），进诊断不降 complete。
    for exclusion in &project.excluded_symlinks {
        diagnostics.push(serde_json::json!({
            "kind": exclusion.reason,
            "file": exclusion.link,
            "target": exclusion.target,
        }));
    }
    failed_files.sort_by(|a, b| (&a.file, &a.stage).cmp(&(&b.file, &b.stage)));
    failed_files.dedup_by(|a, b| a.file == b.file && a.stage == b.stage);

    for file in files {
        match file.health.parse_status {
            ParseStatus::Clean => parse_health.clean += 1,
            ParseStatus::Recovered => parse_health.recovered += 1,
            ParseStatus::Failed => parse_health.failed += 1,
        }
        parse_health.error_count += file.health.error_count;
        parse_health.missing_count += file.health.missing_count;

        if let Some((stage, reason)) = &file.failure {
            failed_files.push(FailedFile {
                file: file.file.clone(),
                stage: stage.clone(),
                reason: reason.clone(),
            });
            continue;
        }

        if file.health.parse_status != ParseStatus::Clean {
            recovered_files.push(RecoveredFile {
                file: file.file.clone(),
                parse_status: file.health.parse_status.as_str().to_string(),
                error_count: file.health.error_count,
                missing_count: file.health.missing_count,
                error_ranges: file.health.error_ranges.clone(),
            });
        }
        if file.health.parse_status == ParseStatus::Failed {
            failed_files.push(FailedFile {
                file: file.file.clone(),
                stage: "parse".to_string(),
                reason: "no-recognizable-declaration".to_string(),
            });
        }

        for range in &file.health.error_ranges {
            diagnostics.push(serde_json::json!({
                "kind": "parse-error",
                "file": file.file,
                "nodeKind": range.kind,
                "reason": range.reason,
                "lineStart": range.line_start,
                "lineEnd": range.line_end,
                "columnStart": range.column_start,
                "columnEnd": range.column_end,
                "macroNames": range.macro_names,
            }));
        }
    }

    for unresolved in unresolved_imports {
        diagnostics.push(serde_json::json!({
            "kind": unresolved.reason,
            "file": unresolved.source_file,
            "line": unresolved.line,
            "column": unresolved.column,
            "includePath": unresolved.imported_path,
        }));
    }

    let skipped_files = project.skipped_files();
    for skipped in &skipped_files {
        diagnostics.push(serde_json::json!({
            "kind": "unsupported-file",
            "reason": skipped.reason,
            "file": skipped.file,
        }));
    }

    let unsupported_reason = project
        .objective_cpp_only_reason()
        .map(|reason| reason.to_string());

    let discovered_files = files.len();
    let parsed_files = files.iter().filter(|file| file.parsed).count();
    let analyzed_files = files
        .iter()
        .filter(|file| file.parsed && file.failure.is_none())
        .count();
    // 覆盖率如实：失败/恢复/unsupported/skipped 任一存在都不得声称 complete
    // （`.mm` 与其它 skipped 文件会同时出现在 skippedFiles 与 diagnostics 中）。
    let complete = failed_files.is_empty()
        && recovered_files.is_empty()
        && unsupported_reason.is_none()
        && skipped_files.is_empty();

    let header_declared_symbols = crate::extractors::symbol::header_declared_symbol_ids(
        &symbols_by_file
            .values()
            .flat_map(|symbols| symbols.iter().cloned())
            .collect::<Vec<_>>(),
    );

    let symbol_count: usize = symbols_by_file.values().map(|symbols| symbols.len()).sum();
    // 空结果结论：只有"分析不完整"时才给 no_matches_incomplete_analysis；
    // unsupported（如 .mm-only）由 capability/unsupportedReason 单独表达。
    let no_matches_reason = if !complete && symbol_count == 0 && unsupported_reason.is_none() {
        Some("no_matches_incomplete_analysis".to_string())
    } else {
        None
    };

    let report = ObjcAnalysisReport {
        language: "objc".to_string(),
        schema_version: SCHEMA_VERSION.to_string(),
        discovered_files,
        parsed_files,
        analyzed_files,
        failed_files,
        skipped_files,
        parse_health,
        recovered_files,
        complete,
        no_matches_reason,
        unsupported_reason,
        header_declared_symbols,
        headers: headers.to_vec(),
        call_stats,
        unresolved_calls,
    };

    let type_hints_by_file = files
        .iter()
        .filter(|file| {
            !file.type_hints.bindings.is_empty() || !file.type_hints.function_pointers.is_empty()
        })
        .map(|file| (file.file.clone(), file.type_hints.clone()))
        .collect();

    BuiltGraph {
        graph: ObjcGraphOutput {
            schema_version: SCHEMA_VERSION.to_string(),
            language: "objc".to_string(),
            nodes,
            edges,
            diagnostics,
        },
        report,
        symbols_by_file,
        messages_by_file,
        c_calls_by_file,
        type_hints_by_file,
    }
}

/// CALLS 边聚合桶：按 `(source, target)` 唯一发射，保留全部调用行号与次数。
struct ObjcCallEdgeAgg {
    first_line: usize,
    lines: Vec<usize>,
    call_count: usize,
    confidence: f64,
    properties: serde_json::Value,
}

/// CALLS 发射结果。
enum CallEmit {
    Emitted,
    /// 未产边，附带结构性原因（语义原因由调用记录自身的 `reason` 表达）。
    Dropped(&'static str),
}

/// 聚合 CALLS 边；端点缺失则不产边（绝不产悬空边），由调用方登记 `unresolvedCalls`。
#[allow(clippy::too_many_arguments)]
fn emit_calls_edge(
    resolved_calls: &mut BTreeMap<(String, String), ObjcCallEdgeAgg>,
    symbol_ids: &BTreeSet<String>,
    source: Option<&str>,
    target: Option<&str>,
    line: usize,
    confidence: f64,
    properties: serde_json::Value,
    stats: &mut CallStats,
) -> CallEmit {
    let Some(source) = source else {
        stats.calls_without_edge += 1;
        return CallEmit::Dropped("missing-source-symbol");
    };
    let Some(target) = target else {
        stats.calls_without_edge += 1;
        return CallEmit::Dropped("no-target-symbol");
    };
    if !symbol_ids.contains(source) || !symbol_ids.contains(target) {
        stats.calls_without_edge += 1;
        return CallEmit::Dropped("endpoint-symbol-missing");
    }

    let key = (source.to_string(), target.to_string());
    match resolved_calls.get_mut(&key) {
        Some(agg) => {
            agg.call_count += 1;
            if !agg.lines.contains(&line) {
                agg.lines.push(line);
            }
            // 优先保留置信度更高的调用点属性；同置信度下保留最早行号的属性。
            if confidence > agg.confidence
                || (confidence == agg.confidence && line < agg.first_line)
            {
                agg.confidence = confidence;
                agg.first_line = line;
                agg.properties = properties;
            }
        }
        None => {
            resolved_calls.insert(
                key,
                ObjcCallEdgeAgg {
                    first_line: line,
                    lines: vec![line],
                    call_count: 1,
                    confidence,
                    properties,
                },
            );
        }
    }
    CallEmit::Emitted
}

/// 每条未产边的调用都写一条诊断，避免"只计数、不可复核"。
fn unresolved_call_diagnostic(record: &UnresolvedCall) -> serde_json::Value {
    serde_json::json!({
        "kind": "call-without-endpoint",
        "callKind": record.call_kind,
        "file": record.file,
        "line": record.line,
        "column": record.column,
        "selector": record.selector,
        "selectorParts": record.selector_parts,
        "calleeName": record.callee_name,
        "receiverText": record.receiver_text,
        "receiverKind": record.receiver_kind,
        "containerOwner": record.container_owner,
        "argumentCount": record.argument_count,
        "resolution": record.resolution,
        "reason": record.reason,
        "resolutionRule": record.resolution_rule,
        "dropReason": record.drop_reason,
    })
}

/// 文件相对路径是否为头文件。/// 文件相对路径是否为头文件。
fn is_header_path(file: &str) -> bool {
    file.rsplit_once('.')
        .map(|(_, extension)| extension == "h")
        .unwrap_or(false)
}
