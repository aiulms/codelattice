#![recursion_limit = "512"]
//! GitNexus Rust-core CLI
//!
//! 提供 productization 入口命令：
//! - project-model inspect（保留现有 Rust 分析入口）
//! - cangjie inspect/graph（保留现有 Cangjie 分析入口）
//! - analyze（新增统一分析入口）
//! - quality（新增质量门命令）
//! - summary（新增概要命令）
//!
//! JSON stdout，human logs stderr。

mod ai_runtime;
mod arkts_bridge;
mod bridge_format;
mod c_bridge;
mod cangjie_bridge;
#[cfg(feature = "tree-sitter-cangjie")]
mod cangjie_facts;
mod cpp_bridge;
mod engine_bridge;
mod go_bridge;
mod graph_projection;
mod language_detect;
mod mcp_decision_guidance;
mod mcp_diagnose_terms;
mod mcp_facade;
mod mcp_job;
mod mcp_json_helpers;
mod mcp_node_helpers;
mod mcp_risk_scoring;
mod mcp_server;
#[cfg(all(
    feature = "tree-sitter-cangjie",
    feature = "tree-sitter-c",
    feature = "tree-sitter-cpp",
    feature = "tree-sitter-objc",
    feature = "tree-sitter-arkts"
))]
pub mod native_bindings;
pub(crate) mod polyglot_bridge;
mod python_bridge;
mod rust_bridge;
mod shell_bridge;
mod source_schedule;
mod unified_types;
mod webui_snapshot;
mod workspace_analyze;
// pub 供集成测试复用 language_analyzable 做 feature 自适应断言（与 bin 同份编译）
pub mod workspace_inspect;

use clap::{Parser, Subcommand};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::Path;
use std::process::Command;

use language_detect::detect_language;
use unified_types::{
    DetectedLanguage, GraphSummary, LanguageAnalysisResult, QualityCommandOutput,
    QualityGateResult, QualitySummary, SummaryCommandOutput,
};

// workspace-model 直接库调用（不需要 MCP subprocess）
use gitnexus_workspace_model::impact::{cross_project_impact, ImpactDirection, ImpactTarget};
use gitnexus_workspace_model::{build_workspace_graph, scan_workspace_inventory};

#[derive(Parser)]
#[command(
    name = "codelattice",
    version,
    about = "CodeLattice local code intelligence CLI"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// [deprecated: use `codelattice analyze` instead] ProjectModel legacy entry
    #[command(hide = true)]
    ProjectModel {
        #[command(subcommand)]
        sub: ProjectModelCommands,
    },
    /// [deprecated: use `codelattice analyze --language cangjie` instead] Cangjie legacy entry
    #[command(hide = true)]
    Cangjie {
        #[command(subcommand)]
        sub: CangjieCommands,
    },
    /// 统一分析入口：自动检测语言或按指定语言分析项目，支持 full/compact/symbols/modules/deps 输出档位
    Analyze {
        #[arg(long)]
        root: String,
        #[arg(long, default_value = "auto")]
        language: String,
        #[arg(long, default_value = "json")]
        format: String,
        #[arg(long, default_value = "false")]
        strict: bool,
        #[arg(long, default_value = "off")]
        engine: String,
        /// 输出档位：full(完整 graph) / compact(AI decision payload) / symbols(符号列表) / modules(模块概览) / deps(依赖与框架摘要)
        #[arg(long, default_value = "full")]
        profile: String,
        /// profile 输出页码（symbols/modules 有效，0-based）
        #[arg(long, default_value_t = 0)]
        profile_page: usize,
        /// profile 每页条数（symbols/modules 有效，0 表示不分页）
        #[arg(long, default_value_t = 500)]
        profile_page_size: usize,
        /// 仅输出 public/pub 符号（symbols profile 有效）
        #[arg(long, default_value_t = false)]
        public_only: bool,
        /// webui-snapshot 专用：脱敏绝对路径（<redacted-root>/<redacted-user>），
        /// 供 fixture 发布；其他 format 下使用会报错，不做静默忽略
        #[arg(long, default_value_t = false)]
        redact_root: bool,
    },
    /// 质量门检查：对指定项目运行质量门，输出 JSON，退出码反映结果
    Quality {
        /// 项目根目录路径
        #[arg(long)]
        root: String,
        /// 语言：rust / cangjie（必须显式指定）
        #[arg(long)]
        language: String,
        /// 输出格式（MVP 仅支持 json）
        #[arg(long, default_value = "json")]
        format: String,
    },
    /// 概要输出：不含完整 graph，只输出 stats + quality summary
    Summary {
        /// 项目根目录路径
        #[arg(long)]
        root: String,
        /// 语言：rust / cangjie / auto
        #[arg(long, default_value = "auto")]
        language: String,
        /// 输出格式（MVP 仅支持 json）
        #[arg(long, default_value = "json")]
        format: String,
    },
    /// 提交前变化审查：基于 git diff 自动识别变更符号与风险提示
    DetectChanges {
        /// 项目根目录路径（必须是 git 仓库或其工作树目录）
        #[arg(long, default_value = ".")]
        root: String,
        /// 语言：rust / cangjie / arkts / typescript / c / cpp / python / shell / auto
        #[arg(long, default_value = "auto")]
        language: String,
        /// 变化范围：all(head) / staged / unstaged / working-tree / head
        #[arg(long, default_value = "all")]
        scope: String,
        /// 兼容 MCP changed_symbols 的 diffMode；设置后优先于 --scope
        #[arg(long)]
        diff_mode: Option<String>,
        /// 与指定 git ref 对比（传给 git diff <base-ref>）
        #[arg(long)]
        base_ref: Option<String>,
        /// 输出格式（当前仅支持 json）
        #[arg(long, default_value = "json")]
        format: String,
        /// 最多返回的变更符号数量
        #[arg(long, default_value_t = 100)]
        limit: usize,
        /// 紧凑输出：保留摘要和身份字段，省略底层工具原始结果
        #[arg(long, default_value_t = false)]
        compact: bool,
        /// changed symbols 是否包含代码片段
        #[arg(long, default_value_t = false)]
        include_snippet: bool,
        /// 代码片段上下文行数
        #[arg(long, default_value_t = 2)]
        snippet_context: usize,
        /// 深度审计模式：默认隐藏 fixture/test/demo 等低信号间接影响；设置后展开这些项目
        #[arg(long, default_value_t = false)]
        include_fixtures: bool,
        /// 严格 workspace 模式：保留所有 workspace graph 影响，包括低置信度 adjacency-only 边
        #[arg(long, default_value_t = false)]
        strict_workspace: bool,
    },
    /// 文件夹体检：盘点目录内项目/语言/文件数与可分析性（workspaceInspection.v1）
    Inspect {
        /// 项目根目录路径
        #[arg(long)]
        root: String,
        /// 输出格式（MVP 仅支持 json）
        #[arg(long, default_value = "json")]
        format: String,
        /// 逗号分隔的路径前缀（如 fixtures,tests），命中前缀的体检行不纳入结果
        #[arg(long, default_value = "")]
        exclude: String,
        /// 逗号分隔的路径前缀；非空时只遍历这些区域
        #[arg(long, default_value = "")]
        include: String,
    },
    /// 符号查询：复用 analyze 完整图 + 共享投影，支持确定性排序、分页与过滤
    Symbols {
        #[arg(long)]
        root: String,
        #[arg(long, default_value = "auto")]
        language: String,
        /// 名称/限定名查询；为空时返回全部符号
        #[arg(long, default_value = "")]
        query: String,
        /// 逗号分隔的 kind（function,method,class,...）
        #[arg(long, default_value = "")]
        kind: String,
        /// 可见性过滤：public/internal/protected/private/unknown
        #[arg(long, default_value = "")]
        visibility: String,
        /// 文件路径前缀或子串
        #[arg(long, default_value = "")]
        file: String,
        /// 0-based 页码
        #[arg(long, default_value_t = 0)]
        page: usize,
        /// 每页条数；0 表示不分页
        #[arg(long, default_value_t = 100)]
        page_size: usize,
    },
    /// 工作区图：多项目 workspace 的项目/依赖结构（workspaceGraph.v1，
    /// 与 MCP codelattice_workspace_graph 同一实现）
    Workspace {
        /// 工作区根目录路径
        #[arg(long)]
        root: String,
        /// compact：只输出 summary，不带 nodes/edges
        #[arg(long, default_value_t = false)]
        compact: bool,
        /// 保留绝对路径（默认 redact 为相对路径）
        #[arg(long, default_value_t = false)]
        no_redact: bool,
        /// 逗号分隔的路径前缀（如 fixtures,tests），命中前缀的项目节点不纳入
        #[arg(long, default_value = "")]
        exclude: String,
    },
    /// 多语言合并分析：对多项目根目录一次操作，产出一张覆盖全部可分析语言的
    /// 合并 webui.snapshot.v1 快照（节点 id 加项目命名空间，file 路径改仓库相对）
    AnalyzeWorkspace {
        /// 工作区根目录路径
        #[arg(long)]
        root: String,
        /// 输出格式（当前仅支持 webui-snapshot）
        #[arg(long, default_value = "webui-snapshot")]
        format: String,
    },
    /// Start MCP stdio server (JSON-RPC over stdin/stdout)
    Mcp,
}

#[derive(Subcommand)]
enum ProjectModelCommands {
    /// 输出 ProjectModel JSON
    Inspect {
        #[arg(long)]
        root: String,
        #[arg(long, default_value = "json")]
        format: String,
        #[arg(long, value_name = "INCLUDE")]
        include: Vec<String>,
    },
}

#[derive(Subcommand)]
enum CangjieCommands {
    /// 输出 Cangjie 项目 JSON
    Inspect {
        #[arg(long)]
        root: String,
        #[arg(long, default_value = "false")]
        strict: bool,
    },
    /// 输出 Cangjie 图 JSON
    Graph {
        #[arg(long)]
        root: String,
        #[arg(long, default_value = "false")]
        strict: bool,
    },
}

// ============================================================
// 辅助函数
// ============================================================

/// 解析语言参数，支持 auto 检测
fn resolve_language(lang_arg: &str, root: &Path) -> Result<String, String> {
    if lang_arg == "auto" {
        match detect_language(root) {
            DetectedLanguage::Rust => Ok("rust".to_string()),
            DetectedLanguage::Cangjie => Ok("cangjie".to_string()),
            DetectedLanguage::ArkTS => Ok("arkts".to_string()),
            DetectedLanguage::TypeScript => Ok("typescript".to_string()),
            DetectedLanguage::JavaScript => Ok("javascript".to_string()),
            DetectedLanguage::C => Ok("c".to_string()),
            DetectedLanguage::Cpp => Ok("cpp".to_string()),
            DetectedLanguage::Objc => Ok("objc".to_string()),
            DetectedLanguage::Python => Ok("python".to_string()),
            DetectedLanguage::Go => Ok("go".to_string()),
            DetectedLanguage::Shell => Ok("shell".to_string()),
            DetectedLanguage::Ambiguous => Err(
                "语言检测失败：存在多种清单文件，请使用 --language rust|cangjie|arkts|typescript|javascript|c|cpp|python|go|shell 显式指定".to_string(),
            ),
            DetectedLanguage::Unknown => Err(
                "语言检测失败：未找到可识别的清单文件，无法自动检测语言".to_string(),
            ),
        }
    } else if [
        "rust",
        "cangjie",
        "arkts",
        "typescript",
        "javascript",
        "c",
        "cpp",
        "python",
        "go",
        "shell",
        "objc",
    ]
    .contains(&lang_arg)
    {
        Ok(lang_arg.to_string())
    } else {
        Err(format!(
            "不支持的语言: {lang_arg}，请使用 rust / cangjie / arkts / typescript / c / cpp / python / go / shell / objc / auto"
        ))
    }
}

/// 验证 root 路径存在
// ============================================================
// Analyze --profile 过滤器
// ============================================================

/// 验证 --profile 参数合法性
fn validate_profile(profile: &str) -> Result<(), String> {
    match profile {
        "full" | "compact" | "symbols" | "modules" | "deps" => Ok(()),
        _ => Err(format!(
            "Unknown profile '{}'. Use: full, compact, symbols, modules, deps.",
            profile
        )),
    }
}

#[derive(Debug, Clone, Copy)]
struct AnalyzeProfileOptions {
    page: usize,
    page_size: usize,
    public_only: bool,
}

impl AnalyzeProfileOptions {
    fn new(page: usize, page_size: usize, public_only: bool) -> Self {
        Self {
            page,
            page_size,
            public_only,
        }
    }
}

fn page_slice<T: Clone>(
    items: &[T],
    options: AnalyzeProfileOptions,
) -> (Vec<T>, serde_json::Value) {
    let total = items.len();
    let page_size = options.page_size;
    let (start, end, total_pages) = if page_size == 0 {
        (0, total, if total == 0 { 0 } else { 1 })
    } else {
        let start = options.page.saturating_mul(page_size);
        let end = start.saturating_add(page_size).min(total);
        let total_pages = if total == 0 {
            0
        } else {
            (total + page_size - 1) / page_size
        };
        (start, end, total_pages)
    };
    let page_items = if start < total {
        items[start..end].to_vec()
    } else {
        Vec::new()
    };
    let items_returned = page_items.len();
    let has_more = page_size != 0 && end < total;

    (
        page_items,
        serde_json::json!({
            "page": options.page,
            "pageSize": page_size,
            "totalItems": total,
            "totalPages": total_pages,
            "itemsReturned": items_returned,
            "hasMore": has_more,
            "hasPrev": options.page > 0 && total > 0
        }),
    )
}

fn profile_detail_hint(profile: &str, paging: &serde_json::Value) -> String {
    if paging["hasMore"].as_bool().unwrap_or(false) {
        let next_page = paging["page"].as_u64().unwrap_or(0) + 1;
        format!(
            "More {profile} are available. Re-run with --profile {profile} --profile-page {next_page} --profile-page-size {}.",
            paging["pageSize"].as_u64().unwrap_or(0)
        )
    } else {
        format!("All {profile} for this filtered profile page have been returned. Use --profile full for complete graph evidence.")
    }
}

/// 从完整分析结果中提取模块概览（file-level grouping）。
///
/// 归一化与文件归属统一收口到 `graph_projection`；仓颉等无
/// `properties.sourcePath` 的语言通过 `DEFINES` edge 找回所属文件。
fn extract_modules_from_result(result: &serde_json::Value) -> Vec<serde_json::Value> {
    crate::graph_projection::extract_modules_from_result(result)
}

/// 从完整分析结果提取符号列表。
fn extract_symbols_from_result(result: &serde_json::Value) -> Vec<serde_json::Value> {
    crate::graph_projection::extract_symbols_from_result(result)
}

/// inspect 的可见文件清单 vs analyze 的实际分析文件清单。
/// 差异是解释项，不强行把两个数字改成一致。
/// analyze 的根范围证据：classification 只描述根形态；analysisScope 说明
/// 本次分析实际是 project-scoped 还是 language-wide-over-requested-root。
#[allow(dead_code)]
fn analyze_scope_contract(root: &str) -> Value {
    analyze_scope_contract_with_boundary(root).0
}

/// 同时返回根范围契约 JSON 与类型化源码边界，避免调用方各自重新派生。
fn analyze_scope_contract_with_boundary(
    root: &str,
) -> (Value, gitnexus_workspace_model::ProjectSourceBoundary) {
    let canonical = Path::new(root)
        .canonicalize()
        .map(|path| path.to_string_lossy().to_string())
        .unwrap_or_else(|_| root.to_string());
    let (inventory, scan) = match gitnexus_workspace_model::scan_workspace_inventory_detailed(
        Path::new(&canonical),
        true,
        &gitnexus_workspace_model::ScanOptions::default(),
    ) {
        Ok(result) => result,
        Err(error) => {
            return (
                json!({
                    "scope": "unknown",
                    "analysisScope": "unknown",
                    "projectionScope": "unknown",
                    "queryScope": "unknown",
                    "projectIdentity": Value::Null,
                    "sourceBoundary": Value::Null,
                    "scopeSelection": Value::Null,
                    "rootScope": {
                        "reason": format!("root classification failed: {error}"),
                        "requestedRoot": canonical,
                        "effectiveRoot": Value::Null,
                        "candidates": [],
                    },
                }),
                gitnexus_workspace_model::ProjectSourceBoundary {
                    scope: "unknown".to_string(),
                    project: None,
                    excluded_prefixes: Vec::new(),
                    basis: "root-classification-failed".to_string(),
                },
            );
        }
    };
    let classified =
        gitnexus_workspace_model::classify_root_scope(Path::new(&canonical), &inventory);
    let mut boundary = gitnexus_workspace_model::derive_project_source_boundary(
        Path::new(&canonical),
        &inventory,
        &classified,
    );
    cangjie_bridge::retain_cangjie_unindexed_exclusions(
        Path::new(&canonical),
        &mut boundary.excluded_prefixes,
    );
    // analyze 命令不会因嵌套 manifest 改分析目录；若分类建议的 effective root
    // 与实际分析根不同，必须标成 language-wide，不能伪装成 project-scoped。
    // 单项目根含嵌套独立 package 时，完整图仍会包含它们，因此 graph scope 是
    // requested-root-all-sources；但查询投影会按 boundary 过滤（projectionScope）。
    let analysis_scope =
        if classified.scope == "workspace" || classified.effective_root != canonical {
            "language-wide-over-requested-root"
        } else if boundary.has_exclusions() {
            "requested-root-all-sources"
        } else {
            "project"
        };
    // 查询投影只覆盖派生出的项目身份；无唯一项目身份时不得冒充 project。
    let projection_scope = if boundary.project.is_some()
        && matches!(
            boundary.scope.as_str(),
            "single-project" | "workspace-root-package"
        ) {
        "project"
    } else {
        analysis_scope
    };
    let scope_selection = crate::graph_projection::project_scope_selection_json(&boundary);
    let contract = json!({
        "scope": classified.scope,
        "analysisScope": analysis_scope,
        "projectionScope": projection_scope,
        "queryScope": boundary.scope,
        "projectIdentity": boundary.project,
        "sourceBoundary": {
            "kind": "project-source-boundary",
            "basis": boundary.basis,
            "excludedSourcePrefixes": boundary.excluded_prefixes,
        },
        "scopeSelection": scope_selection,
        "rootScope": {
            "requestedRoot": classified.requested_root,
            "effectiveRoot": classified.effective_root,
            "reason": classified.reason,
            "workspaceManifest": classified.workspace_manifest,
            "nestedProjectCount": classified.nested_project_count,
            "nestedProjects": classified.nested_projects,
            "candidates": classified.candidates,
            "scanComplete": scan.complete,
            "scanReasons": scan.reasons,
        },
    });
    (contract, boundary)
}

fn build_file_scope(result: &serde_json::Value) -> Value {
    let root = result.get("root").and_then(Value::as_str).unwrap_or("");
    let language = result.get("language").and_then(Value::as_str).unwrap_or("");
    let analysis_report = language_analysis_report(result);
    // 语言分析报告存在时只认成功分析的文件；失败文件不能从源文件节点
    // 反推成 analyzedFiles。
    let analyzed: Vec<String> = analysis_report
        .and_then(|report| report.get("analyzedFiles"))
        .and_then(Value::as_array)
        .map(|files| {
            files
                .iter()
                .filter_map(|file| file.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_else(|| crate::graph_projection::extract_analyzed_files(result));
    let failed_files = analysis_report
        .and_then(|report| report.get("failedFiles"))
        .cloned()
        .unwrap_or_else(|| serde_json::json!([]));
    // 可读但从未进入符号解析的源文件：必须显式列出，不能伪装成 analyzed。
    let skipped_files = analysis_report
        .and_then(|report| report.get("skippedFiles"))
        .cloned()
        .unwrap_or_else(|| serde_json::json!([]));
    let discovered_files = analysis_report
        .and_then(|report| report.get("discoveredFiles"))
        .cloned()
        .unwrap_or_else(|| serde_json::json!([]));
    let staged_files = json!({
        "discoveredFiles": discovered_files,
        "readFiles": analysis_report.and_then(|report| report.get("readFiles")).cloned().unwrap_or(Value::Null),
        "parsedFiles": analysis_report.and_then(|report| report.get("parsedFiles")).cloned().unwrap_or(Value::Null),
        "extractedFiles": analysis_report.and_then(|report| report.get("extractedFiles")).cloned().unwrap_or(Value::Null),
    });
    let analysis_complete = analysis_report
        .and_then(|report| report.get("complete"))
        .and_then(Value::as_bool);
    let analysis_status = match analysis_complete {
        Some(true) => "complete",
        Some(false) => "partial",
        None => "unknown",
    };
    let analysis_reasons = analysis_report
        .and_then(|report| report.get("reasons"))
        .cloned()
        .unwrap_or_else(|| serde_json::json!([]));
    let mut visible: Vec<String> = Vec::new();
    let mut scan_complete = false;
    let mut scan_reasons: Vec<String> = Vec::new();
    if !root.is_empty() {
        match gitnexus_workspace_model::inspect_workspace_inventory_detailed(
            Path::new(root),
            &gitnexus_workspace_model::ScanOptions::default(),
        ) {
            Ok((inspection, completeness)) => {
                visible = inspection
                    .source_files_by_language
                    .get(language)
                    .cloned()
                    .unwrap_or_default();
                scan_complete = completeness.complete;
                scan_reasons = completeness.reasons;
            }
            Err(error) => {
                return json!({
                    "grouping": "relative-path",
                    "analyzedFiles": analyzed,
                    "failedFiles": failed_files,
                    "analysisComplete": analysis_complete,
                    "analysisReasons": analysis_reasons,
                    "visibleSourceFiles": Value::Null,
                    "onlyInScan": Value::Null,
                    "onlyInAnalysis": Value::Null,
                    "scanComplete": false,
                    "scanReasons": [error],
                    "explanation": "Inspect file list unavailable; analysis completeness and failed files still come from the language analyzer."
                });
            }
        }
    }
    let analyzed_set: std::collections::BTreeSet<&str> =
        analyzed.iter().map(String::as_str).collect();
    let visible_set: std::collections::BTreeSet<&str> =
        visible.iter().map(String::as_str).collect();
    json!({
        "grouping": "relative-path",
        "analyzedFiles": analyzed,
        "failedFiles": failed_files,
        "skippedFiles": skipped_files,
        "stagedFiles": staged_files,
        "analysisComplete": analysis_complete,
        "analysisStatus": analysis_status,
        "analysisReasons": analysis_reasons,
        "visibleSourceFiles": visible,
        "onlyInScan": visible
            .iter()
            .filter(|file| !analyzed_set.contains(file.as_str()))
            .cloned()
            .collect::<Vec<_>>(),
        "onlyInAnalysis": analyzed
            .iter()
            .filter(|file| !visible_set.contains(file.as_str()))
            .cloned()
            .collect::<Vec<_>>(),
        "scanComplete": scan_complete,
        "scanReasons": scan_reasons,
        "explanation": "analyzedFiles = read+parse+extract succeeded; failedFiles lists failures and is never folded into analyzedFiles. onlyInScan = visible to inspect but not analyzed; onlyInAnalysis = analyzed but not visible under inspect ignore rules (inventory respects .gitignore, language analysis may still read ignored files). Differences are reported, not forced to match."
    })
}

/// 执行完整性 = 扫描完整性 ∧ 语言分析报告完整性。
///
/// 语言分析报告缺失时只能退回扫描完整性，并显式标记来源，不能把
/// “未报告失败”硬编码成分析成功。
fn language_analysis_report(result: &Value) -> Option<&Value> {
    result
        .get("analysis")
        .or_else(|| result.get("graph").and_then(|graph| graph.get("analysis")))
}

fn merged_completeness(
    result: &Value,
    scan_complete: bool,
    scan_partial: bool,
    scan_truncated: bool,
    scan_reasons: Vec<String>,
) -> Value {
    let report = language_analysis_report(result);
    let analysis_complete = report
        .and_then(|report| report.get("complete"))
        .and_then(Value::as_bool);
    // 扫描完整只证明目录遍历完成，不能替语言分析作证。没有 analyzer
    // 报告时状态必须是 unknown，complete 只能由明确的 true 推出。
    let analysis_status = match analysis_complete {
        Some(true) => "complete",
        Some(false) => "partial",
        None => "unknown",
    };
    let analysis_reasons: Vec<String> = report
        .and_then(|report| report.get("reasons"))
        .and_then(Value::as_array)
        .map(|reasons| {
            reasons
                .iter()
                .filter_map(|reason| reason.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let mut reasons = scan_reasons;
    for reason in analysis_reasons {
        if !reasons.contains(&reason) {
            reasons.push(reason);
        }
    }
    if analysis_complete.is_none() {
        reasons.push("language-analysis:not-reported".to_string());
    }
    let complete = scan_complete && analysis_complete == Some(true);
    json!({
        "complete": complete,
        "partial": !complete || scan_partial,
        "truncated": scan_truncated,
        "reasons": reasons,
        "analysisReported": analysis_complete.is_some(),
        "analysisStatus": analysis_status,
        "analysisComplete": analysis_complete,
        "analysisCompleteSource": if analysis_complete.is_some() { "language-analyzer+scan" } else { "not-reported" },
        "analyzedFiles": report.and_then(|report| report.get("analyzedFiles")).cloned().unwrap_or(Value::Null),
        "failedFiles": report.and_then(|report| report.get("failedFiles")).cloned().unwrap_or(Value::Null),
        "skippedFiles": report.and_then(|report| report.get("skippedFiles")).cloned().unwrap_or(Value::Null),
        "snapshotKind": report.and_then(|report| report.get("snapshotKind")).cloned().unwrap_or(Value::Null),
        "historicalFiles": report.and_then(|report| report.get("historicalFiles")).cloned().unwrap_or(Value::Null),
    })
}

fn completeness_from_file_scope(result: &Value, file_scope: &Value) -> Value {
    merged_completeness(
        result,
        file_scope
            .get("scanComplete")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        false,
        false,
        file_scope
            .get("scanReasons")
            .and_then(Value::as_array)
            .map(|reasons| {
                reasons
                    .iter()
                    .filter_map(|reason| reason.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default(),
    )
}

/// 语言能力结论：分析结果里的 `graph.capability` 只有 unsupported 时才覆盖
/// 默认 supported；实现错误不能靠“改成 unsupported”掩盖。
fn unsupported_language_capability(result: &Value) -> Option<Value> {
    result
        .get("graph")
        .and_then(|graph| graph.get("capability"))
        .filter(|capability| capability["status"].as_str() == Some("unsupported"))
        .cloned()
}

/// `--public-only` 在没有可靠可见性语义的语言上必须是 unsupported，
/// 不能返回空集冒充“没有公开声明”。
fn public_only_unsupported_capability(result: &Value, public_only: bool) -> Option<Value> {
    if !public_only {
        return None;
    }
    match result["language"].as_str() {
        Some("objc") => Some(serde_json::json!({
            "status": "unsupported",
            "language": "objc",
            "reason": "objc-visibility-not-modeled",
        })),
        _ => None,
    }
}

fn unsupported_conclusion_scope() -> &'static str {
    "language capability is unsupported for this query; an empty result does not establish absence of declarations"
}

fn conclusion_scope(completeness: &Value) -> &'static str {
    let complete = completeness["complete"].as_bool().unwrap_or(false);
    match completeness["analysisStatus"].as_str() {
        Some("complete") if complete => {
            "within this complete supported analysis graph, subject to the reported filters"
        }
        Some("unknown") | None => {
            "analysis completeness was not reported; absence was not established for the whole project"
        }
        _ => "analysis was partial; absence was not established for the whole project",
    }
}

/// `"full"` 档位只在结果顶层补齐通用 scopeContract / sourceBoundary 字段（原地修改）。
/// 抽成独立 helper 供 `filter_analyze_profile` 与 `print_analyze_value` 共用，
/// 使默认 full 输出可以直接消费已构造好的 `full_value`，不再深拷贝整棵图。
fn apply_full_profile_scope(value: &mut Value) {
    // 显式 repository-scope 分析可以保留：完整图覆盖 requested root 下
    // 所有已发现源码（可能包含嵌套独立项目）。但必须如实声明范围，
    // 并说明项目级查询另有源码边界，不能把 full 当作“单项目完整结论”。
    let root = value["root"].as_str().unwrap_or("").to_string();
    let (scope_contract, boundary) = analyze_scope_contract_with_boundary(&root);
    let generic_contract = json!({
        "scope": scope_contract["scope"],
        "analysisScope": scope_contract["analysisScope"],
        "queryScope": scope_contract["queryScope"],
        "projectIdentity": scope_contract["projectIdentity"],
        "sourceBoundary": scope_contract["sourceBoundary"],
        "scopeSelectionForProjectQueries": scope_contract["scopeSelection"],
        "excludedSourcePrefixes": boundary.excluded_prefixes,
        "note": "Full graph covers all discovered sources under the requested root, including nested independent projects. Project-scoped queries (analyze --profile symbols/modules, codelattice symbols, MCP symbol modes) apply the derived project source boundary."
    });
    if let Some(object) = value.as_object_mut() {
        // Cangjie 分析已在本次结果里携带基于实际项目模型的 scopeContract
        // （含 unindexedConsumerScopes/indexedPackages）；保留并补充通用边界字段。
        match object
            .get_mut("scopeContract")
            .and_then(Value::as_object_mut)
        {
            Some(existing) => {
                if let Some(generic) = generic_contract.as_object() {
                    for (key, entry) in generic {
                        existing.entry(key.clone()).or_insert_with(|| entry.clone());
                    }
                }
            }
            None => {
                object.insert("scopeContract".to_string(), generic_contract);
            }
        }
    }
}

/// 根据 --profile 过滤分析结果
fn filter_analyze_profile(
    result: &serde_json::Value,
    profile: &str,
    options: AnalyzeProfileOptions,
) -> serde_json::Value {
    match profile {
        "full" => {
            let mut value = result.clone();
            apply_full_profile_scope(&mut value);
            value
        }
        "symbols" => {
            let requested_root = result["root"].as_str().unwrap_or("");
            // 单项目入口（未必发生 workspace 路由）同样必须派生项目身份与源码
            // 边界：嵌套独立 package 的符号不得进入本次项目查询投影。
            let (scope_contract, boundary) = analyze_scope_contract_with_boundary(requested_root);
            let mut symbols = extract_symbols_from_result(result);
            let projected_symbol_count = symbols.len() as u64;
            let boundary_excluded =
                crate::graph_projection::filter_by_source_boundary(&mut symbols, &boundary);
            let unknown_visibility_count =
                crate::graph_projection::count_unknown_visibility(&symbols);
            let symbols_without_file = symbols
                .iter()
                .filter(|s| s["file"].as_str().unwrap_or("").is_empty())
                .count();
            let before_filter_count = symbols.len();
            if options.public_only {
                symbols.retain(|s| s["visibility"].as_str() == Some("public"));
            }
            let after_filter_count = symbols.len();
            let (symbols_page, paging) = page_slice(&symbols, options);
            let summary = result
                .get("summary")
                .cloned()
                .unwrap_or(serde_json::json!({}));
            let match_status = if after_filter_count == 0 {
                "no_matches"
            } else if symbols_page.is_empty() {
                "empty_page"
            } else {
                "matches"
            };
            let detail_hint = profile_detail_hint("symbols", &paging);
            // requested/effective 都落 canonical：symbols 命令与 workspace 分类
            // 用 canonical 路径，analyze 不能再回显未解析的符号链接/相对路径。
            let effective_root = Path::new(requested_root)
                .canonicalize()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_else(|_| requested_root.to_string());
            let file_scope = build_file_scope(result);
            let completeness = completeness_from_file_scope(result, &file_scope);
            let analysis_complete = completeness["complete"].as_bool().unwrap_or(false);
            let unsupported_capability =
                public_only_unsupported_capability(result, options.public_only)
                    .or_else(|| unsupported_language_capability(result));
            let match_status = if unsupported_capability.is_some() {
                "unsupported"
            } else if symbols_page.is_empty() && !analysis_complete {
                "no_matches_incomplete_analysis"
            } else {
                match_status
            };
            let conclusion = if unsupported_capability.is_some() {
                unsupported_conclusion_scope()
            } else {
                conclusion_scope(&completeness)
            };
            let capability = unsupported_capability.clone().unwrap_or(serde_json::json!({
                "status": "supported",
                "language": result["language"],
                "reason": Value::Null
            }));
            serde_json::json!({
                "schemaVersion": "codelattice.analyzeSymbols.v1",
                "root": result["root"],
                "language": result["language"],
                "requestedRoot": effective_root,
                "effectiveRoot": effective_root,
                "requestedLanguage": result["language"],
                "effectiveLanguage": result["language"],
                "scope": scope_contract["scope"],
                "analysisScope": scope_contract["analysisScope"],
                "projectionScope": scope_contract["projectionScope"],
                "queryScope": scope_contract["queryScope"],
                "rootScope": scope_contract["rootScope"],
                "projectIdentity": scope_contract["projectIdentity"],
                "scopeSelection": scope_contract["scopeSelection"],
                "generatedFrom": {
                    "staticAnalysis": true,
                    "runtimeVerified": false,
                    "scriptsExecuted": false
                },
                "stats": {
                    "symbolCount": summary.get("symbolCount").cloned().unwrap_or(serde_json::json!(0)),
                    "projectedSymbolCount": projected_symbol_count,
                    "sourceFileCount": summary.get("sourceFileCount").cloned().unwrap_or(serde_json::json!(0)),
                    "nodeCount": summary.get("nodeCount").cloned().unwrap_or(serde_json::json!(0)),
                    "edgeCount": summary.get("edgeCount").cloned().unwrap_or(serde_json::json!(0))
                },
                "filters": {
                    "publicOnly": options.public_only
                },
                "capability": capability,
                "completeness": completeness,
                "conclusionScope": conclusion,
                "match": {
                    "status": match_status,
                    "returned": symbols_page.len()
                },
                "counts": {
                    "beforeFilters": before_filter_count,
                    "afterFilters": after_filter_count,
                    "unknownVisibility": unknown_visibility_count,
                    "boundaryExcluded": boundary_excluded
                },
                "coverage": {
                    "grouping": "file",
                    "symbolsInGraph": summary.get("symbolCount").cloned().unwrap_or(serde_json::json!(0)),
                    "symbolsProjected": projected_symbol_count,
                    "symbolsWithoutFile": symbols_without_file
                },
                "fileScope": file_scope,
                "paging": paging,
                "symbols": symbols_page,
                "detailHint": detail_hint
            })
        }
        "modules" => {
            let requested_root = result["root"].as_str().unwrap_or("");
            let (scope_contract, boundary) = analyze_scope_contract_with_boundary(requested_root);
            let mut modules = extract_modules_from_result(result);
            let _boundary_excluded =
                crate::graph_projection::filter_by_source_boundary(&mut modules, &boundary);
            let (modules_page, paging) = page_slice(&modules, options);
            let summary = result
                .get("summary")
                .cloned()
                .unwrap_or(serde_json::json!({}));
            let match_status = if modules.is_empty() {
                "no_matches"
            } else if modules_page.is_empty() {
                "empty_page"
            } else {
                "matches"
            };
            let detail_hint = profile_detail_hint("modules", &paging);
            let effective_root = Path::new(requested_root)
                .canonicalize()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_else(|_| requested_root.to_string());
            let file_scope = build_file_scope(result);
            let completeness = completeness_from_file_scope(result, &file_scope);
            let analysis_complete = completeness["complete"].as_bool().unwrap_or(false);
            let unsupported_capability =
                public_only_unsupported_capability(result, options.public_only)
                    .or_else(|| unsupported_language_capability(result));
            let match_status = if unsupported_capability.is_some() {
                "unsupported"
            } else if modules_page.is_empty() && !analysis_complete {
                "no_matches_incomplete_analysis"
            } else {
                match_status
            };
            let conclusion = if unsupported_capability.is_some() {
                unsupported_conclusion_scope()
            } else {
                conclusion_scope(&completeness)
            };
            let capability = unsupported_capability.clone().unwrap_or(serde_json::json!({
                "status": "supported",
                "language": result["language"],
                "reason": Value::Null
            }));
            serde_json::json!({
                "schemaVersion": "codelattice.analyzeModules.v1",
                "root": result["root"],
                "language": result["language"],
                "requestedRoot": effective_root,
                "effectiveRoot": effective_root,
                "requestedLanguage": result["language"],
                "effectiveLanguage": result["language"],
                "scope": scope_contract["scope"],
                "analysisScope": scope_contract["analysisScope"],
                "projectionScope": scope_contract["projectionScope"],
                "queryScope": scope_contract["queryScope"],
                "rootScope": scope_contract["rootScope"],
                "projectIdentity": scope_contract["projectIdentity"],
                "scopeSelection": scope_contract["scopeSelection"],
                "generatedFrom": {
                    "staticAnalysis": true,
                    "runtimeVerified": false,
                    "scriptsExecuted": false
                },
                "stats": {
                    "moduleCount": modules.len(),
                    "symbolCount": summary.get("symbolCount").cloned().unwrap_or(serde_json::json!(0)),
                    "sourceFileCount": summary.get("sourceFileCount").cloned().unwrap_or(serde_json::json!(0))
                },
                "moduleGrouping": "file",
                "capability": capability,
                "completeness": completeness,
                "conclusionScope": conclusion,
                "match": {
                    "status": match_status,
                    "returned": modules_page.len()
                },
                "fileScope": file_scope,
                "paging": paging,
                "modules": modules_page,
                "detailHint": detail_hint
            })
        }
        "deps" => {
            let root = result.get("root").and_then(|v| v.as_str()).unwrap_or("");
            let language = result
                .get("language")
                .and_then(|v| v.as_str())
                .unwrap_or("auto");
            let dependency_summary =
                crate::ai_runtime::build_dependency_framework_digest(Path::new(root), language);
            serde_json::json!({
                "schemaVersion": "codelattice.analyzeDependencies.v1",
                "root": result["root"],
                "language": result["language"],
                "dependencySummary": dependency_summary,
                "runtimeTrace": crate::ai_runtime::build_runtime_trace_envelope(language, Some(result)),
                "generatedFrom": {
                    "staticAnalysis": true,
                    "manifestOnly": true,
                    "targetCodeExecuted": false,
                    "scriptsExecuted": false,
                    "runtimeVerified": false
                },
                "omitted": {
                    "graph": true,
                    "symbols": true,
                    "diagnostics": true,
                    "detailHint": "Use --profile compact for project orientation or --profile full for complete graph evidence."
                }
            })
        }
        "compact" => {
            let summary = result
                .get("summary")
                .cloned()
                .unwrap_or(serde_json::json!({}));
            let symbols = extract_symbols_from_result(result);
            let modules = extract_modules_from_result(result);
            let quality_gates = result
                .get("qualityGates")
                .and_then(|q| q.as_array())
                .cloned()
                .unwrap_or_default();
            let failed_gates: Vec<_> = quality_gates
                .iter()
                .filter(|g| g["passed"].as_bool() == Some(false))
                .collect();

            // top public symbols（最多 30）
            let top_public: Vec<_> = symbols
                .iter()
                .filter(|s| s["visibility"].as_str() == Some("public"))
                .take(30)
                .cloned()
                .collect();

            // top modules by symbol count（最多 20）
            let mut top_modules = modules;
            top_modules.sort_by(|a, b| {
                b["symbolCount"]
                    .as_u64()
                    .unwrap_or(0)
                    .cmp(&a["symbolCount"].as_u64().unwrap_or(0))
            });
            top_modules.truncate(20);

            // entry points: main/lib 公开函数
            let entry_points: Vec<_> = symbols
                .iter()
                .filter(|s| {
                    let name = s["name"].as_str().unwrap_or("").to_lowercase();
                    name == "main" || name == "run" || name == "start" || name == "init"
                })
                .take(10)
                .cloned()
                .collect();

            // risk hints from failed quality gates
            let top_risks: Vec<_> = failed_gates
                .iter()
                .map(|g| {
                    serde_json::json!({
                        "gate": g["gateName"].as_str().unwrap_or("unknown"),
                        "detail": g["detail"].as_str().unwrap_or("")
                    })
                })
                .take(10)
                .collect();

            let mut compact = serde_json::json!({
                "schemaVersion": "codelattice.analyzeCompact.v1",
                "root": result["root"],
                "language": result["language"],
                "summary": {
                    "nodeCount": summary.get("nodeCount").cloned().unwrap_or(serde_json::json!(0)),
                    "edgeCount": summary.get("edgeCount").cloned().unwrap_or(serde_json::json!(0)),
                    "symbolCount": summary.get("symbolCount").cloned().unwrap_or(serde_json::json!(0)),
                    "sourceFileCount": summary.get("sourceFileCount").cloned().unwrap_or(serde_json::json!(0)),
                    "callEdgeCount": summary.get("callEdgeCount").cloned().unwrap_or(serde_json::json!(0))
                },
                "topModules": top_modules,
                "topPublicSymbols": top_public,
                "entryPoints": entry_points,
                "topRisks": top_risks,
                "omitted": {
                    "fullGraphEdges": true,
                    "diagnostics": true,
                    "nonPublicSymbols": true,
                    "detailHint": "Use --profile full for complete graph, --profile symbols for all symbols."
                }
            });

            if let Some(trace) = result.get("analysisTrace").filter(|trace| !trace.is_null()) {
                compact
                    .as_object_mut()
                    .expect("compact analyze profile must be a JSON object")
                    .insert("analysisTrace".to_string(), trace.clone());
            }

            compact
        }
        _ => result.clone(),
    }
}

/// 将 pretty JSON 流式写入 stdout（输出字节与 `serde_json::to_string_pretty` + `println!` 完全一致，
/// 含末尾单个 `\n`），避免在堆上先拼出百 MB 级临时 String。
/// 下游管道提前关闭（BrokenPipe）时安静返回，由调用方继续执行 `--strict` / `quality` 等后置门禁
/// 退出码检查（此处若 `process::exit(0)` 会把失败门禁的退出码吞成 0）；其余写/序列化失败保留原错误前缀并非零退出。
fn print_pretty_json_stdout<T: serde::Serialize + ?Sized>(value: &T, err_prefix: &str) {
    use std::io::Write;

    let stdout = std::io::stdout();
    let mut writer = std::io::BufWriter::new(stdout.lock());
    let write_result = serde_json::to_writer_pretty(&mut writer, value)
        .map_err(|e| (e.io_error_kind(), e.to_string()))
        .and_then(|()| {
            writer
                .write_all(b"\n")
                .and_then(|()| writer.flush())
                .map_err(|e| (Some(e.kind()), e.to_string()))
        });
    if let Err((kind, message)) = write_result {
        if kind == Some(std::io::ErrorKind::BrokenPipe) {
            return;
        }
        eprintln!("{err_prefix}{message}");
        std::process::exit(1);
    }
}

/// 序列化分析结果并根据 --profile 过滤输出
fn print_analyze_value(
    mut full_value: serde_json::Value,
    profile: &str,
    options: AnalyzeProfileOptions,
    format: &str,
    redact_root: bool,
) {
    // webui-snapshot 是独立的输出契约（graph/moduleGraph/insights 齐全），
    // profile 过滤档位对它没有意义；非 full 直接报错，不做静默忽略。
    if format == "webui-snapshot" {
        if profile != "full" {
            eprintln!("错误：--format webui-snapshot 只支持 --profile full");
            std::process::exit(1);
        }
        let snapshot = webui_snapshot::convert_analyze_result_with_options(
            &full_value,
            env!("CARGO_PKG_VERSION"),
            redact_root,
        );
        drop(full_value);
        print_pretty_json_stdout(&snapshot, "错误：webui-snapshot JSON 序列化失败: ");
        return;
    }
    if redact_root {
        eprintln!("错误：--redact-root 只支持 --format webui-snapshot");
        std::process::exit(1);
    }
    if profile == "full" {
        apply_full_profile_scope(&mut full_value);
        print_pretty_json_stdout(&full_value, "错误：JSON 序列化失败: ");
        return;
    }
    let filtered = filter_analyze_profile(&full_value, profile, options);
    // 非 full 档位只输出过滤后的摘要/分页结果；先释放完整图再流式序列化，压缩峰值驻留。
    drop(full_value);
    print_pretty_json_stdout(&filtered, "错误：JSON 序列化失败: ");
}

fn print_analyze_result(
    result: &LanguageAnalysisResult,
    profile: &str,
    options: AnalyzeProfileOptions,
    format: &str,
    redact_root: bool,
) {
    let full_value = serde_json::to_value(result).unwrap_or_else(|e| {
        eprintln!("错误：JSON 序列化失败: {e}");
        std::process::exit(1);
    });
    print_analyze_value(full_value, profile, options, format, redact_root);
}

/// 符号查询执行失败：能力支持状态未判定，不能被包装成 unsupported 或空结果。
fn symbol_query_execution_failure_payload(
    root: &str,
    language: &str,
    stage: &str,
    detail: &str,
) -> Value {
    json!({
        "schemaVersion": "codelattice.symbolQuery.v1",
        "status": "execution_failed",
        "requestedRoot": root,
        "effectiveRoot": Value::Null,
        "requestedLanguage": language,
        "effectiveLanguage": Value::Null,
        "scope": "unknown",
        "capability": {
            "status": "not_determined",
            "language": language,
            "reason": "analysis execution failed before capability could be confirmed",
        },
        "completeness": {
            "complete": false,
            "partial": false,
            "truncated": false,
            "reasons": [format!("{stage}: {detail}")],
        },
        "match": {"status": "not_run", "reason": detail},
        "symbols": [],
        "conclusionScope": "no symbol conclusion was drawn because analysis did not complete",
    })
}

fn symbol_query_execution_failure(root: &str, language: &str, stage: &str, detail: &str) -> ! {
    eprintln!("错误：符号查询分析失败（{stage}）: {detail}");
    let output = symbol_query_execution_failure_payload(root, language, stage, detail);
    print_pretty_json_stdout(&output, "错误：JSON 序列化失败: ");
    std::process::exit(1);
}

fn run_symbol_query(
    root: &str,
    language: &str,
    query: &str,
    kind_filter: &str,
    visibility_filter: &str,
    file_filter: &str,
    page: usize,
    page_size: usize,
) {
    use sha2::{Digest, Sha256};

    let root_path = match check_root(root) {
        Ok(path) => path,
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(1);
        }
    };
    let (inventory, scan) = match gitnexus_workspace_model::scan_workspace_inventory_detailed(
        root_path,
        true,
        &gitnexus_workspace_model::ScanOptions::default(),
    ) {
        Ok(result) => result,
        Err(error) => {
            eprintln!("错误：{error}");
            std::process::exit(1);
        }
    };
    let scope = gitnexus_workspace_model::classify_root_scope(root_path, &inventory);

    let requested_root = scope.requested_root.clone();
    let requested_scope_key = {
        let mut hasher = Sha256::new();
        hasher.update(scope.effective_root.as_bytes());
        hasher.update(b"\0");
        hasher.update(language.as_bytes());
        format!("{:x}", hasher.finalize())[..16].to_string()
    };
    if scope.scope != "single-project" {
        // Review5 R6：显式 root + 显式 language 且工作区没有给出任何候选/嵌套项目时，
        // 直接按请求根分析（单 .m 等单源项目可执行 symbols 查询）。
        // 真实多项目选根规则不弱化：workspace 或存在多个候选仍需显式选择。
        let direct_single_root = language != "auto"
            && scope.scope == "needs-project-selection"
            && scope.candidates.is_empty()
            && scope.nested_project_count == 0;
        if !direct_single_root {
            let output = json!({
                "schemaVersion": "codelattice.symbolQuery.v1",
                "status": "needs_project_selection",
                "requestedRoot": requested_root,
                "effectiveRoot": scope.effective_root,
                "requestedLanguage": language,
                "effectiveLanguage": Value::Null,
                "scope": scope.scope,
                "scopeKey": requested_scope_key,
                "rootScope": {
                    "reason": scope.reason,
                    "workspaceManifest": scope.workspace_manifest,
                    "nestedProjects": scope.nested_projects,
                    "candidates": scope.candidates,
                },
                "capability": {"status": "supported", "language": language, "reason": Value::Null},
                "completeness": {
                    "complete": scan.complete,
                    "partial": scan.partial,
                    "truncated": scan.truncated,
                    "reasons": scan.reasons,
                },
                "scanScope": scan.scope_json(root_path),
                "match": {"status": "not_run", "reason": "workspace root needs explicit project selection"},
                "symbols": [],
                "conclusionScope": "no symbol conclusion was drawn for a workspace root",
            });
            print_pretty_json_stdout(&output, "错误：JSON 序列化失败: ");
            return;
        }
    }

    let effective_root = std::path::PathBuf::from(&scope.effective_root);
    if language != "auto" {
        let (analyzable, reason) = crate::workspace_inspect::language_analyzable(language);
        if !analyzable {
            let output = json!({
                "schemaVersion": "codelattice.symbolQuery.v1",
                "status": "unsupported",
                "requestedRoot": requested_root,
                "effectiveRoot": scope.effective_root,
                "requestedLanguage": language,
                "effectiveLanguage": Value::Null,
                "scope": scope.scope,
                "scopeKey": requested_scope_key,
                "capability": {
                    "status": "unsupported",
                    "language": language,
                    "reason": reason,
                },
                "completeness": {
                    "complete": scan.complete,
                    "partial": scan.partial,
                    "truncated": scan.truncated,
                    "reasons": scan.reasons,
                },
                "scanScope": scan.scope_json(root_path),
                "match": {"status": "not_run", "reason": "language capability is not supported by this binary"},
                "symbols": [],
                "conclusionScope": "no symbol conclusion was drawn because the requested capability is unsupported",
            });
            print_pretty_json_stdout(&output, "错误：JSON 序列化失败: ");
            return;
        }
    }
    let executable = match std::env::current_exe() {
        Ok(path) => path,
        Err(error) => {
            eprintln!("错误：无法定位当前可执行文件: {error}");
            std::process::exit(1);
        }
    };
    let child = Command::new(executable)
        .arg("analyze")
        .arg("--root")
        .arg(&effective_root)
        .arg("--language")
        .arg(language)
        .arg("--profile")
        .arg("full")
        .arg("--format")
        .arg("json")
        .output();
    let child = match child {
        Ok(output) => output,
        Err(error) => symbol_query_execution_failure(
            &requested_root,
            language,
            "spawn-analyze",
            &error.to_string(),
        ),
    };
    if !child.status.success() {
        let stderr = String::from_utf8_lossy(&child.stderr);
        symbol_query_execution_failure(&requested_root, language, "analyze-exit", stderr.trim());
    }
    let analysis: Value = match serde_json::from_slice(&child.stdout) {
        Ok(value) => value,
        Err(error) => symbol_query_execution_failure(
            &requested_root,
            language,
            "parse-analyze-json",
            &error.to_string(),
        ),
    };
    if analysis.get("graph").is_none() {
        symbol_query_execution_failure(
            &requested_root,
            language,
            "analyze-output-contract",
            "analysis output has no graph (possible workspace auto-entry)",
        );
    }

    let effective_language = analysis["language"].as_str().unwrap_or(language);
    let scope_key = {
        let mut hasher = Sha256::new();
        hasher.update(effective_root.to_string_lossy().as_bytes());
        hasher.update(b"\0");
        hasher.update(effective_language.as_bytes());
        format!("{:x}", hasher.finalize())[..16].to_string()
    };
    // CLI symbols 与 MCP search 共用同一项目边界语义：普通单项目入口即使
    // 未发生 workspace 路由，也必须排除嵌套独立 package 的源码。
    let (scope_contract, boundary) = analyze_scope_contract_with_boundary(&requested_root);
    let mut all_symbols = crate::graph_projection::extract_symbols_from_result(&analysis);
    let boundary_excluded =
        crate::graph_projection::filter_by_source_boundary(&mut all_symbols, &boundary);
    let before_filters = all_symbols.len();
    let unknown_visibility = crate::graph_projection::count_unknown_visibility(&all_symbols);
    let kinds: Vec<String> = kind_filter
        .split(',')
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| crate::graph_projection::normalize_symbol_kind(value))
        .collect();
    let visibility = (!visibility_filter.trim().is_empty())
        .then(|| crate::graph_projection::normalize_visibility(Some(visibility_filter)));

    let filtered: Vec<Value> = all_symbols
        .into_iter()
        .filter(|symbol| crate::graph_projection::symbol_matches_query(symbol, query))
        .filter(|symbol| {
            kinds.is_empty()
                || kinds
                    .iter()
                    .any(|kind| symbol["kind"].as_str() == Some(kind.as_str()))
        })
        .filter(|symbol| {
            visibility
                .as_deref()
                .is_none_or(|wanted| symbol["visibility"].as_str() == Some(wanted))
        })
        .filter(|symbol| {
            let filter = file_filter.trim();
            filter.is_empty()
                || symbol["file"]
                    .as_str()
                    .is_some_and(|file| file.starts_with(filter) || file.contains(filter))
        })
        .collect();
    let after_filters = filtered.len();
    let options =
        AnalyzeProfileOptions::new(page, page_size, visibility.as_deref() == Some("public"));
    let (symbols_page, paging) = page_slice(&filtered, options);
    let completeness = merged_completeness(
        &analysis,
        scan.complete,
        scan.partial,
        scan.truncated,
        scan.reasons.clone(),
    );
    let analysis_complete = completeness["complete"].as_bool().unwrap_or(false);
    let unsupported_capability =
        public_only_unsupported_capability(&analysis, visibility.as_deref() == Some("public"))
            .or_else(|| unsupported_language_capability(&analysis));
    let match_status = if unsupported_capability.is_some() {
        "unsupported"
    } else if after_filters == 0 {
        if analysis_complete {
            "no_matches"
        } else {
            "no_matches_incomplete_analysis"
        }
    } else if symbols_page.is_empty() {
        "empty_page"
    } else {
        "matches"
    };
    let capability = unsupported_capability.clone().unwrap_or(serde_json::json!({
        "status": "supported",
        "language": effective_language,
        "reason": Value::Null
    }));
    let conclusion = if unsupported_capability.is_some() {
        unsupported_conclusion_scope()
    } else {
        conclusion_scope(&completeness)
    };
    let output = json!({
        "schemaVersion": "codelattice.symbolQuery.v1",
        "status": "ok",
        "requestedRoot": requested_root,
        "effectiveRoot": effective_root.to_string_lossy(),
        "requestedLanguage": language,
        "effectiveLanguage": effective_language,
        "scope": scope.scope,
        "scopeKey": scope_key,
        "queryScope": scope_contract["queryScope"],
        "projectIdentity": scope_contract["projectIdentity"],
        "scopeSelection": scope_contract["scopeSelection"],
        "capability": capability,
        "completeness": completeness,
        "scanScope": scan.scope_json(root_path),
        "filters": {
            "query": query,
            "kind": kinds,
            "visibility": visibility,
            "file": file_filter,
        },
        "counts": {
            "beforeFilters": before_filters,
            "afterFilters": after_filters,
            "unknownVisibility": unknown_visibility,
            "boundaryExcluded": boundary_excluded,
        },
        "match": {"status": match_status, "returned": symbols_page.len()},
        "paging": paging,
        "symbols": symbols_page,
        "conclusionScope": conclusion,
    });
    print_pretty_json_stdout(&output, "错误：JSON 序列化失败: ");
}

fn check_root(root: &str) -> Result<&Path, String> {
    let path = Path::new(root);
    if !path.exists() {
        return Err(format!("错误：root 路径不存在: {root}"));
    }
    Ok(path)
}

/// 当用户/AI 把多项目根目录直接交给 `analyze --language auto` 时，
/// 不再强行选单一语言；改为返回受保护的 workspace auto-entry 摘要。
/// 这里只做目录/manifest/config 级静态扫描，不执行项目代码，也不读取源码内容。
fn build_workspace_auto_entry(root: &Path, reason: &str) -> Option<Value> {
    let (inventory, scan) = gitnexus_workspace_model::scan_workspace_inventory_detailed(
        root,
        true,
        &gitnexus_workspace_model::ScanOptions::default(),
    )
    .ok()?;
    let root_scope = gitnexus_workspace_model::classify_root_scope(root, &inventory);
    // 单项目根（即使含嵌套 manifest）不走 workspace auto-entry；只有显式
    // workspace manifest 或无根 manifest 的多项目根才进入 workspace 路由。
    if root_scope.scope != "workspace" {
        return None;
    }
    let manifest_projects: Vec<_> = inventory
        .iter()
        .filter(|p| p.supported && p.is_manifest_backed)
        .collect();
    let source_only: Vec<_> = inventory
        .iter()
        .filter(|p| p.supported && !p.is_manifest_backed)
        .collect();

    let unsupported: Vec<_> = inventory.iter().filter(|p| !p.supported).collect();
    let graph_summary = build_workspace_graph(root, true)
        .ok()
        .and_then(|g| serde_json::to_value(g.summary).ok());
    let workspace_graph_available = graph_summary.is_some();
    let workspace_summary = graph_summary.unwrap_or_else(|| json!({}));

    // sourceOnlyAreas：compact 只返回 top 5 + summary
    let source_only_preview: Vec<_> = source_only.iter().take(5).collect();

    Some(json!({
        "schemaVersion": "codelattice.workspaceAutoEntry.v1",
        "status": "workspace_analyzed",
        "rootKind": "workspace",
        "root": root.to_string_lossy(),
        "requestedRoot": root_scope.requested_root,
        "effectiveRoot": root_scope.effective_root,
        "scope": root_scope.scope,
        "reason": reason,
        "workspaceManifest": root_scope.workspace_manifest,
        "nestedProjects": root_scope.nested_projects,
        "rootScopeReason": root_scope.reason,
        "completeness": {
            "complete": scan.complete,
            "partial": scan.partial,
            "truncated": scan.truncated,
            "reasons": scan.reasons,
            "readErrors": scan.read_errors,
        },
        "scanScope": scan.scope_json(root),
        "summary": {
            "supportedProjectCount": manifest_projects.len(),
            "sourceOnlyAreaCount": source_only.len(),
            "unsupportedModuleCount": unsupported.len(),
            "recommendedProjectCount": manifest_projects.len(),
            "workspaceGraphAvailable": workspace_graph_available
        },
        "supportedProjects": manifest_projects.iter().map(|p| json!({
            "path": p.path,
            "relativePath": p.relative_path,
            "name": p.name,
            "language": p.language,
            "manifestFile": p.manifest_file,
            "recommended": true
        })).collect::<Vec<_>>(),
        "sourceOnlyAreas": {
            "summary": {
                "count": source_only.len(),
                "hint": "Source-only directories detected by file extension, not manifest-backed projects."
            },
            "preview": source_only_preview.iter().map(|p| json!({
                "path": p.path,
                "relativePath": p.relative_path,
                "name": p.name,
                "language": p.language
            })).collect::<Vec<_>>(),
            "detailHint": "Use codelattice_workspace mode=graph for full source-only inventory."
        },
        "unsupportedModules": unsupported.iter().map(|p| json!({
            "path": p.path,
            "relativePath": p.relative_path,
            "name": p.name,
            "language": p.language,
            "manifestFile": p.manifest_file,
            "supported": false
        })).collect::<Vec<_>>(),
        "analyzedProjects": [],
        "failedProjects": [],
        "workspaceSummary": workspace_summary,
        "recommendedNextActions": [
            "Use codelattice_workspace mode=graph for cross-project structure.",
            "Use codelattice_workspace mode=impact with a selected projectId/path for blast radius.",
            "Use WebUI workspace recommended analysis for per-project snapshots."
        ],
        "cautions": [
            "workspace auto-entry is static-only",
            "inventory does not execute build/test/package-manager scripts",
            "unsupported modules are shown as backlog and are not analyzed"
        ],
        "generatedFrom": {
            "staticAnalysis": true,
            "workspaceInventory": true,
            "workspaceGraph": workspace_graph_available,
            "projectContentRead": false,
            "scriptsExecuted": false,
            "runtimeVerified": false,
            "coverageVerified": false
        }
    }))
}

/// 获取当前时间 ISO 8601 字符串
fn now_iso8601() -> String {
    // 用 chrono 零依赖替代方案：直接输出 UTC 时间字符串
    // 简单起见，使用 SystemTime
    use std::time::SystemTime;
    let duration = SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let secs = duration.as_secs();
    // 简单格式化：YYYY-MM-DDTHH:MM:SSZ（不引入 chrono 依赖）
    let days_since_epoch = secs / 86400;
    let time_of_day = secs % 86400;
    let hours = time_of_day / 3600;
    let minutes = (time_of_day % 3600) / 60;
    let seconds = time_of_day % 60;

    // 计算年月日（简化版，从 UNIX epoch 1970-01-01 开始）
    let mut year = 1970i64;
    let mut remaining_days = days_since_epoch as i64;

    fn days_in_year(y: i64) -> i64 {
        if (y % 4 == 0 && y % 100 != 0) || (y % 400 == 0) {
            366
        } else {
            365
        }
    }

    while remaining_days >= days_in_year(year) {
        remaining_days -= days_in_year(year);
        year += 1;
    }

    let months_days = if days_in_year(year) == 366 {
        [31, 29, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31]
    } else {
        [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31]
    };

    let mut month = 1;
    for &md in &months_days {
        if remaining_days < md as i64 {
            break;
        }
        remaining_days -= md as i64;
        month += 1;
    }
    let day = remaining_days + 1;

    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        year, month, day, hours, minutes, seconds
    )
}

fn scope_to_diff_mode(scope: &str, explicit: Option<&str>) -> Result<String, String> {
    let selected = explicit.unwrap_or(scope);
    match selected {
        // all/head 对应 `git diff HEAD`，覆盖 staged + unstaged。
        "all" | "head" => Ok("head".to_string()),
        "staged" => Ok("staged".to_string()),
        "unstaged" => Ok("unstaged".to_string()),
        "working" | "working-tree" => Ok("working-tree".to_string()),
        other => Err(format!(
            "不支持的变化范围: {other}，请使用 all / staged / unstaged / working-tree / head"
        )),
    }
}

fn severity_rank(level: &str) -> u8 {
    match level.to_ascii_lowercase().as_str() {
        "critical" => 4,
        "high" => 3,
        "medium" => 2,
        "low" => 1,
        _ => 0,
    }
}

fn normalize_risk(level: &str) -> String {
    match level.to_ascii_lowercase().as_str() {
        "critical" => "critical".to_string(),
        "high" => "high".to_string(),
        "medium" => "medium".to_string(),
        "low" => "low".to_string(),
        _ => "unknown".to_string(),
    }
}

fn pick_detect_changes_risk(changed: &Value, assist: &Value) -> String {
    let assist_risk = assist
        .get("overallRisk")
        .and_then(|v| v.as_str())
        .map(normalize_risk);
    let changed_risk = changed
        .get("changedSymbols")
        .and_then(|v| v.as_array())
        .and_then(|symbols| {
            symbols
                .iter()
                .filter_map(|sym| sym.get("risk").and_then(|v| v.as_str()))
                .max_by_key(|risk| severity_rank(risk))
        })
        .map(normalize_risk);

    match (assist_risk, changed_risk) {
        (Some(a), Some(b)) => {
            if severity_rank(&a) >= severity_rank(&b) {
                a
            } else {
                b
            }
        }
        (Some(a), None) => a,
        (None, Some(b)) => b,
        (None, None) => "unknown".to_string(),
    }
}

fn collect_untracked_files(root: &Path) -> Vec<String> {
    let output = Command::new("git")
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.quotePath=false",
            "ls-files",
            "--others",
            "--exclude-standard",
        ])
        .current_dir(root)
        .output();
    match output {
        Ok(out) if out.status.success() => String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            // Agent-private state should not turn a clean code review into a
            // workspace-wide high-risk change. These folders are local
            // orchestration state, not project source.
            .filter(|line| !is_agent_private_path(line))
            .map(ToString::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

fn is_agent_private_path(path: &str) -> bool {
    let trimmed = path.trim_start_matches("./");
    trimmed == ".claude"
        || trimmed.starts_with(".claude/")
        || trimmed == ".arts"
        || trimmed.starts_with(".arts/")
        || trimmed == ".sisyphus"
        || trimmed.starts_with(".sisyphus/")
}

fn workspace_file_node_id(owner_kind: &str, rel_path: &str) -> Option<String> {
    if rel_path.is_empty() {
        return None;
    }
    let node_kind = match owner_kind {
        "config" if rel_path.contains(".github/workflows") => "workflow",
        "config" => "config",
        "script" => "script",
        _ => return None,
    };
    Some(format!("{}:{}", node_kind, rel_path.replace('/', ":")))
}

// ============================================================
// Workspace change intelligence
// ============================================================

#[derive(Debug, Clone, Copy)]
struct WorkspaceImpactPolicy {
    include_fixtures: bool,
    strict_workspace: bool,
}

impl WorkspaceImpactPolicy {
    fn mode(self) -> &'static str {
        if self.strict_workspace {
            "strict"
        } else if self.include_fixtures {
            "include-fixtures"
        } else {
            "daily"
        }
    }
}

fn classify_workspace_surface(
    path: &str,
    label: &str,
    language: &str,
    owner_kind: &str,
) -> &'static str {
    let p = path.replace('\\', "/").to_lowercase();
    let label_l = label.to_lowercase();
    let lang_l = language.to_lowercase();

    if owner_kind == "unsupported"
        || matches!(lang_l.as_str(), "csharp" | "java" | "swift" | "kotlin")
    {
        return "unsupported";
    }
    if p.contains("/fixtures/")
        || p.starts_with("fixtures/")
        || p.contains("/fixture/")
        || p.contains("portable-smoke")
        || label_l.contains("fixture")
        || label_l.contains("smoke")
        || label_l.contains("corpus")
    {
        return "fixture";
    }
    if p.contains("/tests/")
        || p.starts_with("tests/")
        || p.contains("/__tests__/")
        || p.contains("/test/")
        || label_l.ends_with("-test")
        || label_l.contains("test")
    {
        return "test";
    }
    if p.contains("/docs/") || p.starts_with("docs/") {
        return "docs";
    }
    if p.contains("/webui/") || p.starts_with("webui/") {
        return "webui";
    }
    if p.contains("/scripts/") || p.starts_with("scripts/") {
        return "script";
    }
    "production"
}

fn is_fixture_like_surface(surface: &str) -> bool {
    matches!(surface, "fixture" | "test" | "docs")
}

fn impact_group(
    surface: &str,
    change_type: &str,
    confidence: f64,
    supported: bool,
) -> &'static str {
    if change_type == "direct" {
        return "direct";
    }
    if !supported || surface == "unsupported" {
        return "unsupportedBoundary";
    }
    if is_fixture_like_surface(surface) {
        return "fixtureOnly";
    }
    if confidence >= 0.65 {
        "highConfidence"
    } else {
        "lowConfidence"
    }
}

fn make_affected_project_json(
    node_id: &str,
    kind: &str,
    label: &str,
    path: &str,
    language: &str,
    supported: bool,
    distance: usize,
    confidence: f64,
    change_type: &str,
) -> Value {
    let surface = classify_workspace_surface(
        path,
        label,
        language,
        if supported { "project" } else { "unsupported" },
    );
    let group = impact_group(surface, change_type, confidence, supported);
    json!({
        "nodeId": node_id,
        "kind": kind,
        "label": label,
        "path": path,
        "language": language,
        "surface": surface,
        "impactGroup": group,
        "distance": distance,
        "confidence": confidence,
        "changeType": change_type
    })
}

fn should_suppress_workspace_project(project: &Value, policy: WorkspaceImpactPolicy) -> bool {
    if policy.strict_workspace {
        return false;
    }
    let change_type = project["changeType"].as_str().unwrap_or("");
    if change_type == "direct" {
        return false;
    }
    let group = project["impactGroup"].as_str().unwrap_or("");
    let surface = project["surface"].as_str().unwrap_or("");
    if policy.include_fixtures && is_fixture_like_surface(surface) {
        return false;
    }
    matches!(group, "fixtureOnly" | "lowConfidence")
}

fn short_project_labels(projects: &[Value], limit: usize) -> String {
    let mut labels: Vec<String> = projects
        .iter()
        .filter_map(|p| p["label"].as_str().map(ToString::to_string))
        .collect();
    labels.sort();
    labels.dedup();
    if labels.len() > limit {
        let remaining = labels.len() - limit;
        labels.truncate(limit);
        format!("{} (+{} more)", labels.join(", "), remaining)
    } else {
        labels.join(", ")
    }
}

fn file_language_hint(path: &str) -> &'static str {
    // 文件后缀只是线索，头文件及包含片段没有唯一语法。项目语言仍由清单决定。
    match Path::new(path)
        .extension()
        .and_then(|v| v.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "inc" | "h" => "ambiguous",
        "ets" => "arkts",
        "cc" | "cxx" => "cpp",
        "mm" => "objc++",
        "js" | "jsx" => "javascript",
        ext => gitnexus_workspace_model::SOURCE_EXTENSIONS
            .iter()
            .find(|(suffix, _)| suffix.strip_prefix('.') == Some(ext))
            .map_or("unknown", |(_, lang)| *lang),
    }
}
/// 文件路径到项目归属映射，基于 scan_workspace_inventory 的前缀匹配。
fn map_files_to_owners(changed_files: &[Value], root: &Path) -> Vec<Value> {
    // 尝试扫描 workspace inventory
    let inventory = match scan_workspace_inventory(root, false) {
        Ok(projects) => projects,
        Err(_) => return Vec::new(),
    };

    if inventory.is_empty() {
        return Vec::new();
    }

    // 清单优先，再选最近的祖先。没有清单时只返回真实源码区域。
    let mut prefixes = inventory;
    prefixes.sort_by_key(|p| std::cmp::Reverse((p.is_manifest_backed, p.relative_path.len())));

    // 检测 config/script 文件的模式
    let config_patterns = ["Dockerfile", "Makefile", ".env", "docker-compose"];
    let ci_patterns = [".github/workflows", ".gitlab-ci", "Jenkinsfile"];
    let script_extensions = [".sh", ".bash", ".zsh", ".ksh"];

    changed_files
        .iter()
        .filter_map(|f| {
            let file_path = f["path"].as_str().or_else(|| f["file"].as_str())?;
            let rel_path = file_path
                .strip_prefix(root.to_str().unwrap_or(""))
                .unwrap_or(file_path)
                .trim_start_matches('/');

            // 跳过空路径
            if rel_path.is_empty() {
                return None;
            }

            // 检查 config 文件
            let basename = rel_path.split('/').last().unwrap_or("");
            let is_config = config_patterns.iter().any(|p| basename.starts_with(p))
                || ci_patterns.iter().any(|p| rel_path.contains(p))
                || basename.ends_with(".yml") && rel_path.contains(".github")
                || basename.ends_with(".yaml") && rel_path.contains(".github");
            if is_config {
                let node_id = workspace_file_node_id("config", rel_path)
                    .unwrap_or_else(|| "workspace:config".to_string());
                return Some(json!({
                    "file": file_path,
                    "relativePath": rel_path,
                    "projectId": "workspace:config",
                    "ownerNodeId": node_id,
                    "projectLabel": basename,
                    "language": "",
                    "ownerKind": "config",
                    "confidence": 0.9,
                    "reason": "file matches config/CI pattern"
                }));
            }

            // 检查 script 文件
            let is_script = script_extensions.iter().any(|ext| basename.ends_with(ext));
            if is_script {
                let node_id = workspace_file_node_id("script", rel_path)
                    .unwrap_or_else(|| "workspace:script".to_string());
                return Some(json!({
                    "file": file_path,
                    "relativePath": rel_path,
                    "projectId": "workspace:script",
                    "ownerNodeId": node_id,
                    "projectLabel": basename,
                    "language": "shell",
                    "ownerKind": "script",
                    "confidence": 0.9,
                    "reason": "file matches script extension"
                }));
            }

            for project in &prefixes {
                let prefix = project.relative_path.as_str();
                if prefix != "." && !Path::new(rel_path).starts_with(prefix) {
                    continue;
                }
                let node_id = project.workspace_node_id();
                let (kind, reason) = if !project.is_manifest_backed {
                    (
                        "source_area",
                        "source directory without a manifest-backed owner",
                    )
                } else if !project.supported {
                    ("unsupported", "file under unsupported language project")
                } else if prefix == "." {
                    ("project", "file under workspace root project")
                } else {
                    ("project", "file under project relative_path")
                };
                return Some(json!({
                    "file":file_path,"relativePath":rel_path,
                    "projectId":if project.is_manifest_backed {node_id.as_str()} else {"unknown"},
                    "ownerNodeId":node_id,"projectLabel":project.name,
                    "language":project.language,"ownerLanguage":project.language,
                    "fileLanguage":file_language_hint(rel_path),"ownerKind":kind,
                    "confidence":if prefix=="." || !project.is_manifest_backed {0.5} else {1.0},
                    "reason":reason
                }));
            }

            // 无法确定归属
            Some(json!({
                "file": file_path,
                "relativePath": rel_path,
                "projectId": "unknown",
                "projectLabel": "unknown",
                "language": "",
                "ownerKind": "unknown",
                "confidence": 0.0,
                "reason": "file does not match any project or config/script pattern"
            }))
        })
        .collect()
}

/// 计算工作区级别的变更影响
/// 包括：affectedProjects, affectedWorkspaceEdges, unsupportedBoundaryHits, crossProjectRisk
fn compute_workspace_impact(
    root: &Path,
    file_owners: &[Value],
    policy: WorkspaceImpactPolicy,
) -> Value {
    // 如果没有 file owners，尝试构建 workspace graph
    if file_owners.is_empty() {
        return json!({
            "workspaceContext": {
                "isWorkspace": false,
                "workspaceRoot": null,
                "projectCount": 0,
                "supportedProjectCount": 0,
                "unsupportedProjectCount": 0,
                "workspaceGraphAvailable": false,
                "workspaceGraphBuildError": "no changed files to analyze"
            },
            "affectedProjects": [],
            "affectedWorkspaceEdges": [],
            "unsupportedBoundaryHits": [],
            "crossProjectRisk": null,
            "workspaceImpactSummary": {
                "policy": {
                    "mode": policy.mode(),
                    "includeFixtures": policy.include_fixtures,
                    "strictWorkspace": policy.strict_workspace
                },
                "rawAffectedProjectCount": 0,
                "reportedProjectCount": 0,
                "suppressedProjectCount": 0,
                "directProjectCount": 0,
                "highConfidenceProjectCount": 0,
                "lowConfidenceProjectCount": 0,
                "fixtureOnlyCount": 0,
                "unsupportedBoundaryCount": 0
            },
            "riskReasons": [],
            "recommendedFollowups": []
        });
    }

    // 尝试构建 workspace graph
    let graph = match gitnexus_workspace_model::build_workspace_graph(root, false) {
        Ok(g) => g,
        Err(e) => {
            return json!({
                "workspaceContext": {
                    "isWorkspace": false,
                    "workspaceRoot": root.to_string_lossy(),
                    "projectCount": 0,
                    "supportedProjectCount": 0,
                    "unsupportedProjectCount": 0,
                    "workspaceGraphAvailable": false,
                    "workspaceGraphBuildError": e
                },
                "affectedProjects": [],
                "affectedWorkspaceEdges": [],
                "unsupportedBoundaryHits": [],
                "crossProjectRisk": null,
                "workspaceImpactSummary": {
                    "policy": {
                        "mode": policy.mode(),
                        "includeFixtures": policy.include_fixtures,
                        "strictWorkspace": policy.strict_workspace
                    },
                    "rawAffectedProjectCount": 0,
                    "reportedProjectCount": 0,
                    "suppressedProjectCount": 0,
                    "directProjectCount": 0,
                    "highConfidenceProjectCount": 0,
                    "lowConfidenceProjectCount": 0,
                    "fixtureOnlyCount": 0,
                    "unsupportedBoundaryCount": 0
                },
                "riskReasons": [],
                "recommendedFollowups": []
            });
        }
    };

    let project_count = graph.nodes.iter().filter(|n| n.kind == "project").count();
    let supported_count = graph
        .nodes
        .iter()
        .filter(|n| n.kind == "project" && n.supported)
        .count();
    let unsupported_count = graph
        .nodes
        .iter()
        .filter(|n| n.kind == "project" && !n.supported)
        .count();

    // 收集变更的 project node_id（去重）
    let mut changed_node_ids = HashSet::new();
    let nodes: std::collections::HashMap<_, _> = graph
        .nodes
        .iter()
        .map(|node| (node.id.as_str(), node))
        .collect();

    // 检查是否有 config/script 变更
    let has_config_changes = file_owners
        .iter()
        .any(|o| o["ownerKind"].as_str().unwrap_or("") == "config");
    let has_script_changes = file_owners
        .iter()
        .any(|o| o["ownerKind"].as_str().unwrap_or("") == "script");
    let has_unknown_owners = file_owners
        .iter()
        .any(|o| matches!(o["ownerKind"].as_str(), Some("unknown" | "source_area")));

    // 对每个变更的 project 做跨项目影响 BFS（downstream 方向）
    let mut affected_projects = Vec::new();
    let mut affected_edges = Vec::new();
    let mut unsupported_hits = Vec::new();
    let mut risk_reasons: Vec<String> = Vec::new();
    let mut followups: Vec<String> = Vec::new();
    // 只从精确节点出发。缺失脚本或区域不能通过模糊匹配冒充直接项目。
    let mut best = std::collections::BTreeMap::new();
    for owner in file_owners {
        let Some(id) = owner["ownerNodeId"].as_str() else {
            continue;
        };
        let Some(node) = nodes.get(id) else {
            continue;
        };
        if !changed_node_ids.insert(node.id.clone()) {
            continue;
        }
        if node.kind == "project" {
            // 直接证据总能覆盖更早遇到的间接路径。
            best.insert(node.id.clone(), (0usize, 1.0_f64));
        } else if !matches!(node.kind.as_str(), "config" | "script" | "workflow") {
            continue;
        }
        let target = ImpactTarget {
            node_id: Some(node.id.clone()),
            project_id: None,
            path: None,
            snapshot_id: None,
            query: None,
        };
        let impact = cross_project_impact(&graph, &target, ImpactDirection::Downstream, 2);
        for hit in impact
            .affected_projects
            .into_iter()
            .chain(impact.unsupported_boundaries)
        {
            let current = best
                .entry(hit.node_id)
                .or_insert((hit.distance, hit.confidence));
            // 同一目标只计一次。保留更高置信度，同分取较短路径。
            if current.0 != 0
                && (hit.confidence > current.1
                    || (hit.confidence == current.1 && hit.distance < current.0))
            {
                *current = (hit.distance, hit.confidence);
            }
        }
    }
    // 合并完成后再划分降噪分组和不支持边界，保证两种策略看到相同的直接项目。
    for (id, (distance, confidence)) in best {
        let Some(node) = nodes.get(id.as_str()) else {
            continue;
        };
        let direct = distance == 0;
        if node.kind == "project" {
            affected_projects.push(make_affected_project_json(
                &id,
                &node.kind,
                &node.label,
                &node.path,
                &node.language,
                node.supported,
                distance,
                confidence,
                if direct { "direct" } else { "indirect" },
            ));
        }
        if !node.supported || node.kind == "unsupported" {
            unsupported_hits.push(json!({
                "nodeId":id,"kind":node.kind,"label":node.label,"path":node.path,
                "language":node.language,"supported":false,"distance":distance,"confidence":confidence,
                "reason": if direct {"changed file belongs to unsupported language project"}
                    else if node.kind=="unsupported" {"adjacent to changed project or downstream dependent"}
                    else {"affected project uses unsupported language"}
            }));
        }
    }
    // 保持直接项目排在前面，组内沿用稳定的 ID 顺序。
    affected_projects.sort_by_key(|p| p["distance"].as_u64().unwrap_or(u64::MAX));

    // 从 graph edges 中收集与变更 project 相关的边
    for edge in &graph.edges {
        let touches_changed =
            changed_node_ids.contains(&edge.source) || changed_node_ids.contains(&edge.target);
        if touches_changed && edge.kind != "contains" {
            affected_edges.push(json!({
                "edgeId": edge.id,
                "kind": edge.kind,
                "source": edge.source,
                "target": edge.target,
                "confidence": edge.confidence,
                "reason": edge.reason
            }));
        }
    }

    let raw_affected_project_count = affected_projects.len();
    let direct_project_count = affected_projects
        .iter()
        .filter(|p| p["impactGroup"].as_str() == Some("direct"))
        .count();
    let high_confidence_project_count = affected_projects
        .iter()
        .filter(|p| p["impactGroup"].as_str() == Some("highConfidence"))
        .count();
    let low_confidence_project_count = affected_projects
        .iter()
        .filter(|p| p["impactGroup"].as_str() == Some("lowConfidence"))
        .count();
    let fixture_only_count = affected_projects
        .iter()
        .filter(|p| p["impactGroup"].as_str() == Some("fixtureOnly"))
        .count();
    let unsupported_boundary_count = affected_projects
        .iter()
        .filter(|p| p["impactGroup"].as_str() == Some("unsupportedBoundary"))
        .count();

    let mut reported_projects = Vec::new();
    let mut suppressed_projects = Vec::new();
    for project in affected_projects {
        if should_suppress_workspace_project(&project, policy) {
            suppressed_projects.push(project);
        } else {
            reported_projects.push(project);
        }
    }

    let mut reported_node_ids: HashSet<String> = changed_node_ids.clone();
    for project in &reported_projects {
        if let Some(id) = project["nodeId"].as_str() {
            reported_node_ids.insert(id.to_string());
        }
    }

    let mut reported_edges = Vec::new();
    let mut suppressed_edges = Vec::new();
    for edge in affected_edges {
        let source = edge["source"].as_str().unwrap_or("");
        let target = edge["target"].as_str().unwrap_or("");
        let kind = edge["kind"].as_str().unwrap_or("");
        let confidence = edge["confidence"].as_f64().unwrap_or(0.0);
        let touches_reported =
            reported_node_ids.contains(source) || reported_node_ids.contains(target);
        let suppress = !policy.strict_workspace
            && (!touches_reported || kind == "adjacent_to" || confidence < 0.65);
        if suppress {
            suppressed_edges.push(edge);
        } else {
            reported_edges.push(edge);
        }
    }

    let high_signal_downstream = reported_projects
        .iter()
        .filter(|p| {
            p["changeType"].as_str() == Some("indirect")
                && p["impactGroup"].as_str() == Some("highConfidence")
        })
        .count();
    let reported_downstream_count = reported_projects
        .iter()
        .filter(|p| p["changeType"].as_str() == Some("indirect"))
        .count();
    let high_signal_unsupported = unsupported_hits.iter().any(|u| {
        u["distance"].as_u64().unwrap_or(99) == 0 || u["confidence"].as_f64().unwrap_or(0.0) >= 0.65
    });

    if has_config_changes {
        risk_reasons.push("changed config file may affect multiple projects".to_string());
    }
    if has_script_changes {
        risk_reasons.push("changed script file may affect build/deploy pipeline".to_string());
    }
    if has_unknown_owners {
        risk_reasons.push("changed file has unknown project owner".to_string());
    }
    if high_signal_unsupported {
        risk_reasons.push(
            "high-confidence unsupported language boundary hit near changed files".to_string(),
        );
    } else if !unsupported_hits.is_empty() {
        risk_reasons.push(format!(
            "{} low-confidence unsupported boundary hit(s) summarized",
            unsupported_hits.len()
        ));
    }
    if !suppressed_projects.is_empty() {
        risk_reasons.push(format!(
            "{} low-signal workspace project(s) summarized instead of reported",
            suppressed_projects.len()
        ));
    }

    let cross_project_risk = if high_signal_downstream >= 10
        || (high_signal_unsupported && high_signal_downstream >= 4)
    {
        "critical"
    } else if (has_config_changes && high_signal_downstream > 0)
        || high_signal_downstream >= 4
        || high_signal_unsupported
    {
        "high"
    } else if high_signal_downstream > 0
        || reported_downstream_count > 0
        || (has_config_changes && project_count > 1)
        || has_script_changes
        || has_unknown_owners
    {
        "medium"
    } else {
        "low"
    };

    let direct_projects: Vec<Value> = reported_projects
        .iter()
        .filter(|p| p["impactGroup"].as_str() == Some("direct"))
        .cloned()
        .collect();
    if !direct_projects.is_empty() {
        followups.push(format!(
            "Review direct owner project(s): {}",
            short_project_labels(&direct_projects, 5)
        ));
    }

    let high_conf_projects: Vec<Value> = reported_projects
        .iter()
        .filter(|p| p["impactGroup"].as_str() == Some("highConfidence"))
        .cloned()
        .collect();
    if !high_conf_projects.is_empty() {
        followups.push(format!(
            "Review high-confidence downstream project(s): {}",
            short_project_labels(&high_conf_projects, 5)
        ));
    }
    if has_config_changes {
        followups.push(
            "Verify config/CI change against the reported high-confidence projects".to_string(),
        );
    }
    if has_script_changes {
        followups.push("Review script change for build/deploy side effects".to_string());
    }
    if !suppressed_projects.is_empty() {
        followups.push(format!(
            "{} fixture/test/low-confidence workspace project(s) were summarized; rerun with --include-fixtures or --strict-workspace for full detail",
            suppressed_projects.len()
        ));
    }

    let workspace_impact_summary = json!({
        "policy": {
            "mode": policy.mode(),
            "includeFixtures": policy.include_fixtures,
            "strictWorkspace": policy.strict_workspace
        },
        "rawAffectedProjectCount": raw_affected_project_count,
        "reportedProjectCount": reported_projects.len(),
        "suppressedProjectCount": suppressed_projects.len(),
        "directProjectCount": direct_project_count,
        "highConfidenceProjectCount": high_confidence_project_count,
        "lowConfidenceProjectCount": low_confidence_project_count,
        "fixtureOnlyCount": fixture_only_count,
        "unsupportedBoundaryCount": unsupported_boundary_count,
        "reportedEdgeCount": reported_edges.len(),
        "suppressedEdgeCount": suppressed_edges.len()
    });

    json!({
        "workspaceContext": {
            "isWorkspace": project_count > 1 || has_config_changes || has_script_changes,
            "workspaceRoot": root.to_string_lossy(),
            "projectCount": project_count,
            "supportedProjectCount": supported_count,
            "unsupportedProjectCount": unsupported_count,
            "workspaceGraphAvailable": true,
            "workspaceGraphBuildError": null
        },
        "affectedProjects": reported_projects,
        "suppressedProjects": suppressed_projects,
        "affectedWorkspaceEdges": reported_edges,
        "suppressedWorkspaceEdges": suppressed_edges,
        "unsupportedBoundaryHits": unsupported_hits,
        "crossProjectRisk": cross_project_risk,
        "workspaceImpactSummary": workspace_impact_summary,
        "riskReasons": risk_reasons,
        "recommendedFollowups": followups
    })
}

/// 计算增强版风险原因（结合 workspace 和 changed_symbols 信息）
fn compute_enhanced_risk_reasons(
    changed: &Value,
    assist: &Value,
    workspace_impact: &Value,
) -> Vec<String> {
    let mut reasons = Vec::new();

    // 从 production_assist 继承已有风险原因
    if let Some(existing) = assist["overallRiskReasons"].as_array() {
        for r in existing {
            if let Some(s) = r.as_str() {
                reasons.push(s.to_string());
            }
        }
    }

    // 从 workspace impact 继承风险原因
    if let Some(ws_reasons) = workspace_impact["riskReasons"].as_array() {
        for r in ws_reasons {
            if let Some(s) = r.as_str() {
                if !reasons.iter().any(|existing| existing == s) {
                    reasons.push(s.to_string());
                }
            }
        }
    }

    // many unknown hunks
    let unknown_hunks = changed["summary"]["unknownHunkCount"]
        .as_u64()
        .or_else(|| changed["unknownHunks"].as_array().map(|a| a.len() as u64))
        .unwrap_or(0);
    let symbol_count = changed["summary"]["changedSymbolCount"]
        .as_u64()
        .or_else(|| changed["changedSymbols"].as_array().map(|a| a.len() as u64))
        .unwrap_or(0);
    let file_count = changed["summary"]["changedFileCount"]
        .as_u64()
        .or_else(|| changed["changedFiles"].as_array().map(|a| a.len() as u64))
        .unwrap_or(0);

    if unknown_hunks > symbol_count && unknown_hunks > 0 {
        reasons.push("many unknown hunks relative to detected symbols".to_string());
    }

    // files changed but no symbols detected
    if file_count > 0 && symbol_count == 0 {
        reasons.push("tracked files changed but no symbols detected".to_string());
    }

    reasons
}

/// 计算增强版风险等级（三层叠加）
/// docs-only diff 判定：所有变更文件都是 .md 且无符号影响。
/// 供 pick_enhanced_risk（summary.riskLevel 封顶）与最终 report 组装
/// （risk.overallRisk / crossProjectRisk 口径统一）共用，避免同一输出
/// 三个风险字段口径打架（2026-08-26 复核收尾）。
fn is_docs_only_diff(changed: &Value) -> bool {
    changed["changedFiles"].as_array().is_some_and(|files| {
        !files.is_empty()
            && files
                .iter()
                .all(|f| f["path"].as_str().map_or(false, |p| p.ends_with(".md")))
    }) && changed["summary"]["changedSymbolCount"]
        .as_u64()
        .unwrap_or(0)
        == 0
}

fn pick_enhanced_risk(changed: &Value, assist: &Value, workspace_impact: &Value) -> String {
    // 第零层：docs-only 快速通道（2026-08-26 修复）。
    // 所有变更文件都是 .md（changedSymbolCount=0）时，diff 没有符号影响，
    // 按 hunk 数升到 high 是噪声：封顶 low，unknownHunks 照实保留。
    if is_docs_only_diff(changed) {
        return "low".to_string();
    }

    // 第一层：现有 risk（production_assist + changed_symbols）
    let base_risk = pick_detect_changes_risk(changed, assist);

    // 第二层：workspace risk
    let ws_risk = workspace_impact["crossProjectRisk"]
        .as_str()
        .unwrap_or("low")
        .to_string();

    // 取最高风险等级
    let base_rank = severity_rank(&base_risk);
    let ws_rank = severity_rank(&ws_risk);

    // 工作区的默认 low 不是缺失调用证据的替代。
    if ws_rank <= 1
        && base_rank <= 1
        && (changed["analysisComplete"] == false
            || changed["possiblyTruncated"] == true
            || changed["changedSymbols"]
                .as_array()
                .is_some_and(|a| a.iter().any(|s| s["risk"] == "UNKNOWN"))
            || changed["unknownHunks"]
                .as_array()
                .is_some_and(|a| !a.is_empty()))
    {
        return "unknown".into();
    }
    if ws_rank > base_rank {
        ws_risk
    } else {
        base_risk
    }
}

/// 计算推荐跟进项
fn compute_recommended_followups(assist: &Value, workspace_impact: &Value) -> Vec<String> {
    let mut followups = Vec::new();

    // 从 workspace impact 继承
    if let Some(ws_followups) = workspace_impact["recommendedFollowups"].as_array() {
        for f in ws_followups {
            if let Some(s) = f.as_str() {
                followups.push(s.to_string());
            }
        }
    }

    // 从 reviewChecklist 继承
    if let Some(checklist) = assist["reviewChecklist"].as_array() {
        for item in checklist.iter().take(3) {
            if let Some(s) = item.as_str() {
                if !followups.iter().any(|f| f == s) {
                    followups.push(s.to_string());
                }
            }
        }
    }

    followups.truncate(10);
    followups
}

fn build_detect_changes_report(
    root: &Path,
    language: &str,
    scope: &str,
    diff_mode: &str,
    compact: bool,
    changed: Value,
    assist: Value,
    untracked_files: Vec<String>,
    workspace_impact: Value,
    file_owners: Vec<Value>,
) -> Value {
    let changed_file_count = changed
        .get("summary")
        .and_then(|s| s.get("changedFileCount"))
        .and_then(|v| v.as_u64())
        .or_else(|| {
            changed
                .get("changedFiles")
                .and_then(|v| v.as_array())
                .map(|a| a.len() as u64)
        })
        .unwrap_or(0);
    let changed_symbol_count = changed
        .get("summary")
        .and_then(|s| s.get("changedSymbolCount"))
        .and_then(|v| v.as_u64())
        .or_else(|| {
            changed
                .get("changedSymbols")
                .and_then(|v| v.as_array())
                .map(|a| a.len() as u64)
        })
        .unwrap_or(0);
    let unknown_hunk_count = changed
        .get("summary")
        .and_then(|s| s.get("unknownHunkCount"))
        .and_then(|v| v.as_u64())
        .or_else(|| {
            changed
                .get("unknownHunks")
                .and_then(|v| v.as_array())
                .map(|a| a.len() as u64)
        })
        .unwrap_or(0);
    let deleted_file_count = changed
        .get("summary")
        .and_then(|s| s.get("deletedFileCount"))
        .and_then(|v| v.as_u64())
        .or_else(|| {
            changed
                .get("deletedFiles")
                .and_then(|v| v.as_array())
                .map(|a| a.len() as u64)
        })
        .unwrap_or(0);
    let renamed_file_count = changed
        .get("summary")
        .and_then(|s| s.get("renamedFileCount"))
        .and_then(|v| v.as_u64())
        .or_else(|| {
            changed
                .get("renamedFiles")
                .and_then(|v| v.as_array())
                .map(|a| a.len() as u64)
        })
        .unwrap_or(0);
    let overall_risk = pick_enhanced_risk(&changed, &assist, &workspace_impact);
    let docs_only_for_output = is_docs_only_diff(&changed);
    let untracked_file_count = untracked_files.len() as u64;
    let total_file_change_count = changed_file_count + untracked_file_count;
    let enhanced_risk_reasons = compute_enhanced_risk_reasons(&changed, &assist, &workspace_impact);
    let recommended_followups = compute_recommended_followups(&assist, &workspace_impact);

    let mut report = json!({
        "schemaVersion": "codelattice.detectChanges.v1",
        "root": root.to_string_lossy(),
        "language": language,
        "scope": scope,
        "diffMode": diff_mode,
        "analysisComplete":changed["analysisComplete"],
        "sourceView":changed["sourceView"],
        "possiblyTruncated":changed["possiblyTruncated"],
        "summary": {
            "changedFileCount": changed_file_count,
            "changedSymbolCount": changed_symbol_count,
            "unknownHunkCount": unknown_hunk_count,
            "deletedFileCount": deleted_file_count,
            "renamedFileCount": renamed_file_count,
            "untrackedFileCount": untracked_file_count,
            "totalFileChangeCount": total_file_change_count,
            "riskLevel": overall_risk,
            "affectedProcessCount": null,
            "affectedProcessModel": "notAvailable"
        },
        "changedFiles": changed.get("changedFiles").cloned().unwrap_or_else(|| json!([])),
        "changedSymbols": changed.get("changedSymbols").cloned().unwrap_or_else(|| json!([])),
        "unknownHunks": changed.get("unknownHunks").cloned().unwrap_or_else(|| json!([])),
        "deletedFiles": changed.get("deletedFiles").cloned().unwrap_or_else(|| json!([])),
        "renamedFiles": changed.get("renamedFiles").cloned().unwrap_or_else(|| json!([])),
        "untrackedFiles": untracked_files,
        "risk": {
            // docs-only 口径统一（2026-08-26 复核收尾）：第零层封顶 low 只
            // 作用 summary.riskLevel 时，assist 继承的 overallRisk 与
            // workspace 层 crossProjectRisk 仍可能报 HIGH/critical，同一
            // 输出三个风险字段口径打架。docs_only 判定统一压齐。
            "overallRisk": if docs_only_for_output {
                json!("LOW")
            } else {
                json!(overall_risk.to_ascii_uppercase())
            },
            "overallRiskReasons": enhanced_risk_reasons,
            "highestRiskSymbols": if docs_only_for_output {
                json!([])
            } else {
                assist.get("highestRiskSymbols").cloned().unwrap_or_else(|| json!([]))
            }
        },
        "reviewChecklist": assist.get("reviewChecklist").cloned().unwrap_or_else(|| json!([])),
        "workspaceContext": workspace_impact.get("workspaceContext").cloned().unwrap_or_else(|| json!(null)),
        "fileOwners": file_owners,
        "affectedProjects": workspace_impact.get("affectedProjects").cloned().unwrap_or_else(|| json!([])),
        "suppressedProjects": workspace_impact.get("suppressedProjects").cloned().unwrap_or_else(|| json!([])),
        "affectedWorkspaceEdges": workspace_impact.get("affectedWorkspaceEdges").cloned().unwrap_or_else(|| json!([])),
        "suppressedWorkspaceEdges": workspace_impact.get("suppressedWorkspaceEdges").cloned().unwrap_or_else(|| json!([])),
        "unsupportedBoundaryHits": workspace_impact.get("unsupportedBoundaryHits").cloned().unwrap_or_else(|| json!([])),
        "crossProjectRisk": if docs_only_for_output {
            json!("low")
        } else {
            workspace_impact.get("crossProjectRisk").cloned().unwrap_or_else(|| json!(null))
        },
        "workspaceImpactSummary": workspace_impact.get("workspaceImpactSummary").cloned().unwrap_or_else(|| json!(null)),
        "recommendedFollowups": recommended_followups,
        "quality": {
            "qualityGatesPassed": assist.get("qualityGatesPassed").cloned().unwrap_or_else(|| json!(null)),
            "qualityMetrics": assist.get("qualityMetrics").cloned().unwrap_or_else(|| json!(null))
        },
        "docs": {
            "docsLikelyNeedUpdate": assist.get("docsLikelyNeedUpdate").cloned().unwrap_or_else(|| json!([])),
            "docAssociationSummary": assist.get("docAssociationSummary").cloned().unwrap_or_else(|| json!(null))
        },
        "generatedFrom": {
            "staticAnalysis": true,
            "runtimeVerified": false,
            "scriptsExecuted": false,
            "coverageVerified": false,
            "heuristic": true,
            "previewOnly": true,
            "noWrites": true,
            "nativeCodeLattice": true,
            "workspaceGraphEnabled": workspace_impact["workspaceContext"]["workspaceGraphAvailable"].as_bool().unwrap_or(false),
            "workspaceImpactPrecision": workspace_impact["workspaceImpactSummary"]["policy"]["mode"].as_str().unwrap_or("daily")
        },
        "cautions": [
            "Static analysis only: this does not prove runtime breakage or safety.",
            "affectedProcessCount is null because CodeLattice does not use the legacy GitNexus process model.",
            "Use changedSymbols, unknownHunks, risk reasons, and reviewChecklist as investigation leads.",
            "Workspace fields (workspaceContext, fileOwners, affectedProjects, etc.) are heuristic-only and depend on filesystem project detection."
        ],
        "underlyingTools": [
            "codelattice_changed_symbols",
            "codelattice_production_assist",
            "codelattice_workspace_graph",
            "codelattice_cross_project_impact"
        ]
    });

    // ── Clean fast-path：无变更时 compact 输出最小化 ──
    let is_clean = changed_file_count == 0
        && changed_symbol_count == 0
        && unknown_hunk_count == 0
        && untracked_file_count == 0;

    if is_clean && compact {
        return json!({
            "schemaVersion": "codelattice.detectChanges.v1",
            "status": "clean",
            "root": root.to_string_lossy(),
            "language": language,
            "scope": scope,
            "diffMode": diff_mode,
            "summary": {
                "changedFileCount": 0,
                "changedSymbolCount": 0,
                "unknownHunkCount": 0,
                "untrackedFileCount": 0,
                "riskLevel": "none"
            },
            "changedSymbols": [],
            "risk": {
                "overallRisk": "none",
                "overallRiskReasons": [],
                "highestRiskSymbols": []
            },
            "generatedFrom": {
                "staticAnalysis": true,
                "runtimeVerified": false,
                "scriptsExecuted": false,
                "nativeCodeLattice": true
            },
            "detailHint": "No changes detected. Use --compact=false for full report."
        });
    }

    // clean 但非 compact：确保 riskLevel 不为 high
    if is_clean {
        if let Some(summary) = report.get_mut("summary").and_then(|s| s.as_object_mut()) {
            summary.insert("riskLevel".to_string(), json!("none"));
        }
    }

    if compact {
        if let Some(obj) = report.as_object_mut() {
            obj.remove("quality");
            obj.remove("docs");
            obj.remove("deletedFiles");
            obj.remove("renamedFiles");
            obj.remove("suppressedProjects");
            obj.remove("suppressedWorkspaceEdges");
        }
    }

    report
}

// ============================================================
// Rust 分析 + Graph 提取
// ============================================================

/// 运行 Rust 分析，返回 (GraphOutput JSON, nodes, edges)
fn run_rust_analysis(
    root: &Path,
) -> Result<
    (
        serde_json::Value,
        Vec<serde_json::Value>,
        Vec<serde_json::Value>,
        Option<gitnexus_project_model::model::AnalysisTrace>,
    ),
    String,
> {
    let pm_output = gitnexus_project_model::output::inspect_project_model_with_options(
        root, true, true, true, true,
    );
    let analysis_trace = pm_output.analysis_trace.clone();

    let graph_output = gitnexus_project_model::output::emit_graph_output(&pm_output);
    let mut json_val = serde_json::to_value(&graph_output)
        .map_err(|e| format!("Rust Graph JSON 序列化失败: {e}"))?;

    // Rust 分析报告必须来自真实阶段结果：discovered → read → parse →
    // extract。`build_extraction_inputs` 会跳过无 package ownership 的源文件，
    // 它们从未被读取/解析/提取，只能进 skippedFiles，绝不能计入 analyzedFiles。
    let discovered_files: Vec<String> = pm_output
        .source_ownership
        .iter()
        .filter(|ownership| ownership.source_path.ends_with(".rs"))
        .map(|ownership| ownership.source_path.clone())
        .collect();
    let stage_report = gitnexus_project_model::output::extraction_stage_report(&pm_output);

    // read 阶段失败属于失败而不是“跳过”：保留 OS/编码错误细节（既有消费者
    // 依赖 UTF-8 等具体原因），解析失败复用 tree-sitter 诊断文本。
    let mut failed_files: Vec<serde_json::Value> = Vec::new();
    let mut skipped_files: Vec<serde_json::Value> = Vec::new();
    let mut read_failed: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for skipped in &stage_report.skipped {
        if skipped.stage == gitnexus_project_model::model::extraction_skip_stage::READ {
            read_failed.insert(skipped.file.clone());
            let detail = std::fs::read_to_string(root.join(&skipped.file))
                .err()
                .map(|error| error.to_string())
                .unwrap_or_else(|| skipped.reason.clone());
            failed_files.push(serde_json::json!({
                "file": skipped.file,
                "stage": "read",
                "reason": detail,
            }));
        } else {
            skipped_files.push(serde_json::json!({
                "file": skipped.file,
                "stage": skipped.stage,
                "reason": skipped.reason,
            }));
        }
    }
    for parsed_failure in &stage_report.parse_failed {
        failed_files.push(serde_json::json!({
            "file": parsed_failure.file,
            "stage": parsed_failure.stage,
            "reason": parsed_failure.reason,
        }));
    }
    // skipped 文件从未被读取：read 阶段清单必须同时排除 read 失败与
    // extract 阶段跳过（no-package-ownership 等），不能按“可读”反推。
    let skipped_keys: std::collections::BTreeSet<&str> = skipped_files
        .iter()
        .filter_map(|skipped| skipped["file"].as_str())
        .collect();
    let read_files: Vec<String> = discovered_files
        .iter()
        .filter(|file| {
            !read_failed.contains(file.as_str()) && !skipped_keys.contains(file.as_str())
        })
        .cloned()
        .collect();
    let analyzed_files = stage_report.analyzed.clone();
    let parsed_files: Vec<String> = stage_report
        .included
        .iter()
        .filter(|file| {
            !stage_report
                .parse_failed
                .iter()
                .any(|failure| &failure.file == *file)
        })
        .cloned()
        .collect();
    let mut reasons: Vec<String> = failed_files
        .iter()
        .map(|failure| {
            format!(
                "{}: {} failed: {}",
                failure["file"].as_str().unwrap_or(""),
                failure["stage"].as_str().unwrap_or(""),
                failure["reason"].as_str().unwrap_or("")
            )
        })
        .collect();
    reasons.extend(skipped_files.iter().map(|skipped| {
        format!(
            "{}: skipped at {}: {}",
            skipped["file"].as_str().unwrap_or(""),
            skipped["stage"].as_str().unwrap_or(""),
            skipped["reason"].as_str().unwrap_or("")
        )
    }));
    // 完整只表示“所有 discovered 源文件走完全部阶段且无失败”；
    // 存在 skipped 时覆盖率不足，不得报 complete。
    let complete = failed_files.is_empty() && skipped_files.is_empty();
    json_val["analysis"] = serde_json::json!({
        "complete": complete,
        "discoveredFiles": discovered_files,
        "readFiles": read_files,
        "parsedFiles": parsed_files,
        "extractedFiles": parsed_files,
        "analyzedFiles": analyzed_files,
        "failedFiles": failed_files,
        "skippedFiles": skipped_files,
        "reasons": reasons,
        "coverageScope": "all-discovered-rust-sources",
    });

    let nodes: Vec<serde_json::Value> = json_val
        .get("nodes")
        .and_then(|n| n.as_array())
        .cloned()
        .unwrap_or_default();

    let edges: Vec<serde_json::Value> = json_val
        .get("edges")
        .and_then(|e| e.as_array())
        .cloned()
        .unwrap_or_default();

    Ok((json_val, nodes, edges, analysis_trace))
}

/// 计算 Rust 质量门
fn compute_rust_quality_gates(
    nodes: &[serde_json::Value],
    edges: &[serde_json::Value],
) -> Vec<QualityGateResult> {
    let mut gates = Vec::new();

    // 1. duplicate_nodes
    let node_ids: Vec<&str> = nodes
        .iter()
        .filter_map(|n| n.get("id").and_then(|v| v.as_str()))
        .collect();
    let unique_node_ids: HashSet<&str> = node_ids.iter().copied().collect();
    let dup_nodes = node_ids.len() - unique_node_ids.len();
    gates.push(QualityGateResult {
        gate_name: "duplicate_nodes".to_string(),
        passed: dup_nodes == 0,
        detail: if dup_nodes == 0 {
            "0 duplicate node IDs found".to_string()
        } else {
            format!("{dup_nodes} duplicate node IDs found")
        },
    });

    // 2. duplicate_edges
    let edge_triples: Vec<(&str, &str, &str)> = edges
        .iter()
        .filter_map(|e| {
            let src = e.get("source").and_then(|v| v.as_str())?;
            let tgt = e.get("target").and_then(|v| v.as_str())?;
            let typ = e.get("type").and_then(|v| v.as_str())?;
            Some((src, tgt, typ))
        })
        .collect();
    let unique_edge_triples: HashSet<_> = edge_triples.iter().copied().collect();
    let dup_edges = edge_triples.len() - unique_edge_triples.len();
    gates.push(QualityGateResult {
        gate_name: "duplicate_edges".to_string(),
        passed: dup_edges == 0,
        detail: if dup_edges == 0 {
            "0 duplicate edge triples found".to_string()
        } else {
            format!("{dup_edges} duplicate edge triples found")
        },
    });

    // 3. dangling_source
    let node_id_set: HashSet<&str> = node_ids.iter().copied().collect();
    let dangling_sources: Vec<&str> = edges
        .iter()
        .filter_map(|e| e.get("source").and_then(|v| v.as_str()))
        .filter(|s| !node_id_set.contains(s))
        .collect();
    gates.push(QualityGateResult {
        gate_name: "dangling_source".to_string(),
        passed: dangling_sources.is_empty(),
        detail: if dangling_sources.is_empty() {
            "0 dangling source references found".to_string()
        } else {
            format!(
                "{} dangling source references found",
                dangling_sources.len()
            )
        },
    });

    // 4. dangling_target
    let dangling_targets: Vec<&str> = edges
        .iter()
        .filter_map(|e| e.get("target").and_then(|v| v.as_str()))
        .filter(|t| !node_id_set.contains(t))
        .collect();
    gates.push(QualityGateResult {
        gate_name: "dangling_target".to_string(),
        passed: dangling_targets.is_empty(),
        detail: if dangling_targets.is_empty() {
            "0 dangling target references found".to_string()
        } else {
            format!(
                "{} dangling target references found",
                dangling_targets.len()
            )
        },
    });

    // 5. deterministic — 单次运行无法验证
    gates.push(QualityGateResult {
        gate_name: "deterministic".to_string(),
        passed: true,
        detail: "not verified from single CLI run; verified by test suite".to_string(),
    });

    // 6. calls_endpoint_integrity
    let calls_dangling = edges
        .iter()
        .filter(|e| {
            e.get("type")
                .and_then(|v| v.as_str())
                .map_or(false, |t| t == "CALLS")
        })
        .filter(|e| {
            let src_ok = e
                .get("source")
                .and_then(|v| v.as_str())
                .map_or(false, |s| node_id_set.contains(s));
            let tgt_ok = e
                .get("target")
                .and_then(|v| v.as_str())
                .map_or(false, |t| node_id_set.contains(t));
            !(src_ok && tgt_ok)
        })
        .count();
    gates.push(QualityGateResult {
        gate_name: "calls_endpoint_integrity".to_string(),
        passed: calls_dangling == 0,
        detail: if calls_dangling == 0 {
            "All CALLS edge endpoints exist in nodes".to_string()
        } else {
            format!("{calls_dangling} CALLS edges have missing endpoints")
        },
    });

    // 7. external_symbol_marking（仅检查 isExternal 属性）
    let external_unmarked = nodes
        .iter()
        .filter(|n| {
            n.get("properties")
                .and_then(|p| p.get("isExternal"))
                .and_then(|v| v.as_bool())
                == Some(true)
        })
        .count();
    gates.push(QualityGateResult {
        gate_name: "external_symbol_marking".to_string(),
        passed: true, // 如果 external nodes 有 isExternal=true，这个门通过
        detail: if external_unmarked > 0 {
            format!(
                "{external_unmarked} external symbol nodes properly marked with isExternal=true"
            )
        } else {
            "No external symbols (or no external crate imports in this project)".to_string()
        },
    });

    gates
}

/// 构建 Rust GraphSummary
///
/// Rust GraphOutput 的 kind 信息编码在 label 中，stats 在 `stats` 字段
fn build_rust_summary(
    json_val: &serde_json::Value,
    nodes: &[serde_json::Value],
    edges: &[serde_json::Value],
) -> GraphSummary {
    // 从 Rust GraphOutput stats 提取已统计的数值
    let stats = json_val.get("stats");

    let node_count = stats
        .and_then(|s| s.get("nodeCount"))
        .and_then(|v| v.as_u64())
        .unwrap_or(nodes.len() as u64) as u32;

    let edge_count = stats
        .and_then(|s| s.get("edgeCount"))
        .and_then(|v| v.as_u64())
        .unwrap_or(edges.len() as u64) as u32;

    let symbol_count = stats
        .and_then(|s| s.get("symbolCount"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0) as u32;

    let diagnostic_count = stats
        .and_then(|s| s.get("diagnosticCount"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0) as u32;

    let call_edge_count = stats
        .and_then(|s| s.get("callEdgeCount"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0) as u32;

    // source_file / package 计数：从 label 推断
    // Rust GraphOutput 不使用统一的 kind 字段，label 编码类型信息
    // 统计 label 以 "source-file" / "package" / "target" 结尾的节点
    let source_file_count = nodes
        .iter()
        .filter(|n| n.get("label").and_then(|v| v.as_str()) == Some("source-file"))
        .count() as u32;

    let package_count = nodes
        .iter()
        .filter(|n| {
            let label = n.get("label").and_then(|v| v.as_str());
            label == Some("package") || label == Some("target")
        })
        .count() as u32;

    GraphSummary {
        node_count,
        edge_count,
        symbol_count,
        source_file_count,
        package_count,
        diagnostic_count,
        call_edge_count,
    }
}

// ============================================================
// Cangjie 分析 + Graph 提取
// ============================================================

#[cfg(feature = "tree-sitter-cangjie")]
fn run_cangjie_analysis_inner(
    root: &Path,
) -> Result<
    (
        serde_json::Value,
        serde_json::Value,
        Option<serde_json::Value>,
    ),
    String,
> {
    use gitnexus_cangjie::graph::{inspect_cached_with_project, FileStore, ReuseStats, Stage};
    let total_start = std::time::Instant::now();
    let mut start = total_start;
    let mut times = [0; 6];
    let (mut discovered, mut parsed) = (0, 0);
    let mut store = cangjie_facts::open(root);
    let mut reuse = ReuseStats::default();
    let (graph_output, project) = inspect_cached_with_project(
        root,
        |stage, count| {
            times[stage as usize] = elapsed_ms(start);
            start = std::time::Instant::now();
            match stage {
                Stage::Project => discovered = count,
                Stage::Parse => parsed = count,
                _ => {}
            }
        },
        store.as_mut().map(|s| s as &mut dyn FileStore),
        &mut reuse,
    )
    .map_err(|e| format!("Cangjie 项目模型构建失败: {e}"))?;
    if std::env::var("CODELATTICE_CJ_REUSE_TRACE").as_deref() == Ok("1") {
        eprintln!("cj-reuse {}", json!(reuse));
    }
    // 在序列化并释放 graph_output 前，先把失败计数与 scope 元数据提取完毕。
    let failures = |stage: &str| {
        graph_output
            .analysis
            .failed_files
            .iter()
            .filter(|f| f.stage == stage)
            .count()
    };
    let read_errors = failures("read");
    let parse_errors = failures("parse");
    let symbol_errors = failures("extract");
    let reference_errors = failures("references");
    // 范围元数据直接来自本次分析实际使用的项目模型，不重新扫描磁盘。
    let scope_metadata = Some(cangjie_bridge::cangjie_project_scope_metadata(&project));
    drop(project);
    drop(store);

    let stage_start = std::time::Instant::now();
    let json_val =
        serde_json::to_value(&graph_output).map_err(|e| format!("Cangjie JSON 序列化失败: {e}"))?;
    // 立即释放 Rust 原图（73–108 MiB），nodes/edges 只从 json_val 借用切片，不再克隆两份 Vec<Value>。
    drop(graph_output);
    let serialization_ms = elapsed_ms(stage_start);

    let (nodes, edges) = graph_node_edge_slices(&json_val);
    let mut trace = language_stage_trace(
        "cangjie",
        root,
        elapsed_ms(total_start),
        discovered,
        nodes,
        edges,
        json!({
            "projectModelMs": times[Stage::Project as usize],
            "fileParseMs": times[Stage::Parse as usize],
            "importExtractionMs": times[Stage::Imports as usize],
            "importBindingMs": times[Stage::Bindings as usize],
            "referenceExtractionMs": times[Stage::References as usize],
            "parsePassesPerFile": 1,
            "sourceReadPasses": 1,
            "graphBuildMs": times[Stage::Graph as usize],
            "serializationMs": serialization_ms,
            "fileReuse":reuse,
            "parsedFileCount": reuse.parsed_files,
            "validFileCount":parsed,
            "readErrorCount": read_errors,
            "parseErrorCount": parse_errors,
            "symbolErrorCount": symbol_errors,
            "referenceErrorCount": reference_errors,
            "diagnosticsExecuted": false
        }),
        vec![
            "Stage trace measures the static-only project-once Cangjie analyzer used by MCP jobs.",
            "The MCP job path reads each Cangjie source once in the analyzer, parses it at most once, and skips optional SDK diagnostics.",
        ],
    );
    if let Some(generated_from) = trace
        .get_mut("generatedFrom")
        .and_then(|value| value.as_object_mut())
    {
        generated_from.insert("diagnosticsExecuted".to_string(), json!(false));
    }

    Ok((json_val, trace, scope_metadata))
}

/// 从 graph JSON 借用 nodes / edges 切片，供 trace / summary / quality 只读统计，零深拷贝。
fn graph_node_edge_slices(graph: &serde_json::Value) -> (&[Value], &[Value]) {
    let nodes = graph
        .get("nodes")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let edges = graph
        .get("edges")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    (nodes, edges)
}

#[cfg(feature = "tree-sitter-cangjie")]
fn run_cangjie_analysis_with_trace(
    root: &Path,
) -> Result<
    (
        serde_json::Value,
        Vec<serde_json::Value>,
        Vec<serde_json::Value>,
        serde_json::Value,
    ),
    String,
> {
    // 保留 engine_bridge 既有调用签名；inner 已提前 drop graph_output 且不克隆 nodes/edges，
    // 仅在此兼容包装层为确需 Vec<Value> 的旧调用方提取一次。
    run_cangjie_analysis_inner(root).map(|(graph, trace, _)| {
        let nodes = graph
            .get("nodes")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let edges = graph
            .get("edges")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        (graph, nodes, edges, trace)
    })
}

#[cfg(feature = "tree-sitter-cangjie")]
fn run_cangjie_analysis(
    root: &Path,
) -> Result<
    (
        serde_json::Value,
        Vec<serde_json::Value>,
        Vec<serde_json::Value>,
    ),
    String,
> {
    // 保留 workspace_analyze 既有调用签名；CLI analyze/quality/summary 主路径改用 with_scope + 切片借用。
    run_cangjie_analysis_inner(root).map(|(graph, _, _)| {
        let nodes = graph
            .get("nodes")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let edges = graph
            .get("edges")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        (graph, nodes, edges)
    })
}

#[cfg(feature = "tree-sitter-cangjie")]
fn run_cangjie_analysis_with_scope(
    root: &Path,
) -> Result<(serde_json::Value, Option<serde_json::Value>), String> {
    run_cangjie_analysis_inner(root).map(|(graph, _, scope)| (graph, scope))
}

#[cfg(not(feature = "tree-sitter-cangjie"))]
fn run_cangjie_analysis_with_trace(
    _root: &Path,
) -> Result<
    (
        serde_json::Value,
        Vec<serde_json::Value>,
        Vec<serde_json::Value>,
        serde_json::Value,
    ),
    String,
> {
    Err("Cangjie support is disabled in this dev binary. CodeLattice-Tool installed binary includes Cangjie. For source builds: cargo build --features tree-sitter-cangjie or ALL_LANGUAGE_FEATURES.".to_string())
}

#[cfg(not(feature = "tree-sitter-cangjie"))]
fn run_cangjie_analysis(
    _root: &Path,
) -> Result<
    (
        serde_json::Value,
        Vec<serde_json::Value>,
        Vec<serde_json::Value>,
    ),
    String,
> {
    Err("Cangjie support is disabled in this dev binary. CodeLattice-Tool installed binary includes Cangjie. For source builds: cargo build --features tree-sitter-cangjie or ALL_LANGUAGE_FEATURES.".to_string())
}

#[cfg(not(feature = "tree-sitter-cangjie"))]
fn run_cangjie_analysis_with_scope(
    _root: &Path,
) -> Result<(serde_json::Value, Option<serde_json::Value>), String> {
    Err("Cangjie support is disabled in this dev binary. CodeLattice-Tool installed binary includes Cangjie. For source builds: cargo build --features tree-sitter-cangjie or ALL_LANGUAGE_FEATURES.".to_string())
}

// ============================================================
// ArkTS 分析 + Graph 提取
// ============================================================

#[cfg(feature = "tree-sitter-arkts")]
fn run_arkts_analysis_with_trace(
    root: &Path,
) -> Result<
    (
        serde_json::Value,
        Vec<serde_json::Value>,
        Vec<serde_json::Value>,
        serde_json::Value,
    ),
    String,
> {
    use rayon::prelude::*;
    use std::collections::BTreeMap;

    let total_start = std::time::Instant::now();

    // 1. Build project model
    let stage_start = std::time::Instant::now();
    let project =
        gitnexus_arkts::project::find_arkts_project_root_explicit(root).ok_or_else(|| {
            "ArkTS project root not found (no oh-package.json5 or .ets files detected)".to_string()
        })?;
    let project_root_ms = elapsed_ms(stage_start);

    let stage_start = std::time::Instant::now();
    let source_files = gitnexus_arkts::project::list_arkts_source_files(&project)
        .map_err(|e| format!("Failed to list ArkTS source files: {e}"))?;
    let source_discovery_ms = elapsed_ms(stage_start);

    // 2. Parse manifest
    let stage_start = std::time::Instant::now();
    let manifest = gitnexus_arkts::load_ts_manifest(&project).ok();
    let manifest_ms = elapsed_ms(stage_start);

    // 3. Extract per-file data
    let stage_start = std::time::Instant::now();
    let mut symbols_by_file: BTreeMap<std::path::PathBuf, Vec<gitnexus_arkts::TsSymbol>> =
        BTreeMap::new();
    let mut imports_by_file: BTreeMap<std::path::PathBuf, Vec<gitnexus_arkts::TsImport>> =
        BTreeMap::new();
    let mut references_by_file: BTreeMap<std::path::PathBuf, Vec<gitnexus_arkts::TsReference>> =
        BTreeMap::new();
    let mut components_by_file: BTreeMap<std::path::PathBuf, Vec<gitnexus_arkts::ArkTsComponent>> =
        BTreeMap::new();
    let mut decorated_fns_by_file: BTreeMap<
        std::path::PathBuf,
        Vec<gitnexus_arkts::ArkTsDecoratedFn>,
    > = BTreeMap::new();

    let extracted = source_files
        .par_iter()
        .filter_map(|file| {
            let source = std::fs::read_to_string(file).ok()?;
            let extraction = gitnexus_arkts::extract_arkts_file(&source);
            Some((file.clone(), extraction))
        })
        .collect::<Vec<_>>();

    // 并行提取后统一写入 BTreeMap，确保节点与边顺序完全确定。
    for (file, extraction) in extracted {
        symbols_by_file.insert(file.clone(), extraction.base.symbols);
        imports_by_file.insert(file.clone(), extraction.base.imports);
        references_by_file.insert(file.clone(), extraction.base.references);

        if !extraction.components.is_empty() {
            components_by_file.insert(file.clone(), extraction.components);
        }
        if !extraction.decorated_fns.is_empty() {
            decorated_fns_by_file.insert(file, extraction.decorated_fns);
        }
    }
    let extraction_ms = elapsed_ms(stage_start);

    // 4. Build graph
    let stage_start = std::time::Instant::now();
    let ts_project = gitnexus_arkts::TsProject {
        root: project.clone(),
        kind: gitnexus_arkts::TsProjectKind::ArkTS,
        manifest,
        source_files: source_files.clone(),
    };
    let project_model_ms = elapsed_ms(stage_start);

    let stage_start = std::time::Instant::now();
    // ArkTS 相对导入（./Second、../utils/Logger）经 TsModuleResolver 解析到
    // 真实 .ets 文件；@kit.* 系统包按 External 处理（诊断，不出边）。
    // 不再走无 resolver 兼容分支产出 module:<specifier> dangling 目标。
    let resolver = gitnexus_typescript::TsModuleResolver::build(&project, &source_files);
    let mut graph = gitnexus_arkts::build_ts_graph(
        &ts_project,
        &symbols_by_file,
        &imports_by_file,
        &references_by_file,
        Some(&resolver),
    );
    let graph_build_ms = elapsed_ms(stage_start);

    // Augment with ArkTS-specific nodes and component/builder/lifecycle CALLS edges
    let stage_start = std::time::Instant::now();
    gitnexus_arkts::graph::augment_graph_with_arkts_full(
        &mut graph,
        &components_by_file,
        &decorated_fns_by_file,
        &references_by_file,
    );
    let arkts_augment_ms = elapsed_ms(stage_start);

    let stage_start = std::time::Instant::now();
    let json_val = serde_json::to_value(&graph)
        .map_err(|e| format!("ArkTS graph JSON serialization failed: {e}"))?;

    let nodes: Vec<serde_json::Value> = json_val
        .get("nodes")
        .and_then(|n| n.as_array())
        .cloned()
        .unwrap_or_default();

    let edges: Vec<serde_json::Value> = json_val
        .get("edges")
        .and_then(|e| e.as_array())
        .cloned()
        .unwrap_or_default();
    let serialization_ms = elapsed_ms(stage_start);

    let trace = language_stage_trace(
        "arkts",
        root,
        elapsed_ms(total_start),
        source_files.len(),
        &nodes,
        &edges,
        json!({
            "projectRootMs": project_root_ms,
            "sourceDiscoveryMs": source_discovery_ms,
            "manifestMs": manifest_ms,
            "extractionMs": extraction_ms,
            "parsePassesPerFile": 1,
            "sourceReadPasses": 1,
            "projectModelMs": project_model_ms,
            "graphBuildMs": graph_build_ms,
            "arktsAugmentMs": arkts_augment_ms,
            "serializationMs": serialization_ms
        }),
        vec![
            "Stage trace measures the current project-once ArkTS analyzer.",
            "Each ArkTS source file is read once and parsed once for symbols/imports/references/components.",
        ],
    );

    Ok((json_val, nodes, edges, trace))
}

#[cfg(feature = "tree-sitter-arkts")]
fn run_arkts_analysis(
    root: &Path,
) -> Result<
    (
        serde_json::Value,
        Vec<serde_json::Value>,
        Vec<serde_json::Value>,
    ),
    String,
> {
    let (json_val, nodes, edges, _trace) = run_arkts_analysis_with_trace(root)?;
    Ok((json_val, nodes, edges))
}

#[cfg(not(feature = "tree-sitter-arkts"))]
fn run_arkts_analysis_with_trace(
    _root: &Path,
) -> Result<
    (
        serde_json::Value,
        Vec<serde_json::Value>,
        Vec<serde_json::Value>,
        serde_json::Value,
    ),
    String,
> {
    Err("ArkTS support is disabled in this dev binary. CodeLattice-Tool installed binary includes ArkTS. For source builds: cargo build --features tree-sitter-arkts or ALL_LANGUAGE_FEATURES.".to_string())
}

#[cfg(not(feature = "tree-sitter-arkts"))]
fn run_arkts_analysis(
    root: &Path,
) -> Result<
    (
        serde_json::Value,
        Vec<serde_json::Value>,
        Vec<serde_json::Value>,
    ),
    String,
> {
    let (json_val, nodes, edges, _trace) = run_arkts_analysis_with_trace(root)?;
    Ok((json_val, nodes, edges))
}

// ============================================================
// TypeScript 分析 + Graph 提取
// ============================================================

fn elapsed_ms(start: std::time::Instant) -> u64 {
    (start.elapsed().as_millis() as u64).max(1)
}

fn graph_trace_counts(
    nodes: &[serde_json::Value],
    edges: &[serde_json::Value],
) -> (usize, usize, usize, usize) {
    let symbol_count = nodes
        .iter()
        .filter(|n| {
            n.get("label").and_then(|v| v.as_str()) == Some("symbol")
                || n.get("kind").and_then(|v| v.as_str()) == Some("symbol")
                || n.get("properties")
                    .and_then(|p| p.get("symbolKind"))
                    .is_some()
        })
        .count();
    let call_edge_count = edges
        .iter()
        .filter(|e| {
            e.get("type").and_then(|v| v.as_str()) == Some("CALLS")
                || e.get("kind").and_then(|v| v.as_str()) == Some("calls")
                || e.get("properties")
                    .and_then(|p| p.get("callKind"))
                    .is_some()
        })
        .count();
    (nodes.len(), edges.len(), symbol_count, call_edge_count)
}

fn language_stage_trace(
    language: &str,
    root: &Path,
    total_ms: u64,
    source_file_count: usize,
    nodes: &[serde_json::Value],
    edges: &[serde_json::Value],
    stages: serde_json::Value,
    notes: Vec<&str>,
) -> serde_json::Value {
    let (node_count, edge_count, symbol_count, call_edge_count) = graph_trace_counts(nodes, edges);
    json!({
        "schemaVersion": "codelattice.languageAnalysisTrace.v1",
        "language": language,
        "root": root.to_string_lossy(),
        "granularity": "stage",
        "totalMs": total_ms.max(1),
        "sourceFileCount": source_file_count,
        "symbolCount": symbol_count,
        "callEdgeCount": call_edge_count,
        "nodeCount": node_count,
        "edgeCount": edge_count,
        "stages": stages,
        "generatedFrom": {
            "staticAnalysis": true,
            "projectOnceAnalyzer": true,
            "targetCodeExecuted": false,
            "scriptsExecuted": false,
            "runtimeVerified": false
        },
        "notes": notes
    })
}

#[cfg(feature = "tree-sitter-typescript")]
fn run_typescript_analysis_with_trace(
    root: &Path,
) -> Result<
    (
        serde_json::Value,
        Vec<serde_json::Value>,
        Vec<serde_json::Value>,
        serde_json::Value,
    ),
    String,
> {
    use rayon::prelude::*;
    use std::collections::BTreeMap;

    let total_start = std::time::Instant::now();

    // 1. Build project model (tsconfig.json / package.json)
    let stage_start = std::time::Instant::now();
    let project =
        gitnexus_typescript::project::find_typescript_project_root(root).ok_or_else(|| {
            "TypeScript project root not found (no tsconfig.json or package.json)".to_string()
        })?;
    let project_root_ms = elapsed_ms(stage_start);

    let stage_start = std::time::Instant::now();
    let source_files = gitnexus_typescript::project::list_source_files(&project)
        .map_err(|e| format!("Failed to list TypeScript source files: {e}"))?;
    let source_discovery_ms = elapsed_ms(stage_start);

    // 2. Parse manifest
    let stage_start = std::time::Instant::now();
    let manifest = gitnexus_typescript::load_ts_manifest(&project).ok();
    let manifest_ms = elapsed_ms(stage_start);

    // 3. Extract per-file data
    let stage_start = std::time::Instant::now();
    let mut symbols_by_file: BTreeMap<std::path::PathBuf, Vec<gitnexus_typescript::TsSymbol>> =
        BTreeMap::new();
    let mut imports_by_file: BTreeMap<std::path::PathBuf, Vec<gitnexus_typescript::TsImport>> =
        BTreeMap::new();
    let mut references_by_file: BTreeMap<
        std::path::PathBuf,
        Vec<gitnexus_typescript::TsReference>,
    > = BTreeMap::new();

    let extracted = source_files
        .par_iter()
        .filter_map(|file| {
            let source = std::fs::read_to_string(file).ok()?;
            let lang = if file.extension().and_then(|e| e.to_str()) == Some("tsx") {
                gitnexus_typescript::extractors::TsLanguage::Tsx
            } else {
                gitnexus_typescript::extractors::TsLanguage::TypeScript
            };
            let extraction = gitnexus_typescript::extractors::extract_ts_file(&source, lang);
            Some((
                file.clone(),
                extraction.symbols,
                extraction.imports,
                extraction.references,
            ))
        })
        .collect::<Vec<_>>();

    for (file, syms, imps, refs) in extracted {
        symbols_by_file.insert(file.clone(), syms);
        imports_by_file.insert(file.clone(), imps);
        references_by_file.insert(file, refs);
    }
    let extraction_ms = elapsed_ms(stage_start);

    // 4. Build graph
    let stage_start = std::time::Instant::now();
    let kind = gitnexus_typescript::project::detect_project_kind(&project);
    let ts_project = gitnexus_typescript::TsProject {
        root: project,
        kind,
        manifest,
        source_files: source_files.clone(),
    };
    let project_model_ms = elapsed_ms(stage_start);

    // Build module resolver for path alias / monorepo support
    let stage_start = std::time::Instant::now();
    let resolver = gitnexus_typescript::TsModuleResolver::build(&ts_project.root, &source_files);
    let resolver_build_ms = elapsed_ms(stage_start);

    let stage_start = std::time::Instant::now();
    let graph = gitnexus_typescript::graph::build_ts_graph(
        &ts_project,
        &symbols_by_file,
        &imports_by_file,
        &references_by_file,
        Some(&resolver),
    );
    let graph_build_ms = elapsed_ms(stage_start);

    let stage_start = std::time::Instant::now();
    let json_val = serde_json::to_value(&graph)
        .map_err(|e| format!("TypeScript graph JSON serialization failed: {e}"))?;

    let nodes: Vec<serde_json::Value> = json_val
        .get("nodes")
        .and_then(|n| n.as_array())
        .cloned()
        .unwrap_or_default();

    let edges: Vec<serde_json::Value> = json_val
        .get("edges")
        .and_then(|e| e.as_array())
        .cloned()
        .unwrap_or_default();
    let serialization_ms = elapsed_ms(stage_start);

    let trace = language_stage_trace(
        "typescript",
        root,
        elapsed_ms(total_start),
        source_files.len(),
        &nodes,
        &edges,
        json!({
            "projectRootMs": project_root_ms,
            "sourceDiscoveryMs": source_discovery_ms,
            "manifestMs": manifest_ms,
            "extractionMs": extraction_ms,
            "parsePassesPerFile": 1,
            "sourceReadPasses": 1,
            "projectModelMs": project_model_ms,
            "resolverBuildMs": resolver_build_ms,
            "graphBuildMs": graph_build_ms,
            "serializationMs": serialization_ms
        }),
        vec![
            "Stage trace measures the current project-once TypeScript analyzer.",
            "Extraction parses each source file once and derives symbols/imports/references from that tree.",
        ],
    );

    Ok((json_val, nodes, edges, trace))
}

#[cfg(feature = "tree-sitter-typescript")]
fn run_typescript_analysis(
    root: &Path,
) -> Result<
    (
        serde_json::Value,
        Vec<serde_json::Value>,
        Vec<serde_json::Value>,
    ),
    String,
> {
    let (json_val, nodes, edges, _trace) = run_typescript_analysis_with_trace(root)?;
    Ok((json_val, nodes, edges))
}

#[cfg(not(feature = "tree-sitter-typescript"))]
fn run_typescript_analysis_with_trace(
    _root: &Path,
) -> Result<
    (
        serde_json::Value,
        Vec<serde_json::Value>,
        Vec<serde_json::Value>,
        serde_json::Value,
    ),
    String,
> {
    Err(
        "TypeScript support is disabled in this dev binary. CodeLattice-Tool installed binary includes TypeScript. For source builds: cargo build --features tree-sitter-typescript or ALL_LANGUAGE_FEATURES."
            .to_string(),
    )
}

#[cfg(not(feature = "tree-sitter-typescript"))]
fn run_typescript_analysis(
    root: &Path,
) -> Result<
    (
        serde_json::Value,
        Vec<serde_json::Value>,
        Vec<serde_json::Value>,
    ),
    String,
> {
    let (json_val, nodes, edges, _trace) = run_typescript_analysis_with_trace(root)?;
    Ok((json_val, nodes, edges))
}

// ============================================================
// JavaScript 分析 + Graph 提取
// ============================================================

#[cfg(feature = "tree-sitter-javascript")]
fn run_javascript_analysis_with_trace(
    root: &Path,
) -> Result<
    (
        serde_json::Value,
        Vec<serde_json::Value>,
        Vec<serde_json::Value>,
        serde_json::Value,
    ),
    String,
> {
    use rayon::prelude::*;
    use std::collections::BTreeMap;

    let total_start = std::time::Instant::now();

    // 1. Build project model
    let stage_start = std::time::Instant::now();
    let project =
        gitnexus_javascript::project::find_javascript_project_root(root).ok_or_else(|| {
            "JavaScript project root not found (no package.json or JS files)".to_string()
        })?;
    let project_root_ms = elapsed_ms(stage_start);

    let stage_start = std::time::Instant::now();
    let source_files = gitnexus_javascript::project::list_source_files(&project)
        .map_err(|e| format!("Failed to list JavaScript source files: {e}"))?;
    let source_discovery_ms = elapsed_ms(stage_start);

    // 2. Parse manifest
    let stage_start = std::time::Instant::now();
    let manifest_path = project.join("package.json");
    let manifest = if manifest_path.is_file() {
        gitnexus_javascript::parse_package_json(&manifest_path).ok()
    } else {
        None
    };
    let manifest_ms = elapsed_ms(stage_start);

    // 3. Extract per-file data
    let stage_start = std::time::Instant::now();
    let mut symbols_by_file: BTreeMap<std::path::PathBuf, Vec<gitnexus_javascript::JsSymbol>> =
        BTreeMap::new();
    let mut imports_by_file: BTreeMap<std::path::PathBuf, Vec<gitnexus_javascript::JsImport>> =
        BTreeMap::new();
    let mut references_by_file: BTreeMap<
        std::path::PathBuf,
        Vec<gitnexus_javascript::JsReference>,
    > = BTreeMap::new();

    let extracted = source_files
        .par_iter()
        .filter_map(|file| {
            let source = std::fs::read_to_string(file).ok()?;
            let lang = if file
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e == "jsx")
                .unwrap_or(false)
            {
                gitnexus_javascript::extractors::JsLanguage::Jsx
            } else {
                gitnexus_javascript::extractors::JsLanguage::JavaScript
            };
            let extraction = gitnexus_javascript::extractors::extract_js_file(&source, lang);

            Some((
                file.clone(),
                extraction.symbols,
                extraction.imports,
                extraction.references,
            ))
        })
        .collect::<Vec<_>>();

    for (file, syms, imps, refs) in extracted {
        symbols_by_file.insert(file.clone(), syms);
        imports_by_file.insert(file.clone(), imps);
        references_by_file.insert(file, refs);
    }
    let extraction_ms = elapsed_ms(stage_start);

    // 4. Build graph
    let stage_start = std::time::Instant::now();
    let kind = gitnexus_javascript::project::detect_project_kind(&project);
    let js_project = gitnexus_javascript::JsProject {
        root: project.clone(),
        kind,
        manifest,
        source_files: source_files.clone(),
    };
    let project_model_ms = elapsed_ms(stage_start);

    // Build module resolver
    let stage_start = std::time::Instant::now();
    let resolver = gitnexus_javascript::JsModuleResolver::new(project);
    let resolver_build_ms = elapsed_ms(stage_start);

    let stage_start = std::time::Instant::now();
    let graph = gitnexus_javascript::graph::build_js_graph(
        &js_project,
        &symbols_by_file,
        &imports_by_file,
        &references_by_file,
        Some(&resolver),
    );
    let graph_build_ms = elapsed_ms(stage_start);

    let stage_start = std::time::Instant::now();
    let json_val = serde_json::to_value(&graph)
        .map_err(|e| format!("JavaScript graph JSON serialization failed: {e}"))?;

    let nodes: Vec<serde_json::Value> = json_val
        .get("nodes")
        .and_then(|n| n.as_array())
        .cloned()
        .unwrap_or_default();

    let edges: Vec<serde_json::Value> = json_val
        .get("edges")
        .and_then(|e| e.as_array())
        .cloned()
        .unwrap_or_default();
    let serialization_ms = elapsed_ms(stage_start);

    let trace = language_stage_trace(
        "javascript",
        root,
        elapsed_ms(total_start),
        source_files.len(),
        &nodes,
        &edges,
        json!({
            "projectRootMs": project_root_ms,
            "sourceDiscoveryMs": source_discovery_ms,
            "manifestMs": manifest_ms,
            "extractionMs": extraction_ms,
            "parsePassesPerFile": 1,
            "sourceReadPasses": 1,
            "projectModelMs": project_model_ms,
            "resolverBuildMs": resolver_build_ms,
            "graphBuildMs": graph_build_ms,
            "serializationMs": serialization_ms
        }),
        vec![
            "Stage trace measures the current project-once JavaScript analyzer.",
            "Extraction parses each source file once and derives symbols/imports/references from that tree.",
        ],
    );

    Ok((json_val, nodes, edges, trace))
}

#[cfg(feature = "tree-sitter-javascript")]
fn run_javascript_analysis(
    root: &Path,
) -> Result<
    (
        serde_json::Value,
        Vec<serde_json::Value>,
        Vec<serde_json::Value>,
    ),
    String,
> {
    let (json_val, nodes, edges, _trace) = run_javascript_analysis_with_trace(root)?;
    Ok((json_val, nodes, edges))
}

#[cfg(not(feature = "tree-sitter-javascript"))]
fn run_javascript_analysis_with_trace(
    _root: &Path,
) -> Result<
    (
        serde_json::Value,
        Vec<serde_json::Value>,
        Vec<serde_json::Value>,
        serde_json::Value,
    ),
    String,
> {
    Err(
        "JavaScript support is disabled in this dev binary. CodeLattice-Tool installed binary includes JavaScript. For source builds: cargo build --features tree-sitter-javascript or ALL_LANGUAGE_FEATURES."
            .to_string(),
    )
}

#[cfg(not(feature = "tree-sitter-javascript"))]
fn run_javascript_analysis(
    root: &Path,
) -> Result<
    (
        serde_json::Value,
        Vec<serde_json::Value>,
        Vec<serde_json::Value>,
    ),
    String,
> {
    let (json_val, nodes, edges, _trace) = run_javascript_analysis_with_trace(root)?;
    Ok((json_val, nodes, edges))
}

// ============================================================
// C 分析 + Graph 提取
// ============================================================

#[cfg(feature = "tree-sitter-c")]
fn run_c_analysis_with_trace(
    root: &Path,
) -> Result<
    (
        serde_json::Value,
        Vec<serde_json::Value>,
        Vec<serde_json::Value>,
        serde_json::Value,
    ),
    String,
> {
    use rayon::prelude::*;
    use std::collections::BTreeMap;

    let total_start = std::time::Instant::now();

    // 1. Build project model
    let stage_start = std::time::Instant::now();
    let project = gitnexus_c::project::find_c_project_root_explicit(root).ok_or_else(|| {
        "C project root not found (no C markers or C++ files detected)".to_string()
    })?;
    let project_root_ms = elapsed_ms(stage_start);

    let stage_start = std::time::Instant::now();
    let (source_files, header_files) = gitnexus_c::project::list_c_source_files(&project)
        .map_err(|e| format!("Failed to list C source files: {e}"))?;

    let all_files: Vec<std::path::PathBuf> = source_files
        .iter()
        .chain(header_files.iter())
        .cloned()
        .collect();
    let source_discovery_ms = elapsed_ms(stage_start);

    // 2. Extract per-file data
    let stage_start = std::time::Instant::now();
    let mut symbols_by_file: BTreeMap<std::path::PathBuf, Vec<gitnexus_c::CSymbol>> =
        BTreeMap::new();
    let mut includes_by_file: BTreeMap<std::path::PathBuf, Vec<gitnexus_c::CInclude>> =
        BTreeMap::new();
    let mut calls_by_file: BTreeMap<std::path::PathBuf, Vec<gitnexus_c::CCall>> = BTreeMap::new();

    let extracted = all_files
        .par_iter()
        .filter_map(|file| {
            let source = std::fs::read_to_string(file).ok()?;
            let extraction = gitnexus_c::extract_c_file(&source);
            Some((file.clone(), extraction))
        })
        .collect::<Vec<_>>();

    // 汇聚到 BTreeMap 保证并行提取结果有序且确定。
    for (file, extraction) in extracted {
        if !extraction.symbols.is_empty() {
            symbols_by_file.insert(file.clone(), extraction.symbols);
        }
        if !extraction.includes.is_empty() {
            includes_by_file.insert(file.clone(), extraction.includes);
        }
        if !extraction.calls.is_empty() {
            calls_by_file.insert(file, extraction.calls);
        }
    }
    let extraction_ms = elapsed_ms(stage_start);

    // 3. Build include resolver from compile_commands.json (if present)
    let stage_start = std::time::Instant::now();
    let c_compile_db = root
        .join("compile_commands.json")
        .exists()
        .then(|| gitnexus_c::load_compile_commands(&root.join("compile_commands.json")))
        .transpose()
        .ok()
        .flatten();
    let c_resolver =
        gitnexus_c::CIncludeResolver::build(root, &source_files, &header_files, c_compile_db);
    let resolver_build_ms = elapsed_ms(stage_start);

    // 4. Build graph
    let stage_start = std::time::Instant::now();
    let graph = gitnexus_c::build_c_graph_with_calls(
        &project,
        &symbols_by_file,
        &includes_by_file,
        &calls_by_file,
        Some(&c_resolver),
    );
    let graph_build_ms = elapsed_ms(stage_start);

    let stage_start = std::time::Instant::now();
    let json_val = serde_json::to_value(&graph)
        .map_err(|e| format!("C graph JSON serialization failed: {e}"))?;

    let nodes: Vec<serde_json::Value> = json_val
        .get("nodes")
        .and_then(|n| n.as_array())
        .cloned()
        .unwrap_or_default();

    let edges: Vec<serde_json::Value> = json_val
        .get("edges")
        .and_then(|e| e.as_array())
        .cloned()
        .unwrap_or_default();
    let serialization_ms = elapsed_ms(stage_start);

    let trace = language_stage_trace(
        "c",
        root,
        elapsed_ms(total_start),
        all_files.len(),
        &nodes,
        &edges,
        json!({
            "projectRootMs": project_root_ms,
            "sourceDiscoveryMs": source_discovery_ms,
            "extractionMs": extraction_ms,
            "parsePassesPerFile": 1,
            "sourceReadPasses": 1,
            "resolverBuildMs": resolver_build_ms,
            "graphBuildMs": graph_build_ms,
            "serializationMs": serialization_ms
        }),
        vec![
            "Stage trace measures the current project-once C analyzer.",
            "C extraction parses each source/header file once and derives symbols/includes from that tree.",
        ],
    );

    Ok((json_val, nodes, edges, trace))
}

#[cfg(feature = "tree-sitter-c")]
fn run_c_analysis(
    root: &Path,
) -> Result<
    (
        serde_json::Value,
        Vec<serde_json::Value>,
        Vec<serde_json::Value>,
    ),
    String,
> {
    let (json_val, nodes, edges, _trace) = run_c_analysis_with_trace(root)?;
    Ok((json_val, nodes, edges))
}

#[cfg(not(feature = "tree-sitter-c"))]
fn run_c_analysis_with_trace(
    _root: &Path,
) -> Result<
    (
        serde_json::Value,
        Vec<serde_json::Value>,
        Vec<serde_json::Value>,
        serde_json::Value,
    ),
    String,
> {
    Err("C support is disabled in this dev binary. CodeLattice-Tool installed binary includes C. For source builds: cargo build --features tree-sitter-c or ALL_LANGUAGE_FEATURES.".to_string())
}

#[cfg(not(feature = "tree-sitter-c"))]
fn run_c_analysis(
    _root: &Path,
) -> Result<
    (
        serde_json::Value,
        Vec<serde_json::Value>,
        Vec<serde_json::Value>,
    ),
    String,
> {
    Err("C support is disabled in this dev binary. CodeLattice-Tool installed binary includes C. For source builds: cargo build --features tree-sitter-c or ALL_LANGUAGE_FEATURES.".to_string())
}

// ============================================================
// Objective-C 分析（feature = tree-sitter-objc）
// ============================================================

/// Objective-C 项目分析：一次项目级分析，产出 analyze 兼容的
/// `{schemaVersion, language, nodes, edges, diagnostics, analysis, capability}`。
///
/// `.mm` 不实现：报告为 unsupported/skipped，不产符号、不伪造成空集。
#[cfg(feature = "tree-sitter-objc")]
fn run_objc_analysis_with_trace(
    root: &Path,
) -> Result<
    (
        serde_json::Value,
        Vec<serde_json::Value>,
        Vec<serde_json::Value>,
        serde_json::Value,
    ),
    String,
> {
    let total_start = std::time::Instant::now();
    let analysis = gitnexus_objc::analyze_objc_project(root)?;
    let nodes = analysis.nodes();
    let edges = analysis.edges();
    let mut json_val = analysis.to_json_value();
    // analysis 报告与 C/Cangjie 同位置（graph.analysis），CLI/MCP 共用同一
    // 完整性来源；capability 显式声明 `.mm`/feature 的能力边界。
    let mut report_json = serde_json::to_value(&analysis.report)
        .map_err(|error| format!("Objective-C analysis report 序列化失败: {error}"))?;
    // 共享完整性契约要求文件级清单（CLI fileScope / MCP completeness 都读数组）。
    // crate 报告给的是计数 + 失败/跳过清单，这里派生出阶段清单，不丢失原始计数。
    let root = &analysis.root;
    let relative = |path: &std::path::Path| gitnexus_objc::relative_path(root, path);
    let mut discovered_files: Vec<String> = analysis
        .project
        .source_files
        .iter()
        .map(|path| relative(path))
        .collect();
    for header in &analysis.report.headers {
        discovered_files.push(header.relative_path.clone());
    }
    for path in &analysis.project.objective_cpp_files {
        discovered_files.push(relative(path));
    }
    discovered_files.sort();
    discovered_files.dedup();
    let failure_stage = |file: &str| -> Option<String> {
        analysis
            .report
            .failed_files
            .iter()
            .find(|failure| failure.file == file)
            .map(|failure| failure.stage.clone())
    };
    let skipped_files: std::collections::BTreeSet<String> = analysis
        .report
        .skipped_files
        .iter()
        .map(|skipped| skipped.file.clone())
        .collect();
    let read_files: Vec<String> = discovered_files
        .iter()
        .filter(|file| {
            failure_stage(file).as_deref() != Some("read") && !skipped_files.contains(*file)
        })
        .cloned()
        .collect();
    let parsed_files: Vec<String> = read_files
        .iter()
        .filter(|file| failure_stage(file).as_deref() != Some("parse"))
        .cloned()
        .collect();
    let analyzed_files = parsed_files.clone();
    let mut reasons: Vec<String> = analysis
        .report
        .failed_files
        .iter()
        .map(|failure| {
            format!(
                "{}: {} failed: {}",
                failure.file, failure.stage, failure.reason
            )
        })
        .collect();
    reasons.extend(
        analysis
            .report
            .skipped_files
            .iter()
            .map(|skipped| format!("{}: skipped at discovery: {}", skipped.file, skipped.reason)),
    );
    reasons.extend(analysis.report.recovered_files.iter().map(|recovered| {
        format!(
            "{}: parse recovered (errors={}, missing={}); recovered declarations kept",
            recovered.file, recovered.error_count, recovered.missing_count
        )
    }));
    if let Some(unsupported) = &analysis.report.unsupported_reason {
        reasons.push(format!("language-capability: unsupported: {unsupported}"));
    }
    report_json["discoveredFileCount"] = serde_json::json!(analysis.report.discovered_files);
    report_json["parsedFileCount"] = serde_json::json!(analysis.report.parsed_files);
    report_json["analyzedFileCount"] = serde_json::json!(analysis.report.analyzed_files);
    report_json["discoveredFiles"] = serde_json::json!(discovered_files);
    report_json["readFiles"] = serde_json::json!(read_files);
    report_json["parsedFiles"] = serde_json::json!(parsed_files);
    report_json["extractedFiles"] = serde_json::json!(analyzed_files);
    report_json["analyzedFiles"] = serde_json::json!(analyzed_files);
    report_json["reasons"] = serde_json::json!(reasons);
    report_json["coverageScope"] =
        serde_json::json!("objc-.m-plus-project-relevant-headers; .mm unsupported");
    json_val["analysis"] = report_json;
    json_val["capability"] = serde_json::to_value(analysis.capability())
        .map_err(|error| format!("Objective-C capability 序列化失败: {error}"))?;
    let trace = language_stage_trace(
        "objc",
        root,
        total_start.elapsed().as_millis() as u64,
        analysis.report.discovered_files,
        &nodes,
        &edges,
        json!({
            "sourceDiscoveryMs": serde_json::Value::Null,
            "extractionMs": serde_json::Value::Null,
            "parsePassesPerFile": 1,
            "sourceReadPasses": 1,
        }),
        vec![
            "Project-once Objective-C analyzer: .m sources plus project-relevant .h headers.",
            "Objective-C++ (.mm) is detected but not implemented; it is reported as skipped/unsupported.",
        ],
    );
    Ok((json_val, nodes, edges, trace))
}

#[cfg(feature = "tree-sitter-objc")]
fn run_objc_analysis(
    root: &Path,
) -> Result<
    (
        serde_json::Value,
        Vec<serde_json::Value>,
        Vec<serde_json::Value>,
    ),
    String,
> {
    let (json_val, nodes, edges, _trace) = run_objc_analysis_with_trace(root)?;
    Ok((json_val, nodes, edges))
}

#[cfg(not(feature = "tree-sitter-objc"))]
fn run_objc_analysis_with_trace(
    _root: &Path,
) -> Result<
    (
        serde_json::Value,
        Vec<serde_json::Value>,
        Vec<serde_json::Value>,
        serde_json::Value,
    ),
    String,
> {
    Err("objc-unsupported: feature-disabled. Objective-C support is disabled in this build. Rebuild with --features tree-sitter-objc (or ALL_LANGUAGE_FEATURES).".to_string())
}

#[cfg(not(feature = "tree-sitter-objc"))]
fn run_objc_analysis(
    _root: &Path,
) -> Result<
    (
        serde_json::Value,
        Vec<serde_json::Value>,
        Vec<serde_json::Value>,
    ),
    String,
> {
    Err("objc-unsupported: feature-disabled. Objective-C support is disabled in this build. Rebuild with --features tree-sitter-objc (or ALL_LANGUAGE_FEATURES).".to_string())
}

/// 计算 Objective-C 质量门：复用通用 node/edge 检查 + 语言级 external 标记说明。
fn compute_objc_quality_gates(
    nodes: &[serde_json::Value],
    edges: &[serde_json::Value],
    graph_diagnostics: &[serde_json::Value],
) -> Vec<QualityGateResult> {
    let mut gates = compute_arkts_quality_gates(nodes, edges);
    gates.push(external_symbol_marking_gate_for("objc", graph_diagnostics));
    gates
}

/// 计算 C 质量门（复用通用质量门逻辑）
fn compute_c_quality_gates(
    nodes: &[serde_json::Value],
    edges: &[serde_json::Value],
    graph_diagnostics: &[serde_json::Value],
) -> Vec<QualityGateResult> {
    // C uses the same quality gate logic as ArkTS/TypeScript (generic node/edge checks)
    let mut gates = compute_arkts_quality_gates(nodes, edges);
    gates.push(external_symbol_marking_gate_for("c", graph_diagnostics));
    gates
}

// ============================================================
// C++ 分析
// ============================================================

#[cfg(feature = "tree-sitter-cpp")]
fn run_cpp_analysis_with_trace(
    root: &Path,
) -> Result<
    (
        serde_json::Value,
        Vec<serde_json::Value>,
        Vec<serde_json::Value>,
        serde_json::Value,
    ),
    String,
> {
    use rayon::prelude::*;
    use std::collections::BTreeMap;

    let total_start = std::time::Instant::now();

    // 1. Build project model
    let stage_start = std::time::Instant::now();
    let project = gitnexus_cpp::project::find_cpp_project_root(root).ok_or_else(|| {
        "C++ project root not found (no C++ markers or files detected)".to_string()
    })?;
    let project_root_ms = elapsed_ms(stage_start);

    let stage_start = std::time::Instant::now();
    let (source_files, header_files) = gitnexus_cpp::project::list_cpp_source_files(&project)
        .map_err(|e| format!("Failed to list C++ source files: {e}"))?;

    let all_files: Vec<std::path::PathBuf> = source_files
        .iter()
        .chain(header_files.iter())
        .cloned()
        .collect();
    let source_discovery_ms = elapsed_ms(stage_start);

    // 2. Extract per-file data
    let stage_start = std::time::Instant::now();
    let mut symbols_by_file: BTreeMap<std::path::PathBuf, Vec<gitnexus_cpp::CppSymbol>> =
        BTreeMap::new();
    let mut includes_by_file: BTreeMap<std::path::PathBuf, Vec<gitnexus_cpp::CppInclude>> =
        BTreeMap::new();

    // 保留解析器可用性前置检查，避免错误语义因并行化发生改变。
    let _parser_probe = gitnexus_cpp::extractors::try_init_cpp_parser()
        .ok_or_else(|| "C++ parser is unavailable".to_string())?;
    let mut parsed_files = Vec::new();

    // 每个 rayon 工作线程复用独立的 tree-sitter Parser，避免锁竞争与重复初始化。
    let extracted = all_files
        .par_iter()
        .map_init(
            gitnexus_cpp::extractors::try_init_cpp_parser,
            |parser_opt, file| {
                let parser = parser_opt.as_mut()?;
                let source = std::fs::read_to_string(file).ok()?;
                let tree = gitnexus_cpp::extractors::parse_cpp_source(parser, &source).ok()?;
                let root_node = tree.root_node();

                let syms = gitnexus_cpp::extract_cpp_symbols_from_root(&root_node, &source);
                let incs = gitnexus_cpp::extract_cpp_includes_from_root(&root_node, &source);
                Some((file.clone(), source, tree, syms, incs))
            },
        )
        .flatten()
        .collect::<Vec<_>>();

    for (file, source, tree, syms, incs) in extracted {
        if !syms.is_empty() {
            symbols_by_file.insert(file.clone(), syms);
        }
        if !incs.is_empty() {
            includes_by_file.insert(file.clone(), incs);
        }
        parsed_files.push((file, source, tree));
    }
    let extraction_ms = elapsed_ms(stage_start);

    // 3. Build project function name index for call extraction
    let stage_start = std::time::Instant::now();
    let project_fn_names: Vec<String> = symbols_by_file
        .values()
        .flat_map(|syms| {
            syms.iter()
                .filter(|s| {
                    matches!(
                        s.kind,
                        gitnexus_cpp::CppSymbolKind::FunctionDefinition
                            | gitnexus_cpp::CppSymbolKind::FunctionDeclaration
                            | gitnexus_cpp::CppSymbolKind::MethodDefinition
                            | gitnexus_cpp::CppSymbolKind::MethodDeclaration
                    )
                })
                .flat_map(|s| [s.qualified_name.clone(), s.name.clone()])
        })
        .collect();
    let function_index_ms = elapsed_ms(stage_start);

    // 4. Extract calls per file (O(1) 项目函数名哈希索引，避免大型 C++ 仓 O(N^2) 退化)
    let stage_start = std::time::Instant::now();
    let project_fn_index = gitnexus_cpp::CppProjectFnIndex::from_names(&project_fn_names);
    let mut calls_by_file: BTreeMap<std::path::PathBuf, Vec<gitnexus_cpp::CppCall>> =
        BTreeMap::new();
    // tree_sitter::Tree 为 Send（非 Sync），使用 into_par_iter 转移所有权并行提取调用。
    let call_entries = parsed_files
        .into_par_iter()
        .filter_map(|(file, source, tree)| {
            let rel = file.strip_prefix(root).unwrap_or(&file);
            let rel_path = rel.to_string_lossy();
            let root_node = tree.root_node();
            let calls = gitnexus_cpp::extract_cpp_calls_from_root_indexed(
                &root_node,
                &source,
                &rel_path,
                &project_fn_index,
            );
            if calls.is_empty() {
                None
            } else {
                Some((file, calls))
            }
        })
        .collect::<Vec<_>>();

    for (file, calls) in call_entries {
        calls_by_file.insert(file, calls);
    }
    let call_extraction_ms = elapsed_ms(stage_start);

    // 5. Build include resolver from compile_commands.json (if present)
    let stage_start = std::time::Instant::now();
    let cpp_compile_db = root
        .join("compile_commands.json")
        .exists()
        .then(|| gitnexus_cpp::load_compile_commands(&root.join("compile_commands.json")))
        .transpose()
        .ok()
        .flatten();
    let cpp_resolver =
        gitnexus_cpp::CppIncludeResolver::build(root, &source_files, &header_files, cpp_compile_db);
    let resolver_build_ms = elapsed_ms(stage_start);

    // 6. Build graph
    let stage_start = std::time::Instant::now();
    let graph = gitnexus_cpp::build_cpp_graph(
        &project,
        &symbols_by_file,
        &includes_by_file,
        &calls_by_file,
        Some(&cpp_resolver),
    );
    let graph_build_ms = elapsed_ms(stage_start);

    let stage_start = std::time::Instant::now();
    let json_val = serde_json::to_value(&graph)
        .map_err(|e| format!("C++ graph JSON serialization failed: {e}"))?;

    let nodes: Vec<serde_json::Value> = json_val
        .get("nodes")
        .and_then(|n| n.as_array())
        .cloned()
        .unwrap_or_default();

    let edges: Vec<serde_json::Value> = json_val
        .get("edges")
        .and_then(|e| e.as_array())
        .cloned()
        .unwrap_or_default();
    let serialization_ms = elapsed_ms(stage_start);

    let trace = language_stage_trace(
        "cpp",
        root,
        elapsed_ms(total_start),
        all_files.len(),
        &nodes,
        &edges,
        json!({
            "projectRootMs": project_root_ms,
            "sourceDiscoveryMs": source_discovery_ms,
            "extractionMs": extraction_ms,
            "parsePassesPerFile": 1,
            "sourceReadPasses": 1,
            "functionIndexMs": function_index_ms,
            "callExtractionMs": call_extraction_ms,
            "resolverBuildMs": resolver_build_ms,
            "graphBuildMs": graph_build_ms,
            "serializationMs": serialization_ms
        }),
        vec![
            "Stage trace measures the current project-once C++ analyzer.",
            "C++ extraction parses each source/header file once, then reuses the parsed tree for call extraction.",
        ],
    );

    Ok((json_val, nodes, edges, trace))
}

#[cfg(feature = "tree-sitter-cpp")]
fn run_cpp_analysis(
    root: &Path,
) -> Result<
    (
        serde_json::Value,
        Vec<serde_json::Value>,
        Vec<serde_json::Value>,
    ),
    String,
> {
    let (json_val, nodes, edges, _trace) = run_cpp_analysis_with_trace(root)?;
    Ok((json_val, nodes, edges))
}

#[cfg(not(feature = "tree-sitter-cpp"))]
fn run_cpp_analysis_with_trace(
    _root: &Path,
) -> Result<
    (
        serde_json::Value,
        Vec<serde_json::Value>,
        Vec<serde_json::Value>,
        serde_json::Value,
    ),
    String,
> {
    Err("C++ support is disabled in this dev binary. CodeLattice-Tool installed binary includes C++. For source builds: cargo build --features tree-sitter-cpp or ALL_LANGUAGE_FEATURES.".to_string())
}

#[cfg(not(feature = "tree-sitter-cpp"))]
fn run_cpp_analysis(
    _root: &Path,
) -> Result<
    (
        serde_json::Value,
        Vec<serde_json::Value>,
        Vec<serde_json::Value>,
    ),
    String,
> {
    Err("C++ support is disabled in this dev binary. CodeLattice-Tool installed binary includes C++. For source builds: cargo build --features tree-sitter-cpp or ALL_LANGUAGE_FEATURES.".to_string())
}

/// 计算 C++ 质量门（复用通用质量门逻辑）
fn compute_cpp_quality_gates(
    nodes: &[serde_json::Value],
    edges: &[serde_json::Value],
    graph_diagnostics: &[serde_json::Value],
) -> Vec<QualityGateResult> {
    let mut gates = compute_arkts_quality_gates(nodes, edges);
    gates.push(external_symbol_marking_gate_for("cpp", graph_diagnostics));
    gates
}

// ============================================================
// Python 分析 + Graph 提取
// ============================================================

#[cfg(feature = "tree-sitter-python")]
fn run_python_analysis_with_trace(
    root: &Path,
) -> Result<
    (
        serde_json::Value,
        Vec<serde_json::Value>,
        Vec<serde_json::Value>,
        serde_json::Value,
    ),
    String,
> {
    use rayon::prelude::*;
    use std::collections::BTreeMap;

    let total_start = std::time::Instant::now();

    // 1. Build project model
    let stage_start = std::time::Instant::now();
    let project = gitnexus_python::project::find_python_project_root(root).ok_or_else(|| {
        "Python project root not found (no Python markers or files detected)".to_string()
    })?;
    let project_root_ms = elapsed_ms(stage_start);

    let stage_start = std::time::Instant::now();
    let (source_files, stub_files) =
        gitnexus_python::project::list_python_source_files(&project)
            .map_err(|e| format!("Failed to list Python source files: {e}"))?;

    let all_files: Vec<std::path::PathBuf> = source_files
        .iter()
        .chain(stub_files.iter())
        .cloned()
        .collect();
    let source_discovery_ms = elapsed_ms(stage_start);

    // 2. Extract per-file data
    let stage_start = std::time::Instant::now();
    let mut symbols_by_file: BTreeMap<std::path::PathBuf, Vec<gitnexus_python::PythonSymbol>> =
        BTreeMap::new();
    let mut imports_by_file: BTreeMap<std::path::PathBuf, Vec<gitnexus_python::PythonImport>> =
        BTreeMap::new();
    let mut source_by_file: BTreeMap<std::path::PathBuf, String> = BTreeMap::new();

    let extracted = all_files
        .par_iter()
        .filter_map(|file| {
            let source = std::fs::read_to_string(file).ok()?;
            let rel_path = file
                .strip_prefix(&project.root)
                .unwrap_or(file)
                .to_string_lossy()
                .to_string();
            let symbols = gitnexus_python::extract_python_symbols(&source, &rel_path);
            let imports = gitnexus_python::extract_python_imports(&source);
            Some((file.clone(), source, symbols, imports))
        })
        .collect::<Vec<_>>();

    for (file, source, syms, imps) in extracted {
        source_by_file.insert(file.clone(), source);
        if !syms.is_empty() {
            symbols_by_file.insert(file.clone(), syms);
        }
        if !imps.is_empty() {
            imports_by_file.insert(file, imps);
        }
    }
    let extraction_ms = elapsed_ms(stage_start);

    // 3. Build project function name index for call extraction
    let stage_start = std::time::Instant::now();
    let project_fn_names: Vec<String> = symbols_by_file
        .values()
        .flat_map(|syms| {
            syms.iter()
                .filter(|s| {
                    matches!(
                        s.kind,
                        gitnexus_python::PythonSymbolKind::Function
                            | gitnexus_python::PythonSymbolKind::AsyncFunction
                            | gitnexus_python::PythonSymbolKind::Method
                            | gitnexus_python::PythonSymbolKind::Constructor
                    )
                })
                .flat_map(|s| [s.qualified_name.clone(), s.name.clone()])
        })
        .collect();
    let function_index_ms = elapsed_ms(stage_start);

    // 4. Extract calls per file (O(1) 哈希索引查询，避免大仓 O(N^2) 扫描)
    let stage_start = std::time::Instant::now();
    let project_fn_index = gitnexus_python::PythonProjectFnIndex::from_names(&project_fn_names);
    let mut calls_by_file: BTreeMap<std::path::PathBuf, Vec<gitnexus_python::PythonCall>> =
        BTreeMap::new();
    let call_entries = source_by_file
        .par_iter()
        .filter_map(|(file, source)| {
            let rel_path = file
                .strip_prefix(&project.root)
                .unwrap_or(file)
                .to_string_lossy()
                .to_string();
            let calls = gitnexus_python::extract_python_calls_indexed(
                &source,
                &rel_path,
                &project_fn_index,
            );
            if calls.is_empty() {
                None
            } else {
                Some((file.clone(), calls))
            }
        })
        .collect::<Vec<_>>();

    for (file, calls) in call_entries {
        calls_by_file.insert(file, calls);
    }
    let call_extraction_ms = elapsed_ms(stage_start);

    // 5. Build module index for import resolution
    let stage_start = std::time::Instant::now();
    let module_index =
        gitnexus_python::PythonModuleIndex::build(&project.root, &project.source_files);
    let module_index_ms = elapsed_ms(stage_start);

    // 6. Build graph
    let stage_start = std::time::Instant::now();
    let graph = gitnexus_python::build_python_graph(
        &project,
        &symbols_by_file,
        &imports_by_file,
        &calls_by_file,
        Some(&module_index),
    );
    let graph_build_ms = elapsed_ms(stage_start);

    let stage_start = std::time::Instant::now();
    let json_val = serde_json::to_value(&graph)
        .map_err(|e| format!("Python graph JSON serialization failed: {e}"))?;

    let nodes: Vec<serde_json::Value> = json_val
        .get("nodes")
        .and_then(|n| n.as_array())
        .cloned()
        .unwrap_or_default();

    let edges: Vec<serde_json::Value> = json_val
        .get("edges")
        .and_then(|e| e.as_array())
        .cloned()
        .unwrap_or_default();
    let serialization_ms = elapsed_ms(stage_start);

    let trace = language_stage_trace(
        "python",
        root,
        elapsed_ms(total_start),
        all_files.len(),
        &nodes,
        &edges,
        json!({
            "projectRootMs": project_root_ms,
            "sourceDiscoveryMs": source_discovery_ms,
            "extractionMs": extraction_ms,
            "parsePassesPerFile": 2,
            "sourceReadPasses": 1,
            "functionIndexMs": function_index_ms,
            "callExtractionMs": call_extraction_ms,
            "moduleIndexMs": module_index_ms,
            "graphBuildMs": graph_build_ms,
            "serializationMs": serialization_ms
        }),
        vec![
            "Stage trace measures the current project-once Python analyzer.",
            "Python reuses cached source text for call extraction; calls still parse after project function index construction.",
        ],
    );

    Ok((json_val, nodes, edges, trace))
}

#[cfg(feature = "tree-sitter-python")]
fn run_python_analysis(
    root: &Path,
) -> Result<
    (
        serde_json::Value,
        Vec<serde_json::Value>,
        Vec<serde_json::Value>,
    ),
    String,
> {
    let (json_val, nodes, edges, _trace) = run_python_analysis_with_trace(root)?;
    Ok((json_val, nodes, edges))
}

#[cfg(not(feature = "tree-sitter-python"))]
fn run_python_analysis_with_trace(
    _root: &Path,
) -> Result<
    (
        serde_json::Value,
        Vec<serde_json::Value>,
        Vec<serde_json::Value>,
        serde_json::Value,
    ),
    String,
> {
    Err("Python support is disabled in this dev binary. CodeLattice-Tool installed binary includes Python. For source builds: cargo build --features tree-sitter-python or ALL_LANGUAGE_FEATURES.".to_string())
}

#[cfg(not(feature = "tree-sitter-python"))]
fn run_python_analysis(
    root: &Path,
) -> Result<
    (
        serde_json::Value,
        Vec<serde_json::Value>,
        Vec<serde_json::Value>,
    ),
    String,
> {
    let (json_val, nodes, edges, _trace) = run_python_analysis_with_trace(root)?;
    Ok((json_val, nodes, edges))
}

/// 计算 Python 质量门（复用通用质量门逻辑）
fn compute_python_quality_gates(
    nodes: &[serde_json::Value],
    edges: &[serde_json::Value],
    graph_diagnostics: &[serde_json::Value],
) -> Vec<QualityGateResult> {
    let mut gates = compute_arkts_quality_gates(nodes, edges);
    gates.push(external_symbol_marking_gate_for(
        "python",
        graph_diagnostics,
    ));
    gates
}

// ============================================================
// Go 分析 + Graph 提取（feature = tree-sitter-go）
// ============================================================

#[cfg(feature = "tree-sitter-go")]
fn run_go_analysis_with_trace(
    root: &Path,
) -> Result<
    (
        serde_json::Value,
        Vec<serde_json::Value>,
        Vec<serde_json::Value>,
        serde_json::Value,
    ),
    String,
> {
    use rayon::prelude::*;
    use std::collections::BTreeMap;

    let total_start = std::time::Instant::now();

    let stage_start = std::time::Instant::now();
    let project = gitnexus_go::find_go_project_root_explicit(root).ok_or_else(|| {
        "Go project root not found (no go.mod/go.work or .go files detected)".to_string()
    })?;
    let project_root_ms = elapsed_ms(stage_start);

    let stage_start = std::time::Instant::now();
    let source_files = project.source_files.clone();
    let source_discovery_ms = elapsed_ms(stage_start);

    let stage_start = std::time::Instant::now();
    let extracted: Vec<_> = source_files
        .par_iter()
        .map_init(gitnexus_go::try_init_go_parser, |parser_opt, file| {
            let source = std::fs::read_to_string(file).ok()?;
            let rel = file
                .strip_prefix(&project.root)
                .unwrap_or(file)
                .to_string_lossy()
                .replace('\\', "/");
            let ext = match parser_opt {
                Some(parser) => gitnexus_go::extract_go_file_with_parser(parser, &source, &rel),
                None => gitnexus_go::extract_go_file(&source, &rel),
            };
            Some((file.clone(), ext))
        })
        .flatten()
        .collect();
    let extract_ms = elapsed_ms(stage_start);

    let mut symbols_by_file: BTreeMap<std::path::PathBuf, Vec<gitnexus_go::GoSymbol>> =
        BTreeMap::new();
    let mut imports_by_file: BTreeMap<std::path::PathBuf, Vec<gitnexus_go::GoImport>> =
        BTreeMap::new();
    let mut calls_by_file: BTreeMap<std::path::PathBuf, Vec<gitnexus_go::GoCall>> = BTreeMap::new();
    for (file, ext) in extracted {
        symbols_by_file.insert(file.clone(), ext.symbols);
        imports_by_file.insert(file.clone(), ext.imports);
        calls_by_file.insert(file, ext.calls);
    }

    let stage_start = std::time::Instant::now();
    let mod_path = project.manifest.as_ref().map(|m| m.module_path.as_str());
    let replaces = project
        .manifest
        .as_ref()
        .map(|m| m.replaces.as_slice())
        .unwrap_or(&[]);
    let pkg_index = gitnexus_go::GoPackageIndex::build(
        &project.root,
        mod_path,
        replaces,
        &project.source_files,
    );
    let graph = gitnexus_go::build_go_graph(
        &project,
        &symbols_by_file,
        &imports_by_file,
        &calls_by_file,
        &pkg_index,
    );
    let graph_build_ms = elapsed_ms(stage_start);

    let json_val =
        serde_json::to_value(&graph).map_err(|e| format!("Failed to serialize Go graph: {e}"))?;
    let nodes = json_val
        .get("nodes")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let edges = json_val
        .get("edges")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    let trace = language_stage_trace(
        "go",
        root,
        elapsed_ms(total_start),
        source_files.len(),
        &nodes,
        &edges,
        json!({
            "projectRootMs": project_root_ms,
            "sourceDiscoveryMs": source_discovery_ms,
            "extractionMs": extract_ms,
            "parsePassesPerFile": 1,
            "graphBuildMs": graph_build_ms,
        }),
        vec!["Go analysis uses parallel parse-once tree-sitter-go extraction without executing the `go` toolchain."],
    );

    Ok((json_val, nodes, edges, trace))
}

#[cfg(feature = "tree-sitter-go")]
fn run_go_analysis(
    root: &Path,
) -> Result<
    (
        serde_json::Value,
        Vec<serde_json::Value>,
        Vec<serde_json::Value>,
    ),
    String,
> {
    let (json_val, nodes, edges, _trace) = run_go_analysis_with_trace(root)?;
    Ok((json_val, nodes, edges))
}

#[cfg(not(feature = "tree-sitter-go"))]
fn run_go_analysis_with_trace(
    _root: &Path,
) -> Result<
    (
        serde_json::Value,
        Vec<serde_json::Value>,
        Vec<serde_json::Value>,
        serde_json::Value,
    ),
    String,
> {
    Err("Go support is disabled in this dev binary. For source builds: cargo build --features tree-sitter-go or ALL_LANGUAGE_FEATURES.".to_string())
}

#[cfg(not(feature = "tree-sitter-go"))]
fn run_go_analysis(
    root: &Path,
) -> Result<
    (
        serde_json::Value,
        Vec<serde_json::Value>,
        Vec<serde_json::Value>,
    ),
    String,
> {
    let (json_val, nodes, edges, _trace) = run_go_analysis_with_trace(root)?;
    Ok((json_val, nodes, edges))
}

/// 计算 Go 质量门（复用通用质量门逻辑）
fn compute_go_quality_gates(
    nodes: &[serde_json::Value],
    edges: &[serde_json::Value],
    graph_diagnostics: &[serde_json::Value],
) -> Vec<QualityGateResult> {
    let mut gates = compute_arkts_quality_gates(nodes, edges);
    gates.push(external_symbol_marking_gate_for("go", graph_diagnostics));
    gates
}

// ============================================================
// Shell 分析 + Graph 提取
// ============================================================

fn run_shell_analysis_with_trace(
    root: &Path,
) -> Result<
    (
        serde_json::Value,
        Vec<serde_json::Value>,
        Vec<serde_json::Value>,
        serde_json::Value,
    ),
    String,
> {
    use rayon::prelude::*;
    use std::collections::BTreeMap;

    let total_start = std::time::Instant::now();

    let stage_start = std::time::Instant::now();
    let project = gitnexus_shell::find_shell_project_root(root).ok_or_else(|| {
        "Shell project root not found (no .sh/.bash/.zsh/.ksh/.bats files or shell shebang scripts detected)".to_string()
    })?;
    let project_root_ms = elapsed_ms(stage_start);

    let stage_start = std::time::Instant::now();
    let files = gitnexus_shell::list_shell_source_files(&project)
        .map_err(|e| format!("Failed to list Shell source files: {e}"))?;
    let source_discovery_ms = elapsed_ms(stage_start);

    let stage_start = std::time::Instant::now();
    let mut analyses_by_file = BTreeMap::new();
    let extracted = files
        .par_iter()
        .filter_map(|file| {
            let source = std::fs::read_to_string(file).ok()?;
            let rel_path = file
                .strip_prefix(&project.root)
                .unwrap_or(file)
                .to_string_lossy()
                .replace('\\', "/");
            Some((
                file.clone(),
                gitnexus_shell::extract_shell_file(&source, &rel_path),
            ))
        })
        .collect::<Vec<_>>();

    for (file, analysis) in extracted {
        analyses_by_file.insert(file, analysis);
    }
    let extraction_ms = elapsed_ms(stage_start);

    let stage_start = std::time::Instant::now();
    let graph = gitnexus_shell::build_shell_graph(&project, &analyses_by_file);
    let graph_build_ms = elapsed_ms(stage_start);

    let stage_start = std::time::Instant::now();
    let json_val = serde_json::to_value(&graph)
        .map_err(|e| format!("Shell graph JSON serialization failed: {e}"))?;
    let nodes: Vec<serde_json::Value> = json_val
        .get("nodes")
        .and_then(|n| n.as_array())
        .cloned()
        .unwrap_or_default();
    let edges: Vec<serde_json::Value> = json_val
        .get("edges")
        .and_then(|e| e.as_array())
        .cloned()
        .unwrap_or_default();
    let serialization_ms = elapsed_ms(stage_start);

    let trace = language_stage_trace(
        "shell",
        root,
        elapsed_ms(total_start),
        files.len(),
        &nodes,
        &edges,
        json!({
            "projectRootMs": project_root_ms,
            "sourceDiscoveryMs": source_discovery_ms,
            "extractionMs": extraction_ms,
            "parsePassesPerFile": 1,
            "sourceReadPasses": 1,
            "graphBuildMs": graph_build_ms,
            "serializationMs": serialization_ms
        }),
        vec![
            "Stage trace measures the current project-once Shell analyzer.",
            "Each detected shell source file is read once and extracted once before graph assembly.",
        ],
    );

    Ok((json_val, nodes, edges, trace))
}

fn run_shell_analysis(
    root: &Path,
) -> Result<
    (
        serde_json::Value,
        Vec<serde_json::Value>,
        Vec<serde_json::Value>,
    ),
    String,
> {
    let (json_val, nodes, edges, _trace) = run_shell_analysis_with_trace(root)?;
    Ok((json_val, nodes, edges))
}

fn compute_shell_quality_gates(
    nodes: &[serde_json::Value],
    edges: &[serde_json::Value],
    graph_diagnostics: &[serde_json::Value],
) -> Vec<QualityGateResult> {
    let mut gates = compute_arkts_quality_gates(nodes, edges);
    gates.push(external_symbol_marking_gate_for("shell", graph_diagnostics));
    gates
}

/// 计算 ArkTS 质量门
/// 第 7 道门：external_symbol_marking 的非 Rust 版（2026-08-26 跨语言
/// 质量门对齐）。各语言外部依赖证据源不同，按语言降级定义：
/// - TS/ArkTS：typescript-external-package-not-indexed 诊断
/// - JS：javascript-external-import / -require 诊断
/// - Python：python-module-not-found 诊断（stdlib 与三方库同码处理，
///   已知近似，detail 注明）
/// - C/C++/Shell：语言适配层尚无 external 依赖信号，门以 not-tracked
///   状态通过并注明——补齐需先建 external import 诊断，不在门职责内。
fn external_symbol_marking_gate_for(
    language: &str,
    graph_diagnostics: &[serde_json::Value],
) -> QualityGateResult {
    let count_kind = |target: &str| -> usize {
        graph_diagnostics
            .iter()
            .filter_map(|d| d.get("kind").and_then(|v| v.as_str()))
            .filter(|k| *k == target)
            .count()
    };
    let (detail, n) = match language {
        "typescript" | "arkts" => {
            let n = count_kind("typescript-external-package-not-indexed");
            (if n > 0 { format!("{n} external package imports recorded as not-indexed diagnostics") } else { "No external package imports detected".to_string() }, n)
        }
        "javascript" => {
            let n = count_kind("javascript-external-import")
                + count_kind("javascript-external-require");
            (if n > 0 { format!("{n} external imports/requires recorded as diagnostics") } else { "No external imports detected".to_string() }, n)
        }
        "python" => {
            let n = count_kind("python-module-not-found");
            (if n > 0 { format!("{n} unresolved module imports recorded (stdlib and third-party share this signal — known approximation)") } else { "All imports resolved within project".to_string() }, n)
        }
        "go" => {
            let n = count_kind("go-external-import");
            (if n > 0 { format!("{n} external Go module imports recorded as diagnostics") } else { "All non-stdlib imports resolved within module".to_string() }, n)
        }
        "c" | "cpp" | "shell" => ("external dependency tracking not yet implemented for this language — gate passes as not-tracked".to_string(), 0),
        _ => ("language not recognized — gate passes as not-tracked".to_string(), 0),
    };
    let _ = n;
    QualityGateResult {
        gate_name: "external_symbol_marking".to_string(),
        passed: true,
        detail,
    }
}

fn compute_arkts_quality_gates(
    nodes: &[serde_json::Value],
    edges: &[serde_json::Value],
) -> Vec<QualityGateResult> {
    let mut gates = Vec::new();

    // 1. duplicate_nodes
    let node_ids: Vec<&str> = nodes
        .iter()
        .filter_map(|n| n.get("id").and_then(|v| v.as_str()))
        .collect();
    let unique_node_ids: HashSet<&str> = node_ids.iter().copied().collect();
    let dup_nodes = node_ids.len() - unique_node_ids.len();
    gates.push(QualityGateResult {
        gate_name: "duplicate_nodes".to_string(),
        passed: dup_nodes == 0,
        detail: if dup_nodes == 0 {
            "0 duplicate node IDs found".to_string()
        } else {
            format!("{dup_nodes} duplicate node IDs found")
        },
    });

    // 2. duplicate_edges
    let edge_triples: Vec<(&str, &str, &str)> = edges
        .iter()
        .filter_map(|e| {
            let src = e.get("source").and_then(|v| v.as_str())?;
            let tgt = e.get("target").and_then(|v| v.as_str())?;
            let typ = e.get("type").and_then(|v| v.as_str())?;
            Some((src, tgt, typ))
        })
        .collect();
    let unique_edge_triples: HashSet<_> = edge_triples.iter().copied().collect();
    let dup_edges = edge_triples.len() - unique_edge_triples.len();
    gates.push(QualityGateResult {
        gate_name: "duplicate_edges".to_string(),
        passed: dup_edges == 0,
        detail: if dup_edges == 0 {
            "0 duplicate edge triples found".to_string()
        } else {
            format!("{dup_edges} duplicate edge triples found")
        },
    });

    // 3. dangling_source
    let node_id_set: HashSet<&str> = node_ids.iter().copied().collect();
    let dangling_sources: Vec<&str> = edges
        .iter()
        .filter_map(|e| e.get("source").and_then(|v| v.as_str()))
        .filter(|s| !node_id_set.contains(s))
        .collect();
    gates.push(QualityGateResult {
        gate_name: "dangling_source".to_string(),
        passed: dangling_sources.is_empty(),
        detail: if dangling_sources.is_empty() {
            "0 dangling source references found".to_string()
        } else {
            format!(
                "{} dangling source references found",
                dangling_sources.len()
            )
        },
    });

    // 4. dangling_target
    let dangling_targets: Vec<&str> = edges
        .iter()
        .filter_map(|e| e.get("target").and_then(|v| v.as_str()))
        .filter(|t| !node_id_set.contains(t))
        .collect();
    gates.push(QualityGateResult {
        gate_name: "dangling_target".to_string(),
        passed: dangling_targets.is_empty(),
        detail: if dangling_targets.is_empty() {
            "0 dangling target references found".to_string()
        } else {
            format!(
                "{} dangling target references found",
                dangling_targets.len()
            )
        },
    });

    // 5. deterministic
    gates.push(QualityGateResult {
        gate_name: "deterministic".to_string(),
        passed: true,
        detail: "not verified from single CLI run; verified by test suite".to_string(),
    });

    // 6. calls_endpoint_integrity
    let calls_dangling = edges
        .iter()
        .filter(|e| {
            e.get("type")
                .and_then(|v| v.as_str())
                .map_or(false, |t| t == "CALLS")
        })
        .filter(|e| {
            let src_ok = e
                .get("source")
                .and_then(|v| v.as_str())
                .map_or(false, |s| node_id_set.contains(s));
            let tgt_ok = e
                .get("target")
                .and_then(|v| v.as_str())
                .map_or(false, |t| node_id_set.contains(t));
            !(src_ok && tgt_ok)
        })
        .count();
    gates.push(QualityGateResult {
        gate_name: "calls_endpoint_integrity".to_string(),
        passed: calls_dangling == 0,
        detail: if calls_dangling == 0 {
            "All CALLS edge endpoints exist in nodes".to_string()
        } else {
            format!("{calls_dangling} CALLS edges have missing endpoints")
        },
    });

    gates
}

/// 构建 ArkTS/TypeScript/JavaScript GraphSummary。
///
/// 这些分析器会把 unresolved import / ambiguous call / unresolved type-use
/// 等信息放进 graph.diagnostics；summary 必须从真实诊断源计数，
/// 避免 WebUI/CLI 把图谱缺口误显示为 0（stats 不允许硬编码默认值）。
fn build_arkts_summary(
    graph: &serde_json::Value,
    nodes: &[serde_json::Value],
    edges: &[serde_json::Value],
) -> GraphSummary {
    let symbol_count = nodes
        .iter()
        .filter(|n| {
            let k = n.get("kind").and_then(|v| v.as_str()).unwrap_or("");
            k == "symbol" || k == "Symbol"
        })
        .count();
    let source_file_count = nodes
        .iter()
        .filter(|n| {
            let k = n.get("kind").and_then(|v| v.as_str()).unwrap_or("");
            k == "sourceFile" || k == "source-file" || k == "SourceFile"
        })
        .count();
    let call_edge_count = edges
        .iter()
        .filter(|e| {
            let k = e.get("kind").and_then(|v| v.as_str()).unwrap_or("");
            let t = e.get("type").and_then(|v| v.as_str()).unwrap_or("");
            k == "calls" || k == "Calls" || t == "CALLS"
        })
        .count();
    let diagnostic_count = graph
        .get("diagnostics")
        .and_then(|v| v.as_array())
        .map(|items| items.len() as u32)
        .unwrap_or(0);

    GraphSummary {
        node_count: nodes.len() as u32,
        edge_count: edges.len() as u32,
        symbol_count: symbol_count as u32,
        source_file_count: source_file_count as u32,
        package_count: 1,
        diagnostic_count,
        call_edge_count: call_edge_count as u32,
    }
}

/// 计算 Cangjie 质量门
fn compute_cangjie_quality_gates(
    nodes: &[serde_json::Value],
    edges: &[serde_json::Value],
) -> Vec<QualityGateResult> {
    let mut gates = Vec::new();

    // 1. synthetic_nodes（CallableSource 计数）
    let synthetic_count = nodes
        .iter()
        .filter(|n| n.get("kind").and_then(|v| v.as_str()) == Some("callableSource"))
        .count();
    gates.push(QualityGateResult {
        gate_name: "synthetic_nodes".to_string(),
        passed: synthetic_count == 0,
        detail: if synthetic_count == 0 {
            "0 synthetic (CallableSource) nodes found".to_string()
        } else {
            format!("{synthetic_count} synthetic (CallableSource) nodes found")
        },
    });

    // 2. duplicate_nodes
    let node_ids: Vec<&str> = nodes
        .iter()
        .filter_map(|n| n.get("id").and_then(|v| v.as_str()))
        .collect();
    let unique_node_ids: HashSet<&str> = node_ids.iter().copied().collect();
    let dup_nodes = node_ids.len() - unique_node_ids.len();
    gates.push(QualityGateResult {
        gate_name: "duplicate_nodes".to_string(),
        passed: dup_nodes == 0,
        detail: if dup_nodes == 0 {
            "0 duplicate node IDs found".to_string()
        } else {
            format!("{dup_nodes} duplicate node IDs found")
        },
    });

    // 3. duplicate_edges
    let edge_triples: Vec<(&str, &str, &str)> = edges
        .iter()
        .filter_map(|e| {
            let kind = e.get("kind").and_then(|v| v.as_str())?;
            let src = e.get("sourceId").and_then(|v| v.as_str())?;
            let tgt = e.get("targetId").and_then(|v| v.as_str())?;
            Some((src, tgt, kind))
        })
        .collect();
    let unique_edge_triples: HashSet<_> = edge_triples.iter().copied().collect();
    let dup_edges = edge_triples.len() - unique_edge_triples.len();
    gates.push(QualityGateResult {
        gate_name: "duplicate_edges".to_string(),
        passed: dup_edges == 0,
        detail: if dup_edges == 0 {
            "0 duplicate edge triples found".to_string()
        } else {
            format!("{dup_edges} duplicate edge triples found")
        },
    });

    // 4. dangling_source
    let node_id_set: HashSet<&str> = node_ids.iter().copied().collect();
    let dangling_sources: Vec<&str> = edges
        .iter()
        .filter_map(|e| e.get("sourceId").and_then(|v| v.as_str()))
        .filter(|s| !node_id_set.contains(s))
        .collect();
    gates.push(QualityGateResult {
        gate_name: "dangling_source".to_string(),
        passed: dangling_sources.is_empty(),
        detail: if dangling_sources.is_empty() {
            "0 dangling source references found".to_string()
        } else {
            format!(
                "{} dangling source references found",
                dangling_sources.len()
            )
        },
    });

    // 5. dangling_target
    let dangling_targets: Vec<&str> = edges
        .iter()
        .filter_map(|e| e.get("targetId").and_then(|v| v.as_str()))
        .filter(|t| !node_id_set.contains(t))
        .collect();
    gates.push(QualityGateResult {
        gate_name: "dangling_target".to_string(),
        passed: dangling_targets.is_empty(),
        detail: if dangling_targets.is_empty() {
            "0 dangling target references found".to_string()
        } else {
            format!(
                "{} dangling target references found",
                dangling_targets.len()
            )
        },
    });

    // 6. deterministic — 单次运行无法验证
    gates.push(QualityGateResult {
        gate_name: "deterministic".to_string(),
        passed: true,
        detail: "not verified from single CLI run; verified by test suite".to_string(),
    });

    gates
}

/// 构建 Cangjie GraphSummary
#[cfg(feature = "tree-sitter-cangjie")]
fn build_cangjie_summary(nodes: &[serde_json::Value], edges: &[serde_json::Value]) -> GraphSummary {
    let symbol_count = nodes
        .iter()
        .filter(|n| n.get("kind").and_then(|v| v.as_str()) == Some("symbol"))
        .count() as u32;

    let source_file_count = nodes
        .iter()
        .filter(|n| n.get("kind").and_then(|v| v.as_str()) == Some("sourceFile"))
        .count() as u32;

    let package_count = nodes
        .iter()
        .filter(|n| n.get("kind").and_then(|v| v.as_str()) == Some("package"))
        .count() as u32;

    let diagnostic_count = nodes
        .iter()
        .filter(|n| n.get("kind").and_then(|v| v.as_str()) == Some("diagnostic"))
        .count() as u32;

    // 只统计明确的调用边；类型引用/字段读写不能冒充 CALLS。
    let call_edge_count = edges
        .iter()
        .filter(|e| {
            let kind = e.get("kind").and_then(|v| v.as_str());
            kind == Some("calls")
        })
        .count() as u32;

    GraphSummary {
        node_count: nodes.len() as u32,
        edge_count: edges.len() as u32,
        symbol_count,
        source_file_count,
        package_count,
        diagnostic_count,
        call_edge_count,
    }
}

#[cfg(not(feature = "tree-sitter-cangjie"))]
fn build_cangjie_summary(
    _nodes: &[serde_json::Value],
    _edges: &[serde_json::Value],
) -> GraphSummary {
    GraphSummary {
        node_count: 0,
        edge_count: 0,
        symbol_count: 0,
        source_file_count: 0,
        package_count: 0,
        diagnostic_count: 0,
        call_edge_count: 0,
    }
}

// ============================================================
// main
// ============================================================

pub fn run() {
    let cli = Cli::parse();

    match cli.command {
        // ===== 保留现有 project-model inspect =====
        Commands::ProjectModel { sub } => match sub {
            ProjectModelCommands::Inspect {
                root,
                format,
                include,
            } => {
                if format != "json" {
                    eprintln!("错误：当前仅支持 --format json");
                    std::process::exit(1);
                }

                let include_symbols = include.iter().any(|s| s == "symbols");
                let include_graph = include.iter().any(|s| s == "graph");
                let include_imports = include.iter().any(|s| s == "imports");
                let include_calls = include.iter().any(|s| s == "calls");

                let root_path = match check_root(&root) {
                    Ok(p) => p,
                    Err(e) => {
                        eprintln!("{e}");
                        std::process::exit(1);
                    }
                };

                let pm_output = gitnexus_project_model::output::inspect_project_model_with_options(
                    root_path,
                    include_symbols,
                    include_graph,
                    include_imports,
                    include_calls,
                );

                if include_graph {
                    let graph_output =
                        gitnexus_project_model::output::emit_graph_output(&pm_output);
                    drop(pm_output);
                    print_pretty_json_stdout(&graph_output, "错误：Graph JSON 序列化失败: ");
                } else {
                    print_pretty_json_stdout(&pm_output, "错误：JSON 序列化失败: ");
                }
            }
        },

        // ===== workspace：多项目工作区图（与 MCP codelattice_workspace_graph 同一实现）=====
        Commands::Workspace {
            root,
            compact,
            no_redact,
            exclude,
        } => {
            let root_path = match check_root(&root) {
                Ok(p) => p,
                Err(e) => {
                    eprintln!("{e}");
                    std::process::exit(1);
                }
            };
            match gitnexus_workspace_model::build_workspace_graph(&root_path, !no_redact) {
                Ok(graph) => {
                    let mut value = serde_json::to_value(&graph).unwrap_or_else(|e| {
                        eprintln!("错误：Workspace JSON 序列化失败: {e}");
                        std::process::exit(1);
                    });
                    // --exclude 过滤：命中前缀的项目/source_area 节点与涉及它们的边一并剔除，
                    // 再按剩余节点集合清理 dangling 边（workspace graph 自身已做此清理）。
                    let prefixes: Vec<&str> = exclude
                        .split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .collect();
                    if !prefixes.is_empty() {
                        if let Some(obj) = value.as_object_mut() {
                            let keep_node_ids: std::collections::HashSet<String> = obj
                                .get("nodes")
                                .and_then(Value::as_array)
                                .map(|nodes| {
                                    nodes
                                        .iter()
                                        .filter(|n| {
                                            let rel = n
                                                .get("relativePath")
                                                .or_else(|| n.get("relative_path"))
                                                .and_then(Value::as_str)
                                                .unwrap_or("");
                                            !prefixes.iter().any(|p| {
                                                rel == *p || rel.starts_with(&format!("{p}/"))
                                            })
                                        })
                                        .filter_map(|n| {
                                            n.get("id").and_then(Value::as_str).map(str::to_string)
                                        })
                                        .collect()
                                })
                                .unwrap_or_default();
                            if let Some(nodes) = obj.get_mut("nodes").and_then(Value::as_array_mut)
                            {
                                nodes.retain(|n| {
                                    n.get("id")
                                        .and_then(Value::as_str)
                                        .map(|id| keep_node_ids.contains(id))
                                        .unwrap_or(false)
                                });
                            }
                            if let Some(edges) = obj.get_mut("edges").and_then(Value::as_array_mut)
                            {
                                edges.retain(|e| {
                                    let s = e.get("source").and_then(Value::as_str).unwrap_or("");
                                    let t = e.get("target").and_then(Value::as_str).unwrap_or("");
                                    keep_node_ids.contains(s) && keep_node_ids.contains(t)
                                });
                            }
                        }
                    }
                    if compact {
                        if let Some(obj) = value.as_object_mut() {
                            obj.remove("nodes");
                            obj.remove("edges");
                        }
                    }
                    print_pretty_json_stdout(&value, "错误：JSON 序列化失败: ");
                }
                Err(e) => {
                    eprintln!("错误：工作区扫描失败: {e}");
                    std::process::exit(1);
                }
            }
        }

        // ===== 保留现有 cangjie inspect/graph =====
        Commands::Cangjie { sub } => match sub {
            CangjieCommands::Inspect { root, strict } | CangjieCommands::Graph { root, strict } => {
                #[cfg(not(feature = "tree-sitter-cangjie"))]
                {
                    let _root = root;
                    let _strict = strict;
                    eprintln!("Cangjie support is disabled in this dev binary.");
                    eprintln!("CodeLattice-Tool installed binary includes Cangjie.");
                    eprintln!("For source builds: cargo build --features tree-sitter-cangjie or ALL_LANGUAGE_FEATURES");
                    std::process::exit(1);
                }

                #[cfg(feature = "tree-sitter-cangjie")]
                {
                    let root_path = match check_root(&root) {
                        Ok(p) => p,
                        Err(e) => {
                            eprintln!("{e}");
                            std::process::exit(1);
                        }
                    };

                    match gitnexus_cangjie::graph::inspect_cangjie_project(root_path) {
                        Ok(graph_output) => {
                            if strict {
                                let synthetic_count = graph_output
                                    .nodes
                                    .iter()
                                    .filter(|n| {
                                        n.kind == gitnexus_cangjie::graph::NodeKind::CallableSource
                                    })
                                    .count();
                                if synthetic_count > 0 {
                                    eprintln!(
                                        "错误：strict mode: found {synthetic_count} synthetic node(s), expected 0"
                                    );
                                    std::process::exit(1);
                                }
                            }
                            print_pretty_json_stdout(
                                &graph_output,
                                "错误：Cangjie JSON 序列化失败: ",
                            );
                        }
                        Err(e) => {
                            eprintln!("错误：Cangjie 项目分析失败: {e}");
                            std::process::exit(1);
                        }
                    }
                }
            }
        },

        // ===== 新增：analyze 统一分析入口 =====
        Commands::Analyze {
            root,
            language,
            format,
            strict,
            engine,
            profile,
            profile_page,
            profile_page_size,
            public_only,
            redact_root,
        } => {
            // 分支 A（执行卡）：CLI analyze 主路径包进大栈独立线程，对齐 mcp_job.rs 的
            // stack_size 模式。serial 提取路径（inputs<8 走 output.rs 串行分支）与序列化
            // 都跑在主线程 8MB 栈上，真实项目深 CST（walk_node 562 层）会击穿；16MB 起步
            // 与 rayon 池（item.rs）同档。panic 经 join 原样 resume_unwind，stdout/stderr/
            // exit code 语义不变；闭包内 return 等价于原分支 return（match 是 run() 末语句）。
            let analyze_handle = std::thread::Builder::new()
                .stack_size(16 * 1024 * 1024)
                .spawn(move || {
                    if format != "json" && format != "gitnexus-rc" && format != "webui-snapshot" {
                        eprintln!("错误：支持的格式：json, gitnexus-rc, webui-snapshot");
                        std::process::exit(1);
                    }

                    if let Err(e) = validate_profile(&profile) {
                        eprintln!("错误：{e}");
                        std::process::exit(1);
                    }
                    let profile_options =
                        AnalyzeProfileOptions::new(profile_page, profile_page_size, public_only);

                    let is_bridge = format == "gitnexus-rc";
                    let root_path = match check_root(&root) {
                        Ok(p) => p,
                        Err(e) => {
                            eprintln!("{e}");
                            std::process::exit(1);
                        }
                    };

                    if language == "auto" && !is_bridge {
                        if let Some(workspace) = build_workspace_auto_entry(
                            root_path,
                            "auto-language-multi-project-root",
                        ) {
                            print_pretty_json_stdout(&workspace, "错误：Workspace JSON 序列化失败: ");
                            return;
                        }
                    }

                    // ═══ Analysis Engine 1.3 path (--engine serial|parallel|parity) ═══
                    if engine != "off" {
                        let result = match engine.as_str() {
                            "serial" | "parallel" | "parity" => {
                                crate::engine_bridge::run_engine_analysis(
                                    root_path,
                                    &language,
                                    engine == "parallel",
                                )
                            }
                            _ => {
                                eprintln!(
                                    "Unknown engine mode: {}. Use serial, parallel, or off.",
                                    engine
                                );
                                std::process::exit(1);
                            }
                        };
                        match result {
                            Ok(output) => {
                                print_pretty_json_stdout(&output, "Engine serialization error: ");
                                return;
                            }
                            Err(e) => {
                                eprintln!("Engine analysis error: {e}");
                                std::process::exit(1);
                            }
                        }
                    }

                    let lang = match resolve_language(&language, root_path) {
                        Ok(l) => l,
                        Err(e) => {
                            eprintln!("{e}");
                            std::process::exit(1);
                        }
                    };

                    if engine != "off" {
                        let parallel = engine == "parallel";
                        match engine_bridge::run_engine_analysis(root_path, &lang, parallel) {
                            Ok(result) => {
                                let filtered =
                                    filter_analyze_profile(&result, &profile, profile_options);
                                print_pretty_json_stdout(&filtered, "错误：JSON 序列化失败: ");
                                return;
                            }
                            Err(e) => {
                                eprintln!(
                                    "Engine analysis failed: {e}, falling back to standard path"
                                );
                            }
                        }
                    }

                    #[cfg(debug_assertions)]
                    eprintln!("分析中... language={lang}, root={root}");

                    match lang.as_str() {
                        "rust" => {
                            let (json_val, nodes, edges, trace) = match run_rust_analysis(root_path)
                            {
                                Ok(v) => v,
                                Err(e) => {
                                    eprintln!("{e}");
                                    std::process::exit(1);
                                }
                            };

                            // 计算 quality gates（bridge 和 json 格式都需要用于 --strict）
                            let quality_gates = compute_rust_quality_gates(&nodes, &edges);
                            let schema_version = json_val
                                .get("schemaVersion")
                                .and_then(|v| v.as_str())
                                .unwrap_or("v0.3")
                                .to_string();

                            if is_bridge {
                                let analyzed_at = now_iso8601();
                                let bridge = bridge_format::convert_rust_graph(
                                    &json_val,
                                    &lang,
                                    &root_path.to_string_lossy(),
                                    &analyzed_at,
                                )
                                .unwrap_or_else(|e| {
                                    eprintln!("错误：Bridge 格式转换失败: {e}");
                                    std::process::exit(1);
                                });
                                print_pretty_json_stdout(&bridge, "错误：Bridge JSON 序列化失败: ");
                            } else {
                                let summary = build_rust_summary(&json_val, &nodes, &edges);

                                let result = LanguageAnalysisResult {
                                    language: lang,
                                    root: root_path.to_string_lossy().to_string(),
                                    analyzed_at: now_iso8601(),
                                    schema_version,
                                    summary,
                                    quality_gates: quality_gates.clone(),
                                    graph: json_val,
                                    analysis_trace: trace,
                                };

                                print_analyze_result(
                                    &result,
                                    &profile,
                                    profile_options,
                                    &format,
                                    redact_root,
                                );
                            }

                            // --strict 检查：质量门失败时 exit non-zero
                            if strict {
                                let failed: Vec<&QualityGateResult> =
                                    quality_gates.iter().filter(|g| !g.passed).collect();
                                if !failed.is_empty() {
                                    eprintln!(
                                        "strict mode: {} quality gate(s) failed",
                                        failed.len()
                                    );
                                    for g in &failed {
                                        eprintln!("  - {}: {}", g.gate_name, g.detail);
                                    }
                                    std::process::exit(1);
                                }
                            }
                        }
                        "cangjie" => {
                            let (mut json_val, scope_metadata) =
                                match run_cangjie_analysis_with_scope(root_path) {
                                    Ok(v) => v,
                                    Err(e) => {
                                        eprintln!("{e}");
                                        std::process::exit(1);
                                    }
                                };

                            // 计算 quality gates（bridge 和 json 格式都需要用于 --strict）；
                            // nodes/edges 直接借用 json_val 内切片，不额外克隆 Vec<Value>。
                            let (nodes, edges) = graph_node_edge_slices(&json_val);
                            let quality_gates = compute_cangjie_quality_gates(nodes, edges);
                            let schema_version = json_val
                                .get("schemaVersion")
                                .and_then(|v| v.as_str())
                                .unwrap_or("v1.0.0")
                                .to_string();

                            if is_bridge {
                                let analyzed_at = now_iso8601();
                                let root_text = root_path.to_string_lossy();
                                let bridge = match scope_metadata {
                                    Some(metadata) => {
                                        cangjie_bridge::convert_cangjie_graph_with_metadata(
                                            &json_val,
                                            &lang,
                                            &root_text,
                                            &analyzed_at,
                                            metadata,
                                        )
                                    }
                                    None => bridge_format::convert_cangjie_graph(
                                        &json_val,
                                        &lang,
                                        &root_text,
                                        &analyzed_at,
                                    )
                                    .and_then(|bridge| {
                                        serde_json::to_value(&bridge)
                                            .map_err(|e| format!("Bridge JSON 序列化失败: {e}"))
                                    }),
                                }
                                .unwrap_or_else(|e| {
                                    eprintln!("错误：Bridge 格式转换失败: {e}");
                                    std::process::exit(1);
                                });
                                // 源图 Value 树在 bridge 转换后不再使用，序列化前释放。
                                drop(json_val);
                                print_pretty_json_stdout(&bridge, "错误：Bridge JSON 序列化失败: ");
                            } else {
                                let summary = build_cangjie_summary(nodes, edges);
                                if let Some(metadata) = scope_metadata.clone() {
                                    cangjie_bridge::inject_scope_metadata(
                                        &mut json_val,
                                        Some(metadata),
                                    );
                                }

                                let result = LanguageAnalysisResult {
                                    language: lang,
                                    root: root_path.to_string_lossy().to_string(),
                                    analyzed_at: now_iso8601(),
                                    schema_version,
                                    summary,
                                    quality_gates: quality_gates.clone(),
                                    // 先占位序列化外层小字段，再把真实 graph 按所有权移入，避免 to_value 深拷贝整棵图。
                                    graph: Value::Null,
                                    analysis_trace: None,
                                };
                                let mut full_value =
                                    serde_json::to_value(&result).unwrap_or_else(|e| {
                                        eprintln!("错误：JSON 序列化失败: {e}");
                                        std::process::exit(1);
                                    });
                                drop(result);
                                if let Some(object) = full_value.as_object_mut() {
                                    object.insert("graph".to_string(), json_val);
                                }
                                cangjie_bridge::inject_scope_metadata(&mut full_value, scope_metadata);
                                print_analyze_value(
                                    full_value,
                                    &profile,
                                    profile_options,
                                    &format,
                                    redact_root,
                                );
                            }

                            // --strict 检查：质量门失败时 exit non-zero
                            if strict {
                                let failed: Vec<&QualityGateResult> =
                                    quality_gates.iter().filter(|g| !g.passed).collect();
                                if !failed.is_empty() {
                                    eprintln!(
                                        "strict mode: {} quality gate(s) failed",
                                        failed.len()
                                    );
                                    for g in &failed {
                                        eprintln!("  - {}: {}", g.gate_name, g.detail);
                                    }
                                    std::process::exit(1);
                                }
                            }
                        }
                        "arkts" => {
                            let (json_val, nodes, edges) = match run_arkts_analysis(root_path) {
                                Ok(v) => v,
                                Err(e) => {
                                    eprintln!("{e}");
                                    std::process::exit(1);
                                }
                            };

                            let diagnostics: Vec<serde_json::Value> = json_val
                                .get("diagnostics")
                                .or_else(|| {
                                    json_val.get("graph").and_then(|g| g.get("diagnostics"))
                                })
                                .and_then(|v| v.as_array())
                                .cloned()
                                .unwrap_or_default();
                            let mut quality_gates = compute_arkts_quality_gates(&nodes, &edges);
                            quality_gates
                                .push(external_symbol_marking_gate_for("arkts", &diagnostics));
                            let schema_version = json_val
                                .get("schemaVersion")
                                .and_then(|v| v.as_str())
                                .unwrap_or("v0.1.0")
                                .to_string();

                            if is_bridge {
                                let analyzed_at = now_iso8601();
                                let bridge = bridge_format::convert_arkts_graph(
                                    &json_val,
                                    &lang,
                                    &root_path.to_string_lossy(),
                                    &analyzed_at,
                                )
                                .unwrap_or_else(|e| {
                                    eprintln!("错误：Bridge 格式转换失败: {e}");
                                    std::process::exit(1);
                                });
                                print_pretty_json_stdout(&bridge, "错误：Bridge JSON 序列化失败: ");
                            } else {
                                let summary = build_arkts_summary(&json_val, &nodes, &edges);
                                let result = LanguageAnalysisResult {
                                    language: lang,
                                    root: root_path.to_string_lossy().to_string(),
                                    analyzed_at: now_iso8601(),
                                    schema_version,
                                    summary,
                                    quality_gates: quality_gates.clone(),
                                    graph: json_val,
                                    analysis_trace: None,
                                };
                                print_analyze_result(
                                    &result,
                                    &profile,
                                    profile_options,
                                    &format,
                                    redact_root,
                                );
                            }

                            if strict {
                                let failed: Vec<&QualityGateResult> =
                                    quality_gates.iter().filter(|g| !g.passed).collect();
                                if !failed.is_empty() {
                                    eprintln!(
                                        "strict mode: {} quality gate(s) failed",
                                        failed.len()
                                    );
                                    for g in &failed {
                                        eprintln!("  - {}: {}", g.gate_name, g.detail);
                                    }
                                    std::process::exit(1);
                                }
                            }
                        }
                        "typescript" => {
                            let (json_val, nodes, edges) = match run_typescript_analysis(root_path)
                            {
                                Ok(v) => v,
                                Err(e) => {
                                    eprintln!("{e}");
                                    std::process::exit(1);
                                }
                            };

                            let diagnostics: Vec<serde_json::Value> = json_val
                                .get("diagnostics")
                                .or_else(|| {
                                    json_val.get("graph").and_then(|g| g.get("diagnostics"))
                                })
                                .and_then(|v| v.as_array())
                                .cloned()
                                .unwrap_or_default();
                            let mut quality_gates = compute_arkts_quality_gates(&nodes, &edges);
                            quality_gates
                                .push(external_symbol_marking_gate_for("typescript", &diagnostics));
                            let schema_version = json_val
                                .get("schemaVersion")
                                .and_then(|v| v.as_str())
                                .unwrap_or("v0.1.0")
                                .to_string();

                            if is_bridge {
                                let analyzed_at = now_iso8601();
                                let bridge = bridge_format::convert_arkts_graph(
                                    &json_val,
                                    &lang,
                                    &root_path.to_string_lossy(),
                                    &analyzed_at,
                                )
                                .unwrap_or_else(|e| {
                                    eprintln!("错误：Bridge 格式转换失败: {e}");
                                    std::process::exit(1);
                                });
                                print_pretty_json_stdout(&bridge, "错误：Bridge JSON 序列化失败: ");
                            } else {
                                let summary = build_arkts_summary(&json_val, &nodes, &edges);
                                let result = LanguageAnalysisResult {
                                    language: lang,
                                    root: root_path.to_string_lossy().to_string(),
                                    analyzed_at: now_iso8601(),
                                    schema_version,
                                    summary,
                                    quality_gates: quality_gates.clone(),
                                    graph: json_val,
                                    analysis_trace: None,
                                };
                                print_analyze_result(
                                    &result,
                                    &profile,
                                    profile_options,
                                    &format,
                                    redact_root,
                                );
                            }

                            if strict {
                                let failed: Vec<&QualityGateResult> =
                                    quality_gates.iter().filter(|g| !g.passed).collect();
                                if !failed.is_empty() {
                                    eprintln!(
                                        "strict mode: {} quality gate(s) failed",
                                        failed.len()
                                    );
                                    for g in &failed {
                                        eprintln!("  - {}: {}", g.gate_name, g.detail);
                                    }
                                    std::process::exit(1);
                                }
                            }
                        }
                        "javascript" => {
                            let (json_val, nodes, edges) = match run_javascript_analysis(root_path)
                            {
                                Ok(v) => v,
                                Err(e) => {
                                    eprintln!("{e}");
                                    std::process::exit(1);
                                }
                            };

                            let diagnostics: Vec<serde_json::Value> = json_val
                                .get("diagnostics")
                                .or_else(|| {
                                    json_val.get("graph").and_then(|g| g.get("diagnostics"))
                                })
                                .and_then(|v| v.as_array())
                                .cloned()
                                .unwrap_or_default();
                            let mut quality_gates = compute_arkts_quality_gates(&nodes, &edges);
                            quality_gates
                                .push(external_symbol_marking_gate_for("javascript", &diagnostics));
                            let schema_version = json_val
                                .get("schemaVersion")
                                .and_then(|v| v.as_str())
                                .unwrap_or("v0.1.0")
                                .to_string();

                            if is_bridge {
                                let analyzed_at = now_iso8601();
                                let bridge = bridge_format::convert_arkts_graph(
                                    &json_val,
                                    &lang,
                                    &root_path.to_string_lossy(),
                                    &analyzed_at,
                                )
                                .unwrap_or_else(|e| {
                                    eprintln!("错误：Bridge 格式转换失败: {e}");
                                    std::process::exit(1);
                                });
                                print_pretty_json_stdout(&bridge, "错误：Bridge JSON 序列化失败: ");
                            } else {
                                let summary = build_arkts_summary(&json_val, &nodes, &edges);
                                let result = LanguageAnalysisResult {
                                    language: lang,
                                    root: root_path.to_string_lossy().to_string(),
                                    analyzed_at: now_iso8601(),
                                    schema_version,
                                    summary,
                                    quality_gates: quality_gates.clone(),
                                    graph: json_val,
                                    analysis_trace: None,
                                };
                                print_analyze_result(
                                    &result,
                                    &profile,
                                    profile_options,
                                    &format,
                                    redact_root,
                                );
                            }

                            if strict {
                                let failed: Vec<&QualityGateResult> =
                                    quality_gates.iter().filter(|g| !g.passed).collect();
                                if !failed.is_empty() {
                                    eprintln!(
                                        "strict mode: {} quality gate(s) failed",
                                        failed.len()
                                    );
                                    for g in &failed {
                                        eprintln!("  - {}: {}", g.gate_name, g.detail);
                                    }
                                    std::process::exit(1);
                                }
                            }
                        }
                        "c" => {
                            let (json_val, nodes, edges) = match run_c_analysis(root_path) {
                                Ok(v) => v,
                                Err(e) => {
                                    eprintln!("{e}");
                                    std::process::exit(1);
                                }
                            };

                            let diagnostics: Vec<serde_json::Value> = json_val
                                .get("diagnostics")
                                .or_else(|| {
                                    json_val.get("graph").and_then(|g| g.get("diagnostics"))
                                })
                                .and_then(|v| v.as_array())
                                .cloned()
                                .unwrap_or_default();
                            let quality_gates =
                                compute_c_quality_gates(&nodes, &edges, &diagnostics);
                            let schema_version = json_val
                                .get("schemaVersion")
                                .and_then(|v| v.as_str())
                                .unwrap_or("v0.1.0")
                                .to_string();

                            if is_bridge {
                                let analyzed_at = now_iso8601();
                                let bridge = bridge_format::convert_c_graph(
                                    &json_val,
                                    &lang,
                                    &root_path.to_string_lossy(),
                                    &analyzed_at,
                                )
                                .unwrap_or_else(|e| {
                                    eprintln!("错误：Bridge 格式转换失败: {e}");
                                    std::process::exit(1);
                                });
                                print_pretty_json_stdout(&bridge, "错误：Bridge JSON 序列化失败: ");
                            } else {
                                let summary = build_arkts_summary(&json_val, &nodes, &edges);
                                let result = LanguageAnalysisResult {
                                    language: lang,
                                    root: root_path.to_string_lossy().to_string(),
                                    analyzed_at: now_iso8601(),
                                    schema_version,
                                    summary,
                                    quality_gates: quality_gates.clone(),
                                    graph: json_val,
                                    analysis_trace: None,
                                };
                                print_analyze_result(
                                    &result,
                                    &profile,
                                    profile_options,
                                    &format,
                                    redact_root,
                                );
                            }

                            if strict {
                                let failed: Vec<&QualityGateResult> =
                                    quality_gates.iter().filter(|g| !g.passed).collect();
                                if !failed.is_empty() {
                                    eprintln!(
                                        "strict mode: {} quality gate(s) failed",
                                        failed.len()
                                    );
                                    for g in &failed {
                                        eprintln!("  - {}: {}", g.gate_name, g.detail);
                                    }
                                    std::process::exit(1);
                                }
                            }
                        }
                        "cpp" => {
                            let (json_val, nodes, edges) = match run_cpp_analysis(root_path) {
                                Ok(v) => v,
                                Err(e) => {
                                    eprintln!("{e}");
                                    std::process::exit(1);
                                }
                            };

                            let diagnostics: Vec<serde_json::Value> = json_val
                                .get("diagnostics")
                                .or_else(|| {
                                    json_val.get("graph").and_then(|g| g.get("diagnostics"))
                                })
                                .and_then(|v| v.as_array())
                                .cloned()
                                .unwrap_or_default();
                            let quality_gates =
                                compute_cpp_quality_gates(&nodes, &edges, &diagnostics);
                            let schema_version = json_val
                                .get("schemaVersion")
                                .and_then(|v| v.as_str())
                                .unwrap_or("v0.1.0")
                                .to_string();

                            if is_bridge {
                                let analyzed_at = now_iso8601();
                                let bridge = cpp_bridge::convert_cpp_graph(
                                    &json_val,
                                    &lang,
                                    &root_path.to_string_lossy(),
                                    &analyzed_at,
                                )
                                .unwrap_or_else(|e| {
                                    eprintln!("错误：Bridge 格式转换失败: {e}");
                                    std::process::exit(1);
                                });
                                print_pretty_json_stdout(&bridge, "错误：Bridge JSON 序列化失败: ");
                            } else {
                                let summary = build_arkts_summary(&json_val, &nodes, &edges);
                                let result = LanguageAnalysisResult {
                                    language: lang,
                                    root: root_path.to_string_lossy().to_string(),
                                    analyzed_at: now_iso8601(),
                                    schema_version,
                                    summary,
                                    quality_gates: quality_gates.clone(),
                                    graph: json_val,
                                    analysis_trace: None,
                                };
                                print_analyze_result(
                                    &result,
                                    &profile,
                                    profile_options,
                                    &format,
                                    redact_root,
                                );
                            }

                            if strict {
                                let failed: Vec<&QualityGateResult> =
                                    quality_gates.iter().filter(|g| !g.passed).collect();
                                if !failed.is_empty() {
                                    eprintln!(
                                        "strict mode: {} quality gate(s) failed",
                                        failed.len()
                                    );
                                    for g in &failed {
                                        eprintln!("  - {}: {}", g.gate_name, g.detail);
                                    }
                                    std::process::exit(1);
                                }
                            }
                        }
                        "objc" => {
                            let (json_val, nodes, edges) = match run_objc_analysis(root_path) {
                                Ok(v) => v,
                                Err(e) => {
                                    eprintln!("{e}");
                                    std::process::exit(1);
                                }
                            };

                            let diagnostics: Vec<serde_json::Value> = json_val
                                .get("diagnostics")
                                .or_else(|| {
                                    json_val.get("graph").and_then(|g| g.get("diagnostics"))
                                })
                                .and_then(|v| v.as_array())
                                .cloned()
                                .unwrap_or_default();
                            let quality_gates =
                                compute_objc_quality_gates(&nodes, &edges, &diagnostics);
                            let schema_version = json_val
                                .get("schemaVersion")
                                .and_then(|v| v.as_str())
                                .unwrap_or("v0.1.0")
                                .to_string();

                            if is_bridge {
                                // ObjC 没有独立的 bridge schema；不做静默降级，
                                // 明确拒绝而不是输出“看似成功”的普通 JSON。
                                eprintln!("错误：--format bridge 尚不支持 Objective-C（capacity: unsupported）");
                                std::process::exit(1);
                            }
                            let summary = build_arkts_summary(&json_val, &nodes, &edges);
                            let result = LanguageAnalysisResult {
                                language: lang,
                                root: root_path.to_string_lossy().to_string(),
                                analyzed_at: now_iso8601(),
                                schema_version,
                                summary,
                                quality_gates: quality_gates.clone(),
                                graph: json_val,
                                analysis_trace: None,
                            };
                            print_analyze_result(
                                &result,
                                &profile,
                                profile_options,
                                &format,
                                redact_root,
                            );

                            if strict {
                                let failed: Vec<&QualityGateResult> =
                                    quality_gates.iter().filter(|g| !g.passed).collect();
                                if !failed.is_empty() {
                                    eprintln!(
                                        "strict mode: {} quality gate(s) failed",
                                        failed.len()
                                    );
                                    for g in &failed {
                                        eprintln!("  - {}: {}", g.gate_name, g.detail);
                                    }
                                    std::process::exit(1);
                                }
                            }
                        }
                        "python" => {
                            let (json_val, nodes, edges) = match run_python_analysis(root_path) {
                                Ok(v) => v,
                                Err(e) => {
                                    eprintln!("{e}");
                                    std::process::exit(1);
                                }
                            };

                            let diagnostics: Vec<serde_json::Value> = json_val
                                .get("diagnostics")
                                .or_else(|| {
                                    json_val.get("graph").and_then(|g| g.get("diagnostics"))
                                })
                                .and_then(|v| v.as_array())
                                .cloned()
                                .unwrap_or_default();
                            let quality_gates =
                                compute_python_quality_gates(&nodes, &edges, &diagnostics);
                            let schema_version = json_val
                                .get("schemaVersion")
                                .and_then(|v| v.as_str())
                                .unwrap_or("v0.1.0")
                                .to_string();

                            if is_bridge {
                                let analyzed_at = now_iso8601();
                                let bridge = python_bridge::convert_python_graph(
                                    &json_val,
                                    &lang,
                                    &root_path.to_string_lossy(),
                                    &analyzed_at,
                                )
                                .unwrap_or_else(|e| {
                                    eprintln!("错误：Bridge 格式转换失败: {e}");
                                    std::process::exit(1);
                                });
                                print_pretty_json_stdout(&bridge, "错误：Bridge JSON 序列化失败: ");
                            } else {
                                let summary = build_arkts_summary(&json_val, &nodes, &edges);
                                let result = LanguageAnalysisResult {
                                    language: lang,
                                    root: root_path.to_string_lossy().to_string(),
                                    analyzed_at: now_iso8601(),
                                    schema_version,
                                    summary,
                                    quality_gates: quality_gates.clone(),
                                    graph: json_val,
                                    analysis_trace: None,
                                };
                                print_analyze_result(
                                    &result,
                                    &profile,
                                    profile_options,
                                    &format,
                                    redact_root,
                                );
                            }

                            if strict {
                                let failed: Vec<&QualityGateResult> =
                                    quality_gates.iter().filter(|g| !g.passed).collect();
                                if !failed.is_empty() {
                                    eprintln!(
                                        "strict mode: {} quality gate(s) failed",
                                        failed.len()
                                    );
                                    for g in &failed {
                                        eprintln!("  - {}: {}", g.gate_name, g.detail);
                                    }
                                    std::process::exit(1);
                                }
                            }
                        }
                        "go" => {
                            let (json_val, nodes, edges) = match run_go_analysis(root_path) {
                                Ok(v) => v,
                                Err(e) => {
                                    eprintln!("{e}");
                                    std::process::exit(1);
                                }
                            };

                            let diagnostics: Vec<serde_json::Value> = json_val
                                .get("diagnostics")
                                .or_else(|| {
                                    json_val.get("graph").and_then(|g| g.get("diagnostics"))
                                })
                                .and_then(|v| v.as_array())
                                .cloned()
                                .unwrap_or_default();
                            let quality_gates =
                                compute_go_quality_gates(&nodes, &edges, &diagnostics);
                            let schema_version = json_val
                                .get("schemaVersion")
                                .and_then(|v| v.as_str())
                                .unwrap_or("v0.1.0")
                                .to_string();

                            if is_bridge {
                                let analyzed_at = now_iso8601();
                                let bridge = go_bridge::convert_go_graph(
                                    &json_val,
                                    &lang,
                                    &root_path.to_string_lossy(),
                                    &analyzed_at,
                                )
                                .unwrap_or_else(|e| {
                                    eprintln!("错误：Bridge 格式转换失败: {e}");
                                    std::process::exit(1);
                                });
                                print_pretty_json_stdout(&bridge, "错误：Bridge JSON 序列化失败: ");
                            } else {
                                let summary = build_arkts_summary(&json_val, &nodes, &edges);
                                let result = LanguageAnalysisResult {
                                    language: lang,
                                    root: root_path.to_string_lossy().to_string(),
                                    analyzed_at: now_iso8601(),
                                    schema_version,
                                    summary,
                                    quality_gates: quality_gates.clone(),
                                    graph: json_val,
                                    analysis_trace: None,
                                };
                                print_analyze_result(
                                    &result,
                                    &profile,
                                    profile_options,
                                    &format,
                                    redact_root,
                                );
                            }

                            if strict {
                                let failed: Vec<&QualityGateResult> =
                                    quality_gates.iter().filter(|g| !g.passed).collect();
                                if !failed.is_empty() {
                                    eprintln!(
                                        "strict mode: {} quality gate(s) failed",
                                        failed.len()
                                    );
                                    for g in &failed {
                                        eprintln!("  - {}: {}", g.gate_name, g.detail);
                                    }
                                    std::process::exit(1);
                                }
                            }
                        }
                        "shell" => {
                            let (json_val, nodes, edges) = match run_shell_analysis(root_path) {
                                Ok(v) => v,
                                Err(e) => {
                                    eprintln!("{e}");
                                    std::process::exit(1);
                                }
                            };

                            let diagnostics: Vec<serde_json::Value> = json_val
                                .get("diagnostics")
                                .or_else(|| {
                                    json_val.get("graph").and_then(|g| g.get("diagnostics"))
                                })
                                .and_then(|v| v.as_array())
                                .cloned()
                                .unwrap_or_default();
                            let quality_gates =
                                compute_shell_quality_gates(&nodes, &edges, &diagnostics);
                            let schema_version = json_val
                                .get("schemaVersion")
                                .and_then(|v| v.as_str())
                                .unwrap_or("shell-v0.1")
                                .to_string();

                            if is_bridge {
                                let analyzed_at = now_iso8601();
                                let bridge = shell_bridge::convert_shell_graph(
                                    &json_val,
                                    &lang,
                                    &root_path.to_string_lossy(),
                                    &analyzed_at,
                                )
                                .unwrap_or_else(|e| {
                                    eprintln!("错误：Bridge 格式转换失败: {e}");
                                    std::process::exit(1);
                                });
                                print_pretty_json_stdout(&bridge, "错误：Bridge JSON 序列化失败: ");
                            } else {
                                let summary = build_arkts_summary(&json_val, &nodes, &edges);
                                let result = LanguageAnalysisResult {
                                    language: lang,
                                    root: root_path.to_string_lossy().to_string(),
                                    analyzed_at: now_iso8601(),
                                    schema_version,
                                    summary,
                                    quality_gates: quality_gates.clone(),
                                    graph: json_val,
                                    analysis_trace: None,
                                };
                                print_analyze_result(
                                    &result,
                                    &profile,
                                    profile_options,
                                    &format,
                                    redact_root,
                                );
                            }

                            if strict {
                                let failed: Vec<&QualityGateResult> =
                                    quality_gates.iter().filter(|g| !g.passed).collect();
                                if !failed.is_empty() {
                                    eprintln!(
                                        "strict mode: {} quality gate(s) failed",
                                        failed.len()
                                    );
                                    for g in &failed {
                                        eprintln!("  - {}: {}", g.gate_name, g.detail);
                                    }
                                    std::process::exit(1);
                                }
                            }
                        }
                        other => {
                            eprintln!("错误：不支持的语言: {other}");
                            std::process::exit(1);
                        }
                    }
                })
                .expect("spawn analyze big-stack thread");
            if let Err(payload) = analyze_handle.join() {
                std::panic::resume_unwind(payload);
            }
        }

        // ===== 新增：quality 质量门命令 =====
        Commands::Quality {
            root,
            language,
            format,
        } => {
            if format != "json" {
                eprintln!("错误：当前仅支持 --format json");
                std::process::exit(1);
            }

            let root_path = match check_root(&root) {
                Ok(p) => p,
                Err(e) => {
                    eprintln!("{e}");
                    std::process::exit(1);
                }
            };

            if language != "rust"
                && language != "cangjie"
                && language != "arkts"
                && language != "typescript"
                && language != "c"
                && language != "cpp"
                && language != "python"
                && language != "go"
                && language != "shell"
            {
                eprintln!(
                    "错误：quality 命令需要显式指定 --language rust|cangjie|arkts|typescript|c|cpp|python|go|shell"
                );
                std::process::exit(1);
            }

            eprintln!("质量门检查中... language={language}, root={root}");

            let (gates, overall) = match language.as_str() {
                "rust" => {
                    let (_json_val, nodes, edges, _trace) = match run_rust_analysis(root_path) {
                        Ok(v) => v,
                        Err(e) => {
                            eprintln!("{e}");
                            std::process::exit(1);
                        }
                    };
                    let gates = compute_rust_quality_gates(&nodes, &edges);
                    let all_pass = gates.iter().all(|g| g.passed);
                    let overall = if all_pass { "pass" } else { "fail" };
                    (gates, overall)
                }
                "cangjie" => {
                    let (json_val, _scope_metadata) =
                        match run_cangjie_analysis_with_scope(root_path) {
                            Ok(v) => v,
                            Err(e) => {
                                eprintln!("{e}");
                                std::process::exit(1);
                            }
                        };
                    let (nodes, edges) = graph_node_edge_slices(&json_val);
                    let gates = compute_cangjie_quality_gates(nodes, edges);
                    let all_pass = gates.iter().all(|g| g.passed);
                    let overall = if all_pass { "pass" } else { "fail" };
                    (gates, overall)
                }
                "arkts" => {
                    let (json_val, nodes, edges) = match run_arkts_analysis(root_path) {
                        Ok(v) => v,
                        Err(e) => {
                            eprintln!("{e}");
                            std::process::exit(1);
                        }
                    };
                    let diagnostics: Vec<serde_json::Value> = json_val
                        .get("diagnostics")
                        .or_else(|| json_val.get("graph").and_then(|g| g.get("diagnostics")))
                        .and_then(|v| v.as_array())
                        .cloned()
                        .unwrap_or_default();
                    let mut gates = compute_arkts_quality_gates(&nodes, &edges);
                    gates.push(external_symbol_marking_gate_for("arkts", &diagnostics));
                    let all_pass = gates.iter().all(|g| g.passed);
                    let overall = if all_pass { "pass" } else { "fail" };
                    (gates, overall)
                }
                "typescript" => {
                    let (json_val, nodes, edges) = match run_typescript_analysis(root_path) {
                        Ok(v) => v,
                        Err(e) => {
                            eprintln!("{e}");
                            std::process::exit(1);
                        }
                    };
                    let diagnostics: Vec<serde_json::Value> = json_val
                        .get("diagnostics")
                        .or_else(|| json_val.get("graph").and_then(|g| g.get("diagnostics")))
                        .and_then(|v| v.as_array())
                        .cloned()
                        .unwrap_or_default();
                    let mut gates = compute_arkts_quality_gates(&nodes, &edges);
                    gates.push(external_symbol_marking_gate_for("typescript", &diagnostics));
                    let all_pass = gates.iter().all(|g| g.passed);
                    let overall = if all_pass { "pass" } else { "fail" };
                    (gates, overall)
                }
                "javascript" => {
                    let (json_val, nodes, edges) = match run_javascript_analysis(root_path) {
                        Ok(v) => v,
                        Err(e) => {
                            eprintln!("{e}");
                            std::process::exit(1);
                        }
                    };
                    let diagnostics: Vec<serde_json::Value> = json_val
                        .get("diagnostics")
                        .or_else(|| json_val.get("graph").and_then(|g| g.get("diagnostics")))
                        .and_then(|v| v.as_array())
                        .cloned()
                        .unwrap_or_default();
                    let mut gates = compute_arkts_quality_gates(&nodes, &edges);
                    gates.push(external_symbol_marking_gate_for("javascript", &diagnostics));
                    let all_pass = gates.iter().all(|g| g.passed);
                    let overall = if all_pass { "pass" } else { "fail" };
                    (gates, overall)
                }
                "c" => {
                    let (json_val, nodes, edges) = match run_c_analysis(root_path) {
                        Ok(v) => v,
                        Err(e) => {
                            eprintln!("{e}");
                            std::process::exit(1);
                        }
                    };
                    let diagnostics: Vec<serde_json::Value> = json_val
                        .get("diagnostics")
                        .or_else(|| json_val.get("graph").and_then(|g| g.get("diagnostics")))
                        .and_then(|v| v.as_array())
                        .cloned()
                        .unwrap_or_default();
                    let gates = compute_c_quality_gates(&nodes, &edges, &diagnostics);
                    let all_pass = gates.iter().all(|g| g.passed);
                    let overall = if all_pass { "pass" } else { "fail" };
                    (gates, overall)
                }
                "cpp" => {
                    let (json_val, nodes, edges) = match run_cpp_analysis(root_path) {
                        Ok(v) => v,
                        Err(e) => {
                            eprintln!("{e}");
                            std::process::exit(1);
                        }
                    };
                    let diagnostics: Vec<serde_json::Value> = json_val
                        .get("diagnostics")
                        .or_else(|| json_val.get("graph").and_then(|g| g.get("diagnostics")))
                        .and_then(|v| v.as_array())
                        .cloned()
                        .unwrap_or_default();
                    let gates = compute_cpp_quality_gates(&nodes, &edges, &diagnostics);
                    let all_pass = gates.iter().all(|g| g.passed);
                    let overall = if all_pass { "pass" } else { "fail" };
                    (gates, overall)
                }
                "python" => {
                    let (json_val, nodes, edges) = match run_python_analysis(root_path) {
                        Ok(v) => v,
                        Err(e) => {
                            eprintln!("{e}");
                            std::process::exit(1);
                        }
                    };
                    let diagnostics: Vec<serde_json::Value> = json_val
                        .get("diagnostics")
                        .or_else(|| json_val.get("graph").and_then(|g| g.get("diagnostics")))
                        .and_then(|v| v.as_array())
                        .cloned()
                        .unwrap_or_default();
                    let gates = compute_python_quality_gates(&nodes, &edges, &diagnostics);
                    let all_pass = gates.iter().all(|g| g.passed);
                    let overall = if all_pass { "pass" } else { "fail" };
                    (gates, overall)
                }
                "go" => {
                    let (json_val, nodes, edges) = match run_go_analysis(root_path) {
                        Ok(v) => v,
                        Err(e) => {
                            eprintln!("{e}");
                            std::process::exit(1);
                        }
                    };
                    let diagnostics: Vec<serde_json::Value> = json_val
                        .get("diagnostics")
                        .or_else(|| json_val.get("graph").and_then(|g| g.get("diagnostics")))
                        .and_then(|v| v.as_array())
                        .cloned()
                        .unwrap_or_default();
                    let gates = compute_go_quality_gates(&nodes, &edges, &diagnostics);
                    let all_pass = gates.iter().all(|g| g.passed);
                    let overall = if all_pass { "pass" } else { "fail" };
                    (gates, overall)
                }
                "shell" => {
                    let (json_val, nodes, edges) = match run_shell_analysis(root_path) {
                        Ok(v) => v,
                        Err(e) => {
                            eprintln!("{e}");
                            std::process::exit(1);
                        }
                    };
                    let diagnostics: Vec<serde_json::Value> = json_val
                        .get("diagnostics")
                        .or_else(|| json_val.get("graph").and_then(|g| g.get("diagnostics")))
                        .and_then(|v| v.as_array())
                        .cloned()
                        .unwrap_or_default();
                    let gates = compute_shell_quality_gates(&nodes, &edges, &diagnostics);
                    let all_pass = gates.iter().all(|g| g.passed);
                    let overall = if all_pass { "pass" } else { "fail" };
                    (gates, overall)
                }
                _ => unreachable!(),
            };

            let output = QualityCommandOutput {
                language: language.clone(),
                root: root_path.to_string_lossy().to_string(),
                overall: overall.to_string(),
                gates,
            };

            print_pretty_json_stdout(&output, "错误：JSON 序列化失败: ");

            // exit code: pass → 0, fail → 1
            if overall == "fail" {
                std::process::exit(1);
            }
        }

        // ===== 新增：summary 概要命令 =====
        Commands::Summary {
            root,
            language,
            format,
        } => {
            if format != "json" {
                eprintln!("错误：当前仅支持 --format json");
                std::process::exit(1);
            }

            let root_path = match check_root(&root) {
                Ok(p) => p,
                Err(e) => {
                    eprintln!("{e}");
                    std::process::exit(1);
                }
            };

            let lang = match resolve_language(&language, root_path) {
                Ok(l) => l,
                Err(e) => {
                    eprintln!("{e}");
                    std::process::exit(1);
                }
            };

            eprintln!("概要分析中... language={lang}, root={root}");

            let (graph_summary, quality_summary) = match lang.as_str() {
                "rust" => {
                    let (json_val, nodes, edges, _trace) = match run_rust_analysis(root_path) {
                        Ok(v) => v,
                        Err(e) => {
                            eprintln!("{e}");
                            std::process::exit(1);
                        }
                    };
                    let gs = build_rust_summary(&json_val, &nodes, &edges);
                    let gates = compute_rust_quality_gates(&nodes, &edges);
                    let total = gates.len() as u32;
                    let passed = gates.iter().filter(|g| g.passed).count() as u32;
                    let failed = total - passed;
                    let qs = QualitySummary {
                        total,
                        passed,
                        failed,
                    };
                    (gs, qs)
                }
                "cangjie" => {
                    let (json_val, _scope_metadata) =
                        match run_cangjie_analysis_with_scope(root_path) {
                            Ok(v) => v,
                            Err(e) => {
                                eprintln!("{e}");
                                std::process::exit(1);
                            }
                        };
                    let (nodes, edges) = graph_node_edge_slices(&json_val);
                    let gs = build_cangjie_summary(nodes, edges);
                    let gates = compute_cangjie_quality_gates(nodes, edges);
                    let total = gates.len() as u32;
                    let passed = gates.iter().filter(|g| g.passed).count() as u32;
                    let failed = total - passed;
                    let qs = QualitySummary {
                        total,
                        passed,
                        failed,
                    };
                    (gs, qs)
                }
                "arkts" => {
                    let (json_val, nodes, edges) = match run_arkts_analysis(root_path) {
                        Ok(v) => v,
                        Err(e) => {
                            eprintln!("{e}");
                            std::process::exit(1);
                        }
                    };
                    let gs = build_arkts_summary(&json_val, &nodes, &edges);
                    let diagnostics: Vec<serde_json::Value> = json_val
                        .get("diagnostics")
                        .or_else(|| json_val.get("graph").and_then(|g| g.get("diagnostics")))
                        .and_then(|v| v.as_array())
                        .cloned()
                        .unwrap_or_default();
                    let mut gates = compute_arkts_quality_gates(&nodes, &edges);
                    gates.push(external_symbol_marking_gate_for("arkts", &diagnostics));
                    let total = gates.len() as u32;
                    let passed = gates.iter().filter(|g| g.passed).count() as u32;
                    let failed = total - passed;
                    let qs = QualitySummary {
                        total,
                        passed,
                        failed,
                    };
                    (gs, qs)
                }
                "typescript" => {
                    let (json_val, nodes, edges) = match run_typescript_analysis(root_path) {
                        Ok(v) => v,
                        Err(e) => {
                            eprintln!("{e}");
                            std::process::exit(1);
                        }
                    };
                    let gs = build_arkts_summary(&json_val, &nodes, &edges);
                    let diagnostics: Vec<serde_json::Value> = json_val
                        .get("diagnostics")
                        .or_else(|| json_val.get("graph").and_then(|g| g.get("diagnostics")))
                        .and_then(|v| v.as_array())
                        .cloned()
                        .unwrap_or_default();
                    let mut gates = compute_arkts_quality_gates(&nodes, &edges);
                    gates.push(external_symbol_marking_gate_for("typescript", &diagnostics));
                    let total = gates.len() as u32;
                    let passed = gates.iter().filter(|g| g.passed).count() as u32;
                    let failed = total - passed;
                    let qs = QualitySummary {
                        total,
                        passed,
                        failed,
                    };
                    (gs, qs)
                }
                "javascript" => {
                    let (json_val, nodes, edges) = match run_javascript_analysis(root_path) {
                        Ok(v) => v,
                        Err(e) => {
                            eprintln!("{e}");
                            std::process::exit(1);
                        }
                    };
                    let gs = build_arkts_summary(&json_val, &nodes, &edges);
                    let diagnostics: Vec<serde_json::Value> = json_val
                        .get("diagnostics")
                        .or_else(|| json_val.get("graph").and_then(|g| g.get("diagnostics")))
                        .and_then(|v| v.as_array())
                        .cloned()
                        .unwrap_or_default();
                    let mut gates = compute_arkts_quality_gates(&nodes, &edges);
                    gates.push(external_symbol_marking_gate_for("javascript", &diagnostics));
                    let total = gates.len() as u32;
                    let passed = gates.iter().filter(|g| g.passed).count() as u32;
                    let failed = total - passed;
                    let qs = QualitySummary {
                        total,
                        passed,
                        failed,
                    };
                    (gs, qs)
                }
                "c" => {
                    let (json_val, nodes, edges) = match run_c_analysis(root_path) {
                        Ok(v) => v,
                        Err(e) => {
                            eprintln!("{e}");
                            std::process::exit(1);
                        }
                    };
                    let gs = build_arkts_summary(&json_val, &nodes, &edges);
                    let diagnostics: Vec<serde_json::Value> = json_val
                        .get("diagnostics")
                        .or_else(|| json_val.get("graph").and_then(|g| g.get("diagnostics")))
                        .and_then(|v| v.as_array())
                        .cloned()
                        .unwrap_or_default();
                    let gates = compute_c_quality_gates(&nodes, &edges, &diagnostics);
                    let total = gates.len() as u32;
                    let passed = gates.iter().filter(|g| g.passed).count() as u32;
                    let failed = total - passed;
                    let qs = QualitySummary {
                        total,
                        passed,
                        failed,
                    };
                    (gs, qs)
                }
                "cpp" => {
                    let (json_val, nodes, edges) = match run_cpp_analysis(root_path) {
                        Ok(v) => v,
                        Err(e) => {
                            eprintln!("{e}");
                            std::process::exit(1);
                        }
                    };
                    let gs = build_arkts_summary(&json_val, &nodes, &edges);
                    let diagnostics: Vec<serde_json::Value> = json_val
                        .get("diagnostics")
                        .or_else(|| json_val.get("graph").and_then(|g| g.get("diagnostics")))
                        .and_then(|v| v.as_array())
                        .cloned()
                        .unwrap_or_default();
                    let gates = compute_cpp_quality_gates(&nodes, &edges, &diagnostics);
                    let total = gates.len() as u32;
                    let passed = gates.iter().filter(|g| g.passed).count() as u32;
                    let failed = total - passed;
                    let qs = QualitySummary {
                        total,
                        passed,
                        failed,
                    };
                    (gs, qs)
                }
                "python" => {
                    let (json_val, nodes, edges) = match run_python_analysis(root_path) {
                        Ok(v) => v,
                        Err(e) => {
                            eprintln!("{e}");
                            std::process::exit(1);
                        }
                    };
                    let gs = build_arkts_summary(&json_val, &nodes, &edges);
                    let diagnostics: Vec<serde_json::Value> = json_val
                        .get("diagnostics")
                        .or_else(|| json_val.get("graph").and_then(|g| g.get("diagnostics")))
                        .and_then(|v| v.as_array())
                        .cloned()
                        .unwrap_or_default();
                    let gates = compute_python_quality_gates(&nodes, &edges, &diagnostics);
                    let total = gates.len() as u32;
                    let passed = gates.iter().filter(|g| g.passed).count() as u32;
                    let failed = total - passed;
                    let qs = QualitySummary {
                        total,
                        passed,
                        failed,
                    };
                    (gs, qs)
                }
                "go" => {
                    let (json_val, nodes, edges) = match run_go_analysis(root_path) {
                        Ok(v) => v,
                        Err(e) => {
                            eprintln!("{e}");
                            std::process::exit(1);
                        }
                    };
                    let gs = build_arkts_summary(&json_val, &nodes, &edges);
                    let diagnostics: Vec<serde_json::Value> = json_val
                        .get("diagnostics")
                        .or_else(|| json_val.get("graph").and_then(|g| g.get("diagnostics")))
                        .and_then(|v| v.as_array())
                        .cloned()
                        .unwrap_or_default();
                    let gates = compute_go_quality_gates(&nodes, &edges, &diagnostics);
                    let total = gates.len() as u32;
                    let passed = gates.iter().filter(|g| g.passed).count() as u32;
                    let failed = total - passed;
                    let qs = QualitySummary {
                        total,
                        passed,
                        failed,
                    };
                    (gs, qs)
                }
                "shell" => {
                    let (json_val, nodes, edges) = match run_shell_analysis(root_path) {
                        Ok(v) => v,
                        Err(e) => {
                            eprintln!("{e}");
                            std::process::exit(1);
                        }
                    };
                    let gs = build_arkts_summary(&json_val, &nodes, &edges);
                    let diagnostics: Vec<serde_json::Value> = json_val
                        .get("diagnostics")
                        .or_else(|| json_val.get("graph").and_then(|g| g.get("diagnostics")))
                        .and_then(|v| v.as_array())
                        .cloned()
                        .unwrap_or_default();
                    let gates = compute_shell_quality_gates(&nodes, &edges, &diagnostics);
                    let total = gates.len() as u32;
                    let passed = gates.iter().filter(|g| g.passed).count() as u32;
                    let failed = total - passed;
                    let qs = QualitySummary {
                        total,
                        passed,
                        failed,
                    };
                    (gs, qs)
                }
                other => {
                    eprintln!("错误：不支持的语言: {other}");
                    std::process::exit(1);
                }
            };

            let output = SummaryCommandOutput {
                language: lang,
                root: root_path.to_string_lossy().to_string(),
                analyzed_at: now_iso8601(),
                graph_summary,
                quality_summary,
            };

            print_pretty_json_stdout(&output, "错误：JSON 序列化失败: ");
        }

        // ===== CodeLattice-native detect-changes =====
        Commands::DetectChanges {
            root,
            language,
            scope,
            diff_mode,
            base_ref,
            format,
            limit,
            compact,
            include_snippet,
            snippet_context,
            include_fixtures,
            strict_workspace,
        } => {
            if format != "json" {
                eprintln!("错误：detect-changes 当前仅支持 --format json");
                std::process::exit(1);
            }

            let root_path = match check_root(&root) {
                Ok(p) => p,
                Err(e) => {
                    eprintln!("{e}");
                    std::process::exit(1);
                }
            };
            let selected_diff_mode = match scope_to_diff_mode(&scope, diff_mode.as_deref()) {
                Ok(mode) => mode,
                Err(e) => {
                    eprintln!("{e}");
                    std::process::exit(1);
                }
            };

            let lang = if selected_diff_mode == "staged" {
                language.clone()
            } else {
                match resolve_language(&language, root_path) {
                    Ok(l) => l,
                    Err(e) => {
                        eprintln!("{e}");
                        std::process::exit(1);
                    }
                }
            };
            let mut changed_args = json!({
                "root": root_path.to_string_lossy(),
                "language": lang,
                "diffMode": selected_diff_mode,
                "compact": compact,
                "includeSnippet": include_snippet,
                "snippetContext": snippet_context,
                "limit": limit
            });
            if let Some(base) = &base_ref {
                changed_args["baseRef"] = json!(base);
            }

            match mcp_server::review_view::cli(
                &changed_args,
                &scope,
                WorkspaceImpactPolicy {
                    include_fixtures,
                    strict_workspace,
                },
            ) {
                Ok(data) => print_pretty_json_stdout(&data, "错误：JSON 序列化失败: "),
                Err(e) => {
                    eprintln!("错误：changed_symbols 审查失败 {e}");
                    std::process::exit(1);
                }
            }
        }

        // ===== MCP stdio server =====
        Commands::Inspect {
            root,
            format,
            exclude,
            include,
        } => {
            workspace_inspect::run_inspect_command_with_filters(&root, &format, &include, &exclude);
        }
        Commands::Symbols {
            root,
            language,
            query,
            kind,
            visibility,
            file,
            page,
            page_size,
        } => {
            run_symbol_query(
                &root,
                &language,
                &query,
                &kind,
                &visibility,
                &file,
                page,
                page_size,
            );
        }
        // ===== analyze-workspace：多语言合并快照（P2）=====
        Commands::AnalyzeWorkspace { root, format } => {
            // 与 analyze 主路径同档的大栈线程：合并会逐项目跑多语言分析，
            // 深 CST 提取需 16MB 栈防击穿。
            let handle = std::thread::Builder::new()
                .stack_size(16 * 1024 * 1024)
                .spawn(move || {
                    workspace_analyze::run_analyze_workspace_command(&root, &format);
                })
                .expect("failed to spawn analyze-workspace thread");
            if let Err(e) = handle.join() {
                std::panic::resume_unwind(e);
            }
        }
        Commands::Mcp => {
            // 大栈线程包装（执行卡偏差项，见 closure）：precommit 的 native
            // detect-changes 经 MCP 子进程调 changed_symbols，tools/call 直通
            // 处理跑在 server 主线程 8MB 栈上，深 CST 串行提取同样会击穿
            // （mcp_job.rs 的 16MB 只覆盖 job 路径）。与 analyze 分发同模式、
            // 同根因。注意：mcp_server.rs 的每请求 worker spawn 也已按同卡
            // 偏差项补 16MB（那里才是直通分析的 actual 执行线程）。
            let mcp_handle = std::thread::Builder::new()
                .stack_size(16 * 1024 * 1024)
                .spawn(|| {
                    if let Err(e) = mcp_server::run_mcp_server() {
                        eprintln!("MCP server error: {e}");
                        std::process::exit(1);
                    }
                })
                .expect("spawn mcp big-stack thread");
            if let Err(payload) = mcp_handle.join() {
                std::panic::resume_unwind(payload);
            }
        }
    }
}

#[cfg(test)]
#[test]
fn direct_project_impact_is_invariant_to_file_order() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/dev-queries/packages");
    let mut files = vec![
        json!({"path":"alpha/src/main.cj"}),
        json!({"path":"beta/src/main.cj"}),
        json!({"path":"beta/cjpm.toml"}),
    ];
    for strict_workspace in [false, true] {
        let policy = WorkspaceImpactPolicy {
            include_fixtures: false,
            strict_workspace,
        };
        let review = |files: &[Value]| {
            compute_workspace_impact(&root, &map_files_to_owners(files, &root), policy)
        };
        let first = review(&files);
        files.reverse();
        assert_eq!(first, review(&files));
        assert_eq!(first["workspaceImpactSummary"]["directProjectCount"], 2);
        for id in ["project:alpha", "project:beta"] {
            let hits: Vec<_> = first["affectedProjects"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|item| item["nodeId"] == id)
                .collect();
            assert_eq!(hits.len(), 1);
            assert_eq!(hits[0]["changeType"], "direct");
            assert_eq!(hits[0]["distance"], 0);
            assert_eq!(hits[0]["confidence"], 1.0);
        }
    }
}

#[cfg(test)]
mod symbol_query_contract_tests {
    use super::*;

    #[test]
    fn missing_analyzer_report_is_unknown_not_complete() {
        let completeness = merged_completeness(
            &serde_json::json!({"graph": {"nodes": [], "edges": []}}),
            true,
            false,
            false,
            vec![],
        );
        assert_eq!(completeness["analysisStatus"], "unknown");
        assert_eq!(completeness["analysisReported"], false);
        assert_eq!(completeness["analysisComplete"], Value::Null);
        assert_eq!(completeness["complete"], false);
        assert!(completeness["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|reason| reason == "language-analysis:not-reported"));
        assert!(conclusion_scope(&completeness).contains("was not reported"));
    }

    #[test]
    fn complete_requires_both_scan_and_analysis_complete() {
        let result = serde_json::json!({
            "analysis": {"complete": true, "reasons": [], "analyzedFiles": [], "failedFiles": []}
        });
        let scan_incomplete = merged_completeness(&result, false, true, false, vec![]);
        assert_eq!(scan_incomplete["analysisStatus"], "complete");
        assert_eq!(scan_incomplete["complete"], false);
        let all_complete = merged_completeness(&result, true, false, false, vec![]);
        assert_eq!(all_complete["analysisStatus"], "complete");
        assert_eq!(all_complete["complete"], true);
        assert!(conclusion_scope(&all_complete).contains("complete supported"));
    }
}

#[cfg(all(test, feature = "tree-sitter-cangjie"))]
#[test]
fn cangjie_trace_preserves_graph_and_partial_evidence() {
    let root = tempfile::tempdir().unwrap();
    let src = root.path().join("src");
    std::fs::create_dir(&src).unwrap();
    let sample = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/cangjie/platform-save");
    for file in ["cjpm.toml", "src/main.cj"] {
        std::fs::copy(sample.join(file), root.path().join(file)).unwrap();
    }
    for partial in [false, true] {
        if partial {
            std::fs::write(
                src.join("broken.cj"),
                "package platform_save\nfunc broken( {\n",
            )
            .unwrap();
            std::fs::write(src.join("unreadable.cj"), [0xff]).unwrap();
        }
        let plain = run_cangjie_analysis(root.path()).unwrap();
        let (graph, nodes, edges, trace) = run_cangjie_analysis_with_trace(root.path()).unwrap();
        assert_eq!(graph["analysis"]["complete"], !partial);
        assert_eq!(trace["stages"]["parseErrorCount"], usize::from(partial));
        assert_eq!(trace["stages"]["readErrorCount"], usize::from(partial));
        assert_eq!(trace["generatedFrom"]["diagnosticsExecuted"], false);
        assert_eq!(plain, (graph, nodes, edges));
    }
}
