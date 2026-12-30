//! Python symbol extraction from tree-sitter-python parse trees.
//!
//! Available only when the `tree-sitter-python` feature is enabled.
//!
//! Extracts: module, function, async function, class, method, constructor,
//! variable/constant, decorator reference.

/// Kinds of symbols extractable from Python source files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PythonSymbolKind {
    Module,
    Function,
    AsyncFunction,
    Class,
    Method,
    Constructor,
    Variable,
    Constant,
    TestFunction,
    Decorator,
}

impl std::fmt::Display for PythonSymbolKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Module => write!(f, "module"),
            Self::Function => write!(f, "function"),
            Self::AsyncFunction => write!(f, "asyncFunction"),
            Self::Class => write!(f, "class"),
            Self::Method => write!(f, "method"),
            Self::Constructor => write!(f, "constructor"),
            Self::Variable => write!(f, "variable"),
            Self::Constant => write!(f, "constant"),
            Self::TestFunction => write!(f, "testFunction"),
            Self::Decorator => write!(f, "decorator"),
        }
    }
}

/// Visibility level for a Python symbol.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PythonVisibility {
    /// Public (default, no leading underscore).
    Public,
    /// Private (single leading underscore).
    Private,
    /// Dunder (double leading/trailing underscore).
    Dunder,
}

impl std::fmt::Display for PythonVisibility {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Public => write!(f, "public"),
            Self::Private => write!(f, "private"),
            Self::Dunder => write!(f, "dunder"),
        }
    }
}

/// A symbol extracted from a Python source file.
#[derive(Debug, Clone, PartialEq)]
pub struct PythonSymbol {
    /// Unique ID (deterministic, based on qualified name + file + line).
    pub id: String,
    /// Simple name.
    pub name: String,
    /// Qualified name (e.g., "sample_app.service.UserService.run").
    pub qualified_name: String,
    /// Symbol kind.
    pub kind: PythonSymbolKind,
    /// Source file path (relative or absolute).
    pub source_path: String,
    /// 1-based start line.
    pub line_start: usize,
    /// 1-based end line.
    pub line_end: usize,
    /// Visibility.
    pub visibility: PythonVisibility,
    /// Whether this is an async function/method.
    pub is_async: bool,
    /// Whether this is a test function (starts with "test_").
    pub is_test: bool,
    /// Decorators applied to this symbol.
    pub decorators: Vec<String>,
    /// Explicit base classes for `Class` symbols (empty for non-class symbols).
    pub bases: Vec<String>,
}

/// Returns empty vec when tree-sitter-python feature is disabled.
#[cfg(not(feature = "tree-sitter-python"))]
pub fn extract_python_symbols(_source: &str, _file_path: &str) -> Vec<PythonSymbol> {
    vec![]
}

#[cfg(feature = "tree-sitter-python")]
pub fn extract_python_symbols(source: &str, file_path: &str) -> Vec<PythonSymbol> {
    let mut parser = match super::try_init_python_parser() {
        Some(p) => p,
        None => return vec![],
    };
    let tree = match parser.parse(source, None) {
        Some(t) => t,
        None => return vec![],
    };
    let root = tree.root_node();
    let mut symbols = Vec::new();
    let mut class_stack: Vec<String> = Vec::new();
    // 仅扫描模块顶层与类体直接子节点，避免将函数体局部赋值及
    // `if __name__ == "__main__":` 等控制流临时变量误提为模块符号。
    let mut cursor = root.walk();
    for child in root.children(&mut cursor) {
        collect_scope_item(&child, source, file_path, &mut class_stack, &mut symbols);
    }
    symbols
}

#[cfg(feature = "tree-sitter-python")]
fn collect_scope_item(
    node: &tree_sitter::Node,
    source: &str,
    file_path: &str,
    class_stack: &mut Vec<String>,
    symbols: &mut Vec<PythonSymbol>,
) {
    match node.kind() {
        "function_definition" => {
            extract_function_symbol(node, source, file_path, class_stack, &[], symbols);
        }
        "class_definition" => {
            extract_class_symbol(node, source, file_path, class_stack, &[], symbols);
            let class_name =
                node_text(node, source, "name").unwrap_or_else(|| "Unknown".to_string());
            class_stack.push(class_name);
            if let Some(body) = node.child_by_field_name("body") {
                let mut block_cursor = body.walk();
                for block_child in body.children(&mut block_cursor) {
                    collect_scope_item(&block_child, source, file_path, class_stack, symbols);
                }
            }
            class_stack.pop();
        }
        "decorated_definition" => {
            let mut target_node = None;
            let mut decorators = Vec::new();
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                match child.kind() {
                    "decorator" => {
                        let text = &source[child.byte_range()];
                        let dec_text = text.trim().trim_start_matches('@');
                        let dec_name = dec_text.split('(').next().unwrap_or(dec_text).trim();
                        decorators.push(dec_name.to_string());
                    }
                    "function_definition" | "class_definition" => {
                        target_node = Some(child);
                    }
                    _ => {}
                }
            }

            if let Some(target) = target_node {
                if target.kind() == "function_definition" {
                    extract_function_symbol(
                        &target,
                        source,
                        file_path,
                        class_stack,
                        &decorators,
                        symbols,
                    );
                } else if target.kind() == "class_definition" {
                    extract_class_symbol(
                        &target,
                        source,
                        file_path,
                        class_stack,
                        &decorators,
                        symbols,
                    );
                    let class_name =
                        node_text(&target, source, "name").unwrap_or_else(|| "Unknown".to_string());
                    class_stack.push(class_name);
                    if let Some(body) = target.child_by_field_name("body") {
                        let mut block_cursor = body.walk();
                        for block_child in body.children(&mut block_cursor) {
                            collect_scope_item(
                                &block_child,
                                source,
                                file_path,
                                class_stack,
                                symbols,
                            );
                        }
                    }
                    class_stack.pop();
                }
            }
        }
        "expression_statement" => {
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                if child.kind() == "assignment" {
                    extract_assignment_symbol(child, source, file_path, class_stack, symbols);
                }
            }
        }
        _ => {}
    }
}

#[cfg(feature = "tree-sitter-python")]
fn extract_function_symbol(
    node: &tree_sitter::Node,
    source: &str,
    file_path: &str,
    class_stack: &[String],
    decorators: &[String],
    symbols: &mut Vec<PythonSymbol>,
) {
    let name = match node_text(node, source, "name") {
        Some(n) => n,
        None => return,
    };

    let is_async = node.children(&mut node.walk()).any(|c| c.kind() == "async");

    let is_test = name.starts_with("test_");
    let is_constructor = name == "__init__";

    let in_class = !class_stack.is_empty();

    let kind = if is_constructor {
        PythonSymbolKind::Constructor
    } else if in_class {
        if is_test {
            PythonSymbolKind::TestFunction
        } else {
            PythonSymbolKind::Method
        }
    } else if is_async {
        PythonSymbolKind::AsyncFunction
    } else if is_test {
        PythonSymbolKind::TestFunction
    } else {
        PythonSymbolKind::Function
    };

    let visibility = classify_visibility(&name);
    let qualified_name = build_qualified_name(class_stack, &name);

    let id = format!(
        "py:sym:{file_path}:{}:{}",
        qualified_name,
        node.start_position().row + 1
    );

    symbols.push(PythonSymbol {
        id,
        name,
        qualified_name,
        kind,
        source_path: file_path.to_string(),
        line_start: node.start_position().row + 1,
        line_end: node.end_position().row + 1,
        visibility,
        is_async,
        is_test,
        decorators: decorators.to_vec(),
        bases: vec![],
    });
}

#[cfg(feature = "tree-sitter-python")]
fn extract_class_symbol(
    node: &tree_sitter::Node,
    source: &str,
    file_path: &str,
    class_stack: &[String],
    decorators: &[String],
    symbols: &mut Vec<PythonSymbol>,
) {
    let name = match node_text(node, source, "name") {
        Some(n) => n,
        None => return,
    };

    let visibility = classify_visibility(&name);
    let qualified_name = build_qualified_name(class_stack, &name);

    let mut bases = Vec::new();
    if let Some(superclasses) = node.child_by_field_name("superclasses") {
        let mut sc_cursor = superclasses.walk();
        for child in superclasses.named_children(&mut sc_cursor) {
            match child.kind() {
                "identifier" | "attribute" => {
                    bases.push(source[child.byte_range()].to_string());
                }
                "subscript" => {
                    // 例如 Generic[T]：只取下标前的基类标识。
                    if let Some(value) = child.child_by_field_name("value") {
                        if matches!(value.kind(), "identifier" | "attribute") {
                            bases.push(source[value.byte_range()].to_string());
                        }
                    }
                }
                _ => {}
            }
        }
    }

    let id = format!(
        "py:sym:{file_path}:{}:{}",
        qualified_name,
        node.start_position().row + 1
    );

    symbols.push(PythonSymbol {
        id,
        name,
        qualified_name,
        kind: PythonSymbolKind::Class,
        source_path: file_path.to_string(),
        line_start: node.start_position().row + 1,
        line_end: node.end_position().row + 1,
        visibility,
        is_async: false,
        is_test: false,
        decorators: decorators.to_vec(),
        bases,
    });
}

#[cfg(feature = "tree-sitter-python")]
fn extract_assignment_symbol(
    node: tree_sitter::Node,
    source: &str,
    file_path: &str,
    class_stack: &[String],
    symbols: &mut Vec<PythonSymbol>,
) {
    let Some(left) = node.child_by_field_name("left") else {
        return;
    };
    let name = match left.kind() {
        "identifier" => &source[left.byte_range()],
        _ => return,
    };

    // 跳过单下划线私有赋值，保留双下划线 dunder（如 __version__ / __all__）。
    let name_str = name.to_string();
    if name_str.starts_with('_') && !name_str.starts_with("__") {
        return;
    }

    // 大写命名视为常量，其余视为变量。
    let kind = if name_str.chars().all(|c| c.is_uppercase() || c == '_') && !name_str.is_empty() {
        PythonSymbolKind::Constant
    } else {
        PythonSymbolKind::Variable
    };

    // 过滤单字符小写临时脚本变量（如 s / d / f / x），避免噪音污染符号表。
    if kind == PythonSymbolKind::Variable && name_str.chars().count() == 1 {
        return;
    }

    let visibility = classify_visibility(&name_str);
    let qualified_name = build_qualified_name(class_stack, &name_str);
    let line = node.start_position().row + 1;
    let id = format!("py:sym:{file_path}:{qualified_name}:{line}");

    symbols.push(PythonSymbol {
        id,
        name: name_str,
        qualified_name,
        kind,
        source_path: file_path.to_string(),
        line_start: line,
        line_end: node.end_position().row + 1,
        visibility,
        is_async: false,
        is_test: false,
        decorators: vec![],
        bases: vec![],
    });
}

#[cfg(feature = "tree-sitter-python")]
fn node_text<'a>(node: &tree_sitter::Node, source: &'a str, field: &str) -> Option<String> {
    let child = node.child_by_field_name(field)?;
    Some(source[child.byte_range()].to_string())
}

#[cfg(feature = "tree-sitter-python")]
fn classify_visibility(name: &str) -> PythonVisibility {
    if name.starts_with("__") && name.ends_with("__") {
        PythonVisibility::Dunder
    } else if name.starts_with('_') {
        PythonVisibility::Private
    } else {
        PythonVisibility::Public
    }
}

#[cfg(feature = "tree-sitter-python")]
fn build_qualified_name(class_stack: &[String], name: &str) -> String {
    if class_stack.is_empty() {
        name.to_string()
    } else {
        format!("{}.{}", class_stack.join("."), name)
    }
}
