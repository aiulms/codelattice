//! 头文件发现、归属、去重与 `.mm` 跳过。
#![cfg(feature = "tree-sitter-objc")]

mod common;

use common::*;
use gitnexus_objc::{ObjcEdgeKind, ObjcNodeKind};

#[test]
fn discovers_sources_and_project_relevant_headers_only() {
    let analysis = analyze("headers");

    // 4 个 .m（App.m / Extra.m / Sub/Deep.m / Sub/Helper.m）+ 2 个被引用 .h
    assert_eq!(analysis.report.discovered_files, 6);
    assert_eq!(analysis.report.parsed_files, 6);
    assert_eq!(analysis.report.analyzed_files, 6);
    assert_eq!(analysis.report.parse_health.clean, 6);
    assert!(analysis.report.failed_files.is_empty());
    // `.mm` 是 skipped 覆盖缺口：不得声称 complete（preflight §5）
    assert!(
        !analysis.report.complete,
        "项目含 skipped .mm 时覆盖率不完整"
    );

    let header_nodes: Vec<&gitnexus_objc::ObjcGraphNode> = analysis
        .graph
        .nodes
        .iter()
        .filter(|node| node.kind == ObjcNodeKind::HeaderFile)
        .collect();
    let mut labels: Vec<&str> = header_nodes
        .iter()
        .map(|node| node.label.as_str())
        .collect();
    labels.sort();
    assert_eq!(
        labels,
        vec!["App.h", "Sub/Helper.h"],
        "只有被 .m 引用的头文件进入图"
    );

    // 未被引用的头文件完全不出现（不 discovered、不建节点、不产符号）
    assert!(
        !analysis
            .graph
            .nodes
            .iter()
            .any(|node| node.label == "Unreferenced.h"),
        "未被引用的头文件不得进入图"
    );
    assert!(
        analysis
            .symbols()
            .all(|symbol| symbol.file != "Unreferenced.h"),
        "未被引用的头文件不得产符号"
    );

    // .mm 被列为 skipped/unsupported，且不分析
    let skipped: Vec<(&str, &str)> = analysis
        .report
        .skipped_files
        .iter()
        .map(|file| (file.file.as_str(), file.reason.as_str()))
        .collect();
    assert_eq!(
        skipped,
        vec![("Legacy.mm", "objective-cpp-unsupported")],
        ".mm 必须记录 unsupported 原因"
    );
    assert!(analysis.symbols().all(|symbol| symbol.file != "Legacy.mm"));
    assert!(!analysis
        .graph
        .nodes
        .iter()
        .any(|node| node.label == "Legacy.mm"));
}

#[test]
fn dedupes_headers_and_records_owner_sources_and_evidence() {
    let analysis = analyze("headers");

    // App.h 被 3 个 .m 引用（App.m 重复 import 两次）——只出现一次
    let app_header = analysis
        .report
        .headers
        .iter()
        .find(|header| header.relative_path == "App.h")
        .expect("App.h 归属记录");
    assert_eq!(
        app_header.owner_sources,
        vec!["App.m", "Extra.m", "Sub/Deep.m"],
        "ownerSources 排序去重"
    );
    assert_eq!(
        app_header.ownership_evidence.len(),
        4,
        "3 个引用方、App.m 有 2 条 import 证据"
    );
    assert!(app_header
        .ownership_evidence
        .iter()
        .all(|evidence| evidence.directive == "#import" && evidence.resolved_path == "App.h"));
    // 子目录引用向上到项目根解析
    assert!(app_header.ownership_evidence.iter().any(|evidence| {
        evidence.source_file == "Sub/Deep.m" && evidence.resolution == "relative-to-project-root"
    }));
    // 同目录解析
    assert!(app_header.ownership_evidence.iter().any(|evidence| {
        evidence.source_file == "App.m" && evidence.resolution == "relative-to-source"
    }));

    let helper_header = analysis
        .report
        .headers
        .iter()
        .find(|header| header.relative_path == "Sub/Helper.h")
        .expect("Sub/Helper.h 归属记录");
    assert_eq!(helper_header.owner_sources, vec!["App.m", "Sub/Helper.m"]);
    assert_eq!(helper_header.ownership_evidence.len(), 2);
    // `#include` 与 `#import` 都识别（引号形式）
    assert!(helper_header.ownership_evidence.iter().any(|evidence| {
        evidence.source_file == "Sub/Helper.m" && evidence.directive == "#include"
    }));

    // 图里只有一个 App.h 节点
    let app_nodes = analysis
        .graph
        .nodes
        .iter()
        .filter(|node| node.label == "App.h")
        .count();
    assert_eq!(app_nodes, 1, "头文件按 canonical 路径去重");
}

#[test]
fn emits_include_edges_only_between_project_files() {
    let analysis = analyze("headers");

    let mut includes: Vec<(String, String)> = analysis
        .graph
        .edges
        .iter()
        .filter(|edge| edge.kind == ObjcEdgeKind::Includes)
        .map(|edge| (edge.source.clone().unwrap_or_default(), edge.target.clone()))
        .collect();
    includes.sort();

    let expected = vec![
        ("file:App.m".to_string(), "file:App.h".to_string()),
        ("file:App.m".to_string(), "file:Sub/Helper.h".to_string()),
        ("file:Extra.m".to_string(), "file:App.h".to_string()),
        ("file:Sub/Deep.m".to_string(), "file:App.h".to_string()),
        (
            "file:Sub/Helper.m".to_string(),
            "file:Sub/Helper.h".to_string(),
        ),
    ];
    assert_eq!(includes, expected, "重复 import 不重复产边");
}

#[test]
fn header_declared_methods_pair_with_implementations() {
    let analysis = analyze("headers");

    let start_symbols: Vec<&gitnexus_objc::ObjcSymbol> = analysis
        .symbols()
        .filter(|symbol| {
            symbol.kind == gitnexus_objc::ObjcSymbolKind::Method
                && symbol.owner.as_deref() == Some("App")
                && symbol.selector.as_deref() == Some("start")
        })
        .collect();
    assert_eq!(start_symbols.len(), 2, "头文件声明 + 源文件实现");
    assert!(start_symbols
        .iter()
        .all(|symbol| symbol.paired_symbol_id.is_some() && !symbol.ambiguous));
    // 头文件侧与实现侧都带 apiSurfaceEvidence（独立于 visibility）
    assert!(start_symbols
        .iter()
        .all(|symbol| symbol.api_surface_evidence.is_some()));
    assert!(start_symbols
        .iter()
        .all(|symbol| symbol.visibility == gitnexus_objc::ObjcVisibility::Unknown));
}

#[test]
fn objective_cpp_only_project_is_unsupported_not_empty_success() {
    let analysis = analyze("objective_cpp_only");

    let capability = analysis.capability();
    assert_eq!(capability.status, "unsupported");
    assert_eq!(
        capability.reason.as_deref(),
        Some("objective-cpp-unsupported")
    );

    assert_eq!(analysis.report.discovered_files, 0);
    assert!(!analysis.report.complete);
    assert_eq!(analysis.report.skipped_files.len(), 1);
    assert_eq!(analysis.report.skipped_files[0].file, "Only.mm");
    assert_eq!(
        analysis.report.skipped_files[0].reason,
        "objective-cpp-unsupported"
    );
    // unsupported 结论不冒充 no_matches
    assert!(analysis.report.no_matches_reason.is_none());
    assert!(analysis.symbols().next().is_none());
}

#[test]
fn mixed_m_and_mm_project_is_not_complete() {
    let analysis = analyze("mixed_objective_cpp");

    assert_eq!(analysis.report.discovered_files, 1, "只有 .m 进入分析范围");
    assert_eq!(analysis.report.parse_health.clean, 1);
    assert!(analysis.report.failed_files.is_empty());
    assert!(analysis.report.recovered_files.is_empty());

    assert_eq!(analysis.report.skipped_files.len(), 1);
    assert_eq!(analysis.report.skipped_files[0].file, "Mixed.mm");
    assert_eq!(
        analysis.report.skipped_files[0].reason,
        "objective-cpp-unsupported"
    );
    assert!(
        !analysis.report.complete,
        "存在 skipped 覆盖缺口时 complete 必须为 false"
    );
    // 有符号 => 不是 no_matches 结论；unsupported 只表达 .mm-only
    assert!(analysis.symbols().next().is_some());
    assert!(analysis.report.no_matches_reason.is_none());
    assert!(analysis.report.unsupported_reason.is_none());
    assert_eq!(analysis.capability().status, "supported");

    // skipped 文件同时出现在 diagnostics 里（不隐藏）
    assert!(analysis.graph.diagnostics.iter().any(|diagnostic| {
        diagnostic.get("kind").and_then(|value| value.as_str()) == Some("unsupported-file")
            && diagnostic.get("file").and_then(|value| value.as_str()) == Some("Mixed.mm")
    }));
}

#[test]
fn skipped_only_coverage_yields_no_matches_incomplete_conclusion() {
    let analysis = analyze("mixed_objective_cpp_empty");

    // `.m` 只有 import，没有可识别声明 => symbol count 0
    assert!(analysis.symbols().next().is_none());
    assert!(!analysis.report.complete);
    assert!(!analysis.report.skipped_files.is_empty());
    assert!(
        analysis.report.unsupported_reason.is_none(),
        "不是 .mm-only 项目"
    );
    assert_eq!(
        analysis.report.no_matches_reason.as_deref(),
        Some("no_matches_incomplete_analysis"),
        "覆盖缺口下的空结果只能是 no_matches_incomplete_analysis"
    );
}

// ---------------------------------------------------------------------------
// Review5 R5 — basename 不构成路径命中证据
// ---------------------------------------------------------------------------

#[test]
fn missing_header_path_is_not_admitted_by_basename() {
    let analysis = analyze("missing-header-path");

    // unrelated/Types.h 不因 basename 相同被当作 missing/Types.h 的命中。
    assert!(
        !analysis
            .report
            .headers
            .iter()
            .any(|header| header.relative_path == "unrelated/Types.h"),
        "basename 兜底不得把未引用头文件纳入图"
    );

    // 该 import 只能以候选/诊断形式保留，不得产 INCLUDES。
    let unresolved: Vec<_> = analysis
        .graph
        .diagnostics
        .iter()
        .filter(|diagnostic| {
            diagnostic.get("kind").and_then(|value| value.as_str())
                == Some("include-basename-only-candidate")
        })
        .collect();
    assert_eq!(unresolved.len(), 1, "缺路径 import 必须留候选诊断");
    assert_eq!(
        unresolved[0]
            .get("includePath")
            .and_then(|value| value.as_str()),
        Some("missing/Types.h")
    );

    // 无 INCLUDES 边（App.m 无可命中头文件）。
    assert!(!analysis
        .graph
        .edges
        .iter()
        .any(|edge| edge.kind == ObjcEdgeKind::Includes));

    // 项目内确实没有 missing/ 目录下的 Types.h：候选诊断而非命中。
    let headers = analysis.project.header_pool.clone();
    assert!(headers
        .iter()
        .any(|path| path.ends_with("unrelated/Types.h")));
    assert!(!headers
        .iter()
        .any(|path| path.to_string_lossy().contains("missing/Types.h")));
}
