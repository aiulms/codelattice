//! JavaScript 引用/调用抽取。
//!
//! 提取函数调用、成员访问等引用信息。

/// 引用类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JsReferenceKind {
    Call,
    MemberAccess,
}

impl std::fmt::Display for JsReferenceKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Call => write!(f, "call"),
            Self::MemberAccess => write!(f, "memberAccess"),
        }
    }
}

/// 从 JavaScript 源文件提取的引用。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsReference {
    pub name: String,
    pub kind: JsReferenceKind,
    pub line: usize,
}

/// 从 JavaScript 源码提取所有引用。
#[cfg(feature = "tree-sitter-javascript")]
pub fn extract_js_references(source: &str, lang: super::JsLanguage) -> Vec<JsReference> {
    let mut parser = match super::try_init_js_parser(lang) {
        Some(p) => p,
        None => return vec![],
    };
    let tree = match parser.parse(source, None) {
        Some(t) => t,
        None => return vec![],
    };
    let root = tree.root_node();
    extract_js_references_from_root(&root, source)
}

#[cfg(feature = "tree-sitter-javascript")]
pub(super) fn extract_js_references_from_root(
    root: &tree_sitter::Node,
    source: &str,
) -> Vec<JsReference> {
    let mut refs = Vec::new();
    collect_refs(root, source, &mut refs);
    refs
}

#[cfg(feature = "tree-sitter-javascript")]
fn collect_refs(node: &tree_sitter::Node, source: &str, refs: &mut Vec<JsReference>) {
    if node.kind() == "call_expression" {
        if let Some(callee) = node
            .child_by_field_name("function")
            .or_else(|| node.child(0))
        {
            // 跳过动态 import(...) 与裸 super(...) 构造调用，保留 `super.method(...)`。
            if callee.kind() != "import" {
                let name = callee_name(&callee, source);
                if !name.is_empty() && name != "import" && name != "super" {
                    refs.push(JsReference {
                        name,
                        kind: JsReferenceKind::Call,
                        line: node.start_position().row + 1,
                    });
                }
            }
        }
    } else if matches!(
        node.kind(),
        "jsx_opening_element" | "jsx_self_closing_element"
    ) {
        // 仅提取首字母大写的 JSX 自定义组件渲染边，跳过 HTML 原生标签。
        if let Some(tag_node) = node.child_by_field_name("name") {
            let tag = source[tag_node.byte_range()].trim();
            let first_seg = tag.split('.').next().unwrap_or(tag);
            let is_component = first_seg
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_uppercase())
                && !matches!(tag, "React.Fragment" | "Fragment");
            if is_component {
                refs.push(JsReference {
                    name: tag.to_string(),
                    kind: JsReferenceKind::Call,
                    line: node.start_position().row + 1,
                });
            }
        }
    }
    for i in 0..node.child_count() {
        collect_refs(&node.child(i as u32).unwrap(), source, refs);
    }
}

#[cfg(feature = "tree-sitter-javascript")]
fn callee_name(node: &tree_sitter::Node, source: &str) -> String {
    match node.kind() {
        "import" => String::new(),
        "identifier" | "this" | "super" => source[node.byte_range()].trim().to_string(),
        "await_expression" | "parenthesized_expression" => node
            .child_by_field_name("expression")
            .or_else(|| node.named_child(0))
            .map(|inner| callee_name(&inner, source))
            .unwrap_or_default(),
        // 按字段取 object/property，修复可选链 `obj?.method()` 时 child(2) 错位。
        "member_expression" => {
            let obj = node
                .child_by_field_name("object")
                .map(|n| callee_name(&n, source))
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
        _ => String::new(),
    }
}
