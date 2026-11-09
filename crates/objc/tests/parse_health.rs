//! 解析健康度：ERROR 与 MISSING 双计数、宏相关标注、recovered/failed、
//! 不完整分析的结论码。
#![cfg(feature = "tree-sitter-objc")]

mod common;

use common::*;
use gitnexus_objc::{ObjcEdgeKind, ObjcNodeKind, ParseStatus};

#[test]
fn counts_error_and_missing_separately() {
    let analysis = analyze("parse_errors");
    let health = &analysis.report.parse_health;

    assert_eq!(health.clean, 1, "Clean.m 干净");
    assert_eq!(health.recovered, 2, "宏错误 + MISSING 都应为 recovered");
    assert_eq!(health.failed, 0);
    assert_eq!(health.error_count, 1, "宏导致的 ERROR 必须计数");
    assert_eq!(health.missing_count, 1, "MISSING 必须单独计数");
    assert!(
        !analysis.report.complete,
        "任一文件 non-clean => complete=false"
    );
    assert!(analysis.report.failed_files.is_empty());

    // clean 文件不得出现在 recovered 列表里；"没有 ERROR"不等于干净解析
    let clean = analysis
        .symbols_by_file
        .keys()
        .any(|file| file == "Clean.m");
    assert!(clean);
    let recovered_files: Vec<&str> = analysis
        .report
        .recovered_files
        .iter()
        .map(|file| file.file.as_str())
        .collect();
    assert_eq!(recovered_files, vec!["MacroError.m", "MissingToken.m"]);
    assert!(!recovered_files.contains(&"Clean.m"));
}

#[test]
fn macro_error_is_marked_macro_related_with_ranges() {
    let analysis = analyze("parse_errors");

    let macro_file = analysis
        .report
        .recovered_files
        .iter()
        .find(|file| file.file == "MacroError.m")
        .expect("MacroError.m 应为 recovered");
    assert_eq!(macro_file.parse_status, ParseStatus::Recovered.as_str());
    assert_eq!(macro_file.error_count, 1);
    assert_eq!(macro_file.missing_count, 0);
    assert_eq!(macro_file.error_ranges.len(), 1);

    let range = &macro_file.error_ranges[0];
    assert_eq!(range.kind, "error");
    assert_eq!(range.reason, "macro-related", "宏相关 ERROR 必须标注");
    assert_eq!(range.macro_names, vec!["END_SCOPE"]);
    assert_eq!(range.line_start, 5);
    assert!(range.column_start >= 1);

    // 图 diagnostics 里同样可见（不隐藏部分失败）
    assert!(analysis.graph.diagnostics.iter().any(|diagnostic| {
        diagnostic.get("file").and_then(|value| value.as_str()) == Some("MacroError.m")
            && diagnostic.get("reason").and_then(|value| value.as_str()) == Some("macro-related")
            && diagnostic.get("nodeKind").and_then(|value| value.as_str()) == Some("error")
    }));
}

#[test]
fn missing_token_is_counted_even_without_error_nodes() {
    let analysis = analyze("parse_errors");

    let missing_file = analysis
        .report
        .recovered_files
        .iter()
        .find(|file| file.file == "MissingToken.m")
        .expect("MissingToken.m 应为 recovered");
    assert_eq!(missing_file.error_count, 0);
    assert_eq!(missing_file.missing_count, 1);
    assert_eq!(missing_file.error_ranges.len(), 1);

    let range = &missing_file.error_ranges[0];
    assert_eq!(range.kind, "missing");
    assert_eq!(range.reason, "missing-token");
    assert!(range.macro_names.is_empty());
    assert_eq!(range.line_start, 2);

    // 宏相关标注只给真正与宏文本重合的错误：MISSING 不得被误标
    assert!(analysis.graph.diagnostics.iter().any(|diagnostic| {
        diagnostic.get("file").and_then(|value| value.as_str()) == Some("MissingToken.m")
            && diagnostic.get("nodeKind").and_then(|value| value.as_str()) == Some("missing")
            && diagnostic.get("reason").and_then(|value| value.as_str()) == Some("missing-token")
    }));
}

#[test]
fn parse_health_counts_appear_in_file_nodes() {
    let analysis = analyze("parse_errors");

    let macro_node = analysis
        .graph
        .nodes
        .iter()
        .find(|node| node.kind == ObjcNodeKind::SourceFile && node.label == "MacroError.m")
        .expect("MacroError.m 文件节点");
    assert_eq!(macro_node.properties["parseStatus"], "recovered");
    assert_eq!(macro_node.properties["errorCount"], 1);
    assert_eq!(macro_node.properties["missingCount"], 0);

    let clean_node = analysis
        .graph
        .nodes
        .iter()
        .find(|node| node.kind == ObjcNodeKind::SourceFile && node.label == "Clean.m")
        .expect("Clean.m 文件节点");
    assert_eq!(clean_node.properties["parseStatus"], "clean");
    assert_eq!(clean_node.properties["errorCount"], 0);
    assert_eq!(clean_node.properties["missingCount"], 0);
}

#[test]
fn failed_file_yields_incomplete_analysis_conclusion() {
    let analysis = analyze("failed_only");

    assert_eq!(analysis.report.parse_health.failed, 1);
    assert_eq!(analysis.report.parse_health.error_count, 1);
    assert!(!analysis.report.complete);
    assert_eq!(analysis.report.failed_files.len(), 1);
    assert_eq!(analysis.report.failed_files[0].file, "Broken.m");
    assert_eq!(analysis.report.failed_files[0].stage, "parse");
    assert_eq!(
        analysis.report.failed_files[0].reason,
        "no-recognizable-declaration"
    );
    assert_eq!(
        analysis.report.no_matches_reason.as_deref(),
        Some("no_matches_incomplete_analysis"),
        "空结果只能是 no_matches_incomplete_analysis"
    );

    // 没有任何符号节点（不产生"看起来成功"的空图）
    assert!(analysis.symbols().next().is_none());
    assert!(!analysis
        .graph
        .nodes
        .iter()
        .any(|node| node.kind == ObjcNodeKind::Symbol));

    // 文件节点仍在（如实暴露失败范围）
    assert!(analysis
        .graph
        .nodes
        .iter()
        .any(|node| node.kind == ObjcNodeKind::SourceFile && node.label == "Broken.m"));
    // CALLS 边一条都没有（无可信调用）
    assert!(!analysis
        .graph
        .edges
        .iter()
        .any(|edge| edge.kind == ObjcEdgeKind::Calls));
}

#[test]
fn clean_project_is_complete_with_zero_counts() {
    let analysis = analyze("messages");

    assert!(analysis.report.complete);
    assert_eq!(analysis.report.parse_health.error_count, 0);
    assert_eq!(analysis.report.parse_health.missing_count, 0);
    assert_eq!(analysis.report.parse_health.failed, 0);
    assert!(analysis.report.failed_files.is_empty());
    assert!(analysis.report.recovered_files.is_empty());
    assert!(analysis.report.no_matches_reason.is_none());
}
