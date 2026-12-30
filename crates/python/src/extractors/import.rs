//! Python import extraction from tree-sitter-python parse trees.

/// Kind of import statement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PythonImportKind {
    /// `import module`
    Import,
    /// `import module as alias`
    ImportAs,
    /// `from module import name`
    FromImport,
    /// `from module import name as alias`
    FromImportAs,
    /// `from .module import name` (relative)
    RelativeImport,
    /// `from module import *` (star import — low confidence)
    StarImport,
}

/// An import extracted from a Python source file.
#[derive(Debug, Clone, PartialEq)]
pub struct PythonImport {
    /// Module path being imported.
    pub module_path: String,
    /// Specific name imported (for from-import).
    pub imported_name: Option<String>,
    /// Alias name (for as-import).
    pub alias: Option<String>,
    /// Kind of import.
    pub kind: PythonImportKind,
    /// Relative import level (number of dots, 0 = absolute).
    pub level: usize,
    /// 1-based line number.
    pub line: usize,
}

/// Returns empty vec when tree-sitter-python feature is disabled.
#[cfg(not(feature = "tree-sitter-python"))]
pub fn extract_python_imports(_source: &str) -> Vec<PythonImport> {
    vec![]
}

#[cfg(feature = "tree-sitter-python")]
pub fn extract_python_imports(source: &str) -> Vec<PythonImport> {
    let mut parser = match super::try_init_python_parser() {
        Some(p) => p,
        None => return vec![],
    };
    let tree = match parser.parse(source, None) {
        Some(t) => t,
        None => return vec![],
    };
    let root = tree.root_node();
    let mut imports = Vec::new();
    collect_imports(&root, source, &mut imports);
    imports
}

#[cfg(feature = "tree-sitter-python")]
fn collect_imports(node: &tree_sitter::Node, source: &str, imports: &mut Vec<PythonImport>) {
    match node.kind() {
        "import_statement" => {
            extract_import_statement(node, source, imports);
        }
        "import_from_statement" => {
            extract_from_import_statement(node, source, imports);
        }
        _ => {}
    }

    // Recurse
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_imports(&child, source, imports);
    }
}

#[cfg(feature = "tree-sitter-python")]
fn extract_import_statement(
    node: &tree_sitter::Node,
    source: &str,
    imports: &mut Vec<PythonImport>,
) {
    // import module [as alias]
    // import module1, module2
    let line = node.start_position().row + 1;
    let mut cursor = node.walk();

    for child in node.children_by_field_name("name", &mut cursor) {
        match child.kind() {
            "dotted_name" => {
                let module = source[child.byte_range()].to_string();
                imports.push(PythonImport {
                    module_path: module,
                    imported_name: None,
                    alias: None,
                    kind: PythonImportKind::Import,
                    level: 0,
                    line,
                });
            }
            "aliased_import" => {
                let module = child
                    .child_by_field_name("name")
                    .map(|p| source[p.byte_range()].to_string())
                    .unwrap_or_default();
                let alias = child
                    .child_by_field_name("alias")
                    .map(|p| source[p.byte_range()].to_string());

                imports.push(PythonImport {
                    module_path: module,
                    imported_name: None,
                    alias,
                    kind: PythonImportKind::ImportAs,
                    level: 0,
                    line,
                });
            }
            _ => {}
        }
    }
}

#[cfg(feature = "tree-sitter-python")]
fn extract_from_import_statement(
    node: &tree_sitter::Node,
    source: &str,
    imports: &mut Vec<PythonImport>,
) {
    // from [.]module import name [as alias]
    // from [.]module import name1, name2
    // from [.]module import *
    // tree-sitter-python v0.25 中 module_name 是 dotted_name 或 relative_import
    // （内含 import_prefix + 可选 dotted_name），导入项字段 name 是 dotted_name 或 aliased_import。
    let line = node.start_position().row + 1;
    let (level, module) = match node.child_by_field_name("module_name") {
        Some(mod_node) if mod_node.kind() == "dotted_name" => {
            (0usize, source[mod_node.byte_range()].to_string())
        }
        Some(mod_node) if mod_node.kind() == "relative_import" => {
            let mut rel_level = 0usize;
            let mut rel_module = String::new();
            let mut mc = mod_node.walk();
            for child in mod_node.children(&mut mc) {
                match child.kind() {
                    "import_prefix" => {
                        rel_level = source[child.byte_range()]
                            .chars()
                            .filter(|&c| c == '.')
                            .count();
                    }
                    "dotted_name" => {
                        rel_module = source[child.byte_range()].to_string();
                    }
                    _ => {}
                }
            }
            (rel_level, rel_module)
        }
        _ => (0usize, String::new()),
    };

    // 检查通配符导入：from module import *（保守处理，不展开）
    let mut wc_cursor = node.walk();
    let is_wildcard = node
        .children(&mut wc_cursor)
        .any(|c| c.kind() == "wildcard_import");
    if is_wildcard {
        imports.push(PythonImport {
            module_path: module,
            imported_name: Some("*".to_string()),
            alias: None,
            kind: PythonImportKind::StarImport,
            level,
            line,
        });
        return;
    }

    let mut name_cursor = node.walk();
    for child in node.children_by_field_name("name", &mut name_cursor) {
        match child.kind() {
            "dotted_name" | "identifier" => {
                let name = source[child.byte_range()].to_string();
                imports.push(PythonImport {
                    module_path: module.clone(),
                    imported_name: Some(name),
                    alias: None,
                    kind: if level > 0 {
                        PythonImportKind::RelativeImport
                    } else {
                        PythonImportKind::FromImport
                    },
                    level,
                    line,
                });
            }
            "aliased_import" => {
                let name = child
                    .child_by_field_name("name")
                    .map(|p| source[p.byte_range()].to_string())
                    .unwrap_or_default();
                let alias = child
                    .child_by_field_name("alias")
                    .map(|p| source[p.byte_range()].to_string());
                imports.push(PythonImport {
                    module_path: module.clone(),
                    imported_name: Some(name),
                    alias,
                    kind: if level > 0 {
                        PythonImportKind::RelativeImport
                    } else {
                        PythonImportKind::FromImportAs
                    },
                    level,
                    line,
                });
            }
            _ => {}
        }
    }
}
