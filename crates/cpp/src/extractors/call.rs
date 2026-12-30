//! C++ call extraction from tree-sitter-cpp parse trees.
//!
//! Tracks enclosing namespace/class/function scope, `using namespace` hints,
//! and explicit syntactic variable types (no template instantiation, no virtual
//! dispatch, no full overload resolution).

#[cfg(feature = "tree-sitter-cpp")]
use std::collections::HashMap;
use std::collections::HashSet;

/// 项目函数/方法名 O(1) 查询索引，避免大型 C++ 仓库（如 Flutter）退化为 O(N^2) 扫描。
#[derive(Debug, Default, Clone)]
pub struct CppProjectFnIndex {
    exact: HashSet<String>,
    suffixes: HashSet<String>,
}

impl CppProjectFnIndex {
    pub fn from_names(names: &[String]) -> Self {
        let mut exact = HashSet::with_capacity(names.len());
        let mut suffixes = HashSet::with_capacity(names.len());
        for name in names {
            exact.insert(name.clone());
            if let Some(leaf) = name.rsplit("::").next() {
                suffixes.insert(leaf.to_string());
            }
        }
        Self { exact, suffixes }
    }

    pub fn contains_exact(&self, name: &str) -> bool {
        self.exact.contains(name)
    }

    pub fn contains_suffix(&self, leaf: &str) -> bool {
        self.suffixes.contains(leaf)
    }
}

/// 过滤 C++ 强制类型转换与标准转发/智能指针工厂模板函数，防止误报为未解析调用。
#[cfg(feature = "tree-sitter-cpp")]
fn is_cpp_cast_or_utility(name: &str) -> bool {
    matches!(
        name,
        "static_cast"
            | "reinterpret_cast"
            | "const_cast"
            | "dynamic_cast"
            | "bit_cast"
            | "move"
            | "forward"
            | "make_unique"
            | "make_shared"
    )
}

/// A call extracted from a C++ source file.
#[derive(Debug, Clone, PartialEq)]
pub struct CppCall {
    /// Name of the function/method being called (as written in source).
    pub callee_name: String,
    /// Qualified name if determinable (e.g., "ns::Class::method").
    pub callee_qualified: Option<String>,
    /// Receiver object name if method call (e.g., "obj" in obj.method(), "this" in this->method()).
    pub receiver: Option<String>,
    /// File where the call occurs.
    pub caller_file: String,
    /// Qualified name of enclosing function/method/constructor/destructor.
    pub caller_qualified: Option<String>,
    /// Qualified name of enclosing or out-of-line owner class/struct when inside a member function.
    pub caller_class: Option<String>,
    /// Enclosing namespace path (excluding anonymous namespace marker).
    pub caller_namespace: Option<String>,
    /// Explicit syntactic type hint for receiver object (e.g., `Logger logger;` -> `Some("Logger")`).
    pub receiver_type_hint: Option<String>,
    /// Active `using namespace ...;` directives in enclosing scope.
    pub using_namespaces: Vec<String>,
    /// 1-based line of the call.
    pub line: usize,
    /// Confidence score (0.0-1.0).
    pub confidence: f64,
    /// Reason for the confidence level.
    pub reason: String,
}

/// 判断名称是否为常见 C/C++ 标准库或内建函数，避免无依据的跨文件盲配和诊断噪音。
pub fn is_cpp_stdlib_or_builtin(name: &str) -> bool {
    matches!(
        name,
        "abort"
            | "abs"
            | "assert"
            | "calloc"
            | "exit"
            | "fclose"
            | "fopen"
            | "fprintf"
            | "free"
            | "malloc"
            | "memcpy"
            | "memmove"
            | "memset"
            | "printf"
            | "snprintf"
            | "sprintf"
            | "sqrt"
            | "strcmp"
            | "strcpy"
            | "strlen"
            | "strncmp"
            | "strncpy"
            | "min"
            | "max"
            | "move"
            | "forward"
            | "make_unique"
            | "make_shared"
    )
}

/// 常见 C++ STL 容器 / 字符串 / 智能指针成员方法；
/// 缺乏接收者类型信息时禁止盲配，也不计入未解析调用噪音。
pub fn is_cpp_common_stl_method(name: &str) -> bool {
    matches!(
        name,
        "size"
            | "empty"
            | "length"
            | "push_back"
            | "emplace_back"
            | "pop_back"
            | "push_front"
            | "pop_front"
            | "begin"
            | "end"
            | "cbegin"
            | "cend"
            | "rbegin"
            | "rend"
            | "c_str"
            | "data"
            | "clear"
            | "reserve"
            | "resize"
            | "shrink_to_fit"
            | "find"
            | "rfind"
            | "erase"
            | "insert"
            | "emplace"
            | "front"
            | "back"
            | "substr"
            | "append"
            | "at"
            | "swap"
            | "count"
            | "contains"
            | "get"
            | "reset"
            | "release"
            | "capacity"
            | "assign"
            | "compare"
            | "starts_with"
            | "ends_with"
            | "top"
            | "push"
            | "pop"
            | "value"
            | "has_value"
            | "value_or"
            | "lock"
            | "expired"
            | "use_count"
    )
}

/// 常见 GoogleTest / 断言 / 日志宏名，不展开宏且不计入项目未解析调用。
pub fn is_cpp_test_or_log_macro(name: &str) -> bool {
    matches!(
        name,
        "CHECK"
            | "DCHECK"
            | "LOG"
            | "DLOG"
            | "VLOG"
            | "TEST"
            | "TEST_F"
            | "TEST_P"
            | "TYPED_TEST"
            | "STATIC_ASSERT"
            | "static_assert"
    ) || name.starts_with("EXPECT_")
        || name.starts_with("ASSERT_")
        || name.starts_with("CHECK_")
        || name.starts_with("DCHECK_")
        || name.starts_with("LOG_")
        || name.starts_with("DLOG_")
        || name.starts_with("VLOG_")
        || name.starts_with("TAG_LOG")
        || name.starts_with("HILOG_")
        || name.starts_with("OH_LOG_")
        || name.starts_with("MOCK_METHOD")
}

/// Returns empty vec when tree-sitter-cpp feature is disabled.
#[cfg(not(feature = "tree-sitter-cpp"))]
pub fn extract_cpp_calls(
    _source: &str,
    _file_path: &str,
    _project_function_names: &[String],
) -> Vec<CppCall> {
    vec![]
}

#[cfg(feature = "tree-sitter-cpp")]
pub fn extract_cpp_calls(
    source: &str,
    file_path: &str,
    project_function_names: &[String],
) -> Vec<CppCall> {
    let mut parser = match super::try_init_cpp_parser() {
        Some(p) => p,
        None => return vec![],
    };
    let tree = match parser.parse(source, None) {
        Some(t) => t,
        None => return vec![],
    };
    let root = tree.root_node();
    extract_cpp_calls_from_root(&root, source, file_path, project_function_names)
}

#[cfg(feature = "tree-sitter-cpp")]
const ANON_NAMESPACE: &str = "(anonymous)";

#[cfg(feature = "tree-sitter-cpp")]
struct CallScope {
    namespace_stack: Vec<String>,
    class_stack: Vec<String>,
    using_namespaces: Vec<String>,
    caller_qualified: Option<String>,
    caller_class: Option<String>,
    local_var_types: HashMap<String, String>,
}

#[cfg(feature = "tree-sitter-cpp")]
impl CallScope {
    fn caller_namespace(&self) -> Option<String> {
        let joined = self
            .namespace_stack
            .iter()
            .filter(|n| n.as_str() != ANON_NAMESPACE)
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("::");
        if joined.is_empty() {
            None
        } else {
            Some(joined)
        }
    }
}

#[cfg(not(feature = "tree-sitter-cpp"))]
pub fn extract_cpp_calls_from_root_indexed(
    _root: &(),
    _source: &str,
    _file_path: &str,
    _fn_index: &CppProjectFnIndex,
) -> Vec<CppCall> {
    vec![]
}

#[cfg(feature = "tree-sitter-cpp")]
pub fn extract_cpp_calls_from_root(
    root: &tree_sitter::Node,
    source: &str,
    file_path: &str,
    project_function_names: &[String],
) -> Vec<CppCall> {
    let fn_index = CppProjectFnIndex::from_names(project_function_names);
    extract_cpp_calls_from_root_indexed(root, source, file_path, &fn_index)
}

#[cfg(feature = "tree-sitter-cpp")]
pub fn extract_cpp_calls_from_root_indexed(
    root: &tree_sitter::Node,
    source: &str,
    file_path: &str,
    fn_index: &CppProjectFnIndex,
) -> Vec<CppCall> {
    let source_bytes = source.as_bytes();
    let mut calls = Vec::new();
    let mut scope = CallScope {
        namespace_stack: Vec::new(),
        class_stack: Vec::new(),
        using_namespaces: Vec::new(),
        caller_qualified: None,
        caller_class: None,
        local_var_types: HashMap::new(),
    };
    collect_calls(
        root,
        source_bytes,
        file_path,
        fn_index,
        &mut scope,
        &mut calls,
    );
    calls
}

#[cfg(feature = "tree-sitter-cpp")]
fn collect_calls(
    node: &tree_sitter::Node,
    source: &[u8],
    file_path: &str,
    fn_index: &CppProjectFnIndex,
    scope: &mut CallScope,
    calls: &mut Vec<CppCall>,
) {
    match node.kind() {
        "using_declaration" => {
            let text = text_of_node(node, source);
            if let Some(rest) = text.trim().strip_prefix("using namespace ") {
                let ns = rest.trim_end_matches(';').trim();
                if !ns.is_empty() && !scope.using_namespaces.iter().any(|u| u == ns) {
                    scope.using_namespaces.push(ns.to_string());
                }
            }
            return;
        }
        "namespace_definition" => {
            let ns_name = node
                .child_by_field_name("name")
                .map(|n| text_of_node(&n, source))
                .unwrap_or_else(|| ANON_NAMESPACE.to_string());
            let prev_using_len = scope.using_namespaces.len();
            scope.namespace_stack.push(ns_name);
            if let Some(body) = node.child_by_field_name("body") {
                collect_calls(&body, source, file_path, fn_index, scope, calls);
            }
            scope.namespace_stack.pop();
            scope.using_namespaces.truncate(prev_using_len);
            return;
        }
        "class_specifier" | "struct_specifier" => {
            let cls_name = node
                .child_by_field_name("name")
                .map(|n| text_of_node(&n, source));
            if let Some(ref cn) = cls_name {
                scope.class_stack.push(cn.clone());
            }
            if let Some(body) = node.child_by_field_name("body") {
                collect_calls(&body, source, file_path, fn_index, scope, calls);
            }
            if cls_name.is_some() {
                scope.class_stack.pop();
            }
            return;
        }
        "function_definition" | "constructor_definition" | "destructor_definition" => {
            let (next_caller, next_class) = compute_fn_scope(node, source, scope);
            let mut next_vars = HashMap::new();
            if let Some(decl) = node.child_by_field_name("declarator") {
                collect_param_types(&decl, source, &mut next_vars);
            }
            if let Some(body) = node.child_by_field_name("body") {
                collect_local_decl_types(&body, source, &mut next_vars);
                let prev_caller = std::mem::replace(&mut scope.caller_qualified, next_caller);
                let prev_class = std::mem::replace(&mut scope.caller_class, next_class);
                let prev_vars = std::mem::replace(&mut scope.local_var_types, next_vars);
                collect_calls(&body, source, file_path, fn_index, scope, calls);
                scope.caller_qualified = prev_caller;
                scope.caller_class = prev_class;
                scope.local_var_types = prev_vars;
            }
            return;
        }
        "call_expression" => {
            if let Some(call_info) = extract_call_info(node, source, file_path, fn_index, scope) {
                calls.push(call_info);
            }
        }
        _ => {}
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_calls(&child, source, file_path, fn_index, scope, calls);
    }
}

#[cfg(feature = "tree-sitter-cpp")]
fn compute_fn_scope(
    node: &tree_sitter::Node,
    source: &[u8],
    scope: &CallScope,
) -> (Option<String>, Option<String>) {
    let ns_prefix = scope.caller_namespace();
    let inline_cls = if !scope.class_stack.is_empty() {
        let joined = scope.class_stack.join("::");
        Some(match &ns_prefix {
            Some(ns) => format!("{ns}::{joined}"),
            None => joined,
        })
    } else {
        None
    };

    let Some(decl) = node.child_by_field_name("declarator") else {
        return (scope.caller_qualified.clone(), inline_cls);
    };
    let Some((scope_parts, leaf_name)) = extract_qualified_from_declarator(&decl, source) else {
        return (scope.caller_qualified.clone(), inline_cls);
    };

    if !scope_parts.is_empty() {
        let mut owner_parts: Vec<String> = scope
            .namespace_stack
            .iter()
            .filter(|n| n.as_str() != ANON_NAMESPACE)
            .cloned()
            .collect();
        let already_prefixed = !owner_parts.is_empty()
            && scope_parts.len() >= owner_parts.len()
            && scope_parts[..owner_parts.len()] == owner_parts[..];
        if already_prefixed {
            owner_parts = scope_parts.clone();
        } else {
            owner_parts.extend(scope_parts.iter().cloned());
        }
        let owner_qname = owner_parts.join("::");
        let is_dtor = leaf_name.starts_with('~');
        let is_ctor = scope_parts.last().map(String::as_str) == Some(leaf_name.as_str());
        let fn_qname = if is_dtor || is_ctor {
            format!("{owner_qname}::{leaf_name}()")
        } else {
            format!("{owner_qname}::{leaf_name}")
        };
        return (Some(fn_qname), Some(owner_qname));
    }

    if let Some(cls_qname) = inline_cls {
        let display_leaf =
            if node.kind() == "constructor_definition" || node.kind() == "destructor_definition" {
                format!("{leaf_name}()")
            } else {
                leaf_name
            };
        return (
            Some(format!("{cls_qname}::{display_leaf}")),
            Some(cls_qname),
        );
    }

    let fn_qname = match ns_prefix {
        Some(ns) => format!("{ns}::{leaf_name}"),
        None => leaf_name,
    };
    (Some(fn_qname), None)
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
            Some((vec![], text_of_node(node, source)))
        }
        _ => None,
    }
}

#[cfg(feature = "tree-sitter-cpp")]
fn flatten_qualified_identifier(node: &tree_sitter::Node, source: &[u8], out: &mut Vec<String>) {
    if node.kind() == "qualified_identifier" {
        if let Some(scope) = node.child_by_field_name("scope") {
            let s = text_of_node(&scope, source);
            if !s.is_empty() {
                out.push(s);
            }
        }
        if let Some(name) = node.child_by_field_name("name") {
            flatten_qualified_identifier(&name, source, out);
        }
    } else {
        let t = text_of_node(node, source);
        if !t.is_empty() {
            out.push(t);
        }
    }
}

/// 判断方法名是否为常见 C++ 智能指针或标准容器辅助方法；
/// 仅在接收者未解析为项目类时跳过全仓盲配，避免 `engine.get()` / `vec.push_back()` 误报歧义。
pub(crate) fn is_cpp_smart_ptr_or_container_method(name: &str) -> bool {
    matches!(
        name,
        "get"
            | "reset"
            | "release"
            | "swap"
            | "push_back"
            | "emplace_back"
            | "pop_back"
            | "size"
            | "empty"
            | "begin"
            | "end"
            | "cbegin"
            | "cend"
            | "c_str"
            | "data"
            | "find"
            | "insert"
            | "erase"
            | "clear"
            | "reserve"
            | "resize"
            | "front"
            | "back"
            | "at"
            | "contains"
            | "count"
            | "substr"
            | "append"
            | "has_value"
            | "value"
            | "value_or"
            | "lock"
            | "expired"
            | "use_count"
    )
}

#[cfg(feature = "tree-sitter-cpp")]
fn extract_type_name(node: &tree_sitter::Node, source: &[u8]) -> Option<String> {
    let ty_node = node.child_by_field_name("type")?;
    super::symbol::unwrap_cpp_type_node(&ty_node, source)
}

#[cfg(feature = "tree-sitter-cpp")]
fn extract_var_ident(node: &tree_sitter::Node, source: &[u8]) -> Option<String> {
    match node.kind() {
        "identifier" => Some(text_of_node(node, source)),
        "init_declarator"
        | "pointer_declarator"
        | "reference_declarator"
        | "function_declarator"
        | "parenthesized_declarator" => node
            .child_by_field_name("declarator")
            .and_then(|d| extract_var_ident(&d, source)),
        _ => None,
    }
}

#[cfg(feature = "tree-sitter-cpp")]
fn collect_param_types(
    decl: &tree_sitter::Node,
    source: &[u8],
    vars: &mut HashMap<String, String>,
) {
    if decl.kind() == "parameter_declaration" {
        if let (Some(ty), Some(d)) = (
            extract_type_name(decl, source),
            decl.child_by_field_name("declarator"),
        ) {
            if let Some(name) = extract_var_ident(&d, source) {
                if !name.is_empty() {
                    vars.insert(name, ty);
                }
            }
        }
        return;
    }
    let mut cursor = decl.walk();
    for child in decl.children(&mut cursor) {
        collect_param_types(&child, source, vars);
    }
}

#[cfg(feature = "tree-sitter-cpp")]
fn collect_local_decl_types(
    node: &tree_sitter::Node,
    source: &[u8],
    vars: &mut HashMap<String, String>,
) {
    // 不钻入嵌套类或 lambda，保持局部类型表仅覆盖当前函数体。
    if matches!(
        node.kind(),
        "class_specifier" | "struct_specifier" | "lambda_expression"
    ) {
        return;
    }
    if node.kind() == "declaration" {
        if let Some(ty) = extract_type_name(node, source) {
            let mut cursor = node.walk();
            for decl in node.children_by_field_name("declarator", &mut cursor) {
                if let Some(name) = extract_var_ident(&decl, source) {
                    if !name.is_empty() {
                        vars.insert(name, ty.clone());
                    }
                }
            }
        }
        return;
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_local_decl_types(&child, source, vars);
    }
}

#[cfg(feature = "tree-sitter-cpp")]
fn extract_call_info(
    node: &tree_sitter::Node,
    source: &[u8],
    file_path: &str,
    fn_index: &CppProjectFnIndex,
    scope: &CallScope,
) -> Option<CppCall> {
    let func_node = node
        .child_by_field_name("function")
        .or_else(|| node.child(0))?;
    let line = node.start_position().row + 1;

    match func_node.kind() {
        "identifier" => {
            let name = text_of_node(&func_node, source);
            let is_project_fn = fn_index.contains_exact(&name);
            let matches_suffix = fn_index.contains_suffix(&name);
            // 跳过明显标准库/内建函数，保留其余自由调用交由 graph_calls 做精确作用域与头文件解析。
            if !is_project_fn && !matches_suffix && is_cpp_stdlib_or_builtin(&name) {
                return None;
            }
            let (confidence, reason) = if is_project_fn {
                (0.90, "direct-same-file-function-call".to_string())
            } else if matches_suffix {
                (0.60, "name-only-cross-file-candidate".to_string())
            } else {
                (0.55, "unscoped-call-candidate".to_string())
            };

            Some(CppCall {
                callee_name: name,
                callee_qualified: None,
                receiver: None,
                caller_file: file_path.to_string(),
                caller_qualified: scope.caller_qualified.clone(),
                caller_class: scope.caller_class.clone(),
                caller_namespace: scope.caller_namespace(),
                receiver_type_hint: None,
                using_namespaces: scope.using_namespaces.clone(),
                line,
                confidence,
                reason,
            })
        }

        "field_expression" => extract_field_call(&func_node, source, file_path, line, scope),

        "qualified_identifier" => {
            let full_name = text_of_node(&func_node, source);
            let method_name = full_name.rsplit("::").next().unwrap_or("").to_string();

            // 忽略 std::move / std::forward / std::make_unique / std::*_cast 等语法/工具辅助。
            if full_name.starts_with("std::") && is_cpp_cast_or_utility(&method_name) {
                return None;
            }

            let matches_project =
                fn_index.contains_exact(&full_name) || fn_index.contains_suffix(&method_name);

            let (confidence, reason) = if matches_project {
                (0.80, "qualified-project-function-call".to_string())
            } else {
                (0.75, "class-static-method-name-match".to_string())
            };

            Some(CppCall {
                callee_name: method_name,
                callee_qualified: Some(full_name),
                receiver: None,
                caller_file: file_path.to_string(),
                caller_qualified: scope.caller_qualified.clone(),
                caller_class: scope.caller_class.clone(),
                caller_namespace: scope.caller_namespace(),
                receiver_type_hint: None,
                using_namespaces: scope.using_namespaces.clone(),
                line,
                confidence,
                reason,
            })
        }

        "template_function" | "template_method" => {
            let name = text_of_node(&func_node, source);
            let base = name.split('<').next().unwrap_or(&name).trim();
            let leaf = base.rsplit("::").next().unwrap_or(base).trim();
            // 强制类型转换操作符与智能指针工厂不是可解析业务调用，直接过滤。
            if is_cpp_cast_or_utility(leaf) {
                return None;
            }
            Some(CppCall {
                callee_name: name,
                callee_qualified: None,
                receiver: None,
                caller_file: file_path.to_string(),
                caller_qualified: scope.caller_qualified.clone(),
                caller_class: scope.caller_class.clone(),
                caller_namespace: scope.caller_namespace(),
                receiver_type_hint: None,
                using_namespaces: scope.using_namespaces.clone(),
                line,
                confidence: 0.40,
                reason: "template-call-not-instantiated".to_string(),
            })
        }

        _ => None,
    }
}

#[cfg(feature = "tree-sitter-cpp")]
fn extract_field_call(
    node: &tree_sitter::Node,
    source: &[u8],
    file_path: &str,
    line: usize,
    scope: &CallScope,
) -> Option<CppCall> {
    // 按语法字段分离接收者与成员。`extract_cpp_calls` 层保持低置信度（类型核对交给图解析层）。
    let raw_object = text_of_node(&node.child_by_field_name("argument")?, source);
    let method_name = text_of_node(&node.child_by_field_name("field")?, source);
    if raw_object.is_empty() || method_name.is_empty() {
        return None;
    }

    let trimmed = raw_object.trim();
    let object_name = if trimmed == "this" || trimmed == "(*this)" || trimmed == "*this" {
        "this".to_string()
    } else {
        trimmed.to_string()
    };

    let receiver_type_hint = if object_name != "this" {
        scope.local_var_types.get(&object_name).cloned()
    } else {
        None
    };

    Some(CppCall {
        callee_name: method_name,
        callee_qualified: None,
        receiver: Some(object_name),
        caller_file: file_path.to_string(),
        caller_qualified: scope.caller_qualified.clone(),
        caller_class: scope.caller_class.clone(),
        caller_namespace: scope.caller_namespace(),
        receiver_type_hint,
        using_namespaces: scope.using_namespaces.clone(),
        line,
        confidence: 0.45,
        reason: "receiver-method-name-only".into(),
    })
}

#[cfg(feature = "tree-sitter-cpp")]
fn text_of_node(node: &tree_sitter::Node, source: &[u8]) -> String {
    String::from_utf8_lossy(&source[node.byte_range()]).to_string()
}

#[cfg(all(test, feature = "tree-sitter-cpp"))]
#[test]
fn field_receiver_is_not_a_free_call() {
    let calls = extract_cpp_calls(
        "void f(){ logger.log(); p->log(); }",
        "sample.cpp",
        &["utils::log".into()],
    );
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].receiver.as_deref(), Some("logger"));
    assert_eq!(calls[1].receiver.as_deref(), Some("p"));
    assert!(calls
        .iter()
        .all(|c| c.callee_name == "log" && c.confidence < 0.5));
}
