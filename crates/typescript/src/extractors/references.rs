//! Reference/call extraction from tree-sitter-typescript parse trees.
//!
//! Extracts function calls, member accesses, type references, JSX component
//! rendering edges, and bounded explicit receiver type hints (explicit `: Type`
//! annotations and direct `= new Type(...)` initializers — no type inference).

#[cfg(feature = "tree-sitter-typescript")]
use std::collections::HashMap;

/// Kind of reference extracted from source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TsReferenceKind {
    /// Function/method call (or PascalCase JSX/TSX component render).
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
    /// Bounded explicit receiver type hint (e.g., `svc: UserService` or `this.repo = new Repo()`).
    pub receiver_type_hint: Option<String>,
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
#[derive(Default)]
struct RefScope {
    class_field_types: Vec<HashMap<String, String>>,
    local_var_types: HashMap<String, String>,
}

#[cfg(feature = "tree-sitter-typescript")]
impl RefScope {
    fn hint_for_call(&self, name: &str) -> Option<String> {
        if let Some(rest) = name.strip_prefix("this.") {
            let (field, _method) = rest.split_once('.')?;
            if !_method.contains('.') {
                return self.class_field_types.last()?.get(field).cloned();
            }
            return None;
        }
        let (var, method) = name.split_once('.')?;
        if !method.contains('.') && var != "this" {
            return self.local_var_types.get(var).cloned();
        }
        None
    }
}

#[cfg(feature = "tree-sitter-typescript")]
pub(super) fn extract_ts_references_from_root(
    root: &tree_sitter::Node,
    source: &str,
) -> Vec<TsReference> {
    let mut refs = Vec::new();
    let mut scope = RefScope::default();
    collect_references(root, source, &mut scope, &mut refs);
    refs
}

#[cfg(feature = "tree-sitter-typescript")]
fn collect_references(
    node: &tree_sitter::Node,
    source: &str,
    scope: &mut RefScope,
    refs: &mut Vec<TsReference>,
) {
    match node.kind() {
        "class_declaration" | "class" => {
            let mut fields = HashMap::new();
            if let Some(body) = node.child_by_field_name("body") {
                collect_class_field_types(&body, source, &mut fields);
                // 扫描构造函数中的 `this.field = ...` 与显式参数类型注解（如 `constructor(private svc: Svc)`）。
                collect_constructor_param_properties(&body, source, &mut fields);
            }
            scope.class_field_types.push(fields);
            for i in 0..node.child_count() {
                collect_references(&node.child(i as u32).unwrap(), source, scope, refs);
            }
            scope.class_field_types.pop();
            return;
        }
        "function_declaration"
        | "generator_function_declaration"
        | "method_definition"
        | "arrow_function"
        | "function_expression" => {
            let mut next_locals = scope.local_var_types.clone();
            if let Some(params) = node.child_by_field_name("parameters") {
                collect_param_types(&params, source, &mut next_locals);
            }
            if let Some(body) = node.child_by_field_name("body") {
                collect_local_var_types(&body, source, &mut next_locals);
            }
            let prev = std::mem::replace(&mut scope.local_var_types, next_locals);
            for i in 0..node.child_count() {
                collect_references(&node.child(i as u32).unwrap(), source, scope, refs);
            }
            scope.local_var_types = prev;
            return;
        }
        "call_expression" => {
            let line = node.start_position().row + 1;
            let full_text = Some(source[node.byte_range()].to_string());
            if let Some(func) = node
                .child_by_field_name("function")
                .or_else(|| node.child(0))
            {
                // 跳过动态 import(...) 与裸构造函数关键字 super(...)，避免误报未解析调用；
                // `super.method(...)` 仍保留用于继承解析。
                if func.kind() != "import" {
                    let name = extract_call_name(&func, source);
                    if !name.is_empty() && name != "import" && name != "super" {
                        let receiver_type_hint = scope.hint_for_call(&name);
                        refs.push(TsReference {
                            kind: TsReferenceKind::Call,
                            name,
                            line,
                            full_text,
                            receiver_type_hint,
                        });
                    }
                }
            }
        }
        "jsx_opening_element" | "jsx_self_closing_element" => {
            // 仅将首字母大写的 JSX/TSX 自定义组件视作渲染调用，跳过 div/span 等 HTML 原生标签。
            if let Some(tag_node) = node.child_by_field_name("name") {
                let tag = source[tag_node.byte_range()].trim();
                let first_seg = tag.split('.').next().unwrap_or(tag);
                let is_component = first_seg
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_uppercase())
                    && !matches!(tag, "React.Fragment" | "Fragment");
                if is_component {
                    refs.push(TsReference {
                        kind: TsReferenceKind::Call,
                        name: tag.to_string(),
                        line: node.start_position().row + 1,
                        full_text: None,
                        receiver_type_hint: None,
                    });
                }
            }
        }
        "new_expression" => {
            let line = node.start_position().row + 1;
            for i in 0..node.child_count() {
                let child = node.child(i as u32).unwrap();
                if child.kind() == "identifier" || child.kind() == "member_expression" {
                    let name = source[child.byte_range()].to_string();
                    refs.push(TsReference {
                        kind: TsReferenceKind::NewExpression,
                        name,
                        line,
                        full_text: Some(source[node.byte_range()].to_string()),
                        receiver_type_hint: None,
                    });
                    break;
                }
            }
        }
        "type_identifier" => {
            let line = node.start_position().row + 1;
            let name = source[node.byte_range()].to_string();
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
                    receiver_type_hint: None,
                });
            }
            return;
        }
        _ => {}
    }

    for i in 0..node.child_count() {
        collect_references(&node.child(i as u32).unwrap(), source, scope, refs);
    }
}

#[cfg(feature = "tree-sitter-typescript")]
fn is_ignored_ts_type(ty: &str) -> bool {
    matches!(
        ty,
        "string"
            | "number"
            | "boolean"
            | "symbol"
            | "bigint"
            | "any"
            | "unknown"
            | "void"
            | "never"
            | "object"
            | "null"
            | "undefined"
            | "Promise"
            | "Array"
            | "ReadonlyArray"
            | "Record"
            | "Map"
            | "Set"
            | "WeakMap"
            | "WeakSet"
            | "Error"
            | "Date"
            | "RegExp"
    )
}

/// 从显式类型注解提取目标类名（支持 `Service | null` / `Service | undefined` 解包）。
#[cfg(feature = "tree-sitter-typescript")]
fn extract_type_annotation_name(node: &tree_sitter::Node, source: &str) -> Option<String> {
    let ty_node = if node.kind() == "type_annotation" {
        node.named_child(0)?
    } else {
        *node
    };
    match ty_node.kind() {
        "type_identifier" | "identifier" => {
            let name = source[ty_node.byte_range()].trim();
            (!name.is_empty() && !is_ignored_ts_type(name)).then(|| name.to_string())
        }
        "union_type" => {
            let mut non_null: Vec<String> = Vec::new();
            let mut cursor = ty_node.walk();
            for part in ty_node.named_children(&mut cursor) {
                if matches!(part.kind(), "null" | "undefined" | "literal_type") {
                    let text = source[part.byte_range()].trim();
                    if text == "null" || text == "undefined" {
                        continue;
                    }
                }
                if let Some(name) = extract_type_annotation_name(&part, source) {
                    if !non_null.contains(&name) {
                        non_null.push(name);
                    }
                }
            }
            if non_null.len() == 1 {
                non_null.pop()
            } else {
                None
            }
        }
        _ => None,
    }
}

#[cfg(feature = "tree-sitter-typescript")]
fn extract_new_expr_type(node: &tree_sitter::Node, source: &str) -> Option<String> {
    if node.kind() != "new_expression" {
        return None;
    }
    let ctor = node.child_by_field_name("constructor")?;
    let name = match ctor.kind() {
        "identifier" | "type_identifier" => source[ctor.byte_range()].trim(),
        "member_expression" => ctor
            .child_by_field_name("property")
            .map(|p| source[p.byte_range()].trim())
            .unwrap_or(""),
        _ => return None,
    };
    if !name.is_empty() && !is_ignored_ts_type(name) {
        Some(name.to_string())
    } else {
        None
    }
}

#[cfg(feature = "tree-sitter-typescript")]
fn collect_class_field_types(
    body: &tree_sitter::Node,
    source: &str,
    fields: &mut HashMap<String, String>,
) {
    let mut cursor = body.walk();
    for member in body.named_children(&mut cursor) {
        if member.kind() == "public_field_definition" {
            let name = member
                .child_by_field_name("name")
                .map(|n| source[n.byte_range()].trim().to_string())
                .unwrap_or_default();
            if name.is_empty() {
                continue;
            }
            let explicit = member
                .child_by_field_name("type")
                .and_then(|t| extract_type_annotation_name(&t, source));
            let inferred = member
                .child_by_field_name("value")
                .and_then(|v| extract_new_expr_type(&v, source));
            if let Some(ty) = explicit.or(inferred) {
                fields.insert(name, ty);
            }
        }
    }
}

#[cfg(feature = "tree-sitter-typescript")]
fn collect_constructor_param_properties(
    body: &tree_sitter::Node,
    source: &str,
    fields: &mut HashMap<String, String>,
) {
    let mut cursor = body.walk();
    for member in body.named_children(&mut cursor) {
        if member.kind() != "method_definition" {
            continue;
        }
        let is_ctor = member
            .child_by_field_name("name")
            .is_some_and(|n| source[n.byte_range()].trim() == "constructor");
        if !is_ctor {
            continue;
        }
        if let Some(params) = member.child_by_field_name("parameters") {
            let mut p_cursor = params.walk();
            for param in params.named_children(&mut p_cursor) {
                // `constructor(private readonly svc: UserService)` 在 TS 中自动声明类字段。
                if matches!(param.kind(), "required_parameter" | "optional_parameter") {
                    let has_modifier = {
                        let mut c = param.walk();
                        let res = param.children(&mut c).any(|ch| {
                            matches!(
                                ch.kind(),
                                "accessibility_modifier" | "readonly" | "override_modifier"
                            )
                        });
                        res
                    };
                    if has_modifier {
                        let name = param
                            .child_by_field_name("pattern")
                            .map(|n| source[n.byte_range()].trim().to_string())
                            .unwrap_or_default();
                        let ty = param
                            .child_by_field_name("type")
                            .and_then(|t| extract_type_annotation_name(&t, source));
                        if !name.is_empty() {
                            if let Some(t) = ty {
                                fields.insert(name, t);
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(feature = "tree-sitter-typescript")]
fn collect_param_types(
    params: &tree_sitter::Node,
    source: &str,
    locals: &mut HashMap<String, String>,
) {
    let mut cursor = params.walk();
    for param in params.named_children(&mut cursor) {
        if matches!(param.kind(), "required_parameter" | "optional_parameter") {
            let name = param
                .child_by_field_name("pattern")
                .map(|n| source[n.byte_range()].trim().to_string())
                .unwrap_or_default();
            if name.is_empty()
                || !name
                    .chars()
                    .all(|c| c.is_alphanumeric() || c == '_' || c == '$')
            {
                continue;
            }
            if let Some(ty) = param
                .child_by_field_name("type")
                .and_then(|t| extract_type_annotation_name(&t, source))
            {
                locals.insert(name, ty);
            }
        }
    }
}

#[cfg(feature = "tree-sitter-typescript")]
fn collect_local_var_types(
    node: &tree_sitter::Node,
    source: &str,
    locals: &mut HashMap<String, String>,
) {
    if matches!(
        node.kind(),
        "function_declaration"
            | "generator_function_declaration"
            | "method_definition"
            | "arrow_function"
            | "function_expression"
            | "class_declaration"
            | "class"
    ) {
        return;
    }
    if node.kind() == "variable_declarator" {
        let name = node
            .child_by_field_name("name")
            .map(|n| source[n.byte_range()].trim().to_string())
            .unwrap_or_default();
        if !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_alphanumeric() || c == '_' || c == '$')
        {
            let explicit = node
                .child_by_field_name("type")
                .and_then(|t| extract_type_annotation_name(&t, source));
            let inferred = node
                .child_by_field_name("value")
                .and_then(|v| extract_new_expr_type(&v, source));
            if let Some(ty) = explicit.or(inferred) {
                locals.insert(name, ty);
            }
        }
        return;
    }
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        collect_local_var_types(&child, source, locals);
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
