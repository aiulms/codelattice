//! Grammar / ABI 契约：精确版本、ABI 兼容区间、parser 可初始化、node kind 契约。
#![cfg(feature = "tree-sitter-objc")]

use gitnexus_objc::{is_objc_parser_available, objc_capability};

#[test]
fn grammar_abi_is_within_supported_range_and_parser_initializes() {
    let language: tree_sitter::Language = tree_sitter_objc::LANGUAGE.into();
    let abi = language.abi_version();

    assert!(
        abi >= tree_sitter::MIN_COMPATIBLE_LANGUAGE_VERSION,
        "tree-sitter-objc ABI {abi} 低于 tree-sitter 最低兼容 ABI {}",
        tree_sitter::MIN_COMPATIBLE_LANGUAGE_VERSION
    );
    assert!(
        abi <= tree_sitter::LANGUAGE_VERSION,
        "tree-sitter-objc ABI {abi} 高于 tree-sitter 支持的最高 ABI {}",
        tree_sitter::LANGUAGE_VERSION
    );

    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&language)
        .expect("set_language 必须成功（ABI 已断言在兼容区间内）");
}

#[test]
fn grammar_dependency_is_pinned_to_exact_version() {
    // 禁止 `^` 漂移：Cargo.toml 必须是精确版本 `=3.0.2`。
    let manifest = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"))
        .expect("读取 crate manifest");
    assert!(
        manifest.contains(r#"tree-sitter-objc = { version = "=3.0.2""#),
        "tree-sitter-objc 必须精确 pin 到 =3.0.2"
    );
}

#[test]
fn parser_availability_matches_feature_and_capability() {
    assert!(
        is_objc_parser_available(),
        "启用 feature 时 parser 必须可用"
    );
    let capability = objc_capability();
    assert_eq!(capability.language, "objc");
    assert_eq!(capability.status, "supported");
    assert!(capability.reason.is_none());
    assert!(gitnexus_objc::try_init_objc_parser().is_some());
}

#[test]
fn grammar_exposes_the_node_kinds_the_extractors_rely_on() {
    // 防止 grammar 升级后节点名漂移：提取器依赖的节点种类必须真实存在。
    let source = r#"
#define SOME_MACRO 1
@interface Sample : NSObject
@property (nonatomic, strong) NSString *name;
- (void)run:(int)value other:(int)other;
@end

@implementation Sample
- (void)run:(int)value other:(int)other {
    [self setName:@"x"];
    [[Sample alloc] init];
}
@end

@protocol Proto
- (void)protoMethod;
@end

@interface Sample (Cat)
- (void)categoryMethod;
@end

int c_declaration(int value);
int c_function(int value) { return value; }
"#;
    let mut parser = gitnexus_objc::try_init_objc_parser().expect("parser");
    let tree = parser.parse(source, None).expect("parse");
    let root = tree.root_node();
    assert!(!root.has_error(), "fixture 片段不应有解析错误");

    let mut kinds = std::collections::BTreeSet::new();
    collect_kinds(root, &mut kinds);
    for required in [
        "class_interface",
        "class_implementation",
        "protocol_declaration",
        "method_declaration",
        "method_definition",
        "property_declaration",
        "message_expression",
        "function_definition",
        "preproc_def",
        "declaration",
    ] {
        assert!(
            kinds.contains(required),
            "grammar 缺少提取器依赖的节点种类: {required}"
        );
    }
}

fn collect_kinds(node: tree_sitter::Node<'_>, kinds: &mut std::collections::BTreeSet<String>) {
    kinds.insert(node.kind().to_string());
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_kinds(child, kinds);
    }
}
