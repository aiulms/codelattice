//! C++ symbol extraction from tree-sitter-cpp parse trees.
//!
//! Available only when the `tree-sitter-cpp` feature is enabled.
//!
//! Extracts: namespace, class, struct, method, constructor, destructor,
//! free function, enum/enum class, using alias, typedef, macro definition,
//! global variable.

/// Kinds of symbols extractable from C++ source files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CppSymbolKind {
    Namespace,
    Class,
    Struct,
    MethodDeclaration,
    MethodDefinition,
    ConstructorDeclaration,
    ConstructorDefinition,
    DestructorDeclaration,
    DestructorDefinition,
    FunctionDeclaration,
    FunctionDefinition,
    Enum,
    EnumClass,
    Typedef,
    UsingAlias,
    MacroDefinition,
    GlobalVariable,
}

impl std::fmt::Display for CppSymbolKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Namespace => write!(f, "namespace"),
            Self::Class => write!(f, "class"),
            Self::Struct => write!(f, "struct"),
            Self::MethodDeclaration => write!(f, "methodDeclaration"),
            Self::MethodDefinition => write!(f, "methodDefinition"),
            Self::ConstructorDeclaration => write!(f, "constructorDeclaration"),
            Self::ConstructorDefinition => write!(f, "constructorDefinition"),
            Self::DestructorDeclaration => write!(f, "destructorDeclaration"),
            Self::DestructorDefinition => write!(f, "destructorDefinition"),
            Self::FunctionDeclaration => write!(f, "functionDeclaration"),
            Self::FunctionDefinition => write!(f, "functionDefinition"),
            Self::Enum => write!(f, "enum"),
            Self::EnumClass => write!(f, "enumClass"),
            Self::Typedef => write!(f, "typedef"),
            Self::UsingAlias => write!(f, "usingAlias"),
            Self::MacroDefinition => write!(f, "macroDefinition"),
            Self::GlobalVariable => write!(f, "globalVariable"),
        }
    }
}

/// Visibility / access specifier for a C++ symbol.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CppVisibility {
    Public,
    Protected,
    Private,
    /// Default (no explicit access specifier; depends on class vs struct default).
    Default,
}

impl std::fmt::Display for CppVisibility {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Public => write!(f, "public"),
            Self::Protected => write!(f, "protected"),
            Self::Private => write!(f, "private"),
            Self::Default => write!(f, "default"),
        }
    }
}

/// Storage class for a C++ symbol.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CppStorageClass {
    Static,
    Extern,
    Virtual,
    Default,
}

impl std::fmt::Display for CppStorageClass {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Static => write!(f, "static"),
            Self::Extern => write!(f, "extern"),
            Self::Virtual => write!(f, "virtual"),
            Self::Default => write!(f, "default"),
        }
    }
}

/// A symbol extracted from a C++ source file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CppSymbol {
    pub kind: CppSymbolKind,
    pub name: String,
    /// Qualified name if determinable (e.g., "ns::MyClass::method").
    pub qualified_name: String,
    /// Parent qualified name (e.g., "ns::MyClass" for a method).
    pub parent_name: Option<String>,
    /// 1-based start line.
    pub start_line: usize,
    /// 1-based end line (inclusive).
    pub end_line: usize,
    pub visibility: CppVisibility,
    pub storage_class: CppStorageClass,
    pub is_definition: bool,
    /// Direct base class/struct names from `base_class_clause` (empty for non-class symbols).
    pub base_classes: Vec<String>,
    /// Unwrapped syntactic field type (for member fields, including `unique_ptr<T>` / `shared_ptr<T>`).
    pub field_type: Option<String>,
}

/// Returns empty vec when tree-sitter-cpp feature is disabled.
#[cfg(not(feature = "tree-sitter-cpp"))]
pub fn extract_cpp_symbols(_source: &str) -> Vec<CppSymbol> {
    vec![]
}

#[cfg(feature = "tree-sitter-cpp")]
pub fn extract_cpp_symbols(source: &str) -> Vec<CppSymbol> {
    let mut parser = match super::try_init_cpp_parser() {
        Some(p) => p,
        None => return vec![],
    };
    let tree = match parser.parse(source, None) {
        Some(t) => t,
        None => return vec![],
    };
    let root = tree.root_node();
    extract_cpp_symbols_from_root(&root, source)
}

#[cfg(feature = "tree-sitter-cpp")]
pub fn extract_cpp_symbols_from_root(root: &tree_sitter::Node, source: &str) -> Vec<CppSymbol> {
    let mut symbols = Vec::new();
    let mut namespace_stack: Vec<String> = Vec::new();
    let mut class_stack: Vec<ClassContext> = Vec::new();
    collect_symbols(
        root,
        source.as_bytes(),
        &mut symbols,
        &mut namespace_stack,
        &mut class_stack,
    );
    symbols
}

/// Tracks current class context for method/constructor/destructor extraction.
#[cfg(feature = "tree-sitter-cpp")]
#[derive(Debug, Clone)]
struct ClassContext {
    name: String,
    visibility: CppVisibility,
}

#[cfg(feature = "tree-sitter-cpp")]
fn collect_symbols(
    node: &tree_sitter::Node,
    source: &[u8],
    symbols: &mut Vec<CppSymbol>,
    namespace_stack: &mut Vec<String>,
    class_stack: &mut Vec<ClassContext>,
) {
    match node.kind() {
        // --- Namespace ---
        "namespace_definition" => {
            if let Some(name) = node.child_by_field_name("name") {
                let ns_name = text_of(&name, source);
                namespace_stack.push(ns_name.clone());
                let qualified = qualified_name(namespace_stack, &[]);
                let parent =
                    visible_namespace_parent(&namespace_stack[..namespace_stack.len() - 1]);
                symbols.push(CppSymbol {
                    kind: CppSymbolKind::Namespace,
                    name: ns_name,
                    qualified_name: qualified,
                    parent_name: parent,
                    start_line: node.start_position().row + 1,
                    end_line: node.end_position().row + 1,
                    visibility: CppVisibility::Default,
                    storage_class: CppStorageClass::Default,
                    is_definition: true,
                    base_classes: vec![],
                    field_type: None,
                });
            } else {
                // 匿名命名空间压入占位标记，保证出栈配对且不破坏外层命名空间栈。
                namespace_stack.push(ANON_NAMESPACE.to_string());
            }

            // Recurse into namespace body
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                if child.kind() == "declaration_list" || child.kind() == "compound_statement" {
                    let mut body_cursor = child.walk();
                    for body_child in child.children(&mut body_cursor) {
                        collect_symbols(&body_child, source, symbols, namespace_stack, class_stack);
                    }
                }
            }

            namespace_stack.pop();
            return;
        }

        // --- Class / Struct ---
        "class_specifier" | "struct_specifier" => {
            // Find name: first identifier child that's a "name" field or the first identifier
            let name_node = node.child_by_field_name("name").or_else(|| {
                let mut cursor = node.walk();
                let children: Vec<_> = node.children(&mut cursor).collect();
                children
                    .into_iter()
                    .find(|c| c.kind() == "type_identifier" || c.kind() == "identifier")
            });

            if let Some(name_node) = name_node {
                let class_name = text_of(&name_node, source);
                let is_class = node.kind() == "class_specifier";
                let default_vis = if is_class {
                    CppVisibility::Private
                } else {
                    CppVisibility::Public
                };
                class_stack.push(ClassContext {
                    name: class_name.clone(),
                    visibility: default_vis,
                });

                let class_name_ref = &class_name;
                let qualified = qualified_name(namespace_stack, &[class_name_ref]);
                let base_classes = extract_base_classes(node, source);
                symbols.push(CppSymbol {
                    kind: if is_class {
                        CppSymbolKind::Class
                    } else {
                        CppSymbolKind::Struct
                    },
                    name: class_name,
                    qualified_name: qualified.clone(),
                    parent_name: if !namespace_stack.is_empty() {
                        Some(qualified_name(namespace_stack, &[]))
                    } else {
                        None
                    },
                    start_line: node.start_position().row + 1,
                    end_line: node.end_position().row + 1,
                    visibility: CppVisibility::Default,
                    storage_class: CppStorageClass::Default,
                    is_definition: true,
                    base_classes,
                    field_type: None,
                });
            }

            // Recurse into class body
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                collect_symbols_in_class_body(
                    &child,
                    source,
                    symbols,
                    namespace_stack,
                    class_stack,
                );
            }

            if !class_stack.is_empty() {
                class_stack.pop();
            }
            return;
        }

        // --- Free function definition ---
        "function_definition" => {
            if class_stack.is_empty() {
                extract_free_function(node, source, symbols, namespace_stack, true);
            }
            // If inside class context, handled by class body recursion
            return;
        }

        // --- Free function declaration ---
        "declaration" => {
            // Check for function declaration (not inside class)
            if class_stack.is_empty() {
                extract_declaration(node, source, symbols, namespace_stack);
            }
            return;
        }

        // --- Enum / Enum class ---
        "enum_specifier" => {
            extract_enum(node, source, symbols, namespace_stack);
            return;
        }

        // --- Type definition ---
        "type_definition" => {
            extract_typedef(node, source, symbols, namespace_stack);
            return;
        }

        // --- Using alias ---
        "using_declaration" | "alias_declaration" => {
            extract_using(node, source, symbols, namespace_stack);
            return;
        }

        // --- Preprocessor ---
        "preproc_def" | "preproc_function_def" => {
            extract_macro(node, source, symbols);
            return;
        }

        // --- Linkage specification (extern "C" etc) ---
        "linkage_specification" => {
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                collect_symbols(&child, source, symbols, namespace_stack, class_stack);
            }
            return;
        }

        _ => {}
    }

    // Default: recurse into children
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_symbols(&child, source, symbols, namespace_stack, class_stack);
    }
}

#[cfg(feature = "tree-sitter-cpp")]
fn collect_symbols_in_class_body(
    node: &tree_sitter::Node,
    source: &[u8],
    symbols: &mut Vec<CppSymbol>,
    namespace_stack: &mut Vec<String>,
    class_stack: &mut Vec<ClassContext>,
) {
    // Handle access specifiers
    if node.kind() == "access_specifier" {
        if let Some(cls) = class_stack.last_mut() {
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                match child.kind() {
                    "public" => cls.visibility = CppVisibility::Public,
                    "protected" => cls.visibility = CppVisibility::Protected,
                    "private" => cls.visibility = CppVisibility::Private,
                    _ => {}
                }
            }
        }
        return;
    }

    let current_vis = class_stack
        .last()
        .map(|c| c.visibility)
        .unwrap_or(CppVisibility::Default);

    match node.kind() {
        "function_definition" => {
            extract_method_or_function(
                node,
                source,
                symbols,
                namespace_stack,
                class_stack,
                current_vis,
                true,
            );
        }
        "declaration" => {
            // Could be method declaration, constructor declaration, etc.
            extract_class_declaration(
                node,
                source,
                symbols,
                namespace_stack,
                class_stack,
                current_vis,
            );
        }
        "constructor_definition" | "constructor_declaration" => {
            extract_constructor(
                node,
                source,
                symbols,
                namespace_stack,
                class_stack,
                current_vis,
            );
        }
        "destructor_definition" | "destructor_declaration" => {
            extract_destructor(
                node,
                source,
                symbols,
                namespace_stack,
                class_stack,
                current_vis,
            );
        }
        "class_specifier" | "struct_specifier" => {
            // Nested class/struct
            collect_symbols(node, source, symbols, namespace_stack, class_stack);
        }
        "enum_specifier" => {
            extract_enum(node, source, symbols, namespace_stack);
        }
        "field_declaration" => {
            // Could have static members — treat as global-ish
            extract_field_declaration(
                node,
                source,
                symbols,
                namespace_stack,
                class_stack,
                current_vis,
            );
        }
        _ => {
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                collect_symbols_in_class_body(
                    &child,
                    source,
                    symbols,
                    namespace_stack,
                    class_stack,
                );
            }
        }
    }
}

#[cfg(feature = "tree-sitter-cpp")]
fn extract_free_function(
    node: &tree_sitter::Node,
    source: &[u8],
    symbols: &mut Vec<CppSymbol>,
    namespace_stack: &[String],
    is_definition: bool,
) {
    let in_anonymous_ns = namespace_stack.iter().any(|n| n == ANON_NAMESPACE);
    let mut storage = find_storage_class_visibility(node, source);
    // 匿名命名空间内符号具有 C++ 内部链接语义，统一标为 Static 以隔离跨文件调用。
    if in_anonymous_ns {
        storage = CppStorageClass::Static;
    }

    if is_definition {
        if let Some((scope_parts, leaf_name)) = extract_declarator_qualified_name(node, source) {
            if !scope_parts.is_empty() {
                let mut ns_parts: Vec<String> = namespace_stack
                    .iter()
                    .filter(|n| n.as_str() != ANON_NAMESPACE)
                    .cloned()
                    .collect();
                // 避免 `namespace utils { void utils::Foo::bar() }` 重复拼接前缀。
                let already_prefixed = !ns_parts.is_empty()
                    && scope_parts.len() >= ns_parts.len()
                    && scope_parts[..ns_parts.len()] == ns_parts[..];
                if !already_prefixed {
                    ns_parts.extend(scope_parts.iter().cloned());
                } else {
                    ns_parts = scope_parts.clone();
                }
                let owner_qname = ns_parts.join("::");
                let is_dtor = leaf_name.starts_with('~');
                let is_ctor = scope_parts.last().map(String::as_str) == Some(leaf_name.as_str());
                let (kind, display_name, qname) = if is_dtor {
                    let dn = format!("{leaf_name}()");
                    (
                        CppSymbolKind::DestructorDefinition,
                        dn.clone(),
                        format!("{owner_qname}::{dn}"),
                    )
                } else if is_ctor {
                    let dn = format!("{leaf_name}()");
                    (
                        CppSymbolKind::ConstructorDefinition,
                        dn.clone(),
                        format!("{owner_qname}::{dn}"),
                    )
                } else {
                    (
                        CppSymbolKind::MethodDefinition,
                        leaf_name.clone(),
                        format!("{owner_qname}::{leaf_name}"),
                    )
                };

                symbols.push(CppSymbol {
                    kind,
                    name: display_name,
                    qualified_name: qname,
                    parent_name: Some(owner_qname),
                    start_line: node.start_position().row + 1,
                    end_line: node.end_position().row + 1,
                    visibility: CppVisibility::Default,
                    storage_class: storage,
                    is_definition: true,
                    base_classes: vec![],
                    field_type: None,
                });
                return;
            }
        }
    }

    let name = find_function_name_node(node)
        .map(|n| text_of(&n, source))
        .unwrap_or_default();
    if name.is_empty() {
        return;
    }

    let qualified = qualified_name(namespace_stack, &[&name]);
    let parent = visible_namespace_parent(namespace_stack);
    symbols.push(CppSymbol {
        kind: if is_definition {
            CppSymbolKind::FunctionDefinition
        } else {
            CppSymbolKind::FunctionDeclaration
        },
        name,
        qualified_name: qualified,
        parent_name: parent,
        start_line: node.start_position().row + 1,
        end_line: node.end_position().row + 1,
        visibility: CppVisibility::Default,
        storage_class: storage,
        is_definition,
        base_classes: vec![],
        field_type: None,
    });
}

#[cfg(feature = "tree-sitter-cpp")]
fn extract_method_or_function(
    node: &tree_sitter::Node,
    source: &[u8],
    symbols: &mut Vec<CppSymbol>,
    namespace_stack: &[String],
    class_stack: &[ClassContext],
    visibility: CppVisibility,
    is_definition: bool,
) {
    let name_node = find_function_name_node(node);
    let name = name_node.map(|n| text_of(&n, source)).unwrap_or_default();
    if name.is_empty() {
        return;
    }

    // Determine if this is a method (inside class body) or free function
    let class_name = class_stack.last().map(|c| c.name.clone());
    let mut storage = detect_storage_class(node, source);
    if namespace_stack.iter().any(|n| n == ANON_NAMESPACE) {
        storage = CppStorageClass::Static;
    }
    let qualified = if let Some(ref cn) = class_name {
        qualified_name(namespace_stack, &[cn, &name])
    } else {
        qualified_name(namespace_stack, &[&name])
    };

    symbols.push(CppSymbol {
        kind: if class_name.is_some() {
            if is_definition {
                CppSymbolKind::MethodDefinition
            } else {
                CppSymbolKind::MethodDeclaration
            }
        } else if is_definition {
            CppSymbolKind::FunctionDefinition
        } else {
            CppSymbolKind::FunctionDeclaration
        },
        name,
        qualified_name: qualified,
        parent_name: class_name
            .map(|cn| qualified_name(namespace_stack, &[&cn]))
            .or_else(|| visible_namespace_parent(namespace_stack)),
        start_line: node.start_position().row + 1,
        end_line: node.end_position().row + 1,
        visibility,
        storage_class: storage,
        is_definition,
        base_classes: vec![],
        field_type: None,
    });
}

#[cfg(feature = "tree-sitter-cpp")]
fn extract_constructor(
    node: &tree_sitter::Node,
    _source: &[u8],
    symbols: &mut Vec<CppSymbol>,
    namespace_stack: &[String],
    class_stack: &[ClassContext],
    visibility: CppVisibility,
) {
    let class_name = class_stack.last().map(|c| c.name.clone());
    let name = class_name.clone().unwrap_or_default();
    if name.is_empty() {
        return;
    }

    let qualified = qualified_name(namespace_stack, &[&name]);
    let is_def = node.kind() == "constructor_definition";

    symbols.push(CppSymbol {
        kind: if is_def {
            CppSymbolKind::ConstructorDefinition
        } else {
            CppSymbolKind::ConstructorDeclaration
        },
        name: format!("{name}()"),
        qualified_name: format!("{qualified}::{name}()"),
        parent_name: Some(qualified),
        start_line: node.start_position().row + 1,
        end_line: node.end_position().row + 1,
        visibility,
        storage_class: CppStorageClass::Default,
        is_definition: is_def,
        base_classes: vec![],
        field_type: None,
    });
}

#[cfg(feature = "tree-sitter-cpp")]
fn extract_destructor(
    node: &tree_sitter::Node,
    _source: &[u8],
    symbols: &mut Vec<CppSymbol>,
    namespace_stack: &[String],
    class_stack: &[ClassContext],
    visibility: CppVisibility,
) {
    let class_name = class_stack.last().map(|c| c.name.clone());
    let name = class_name.clone().unwrap_or_default();
    if name.is_empty() {
        return;
    }

    let qualified = qualified_name(namespace_stack, &[&name]);
    let is_def = node.kind() == "destructor_definition";

    symbols.push(CppSymbol {
        kind: if is_def {
            CppSymbolKind::DestructorDefinition
        } else {
            CppSymbolKind::DestructorDeclaration
        },
        name: format!("~{name}()"),
        qualified_name: format!("{qualified}::~{name}()"),
        parent_name: Some(qualified),
        start_line: node.start_position().row + 1,
        end_line: node.end_position().row + 1,
        visibility,
        storage_class: CppStorageClass::Default,
        is_definition: is_def,
        base_classes: vec![],
        field_type: None,
    });
}

#[cfg(feature = "tree-sitter-cpp")]
fn extract_class_declaration(
    node: &tree_sitter::Node,
    source: &[u8],
    symbols: &mut Vec<CppSymbol>,
    namespace_stack: &[String],
    class_stack: &[ClassContext],
    visibility: CppVisibility,
) {
    // Look for function declarator inside a declaration
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "function_declarator" {
            // Method or function declaration
            extract_method_or_function(
                node,
                source,
                symbols,
                namespace_stack,
                class_stack,
                visibility,
                false,
            );
            return;
        }
    }

    // Check for constructor/destructor declaration
    let text = text_of(node, source);
    if let Some(cls) = class_stack.last() {
        if text.contains(&format!("{}(", cls.name)) || text.contains(&format!("~{}", cls.name)) {
            if text.contains('~') {
                extract_destructor(
                    node,
                    source,
                    symbols,
                    namespace_stack,
                    class_stack,
                    visibility,
                );
            } else {
                extract_constructor(
                    node,
                    source,
                    symbols,
                    namespace_stack,
                    class_stack,
                    visibility,
                );
            }
        }
    }
}

#[cfg(feature = "tree-sitter-cpp")]
fn extract_field_declaration(
    node: &tree_sitter::Node,
    source: &[u8],
    symbols: &mut Vec<CppSymbol>,
    namespace_stack: &[String],
    class_stack: &[ClassContext],
    visibility: CppVisibility,
) {
    let text = text_of(node, source);
    let is_static = text.contains("static");

    // 尝试提取字段名与解包后的显式类型（非 static 成员仅在含类型提示时记录，供跨文件 `field_->method()` 消歧）。
    let name = node
        .child_by_field_name("declarator")
        .and_then(|d| find_leaf_identifier(&d, source))
        .unwrap_or_default();

    if name.is_empty() {
        return;
    }

    let field_type = extract_unwrapped_cpp_field_type(node, source);
    if !is_static && field_type.is_none() {
        return;
    }

    let class_name = class_stack.last().map(|c| c.name.clone());
    let parent_qname = class_name
        .as_ref()
        .map(|cn| qualified_name(namespace_stack, &[cn]));
    let qualified = if let Some(ref cn) = class_name {
        qualified_name(namespace_stack, &[cn, &name])
    } else {
        qualified_name(namespace_stack, &[&name])
    };

    symbols.push(CppSymbol {
        kind: CppSymbolKind::GlobalVariable,
        name,
        qualified_name: qualified,
        parent_name: parent_qname,
        start_line: node.start_position().row + 1,
        end_line: node.end_position().row + 1,
        visibility,
        storage_class: if is_static {
            CppStorageClass::Static
        } else {
            CppStorageClass::Default
        },
        is_definition: is_static,
        base_classes: vec![],
        field_type,
    });
}

#[cfg(feature = "tree-sitter-cpp")]
fn extract_base_classes(node: &tree_sitter::Node, source: &[u8]) -> Vec<String> {
    let mut bases = Vec::new();
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() != "base_class_clause" {
            continue;
        }
        let mut b_cursor = child.walk();
        for item in child.named_children(&mut b_cursor) {
            if matches!(
                item.kind(),
                "access_specifier" | "virtual" | "type_qualifier"
            ) {
                continue;
            }
            if let Some(name) = unwrap_cpp_type_node(&item, source) {
                if !bases.contains(&name) {
                    bases.push(name);
                }
            }
        }
    }
    bases
}

#[cfg(feature = "tree-sitter-cpp")]
fn extract_unwrapped_cpp_field_type(node: &tree_sitter::Node, source: &[u8]) -> Option<String> {
    let ty_node = node.child_by_field_name("type")?;
    unwrap_cpp_type_node(&ty_node, source)
}

#[cfg(feature = "tree-sitter-cpp")]
fn is_ignored_cpp_primitive(leaf: &str) -> bool {
    matches!(
        leaf,
        "auto"
            | "int"
            | "double"
            | "float"
            | "bool"
            | "char"
            | "void"
            | "size_t"
            | "long"
            | "short"
            | "unsigned"
            | "signed"
            | "string"
            | "uint8_t"
            | "uint16_t"
            | "uint32_t"
            | "uint64_t"
            | "int8_t"
            | "int16_t"
            | "int32_t"
            | "int64_t"
    )
}

#[cfg(feature = "tree-sitter-cpp")]
pub(crate) fn unwrap_cpp_type_node(node: &tree_sitter::Node, source: &[u8]) -> Option<String> {
    match node.kind() {
        "qualified_identifier" => {
            // `std::unique_ptr<Worker>` 在 tree-sitter-cpp 中为 qualified_identifier 包裹 template_type。
            if let Some(name_node) = node.child_by_field_name("name") {
                if name_node.kind() == "template_type" {
                    return unwrap_cpp_type_node(&name_node, source);
                }
            }
            let ty = text_of(node, source);
            let leaf = ty.rsplit("::").next().unwrap_or(&ty);
            if ty.is_empty() || is_ignored_cpp_primitive(leaf) {
                None
            } else {
                Some(ty)
            }
        }
        "type_identifier" => {
            let ty = text_of(node, source);
            let leaf = ty.rsplit("::").next().unwrap_or(&ty);
            if ty.is_empty() || is_ignored_cpp_primitive(leaf) {
                None
            } else {
                Some(ty)
            }
        }
        "template_type" => {
            let name_node = node.child_by_field_name("name")?;
            let wrapper = text_of(&name_node, source);
            let leaf = wrapper.rsplit("::").next().unwrap_or(&wrapper);
            // 仅解包常见智能指针 / 可选包装类型，不做完整模板实例化。
            if matches!(
                leaf,
                "unique_ptr"
                    | "shared_ptr"
                    | "weak_ptr"
                    | "optional"
                    | "RefPtr"
                    | "sk_sp"
                    | "StatusOr"
                    | "scoped_refptr"
                    | "observer_ptr"
                    | "auto_ptr"
            ) {
                let args = node.child_by_field_name("arguments")?;
                let mut cursor = args.walk();
                for arg in args.named_children(&mut cursor) {
                    if arg.kind() == "type_descriptor" {
                        if let Some(ty) = arg.child_by_field_name("type") {
                            return unwrap_cpp_type_node(&ty, source);
                        }
                    }
                    if let Some(inner) = unwrap_cpp_type_node(&arg, source) {
                        return Some(inner);
                    }
                }
                None
            } else {
                None
            }
        }
        _ => None,
    }
}

#[cfg(feature = "tree-sitter-cpp")]
fn extract_declaration(
    node: &tree_sitter::Node,
    source: &[u8],
    symbols: &mut Vec<CppSymbol>,
    namespace_stack: &[String],
) {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "function_declarator" {
            extract_free_function(node, source, symbols, namespace_stack, false);
            return;
        }
    }
}

#[cfg(feature = "tree-sitter-cpp")]
fn extract_enum(
    node: &tree_sitter::Node,
    source: &[u8],
    symbols: &mut Vec<CppSymbol>,
    namespace_stack: &[String],
) {
    let text = text_of(node, source);
    let is_enum_class = text.contains("enum class") || text.contains("enum struct");

    let name = node
        .child_by_field_name("name")
        .map(|n| text_of(&n, source))
        .unwrap_or_default();

    if name.is_empty() {
        return;
    }

    let qualified = qualified_name(namespace_stack, &[&name]);
    symbols.push(CppSymbol {
        kind: if is_enum_class {
            CppSymbolKind::EnumClass
        } else {
            CppSymbolKind::Enum
        },
        name,
        qualified_name: qualified.clone(),
        parent_name: if !namespace_stack.is_empty() {
            Some(qualified_name(namespace_stack, &[]))
        } else {
            None
        },
        start_line: node.start_position().row + 1,
        end_line: node.end_position().row + 1,
        visibility: CppVisibility::Default,
        storage_class: CppStorageClass::Default,
        is_definition: true,
        base_classes: vec![],
        field_type: None,
    });
}

#[cfg(feature = "tree-sitter-cpp")]
fn extract_typedef(
    node: &tree_sitter::Node,
    source: &[u8],
    symbols: &mut Vec<CppSymbol>,
    namespace_stack: &[String],
) {
    // typedef <type> <name>;
    // Simple heuristic: last identifier before the semicolon
    let name = node
        .child_by_field_name("declarator")
        .map(|d| text_of(&d, source))
        .or_else(|| {
            // Fallback: find last identifier by iterating children
            let mut cursor = node.walk();
            let children: Vec<_> = node.children(&mut cursor).collect();
            children
                .into_iter()
                .rev()
                .find(|c| c.kind() == "type_identifier" || c.kind() == "identifier")
                .map(|n| text_of(&n, source))
        })
        .unwrap_or_default();

    if name.is_empty() {
        return;
    }

    let qualified = qualified_name(namespace_stack, &[&name]);
    symbols.push(CppSymbol {
        kind: CppSymbolKind::Typedef,
        name,
        qualified_name: qualified.clone(),
        parent_name: if !namespace_stack.is_empty() {
            Some(qualified_name(namespace_stack, &[]))
        } else {
            None
        },
        start_line: node.start_position().row + 1,
        end_line: node.end_position().row + 1,
        visibility: CppVisibility::Default,
        storage_class: CppStorageClass::Default,
        is_definition: true,
        base_classes: vec![],
        field_type: None,
    });
}

#[cfg(feature = "tree-sitter-cpp")]
fn extract_using(
    node: &tree_sitter::Node,
    source: &[u8],
    symbols: &mut Vec<CppSymbol>,
    namespace_stack: &[String],
) {
    // using <name> = <type>;
    // using namespace <ns>;
    let text = text_of(node, source);

    // Skip using namespace directives
    if text.starts_with("using namespace") {
        return;
    }

    let name = if node.kind() == "alias_declaration" {
        // alias_declaration has "name" field
        node.child_by_field_name("name")
            .map(|n| text_of(&n, source))
            .unwrap_or_default()
    } else {
        // using_declaration — skip for now (e.g., using Base::foo)
        return;
    };

    if name.is_empty() {
        return;
    }

    let qualified = qualified_name(namespace_stack, &[&name]);
    symbols.push(CppSymbol {
        kind: CppSymbolKind::UsingAlias,
        name,
        qualified_name: qualified.clone(),
        parent_name: if !namespace_stack.is_empty() {
            Some(qualified_name(namespace_stack, &[]))
        } else {
            None
        },
        start_line: node.start_position().row + 1,
        end_line: node.end_position().row + 1,
        visibility: CppVisibility::Default,
        storage_class: CppStorageClass::Default,
        is_definition: true,
        base_classes: vec![],
        field_type: None,
    });
}

#[cfg(feature = "tree-sitter-cpp")]
fn extract_macro(node: &tree_sitter::Node, source: &[u8], symbols: &mut Vec<CppSymbol>) {
    let name = node
        .child_by_field_name("name")
        .map(|n| text_of(&n, source))
        .unwrap_or_default();

    if name.is_empty() {
        return;
    }

    symbols.push(CppSymbol {
        kind: CppSymbolKind::MacroDefinition,
        name: name.clone(),
        qualified_name: name,
        parent_name: None,
        start_line: node.start_position().row + 1,
        end_line: node.end_position().row + 1,
        visibility: CppVisibility::Default,
        storage_class: CppStorageClass::Default,
        is_definition: true,
        base_classes: vec![],
        field_type: None,
    });
}

// ---------------------------------------------------------------------------
// Helper functions
// ---------------------------------------------------------------------------

#[cfg(feature = "tree-sitter-cpp")]
fn text_of(node: &tree_sitter::Node, source: &[u8]) -> String {
    String::from_utf8_lossy(&source[node.byte_range()]).to_string()
}

#[cfg(feature = "tree-sitter-cpp")]
const ANON_NAMESPACE: &str = "(anonymous)";

#[cfg(feature = "tree-sitter-cpp")]
fn visible_namespace_parent(namespace_stack: &[String]) -> Option<String> {
    let joined = qualified_name(namespace_stack, &[]);
    if joined.is_empty() {
        None
    } else {
        Some(joined)
    }
}

#[cfg(feature = "tree-sitter-cpp")]
fn qualified_name(namespace_stack: &[String], extra: &[&String]) -> String {
    let mut parts: Vec<&str> = namespace_stack
        .iter()
        .filter(|s| s.as_str() != ANON_NAMESPACE)
        .map(|s| s.as_str())
        .collect();
    for e in extra {
        parts.push(e.as_str());
    }
    parts.join("::")
}

/// 从 `function_definition` declarator 中提取 `(scope_parts, leaf_name)`，用于识别类外成员定义。
#[cfg(feature = "tree-sitter-cpp")]
fn extract_declarator_qualified_name(
    node: &tree_sitter::Node,
    source: &[u8],
) -> Option<(Vec<String>, String)> {
    let decl = node.child_by_field_name("declarator")?;
    extract_qualified_from_declarator(&decl, source)
}

#[cfg(feature = "tree-sitter-cpp")]
fn extract_qualified_from_declarator(
    node: &tree_sitter::Node,
    source: &[u8],
) -> Option<(Vec<String>, String)> {
    match node.kind() {
        "qualified_identifier" => {
            let mut parts = Vec::new();
            flatten_qualified_identifier(node, source, &mut parts);
            let leaf = parts.pop()?;
            Some((parts, leaf))
        }
        "function_declarator"
        | "pointer_declarator"
        | "reference_declarator"
        | "parenthesized_declarator" => {
            if let Some(inner) = node.child_by_field_name("declarator") {
                return extract_qualified_from_declarator(&inner, source);
            }
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                if let Some(found) = extract_qualified_from_declarator(&child, source) {
                    return Some(found);
                }
            }
            None
        }
        "identifier" | "field_identifier" | "destructor_name" => {
            Some((vec![], text_of(node, source)))
        }
        _ => None,
    }
}

#[cfg(feature = "tree-sitter-cpp")]
fn flatten_qualified_identifier(node: &tree_sitter::Node, source: &[u8], out: &mut Vec<String>) {
    if node.kind() == "qualified_identifier" {
        if let Some(scope) = node.child_by_field_name("scope") {
            let s = text_of(&scope, source);
            if !s.is_empty() {
                out.push(s);
            }
        }
        if let Some(name) = node.child_by_field_name("name") {
            flatten_qualified_identifier(&name, source, out);
        }
    } else {
        let t = text_of(node, source);
        if !t.is_empty() {
            out.push(t);
        }
    }
}

#[cfg(feature = "tree-sitter-cpp")]
fn find_function_name_node<'a>(node: &tree_sitter::Node<'a>) -> Option<tree_sitter::Node<'a>> {
    // First check for declarator child (function_definition has declarator field)
    if let Some(decl) = node.child_by_field_name("declarator") {
        return find_name_in_declarator(&decl);
    }
    None
}

#[cfg(feature = "tree-sitter-cpp")]
fn find_name_in_declarator<'a>(node: &tree_sitter::Node<'a>) -> Option<tree_sitter::Node<'a>> {
    match node.kind() {
        "function_declarator" | "pointer_declarator" | "reference_declarator" => {
            // Recurse into children looking for the name
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                match child.kind() {
                    "identifier" | "field_identifier" | "destructor_name" => {
                        return Some(child);
                    }
                    "qualified_identifier" => {
                        // Get the last part
                        let mut cursor2 = child.walk();
                        if let Some(last) = child.children(&mut cursor2).last() {
                            return Some(last.clone());
                        }
                        return Some(child);
                    }
                    "function_declarator"
                    | "pointer_declarator"
                    | "reference_declarator"
                    | "parenthesized_declarator" => {
                        if let Some(name) = find_name_in_declarator(&child) {
                            return Some(name);
                        }
                    }
                    _ => {}
                }
            }
        }
        "identifier" | "field_identifier" => {
            return Some(node.clone());
        }
        _ => {}
    }
    None
}

#[cfg(feature = "tree-sitter-cpp")]
fn find_leaf_identifier(node: &tree_sitter::Node, source: &[u8]) -> Option<String> {
    match node.kind() {
        "identifier" | "field_identifier" => Some(text_of(node, source)),
        _ => {
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                if let Some(name) = find_leaf_identifier(&child, source) {
                    return Some(name);
                }
            }
            None
        }
    }
}

#[cfg(feature = "tree-sitter-cpp")]
fn find_storage_class_visibility(node: &tree_sitter::Node, source: &[u8]) -> CppStorageClass {
    detect_storage_class(node, source)
}

#[cfg(feature = "tree-sitter-cpp")]
fn detect_storage_class(node: &tree_sitter::Node, source: &[u8]) -> CppStorageClass {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        match child.kind() {
            "storage_class_specifier" => {
                let text = text_of(&child, source);
                match text.trim() {
                    "static" => return CppStorageClass::Static,
                    "extern" => return CppStorageClass::Extern,
                    _ => {}
                }
            }
            "virtual" => {
                return CppStorageClass::Virtual;
            }
            _ => {}
        }
    }
    CppStorageClass::Default
}
