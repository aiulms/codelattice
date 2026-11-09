//! symbol 提取输入账本回归测试（2026-10-23）
//!
//! 复现 counterexample：root package + root 级 `outside.rs`。outside.rs 可读，
//! 但没有 package ownership，从未进入 symbol 提取；报告必须把它显式记为
//! skipped，而不能被下游当成 “analyzed”。
//!
//! 同时固定两个正向行为：
//! - 正常单 package：skipped 为空，included 覆盖全部 src/*.rs ownership 文件；
//! - 有 package owner 但 tree-sitter 解析失败的文件：仍进入提取，并由
//!   TREE_SITTER_PARSE_ERROR diagnostic 报告（不能被误记为 skipped）。

use gitnexus_project_model::diagnostic::codes;
use gitnexus_project_model::model::{
    extraction_skip_reason, extraction_skip_stage, SkippedExtractionInput,
};

fn make_fixture(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "project-model-extraction-inputs-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    dir
}

fn write(root: &std::path::Path, rel: &str, text: &str) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, text).unwrap();
}

fn write_manifest(root: &std::path::Path, name: &str) {
    write(
        root,
        "Cargo.toml",
        &format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
    );
}

#[test]
fn outside_package_file_is_skipped_not_counted_as_analyzed() {
    let dir = make_fixture("outside");
    write_manifest(&dir, "validroot");
    write(&dir, "src/lib.rs", "pub fn okay() {}\n");
    // 可读但语法错误：只有被送进提取才会触发 parse diagnostic
    write(&dir, "outside.rs", "pub fn Lost( { @@@\n");

    let output = gitnexus_project_model::output::inspect_project_model_with_options(
        &dir, true, false, false, false,
    );

    // outside.rs 被发现了，但没有 package owner
    let outside = output
        .source_ownership
        .iter()
        .find(|s| s.source_path == "outside.rs")
        .expect("outside.rs 应出现在 sourceOwnership 中");
    assert_eq!(outside.package, None);
    assert_eq!(outside.ownership_reason, "source-outside-package");

    // included 精确等于真正交给提取的文件
    assert_eq!(
        output.extraction_inputs.included,
        vec!["src/lib.rs".to_string()]
    );

    // skipped 精确等于被输入门控挡住的文件
    assert_eq!(
        output.extraction_inputs.skipped,
        vec![SkippedExtractionInput {
            file: "outside.rs".to_string(),
            stage: extraction_skip_stage::EXTRACT.to_string(),
            reason: extraction_skip_reason::NO_PACKAGE_OWNERSHIP.to_string(),
        }]
    );

    // outside.rs 不得出现在任何 “已提取 / 已解析” 集合
    assert!(!output
        .extraction_inputs
        .included
        .iter()
        .any(|f| f == "outside.rs"));
    assert!(!output.symbols.iter().any(|s| s.source_path == "outside.rs"));
    assert!(!output
        .symbol_diagnostics
        .iter()
        .any(|d| d.source_path == "outside.rs"));

    // symbols 只来自 src/lib.rs 的 okay
    assert_eq!(
        output
            .symbols
            .iter()
            .map(|s| s.name.as_str())
            .collect::<Vec<_>>(),
        vec!["okay"]
    );

    // helper 与实际阶段一致：outside.rs 只出现在 skipped，不在 analyzed
    let stages = gitnexus_project_model::output::extraction_stage_report(&output);
    assert_eq!(stages.included, vec!["src/lib.rs".to_string()]);
    assert_eq!(stages.analyzed, vec!["src/lib.rs".to_string()]);
    assert!(stages.parse_failed.is_empty());
    assert_eq!(stages.skipped, output.extraction_inputs.skipped);

    // serde 契约：camelCase 字段名 + 精确内容
    let json = serde_json::to_value(&output).unwrap();
    assert_eq!(
        json["extractionInputs"],
        serde_json::json!({
            "included": ["src/lib.rs"],
            "skipped": [{
                "file": "outside.rs",
                "stage": "extract",
                "reason": "no-package-ownership",
            }],
        })
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn clean_single_package_has_no_skipped_inputs() {
    let dir = make_fixture("clean");
    write_manifest(&dir, "cleanpkg");
    write(&dir, "src/lib.rs", "pub mod helper;\npub fn okay() {}\n");
    write(&dir, "src/helper.rs", "pub fn helper() {}\n");

    let output = gitnexus_project_model::output::inspect_project_model_with_options(
        &dir, true, false, false, false,
    );

    assert!(
        output.extraction_inputs.skipped.is_empty(),
        "正常单 package 不应有 skipped 输入: {:?}",
        output.extraction_inputs.skipped
    );

    // ownership 中全部 src/*.rs 都应进入提取（顺序与 sourceOwnership 一致）
    let owned_rs: Vec<String> = output
        .source_ownership
        .iter()
        .filter(|s| {
            s.package.is_some()
                && s.source_path.starts_with("src/")
                && s.source_path.ends_with(".rs")
        })
        .map(|s| s.source_path.clone())
        .collect();
    assert_eq!(
        owned_rs,
        vec!["src/helper.rs".to_string(), "src/lib.rs".to_string()]
    );
    assert_eq!(output.extraction_inputs.included, owned_rs);

    // included 中每个文件都至少产出一个 symbol
    let symbol_files: std::collections::BTreeSet<&str> = output
        .symbols
        .iter()
        .map(|s| s.source_path.as_str())
        .collect();
    assert_eq!(
        symbol_files,
        std::collections::BTreeSet::from(["src/helper.rs", "src/lib.rs"])
    );

    let stages = gitnexus_project_model::output::extraction_stage_report(&output);
    assert_eq!(stages.included, owned_rs);
    assert_eq!(stages.analyzed, owned_rs);
    assert!(stages.parse_failed.is_empty());
    assert!(stages.skipped.is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn owned_file_with_parse_error_stays_included_and_reports_parse_diagnostic() {
    let dir = make_fixture("parse-error");
    write_manifest(&dir, "brokenpkg");
    write(&dir, "src/lib.rs", "pub fn okay() {}\n");
    write(&dir, "src/broken.rs", "pub fn broken( { @@@\n");

    let output = gitnexus_project_model::output::inspect_project_model_with_options(
        &dir, true, false, false, false,
    );

    // 有 package owner：仍进入提取，不能被误记为 skipped
    assert_eq!(
        output.extraction_inputs.included,
        vec!["src/broken.rs".to_string(), "src/lib.rs".to_string()]
    );
    assert!(output.extraction_inputs.skipped.is_empty());

    // tree-sitter parse error 由既有 symbolDiagnostics 报告
    let parse_diags: Vec<_> = output
        .symbol_diagnostics
        .iter()
        .filter(|d| d.code == codes::TREE_SITTER_PARSE_ERROR)
        .collect();
    assert_eq!(
        parse_diags.len(),
        1,
        "src/broken.rs 应产生一条 tree-sitter-parse-error: {:?}",
        output.symbol_diagnostics
    );
    assert_eq!(parse_diags[0].source_path, "src/broken.rs");

    // helper：broken.rs 是 parse 阶段失败，不是 extract 阶段跳过
    let stages = gitnexus_project_model::output::extraction_stage_report(&output);
    assert_eq!(stages.analyzed, vec!["src/lib.rs".to_string()]);
    assert_eq!(stages.parse_failed.len(), 1);
    assert_eq!(stages.parse_failed[0].file, "src/broken.rs");
    assert_eq!(stages.parse_failed[0].stage, "parse");
    assert_eq!(stages.parse_failed[0].reason, parse_diags[0].message);
    assert!(stages.skipped.is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn unreadable_source_is_reported_at_read_stage() {
    let dir = make_fixture("read-error");
    write_manifest(&dir, "badutf8");
    write(&dir, "src/lib.rs", "pub fn okay() {}\n");
    // 非 UTF-8 字节：read_to_string 失败，从未进入提取
    std::fs::write(dir.join("src/bad.rs"), [0xff, 0xfe, 0x00, 0x01]).unwrap();

    let output = gitnexus_project_model::output::inspect_project_model_with_options(
        &dir, true, false, false, false,
    );

    assert_eq!(
        output.extraction_inputs.included,
        vec!["src/lib.rs".to_string()]
    );
    assert_eq!(
        output.extraction_inputs.skipped,
        vec![SkippedExtractionInput {
            file: "src/bad.rs".to_string(),
            stage: extraction_skip_stage::READ.to_string(),
            reason: extraction_skip_reason::SOURCE_READ_ERROR.to_string(),
        }]
    );
    assert!(!output.symbols.iter().any(|s| s.source_path == "src/bad.rs"));

    let stages = gitnexus_project_model::output::extraction_stage_report(&output);
    assert_eq!(stages.analyzed, vec!["src/lib.rs".to_string()]);
    assert!(stages.parse_failed.is_empty());
    assert_eq!(stages.skipped, output.extraction_inputs.skipped);

    let _ = std::fs::remove_dir_all(&dir);
}
