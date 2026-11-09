//! `#import` / `#include` 提取。
//!
//! 只识别引号形式（`"X.h"`）与尖括号形式（`<X.h>`）；宏路径
//! （`#import SOME_HEADER`）不解析、不猜，直接跳过（不做宏展开）。

use crate::project::ObjcImport;
#[cfg(feature = "tree-sitter-objc")]
use crate::project::ObjcImportKind;

/// feature 关闭时的占位实现。
#[cfg(not(feature = "tree-sitter-objc"))]
pub fn extract_objc_imports(_source: &str) -> Vec<ObjcImport> {
    Vec::new()
}

/// 从源码提取 import/include 列表。
#[cfg(feature = "tree-sitter-objc")]
pub fn extract_objc_imports(source: &str) -> Vec<ObjcImport> {
    let mut parser = match super::try_init_objc_parser() {
        Some(parser) => parser,
        None => return Vec::new(),
    };
    let tree = match parser.parse(source, None) {
        Some(tree) => tree,
        None => return Vec::new(),
    };
    extract_objc_imports_from_root(&tree.root_node(), source)
}

/// 从语法树提取 import/include 列表。
#[cfg(feature = "tree-sitter-objc")]
pub fn extract_objc_imports_from_root(
    root: &tree_sitter::Node<'_>,
    source: &str,
) -> Vec<ObjcImport> {
    let mut imports = Vec::new();
    collect_imports(root, source, &mut imports);
    imports.sort_by(|a, b| {
        (a.line, a.column, a.path.as_str()).cmp(&(b.line, b.column, b.path.as_str()))
    });
    imports.dedup_by(|a, b| a.line == b.line && a.column == b.column && a.path == b.path);
    imports
}

#[cfg(feature = "tree-sitter-objc")]
fn collect_imports(node: &tree_sitter::Node<'_>, source: &str, imports: &mut Vec<ObjcImport>) {
    if node.kind() == "preproc_include" {
        let directive = node
            .child_by_field_name("directive")
            .map(|child| source[child.byte_range()].trim().to_string())
            .unwrap_or_else(|| "#import".to_string());

        if let Some(path_node) = node.child_by_field_name("path") {
            match path_node.kind() {
                "string_literal" => {
                    if let Some(path) = string_literal_content(&path_node, source) {
                        imports.push(ObjcImport {
                            path,
                            kind: ObjcImportKind::Quote,
                            directive,
                            line: node.start_position().row + 1,
                            column: node.start_position().column + 1,
                        });
                    }
                }
                "system_lib_string" => {
                    let raw = source[path_node.byte_range()].trim();
                    let path = raw
                        .trim_start_matches('<')
                        .trim_end_matches('>')
                        .trim()
                        .to_string();
                    if !path.is_empty() {
                        imports.push(ObjcImport {
                            path,
                            kind: ObjcImportKind::Angle,
                            directive,
                            line: node.start_position().row + 1,
                            column: node.start_position().column + 1,
                        });
                    }
                }
                // 宏路径（identifier / call_expression）：不展开、不猜，跳过。
                _ => {}
            }
        }
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_imports(&child, source, imports);
    }
}

#[cfg(feature = "tree-sitter-objc")]
fn string_literal_content(node: &tree_sitter::Node<'_>, source: &str) -> Option<String> {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "string_content" {
            let content = source[child.byte_range()].to_string();
            if !content.is_empty() {
                return Some(content);
            }
        }
    }
    None
}
