//! 解析健康度：**同时**统计 `ERROR` 与 `MISSING` 节点。
//!
//! stop-line：不得用"没有 ERROR"判定干净解析；MISSING 与宏相关 ERROR 必须计数、
//! 上报区间，绝不因为错误来自 C 宏就忽略（本适配不做宏展开）。

use serde::{Deserialize, Serialize};
#[cfg(feature = "tree-sitter-objc")]
use std::collections::BTreeSet;

/// 文件级解析状态。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ParseStatus {
    /// 0 ERROR 且 0 MISSING（且 tree-sitter `has_error()` 为 false）。
    #[default]
    Clean,
    /// 存在 ERROR/MISSING，但 AST 仍产出至少一个可识别声明。
    Recovered,
    /// 解析失败，或存在 ERROR/MISSING 且没有任何可识别声明。
    Failed,
}

impl ParseStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Clean => "clean",
            Self::Recovered => "recovered",
            Self::Failed => "failed",
        }
    }
}

/// 单个错误 / 缺失节点的区间与成因。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParseErrorRange {
    /// `error` / `missing` / `unaccounted`。
    pub kind: String,
    /// 1-based 起始行。
    pub line_start: usize,
    /// 1-based 结束行（含）。
    pub line_end: usize,
    /// 1-based 起始列。
    pub column_start: usize,
    /// 1-based 结束列（含）。
    pub column_end: usize,
    /// `macro-related` / `syntax-error` / `missing-token` / `unaccounted-parse-error`。
    pub reason: String,
    /// 命中的 `#define` 名字（仅宏相关错误）。
    pub macro_names: Vec<String>,
}

/// 单文件解析健康度。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileParseHealth {
    pub parse_status: ParseStatus,
    pub error_count: usize,
    pub missing_count: usize,
    pub error_ranges: Vec<ParseErrorRange>,
    /// `root.has_error()` 为 true 但没数到 ERROR/MISSING（防御性标记，不隐藏）。
    pub unaccounted_error: bool,
}

/// 项目级解析健康度汇总。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParseHealthSummary {
    pub clean: usize,
    pub recovered: usize,
    pub failed: usize,
    pub error_count: usize,
    pub missing_count: usize,
}

/// 收集文件内所有 `#define` 名字（含函数式宏）。
#[cfg(feature = "tree-sitter-objc")]
pub fn collect_macro_names(root: &tree_sitter::Node<'_>, source: &str) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    collect_macro_names_into(root, source, &mut names);
    names
}

#[cfg(feature = "tree-sitter-objc")]
fn collect_macro_names_into(
    node: &tree_sitter::Node<'_>,
    source: &str,
    names: &mut BTreeSet<String>,
) {
    if matches!(node.kind(), "preproc_def" | "preproc_function_def") {
        if let Some(name) = node.child_by_field_name("name") {
            let text = source[name.byte_range()].trim();
            if !text.is_empty() {
                names.insert(text.to_string());
            }
        }
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_macro_names_into(&child, source, names);
    }
}

/// 统计 ERROR/MISSING 并判定 `parseStatus`。
///
/// `has_recognizable_decl`：该文件是否提取到至少一个可识别声明
/// （class/impl/category/protocol/method/property/function）。
#[cfg(feature = "tree-sitter-objc")]
pub fn collect_parse_health(
    root: &tree_sitter::Node<'_>,
    source: &str,
    macro_names: &BTreeSet<String>,
    has_recognizable_decl: bool,
) -> FileParseHealth {
    let mut health = FileParseHealth::default();
    scan_errors(
        root,
        source,
        macro_names,
        &mut health.error_ranges,
        &mut health.error_count,
        &mut health.missing_count,
    );

    health.unaccounted_error =
        root.has_error() && health.error_count == 0 && health.missing_count == 0;
    if health.unaccounted_error {
        // tree-sitter 报告 has_error 但遍历没找到 ERROR/MISSING：如实记录，不当作干净。
        health.error_ranges.push(ParseErrorRange {
            kind: "unaccounted".to_string(),
            line_start: root.start_position().row + 1,
            line_end: root.end_position().row + 1,
            column_start: root.start_position().column + 1,
            column_end: root.end_position().column + 1,
            reason: "unaccounted-parse-error".to_string(),
            macro_names: Vec::new(),
        });
    }

    let has_errors = health.error_count > 0 || health.missing_count > 0 || root.has_error();
    health.parse_status = if !has_errors {
        ParseStatus::Clean
    } else if has_recognizable_decl {
        ParseStatus::Recovered
    } else {
        ParseStatus::Failed
    };

    health.error_ranges.sort_by(|a, b| {
        (a.line_start, a.column_start, a.kind.as_str()).cmp(&(
            b.line_start,
            b.column_start,
            b.kind.as_str(),
        ))
    });
    health
}

#[cfg(feature = "tree-sitter-objc")]
fn scan_errors(
    node: &tree_sitter::Node<'_>,
    source: &str,
    macro_names: &BTreeSet<String>,
    ranges: &mut Vec<ParseErrorRange>,
    error_count: &mut usize,
    missing_count: &mut usize,
) {
    let is_error = node.is_error();
    let is_missing = node.is_missing();
    if is_error || is_missing {
        if is_error {
            *error_count += 1;
        }
        if is_missing {
            *missing_count += 1;
        }
        let (reason, macro_hits) = classify_error(node, source, macro_names, is_missing);
        ranges.push(ParseErrorRange {
            kind: if is_error {
                "error".to_string()
            } else {
                "missing".to_string()
            },
            line_start: node.start_position().row + 1,
            line_end: node.end_position().row + 1,
            column_start: node.start_position().column + 1,
            column_end: node.end_position().column + 1,
            reason,
            macro_names: macro_hits,
        });
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        scan_errors(
            &child,
            source,
            macro_names,
            ranges,
            error_count,
            missing_count,
        );
    }
}

/// 判断错误是否与 `#define` 声明/使用文本重合。
///
/// - ERROR 节点通常覆盖使用处文本（如 `END_SCOPE`），直接在该文本里找宏名；
/// - MISSING 节点是零宽的，只能看它所在行的文本（等价于"使用文本"）。
///
/// 命中的宏名随诊断一起上报；本适配不做宏展开，错误照实计数。
#[cfg(feature = "tree-sitter-objc")]
fn classify_error(
    node: &tree_sitter::Node<'_>,
    source: &str,
    macro_names: &BTreeSet<String>,
    is_missing: bool,
) -> (String, Vec<String>) {
    if macro_names.is_empty() {
        return (
            if is_missing {
                "missing-token".to_string()
            } else {
                "syntax-error".to_string()
            },
            Vec::new(),
        );
    }

    let mut hits: BTreeSet<String> = BTreeSet::new();
    let zero_width = node.start_byte() >= node.end_byte();
    if zero_width {
        // 零宽 MISSING 节点没有自身文本，只能看它所在行（即"使用文本"所在行）。
        let line = node.start_position().row;
        if let Some(line_text) = source.lines().nth(line) {
            collect_macro_hits(line_text, macro_names, &mut hits);
        }
    } else {
        // 非零宽 ERROR：只在错误区间文本内匹配宏名，避免"同行有宏名"就误标。
        collect_macro_hits(&source[node.byte_range()], macro_names, &mut hits);
    }

    if hits.is_empty() {
        (
            if is_missing {
                "missing-token".to_string()
            } else {
                "syntax-error".to_string()
            },
            Vec::new(),
        )
    } else {
        ("macro-related".to_string(), hits.into_iter().collect())
    }
}

#[cfg(feature = "tree-sitter-objc")]
fn collect_macro_hits(text: &str, macro_names: &BTreeSet<String>, hits: &mut BTreeSet<String>) {
    for token in tokenize_identifiers(text) {
        if macro_names.contains(token) {
            hits.insert(token.to_string());
        }
    }
}

#[cfg(feature = "tree-sitter-objc")]
fn tokenize_identifiers(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|token| !token.is_empty())
}
