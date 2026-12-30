//! Go 符号提取：包名、函数、方法（解包值/指针/泛型接收者）、结构体（字段与匿名嵌入）、接口（方法与嵌入接口）、常量/变量。

use serde::{Deserialize, Serialize};
use std::fmt;

/// Go 符号类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum GoSymbolKind {
    Function,
    Method,
    Struct,
    Interface,
    TypeAlias,
    Const,
    Var,
}

impl fmt::Display for GoSymbolKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Function => write!(f, "function"),
            Self::Method => write!(f, "method"),
            Self::Struct => write!(f, "struct"),
            Self::Interface => write!(f, "interface"),
            Self::TypeAlias => write!(f, "typeAlias"),
            Self::Const => write!(f, "const"),
            Self::Var => write!(f, "var"),
        }
    }
}

/// Go 可见性：首字母大写为包外导出。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum GoVisibility {
    Exported,
    Unexported,
}

impl fmt::Display for GoVisibility {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Exported => write!(f, "exported"),
            Self::Unexported => write!(f, "unexported"),
        }
    }
}

impl GoVisibility {
    pub fn from_name(name: &str) -> Self {
        if name.chars().next().is_some_and(|c| c.is_uppercase()) {
            Self::Exported
        } else {
            Self::Unexported
        }
    }
}

/// 单个提取出的 Go 符号。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoSymbol {
    pub name: String,
    pub kind: GoSymbolKind,
    pub qualified_name: String,
    pub package_name: Option<String>,
    pub receiver_type: Option<String>,
    pub embedded_types: Vec<String>,
    /// 结构体具名字段 `(field_name, unwrapped_type_name)`，供 `s.repo.Save()` 解析。
    pub fields: Vec<(String, String)>,
    /// 接口直接声明的方法名（不含签名），供鸭子类型实现匹配。
    pub interface_methods: Vec<String>,
    pub visibility: GoVisibility,
    pub is_test: bool,
    pub start_line: usize,
    pub end_line: usize,
    pub source_path: String,
}

#[cfg(feature = "tree-sitter-go")]
pub(super) fn extract_package_name(root: &tree_sitter::Node, source: &str) -> Option<String> {
    for i in 0..root.child_count() {
        let Some(child) = root.child(i as u32) else {
            continue;
        };
        if child.kind() == "package_clause" {
            for j in 0..child.named_child_count() {
                let Some(id) = child.named_child(j as u32) else {
                    continue;
                };
                if id.kind() == "package_identifier" {
                    let name = source[id.byte_range()].trim();
                    if !name.is_empty() {
                        return Some(name.to_string());
                    }
                }
            }
        }
    }
    None
}

#[cfg(feature = "tree-sitter-go")]
pub(super) fn extract_go_symbols_from_root(
    root: &tree_sitter::Node,
    source: &str,
    rel_path: &str,
    package_name: &Option<String>,
) -> Vec<GoSymbol> {
    let is_test_file = rel_path.ends_with("_test.go");
    let mut symbols = Vec::new();

    for i in 0..root.child_count() {
        let Some(node) = root.child(i as u32) else {
            continue;
        };
        match node.kind() {
            "function_declaration" => {
                if let Some(name_node) = node.child_by_field_name("name") {
                    let name = source[name_node.byte_range()].trim().to_string();
                    if name.is_empty() || name == "_" {
                        continue;
                    }
                    let is_test = is_test_file
                        && (name.starts_with("Test")
                            || name.starts_with("Benchmark")
                            || name.starts_with("Fuzz")
                            || name.starts_with("Example"));
                    symbols.push(GoSymbol {
                        visibility: GoVisibility::from_name(&name),
                        qualified_name: name.clone(),
                        name,
                        kind: GoSymbolKind::Function,
                        package_name: package_name.clone(),
                        receiver_type: None,
                        embedded_types: Vec::new(),
                        fields: Vec::new(),
                        interface_methods: Vec::new(),
                        is_test,
                        start_line: node.start_position().row + 1,
                        end_line: node.end_position().row + 1,
                        source_path: rel_path.to_string(),
                    });
                }
            }
            "method_declaration" => {
                let Some(name_node) = node.child_by_field_name("name") else {
                    continue;
                };
                let name = source[name_node.byte_range()].trim().to_string();
                if name.is_empty() || name == "_" {
                    continue;
                }
                let receiver_type = node
                    .child_by_field_name("receiver")
                    .and_then(|recv| extract_receiver_type(&recv, source));
                let qualified_name = match &receiver_type {
                    Some(rt) => format!("{rt}.{name}"),
                    None => name.clone(),
                };
                symbols.push(GoSymbol {
                    visibility: GoVisibility::from_name(&name),
                    name,
                    kind: GoSymbolKind::Method,
                    qualified_name,
                    package_name: package_name.clone(),
                    receiver_type,
                    embedded_types: Vec::new(),
                    fields: Vec::new(),
                    interface_methods: Vec::new(),
                    is_test: is_test_file,
                    start_line: node.start_position().row + 1,
                    end_line: node.end_position().row + 1,
                    source_path: rel_path.to_string(),
                });
            }
            "type_declaration" => {
                collect_type_specs(
                    &node,
                    source,
                    rel_path,
                    package_name,
                    is_test_file,
                    &mut symbols,
                );
            }
            "const_declaration" => {
                collect_value_specs(
                    &node,
                    "const_spec",
                    GoSymbolKind::Const,
                    source,
                    rel_path,
                    package_name,
                    is_test_file,
                    &mut symbols,
                );
            }
            "var_declaration" => {
                collect_value_specs(
                    &node,
                    "var_spec",
                    GoSymbolKind::Var,
                    source,
                    rel_path,
                    package_name,
                    is_test_file,
                    &mut symbols,
                );
            }
            _ => {}
        }
    }
    symbols
}

#[cfg(feature = "tree-sitter-go")]
fn collect_type_specs(
    decl: &tree_sitter::Node,
    source: &str,
    rel_path: &str,
    package_name: &Option<String>,
    is_test_file: bool,
    symbols: &mut Vec<GoSymbol>,
) {
    for i in 0..decl.named_child_count() {
        let Some(spec) = decl.named_child(i as u32) else {
            continue;
        };
        if !matches!(spec.kind(), "type_spec" | "type_alias") {
            continue;
        }
        let Some(name_node) = spec.child_by_field_name("name") else {
            continue;
        };
        let name = source[name_node.byte_range()].trim().to_string();
        if name.is_empty() || name == "_" {
            continue;
        }
        let type_node = spec.child_by_field_name("type");
        let (kind, embedded_types, fields, interface_methods) = match type_node {
            Some(tn) if tn.kind() == "struct_type" => {
                let (emb, flds) = extract_struct_members(&tn, source);
                (GoSymbolKind::Struct, emb, flds, Vec::new())
            }
            Some(tn) if tn.kind() == "interface_type" => {
                let (emb, methods) = extract_interface_members(&tn, source);
                (GoSymbolKind::Interface, emb, Vec::new(), methods)
            }
            _ => (GoSymbolKind::TypeAlias, Vec::new(), Vec::new(), Vec::new()),
        };

        symbols.push(GoSymbol {
            visibility: GoVisibility::from_name(&name),
            qualified_name: name.clone(),
            name,
            kind,
            package_name: package_name.clone(),
            receiver_type: None,
            embedded_types,
            fields,
            interface_methods,
            is_test: is_test_file,
            start_line: spec.start_position().row + 1,
            end_line: spec.end_position().row + 1,
            source_path: rel_path.to_string(),
        });
    }
}

#[cfg(feature = "tree-sitter-go")]
#[allow(clippy::too_many_arguments)]
fn collect_value_specs(
    decl: &tree_sitter::Node,
    spec_kind: &str,
    sym_kind: GoSymbolKind,
    source: &str,
    rel_path: &str,
    package_name: &Option<String>,
    is_test_file: bool,
    symbols: &mut Vec<GoSymbol>,
) {
    for i in 0..decl.named_child_count() {
        let Some(spec) = decl.named_child(i as u32) else {
            continue;
        };
        if spec.kind() != spec_kind {
            continue;
        }
        for j in 0..spec.child_count() {
            let Some(child) = spec.child(j as u32) else {
                continue;
            };
            if spec.field_name_for_child(j as u32) != Some("name") {
                continue;
            }
            let name = source[child.byte_range()].trim().to_string();
            if name.is_empty() || name == "_" {
                continue;
            }
            symbols.push(GoSymbol {
                visibility: GoVisibility::from_name(&name),
                qualified_name: name.clone(),
                name,
                kind: sym_kind,
                package_name: package_name.clone(),
                receiver_type: None,
                embedded_types: Vec::new(),
                fields: Vec::new(),
                interface_methods: Vec::new(),
                is_test: is_test_file,
                start_line: spec.start_position().row + 1,
                end_line: spec.end_position().row + 1,
                source_path: rel_path.to_string(),
            });
        }
    }
}

#[cfg(feature = "tree-sitter-go")]
pub(super) fn extract_receiver_type(
    param_list: &tree_sitter::Node,
    source: &str,
) -> Option<String> {
    for i in 0..param_list.named_child_count() {
        let Some(param) = param_list.named_child(i as u32) else {
            continue;
        };
        if param.kind() == "parameter_declaration" {
            if let Some(ty) = param.child_by_field_name("type") {
                return unwrap_go_type_name(&ty, source);
            }
        }
    }
    None
}

/// 解包 Go 指针、泛型实例化及带包限定类型，提取简洁类型名（如 `*pkg.Server[T]` -> `Server`）。
#[cfg(feature = "tree-sitter-go")]
pub(super) fn unwrap_go_type_name(node: &tree_sitter::Node, source: &str) -> Option<String> {
    match node.kind() {
        "pointer_type" => node
            .named_child(0)
            .and_then(|inner| unwrap_go_type_name(&inner, source)),
        "generic_type" => node
            .child_by_field_name("type")
            .and_then(|inner| unwrap_go_type_name(&inner, source)),
        "qualified_type" => node
            .child_by_field_name("name")
            .map(|n| source[n.byte_range()].trim().to_string())
            .filter(|s| !s.is_empty()),
        "type_identifier" => {
            let s = source[node.byte_range()].trim();
            (!s.is_empty()).then(|| s.to_string())
        }
        _ => None,
    }
}

#[cfg(feature = "tree-sitter-go")]
fn extract_struct_members(
    struct_node: &tree_sitter::Node,
    source: &str,
) -> (Vec<String>, Vec<(String, String)>) {
    let mut embedded = Vec::new();
    let mut fields = Vec::new();

    for i in 0..struct_node.named_child_count() {
        let Some(list) = struct_node.named_child(i as u32) else {
            continue;
        };
        if list.kind() != "field_declaration_list" {
            continue;
        }
        for j in 0..list.named_child_count() {
            let Some(decl) = list.named_child(j as u32) else {
                continue;
            };
            if decl.kind() != "field_declaration" {
                continue;
            }
            let Some(ty_node) = decl.child_by_field_name("type") else {
                continue;
            };
            let Some(ty_name) = unwrap_go_type_name(&ty_node, source) else {
                continue;
            };
            let mut field_names = Vec::new();
            for k in 0..decl.child_count() {
                if decl.field_name_for_child(k as u32) == Some("name") {
                    if let Some(n) = decl.child(k as u32) {
                        let fname = source[n.byte_range()].trim().to_string();
                        if !fname.is_empty() && fname != "_" {
                            field_names.push(fname);
                        }
                    }
                }
            }
            if field_names.is_empty() {
                if !embedded.contains(&ty_name) {
                    embedded.push(ty_name);
                }
            } else {
                for fname in field_names {
                    fields.push((fname, ty_name.clone()));
                }
            }
        }
    }

    (embedded, fields)
}

#[cfg(feature = "tree-sitter-go")]
fn extract_interface_members(
    iface_node: &tree_sitter::Node,
    source: &str,
) -> (Vec<String>, Vec<String>) {
    let mut embedded = Vec::new();
    let mut methods = Vec::new();

    for i in 0..iface_node.named_child_count() {
        let Some(elem) = iface_node.named_child(i as u32) else {
            continue;
        };
        match elem.kind() {
            "method_elem" | "method_spec" => {
                if let Some(name_node) = elem.child_by_field_name("name") {
                    let m = source[name_node.byte_range()].trim().to_string();
                    if !m.is_empty() && !methods.contains(&m) {
                        methods.push(m);
                    }
                }
            }
            "type_elem" => {
                if let Some(inner) = elem.named_child(0) {
                    if let Some(ty) = unwrap_go_type_name(&inner, source) {
                        if !embedded.contains(&ty) {
                            embedded.push(ty);
                        }
                    }
                }
            }
            "type_identifier" | "qualified_type" | "generic_type" => {
                if let Some(ty) = unwrap_go_type_name(&elem, source) {
                    if !embedded.contains(&ty) {
                        embedded.push(ty);
                    }
                }
            }
            _ => {}
        }
    }

    (embedded, methods)
}
