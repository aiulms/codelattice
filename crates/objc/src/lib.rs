//! GitNexus Objective-C language adapter.
//!
//! 静态分析 `.m` 源文件与被它们引用的项目相关 `.h` 头文件，产出与 C/C++
//! 适配同构的 graph（repository / source-file / header-file / symbol 节点；
//! OWNS_SOURCE / DEFINES / INCLUDES / CALLS 边）与可复核的 analysis 报告。
//!
//! ## Layout
//!
//! - [`project`] — 项目根识别、`.m`/`.h` 发现、头文件归属与去重、`.mm` 跳过
//! - [`extractors`] — tree-sitter 提取（符号 / selector / 消息 / import / ERROR+MISSING）
//! - [`resolve`] — C 直接调用与 Objective-C 消息解析（无依据不产边）
//! - [`graph`] — graph 输出、diagnostics、analysis 报告
//!
//! ## Feature
//!
//! tree-sitter 依赖在 `tree-sitter-objc` feature 之后（默认关闭，与 C/C++ 适配
//! 一致）。关闭时：
//! - [`is_objc_parser_available`] 返回 `false`
//! - [`objc_capability`] 返回 `status=unsupported, reason=feature-disabled`
//! - [`analyze_objc_project`] 返回 `Err`，**不** panic，也**不**返回"空的成功"
//!
//! ## Stop-lines（与 preflight 一致）
//!
//! - 不做 `.mm` / Objective-C++、Xcode 工程解释、宏展开、动态派发建模、类型推断。
//! - 不产无依据 CALLS，不产悬空 CALLS 边。
//! - objc 符号 visibility 恒为 `unknown`，不默认 public；头文件声明只作为
//!   `apiSurfaceEvidence` 独立证据。
//! - 不把"没有 ERROR"当成干净解析（MISSING 与宏相关 ERROR 都计数）。

pub mod extractors;
pub mod graph;
pub mod project;
pub mod resolve;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[cfg(feature = "tree-sitter-objc")]
pub use extractors::try_init_objc_parser;
pub use extractors::{
    attach_symbol_ids, extract_objc_file, is_objc_parser_available, is_objective_cpp_path,
    ObjcCCallRaw, ObjcDeclarationKind, ObjcFileExtraction, ObjcMessageRaw, ObjcSymbol,
    ObjcSymbolKind, ObjcVisibility, ObjcVisibilitySource, ParseErrorRange, ParseStatus,
    ReceiverProbe, TypeHints,
};
pub use graph::{
    build_objc_graph, CallStats, FailedFile, FileExtraction, ObjcAnalysisReport, ObjcCapability,
    ObjcEdgeKind, ObjcGraphEdge, ObjcGraphNode, ObjcGraphOutput, ObjcNodeKind, RecoveredFile,
    UnresolvedCall, SCHEMA_VERSION,
};
pub use project::{
    discover_objc_project, find_objc_project_root, project_header_admission, relative_path,
    resolve_project_headers, ObjcDiscoveryError, ObjcHeaderAdmission, ObjcHeaderEvidence,
    ObjcHeaderOwnership, ObjcImport, ObjcImportKind, ObjcProject, ObjcSkippedFile,
    ObjcSymlinkExclusion, ObjcUnresolvedImport, OBJC_CPP_UNSUPPORTED_REASON,
    TEST_FAIL_READ_DIR_ENV,
};
pub use resolve::{
    CallResolution, ObjcCCall, ObjcMessage, ProjectIndex, ReceiverKind,
    CONFIDENCE_C_HEADER_DECLARED, CONFIDENCE_C_NAME_ONLY, CONFIDENCE_C_SAME_FILE,
    CONFIDENCE_MESSAGE_CLASS, CONFIDENCE_MESSAGE_SELF, CONFIDENCE_MESSAGE_SUPERCLASS_CHAIN,
    CONFIDENCE_MESSAGE_TYPED_VARIABLE,
};

/// 语言 ID。
pub const LANGUAGE_ID: &str = "objc";

/// feature 关闭时的稳定 unsupported 原因码。
pub const FEATURE_DISABLED_REASON: &str = "feature-disabled";

/// 空分析（无符号）且不完整时的结论码。
pub const NO_MATCHES_INCOMPLETE_REASON: &str = "no_matches_incomplete_analysis";

// ---------------------------------------------------------------------------
// Public API error
// ---------------------------------------------------------------------------

/// 分析失败原因（稳定可匹配，CLI/MCP 直接映射 capability 结论）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ObjcAnalysisError {
    /// `tree-sitter-objc` feature 未启用。
    FeatureDisabled,
    /// 没有找到 Objective-C 项目（无 `.m`/`.mm`）。
    ProjectNotFound(PathBuf),
}

impl std::fmt::Display for ObjcAnalysisError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::FeatureDisabled => write!(
                f,
                "objc-unsupported: {FEATURE_DISABLED_REASON} (build with `--features tree-sitter-objc`)"
            ),
            Self::ProjectNotFound(root) => write!(
                f,
                "objc-unsupported: no Objective-C sources found under {}",
                root.display()
            ),
        }
    }
}

impl std::error::Error for ObjcAnalysisError {}

// ---------------------------------------------------------------------------
// Analysis result
// ---------------------------------------------------------------------------

/// 一次 Objective-C 项目分析的完整结果。
///
/// `graph` 可直接序列化成 CLI 期望的 `{schemaVersion, language, nodes, edges, diagnostics}`；
/// `report` 是 preflight 要求的分析报告；`symbols_by_file` 是按相对路径索引的符号表
/// （供 `symbols` 子命令 / MCP facade 复用）。
#[derive(Debug, Clone)]
pub struct ObjcAnalysis {
    pub root: PathBuf,
    pub project: ObjcProject,
    pub graph: ObjcGraphOutput,
    pub report: ObjcAnalysisReport,
    pub symbols_by_file: BTreeMap<String, Vec<ObjcSymbol>>,
    pub messages_by_file: BTreeMap<String, Vec<ObjcMessage>>,
    pub c_calls_by_file: BTreeMap<String, Vec<ObjcCCall>>,
    pub type_hints_by_file: BTreeMap<String, TypeHints>,
}

impl ObjcAnalysis {
    /// graph JSON（CLI `analyze` 直接使用）。
    pub fn to_json_value(&self) -> serde_json::Value {
        serde_json::to_value(&self.graph).unwrap_or(serde_json::Value::Null)
    }

    /// graph 节点（CLI 兼容形态：`Vec<serde_json::Value>`）。
    pub fn nodes(&self) -> Vec<serde_json::Value> {
        self.to_json_value()
            .get("nodes")
            .and_then(|nodes| nodes.as_array())
            .cloned()
            .unwrap_or_default()
    }

    /// graph 边（CLI 兼容形态）。
    pub fn edges(&self) -> Vec<serde_json::Value> {
        self.to_json_value()
            .get("edges")
            .and_then(|edges| edges.as_array())
            .cloned()
            .unwrap_or_default()
    }

    /// 全部符号（按文件顺序）。
    pub fn symbols(&self) -> impl Iterator<Item = &ObjcSymbol> {
        self.symbols_by_file
            .values()
            .flat_map(|symbols| symbols.iter())
    }

    /// 头文件声明符号 ID（`apiSurfaceEvidence` 的独立证据）。
    pub fn header_declared_symbols(&self) -> &[String] {
        &self.report.header_declared_symbols
    }

    /// 分析是否完整（任一文件 non-clean / 失败 / unsupported 时 false）。
    pub fn is_complete(&self) -> bool {
        self.report.complete
    }

    /// 语言能力结论（`.mm`-only 时为 unsupported）。
    pub fn capability(&self) -> ObjcCapability {
        self.report.capability()
    }
}

// ---------------------------------------------------------------------------
// Capability
// ---------------------------------------------------------------------------

/// 当前构建的 Objective-C 能力声明。
///
/// feature 关闭时返回 `status=unsupported, reason=feature-disabled`，
/// 调用方必须据此返回 unsupported，而不是"空集 = 没有符号"。
pub fn objc_capability() -> ObjcCapability {
    if is_objc_parser_available() {
        ObjcCapability {
            language: LANGUAGE_ID.to_string(),
            status: "supported".to_string(),
            reason: None,
        }
    } else {
        ObjcCapability {
            language: LANGUAGE_ID.to_string(),
            status: "unsupported".to_string(),
            reason: Some(FEATURE_DISABLED_REASON.to_string()),
        }
    }
}

// ---------------------------------------------------------------------------
// Top-level analysis
// ---------------------------------------------------------------------------

/// 分析项目根的 Objective-C 代码。
///
/// 这是 CLI 的唯一入口：
/// ```ignore
/// let analysis = gitnexus_objc::analyze_objc_project(root)?;
/// let json = analysis.to_json_value();
/// let (nodes, edges) = (analysis.nodes(), analysis.edges());
/// ```
///
/// 失败语义（稳定字符串前缀 `objc-unsupported:`）：
/// - feature 关闭 → `Err("objc-unsupported: feature-disabled ...")`
/// - 无 `.m`/`.mm` → `Err("objc-unsupported: no Objective-C sources found ...")`
///
/// `.mm`-only 项目**不**是错误：返回 `Ok`，`report.capability().status=unsupported`、
/// `reason=objective-cpp-unsupported`、`.mm` 进 `skippedFiles`。
pub fn analyze_objc_project(root: &Path) -> Result<ObjcAnalysis, String> {
    analyze_objc_project_typed(root).map_err(|error| error.to_string())
}

/// 同 [`analyze_objc_project`]，但返回稳定枚举错误（CLI 映射 capability 用）。
///
/// Review5 R1：**显式分析根是边界**——本入口只扫描 `root` 之下，不做向上回溯。
/// "向上找根"是独立建议能力（[`find_objc_project_root`]），不得暗中扩大分析范围；
/// 空目录不会触发向上扫描，而是如实返回 `ProjectNotFound`。
pub fn analyze_objc_project_typed(root: &Path) -> Result<ObjcAnalysis, ObjcAnalysisError> {
    if !is_objc_parser_available() {
        return Err(ObjcAnalysisError::FeatureDisabled);
    }
    let project = discover_objc_project(root);
    if project.source_files.is_empty() && project.objective_cpp_files.is_empty() {
        if project.discovery_errors.is_empty() {
            return Err(ObjcAnalysisError::ProjectNotFound(root.to_path_buf()));
        }
        // 发现失败导致的空结果不是"没有源码"（Review5 R2）：带着 discovery
        // 失败证据继续，报告 complete=false，结论 no_matches_incomplete_analysis。
    }
    analyze_objc_project_model(&project)
}

/// 分析一个已发现的项目模型（CLI 已做项目边界裁剪时可直接用）。
pub fn analyze_objc_project_model(
    project: &ObjcProject,
) -> Result<ObjcAnalysis, ObjcAnalysisError> {
    if !is_objc_parser_available() {
        return Err(ObjcAnalysisError::FeatureDisabled);
    }

    use rayon::prelude::*;

    // 1. 并行解析全部 `.m`（一次读取、一次解析、一次提取），再汇聚到 BTreeMap 保持顺序确定。
    let mut source_extractions: BTreeMap<PathBuf, ObjcFileExtraction> = BTreeMap::new();
    let mut file_extractions: Vec<FileExtraction> = Vec::new();
    let mut imports_by_source: BTreeMap<PathBuf, Vec<ObjcImport>> = BTreeMap::new();

    let source_results = project
        .source_files
        .par_iter()
        .map(|path| {
            let relative = relative_path(&project.root, path);
            match std::fs::read_to_string(path) {
                Ok(source) => Ok((path.clone(), extract_objc_file(&source, &relative))),
                Err(error) => Err((relative, error.to_string())),
            }
        })
        .collect::<Vec<_>>();

    let mut source_failures: Vec<FileExtraction> = Vec::new();
    for result in source_results {
        match result {
            Ok((path, extraction)) => {
                imports_by_source.insert(path.clone(), extraction.includes.clone());
                source_extractions.insert(path, extraction);
            }
            Err((relative, reason)) => {
                source_failures.push(FileExtraction {
                    file: relative,
                    failure: Some(("read".to_string(), reason)),
                    ..Default::default()
                });
            }
        }
    }
    source_failures.sort_by(|a, b| a.file.cmp(&b.file));
    file_extractions.extend(source_failures);

    // 2. 头文件归属：只纳入被 `.m` 引号 import 且解析命中的项目 `.h`。
    let header_resolution = resolve_project_headers(project, &imports_by_source);

    // 3. 并行解析项目相关头文件，失败记录按相对路径排序以保持确定性。
    let mut header_extractions: BTreeMap<PathBuf, ObjcFileExtraction> = BTreeMap::new();
    let header_results = header_resolution
        .headers
        .par_iter()
        .map(|header| {
            let relative = header.relative_path.clone();
            match std::fs::read_to_string(&header.path) {
                Ok(source) => Ok((header.path.clone(), extract_objc_file(&source, &relative))),
                Err(error) => Err((relative, error.to_string())),
            }
        })
        .collect::<Vec<_>>();

    let mut header_failures: Vec<FileExtraction> = Vec::new();
    for result in header_results {
        match result {
            Ok((path, extraction)) => {
                header_extractions.insert(path, extraction);
            }
            Err((relative, reason)) => {
                header_failures.push(FileExtraction {
                    file: relative,
                    failure: Some(("read".to_string(), reason)),
                    ..Default::default()
                });
            }
        }
    }
    header_failures.sort_by(|a, b| a.file.cmp(&b.file));
    file_extractions.extend(header_failures);

    // 4. 符号配对（跨文件：.h 声明 + .m 实现）与头文件证据。
    let mut all_symbols: Vec<ObjcSymbol> = Vec::new();
    for extraction in source_extractions
        .values()
        .chain(header_extractions.values())
    {
        all_symbols.extend(extraction.symbols.iter().cloned());
    }
    extractors::symbol::pair_objc_symbols(&mut all_symbols);
    extractors::symbol::attach_api_surface_evidence(&mut all_symbols);

    let mut symbols_by_file: BTreeMap<String, Vec<ObjcSymbol>> = BTreeMap::new();
    for symbol in all_symbols {
        symbols_by_file
            .entry(symbol.file.clone())
            .or_default()
            .push(symbol);
    }
    for symbols in symbols_by_file.values_mut() {
        symbols.sort_by(|a, b| {
            (a.line_start, a.column, a.kind, a.name.as_str()).cmp(&(
                b.line_start,
                b.column,
                a.kind,
                b.name.as_str(),
            ))
        });
    }

    // 5. 项目级索引（解析需要全局类表 + 每文件显式类型提示）。
    let mut type_hints_by_file: BTreeMap<String, TypeHints> = BTreeMap::new();
    let mut project_hints: BTreeMap<String, TypeHints> = BTreeMap::new();
    for (path, extraction) in source_extractions.iter().chain(header_extractions.iter()) {
        let relative = relative_path(&project.root, path);
        type_hints_by_file.insert(relative.clone(), extraction.type_hints.clone());
        project_hints.insert(relative, extraction.type_hints.clone());
    }
    let flat_symbols: Vec<ObjcSymbol> = symbols_by_file
        .values()
        .flat_map(|symbols| symbols.iter().cloned())
        .collect();
    let index = ProjectIndex::build(&flat_symbols, &project_hints);

    // 6. 逐文件组装结果：解析消息与 C 调用（无依据不产边）。
    let mut messages_by_file: BTreeMap<String, Vec<ObjcMessage>> = BTreeMap::new();
    let mut c_calls_by_file: BTreeMap<String, Vec<ObjcCCall>> = BTreeMap::new();

    for path in project.source_files.iter() {
        let relative = relative_path(&project.root, path);
        let Some(extraction) = source_extractions.get(path) else {
            continue;
        };
        let (messages, calls) = resolve_extraction(&index, extraction);
        let file_symbols = symbols_by_file.get(&relative).cloned().unwrap_or_default();
        if !messages.is_empty() {
            messages_by_file.insert(relative.clone(), messages.clone());
        }
        if !calls.is_empty() {
            c_calls_by_file.insert(relative.clone(), calls.clone());
        }
        file_extractions.push(FileExtraction {
            file: relative,
            symbols: file_symbols,
            includes: extraction.includes.clone(),
            messages,
            c_calls: calls,
            health: extraction.health.clone(),
            type_hints: extraction.type_hints.clone(),
            failure: None,
            parsed: extraction.parsed,
        });
    }

    for header in &header_resolution.headers {
        let Some(extraction) = header_extractions.get(&header.path) else {
            continue;
        };
        let (messages, calls) = resolve_extraction(&index, extraction);
        let file_symbols = symbols_by_file
            .get(&header.relative_path)
            .cloned()
            .unwrap_or_default();
        if !messages.is_empty() {
            messages_by_file.insert(header.relative_path.clone(), messages.clone());
        }
        if !calls.is_empty() {
            c_calls_by_file.insert(header.relative_path.clone(), calls.clone());
        }
        file_extractions.push(FileExtraction {
            file: header.relative_path.clone(),
            symbols: file_symbols,
            includes: extraction.includes.clone(),
            messages,
            c_calls: calls,
            health: extraction.health.clone(),
            type_hints: extraction.type_hints.clone(),
            failure: None,
            parsed: extraction.parsed,
        });
    }

    file_extractions.sort_by(|a, b| a.file.cmp(&b.file));

    // 7. graph + 报告
    let built = build_objc_graph(
        project,
        &header_resolution.headers,
        &header_resolution.unresolved,
        &file_extractions,
    );

    Ok(ObjcAnalysis {
        root: project.root.clone(),
        project: project.clone(),
        graph: built.graph,
        report: built.report,
        symbols_by_file: built.symbols_by_file,
        messages_by_file: built.messages_by_file,
        c_calls_by_file: built.c_calls_by_file,
        type_hints_by_file: built.type_hints_by_file,
    })
}

/// 解析单文件的消息与 C 调用（原始记录 -> 终态记录）。
fn resolve_extraction(
    index: &ProjectIndex,
    extraction: &ObjcFileExtraction,
) -> (Vec<ObjcMessage>, Vec<ObjcCCall>) {
    let messages = extraction
        .messages
        .iter()
        .map(|raw| index.resolve_message(raw))
        .collect();
    let calls = extraction
        .calls
        .iter()
        .map(|raw| index.resolve_c_call(raw))
        .collect();
    (messages, calls)
}
