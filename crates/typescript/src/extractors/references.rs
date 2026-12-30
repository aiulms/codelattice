//! Reference/call extraction from tree-sitter-typescript parse trees.
//!
//! Extracts function calls, member accesses, and type references.

/// Kind of reference extracted from source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TsReferenceKind {
    /// Function/method call.
    Call,
    /// Type reference (type annotation, generic argument).
    TypeUse,
    /// Property access (member_expression).
    MemberAccess,
    /// New expression (constructor call).
    NewExpression,
}

impl std::fmt::Display for TsReferenceKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Call => write!(f, "call"),
            Self::TypeUse => write!(f, "typeUse"),
            Self::MemberAccess => write!(f, "memberAccess"),
            Self::NewExpression => write!(f, "newExpression"),
        }
    }
}

/// A reference extracted from a source file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TsReference {
    pub kind: TsReferenceKind,
    /// The referenced name (function name, type name, etc.).
    pub name: String,
    /// 1-based line number.
    pub line: usize,
    /// Full text of the reference expression (for member chains like `this.vm.aboutToAppear()`).
    pub full_text: Option<String>,
}

/// Extract references from TypeScript source.
#[cfg(feature = "tree-sitter-typescript")]
pub fn extract_ts_references(source: &str, lang: super::TsLanguage) -> Vec<TsReference> {
    let mut parser = match super::try_init_ts_parser(lang) {
        Some(p) => p,
        None => return vec![],
    };
    let tree = match parser.parse(source, None) {
        Some(t) => t,
        None => return vec![],
    };
    let root = tree.root_node();
    extract_ts_references_from_root(&root, source)
}

#[cfg(feature = "tree-sitter-typescript")]
pub(super) fn extract_ts_references_from_root(
    root: &tree_sitter::Node,
    source: &str,
) -> Vec<TsReference> {
    let mut refs = Vec::new();
    collect_references(root, source, &mut refs);
    refs
}

#[cfg(feature = "tree-sitter-typescript")]
fn collect_references(node: &tree_sitter::Node, source: &str, refs: &mut Vec<TsReference>) {
    match node.kind() {
        "call_expression" => {
            let line = node.start_position().row + 1;
            let full_text = Some(source[node.byte_range()].to_string());
            if let Some(func) = node
                .child_by_field_name("function")
                .or_else(|| node.child(0))
            {
                // 跳过动态 import(...)，避免把模块加载语法误报为未解析函数调用。
                if func.kind() != "import" {
                    let name = extract_call_name(&func, source);
                    if !name.is_empty() && name != "import" {
                        refs.push(TsReference {
                            kind: TsReferenceKind::Call,
                            name,
                            line,
                            full_text,
                        });
                    }
                }
            }
        }
        "new_expression" => {
            let line = node.start_position().row + 1;
            // The constructor name is the identifier after "new"
            for i in 0..node.child_count() {
                let child = node.child(i as u32).unwrap();
                if child.kind() == "identifier" || child.kind() == "member_expression" {
                    let name = source[child.byte_range()].to_string();
                    refs.push(TsReference {
                        kind: TsReferenceKind::NewExpression,
                        name,
                        line,
                        full_text: Some(source[node.byte_range()].to_string()),
                    });
                    break;
                }
            }
        }
        "type_identifier" => {
            let line = node.start_position().row + 1;
            let name = source[node.byte_range()].to_string();
            // Only track if it looks like a user-defined type (PascalCase heuristic)
            if name
                .chars()
                .next()
                .map(|c| c.is_uppercase())
                .unwrap_or(false)
            {
                refs.push(TsReference {
                    kind: TsReferenceKind::TypeUse,
                    name,
                    line,
                    full_text: None,
                });
            }
            return; // Don't recurse into type_identifier children
        }
        _ => {}
    }

    for i in 0..node.child_count() {
        collect_references(&node.child(i as u32).unwrap(), source, refs);
    }
}

#[cfg(feature = "tree-sitter-typescript")]
fn extract_call_name(node: &tree_sitter::Node, source: &str) -> String {
    match node.kind() {
        "import" => String::new(),
        "identifier" | "this" | "super" => source[node.byte_range()].trim().to_string(),
        // 递归解包 await / 非空断言 / 括号 / as / satisfies，解决 `await fn<T>()` 等泛型调用误抓为 `"await fn"`。
        "await_expression"
        | "non_null_expression"
        | "parenthesized_expression"
        | "as_expression"
        | "satisfies_expression" => node
            .child_by_field_name("expression")
            .or_else(|| node.named_child(0))
            .map(|inner| extract_call_name(&inner, source))
            .unwrap_or_default(),
        // 按字段分离 object/property，自动规整可选链 `?.` 与非空断言 `!.`。
        "member_expression" => {
            let obj = node
                .child_by_field_name("object")
                .map(|n| extract_call_name(&n, source))
                .unwrap_or_default();
            let prop = node
                .child_by_field_name("property")
                .map(|n| source[n.byte_range()].trim().to_string())
                .unwrap_or_default();
            if obj.is_empty() {
                prop
            } else if prop.is_empty() {
                obj
            } else {
                format!("{obj}.{prop}")
            }
        }
        _ => {
            let raw = source[node.byte_range()].trim();
            let stripped = raw.strip_prefix("await ").unwrap_or(raw).trim();
            stripped.replace("?.", ".").replace("!.", ".")
        }
    }
}
