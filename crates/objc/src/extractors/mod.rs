//! tree-sitter Objective-C 提取器（符号 / 消息 / import / 解析健康度）。
//!
//! 所有 tree-sitter 依赖都在 `tree-sitter-objc` feature 之后；feature 关闭时
//! 提取器返回空结果，但**不会**伪装成"解析成功"：`is_objc_parser_available()`
//! 为 false，上层分析返回 unsupported。

pub mod health;
pub mod include;
pub mod message;
pub mod symbol;

#[cfg(feature = "tree-sitter-objc")]
use std::collections::BTreeMap;

#[cfg(feature = "tree-sitter-objc")]
use health::{collect_macro_names, collect_parse_health};
#[cfg(feature = "tree-sitter-objc")]
use include::extract_objc_imports_from_root;
#[cfg(feature = "tree-sitter-objc")]
use message::extract_objc_calls_from_root;
#[cfg(feature = "tree-sitter-objc")]
use symbol::collect_objc_symbols;

pub use health::{ParseErrorRange, ParseHealthSummary, ParseStatus};
pub use include::extract_objc_imports;
pub use message::{ObjcCCallRaw, ObjcMessageRaw, ReceiverProbe};
pub use symbol::{
    ObjcApiSurfaceEvidence, ObjcDeclarationKind, ObjcSymbol, ObjcSymbolKind, ObjcVisibility,
    ObjcVisibilitySource, ScopedBinding, TypeHints,
};

use crate::project::ObjcImport;

use health::FileParseHealth;

/// 单个 Objective-C 文件的提取结果（一次解析产出全部数据）。
#[derive(Debug, Clone, Default)]
pub struct ObjcFileExtraction {
    /// 文件相对路径（`/` 分隔），已写入每个符号。
    pub file: String,
    pub symbols: Vec<ObjcSymbol>,
    pub includes: Vec<ObjcImport>,
    /// 未解析的原始消息记录（receiverKind 由 resolver 结合全局类表收窄）。
    pub messages: Vec<ObjcMessageRaw>,
    /// 原始 C 直接调用记录。
    pub calls: Vec<ObjcCCallRaw>,
    pub type_hints: TypeHints,
    pub health: FileParseHealth,
    /// tree-sitter 是否成功产出语法树（false = 解析失败，不能当成"没有符号"）。
    pub parsed: bool,
}

/// tree-sitter-objc feature 是否启用。
pub fn is_objc_parser_available() -> bool {
    cfg!(feature = "tree-sitter-objc")
}

/// 初始化 Objective-C parser（feature 关闭时恒为 `None`）。
#[cfg(feature = "tree-sitter-objc")]
pub fn try_init_objc_parser() -> Option<tree_sitter::Parser> {
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_objc::LANGUAGE.into())
        .ok()
        .map(|()| parser)
}

/// 解析并提取单个文件（符号 / import / 消息 / 调用 / 健康度）。
///
/// feature 关闭时返回空提取结果（`symbols` 为空、健康度 clean），
/// 调用方必须先用 `is_objc_parser_available()` 判断能力，不得把空结果当成
/// "没有符号" 的结论。
#[cfg(not(feature = "tree-sitter-objc"))]
pub fn extract_objc_file(_source: &str, file: &str) -> ObjcFileExtraction {
    ObjcFileExtraction {
        file: file.to_string(),
        ..Default::default()
    }
}

/// 解析并提取单个文件（符号 / import / 消息 / 调用 / 健康度）。
#[cfg(feature = "tree-sitter-objc")]
pub fn extract_objc_file(source: &str, file: &str) -> ObjcFileExtraction {
    let mut parser = match try_init_objc_parser() {
        Some(p) => p,
        None => {
            return ObjcFileExtraction {
                file: file.to_string(),
                ..Default::default()
            }
        }
    };
    let tree = match parser.parse(source, None) {
        Some(t) => t,
        None => {
            return ObjcFileExtraction {
                file: file.to_string(),
                ..Default::default()
            }
        }
    };
    extract_objc_file_from_tree(&tree, source, file)
}

/// 从已解析的语法树提取（供一次解析多用途的调用方复用，避免重复 parse）。
#[cfg(feature = "tree-sitter-objc")]
pub fn extract_objc_file_from_tree(
    tree: &tree_sitter::Tree,
    source: &str,
    file: &str,
) -> ObjcFileExtraction {
    let root = tree.root_node();

    let (mut symbols, type_hints) = collect_objc_symbols(&root, source, file);
    // 稳定 ID 需要文件内唯一：由 (kind, owner, category, name, declarationKind,
    // +/-, line, column) 决定；同一行的 +ping/-ping 或不同列的声明因此天然分离
    // （重复声明的 ambiguous 由配对阶段标记）。
    attach_symbol_ids(&mut symbols);

    let includes = extract_objc_imports_from_root(&root, source);

    // 调用记录需要"外层符号"（CALLS 的 source 端点）：用节点起始字节索引符号。
    let enclosing: BTreeMap<usize, (String, Option<String>)> = symbols
        .iter()
        .filter(|s| {
            matches!(s.kind, ObjcSymbolKind::Method | ObjcSymbolKind::Function)
                && s.declaration_kind == ObjcDeclarationKind::Definition
        })
        .map(|s| (s.start_byte, (s.id.clone(), s.owner.clone())))
        .collect();
    let (messages, calls) = extract_objc_calls_from_root(&root, source, file, &enclosing);

    let macro_names = collect_macro_names(&root, source);
    let health = collect_parse_health(&root, source, &macro_names, !symbols.is_empty());

    ObjcFileExtraction {
        file: file.to_string(),
        symbols,
        includes,
        messages,
        calls,
        type_hints,
        health,
        parsed: true,
    }
}

/// 给符号写入稳定 ID（同一文件内唯一、可复现）。
pub fn attach_symbol_ids(symbols: &mut [ObjcSymbol]) {
    for symbol in symbols.iter_mut() {
        symbol.id = symbol.compute_id();
    }
}

/// 判断路径是否是 Objective-C++（`.mm`）。
pub fn is_objective_cpp_path(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| e == "mm")
        .unwrap_or(false)
}
