//! Go AST 提取器（基于 `tree-sitter-go`）。

pub mod call;
pub mod import;
pub mod symbol;

pub use call::{is_common_go_method, is_go_builtin, is_go_stdlib_pkg, GoCall};
pub use import::GoImport;
pub use symbol::{GoSymbol, GoSymbolKind, GoVisibility};

/// 当前二进制是否启用了 `tree-sitter-go` 解析器。
pub fn is_go_parser_available() -> bool {
    cfg!(feature = "tree-sitter-go")
}

/// 单文件一次解析后的完整提取结果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GoExtraction {
    pub package_name: Option<String>,
    pub symbols: Vec<GoSymbol>,
    pub imports: Vec<GoImport>,
    pub calls: Vec<GoCall>,
}

/// 初始化可复用的 Go parser（供 rayon `map_init` 线程内复用）。
#[cfg(feature = "tree-sitter-go")]
pub fn try_init_go_parser() -> Option<tree_sitter::Parser> {
    let mut parser = tree_sitter::Parser::new();
    parser.set_language(&tree_sitter_go::LANGUAGE.into()).ok()?;
    Some(parser)
}

/// 无 `tree-sitter-go` feature 时返回空结果。
#[cfg(not(feature = "tree-sitter-go"))]
pub fn extract_go_file(_source: &str, _rel_path: &str) -> GoExtraction {
    GoExtraction::default()
}

/// 单文件一次解析提取 package、符号、import 与调用。
#[cfg(feature = "tree-sitter-go")]
pub fn extract_go_file(source: &str, rel_path: &str) -> GoExtraction {
    let Some(mut parser) = try_init_go_parser() else {
        return GoExtraction::default();
    };
    extract_go_file_with_parser(&mut parser, source, rel_path)
}

/// 复用已有 `tree_sitter::Parser` 解析单个 Go 文件。
#[cfg(feature = "tree-sitter-go")]
pub fn extract_go_file_with_parser(
    parser: &mut tree_sitter::Parser,
    source: &str,
    rel_path: &str,
) -> GoExtraction {
    let Some(tree) = parser.parse(source, None) else {
        return GoExtraction::default();
    };
    let root = tree.root_node();
    let package_name = symbol::extract_package_name(&root, source);
    let imports = import::extract_go_imports_from_root(&root, source);
    let symbols = symbol::extract_go_symbols_from_root(&root, source, rel_path, &package_name);
    let calls = call::extract_go_calls_from_root(&root, source);
    GoExtraction {
        package_name,
        symbols,
        imports,
        calls,
    }
}
