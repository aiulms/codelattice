//! feature 关闭路径：必须返回 unsupported（不 panic、不静默空成功）。
//!
//! 运行方式：`cargo test -p gitnexus-objc`（不带 `--features tree-sitter-objc`）。
#![cfg(not(feature = "tree-sitter-objc"))]

use std::path::{Path, PathBuf};

use gitnexus_objc::{
    analyze_objc_project, analyze_objc_project_typed, extract_objc_file, find_objc_project_root,
    is_objc_parser_available, objc_capability, ObjcAnalysisError,
};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/objc")
        .join(name)
        .canonicalize()
        .expect("fixture 路径")
}

#[test]
fn feature_disabled_reports_unsupported_without_panic() {
    assert!(!is_objc_parser_available());

    let capability = objc_capability();
    assert_eq!(capability.language, "objc");
    assert_eq!(capability.status, "unsupported");
    assert_eq!(capability.reason.as_deref(), Some("feature-disabled"));

    // 显式错误：不返回"空的成功"，也不 panic
    let error = analyze_objc_project(&fixture("selectors")).expect_err("必须返回 unsupported");
    assert!(
        error.contains("feature-disabled"),
        "错误必须给出稳定原因 feature-disabled，实际: {error}"
    );
    assert_eq!(
        analyze_objc_project_typed(&fixture("selectors")).expect_err("必须返回枚举错误"),
        ObjcAnalysisError::FeatureDisabled
    );
}

#[test]
fn feature_disabled_extraction_is_empty_and_flagged() {
    // 无 parser 时提取结果为空，但 `parsed=false` 明确标记"未解析"，
    // 调用方不得把它当"没有符号"的结论。
    let extraction = extract_objc_file("@interface Sample @end", "Sample.m");
    assert!(extraction.symbols.is_empty());
    assert!(!extraction.parsed);
}

#[test]
fn project_discovery_does_not_require_the_parser() {
    let project = find_objc_project_root(&fixture("selectors")).expect("项目根识别不依赖 parser");
    assert_eq!(project.source_files.len(), 1);
    assert!(project
        .source_files
        .iter()
        .all(|path| path.extension().and_then(|ext| ext.to_str()) == Some("m")));
}
