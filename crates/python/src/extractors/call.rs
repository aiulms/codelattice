//! Python call extraction from tree-sitter-python parse trees.
//!
//! Tracks enclosing function/method/class scope and bounded receiver type hints
//! (explicit parameter annotations and non-reassigned single constructor bindings).
//! No dynamic type inference, no eval/getattr/importlib resolution.

#[cfg(feature = "tree-sitter-python")]
use std::collections::HashMap;
use std::collections::HashSet;

/// 项目函数/方法名 O(1) 查询索引，避免大型 Python 仓库退化为 O(N^2) 线性匹配。
#[derive(Debug, Default, Clone)]
pub struct PythonProjectFnIndex {
    exact: HashSet<String>,
    method_names: HashSet<String>,
}

impl PythonProjectFnIndex {
    pub fn from_names(names: &[String]) -> Self {
        let mut exact = HashSet::with_capacity(names.len());
        let mut method_names = HashSet::with_capacity(names.len());
        for name in names {
            exact.insert(name.clone());
            if let Some(leaf) = name.rsplit('.').next() {
                method_names.insert(leaf.to_string());
            }
        }
        Self {
            exact,
            method_names,
        }
    }

    pub fn contains_exact(&self, name: &str) -> bool {
        self.exact.contains(name)
    }

    pub fn contains_method(&self, method: &str) -> bool {
        self.method_names.contains(method)
    }
}

/// A call extracted from a Python source file.
#[derive(Debug, Clone, PartialEq)]
pub struct PythonCall {
    /// Name of the function/method being called (as written in source).
    pub callee_name: String,
    /// Qualified name if determinable (e.g., "UserService.run").
    pub callee_qualified: Option<String>,
    /// Receiver object name if method call (e.g., "obj" in obj.method()).
    pub receiver: Option<String>,
    /// File where the call occurs.
    pub caller_file: String,
    /// Qualified name of the enclosing top-level function or class method (None for module top-level).
    pub caller_qualified: Option<String>,
    /// Qualified name of the enclosing class when inside a class body.
    pub caller_class: Option<String>,
    /// Bounded static receiver hint from explicit parameter annotation or single constructor binding.
    pub receiver_type_hint: Option<String>,
    /// 1-based line of the call.
    pub line: usize,
    /// Confidence score (0.0-1.0).
    pub confidence: f64,
    /// Reason for the confidence level.
    pub reason: String,
}

/// 判断名称是否为 Python 内置函数、基础类型或内置异常。
/// 不依赖 `tree-sitter-python` feature，供调用提取与图构建共享。
pub fn is_python_builtin(name: &str) -> bool {
    matches!(
        name,
        "abs"
            | "aiter"
            | "all"
            | "anext"
            | "any"
            | "ascii"
            | "bin"
            | "bool"
            | "breakpoint"
            | "bytearray"
            | "bytes"
            | "callable"
            | "chr"
            | "classmethod"
            | "compile"
            | "complex"
            | "delattr"
            | "dict"
            | "dir"
            | "divmod"
            | "enumerate"
            | "eval"
            | "exec"
            | "filter"
            | "float"
            | "format"
            | "frozenset"
            | "getattr"
            | "globals"
            | "hasattr"
            | "hash"
            | "help"
            | "hex"
            | "id"
            | "input"
            | "int"
            | "isinstance"
            | "issubclass"
            | "iter"
            | "len"
            | "list"
            | "locals"
            | "map"
            | "max"
            | "memoryview"
            | "min"
            | "next"
            | "object"
            | "oct"
            | "open"
            | "ord"
            | "pow"
            | "print"
            | "property"
            | "range"
            | "repr"
            | "reversed"
            | "round"
            | "set"
            | "setattr"
            | "slice"
            | "sorted"
            | "staticmethod"
            | "str"
            | "sum"
            | "super"
            | "tuple"
            | "type"
            | "vars"
            | "zip"
            | "BaseException"
            | "Exception"
            | "ArithmeticError"
            | "AssertionError"
            | "AttributeError"
            | "EOFError"
            | "FileExistsError"
            | "FileNotFoundError"
            | "ImportError"
            | "IndexError"
            | "IOError"
            | "KeyError"
            | "KeyboardInterrupt"
            | "LookupError"
            | "MemoryError"
            | "ModuleNotFoundError"
            | "NameError"
            | "NotImplementedError"
            | "OSError"
            | "OverflowError"
            | "PermissionError"
            | "RuntimeError"
            | "StopAsyncIteration"
            | "StopIteration"
            | "SyntaxError"
            | "SystemError"
            | "SystemExit"
            | "TimeoutError"
            | "TypeError"
            | "UnicodeDecodeError"
            | "UnicodeEncodeError"
            | "UnicodeError"
            | "ValueError"
            | "ZeroDivisionError"
    )
}

/// 判断名称是否为常见 Python 标准库容器 / IO / Path / json / re 方法。
/// 在缺乏显式 receiver 类型提示时，不得将这些方法名盲配到项目类方法。
pub fn is_common_python_stdlib_method(name: &str) -> bool {
    matches!(
        name,
        "add"
            | "append"
            | "clear"
            | "close"
            | "copy"
            | "count"
            | "decode"
            | "discard"
            | "dump"
            | "dumps"
            | "encode"
            | "endswith"
            | "exists"
            | "extend"
            | "find"
            | "flush"
            | "format"
            | "from_bytes"
            | "fromhex"
            | "get"
            | "group"
            | "groups"
            | "index"
            | "insert"
            | "is_dir"
            | "is_file"
            | "isdigit"
            | "isalpha"
            | "isalnum"
            | "items"
            | "join"
            | "keys"
            | "load"
            | "loads"
            | "lower"
            | "lstrip"
            | "match"
            | "mkdir"
            | "open"
            | "pop"
            | "read"
            | "read_bytes"
            | "read_text"
            | "readline"
            | "readlines"
            | "remove"
            | "replace"
            | "rfind"
            | "rindex"
            | "rsplit"
            | "rstrip"
            | "search"
            | "seek"
            | "setdefault"
            | "sort"
            | "split"
            | "splitlines"
            | "startswith"
            | "strip"
            | "sub"
            | "tell"
            | "title"
            | "to_bytes"
            | "unlink"
            | "update"
            | "upper"
            | "values"
            | "write"
            | "write_bytes"
            | "write_text"
            | "writelines"
            | "assertEqual"
            | "assertNotEqual"
            | "assertTrue"
            | "assertFalse"
            | "assertIs"
            | "assertIsNot"
            | "assertIsNone"
            | "assertIsNotNone"
            | "assertIn"
            | "assertNotIn"
            | "assertIsInstance"
            | "assertNotIsInstance"
            | "assertRaises"
            | "assertRaisesRegex"
            | "assertAlmostEqual"
            | "assertGreater"
            | "assertLess"
            | "assertGreaterEqual"
            | "assertLessEqual"
            | "assertCountEqual"
            | "assertDictEqual"
            | "assertListEqual"
            | "assert_called"
            | "assert_called_once"
            | "assert_called_with"
            | "assert_called_once_with"
            | "assert_not_called"
            | "assert_any_call"
            | "assert_awaited"
            | "assert_awaited_once"
            | "assert_awaited_once_with"
    )
}

/// 常见 Python 测试/Mock/asyncio 外部调用；跳过盲配与未解析噪音诊断。
pub fn is_common_python_test_or_framework_call(
    callee_qualified: Option<&str>,
    callee_name: &str,
) -> bool {
    if matches!(
        callee_name,
        "MagicMock" | "AsyncMock" | "Mock" | "patch" | "PropertyMock"
    ) {
        return true;
    }
    if let Some(q) = callee_qualified {
        const PREFIXES: &[&str] = &["pytest.", "unittest.", "mock.", "patch.", "asyncio."];
        if PREFIXES.iter().any(|p| q.starts_with(p)) {
            return true;
        }
    }
    false
}

/// 常见 Python 标准库模块限定调用前缀；仅在项目导入解析失败后的未解析噪音过滤阶段使用，
/// 不会拦截项目同名模块。
pub fn is_common_python_stdlib_module_call(callee_qualified: Option<&str>) -> bool {
    let Some(q) = callee_qualified else {
        return false;
    };
    const PREFIXES: &[&str] = &[
        "uuid.",
        "copy.",
        "math.",
        "os.",
        "sys.",
        "re.",
        "json.",
        "time.",
        "datetime.",
        "logging.",
        "functools.",
        "itertools.",
        "pathlib.",
        "typing.",
        "collections.",
        "dataclasses.",
        "enum.",
        "warnings.",
        "inspect.",
        "traceback.",
        "subprocess.",
        "shutil.",
        "tempfile.",
        "hashlib.",
        "base64.",
        "struct.",
        "binascii.",
    ];
    PREFIXES.iter().any(|p| q.starts_with(p))
}

/// Returns empty vec when tree-sitter-python feature is disabled.
#[cfg(not(feature = "tree-sitter-python"))]
pub fn extract_python_calls(
    _source: &str,
    _file_path: &str,
    _project_function_names: &[String],
) -> Vec<PythonCall> {
    vec![]
}

#[cfg(feature = "tree-sitter-python")]
struct CallScope {
    class_stack: Vec<String>,
    caller_qualified: Option<String>,
    receiver_types: HashMap<String, String>,
    class_attr_types: Vec<HashMap<String, String>>,
}

#[cfg(feature = "tree-sitter-python")]
impl CallScope {
    fn caller_class(&self) -> Option<String> {
        if self.class_stack.is_empty() {
            None
        } else {
            Some(self.class_stack.join("."))
        }
    }
}

#[cfg(feature = "tree-sitter-python")]
pub fn extract_python_calls(
    source: &str,
    file_path: &str,
    project_function_names: &[String],
) -> Vec<PythonCall> {
    let fn_index = PythonProjectFnIndex::from_names(project_function_names);
    extract_python_calls_indexed(source, file_path, &fn_index)
}

#[cfg(feature = "tree-sitter-python")]
pub fn extract_python_calls_indexed(
    source: &str,
    file_path: &str,
    fn_index: &PythonProjectFnIndex,
) -> Vec<PythonCall> {
    let mut parser = match super::try_init_python_parser() {
        Some(p) => p,
        None => return vec![],
    };
    let tree = match parser.parse(source, None) {
        Some(t) => t,
        None => return vec![],
    };
    let root = tree.root_node();
    let source_bytes = source.as_bytes();
    let mut calls = Vec::new();
    let mut scope = CallScope {
        class_stack: Vec::new(),
        caller_qualified: None,
        receiver_types: HashMap::new(),
        class_attr_types: Vec::new(),
    };
    collect_calls(
        &root,
        source_bytes,
        file_path,
        fn_index,
        &mut scope,
        &mut calls,
    );
    calls
}

#[cfg(feature = "tree-sitter-python")]
fn collect_calls(
    node: &tree_sitter::Node,
    source: &[u8],
    file_path: &str,
    fn_index: &PythonProjectFnIndex,
    scope: &mut CallScope,
    calls: &mut Vec<PythonCall>,
) {
    match node.kind() {
        "decorated_definition" => {
            // 装饰器表达式在外层作用域求值，随后再分发到内部函数或类定义。
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                match child.kind() {
                    "decorator" => {
                        collect_calls(&child, source, file_path, fn_index, scope, calls);
                    }
                    "function_definition" | "class_definition" => {
                        collect_calls(&child, source, file_path, fn_index, scope, calls);
                    }
                    _ => {}
                }
            }
            return;
        }
        "class_definition" => {
            // 基类列表在外层作用域求值；类体清空 caller_qualified 并压入类名。
            if let Some(superclasses) = node.child_by_field_name("superclasses") {
                collect_calls(&superclasses, source, file_path, fn_index, scope, calls);
            }
            let class_name = node
                .child_by_field_name("name")
                .map(|n| slice_text(&n, source))
                .unwrap_or_else(|| "Unknown".to_string());
            let prev_caller = scope.caller_qualified.take();
            let prev_hints = std::mem::take(&mut scope.receiver_types);
            scope.class_stack.push(class_name);
            if let Some(body) = node.child_by_field_name("body") {
                let attrs = collect_class_attr_type_hints(&body, source);
                scope.class_attr_types.push(attrs);
                collect_calls(&body, source, file_path, fn_index, scope, calls);
                scope.class_attr_types.pop();
            }
            scope.class_stack.pop();
            scope.caller_qualified = prev_caller;
            scope.receiver_types = prev_hints;
            return;
        }
        "function_definition" => {
            // 参数默认值表达式在外层作用域求值。
            if let Some(params) = node.child_by_field_name("parameters") {
                walk_parameter_defaults(&params, source, file_path, fn_index, scope, calls);
            }

            let fn_name = node
                .child_by_field_name("name")
                .map(|n| slice_text(&n, source))
                .unwrap_or_default();

            // 嵌套闭包保留外层顶层函数/方法的 caller_qualified，确保边起点指向真实符号节点。
            let next_caller = if scope.caller_qualified.is_some() {
                scope.caller_qualified.clone()
            } else if !fn_name.is_empty() {
                Some(build_qualified_name(&scope.class_stack, &fn_name))
            } else {
                None
            };

            let mut next_hints = HashMap::new();
            if let Some(params) = node.child_by_field_name("parameters") {
                collect_param_type_hints(&params, source, &mut next_hints);
            }
            if let Some(body) = node.child_by_field_name("body") {
                apply_local_constructor_hints(&body, source, &mut next_hints);
                let prev_caller = std::mem::replace(&mut scope.caller_qualified, next_caller);
                let prev_hints = std::mem::replace(&mut scope.receiver_types, next_hints);
                collect_calls(&body, source, file_path, fn_index, scope, calls);
                scope.caller_qualified = prev_caller;
                scope.receiver_types = prev_hints;
            }
            return;
        }
        "call" => {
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

#[cfg(feature = "tree-sitter-python")]
fn walk_parameter_defaults(
    params: &tree_sitter::Node,
    source: &[u8],
    file_path: &str,
    fn_index: &PythonProjectFnIndex,
    scope: &mut CallScope,
    calls: &mut Vec<PythonCall>,
) {
    let mut cursor = params.walk();
    for child in params.named_children(&mut cursor) {
        if matches!(
            child.kind(),
            "default_parameter" | "typed_default_parameter"
        ) {
            if let Some(value) = child.child_by_field_name("value") {
                collect_calls(&value, source, file_path, fn_index, scope, calls);
            }
        }
    }
}

#[cfg(feature = "tree-sitter-python")]
fn is_ignored_type_annotation(ty: &str) -> bool {
    matches!(
        ty,
        "int"
            | "str"
            | "float"
            | "bool"
            | "bytes"
            | "list"
            | "dict"
            | "set"
            | "tuple"
            | "Any"
            | "object"
            | "Optional"
            | "Union"
            | "List"
            | "Dict"
            | "Set"
            | "Tuple"
            | "Callable"
    )
}

#[cfg(feature = "tree-sitter-python")]
fn collect_param_type_hints(
    params: &tree_sitter::Node,
    source: &[u8],
    hints: &mut HashMap<String, String>,
) {
    let mut cursor = params.walk();
    for child in params.named_children(&mut cursor) {
        let (param_name, type_node) = match child.kind() {
            "typed_parameter" => {
                let mut pc = child.walk();
                let ident = child
                    .named_children(&mut pc)
                    .find(|c| c.kind() == "identifier")
                    .map(|c| slice_text(&c, source));
                (ident, child.child_by_field_name("type"))
            }
            "typed_default_parameter" => {
                let ident = child
                    .child_by_field_name("name")
                    .map(|c| slice_text(&c, source));
                (ident, child.child_by_field_name("type"))
            }
            _ => (None, None),
        };
        let (Some(name), Some(ty_node)) = (param_name, type_node) else {
            continue;
        };
        if matches!(name.as_str(), "self" | "cls") {
            continue;
        }
        // tree-sitter-python 的 type 节点通常包裹 identifier/attribute，必要时下钻一层。
        let inner = if ty_node.kind() == "type" {
            ty_node.named_child(0)
        } else {
            Some(ty_node)
        };
        let Some(inner) = inner else {
            continue;
        };
        if !matches!(inner.kind(), "identifier" | "attribute") {
            continue;
        }
        let ty_text = slice_text(&inner, source);
        let base_name = ty_text.rsplit('.').next().unwrap_or(&ty_text);
        if !ty_text.is_empty() && !is_ignored_type_annotation(base_name) {
            hints.insert(name, ty_text);
        }
    }
}

#[cfg(feature = "tree-sitter-python")]
fn collect_target_identifiers(node: &tree_sitter::Node, source: &[u8], out: &mut Vec<String>) {
    match node.kind() {
        "identifier" => {
            out.push(slice_text(node, source));
        }
        "pattern_list" | "tuple_pattern" | "list_pattern" | "as_pattern_target" => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                collect_target_identifiers(&child, source, out);
            }
        }
        _ => {}
    }
}

#[cfg(feature = "tree-sitter-python")]
fn scan_body_assignments(
    node: &tree_sitter::Node,
    source: &[u8],
    assign_counts: &mut HashMap<String, usize>,
    single_ctor_hints: &mut HashMap<String, String>,
) {
    // 不跨入嵌套函数或类定义，避免污染当前函数作用域计数。
    if matches!(node.kind(), "function_definition" | "class_definition") {
        return;
    }

    match node.kind() {
        "assignment" => {
            if let Some(left) = node.child_by_field_name("left") {
                let mut idents = Vec::new();
                collect_target_identifiers(&left, source, &mut idents);
                for ident in &idents {
                    *assign_counts.entry(ident.clone()).or_insert(0) += 1;
                }
                if left.kind() == "identifier" && idents.len() == 1 {
                    let var_name = &idents[0];
                    if let Some(right) = node.child_by_field_name("right") {
                        if let Some(ctor_type) = extract_constructor_type(&right, source) {
                            single_ctor_hints.insert(var_name.clone(), ctor_type);
                        } else {
                            single_ctor_hints.remove(var_name);
                        }
                    }
                }
            }
        }
        "augmented_assignment" | "for_statement" => {
            if let Some(left) = node.child_by_field_name("left") {
                let mut idents = Vec::new();
                collect_target_identifiers(&left, source, &mut idents);
                for ident in idents {
                    *assign_counts.entry(ident.clone()).or_insert(0) += 1;
                    single_ctor_hints.remove(&ident);
                }
            }
        }
        "named_expression" => {
            if let Some(name) = node.child_by_field_name("name") {
                if name.kind() == "identifier" {
                    let ident = slice_text(&name, source);
                    *assign_counts.entry(ident.clone()).or_insert(0) += 1;
                    single_ctor_hints.remove(&ident);
                }
            }
        }
        "with_item" => {
            // `with Client() as c:` 绑定显式构造类型，同样遵循单次赋值保守规则。
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                if child.kind() == "as_pattern" {
                    if let (Some(expr), Some(alias)) =
                        (child.named_child(0), child.child_by_field_name("alias"))
                    {
                        let mut idents = Vec::new();
                        collect_target_identifiers(&alias, source, &mut idents);
                        for ident in &idents {
                            *assign_counts.entry(ident.clone()).or_insert(0) += 1;
                        }
                        if idents.len() == 1 {
                            if let Some(ctor) = extract_constructor_type(&expr, source) {
                                single_ctor_hints.insert(idents[0].clone(), ctor);
                            } else {
                                single_ctor_hints.remove(&idents[0]);
                            }
                        }
                    }
                }
            }
        }
        _ => {}
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        scan_body_assignments(&child, source, assign_counts, single_ctor_hints);
    }
}

#[cfg(feature = "tree-sitter-python")]
fn extract_constructor_type(rhs: &tree_sitter::Node, source: &[u8]) -> Option<String> {
    if rhs.kind() != "call" {
        return None;
    }
    let func = rhs.child_by_field_name("function")?;
    match func.kind() {
        "identifier" => {
            let cls = slice_text(&func, source);
            if cls.chars().next().is_some_and(|c| c.is_ascii_uppercase())
                && !is_python_builtin(&cls)
            {
                Some(cls)
            } else {
                None
            }
        }
        "attribute" => {
            let obj = func.child_by_field_name("object")?;
            let attr = func.child_by_field_name("attribute")?;
            let cls = slice_text(&attr, source);
            let mod_text = slice_text(&obj, source);
            if !mod_text.is_empty()
                && cls.chars().next().is_some_and(|c| c.is_ascii_uppercase())
                && !is_python_builtin(&cls)
            {
                Some(format!("{mod_text}.{cls}"))
            } else {
                None
            }
        }
        _ => None,
    }
}

#[cfg(feature = "tree-sitter-python")]
fn collect_class_attr_type_hints(
    class_body: &tree_sitter::Node,
    source: &[u8],
) -> HashMap<String, String> {
    let mut hints: HashMap<String, String> = HashMap::new();
    let mut conflicted: HashSet<String> = HashSet::new();

    let mut cursor = class_body.walk();
    for stmt in class_body.named_children(&mut cursor) {
        match stmt.kind() {
            "expression_statement" => {
                if let Some(assign) = stmt.named_child(0) {
                    if assign.kind() == "assignment" {
                        if let Some(left) = assign.child_by_field_name("left") {
                            if left.kind() == "identifier" {
                                let attr = slice_text(&left, source);
                                if let Some(ty_node) = assign.child_by_field_name("type") {
                                    if let Some(ty) = extract_annotated_type_name(&ty_node, source)
                                    {
                                        insert_attr_hint(&mut hints, &mut conflicted, attr, ty);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            "function_definition" | "decorated_definition" => {
                let func = if stmt.kind() == "decorated_definition" {
                    stmt.child_by_field_name("definition")
                } else {
                    Some(stmt)
                };
                if let Some(fn_node) = func {
                    let is_init = fn_node
                        .child_by_field_name("name")
                        .is_some_and(|n| slice_text(&n, source) == "__init__");
                    if is_init {
                        if let Some(body) = fn_node.child_by_field_name("body") {
                            collect_self_attr_assignments(
                                &body,
                                source,
                                &mut hints,
                                &mut conflicted,
                            );
                        }
                    }
                }
            }
            _ => {}
        }
    }
    hints
}

#[cfg(feature = "tree-sitter-python")]
fn extract_annotated_type_name(node: &tree_sitter::Node, source: &[u8]) -> Option<String> {
    let inner = match node.kind() {
        "type" => node.named_child(0)?,
        _ => *node,
    };
    if !matches!(inner.kind(), "identifier" | "attribute") {
        return None;
    }
    let ty_text = slice_text(&inner, source);
    let base_name = ty_text.rsplit('.').next().unwrap_or(&ty_text);
    if !ty_text.is_empty() && !is_ignored_type_annotation(base_name) {
        Some(ty_text)
    } else {
        None
    }
}

#[cfg(feature = "tree-sitter-python")]
fn insert_attr_hint(
    hints: &mut HashMap<String, String>,
    conflicted: &mut HashSet<String>,
    attr: String,
    ty: String,
) {
    if conflicted.contains(&attr) {
        return;
    }
    match hints.get(&attr) {
        None => {
            hints.insert(attr, ty);
        }
        Some(existing) if existing == &ty => {}
        Some(_) => {
            // 同一类属性在 __init__ 中被赋予不同类型时保守撤除，防止误绑。
            hints.remove(&attr);
            conflicted.insert(attr);
        }
    }
}

#[cfg(feature = "tree-sitter-python")]
fn collect_self_attr_assignments(
    node: &tree_sitter::Node,
    source: &[u8],
    hints: &mut HashMap<String, String>,
    conflicted: &mut HashSet<String>,
) {
    if matches!(node.kind(), "function_definition" | "class_definition") {
        return;
    }
    if node.kind() == "assignment" {
        if let Some(left) = node.child_by_field_name("left") {
            if left.kind() == "attribute" {
                let obj = left
                    .child_by_field_name("object")
                    .map(|n| slice_text(&n, source));
                let attr = left
                    .child_by_field_name("attribute")
                    .map(|n| slice_text(&n, source));
                if obj.as_deref() == Some("self") {
                    if let Some(attr_name) = attr.filter(|s| !s.is_empty()) {
                        let explicit = node
                            .child_by_field_name("type")
                            .and_then(|t| extract_annotated_type_name(&t, source));
                        let inferred = node
                            .child_by_field_name("right")
                            .and_then(|r| extract_constructor_type(&r, source));
                        if let Some(ty) = explicit.or(inferred) {
                            insert_attr_hint(hints, conflicted, attr_name, ty);
                        }
                    }
                }
            }
        }
    }
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        collect_self_attr_assignments(&child, source, hints, conflicted);
    }
}

#[cfg(feature = "tree-sitter-python")]
fn apply_local_constructor_hints(
    body: &tree_sitter::Node,
    source: &[u8],
    hints: &mut HashMap<String, String>,
) {
    let mut assign_counts: HashMap<String, usize> = HashMap::new();
    let mut single_ctor_hints: HashMap<String, String> = HashMap::new();
    scan_body_assignments(body, source, &mut assign_counts, &mut single_ctor_hints);

    // 保守规则：重赋值（count >= 2）或覆盖已有显式参数注解的变量一律撤除提示。
    for (name, count) in assign_counts {
        if count >= 2 || (count >= 1 && hints.contains_key(&name)) {
            hints.remove(&name);
        } else if count == 1 {
            if let Some(ctor) = single_ctor_hints.remove(&name) {
                hints.insert(name, ctor);
            }
        }
    }
}

#[cfg(feature = "tree-sitter-python")]
fn extract_call_info(
    node: &tree_sitter::Node,
    source: &[u8],
    file_path: &str,
    fn_index: &PythonProjectFnIndex,
    scope: &CallScope,
) -> Option<PythonCall> {
    let func_node = node.child_by_field_name("function")?;
    let line = node.start_position().row + 1;
    let caller_qualified = scope.caller_qualified.clone();
    let caller_class = scope.caller_class();

    match func_node.kind() {
        "identifier" => {
            let name = slice_text(&func_node, source);
            // 若项目本身未定义同名函数，直接丢弃 Python 内置调用以消除噪音。
            let is_project_fn = fn_index.contains_exact(&name);
            if is_python_builtin(&name) && !is_project_fn {
                return None;
            }

            let (confidence, reason) = if is_project_fn {
                (
                    0.90,
                    "direct-same-file-or-imported-function-call".to_string(),
                )
            } else {
                (0.60, "name-only-candidate-not-in-project-index".to_string())
            };

            Some(PythonCall {
                callee_name: name.clone(),
                callee_qualified: Some(name),
                receiver: None,
                caller_file: file_path.to_string(),
                caller_qualified,
                caller_class,
                receiver_type_hint: None,
                line,
                confidence,
                reason,
            })
        }
        "attribute" => {
            // 严格按 tree-sitter 字段名分离 object 与 attribute，修复旧实现误取 receiver 的 bug。
            let obj_node = func_node.child_by_field_name("object")?;
            let attr_node = func_node.child_by_field_name("attribute")?;
            let method = slice_text(&attr_node, source);
            if method.is_empty() {
                return None;
            }

            let recv = if obj_node.kind() == "call"
                && obj_node
                    .child_by_field_name("function")
                    .is_some_and(|f| slice_text(&f, source) == "super")
            {
                "super".to_string()
            } else {
                slice_text(&obj_node, source)
            };

            let receiver_type_hint = if let Some(attr) =
                recv.strip_prefix("self.").filter(|a| !a.contains('.'))
            {
                // 跨方法 `self.attr.method()`：查当前类 __init__/注解收集到的属性类型。
                scope
                    .class_attr_types
                    .last()
                    .and_then(|m| m.get(attr))
                    .cloned()
            } else if !matches!(recv.as_str(), "self" | "cls" | "super") && !recv.contains('.') {
                scope.receiver_types.get(&recv).cloned()
            } else {
                None
            };

            let qualified = if recv.is_empty() {
                method.clone()
            } else {
                format!("{recv}.{method}")
            };

            let is_project_fn = fn_index.contains_exact(&qualified)
                || fn_index.contains_exact(&method)
                || fn_index.contains_method(&method);

            let (confidence, reason) = if is_project_fn {
                (0.80, "module-qualified-project-call".to_string())
            } else {
                (0.45, "receiver-method-name-only".to_string())
            };

            Some(PythonCall {
                callee_name: method,
                callee_qualified: Some(qualified),
                receiver: Some(recv),
                caller_file: file_path.to_string(),
                caller_qualified,
                caller_class,
                receiver_type_hint,
                line,
                confidence,
                reason,
            })
        }
        _ => None,
    }
}

#[cfg(feature = "tree-sitter-python")]
fn slice_text(node: &tree_sitter::Node, source: &[u8]) -> String {
    std::str::from_utf8(&source[node.byte_range()])
        .unwrap_or("")
        .to_string()
}

#[cfg(feature = "tree-sitter-python")]
fn build_qualified_name(class_stack: &[String], name: &str) -> String {
    if class_stack.is_empty() {
        name.to_string()
    } else {
        format!("{}.{}", class_stack.join("."), name)
    }
}
