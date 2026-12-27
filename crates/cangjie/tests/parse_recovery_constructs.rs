//! 覆盖 Cangjie 三类真实词法/语法缺口的可组合解析恢复与严格拒绝边界：
//! - 单行字符串内的 `//`（URL、插值字符串、转义引号/反斜杠）
//! - 调用实参列表尾的孤立 `,`（`,)` 尾逗号；不含 `,,` / `(,)` / 参数声明表尾逗号）
//! - `foreign` 声明函数参数表尾的 C 可变参 `...`（`, ...` 或 `...`），以及可变参 arity 诚实性
//! - 与既有 `\n.` 换行点号恢复在同一文件中叠加组合、坐标精确保留、实质错误全局拒绝
//! - 只读验证真实 CJGUI 仓：此前失败的 4 个文件全部恢复且完整 pipeline `failedFiles` 为空
//!   （live CJGUI 测试标记 `#[ignore]`，需显式 `--ignored` 并设置 `CODELATTICE_CJGUI_PATH` 才会运行）
//!
//! 所有测试均为只读分析，不修改 CJGUI 或任何外部仓源码；常规 `cargo test` 不会触碰本地 CJGUI checkout。
#![cfg(feature = "tree-sitter-cangjie")]

use gitnexus_cangjie::extractors::{
    extract_cangjie_symbols_from_tree, parse_cangjie_source, tree_has_error_nodes,
    tree_has_material_error_nodes, try_init_cangjie_parser, CangjieSymbolKind,
};
use gitnexus_cangjie::graph::{
    inspect_cached, inspect_cangjie_project, EdgeKind, FileFacts, FileStore, ReuseStats,
};
use gitnexus_cangjie::project::CangjieProject;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use tree_sitter::{Node, Point, Tree};

fn point_at(source: &str, byte: usize) -> Point {
    assert!(byte <= source.len());
    let head = &source[..byte];
    let row = head.bytes().filter(|&b| b == b'\n').count();
    let line_start = head.rfind('\n').map(|i| i + 1).unwrap_or(0);
    Point::new(row, byte - line_start)
}

/// 未经 `parse_cangjie_source` 恢复的原始 tree-sitter 解析是否含实质错误。
fn raw_parse_has_material_error(source: &str) -> bool {
    let mut parser = try_init_cangjie_parser().expect("parser available");
    let tree = parser.parse(source, None).expect("raw parse");
    fn has_mat(node: Node, src: &str) -> bool {
        if node.is_missing()
            || (node.is_error()
                && node
                    .utf8_text(src.as_bytes())
                    .unwrap_or("")
                    .chars()
                    .any(|c| !c.is_whitespace()))
        {
            return true;
        }
        let mut cursor = node.walk();
        let found = node.children(&mut cursor).any(|c| has_mat(c, src));
        found
    }
    has_mat(tree.root_node(), source)
}

fn collect_nodes<'a>(root: Node<'a>, kind: &str, out: &mut Vec<Node<'a>>) {
    if root.kind() == kind {
        out.push(root);
    }
    let mut cursor = root.walk();
    for child in root.children(&mut cursor) {
        collect_nodes(child, kind, out);
    }
}

fn nodes_of_kind<'a>(tree: &'a Tree, kind: &str) -> Vec<Node<'a>> {
    let mut out = Vec::new();
    collect_nodes(tree.root_node(), kind, &mut out);
    out
}

fn assert_recovers_clean(source: &str) -> Tree {
    assert!(
        raw_parse_has_material_error(source),
        "test input must initially fail parse (otherwise recovery is not exercised)"
    );
    let tree = parse_cangjie_source(source).expect("parse returns tree");
    assert!(
        !tree_has_material_error_nodes(&tree, source),
        "expected clean recovery, got sexp:\n{}",
        tree.root_node().to_sexp()
    );
    tree
}

fn assert_still_material_error(source: &str) {
    assert!(
        raw_parse_has_material_error(source),
        "negative input must contain a real parse error"
    );
    let tree = parse_cangjie_source(source).expect("parse returns recovery tree");
    assert!(
        tree_has_material_error_nodes(&tree, source),
        "malformed syntax must still fail, got clean tree:\n{}",
        tree.root_node().to_sexp()
    );
}

fn find_string_literal<'a>(tree: &'a Tree, source: &str, literal: &str) -> Node<'a> {
    let literals = nodes_of_kind(tree, "stringLiteral");
    literals
        .into_iter()
        .find(|n| n.utf8_text(source.as_bytes()).ok() == Some(literal))
        .unwrap_or_else(|| panic!("stringLiteral not found for {literal:?}"))
}

#[test]
fn url_slashes_in_strings_recover_with_exact_slices() {
    let source = concat!(
        "package demo\n",
        "// 真实行注释含 https://comment.example.com 与 f(1,) 不应被动\n",
        "func build() {\n",
        "    let a = ModalReturnAdapterPolicySource(\"https://api.example.com/v\")\n",
        "    let b = \"//\"\n",
        "    let c = 'https://single.example/path'\n",
        "    let d = \"https://one.example/a\" // 尾随真实注释 // https://tail\n",
        "}\n",
    );
    let tree = assert_recovers_clean(source);
    assert!(
        !tree_has_error_nodes(&tree),
        "recovered tree should have no ERROR/MISSING at all: {}",
        tree.root_node().to_sexp()
    );

    for literal in [
        "\"https://api.example.com/v\"",
        "\"//\"",
        "'https://single.example/path'",
        "\"https://one.example/a\"",
    ] {
        let node = find_string_literal(&tree, source, literal);
        let start = source.find(literal).unwrap();
        assert_eq!(node.start_byte(), start, "byte start must be exact");
        assert_eq!(node.end_byte(), start + literal.len(), "byte end exact");
        assert_eq!(node.start_position(), point_at(source, start));
        assert_eq!(node.end_position(), point_at(source, start + literal.len()));
        assert!(!node.has_error());
    }

    let comments = nodes_of_kind(&tree, "lineComment");
    let texts: Vec<&str> = comments
        .iter()
        .map(|n| n.utf8_text(source.as_bytes()).unwrap())
        .collect();
    assert_eq!(
        texts.len(),
        2,
        "only the two real comments must remain: {texts:?}"
    );
    assert!(texts.contains(&"// 真实行注释含 https://comment.example.com 与 f(1,) 不应被动"));
    assert!(texts.contains(&"// 尾随真实注释 // https://tail"));
}

#[test]
fn interpolated_url_escaped_quotes_and_backslashes_recover() {
    let source = concat!(
        "package demo\n",
        "func net(localAddress: IpAddr, x: String, port: Int64) {\n",
        "    let newEndpoint = \"tcp://127.0.0.1:${localAddress.port}\"\n",
        "    let quoted = \"\\\"https://escaped.example.com/${x}\\\"\"\n",
        "    let backslash = \"\\\\\" // 反斜杠转义后字符串已闭合，后面的 // 是真注释\n",
        "    let after = \"https://after.example/v\"\n",
        "}\n",
    );
    let tree = assert_recovers_clean(source);

    let tcp = find_string_literal(&tree, source, "\"tcp://127.0.0.1:${localAddress.port}\"");
    assert!(!tcp.has_error());
    let inline_exprs = nodes_of_kind(&tree, "inlineExpression");
    assert!(
        inline_exprs
            .iter()
            .any(
                |n| n.utf8_text(source.as_bytes()).ok() == Some("${localAddress.port}")
                    && n.start_byte() > tcp.start_byte()
                    && n.end_byte() < tcp.end_byte()
            ),
        "inlineExpression must stay nested inside recovered tcp string"
    );
    assert!(
        find_string_literal(
            &tree,
            source,
            "\"\\\"https://escaped.example.com/${x}\\\"\""
        )
        .has_error()
            == false
    );
    assert!(find_string_literal(&tree, source, "\"\\\\\"")
        .utf8_text(source.as_bytes())
        .is_ok());

    let comments = nodes_of_kind(&tree, "lineComment");
    assert_eq!(
        comments.len(),
        1,
        "escaped backslash must not eat closing quote"
    );
    assert_eq!(
        comments[0].utf8_text(source.as_bytes()).unwrap(),
        "// 反斜杠转义后字符串已闭合，后面的 // 是真注释"
    );
}

#[test]
fn nested_strings_in_interpolation_and_comment_delimiters_stay_exact() {
    let source = concat!(
        "package demo\n",
        "// \"https://in-real-comment.example 未闭合引号也不能影响词法状态\n",
        "func nested(port: Int64) {\n",
        "    let outer = \"outer:// ${\"nested://inner\"} tail\"\n",
        "    let blockInInterp = \"tcp://h:${port /* // 块注释里的斜杠不是字符串 */ + 1}/x\"\n",
        "}\n",
    );
    let tree = assert_recovers_clean(source);
    find_string_literal(&tree, source, "\"outer:// ${\"nested://inner\"} tail\"");
    find_string_literal(&tree, source, "\"nested://inner\"");
    find_string_literal(
        &tree,
        source,
        "\"tcp://h:${port /* // 块注释里的斜杠不是字符串 */ + 1}/x\"",
    );

    let blocks = nodes_of_kind(&tree, "blockComment");
    assert_eq!(blocks.len(), 1);
    assert_eq!(
        blocks[0].utf8_text(source.as_bytes()).unwrap(),
        "/* // 块注释里的斜杠不是字符串 */"
    );
    let line_comments = nodes_of_kind(&tree, "lineComment");
    assert_eq!(line_comments.len(), 1);
    assert_eq!(
        line_comments[0].utf8_text(source.as_bytes()).unwrap(),
        "// \"https://in-real-comment.example 未闭合引号也不能影响词法状态"
    );
}

#[test]
fn raw_and_multiline_strings_with_slashes_do_not_confuse_recovery() {
    let source = concat!(
        "package demo\n",
        "func rawAndMulti(x: Int64) {\n",
        "    let r1 = #\"raw // path without close\"#\n",
        "    let r2 = ##\"raw // double \" single\"##\n",
        "    let ml = \"\"\"\n",
        "    // inside multiline string \"quote\"\n",
        "    ${x} end\n",
        "    \"\"\"\n",
        "    // 真注释在 raw 与多行字符串之后\n",
        "    let u = \"https://after-raw.example/v\"\n",
        "}\n",
    );
    let tree = assert_recovers_clean(source);
    assert!(
        !tree_has_error_nodes(&tree),
        "{}",
        tree.root_node().to_sexp()
    );
    for expected in [
        "#\"raw // path without close\"#",
        "##\"raw // double \" single\"##",
    ] {
        // 外部 scanner 对 raw string 的 end 标记会延伸到行尾换行（初判无错时即如此），
        // 因此精确校验起始字节与文本前缀，验证字符串内部 `//` 完整保留且未引起错误。
        let expected_start = source.find(expected).unwrap();
        let node = nodes_of_kind(&tree, "stringLiteral")
            .into_iter()
            .find(|n| {
                n.start_byte() == expected_start
                    && n.utf8_text(source.as_bytes())
                        .is_ok_and(|t| t.starts_with(expected))
            })
            .unwrap_or_else(|| panic!("raw stringLiteral not found at {expected_start}"));
        assert!(!node.has_error());
    }
    find_string_literal(&tree, source, "\"https://after-raw.example/v\"");
    let comments: Vec<Node> = nodes_of_kind(&tree, "lineComment")
        .into_iter()
        .filter(|n| {
            let mut cur = *n;
            while let Some(p) = cur.parent() {
                if p.kind() == "stringLiteral" {
                    return false;
                }
                cur = p;
            }
            true
        })
        .collect();
    assert_eq!(
        comments.len(),
        1,
        "only the real comment outside stringLiteral must exist outside strings"
    );
    assert_eq!(
        comments[0].utf8_text(source.as_bytes()).unwrap(),
        "// 真注释在 raw 与多行字符串之后"
    );
}

#[test]
fn trailing_comma_in_call_suffix_recovers() {
    let source = concat!(
        "package demo\n",
        "func edit(directory: String) {\n",
        "    let simple = replace(\"a,\", \"b,\",)\n",
        "    let unknown = wrap(directory, \"name\",\n",
        "        uiDocumentTestJson().replace(\"\\\"format_version\\\":1,\",\n",
        "            \"\\\"format_version\\\":1,\\\"endpoint\\\":{},\",))\n",
        "    let multi = g(1,\n",
        "        2,\n",
        "    )\n",
        "    let commented = h(1, /* 注释里的 ,) 不能跳 */) // 调用后注释\n",
        "}\n",
    );
    let tree = assert_recovers_clean(source);
    assert!(
        !tree_has_error_nodes(&tree),
        "{}",
        tree.root_node().to_sexp()
    );

    let suffixes = nodes_of_kind(&tree, "callSuffix");
    assert!(suffixes.len() >= 4);
    for cs in &suffixes {
        assert!(!cs.has_error());
        let bytes = source.as_bytes();
        assert_eq!(bytes[cs.start_byte()], b'(', "callSuffix must start at `(`");
        assert_eq!(bytes[cs.end_byte() - 1], b')', "callSuffix must end at `)`");
        assert_eq!(cs.start_position(), point_at(source, cs.start_byte()));
        assert_eq!(cs.end_position(), point_at(source, cs.end_byte()));
    }

    // 验证 CJGUI 真实 `replace(...,)` 恢复后恰好有两个实参 stringLiteral 子节点。
    let target_paren = source
        .find(".replace(\"\\\"format_version\\\":1,\"")
        .unwrap()
        + ".replace".len();
    let outer_call = suffixes
        .iter()
        .find(|cs| cs.start_byte() == target_paren)
        .copied()
        .expect("replace callSuffix present");
    let named_kinds: Vec<&str> = {
        let mut cursor = outer_call.walk();
        outer_call
            .named_children(&mut cursor)
            .map(|n| n.kind())
            .collect()
    };
    assert_eq!(named_kinds, vec!["stringLiteral", "stringLiteral"]);

    let block_comments = nodes_of_kind(&tree, "blockComment");
    assert_eq!(block_comments.len(), 1);
    assert_eq!(
        block_comments[0].utf8_text(source.as_bytes()).unwrap(),
        "/* 注释里的 ,) 不能跳 */"
    );
    let line_comments = nodes_of_kind(&tree, "lineComment");
    assert_eq!(line_comments.len(), 1);
    assert_eq!(
        line_comments[0].utf8_text(source.as_bytes()).unwrap(),
        "// 调用后注释"
    );
}

#[test]
fn invalid_comma_forms_and_param_lists_still_fail() {
    let cases = [
        "package demo\nfunc f() { g(,) }\n",
        "package demo\nfunc f() { g(1,,) }\n",
        "package demo\nfunc f() { g(,,) }\n",
        "package demo\nfunc f() { g(1, 2,,) }\n",
        "package demo\nfunc f(,) {}\n",
        "package demo\nfunc f(a: Int32,): Unit {}\n",
    ];
    for src in cases {
        assert_still_material_error(src);
    }

    // 与可恢复 URL `//` 同文件时，非法逗号仍不能被部分恢复掩盖。
    let mixed = concat!(
        "package demo\n",
        "func f() {\n",
        "    let ok = \"https://recoverable.example/v\"\n",
        "    g(1,,)\n",
        "}\n",
    );
    assert_still_material_error(mixed);
}

#[test]
fn foreign_variadic_declarations_recover_with_honest_arity() {
    let source = concat!(
        "package demo\n",
        "foreign {\n",
        "    func open(path: CString, flags: Int32, ...): Int32\n",
        "    func close(fd: Int32): Int32\n",
        "}\n",
        "foreign func printf(fmt: CString, ...): Int32\n",
        "foreign func onlyDots(...): Int32\n",
    );
    let tree = assert_recovers_clean(source);

    for (name, expected_pl) in [
        ("open", "(path: CString, flags: Int32, ...)"),
        ("printf", "(fmt: CString, ...)"),
        ("onlyDots", "(...)"),
    ] {
        let pls = nodes_of_kind(&tree, "parameterList");
        let matched = pls
            .iter()
            .find(|pl| {
                let fd = pl.parent().unwrap();
                let fname = (0..fd.named_child_count())
                    .filter_map(|i| fd.named_child(i as u32))
                    .find(|c| c.kind() == "funcName")
                    .and_then(|n| n.utf8_text(source.as_bytes()).ok())
                    .unwrap_or("");
                fname == name && pl.utf8_text(source.as_bytes()).ok() == Some(expected_pl)
            })
            .copied()
            .unwrap_or_else(|| panic!("parameterList not found for {name}"));
        assert!(!matched.has_error(), "recovered parameterList has no error");
        // source 未修改：parameterList 源码切片仍完整包含 `...`。
        assert!(expected_pl.contains("..."));
        let start = source.find(expected_pl).unwrap();
        assert_eq!(matched.start_byte(), start);
        assert_eq!(matched.end_byte(), start + expected_pl.len());
        assert_eq!(matched.start_position(), point_at(source, start));
        assert_eq!(
            matched.end_position(),
            point_at(source, start + expected_pl.len())
        );
    }

    let symbols = extract_cangjie_symbols_from_tree(source, &tree).expect("symbols");
    let find_sym = |name: &str| {
        symbols
            .iter()
            .find(|s| s.kind == CangjieSymbolKind::Function && s.name == name)
            .unwrap_or_else(|| panic!("function symbol {name} missing: {symbols:?}"))
    };
    assert_eq!(
        find_sym("open").arity,
        None,
        "variadic open must not claim fixed arity"
    );
    assert_eq!(find_sym("printf").arity, None);
    assert_eq!(find_sym("onlyDots").arity, None);
    assert_eq!(
        find_sym("close").arity,
        Some(1),
        "non-variadic foreign sibling keeps exact arity"
    );
    assert_eq!(find_sym("open").start_line, 3);
    assert_eq!(find_sym("close").start_line, 4);
    assert_eq!(find_sym("printf").start_line, 6);
    assert_eq!(find_sym("onlyDots").start_line, 7);
}

#[test]
fn non_foreign_variadic_and_malformed_variadic_still_fail() {
    let cases = [
        "package demo\nfunc f(...): Unit {}\n",
        "package demo\nfunc f(a: Int32, ...): Unit {}\n",
        // 与可恢复 URL `//` 同文件，非 foreign `...` 仍必须失败。
        "package demo\nfunc f(a: Int32, ...): Unit { let u = \"https://ok.example/a\" }\n",
        // foreign 块内 class 的方法不属于 foreign C 函数直接声明。
        "package demo\nforeign {\n    class C {\n        func f(a: Int32, ...): Int32\n    }\n}\n",
        // 重复省略号：`..., ...` 不能靠跳掉最后一个逗号省略号而放行。
        "package demo\nforeign {\n    func open(path: CString, ..., ...): Int32\n}\n",
    ];
    for src in cases {
        assert_still_material_error(src);
    }
}

#[test]
fn all_four_constructs_compose_with_exact_coordinates_lf_and_crlf() {
    let lf_lines = [
        "package demo",
        "",
        "// 顶部真注释：含 ,) 与 ... 与 https://nope.example",
        "foreign {",
        "    func open(path: CString, flags: Int32, ...): Int32",
        "    func close(fd: Int32): Int32",
        "}",
        "func afterForeign(p: CString, f: Int32): Int32 {",
        "    let tag = \"中文前缀标签\"; let url = \"https://api.example.com/v\"",
        "    let ep = \"tcp://127.0.0.1:${localAddress.port}\"",
        "    let s = structure.replace(\"\\\\\", \"\\\\\\\\\").replace(\"\\\"\", \"\\\\\\\"\")",
        "        .replace(\"endpoint\", \"{}\")",
        "    let unknown = s.replace(\"\\\"format_version\\\":1,\",",
        "        \"\\\"format_version\\\":1,\\\"endpoint\\\":{},\",)",
        "    let trailingReal = 1 // 尾部真注释带 \"引号",
        "    return close(f)",
        "}",
        "public func AfterAllRecovery(): Int64 {",
        "    let obj = Builder()",
        "        .build()",
        "    return 42",
        "}",
    ];
    for sep in ["\n", "\r\n"] {
        let source = format!("{}{sep}", lf_lines.join(sep));

        // 输入中“前缀标签”与 URL 同行且含多字节 UTF-8，验证 Point.column 是字节列而非字符数。
        let url_lit = "\"https://api.example.com/v\"";
        let url_start = source.find(url_lit).unwrap();
        let ep_lit = "\"tcp://127.0.0.1:${localAddress.port}\"";
        let ep_start = source.find(ep_lit).unwrap();
        let line_start = source[..url_start].rfind('\n').map(|i| i + 1).unwrap_or(0);
        let char_col = source[line_start..url_start].chars().count();
        assert!(
            url_start - line_start > char_col,
            "UTF-8 line must differ byte vs char column"
        );

        let tree = assert_recovers_clean(&source);
        assert!(
            !tree_has_error_nodes(&tree),
            "no residual error expected:\n{}",
            tree.root_node().to_sexp()
        );

        // 1. `//` 字符串节点源码切片与 Point 坐标精确。
        for (lit, start) in [(url_lit, url_start), (ep_lit, ep_start)] {
            let n = find_string_literal(&tree, &source, lit);
            assert_eq!(n.start_byte(), start);
            assert_eq!(n.end_byte(), start + lit.len());
            assert_eq!(n.start_position(), point_at(&source, start));
            assert_eq!(n.end_position(), point_at(&source, start + lit.len()));
            assert_eq!(
                source[n.start_byte()..n.end_byte()].as_bytes(),
                lit.as_bytes()
            );
        }

        // 2. `foreign` 可变参 `parameterList` 切片含 `...` 且父链属于 foreignBody。
        let open_pl_text = "(path: CString, flags: Int32, ...)";
        let open_pl = nodes_of_kind(&tree, "parameterList")
            .into_iter()
            .find(|pl| pl.utf8_text(source.as_bytes()).ok() == Some(open_pl_text))
            .expect("open parameterList recovered");
        let open_pl_start = source.find(open_pl_text).unwrap();
        assert!(!open_pl.has_error());
        assert_eq!(open_pl.start_byte(), open_pl_start);
        assert_eq!(open_pl.start_position(), point_at(&source, open_pl_start));
        let fd = open_pl.parent().unwrap();
        assert_eq!(fd.kind(), "functionDefinition");
        assert_eq!(fd.parent().unwrap().kind(), "foreignBody");

        // 3. `\n.` 点号 `fieldAccess` 起点与原始 `.` 字节/坐标精确。
        for method_lit in [".replace(\"endpoint\", \"{}\")", ".build()"] {
            let dot_byte = source.find(method_lit).unwrap();
            let fa = nodes_of_kind(&tree, "fieldAccess")
                .into_iter()
                .find(|n| n.start_byte() == dot_byte)
                .unwrap_or_else(|| panic!("fieldAccess at dot {dot_byte} must exist"));
            assert!(!fa.has_error());
            assert_eq!(fa.start_byte(), dot_byte);
            assert_eq!(fa.start_position(), point_at(&source, dot_byte));
        }

        // 4. 尾逗号 `replace` callSuffix 范围精确，`...` 未泄漏进后续函数定义。
        let replace_paren = source
            .find(".replace(\"\\\"format_version\\\":1,\"")
            .unwrap()
            + ".replace".len();
        let cs = nodes_of_kind(&tree, "callSuffix")
            .into_iter()
            .find(|cs| cs.start_byte() == replace_paren)
            .expect("outer replace callSuffix");
        assert!(!cs.has_error());
        assert_eq!(source.as_bytes()[cs.start_byte()], b'(');
        assert_eq!(source.as_bytes()[cs.end_byte() - 1], b')');
        assert_eq!(cs.end_position(), point_at(&source, cs.end_byte()));

        // 5. 恢复点后函数符号行号与字节位置完全一致，真实注释一个不少。
        let symbols = extract_cangjie_symbols_from_tree(&source, &tree).expect("symbols");
        let after = symbols
            .iter()
            .find(|s| s.name == "AfterAllRecovery")
            .expect("AfterAllRecovery symbol");
        let after_expected_line = source[..source.find("public func AfterAllRecovery").unwrap()]
            .bytes()
            .filter(|&b| b == b'\n')
            .count()
            + 1;
        assert_eq!(after.start_line, after_expected_line);

        let comments = nodes_of_kind(&tree, "lineComment");
        let texts: Vec<&str> = comments
            .iter()
            .map(|n| n.utf8_text(source.as_bytes()).unwrap())
            .collect();
        assert_eq!(
            texts.len(),
            2,
            "exactly two real comments survive: {texts:?}"
        );
        assert!(texts.contains(&"// 顶部真注释：含 ,) 与 ... 与 https://nope.example"));
        assert!(texts.contains(&"// 尾部真注释带 \"引号"));
    }
}

#[test]
fn url_string_then_newline_dot_and_real_comment_guard_compose() {
    // URL 行紧跟 `\n.` 链：前一行 `//` 在字符串内（不是真行注释），必须能联合恢复。
    let chained = concat!(
        "package demo\n",
        "func chain() {\n",
        "    let u = \"https://api.example.com/v\"\n",
        "        .trim()\n",
        "}\n",
    );
    let tree = assert_recovers_clean(chained);
    find_string_literal(&tree, chained, "\"https://api.example.com/v\"");
    assert!(nodes_of_kind(&tree, "fieldAccess")
        .iter()
        .any(|n| n.start_byte() == chained.find(".trim()").unwrap() && !n.has_error()));

    // 对照：真实 `//` 行注释末尾紧跟行首点号时，绝不能跳过换行把点号吃进注释或误判为成员访问。
    let after_real_comment = concat!(
        "package demo\n",
        "func c() {\n",
        "    let x = 1 // 真注释\n",
        "        .foo\n",
        "}\n",
    );
    assert_still_material_error(after_real_comment);
}

#[test]
fn combined_constructs_with_unrelated_malformed_code_still_fail() {
    let source = concat!(
        "package demo\n",
        "foreign {\n",
        "    func open(path: CString, flags: Int32, ...): Int32\n",
        "}\n",
        "func brokenAlso(p: CString) {\n",
        "    let url = \"https://ok.example/v\"\n",
        "    let ok = obj\n",
        "        .method()\n",
        "    let trailing = call(1, 2,)\n",
        "    let bad = (1 + \n",
        "}\n",
        "public func Lost( { @@@\n",
    );
    assert_still_material_error(source);
}

fn temp_root(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let root = std::env::temp_dir().join(format!("cl-cj-w1a-{tag}-{}-{nanos}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    root
}

fn write_project(root: &Path, pkg: &str, files: &[(&str, &str)]) {
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("cjpm.toml"),
        format!("[package]\nname = \"{pkg}\"\nversion = \"1.0.0\"\nsrc-dir = \"src\"\n"),
    )
    .unwrap();
    for (rel, body) in files {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }
}

#[test]
fn variadic_foreign_arity_does_not_confirm_or_reject_by_fixed_count() {
    let root = temp_root("ffi-arity");
    write_project(
        &root,
        "ffivariadic",
        &[(
            "src/lib.cj",
            r#"package ffivariadic

foreign {
    func open(path: CString, flags: Int32, ...): Int32
    func close(fd: Int32): Int32
}

public func callVariadic(p: CString, f: Int32, mode: Int32): Int32 {
    let a = open(p, f)
    let b = open(p, f, mode)
    let c = close(f)
    return a + b + c
}
"#,
        )],
    );

    let graph = inspect_cangjie_project(&root).expect("inspect temp project");
    assert!(
        graph.analysis.failed_files.is_empty(),
        "temp project must parse without failures: {:?}",
        graph.analysis.failed_files
    );

    let open_node = graph
        .nodes
        .iter()
        .find(|n| n.label == "open" && n.properties["symbolKind"] == "function")
        .expect("open symbol node");
    assert_eq!(open_node.properties["arity"], serde_json::Value::Null);
    assert!(!open_node.id.contains("#"));

    let close_node = graph
        .nodes
        .iter()
        .find(|n| n.label == "close" && n.properties["symbolKind"] == "function")
        .expect("close symbol node");
    assert_eq!(close_node.properties["arity"].as_u64(), Some(1));

    // 两个 open 调用（2 实参与 3 实参）都必须保留为候选（不因定长 arity 被错误排除），
    // 同时标记为不确定（binding_not_proven），绝不按固定参数个数生成确认 CALLS 边。
    let caller = graph
        .nodes
        .iter()
        .find(|n| n.label == "callVariadic")
        .expect("caller node");
    let unresolved = caller.properties["unresolvedCalls"]
        .as_array()
        .expect("variadic calls stay in unresolvedCalls with candidate links");
    let open_sites: Vec<&serde_json::Value> = unresolved
        .iter()
        .filter(|s| s["expression"] == "open")
        .collect();
    assert_eq!(open_sites.len(), 2);
    let mut counts: Vec<u64> = open_sites
        .iter()
        .map(|s| s["argumentCount"].as_u64().unwrap())
        .collect();
    counts.sort_unstable();
    assert_eq!(counts, vec![2, 3]);
    for site in &open_sites {
        assert_eq!(site["reason"], "binding_not_proven");
        let ids = site["candidateIds"].as_array().unwrap();
        assert!(ids.iter().any(|id| id == &open_node.id));
    }

    let open_package_calls_edges: Vec<_> = graph
        .edges
        .iter()
        .filter(|e| {
            e.kind == EdgeKind::Calls
                && e.target_id == open_node.id
                && e.properties["reason"]
                    .as_str()
                    .is_some_and(|r| r.starts_with("cangjie-function-call"))
        })
        .collect();
    assert!(
        open_package_calls_edges.is_empty(),
        "variadic calls must never be confirmed as fixed-arity package calls"
    );

    // 定长 foreign 函数 close 仍正常确认调用。
    let close_confirmed = graph.edges.iter().any(|e| {
        e.kind == EdgeKind::Calls
            && e.target_id == close_node.id
            && e.source_id == caller.id
            && e.properties["reason"] == "cangjie-function-call"
    });
    assert!(
        close_confirmed,
        "non-variadic foreign function close still resolves"
    );

    std::fs::remove_dir_all(&root).ok();
}

#[derive(Default)]
struct MemoryFileStore {
    entries: HashMap<(PathBuf, u64), String>,
    current_keys: HashMap<PathBuf, u64>,
    saved_count: usize,
}

impl MemoryFileStore {
    fn hash_source(source: &str) -> u64 {
        let mut hash = 0xcbf29ce484222325u64;
        for byte in source.as_bytes() {
            hash ^= *byte as u64;
            hash = hash.wrapping_mul(0x100000001b3);
        }
        hash
    }
}

impl FileStore for MemoryFileStore {
    fn begin(&mut self, _project: &CangjieProject) {
        self.current_keys.clear();
    }

    fn load(&mut self, path: &Path, source: &str) -> Option<FileFacts> {
        let hash = Self::hash_source(source);
        self.current_keys.insert(path.to_path_buf(), hash);
        let raw = self.entries.get(&(path.to_path_buf(), hash))?;
        serde_json::from_str(raw).ok()
    }

    fn admits(&self, path: &Path) -> bool {
        self.current_keys.contains_key(path)
    }

    fn save(&mut self, path: &Path, unit: &FileFacts) {
        if let Some(&hash) = self.current_keys.get(path) {
            if let Ok(raw) = serde_json::to_string(unit) {
                self.entries.insert((path.to_path_buf(), hash), raw);
                self.saved_count += 1;
            }
        }
    }
}

#[test]
fn recovered_files_are_cached_and_reused_on_second_run() {
    // 之前解析失败从未进入 FileStore；恢复成功后应正常写入缓存，且下次命中复用而不重复解析。
    let root = temp_root("cache-recovered");
    write_project(
        &root,
        "cjcache",
        &[(
            "src/lib.cj",
            "package cjcache\n\nforeign {\n    func open(p: CString, f: Int32, ...): Int32\n}\n\npublic func url(): String {\n    return \"https://cache.example/v\"\n}\n",
        )],
    );

    let mut store = MemoryFileStore::default();
    let mut stats1 = ReuseStats::default();
    let g1 = inspect_cached(&root, |_, _| {}, Some(&mut store), &mut stats1).expect("first run");
    assert!(g1.analysis.failed_files.is_empty());
    assert_eq!(
        stats1.parsed_files, 1,
        "first run must parse recovered file"
    );
    assert_eq!(
        store.saved_count, 1,
        "recovered file must be saved to FileStore"
    );

    let mut stats2 = ReuseStats::default();
    let g2 = inspect_cached(&root, |_, _| {}, Some(&mut store), &mut stats2).expect("second run");
    assert!(g2.analysis.failed_files.is_empty());
    assert_eq!(
        stats2.parsed_files, 0,
        "second run should not re-parse cached file"
    );
    assert_eq!(stats2.reused_files, 1, "second run reuses cached facts");
    assert_eq!(g1.nodes.len(), g2.nodes.len());

    std::fs::remove_dir_all(&root).ok();
}

fn cjgui_root() -> Option<PathBuf> {
    let raw = std::env::var_os("CODELATTICE_CJGUI_PATH")?;
    if raw.is_empty() {
        return None;
    }
    let path = PathBuf::from(raw);
    if path.is_dir() {
        Some(path)
    } else {
        None
    }
}

#[test]
#[ignore = "opt-in live CJGUI check; set CODELATTICE_CJGUI_PATH and run with -- --ignored"]
fn cjgui_read_only_recovers_all_four_and_reports_empty_failed_files() {
    let Some(root) = cjgui_root() else {
        eprintln!(
            "CODELATTICE_CJGUI_PATH is unset, empty, or not a directory; skipping live CJGUI verification"
        );
        return;
    };

    let rel_targets = [
        "src/composable_ui_ui_document_test.cj",
        "src/composition/composable_ui_asset_files.cj",
        "src/composable_ui_modal_return_test.cj",
        "shared_operation_core/src/shared_operation_transport.cj",
    ];
    for rel in rel_targets {
        let source = std::fs::read_to_string(root.join(rel)).expect("read CJGUI file read-only");
        let tree = parse_cangjie_source(&source).expect("parse CJGUI file");
        assert!(
            !tree_has_material_error_nodes(&tree, &source),
            "{rel} must parse without material errors"
        );
        if rel.ends_with("composable_ui_modal_return_test.cj") {
            find_string_literal(&tree, &source, "\"https://api.example.com/v\"");
        }
        if rel.ends_with("shared_operation_transport.cj") {
            find_string_literal(&tree, &source, "\"tcp://127.0.0.1:${localAddress.port}\"");
        }
        if rel.ends_with("composable_ui_asset_files.cj") {
            let symbols = extract_cangjie_symbols_from_tree(&source, &tree).expect("symbols");
            let open = symbols
                .iter()
                .find(|s| s.name == "open")
                .expect("foreign open symbol");
            assert_eq!(open.arity, None);
        }
    }

    let graph = inspect_cangjie_project(&root).expect("inspect CJGUI read-only");
    eprintln!(
        "CJGUI summary: failed={} complete={} discovered={} analyzed={}",
        graph.analysis.failed_files.len(),
        graph.analysis.complete,
        graph.analysis.discovered_files.len(),
        graph.analysis.analyzed_files.len()
    );
    assert!(
        graph.analysis.failed_files.is_empty(),
        "CJGUI failedFiles must be empty, got {:?}",
        graph.analysis.failed_files
    );
    assert!(graph.analysis.complete, "analysis.complete must be true");
    for rel in rel_targets {
        assert!(
            graph.analysis.analyzed_files.iter().any(|f| f == rel),
            "{rel} must be in analyzedFiles"
        );
    }
}

#[test]
fn formerly_failed_trailing_comma_fixture_now_parses_with_ast_not_text_fallback() {
    // 与 `call_evidence.rs` 曾用作 parse-failed 样本的同形状源码（含 `//`、`"..."` 干扰）：
    // 现在 `window.api(3,)` 被恢复，整文件走真实 AST 分析而非 parse_failed_syntax_only 文本回退。
    let root = temp_root("trailing-ast");
    write_project(
        &root,
        "demo",
        &[
            ("src/main.cj", "package demo\nfunc api(x: Int64): Int64 { return x }\n"),
            (
                "src/fixed_test.cj",
                "package demo\nfunc run(window: W): Unit {\n    // window.api(1,)\n    let s = \"window.api(2,)\"\n    let v = window.api(3,)\n}\n",
            ),
        ],
    );
    let graph = inspect_cangjie_project(&root).expect("inspect temp project");
    assert!(
        graph.analysis.failed_files.is_empty(),
        "{:?}",
        graph.analysis.failed_files
    );
    assert!(graph.analysis.complete);
    assert!(
        graph.syntax_only_call_sites.is_empty(),
        "recovered file must not emit parse_failed_syntax_only sites"
    );
    assert!(
        graph
            .nodes
            .iter()
            .any(|n| n.properties["sourcePath"] == "src/fixed_test.cj"),
        "recovered file contributes symbol nodes"
    );
    std::fs::remove_dir_all(&root).ok();
}

// ---------------------------------------------------------------------------
// Review Rework Round 1 回归测试（MUST_FIX #1–#5 逐项正反例）
// ---------------------------------------------------------------------------

/// MUST_FIX #1a：`"$//{ghost()}"` 跳过 `//` 会把 `$` 与 `{` 拼成伪造 `${`，绝不能产生 `ghost()` 调用。
#[test]
fn must_fix_1_dollar_slash_interpolation_never_fabricates_call() {
    let cases = [
        "package demo\nfunc ghost() {}\nfunc run() { let s = \"$//{ghost()}\" }\n",
        // 相邻多个 `//` 合并删除后同样不能把 `$` 与 `{` 拼在一起。
        "package demo\nfunc ghost() {}\nfunc run() { let s = \"$////{ghost()}\" }\n",
        // 同文件混有可正常恢复的 URL 字符串也不能连带放行。
        "package demo\nfunc ghost() {}\nfunc run() { let s = \"$//{ghost()}\"; let u = \"https://ok.example/a\" }\n",
    ];
    for src in cases {
        assert_still_material_error(src);
    }

    // 端到端图验证：`ghost` 在独立干净文件中定义并真实入图，调用方字符串不得产生 CALLS 边。
    for bad_line in [
        "    let s = \"$//{ghost()}\"",
        "    let s = \"https://x/*${ghost()}*/\"",
    ] {
        let root = temp_root("interp-boundary-graph");
        write_project(
            &root,
            "interpghost",
            &[
                (
                    "src/ghost.cj",
                    "package interpghost\npublic func ghost(): Int64 { return 1 }\n",
                ),
                (
                    "src/caller.cj",
                    &format!(
                        "package interpghost\nfunc run() {{\n{bad_line}\n    let u = \"https://ok.example/a\"\n}}\n"
                    ),
                ),
            ],
        );
        let graph = inspect_cangjie_project(&root).expect("inspect temp project");
        let ghost_node = graph
            .nodes
            .iter()
            .find(|n| n.label == "ghost" && n.properties["symbolKind"] == "function")
            .expect("ghost symbol node from clean file");
        let caller_failed = graph
            .analysis
            .failed_files
            .iter()
            .any(|f| f.file == "src/caller.cj");
        assert!(
            caller_failed,
            "untrusted interpolation boundary must not claim clean recovery: {bad_line}"
        );
        assert!(!graph.analysis.complete);
        let calls_to_ghost = graph
            .edges
            .iter()
            .filter(|e| e.kind == EdgeKind::Calls && e.target_id == ghost_node.id)
            .count();
        assert_eq!(
            calls_to_ghost, 0,
            "must emit zero CALLS edges to ghost for {bad_line}"
        );
        std::fs::remove_dir_all(&root).ok();
    }
}

/// MUST_FIX #1b：`blockComment`（`extras`）吞掉字符串正文里的 `/*...*/` 或融合转义边界时一律拒绝恢复。
#[test]
fn must_fix_1_block_comment_swallow_and_escape_fusion_are_rejected() {
    let cases = [
        // `/*${ghost()}*/` 被 blockComment 吞掉会丢失真实插值 `${ghost()}`。
        "package demo\nfunc ghost() {}\nfunc f() { let s = \"https://x/*${ghost()}*/\" }\n",
        "package demo\nfunc ghost() {}\nfunc f() { let s = \"https://x/*${ghost()}*/\"; let u = \"https://ok.example/a\" }\n",
        // 字符串正文中独立的 `/*...*/` 也是 extras 伪影，不是真实代码块注释。
        "package demo\nfunc f() { let s = \"https://x/*plain*/tail\" }\n",
        // 原源码本已相邻的 `/*` 在 `//` 被排除后暴露给解析器，同样不能当作干净恢复。
        "package demo\nfunc f() { let s = \"///*abc*/def\" }\n",
        // 反斜杠紧邻删除段边界会形成转义引号/反斜杠序列。
        "package demo\nfunc f() { let s = \"\\\\//\" }\n",
        "package demo\nfunc f() { let s = \"\\\\//\"x\" }\n",
    ];
    for src in cases {
        assert_still_material_error(src);
    }

    // 正对照：字符串正文中真实的 `${"nested://inner"}` 插值与外层 `//` 组合仍可精确恢复。
    let ok = "package demo\nfunc f(port: Int64) { let s = \"http://outer/${\"inner://a//b\"}:${port}\" }\n";
    let tree = assert_recovers_clean(ok);
    let outer = find_string_literal(&tree, ok, "\"http://outer/${\"inner://a//b\"}:${port}\"");
    assert!(!outer.has_error());
    // 外层直接 inlineExpression 恰好 2 个，内层字符串自己 1 个（各层归属互不串扰）。
    let direct_inline: Vec<(usize, usize)> = {
        let mut cursor = outer.walk();
        outer
            .children(&mut cursor)
            .filter(|c| c.kind() == "inlineExpression")
            .map(|c| (c.start_byte(), c.end_byte()))
            .collect()
    };
    assert_eq!(direct_inline.len(), 2);
    for (s, e) in direct_inline {
        assert!(ok[s..e].trim_start().starts_with("${") && ok[s..e].ends_with('}'));
    }
}

/// MUST_FIX #2：`r'...'` / `r"..."` / `b'...'` / `b"..."` 内的 `//` 绝不因外层字符串被跳过。
#[test]
fn must_fix_2_rune_and_byte_literals_never_authorize_slash_skip() {
    let cases = [
        "package demo\nfunc f() { let s = \"${r'///'}\" }\n",
        "package demo\nfunc f() { let s = \"${b'///'}\" }\n",
        "package demo\nfunc f() { let s = \"${r\"///\"}\" }\n",
        "package demo\nfunc f() { let s = \"${b\"///\"}\" }\n",
        // 即便 rune 本身写法畸形（两字符 `//`），也不能借外层字符串删掉 `//` 把它变成合法 rune。
        "package demo\nfunc f() { let s = \"${r'//'}\" }\n",
        "package demo\nfunc f() { let s = \"${b'//'}\" }\n",
        // 顶层 rune/byte 字面量同理。
        "package demo\nfunc f() { let x = r'///' }\n",
        "package demo\nfunc f() { let x = b'///' }\n",
        // 与可恢复 URL 混合时仍全局拒绝。
        "package demo\nfunc f() { let u = \"https://ok.example/a\"; let s = \"${r'///'}\" }\n",
        "package demo\nfunc f() { let u = \"https://ok.example/a\"; let s = \"${b'///'}\" }\n",
    ];
    for src in cases {
        assert_still_material_error(src);
        let tree = parse_cangjie_source(src).unwrap();
        assert!(tree_has_material_error_nodes(&tree, src));
        // 任何已恢复的 `stringLiteral` 内都不应混入由跳过 `//` 产生的 `runeLiteral`/`byteLiteral` 伪结构。
        for lit in nodes_of_kind(&tree, "stringLiteral") {
            if lit.has_error() {
                continue;
            }
            for rune_kind in ["runeLiteral", "byteLiteral"] {
                let mut stack = vec![lit];
                while let Some(n) = stack.pop() {
                    if n != lit && n.kind() == rune_kind {
                        panic!(
                            "unexpected {rune_kind} fabricated inside {lit:?}:\n{}",
                            tree.root_node().to_sexp()
                        );
                    }
                    let mut c = n.walk();
                    stack.extend(n.children(&mut c));
                }
            }
        }
    }
}

/// MUST_FIX #3：尾逗号后的 `)` 必须是 `callSuffix` 自身的闭合 `)` 且逗号位于最后实参之后。
#[test]
fn must_fix_3_trailing_comma_requires_call_suffix_own_close_paren() {
    let cases = [
        "package demo\nfunc f() { f((1,)) }\n",
        "package demo\nfunc f() { f(if (true,) { 1 } else { 2 }) }\n",
        "package demo\nfunc f() { f(g((1,))) }\n",
        "package demo\nfunc f(x: Bool) { f(if (x,) { 1 } else { 2 }) }\n",
        // 内层含合法 `f(1,)`、外层条件括号含非法 `if (true,)`：禁止部分恢复放行整文件。
        "package demo\nfunc f(g: (Int64) -> Int64) { f(if (true,) { g(1,) } else { g(2,) }) }\n",
        // 与可恢复 URL 混合仍失败。
        "package demo\nfunc f() { let u = \"https://ok.example/a\"; f((1,)) }\n",
        "package demo\nfunc f() { let u = \"https://ok.example/a\"; f(if (true,) { 1 } else { 2 }) }\n",
    ];
    for src in cases {
        assert_still_material_error(src);
    }

    // 正对照：嵌套调用各自的 `callSuffix` 尾逗号都能恢复，且每个 `callSuffix` 末 token 都是自己的 `)`。
    let ok = "package demo\nfunc h() { f(g(1,), wrap(\"a,\", \"b,\",),) }\n";
    let tree = assert_recovers_clean(ok);
    for cs in nodes_of_kind(&tree, "callSuffix") {
        assert!(!cs.has_error());
        let bytes = ok.as_bytes();
        assert_eq!(bytes[cs.start_byte()], b'(');
        assert_eq!(bytes[cs.end_byte() - 1], b')');
        assert_eq!(cs.start_position(), point_at(ok, cs.start_byte()));
        assert_eq!(cs.end_position(), point_at(ok, cs.end_byte()));
    }
}

/// MUST_FIX #4：foreign 可变参必须闭合在自身 `parameterList` 的 `)`，且 `, ...` 前至少有一个实参节点。
#[test]
fn must_fix_4_foreign_variadic_strict_param_list_and_preceding_param() {
    let cases = [
        "package demo\nforeign func f(, ...): Int32\n",
        "package demo\nforeign func f(cb: (Int32, ...) -> Int32): Int32\n",
        "package demo\nforeign {\n    func f(, ...): Int32\n}\n",
        "package demo\nforeign {\n    func f(cb: (Int32, ...) -> Int32): Int32\n}\n",
        // 嵌套箭头类型在参数中间、外层后面再接 `...` 时也不能误删内层 `, ...`。
        "package demo\nforeign func f(cb: (Int32, ...) -> Int32, x: Int32): Int32\n",
        "package demo\nforeign func f(cb: (Int32, ...), ...): Int32\n",
        // 与可恢复 URL、合法 foreign 可变参混合时，非法声明仍使整文件失败。
        "package demo\nforeign func open(p: CString, ...): Int32\nfunc f() { let u = \"https://ok.example/a\" }\nforeign func bad(, ...): Int32\n",
    ];
    for src in cases {
        assert_still_material_error(src);
    }

    // 端到端：嵌套箭头类型里的 `, ...` 绝不生成 arity=1 的 `f#1` 符号。
    let root = temp_root("foreign-nested-dots");
    write_project(
        &root,
        "foreignstrict",
        &[(
            "src/ffi.cj",
            "package foreignstrict\nforeign func f(cb: (Int32, ...) -> Int32): Int32\n",
        )],
    );
    let graph = inspect_cangjie_project(&root).expect("inspect temp project");
    assert!(graph
        .analysis
        .failed_files
        .iter()
        .any(|f| f.file == "src/ffi.cj"));
    assert!(!graph.analysis.complete);
    assert!(
        !graph
            .nodes
            .iter()
            .any(|n| n.label == "f" && (n.id.contains("#1") || n.properties["arity"] == 1)),
        "must not emit f#1 from rejected nested function type: {:?}",
        graph.nodes.iter().map(|n| &n.id).collect::<Vec<_>>()
    );
    std::fs::remove_dir_all(&root).ok();

    // 正对照：函数类型实参本身不带 `...`、外层 foreign 参数表真正以 `, ...` 结尾时可以恢复且 arity=None。
    let ok = "package demo\nforeign func f(cb: (Int32) -> Int32, ...): Int32\n";
    let tree = assert_recovers_clean(ok);
    let symbols = extract_cangjie_symbols_from_tree(ok, &tree).expect("symbols");
    let f = symbols
        .iter()
        .find(|s| s.kind == CangjieSymbolKind::Function && s.name == "f")
        .expect("f symbol");
    assert_eq!(f.arity, None, "variadic arity must stay None");
}

/// MUST_FIX #5：非原始字符串定界符的长 `#` 串线性消费，且非法 `let x = ###...` 仍解析失败。
#[test]
fn must_fix_5_long_hash_runs_are_linear_and_still_fail_parse() {
    use std::time::{Duration, Instant};

    assert_still_material_error("package demo\nfunc f() { let x = ### }\n");

    for n in [8_000usize, 16_000] {
        let source = format!("package demo\nfunc f() {{ let x = {} }}\n", "#".repeat(n));
        let t0 = Instant::now();
        let tree = parse_cangjie_source(&source).expect("parse returns tree");
        let elapsed = t0.elapsed();
        assert!(
            tree_has_material_error_nodes(&tree, &source),
            "{n} `#` after `let x = ` must remain a parse failure"
        );
        // 实测约 20–35ms（主要是 tree-sitter 自身词法开销）；旧 O(n²) 词法扫描在 16K 时单独就需 ~700ms。
        assert!(
            elapsed < Duration::from_millis(1_000),
            "{n} `#` parse took {elapsed:?}; expected fast linear completion"
        );
    }
}
