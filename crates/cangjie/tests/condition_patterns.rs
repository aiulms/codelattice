#![cfg(feature = "tree-sitter-cangjie")]
use gitnexus_cangjie::extractors::{parse_cangjie_source, tree_has_material_error_nodes};
#[test]
fn guard_forms_preserve_coordinates_and_reject_broken_syntax() {
    for (body, valid) in [
        ("match (a) { case -2 => run()\n case -3 => stop() }", true),
        (
            "if (let Some(x) <- a && let Some(y) <- x && y.ok) { run() }",
            true,
        ),
        ("if (a && (let None <- b)) { run() }", true),
        ("use({ => })", true),
        ("match (a) { case - => run() }", false),
        ("if (let Some(x) <- a && let Some(y) <- ) { run() }", false),
        ("use({ => @@@ })", false),
        ("let missing: Int64 = ", false),
    ] {
        let src =
            format!("package fixture\nfunc check(): Unit {{\n{body}\n}}\nfunc tail(): Unit {{}}\n");
        let tree = parse_cangjie_source(&src).unwrap();
        assert_eq!(!tree_has_material_error_nodes(&tree, &src), valid, "{body}");
        if valid {
            let i = src.find("tail").unwrap();
            assert_eq!(
                tree.root_node()
                    .named_descendant_for_byte_range(i, i + 4)
                    .unwrap()
                    .start_position()
                    .row,
                src[..i].lines().count() - 1
            );
        }
    }
}
