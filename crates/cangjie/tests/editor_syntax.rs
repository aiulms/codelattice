#![cfg(feature = "tree-sitter-cangjie")]

use gitnexus_cangjie::extractors::{
    extract_cangjie_symbols_from_tree, parse_cangjie_source, tree_has_material_error_nodes,
};

fn assert_clean(source: &str, function: &str) {
    let tree = parse_cangjie_source(source).expect("parser available");
    assert!(
        !tree_has_material_error_nodes(&tree, source),
        "valid Cangjie must parse without material recovery: {}",
        tree.root_node().to_sexp()
    );
    let symbols = extract_cangjie_symbols_from_tree(source, &tree).expect("extract symbols");
    assert!(symbols.iter().any(|symbol| symbol.name == function));
}

macro_rules! syntax_case {
    ($name:ident, $file:literal, $function:literal) => {
        #[test]
        fn $name() {
            assert_clean(
                include_str!(concat!(
                    "../../../fixtures/cangjie/editor-analysis-regression/syntax/",
                    $file
                )),
                $function,
            );
        }
    };
}

syntax_case!(
    byte_character_return_control,
    "byte-character.cj",
    "byteValue"
);
syntax_case!(
    byte_character_in_call,
    "byte-character-in-call.cj",
    "byteValue"
);
syntax_case!(
    byte_character_in_array,
    "byte-character-in-array.cj",
    "byteValues"
);
syntax_case!(
    contextual_sealed_identifier,
    "contextual-sealed.cj",
    "label"
);
syntax_case!(contextual_open_callee, "open-call.cj", "invokeOpen");
syntax_case!(qualified_enum_match, "qualified-enum-match.cj", "label");
syntax_case!(
    multiline_return_type,
    "multiline-return-type.cj",
    "Holder.value"
);

#[test]
fn byte_characters_are_single_literals_in_every_expression_context() {
    for source in [
        include_str!("../../../fixtures/cangjie/editor-analysis-regression/syntax/byte-character.cj"),
        include_str!("../../../fixtures/cangjie/editor-analysis-regression/syntax/byte-character-in-call.cj"),
        include_str!("../../../fixtures/cangjie/editor-analysis-regression/syntax/byte-character-in-array.cj"),
    ] {
        let tree = parse_cangjie_source(source).expect("parse");
        let mut nodes = vec![tree.root_node()];
        let mut literal_count = 0;
        while let Some(node) = nodes.pop() {
            if node.kind() == "byteLiteral" {
                literal_count += 1;
                assert_eq!(node.utf8_text(source.as_bytes()).unwrap(), "b'x'");
            }
            for index in 0..node.child_count() {
                nodes.push(node.child(index as u32).unwrap());
            }
        }
        // 单独 return b'x' 旧树虽无 ERROR，却把 b 与字符串拆成了两个表达式。
        assert_eq!(literal_count, 1, "{}", tree.root_node().to_sexp());
    }
}

#[test]
fn malformed_source_is_still_rejected() {
    // 真正残缺的声明仍必须失败，不能靠放宽恢复错误掩盖合法语法覆盖缺陷。
    let source = "package syntax_probe\nfunc broken( { @@@\n";
    let tree = parse_cangjie_source(source).expect("recovery tree");
    assert!(tree_has_material_error_nodes(&tree, source));
}
