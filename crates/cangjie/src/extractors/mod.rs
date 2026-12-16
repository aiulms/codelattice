//! Tree-sitter Cangjie parser integration and AST symbol extraction.
//!
//! Available only when the `tree-sitter-cangjie` feature is enabled.

pub mod imports;
pub mod platform;
pub mod references;
pub mod symbol;

#[cfg(feature = "tree-sitter-cangjie")]
pub use imports::extract_cangjie_imports;
pub use imports::{
    parse_import_targets, parse_named_import_candidates, resolve_import_target, CangjieImport,
    ImportCandidate, ImportVisibility, PackageAlias, ResolutionKind, ResolvedImport,
};
pub use platform::PlatformCondition;
#[cfg(feature = "tree-sitter-cangjie")]
pub use references::extract_cangjie_references;
pub use references::{CangjieReference, ReferenceKind};
#[cfg(feature = "tree-sitter-cangjie")]
pub use symbol::{extract_cangjie_symbols, extract_cangjie_symbols_from_tree};
pub use symbol::{CangjieSymbol, CangjieSymbolKind, CangjieVisibility, VisibilitySource};

/// Check whether the tree-sitter-cangjie parser is available at runtime.
///
/// Returns `true` when the `tree-sitter-cangjie` feature was enabled at build time.
pub fn is_cangjie_parser_available() -> bool {
    cfg!(feature = "tree-sitter-cangjie")
}

/// Error returned when a Cangjie source parse fails.
#[derive(Debug)]
pub enum CangjieParseError {
    /// The tree-sitter-cangjie feature is not enabled.
    NotAvailable,
    /// The source could not be parsed (tree-sitter returned an error).
    ParseFailed(String),
    /// The resulting tree contains ERROR nodes.
    HasErrorNodes,
}

impl std::fmt::Display for CangjieParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotAvailable => write!(f, "tree-sitter-cangjie feature is not enabled"),
            Self::ParseFailed(msg) => write!(f, "parse failed: {msg}"),
            Self::HasErrorNodes => write!(f, "parse produced ERROR nodes"),
        }
    }
}

/// Initialize a tree-sitter-cangjie parser.
///
/// Returns `None` if the language cannot be loaded (e.g. ABI mismatch).
#[cfg(feature = "tree-sitter-cangjie")]
pub fn try_init_cangjie_parser() -> Option<tree_sitter::Parser> {
    let mut parser = tree_sitter::Parser::new();
    extern "C" {
        fn tree_sitter_cangjie() -> tree_sitter::Language;
    }
    let language = unsafe { tree_sitter_cangjie() };
    if parser.set_language(&language).is_ok() {
        Some(parser)
    } else {
        None
    }
}

#[cfg(feature = "tree-sitter-cangjie")]
mod continuation;

/// Parse Cangjie source code and return the concrete syntax tree.
///
/// Returns `CangjieParseError::HasErrorNodes` if the tree contains ERROR
/// nodes (syntax errors), but the tree itself is still returned for
/// inspection.
#[cfg(feature = "tree-sitter-cangjie")]
pub fn parse_cangjie_source(source: &str) -> Result<tree_sitter::Tree, CangjieParseError> {
    let mut parser = try_init_cangjie_parser().ok_or(CangjieParseError::NotAvailable)?;
    let tree = parser
        .parse(source, None)
        .ok_or_else(|| CangjieParseError::ParseFailed("tree-sitter returned None".into()))?;
    Ok(continuation::retry(&mut parser, source, &tree).unwrap_or(tree))
}

/// Check whether a parsed tree contains ERROR or MISSING nodes.
#[cfg(feature = "tree-sitter-cangjie")]
pub fn tree_has_error_nodes(tree: &tree_sitter::Tree) -> bool {
    has_error_node(tree.root_node())
}

/// 恢复树中的“实质错误”：MISSING 节点，或包含非空白源码的 ERROR 节点。
///
/// tree-sitter-cangjie 偶尔会把独立换行也标成 ERROR（合法文件同样出现），
/// 这类空白恢复噪声不能把整文件判为解析失败；真正的残缺声明会带上
/// `{ @@@` 等非空白文本或缺失 token。
#[cfg(feature = "tree-sitter-cangjie")]
pub fn tree_has_material_error_nodes(tree: &tree_sitter::Tree, source: &str) -> bool {
    material_error_position(tree, source).is_some()
}

// 与失败判定共用遍历，定位首个实质错误，不附带源码片段。
#[cfg(feature = "tree-sitter-cangjie")]
pub(crate) fn material_error_position(
    tree: &tree_sitter::Tree,
    source: &str,
) -> Option<tree_sitter::Point> {
    let mut stack = vec![tree.root_node()];
    while let Some(node) = stack.pop() {
        if node.is_missing()
            || (node.is_error()
                && node
                    .utf8_text(source.as_bytes())
                    .unwrap_or("")
                    .chars()
                    .any(|c| !c.is_whitespace()))
        {
            return Some(node.start_position());
        }
        for i in (0..node.child_count()).rev() {
            if let Some(child) = node.child(i as u32).filter(|c| c.has_error()) {
                stack.push(child)
            }
        }
    }
    None
}

#[cfg(feature = "tree-sitter-cangjie")]
fn has_error_node(node: tree_sitter::Node) -> bool {
    if node.kind() == "ERROR" || node.kind() == "MISSING" {
        return true;
    }
    for i in 0..node.child_count() {
        if let Some(child) = node.child(i.try_into().unwrap()) {
            if has_error_node(child) {
                return true;
            }
        }
    }
    false
}
