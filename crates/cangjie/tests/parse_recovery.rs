#![cfg(feature = "tree-sitter-cangjie")]

use gitnexus_cangjie::extractors::{
    parse_cangjie_source, tree_has_error_nodes, tree_has_material_error_nodes,
};

#[test]
fn whitespace_only_recovery_error_does_not_fail_valid_file() {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/cangjie/portable-smoke/src/lib/types.cj");
    let source = std::fs::read_to_string(&path).expect("fixture source");
    let tree = parse_cangjie_source(&source).expect("parse");
    // 该合法 fixture 确实含一个仅换行的 ERROR 节点；整棵树有错误，
    // 但不能据此否定文件分析。
    assert!(tree_has_error_nodes(&tree));
    assert!(!tree_has_material_error_nodes(&tree, &source));
}

#[test]
fn malformed_declaration_is_material_recovery_error() {
    let source = "package demo\npublic func Lost( { @@@\n";
    let tree = parse_cangjie_source(source).expect("parse returns recovery tree");
    assert!(tree_has_material_error_nodes(&tree, source));
}
