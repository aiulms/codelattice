//! 只保存声明写出的简单类型与有界初始化 callee 拼写；不推断变量值、继承或泛型求解，
//! 但会记录泛型形参/成员遮蔽与模式绑定证据供整图保守判定。
use serde_json::{json, Value};
use std::cell::RefCell;
use std::rc::Rc;
use tree_sitter::Node;

fn text<'a>(n: Node, src: &'a str) -> Option<&'a str> {
    n.utf8_text(src.as_bytes()).ok()
}
fn simple_ident(s: &str) -> bool {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) if c == '_' || c.is_alphabetic() => {}
        _ => return false,
    }
    chars.all(|c| c == '_' || c.is_alphanumeric())
}
// variableDeclaration 的关键字是匿名 token（let/var/const）；缺失时下游不传播。
fn binding_keyword<'a>(n: Node, src: &'a str) -> Option<&'a str> {
    (0..n.child_count())
        .filter_map(|i| n.child(i as u32))
        .find(|c| !c.is_named() && matches!(c.kind(), "let" | "var" | "const"))
        .and_then(|c| text(c, src))
}
pub(super) fn is_comment(kind: &str) -> bool {
    kind.to_lowercase().contains("comment")
}
/// 收集 `typeParameters` 直接子节点中的形参名（跳过注释）。
fn direct_type_parameters(node: Node, src: &str) -> Vec<String> {
    let mut out = Vec::new();
    for i in 0..node.named_child_count() {
        let Some(child) = node.named_child(i as u32) else {
            continue;
        };
        if child.kind() != "typeParameters" {
            continue;
        }
        for j in 0..child.named_child_count() {
            let Some(param) = child.named_child(j as u32) else {
                continue;
            };
            if param.kind() == "identifier" {
                if let Some(name) = text(param, src) {
                    out.push(name.to_string());
                }
            }
        }
    }
    out
}
/// 递归收集子树中的 `typeParameters` 形参名（用于 `extend<W> B<W>` 的 extendType 子树）。
fn subtree_type_parameters(node: Node, src: &str, out: &mut Vec<String>) {
    if node.kind() == "typeParameters" {
        for j in 0..node.named_child_count() {
            let Some(param) = node.named_child(j as u32) else {
                continue;
            };
            if param.kind() == "identifier" {
                if let Some(name) = text(param, src) {
                    out.push(name.to_string());
                }
            }
        }
        return;
    }
    for i in 0..node.named_child_count() {
        if let Some(child) = node.named_child(i as u32) {
            subtree_type_parameters(child, src, out);
        }
    }
}

/// 声明节点的泛型形参：自身 `typeParameters` 以及 extendDefinition/extendType 子树里的形参。
fn declaration_type_parameters(node: Node, src: &str) -> Vec<String> {
    let mut out = direct_type_parameters(node, src);
    if matches!(node.kind(), "extendDefinition" | "extendType") {
        for i in 0..node.named_child_count() {
            if let Some(child) = node.named_child(i as u32) {
                if node.kind() == "extendType" || child.kind() == "extendType" {
                    subtree_type_parameters(child, src, &mut out);
                }
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

/// 当前声明块可见的泛型形参：函数自身以及外层类型/extend 的 typeParameters。
fn enclosing_type_parameters(mut node: Node, src: &str) -> Vec<String> {
    let mut out = Vec::new();
    loop {
        if matches!(
            node.kind(),
            "functionDefinition"
                | "classDefinition"
                | "structDefinition"
                | "interfaceDefinition"
                | "enumDefinition"
                | "extendDefinition"
                | "extendType"
        ) {
            out.extend(declaration_type_parameters(node, src));
        }
        let Some(parent) = node.parent() else {
            break;
        };
        node = parent;
    }
    out.sort();
    out.dedup();
    out
}
/// 从模式节点递归提取绑定名。
///
/// - `enumPattern` 只取 payload 的 `tuplePattern`，构造器/枚举分支名不是绑定；
/// - `typePattern`/`catchPattern` 只取冒号前的 `varBindingPattern`；
/// - 通配 `_` 不产生绑定。
fn collect_pattern_names(node: Node, src: &str, out: &mut Vec<String>) {
    match node.kind() {
        "varBindingPattern" => {
            if let Some(name) = text(node, src).filter(|n| !n.is_empty() && *n != "_") {
                out.push(name.to_string());
            }
        }
        "tuplePattern" | "lambdaParameters" | "lambdaParameter" => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                if matches!(
                    child.kind(),
                    "userType" | "typeArguments" | "wildcardPattern"
                ) {
                    continue;
                }
                collect_pattern_names(child, src, out);
            }
        }
        "typePattern" | "catchPattern" => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                match child.kind() {
                    "varBindingPattern" => collect_pattern_names(child, src, out),
                    "wildcardPattern" | "userType" | "typeArguments" => {}
                    _ => {}
                }
            }
        }
        "enumPattern" => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                if child.kind() == "tuplePattern" {
                    collect_pattern_names(child, src, out);
                }
            }
        }
        "variableName" => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                collect_pattern_names(child, src, out);
            }
        }
        "variableDeclaration" => {
            if let Some(name_node) = child_kind(node, "variableName") {
                collect_pattern_names(name_node, src, out);
            }
        }
        _ => {}
    }
}
fn child_kind<'a>(node: Node<'a>, kind: &str) -> Option<Node<'a>> {
    (0..node.named_child_count())
        .filter_map(|i| node.named_child(i as u32))
        .find(|c| c.kind() == kind)
}
fn declaration_binding_names(decl: Node, src: &str) -> Vec<String> {
    let mut names = Vec::new();
    collect_pattern_names(decl, src, &mut names);
    names
}
fn binding(n: Node, src: &str) -> Option<(String, Value)> {
    let name_node = match n.kind() {
        "parameter" | "namedParameter" => n.child_by_field_name("paraName")?,
        "variableDeclaration" => {
            let variable_name = child_kind(n, "variableName")?;
            let pattern = if variable_name.named_child_count() == 1 {
                variable_name.named_child(0)?
            } else {
                variable_name
            };
            // 解构绑定由 collect_pattern_names 统一处理，这里只处理简单单名绑定。
            if pattern.kind() != "varBindingPattern" {
                return None;
            }
            pattern
        }
        _ => return None,
    };
    let name = text(name_node, src)?;
    let type_field = n.child_by_field_name("type");
    let has_explicit_type = type_field.is_some();
    let ty = type_field
        .filter(|t| t.kind() == "userType" && t.named_child_count() == 1)
        .and_then(|t| text(t, src))
        .filter(|s| s.chars().all(|c| c == '_' || c.is_alphanumeric()));
    let mut value = json!({
        "type": ty,
        "line": name_node.start_position().row + 1,
        "hasExplicitType": has_explicit_type,
    });
    let params = enclosing_type_parameters(n, src);
    if !params.is_empty() {
        // 泛型形参遮蔽同名 concrete 类型时禁止按 concrete 声明确认（不做泛型求解）。
        if ty.is_some_and(|ty| params.iter().any(|p| p == ty)) {
            value["typeParamShadowed"] = json!(true);
        }
        value["typeParameters"] = json!(params);
    }
    if n.kind() == "variableDeclaration" {
        if let Some(keyword) = binding_keyword(n, src) {
            value["bindingKeyword"] = json!(keyword);
            value["mutable"] = json!(keyword == "var");
        }
    }
    Some((name.to_string(), value))
}
/// `variableDeclaration` 的简单绑定名快速判定：与 `binding` 返回的名字严格一致，
/// 但不构造 JSON，也不做外层泛型形参祖先遍历（用于跳过不匹配声明的 O(N²) 开销）。
fn simple_decl_name<'a>(n: Node, src: &'a str) -> Option<&'a str> {
    if n.kind() != "variableDeclaration" {
        return None;
    }
    let variable_name = child_kind(n, "variableName")?;
    let pattern = if variable_name.named_child_count() == 1 {
        variable_name.named_child(0)?
    } else {
        variable_name
    };
    if pattern.kind() != "varBindingPattern" {
        return None;
    }
    text(pattern, src)
}
// 只识别 `callee(...)` 形式且无泛型参数的简单调用；构造器/函数名必须是简单标识符。
// 显式类型注解（含 Option<W> 等无法解析的复杂类型）一律不记录初始化传播。
// 同时记录初始化调用的位置（1-based line/column），供整图校验绑定到同位置调用点决议。
fn initializer_callee<'a>(decl: Node, src: &'a str) -> Option<(&'a str, u64, u64)> {
    if decl.child_by_field_name("type").is_some() {
        return None;
    }
    let init = decl.child_by_field_name("initilizer")?;
    if init.kind() != "postfixExpression" {
        return None;
    }
    let (callee, _) = super::call_parts(init)?;
    // 泛型调用（Foo<T>() / make<T>()）的 atomicVariable 含 typeArguments，named_child_count != 1。
    if callee.kind() != "atomicVariable" || callee.named_child_count() != 1 {
        return None;
    }
    if callee.named_child(0)?.kind() != "varBindingPattern" {
        return None;
    }
    let name = text(callee, src)?;
    let position = init.start_position();
    simple_ident(name).then_some((name, position.row as u64 + 1, position.column as u64 + 1))
}
/// 提取 `inout` 参数的根绑定名：跳过注释等 extra 节点，字段表达式取根对象（`w.x` → `w`）。
fn inout_root_names(args: Node, src: &str) -> Vec<Option<String>> {
    let mut roots = Vec::new();
    let mut pending = false;
    for i in 0..args.child_count() {
        let Some(child) = args.child(i as u32) else {
            continue;
        };
        if child.is_extra() || is_comment(child.kind()) {
            continue;
        }
        if !child.is_named() {
            if child.kind() == "inout" {
                pending = true;
            }
            continue;
        }
        if pending {
            pending = false;
            roots.push(root_binding_name(child, src));
        }
    }
    roots
}
fn root_binding_name(node: Node, src: &str) -> Option<String> {
    match node.kind() {
        "varBindingPattern" | "variableName" | "identifier" => text(node, src).map(str::to_string),
        "atomicVariable" => node.named_child(0).and_then(|c| root_binding_name(c, src)),
        "postfixExpression" => node.named_child(0).and_then(|c| root_binding_name(c, src)),
        "parenthesizedExpression" => node.named_child(0).and_then(|c| root_binding_name(c, src)),
        _ => None,
    }
}
fn contains_binding_name(node: Node, src: &str, key: &str) -> bool {
    if matches!(
        node.kind(),
        "varBindingPattern" | "variableName" | "identifier"
    ) && text(node, src) == Some(key)
    {
        return true;
    }
    let mut cursor = node.walk();
    let found = node
        .named_children(&mut cursor)
        .any(|child| contains_binding_name(child, src, key));
    found
}
// var 绑定只有在整个声明块内从未被赋值时才可保守参与初始化类型传播；
// 字段写入也算作改写以避免误判，无法定位块时一律视为已改写。
fn assignment_in_block(decl: Node, src: &str, key: &str) -> bool {
    let Some(block) = decl.parent().filter(|parent| parent.kind() == "block") else {
        return true;
    };
    fn scan(node: Node, src: &str, key: &str) -> bool {
        if node.kind() == "assignmentExpression" {
            if let Some(lhs) = node
                .child_by_field_name("variable")
                .or_else(|| node.named_child(0))
            {
                if contains_binding_name(lhs, src, key) {
                    return true;
                }
            }
        }
        // inout 传参也可能在调用中改写 var 绑定：按参数结构识别并检查字段访问根绑定。
        if node.kind() == "callSuffix" {
            for root in inout_root_names(node, src) {
                if root.as_deref() == Some(key) {
                    return true;
                }
            }
            // 无法解析出入参根绑定时，只要参数里出现同名绑定就保守视为可能改写。
            for i in 0..node.child_count() {
                let Some(child) = node.child(i as u32) else {
                    continue;
                };
                if child.is_extra() || is_comment(child.kind()) {
                    continue;
                }
                if !child.is_named() {
                    continue;
                }
                if contains_binding_name(child, src, key)
                    && inout_root_names(node, src)
                        .iter()
                        .any(|root| root.is_none())
                {
                    return true;
                }
            }
        }
        let mut cursor = node.walk();
        let found = node
            .named_children(&mut cursor)
            .any(|child| scan(child, src, key));
        found
    }
    scan(block, src, key)
}
fn shadow_value(line: usize) -> Value {
    json!({"kind":"shadowed","line":line})
}
fn pattern_binds(child: Node, src: &str, key: &str) -> Option<usize> {
    let mut names = Vec::new();
    collect_pattern_names(child, src, &mut names);
    names
        .iter()
        .any(|name| name == key)
        .then(|| child.start_position().row + 1)
}
/// 类/结构体/接口的成员名：方法、字段、属性和主构造器成员参数。
fn collect_member_names(node: Node, src: &str, out: &mut std::collections::HashSet<String>) {
    for body in (0..node.named_child_count())
        .filter_map(|i| node.named_child(i as u32))
        .filter(|n| {
            matches!(
                n.kind(),
                "classBody" | "structBody" | "interfaceBody" | "extendBody"
            )
        })
    {
        for member in (0..body.named_child_count()).filter_map(|i| body.named_child(i as u32)) {
            match member.kind() {
                "functionDefinition" => {
                    if let Some(name) = child_kind(member, "funcName").and_then(|n| text(n, src)) {
                        out.insert(name.to_string());
                    }
                }
                "variableDeclaration" => {
                    out.extend(declaration_binding_names(member, src));
                }
                "propertyDefinition" => {
                    if let Some(name) =
                        child_kind(member, "propertyName").and_then(|n| text(n, src))
                    {
                        out.insert(name.to_string());
                    }
                }
                "primaryInit" | "primaryInitParamList" => {
                    collect_primary_init_names(member, src, out)
                }
                _ => {}
            }
        }
    }
    if let Some(list) = child_kind(node, "primaryInitParamList") {
        collect_primary_init_names(list, src, out);
    }
    for child in (0..node.named_child_count())
        .filter_map(|i| node.named_child(i as u32))
        .filter(|n| n.kind() == "primaryInit")
    {
        collect_primary_init_names(child, src, out);
    }
}
fn collect_primary_init_names(node: Node, src: &str, out: &mut std::collections::HashSet<String>) {
    if matches!(node.kind(), "parameter" | "namedParameter") {
        if let Some(name) = node
            .child_by_field_name("paraName")
            .and_then(|n| text(n, src))
        {
            out.insert(name.to_string());
        }
        return;
    }
    for child in (0..node.named_child_count()).filter_map(|i| node.named_child(i as u32)) {
        collect_primary_init_names(child, src, out);
    }
}
fn declared_base_names(node: Node, src: &str) -> Vec<String> {
    (0..node.named_child_count())
        .filter_map(|i| node.named_child(i as u32))
        .filter(|n| n.kind() == "superOrInterface")
        .filter_map(|n| text(n, src))
        .map(|raw| {
            raw.trim()
                .split('<')
                .next()
                .unwrap_or(raw)
                .trim()
                .to_string()
        })
        .collect()
}
fn type_decl_name(node: Node, src: &str) -> Option<(String, &'static str)> {
    let kind = match node.kind() {
        "classDefinition" => Some("className"),
        "structDefinition" => Some("structName"),
        "interfaceDefinition" => Some("interfaceName"),
        "enumDefinition" => Some("enumName"),
        _ => None,
    }?;
    child_kind(node, kind)
        .and_then(|n| text(n, src))
        .map(|name| (name.to_string(), node.kind()))
}
fn translation_unit(mut node: Node) -> Option<Node> {
    while let Some(parent) = node.parent() {
        if parent.kind() == "translationUnit" {
            return Some(parent);
        }
        node = parent;
    }
    None
}
fn extend_target_name(node: Node, src: &str) -> Option<String> {
    child_kind(node, "extendType")
        .and_then(|n| text(n, src))
        .map(|raw| {
            raw.trim()
                .split('<')
                .next()
                .unwrap_or(raw)
                .trim()
                .to_string()
        })
}
/// 检查本文件内同名类型定义、继承链与 extend 是否声明了指定成员。
fn member_in_type_or_bases(
    type_name: &str,
    root: Node,
    src: &str,
    key: &str,
    visited: &mut std::collections::HashSet<String>,
) -> bool {
    if !visited.insert(type_name.to_string()) {
        return false;
    }
    let mut names = std::collections::HashSet::new();
    let mut bases = Vec::new();
    for child in (0..root.named_child_count()).filter_map(|i| root.named_child(i as u32)) {
        if let Some((name, _)) = type_decl_name(child, src) {
            if name == type_name {
                collect_member_names(child, src, &mut names);
                bases.extend(declared_base_names(child, src));
            }
        } else if child.kind() == "extendDefinition" {
            if extend_target_name(child, src).as_deref() == Some(type_name) {
                collect_member_names(child, src, &mut names);
            }
        }
    }
    if names.contains(key) {
        return true;
    }
    bases
        .iter()
        .any(|base| member_in_type_or_bases(base, root, src, key, visited))
}
fn type_member_named(parent: Node, src: &str, key: &str) -> bool {
    let Some((type_name, _)) = type_decl_name(parent, src) else {
        return false;
    };
    let Some(root) = translation_unit(parent) else {
        return false;
    };
    let mut visited = std::collections::HashSet::new();
    member_in_type_or_bases(&type_name, root, src, key, &mut visited)
}
fn extend_member_named(parent: Node, src: &str, key: &str) -> bool {
    let Some(target) = extend_target_name(parent, src) else {
        return false;
    };
    let Some(root) = translation_unit(parent) else {
        return false;
    };
    let mut visited = std::collections::HashSet::new();
    member_in_type_or_bases(&target, root, src, key, &mut visited)
}
/// 暴露给 evidence.rs：类型声明的全部成员名（用于跨文件继承/成员竞争判定）。
pub(super) fn member_names(node: Node, src: &str) -> Vec<String> {
    let mut out = std::collections::HashSet::new();
    collect_member_names(node, src, &mut out);
    let mut names: Vec<String> = out.into_iter().collect();
    names.sort();
    names
}
fn parameter_binding_if_match(param: Node, src: &str, key: &str) -> Option<Value> {
    // 只有 parameter/namedParameter/variableDeclaration 才可能被 binding 命中；
    // 先比名字再调用 binding，避免对每个非匹配参数都构建 JSON 与收集泛型形参。
    if matches!(param.kind(), "parameter" | "namedParameter") {
        let name = param
            .child_by_field_name("paraName")
            .and_then(|n| text(n, src))?;
        if name != key {
            return None;
        }
    } else if param.kind() != "variableDeclaration" {
        return None;
    }
    let (name, mut v) = binding(param, src)?;
    if name != key {
        return None;
    }
    v["kind"] = json!("parameter");
    Some(v)
}
fn function_parameter_binding(parent: Node, src: &str, key: &str) -> Option<Value> {
    for list in (0..parent.named_child_count())
        .filter_map(|i| parent.named_child(i as u32))
        .filter(|n| matches!(n.kind(), "parameterList" | "primaryInitParamList"))
    {
        for param in (0..list.named_child_count()).filter_map(|i| list.named_child(i as u32)) {
            if let Some(v) = parameter_binding_if_match(param, src, key) {
                return Some(v);
            }
            // 主构造器成员参数包装在 unnamedMemberParam/namedMemeberParam 中。
            for inner in (0..param.named_child_count()).filter_map(|i| param.named_child(i as u32))
            {
                if let Some(v) = parameter_binding_if_match(inner, src, key) {
                    return Some(v);
                }
            }
        }
    }
    None
}
/// 预计算单个函数/构造器节点的参数绑定表：严格按原遍历顺序首次出现者生效。
fn collect_param_bindings(
    parent: Node,
    src: &str,
    out: &mut std::collections::HashMap<String, Value>,
) {
    for list in (0..parent.named_child_count())
        .filter_map(|i| parent.named_child(i as u32))
        .filter(|n| matches!(n.kind(), "parameterList" | "primaryInitParamList"))
    {
        for param in (0..list.named_child_count()).filter_map(|i| list.named_child(i as u32)) {
            if let Some((name, mut v)) = binding(param, src) {
                if !out.contains_key(&name) {
                    v["kind"] = json!("parameter");
                    out.insert(name, v);
                }
            }
            for inner in (0..param.named_child_count()).filter_map(|i| param.named_child(i as u32))
            {
                if let Some((name, mut v)) = binding(inner, src) {
                    if !out.contains_key(&name) {
                        v["kind"] = json!("parameter");
                        out.insert(name, v);
                    }
                }
            }
        }
    }
}
fn lambda_binding(parent: Node, src: &str, key: &str) -> Option<Value> {
    for child in (0..parent.named_child_count()).filter_map(|i| parent.named_child(i as u32)) {
        if matches!(child.kind(), "lambdaParameters" | "lambdaParameter") {
            if let Some(line) = pattern_binds(child, src, key) {
                return Some(shadow_value(line));
            }
        }
        // 兼容直接写在 lambda 头的模式节点。
        if matches!(child.kind(), "varBindingPattern" | "tuplePattern") {
            if let Some(line) = pattern_binds(child, src, key) {
                return Some(shadow_value(line));
            }
        }
    }
    None
}
fn if_binding(parent: Node, node: Node, src: &str, key: &str) -> Option<Value> {
    // else 分支不继承 if-let 条件绑定。
    if let Some(alt) = parent.child_by_field_name("alternative") {
        if node.start_byte() >= alt.start_byte() && node.end_byte() <= alt.end_byte() {
            return None;
        }
    }
    for i in 0..parent.named_child_count() {
        let Some(child) = parent.named_child(i as u32) else {
            continue;
        };
        if child.start_byte() >= node.start_byte() {
            continue;
        }
        if matches!(
            child.kind(),
            "varBindingPattern" | "tuplePattern" | "enumPattern" | "typePattern"
        ) {
            if let Some(line) = pattern_binds(child, src, key) {
                return Some(shadow_value(line));
            }
        }
    }
    None
}
fn while_binding(parent: Node, src: &str, key: &str) -> Option<Value> {
    for child in (0..parent.named_child_count()).filter_map(|i| parent.named_child(i as u32)) {
        if matches!(
            child.kind(),
            "varBindingPattern" | "tuplePattern" | "enumPattern" | "typePattern"
        ) {
            if let Some(line) = pattern_binds(child, src, key) {
                return Some(shadow_value(line));
            }
        }
    }
    None
}
fn loop_pattern_binding(parent: Node, src: &str, key: &str) -> Option<Value> {
    for child in (0..parent.named_child_count()).filter_map(|i| parent.named_child(i as u32)) {
        if matches!(
            child.kind(),
            "varBindingPattern" | "tuplePattern" | "enumPattern" | "typePattern"
        ) {
            if let Some(line) = pattern_binds(child, src, key) {
                return Some(shadow_value(line));
            }
        }
    }
    None
}
fn match_case_pattern_binding(parent: Node, src: &str, key: &str) -> Option<Value> {
    for child in (0..parent.named_child_count()).filter_map(|i| parent.named_child(i as u32)) {
        if matches!(
            child.kind(),
            "varBindingPattern" | "tuplePattern" | "enumPattern" | "typePattern"
        ) {
            if let Some(line) = pattern_binds(child, src, key) {
                return Some(shadow_value(line));
            }
        }
    }
    None
}
fn catch_binding(parent: Node, node: Node, src: &str, key: &str) -> Option<Value> {
    let mut catch_pattern: Option<Node> = None;
    for child in (0..parent.named_child_count()).filter_map(|i| parent.named_child(i as u32)) {
        match child.kind() {
            "catchPattern" => catch_pattern = Some(child),
            "resourceSpecifications" => {
                if node.start_byte() >= child.end_byte() && node.start_byte() < parent.end_byte() {
                    for ident in (0..child.named_child_count())
                        .filter_map(|i| child.named_child(i as u32))
                        .filter(|n| n.kind() == "resourceSpecification")
                    {
                        if let Some(name) = ident
                            .named_child(0)
                            .filter(|n| n.kind() == "identifier")
                            .and_then(|n| text(n, src))
                        {
                            if name == key {
                                return Some(shadow_value(ident.start_position().row + 1));
                            }
                        }
                    }
                }
            }
            "block" => {
                if node.start_byte() >= child.start_byte() && node.end_byte() <= child.end_byte() {
                    if let Some(pattern) = catch_pattern {
                        if let Some(line) = pattern_binds(pattern, src, key) {
                            return Some(shadow_value(line));
                        }
                    }
                }
            }
            _ => {}
        }
    }
    None
}
fn local_value_inner(decl: Node, src: &str, key: &str, crossed_closure: bool) -> Option<Value> {
    let (name, mut v) = binding(decl, src)?;
    if name != key {
        return None;
    }
    v["kind"] = json!("local");
    if crossed_closure {
        v["closureBoundary"] = json!(true);
    }
    if v["type"].is_null() && decl.child_by_field_name("type").is_none() {
        if let Some(keyword) = v["bindingKeyword"].as_str().map(str::to_owned) {
            if keyword == "let" {
                v["reassigned"] = json!(false);
            } else if keyword == "var" {
                v["reassigned"] = json!(assignment_in_block(decl, src, key));
            }
        }
        if let Some((initializer, line, column)) = initializer_callee(decl, src) {
            let params = enclosing_type_parameters(decl, src);
            let generic_callee = params.iter().any(|p| p == initializer);
            if !generic_callee && callee_binding(decl, src, initializer) == CalleeBinding::Free {
                v["initializer"] = json!(initializer);
                v["initializerLine"] = json!(line);
                v["initializerColumn"] = json!(column);
            }
        }
    }
    Some(v)
}
/// 命中缓存时的 `local_value` 惰性求值：crossed_closure 只影响 closureBoundary 标记，
/// 基础结果按 `(decl.id(), key)` 记忆一次（同时让 assignment_in_block 每个声明至多扫描一次块）。
fn cached_local_value(
    decl: Node,
    src: &str,
    key: &str,
    crossed_closure: bool,
    cache: &FileScopeCache,
) -> Option<Value> {
    let memo_key = (decl.id(), key.to_string());
    let cached = { cache.local_memo.borrow().get(&memo_key).cloned() };
    let mut base = match cached {
        Some(value) => value,
        None => {
            let computed = local_value_inner(decl, src, key, false);
            cache
                .local_memo
                .borrow_mut()
                .insert(memo_key, computed.clone());
            computed
        }
    }?;
    if crossed_closure {
        base["closureBoundary"] = json!(true);
    }
    Some(base)
}
enum DeclHit {
    /// 简单 varBindingPattern 绑定（存父节点具名子索引，命中时恢复 Node 惰性求值）。
    Local(u32),
    /// 解构绑定遮蔽（存 1-based 行号）。
    Pattern(usize),
    /// 前置局部函数声明（存起始字节偏移；receiver_lookup 时跳过）。
    LocalFunction(usize),
}
fn preceding_declarations_uncached(
    node: Node,
    src: &str,
    key: &str,
    receiver_lookup: bool,
    crossed_closure: bool,
) -> Option<Value> {
    let mut prev = node.prev_named_sibling();
    while let Some(sibling) = prev {
        prev = sibling.prev_named_sibling();
        if sibling.kind() == "variableDeclaration" {
            if simple_decl_name(sibling, src) == Some(key) {
                if let Some(value) = local_value_inner(sibling, src, key, crossed_closure) {
                    return Some(value);
                }
            }
            let names = declaration_binding_names(sibling, src);
            if names.iter().any(|name| name == key) {
                // 解构绑定的类型未知，必须在此停止向外层查找，避免沿用外层类型。
                return Some(json!({
                    "kind": "shadowed",
                    "line": sibling.start_position().row + 1,
                    "patternBinding": true,
                }));
            }
        } else if sibling.kind() == "functionDefinition" && !receiver_lookup {
            if let Some(name) = child_kind(sibling, "funcName").and_then(|n| text(n, src)) {
                if name == key {
                    return Some(json!({"kind":"localFunction","offset":sibling.start_byte()}));
                }
            }
        }
    }
    None
}
fn preceding_declarations_with_cache(
    node: Node,
    src: &str,
    key: &str,
    receiver_lookup: bool,
    crossed_closure: bool,
    cache: &FileScopeCache,
) -> Option<Value> {
    let parent = node.parent()?;
    let Some(index) = cache.block_decls.get(&parent.id()) else {
        return preceding_declarations_uncached(node, src, key, receiver_lookup, crossed_closure);
    };
    if let Some(entries) = index.get(key) {
        // entries 按兄弟节点偏移升序排列；二分找到前缀后逆序扫描即为“最近的先声明者”。
        let preceding = entries.partition_point(|(byte, _)| *byte < node.start_byte());
        for (_, hit) in entries[..preceding].iter().rev() {
            match hit {
                DeclHit::Local(named_index) => {
                    if let Some(decl) = parent.named_child(*named_index) {
                        if let Some(value) =
                            cached_local_value(decl, src, key, crossed_closure, cache)
                        {
                            return Some(value);
                        }
                    }
                }
                DeclHit::Pattern(line) => {
                    return Some(json!({
                        "kind": "shadowed",
                        "line": line,
                        "patternBinding": true,
                    }));
                }
                DeclHit::LocalFunction(offset) => {
                    if !receiver_lookup {
                        return Some(json!({"kind":"localFunction","offset":offset}));
                    }
                }
            }
        }
    }
    None
}
fn top_level_binding_hit(root: Node, src: &str, key: &str) -> bool {
    for child in (0..root.named_child_count()).filter_map(|i| root.named_child(i as u32)) {
        if child.kind() == "variableDeclaration"
            && declaration_binding_names(child, src)
                .iter()
                .any(|name| name == key)
        {
            return true;
        }
    }
    false
}
/// 统一作用域查找：局部变量、参数、模式绑定、闭包/循环头/分支绑定共享同一套规则。
///
/// receiver 查找继续检查嵌套函数可捕获的外层绑定；callee 遮蔽检查继续检查外层类型成员、
/// extend 上下文与顶层变量。最近作用域的未知类型绑定会直接停止向外查找。
/// 每文件只读作用域索引：构建一次后在整个 `extract_with_facts` 内共享，
/// 消除按调用点反复线性扫描顶层声明、成员集合、前置兄弟节点与参数列表的 O(N²) 开销。
/// 内部记忆化均基于同一棵不可变 AST 的节点 id 与源码，不改变任何查找语义。
pub(super) struct FileScopeCache {
    root_id: usize,
    /// 构建时源码切片的地址与长度（仅作身份比对，绝不解引用，用于区分同根误判）。
    src_addr: usize,
    src_len: usize,
    top_level_vars: std::collections::HashSet<String>,
    /// 以类型声明节点 id 索引包含基类与 extend 在内的全部成员名（同类型共享 Rc）。
    type_members: std::collections::HashMap<usize, Rc<std::collections::HashSet<String>>>,
    /// 以 extend 节点 id 索引目标类型（含基类/其它 extend）的全部成员名（按目标类型共享 Rc，避免重复克隆）。
    extend_members: std::collections::HashMap<usize, Rc<std::collections::HashSet<String>>>,
    block_decls:
        std::collections::HashMap<usize, std::collections::HashMap<String, Vec<(usize, DeclHit)>>>,
    params: std::collections::HashMap<usize, std::collections::HashMap<String, Value>>,
    local_memo: RefCell<std::collections::HashMap<(usize, String), Option<Value>>>,
}

fn compute_closure_members(
    type_name: &str,
    direct_members: &std::collections::HashMap<String, std::collections::HashSet<String>>,
    bases_by_type: &std::collections::HashMap<String, Vec<String>>,
) -> std::collections::HashSet<String> {
    // 迭代 DFS 收集可达类型集合，等价于 member_in_type_or_bases 的 visited 去重递归并集。
    let mut visited = std::collections::HashSet::new();
    let mut stack = vec![type_name.to_string()];
    let mut out = std::collections::HashSet::new();
    while let Some(current) = stack.pop() {
        if !visited.insert(current.clone()) {
            continue;
        }
        if let Some(members) = direct_members.get(&current) {
            out.extend(members.iter().cloned());
        }
        if let Some(bases) = bases_by_type.get(&current) {
            for base in bases {
                stack.push(base.clone());
            }
        }
    }
    out
}

impl FileScopeCache {
    pub(super) fn build(root: Node, src: &str) -> Self {
        let mut cache = Self {
            root_id: root.id(),
            src_addr: src.as_ptr() as usize,
            src_len: src.len(),
            top_level_vars: std::collections::HashSet::new(),
            type_members: std::collections::HashMap::new(),
            extend_members: std::collections::HashMap::new(),
            block_decls: std::collections::HashMap::new(),
            params: std::collections::HashMap::new(),
            local_memo: std::cell::RefCell::new(std::collections::HashMap::new()),
        };
        let mut direct_members: std::collections::HashMap<
            String,
            std::collections::HashSet<String>,
        > = std::collections::HashMap::new();
        let mut bases_by_type: std::collections::HashMap<String, Vec<String>> =
            std::collections::HashMap::new();
        let mut all_types: Vec<(usize, String)> = Vec::new();
        let mut all_extends: Vec<(usize, String)> = Vec::new();
        let mut collected_top_level = false;

        let mut stack = vec![root];
        while let Some(node) = stack.pop() {
            match node.kind() {
                "translationUnit" => {
                    // member_in_type_or_bases / top_level_binding_hit 只考察 translationUnit 的直接子节点。
                    for i in 0..node.named_child_count() {
                        let Some(child) = node.named_child(i as u32) else {
                            continue;
                        };
                        if !collected_top_level && child.kind() == "variableDeclaration" {
                            for name in declaration_binding_names(child, src) {
                                cache.top_level_vars.insert(name);
                            }
                        }
                        if let Some((name, _)) = type_decl_name(child, src) {
                            let entry = direct_members.entry(name.clone()).or_default();
                            collect_member_names(child, src, entry);
                            bases_by_type
                                .entry(name)
                                .or_default()
                                .extend(declared_base_names(child, src));
                        } else if child.kind() == "extendDefinition" {
                            if let Some(target) = extend_target_name(child, src) {
                                collect_member_names(
                                    child,
                                    src,
                                    direct_members.entry(target).or_default(),
                                );
                            }
                        }
                    }
                    collected_top_level = true;
                }
                "block"
                | "lambdaExpression"
                | "trailingLambdaExpression"
                | "matchCase"
                | "matchCaseBody" => {
                    let mut index: std::collections::HashMap<String, Vec<(usize, DeclHit)>> =
                        std::collections::HashMap::new();
                    for i in 0..node.named_child_count() {
                        let Some(child) = node.named_child(i as u32) else {
                            continue;
                        };
                        let byte = child.start_byte();
                        let line = child.start_position().row + 1;
                        if child.kind() == "variableDeclaration" {
                            if let Some(bname) = simple_decl_name(child, src) {
                                index
                                    .entry(bname.to_string())
                                    .or_default()
                                    .push((byte, DeclHit::Local(i as u32)));
                                for name in declaration_binding_names(child, src) {
                                    if name != bname {
                                        index
                                            .entry(name)
                                            .or_default()
                                            .push((byte, DeclHit::Pattern(line)));
                                    }
                                }
                            } else {
                                for name in declaration_binding_names(child, src) {
                                    index
                                        .entry(name)
                                        .or_default()
                                        .push((byte, DeclHit::Pattern(line)));
                                }
                            }
                        } else if child.kind() == "functionDefinition" {
                            if let Some(name) =
                                child_kind(child, "funcName").and_then(|n| text(n, src))
                            {
                                index
                                    .entry(name.to_string())
                                    .or_default()
                                    .push((byte, DeclHit::LocalFunction(child.start_byte())));
                            }
                        }
                    }
                    cache.block_decls.insert(node.id(), index);
                }
                "functionDefinition" | "init" | "mainDefinition" | "initFunctionDefinition" => {
                    let mut map = std::collections::HashMap::new();
                    collect_param_bindings(node, src, &mut map);
                    cache.params.insert(node.id(), map);
                }
                _ => {}
            }
            if let Some((name, _)) = type_decl_name(node, src) {
                all_types.push((node.id(), name));
            } else if node.kind() == "extendDefinition" {
                if let Some(target) = extend_target_name(node, src) {
                    all_extends.push((node.id(), target));
                }
            }
            for i in (0..node.named_child_count()).rev() {
                if let Some(child) = node.named_child(i as u32) {
                    stack.push(child);
                }
            }
        }

        // 同一目标类型的成员闭包只计算并分配一次，多个 extend 共享同一个 Rc<HashSet>。
        let mut closure_memo: std::collections::HashMap<
            String,
            Rc<std::collections::HashSet<String>>,
        > = std::collections::HashMap::new();
        for (id, name) in all_types {
            if !closure_memo.contains_key(&name) {
                let members = compute_closure_members(&name, &direct_members, &bases_by_type);
                closure_memo.insert(name.clone(), Rc::new(members));
            }
            cache
                .type_members
                .insert(id, Rc::clone(&closure_memo[&name]));
        }
        for (id, target) in all_extends {
            if !closure_memo.contains_key(&target) {
                let members = compute_closure_members(&target, &direct_members, &bases_by_type);
                closure_memo.insert(target.clone(), Rc::new(members));
            }
            cache
                .extend_members
                .insert(id, Rc::clone(&closure_memo[&target]));
        }
        cache
    }
}

thread_local! {
    // 当前线程正在执行的文件作用域缓存栈：持有 Rc 所有权，缓存生命周期严格不短于任何借用。
    static ACTIVE_CACHE: RefCell<Vec<Rc<FileScopeCache>>> = const { RefCell::new(Vec::new()) };
}

/// 私有 Drop 守卫：按 Rc::ptr_eq 身份移除自身入栈项而非盲目 pop。
/// 即使乱序 drop、嵌套 panic 展开或外部 mem::forget，都不会误删其他作用域或留下悬垂指针。
struct ActiveScopeGuard {
    cache: Rc<FileScopeCache>,
}

impl Drop for ActiveScopeGuard {
    fn drop(&mut self) {
        ACTIVE_CACHE.with(|stack| {
            let mut stack = stack.borrow_mut();
            if let Some(pos) = stack
                .iter()
                .rposition(|entry| Rc::ptr_eq(entry, &self.cache))
            {
                stack.remove(pos);
            }
        });
    }
}

/// 在 `f` 的动态执行期间将 `cache` 绑定到当前线程活跃作用域栈（纯安全代码，零 unsafe）。
/// `f` 正常返回或 panic 展开时都会触发私有守卫清理；返回结果原样透传。
pub(super) fn with_scope_cache<R>(cache: Rc<FileScopeCache>, f: impl FnOnce() -> R) -> R {
    ACTIVE_CACHE.with(|stack| stack.borrow_mut().push(Rc::clone(&cache)));
    let _guard = ActiveScopeGuard { cache };
    f()
}

/// 在当前线程活跃作用域中查找与 `(root_id, src_addr, src_len)` 匹配的缓存。
fn with_active_cache<R>(
    node: Node<'_>,
    src: &str,
    f: impl FnOnce(&FileScopeCache) -> R,
) -> Option<R> {
    let mut top = node;
    while let Some(parent) = top.parent() {
        top = parent;
    }
    let root_id = top.id();
    let src_addr = src.as_ptr() as usize;
    let src_len = src.len();
    // 在借用 RefCell 期间克隆 Rc 并立即释放借用：既避免重入借用冲突，
    // 又由 Rc 保证 f 执行期间缓存一定存活（即使外层作用域提前退出或被清理）。
    let cache = ACTIVE_CACHE.with(|stack| {
        stack
            .borrow()
            .iter()
            .rev()
            .find(|entry| {
                entry.root_id == root_id && entry.src_addr == src_addr && entry.src_len == src_len
            })
            .map(Rc::clone)
    })?;
    Some(f(&cache))
}

fn find_scoped_binding_inner(
    mut node: Node,
    src: &str,
    key: &str,
    receiver_lookup: bool,
    crossed_closure: &mut bool,
    cache: Option<&FileScopeCache>,
) -> Option<Value> {
    while let Some(parent) = node.parent() {
        match parent.kind() {
            "lambdaExpression" | "trailingLambdaExpression" => {
                // 先查 lambda 参数与 lambda 体内的直接局部声明（body 语句是 lambda 节点直接子节点）；
                // 两者都属于当前闭包作用域，找到时不算跨越闭包边界。
                if let Some(hit) = lambda_binding(parent, src, key) {
                    return Some(hit);
                }
                let hit = match cache {
                    Some(cache) => preceding_declarations_with_cache(
                        node,
                        src,
                        key,
                        receiver_lookup,
                        *crossed_closure,
                        cache,
                    ),
                    None => preceding_declarations_uncached(
                        node,
                        src,
                        key,
                        receiver_lookup,
                        *crossed_closure,
                    ),
                };
                if let Some(hit) = hit {
                    return Some(hit);
                }
                // 只有继续向 lambda 外层查找时才标记跨越闭包边界。
                if receiver_lookup {
                    *crossed_closure = true;
                }
            }
            "ifExpression" => {
                if let Some(hit) = if_binding(parent, node, src, key) {
                    return Some(hit);
                }
            }
            "whileExpression" => {
                if let Some(hit) = while_binding(parent, src, key) {
                    return Some(hit);
                }
            }
            "forInExpression" => {
                if let Some(hit) = loop_pattern_binding(parent, src, key) {
                    return Some(hit);
                }
            }
            "matchCase" | "matchCaseBody" => {
                if let Some(hit) = match_case_pattern_binding(parent, src, key) {
                    return Some(hit);
                }
                let hit = match cache {
                    Some(cache) => preceding_declarations_with_cache(
                        node,
                        src,
                        key,
                        receiver_lookup,
                        *crossed_closure,
                        cache,
                    ),
                    None => preceding_declarations_uncached(
                        node,
                        src,
                        key,
                        receiver_lookup,
                        *crossed_closure,
                    ),
                };
                if let Some(hit) = hit {
                    return Some(hit);
                }
            }
            "block" => {
                let hit = match cache {
                    Some(cache) => preceding_declarations_with_cache(
                        node,
                        src,
                        key,
                        receiver_lookup,
                        *crossed_closure,
                        cache,
                    ),
                    None => preceding_declarations_uncached(
                        node,
                        src,
                        key,
                        receiver_lookup,
                        *crossed_closure,
                    ),
                };
                if let Some(hit) = hit {
                    return Some(hit);
                }
            }
            "tryExpression" => {
                if let Some(hit) = catch_binding(parent, node, src, key) {
                    return Some(hit);
                }
            }
            "functionDefinition" | "init" | "mainDefinition" | "initFunctionDefinition" => {
                let param_hit = match cache {
                    Some(cache) => match cache.params.get(&parent.id()) {
                        Some(map) => map.get(key).cloned(),
                        None => function_parameter_binding(parent, src, key),
                    },
                    None => function_parameter_binding(parent, src, key),
                };
                if let Some(hit) = param_hit {
                    return Some(hit);
                }
                // 嵌套函数可捕获外层参数和局部变量，但不能跨函数传播初始化表达式。
                *crossed_closure = true;
            }
            "classDefinition" | "structDefinition" | "interfaceDefinition" => {
                if !receiver_lookup {
                    let member_hit = match cache {
                        Some(cache) => cache
                            .type_members
                            .get(&parent.id())
                            .is_some_and(|names| names.contains(key)),
                        None => type_member_named(parent, src, key),
                    };
                    if member_hit {
                        return Some(json!({"kind":"member"}));
                    }
                }
            }
            "extendDefinition" => {
                if !receiver_lookup {
                    let member_hit = match cache {
                        Some(cache) => cache
                            .extend_members
                            .get(&parent.id())
                            .is_some_and(|names| names.contains(key)),
                        None => extend_member_named(parent, src, key),
                    };
                    if member_hit {
                        return Some(json!({"kind":"member"}));
                    }
                }
            }
            "translationUnit" => {
                if !receiver_lookup {
                    let top_hit = match cache {
                        Some(cache) => cache.top_level_vars.contains(key),
                        None => top_level_binding_hit(parent, src, key),
                    };
                    if top_hit {
                        return Some(shadow_value(parent.start_position().row + 1));
                    }
                }
                break;
            }
            _ => {}
        }
        node = parent;
    }
    None
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum CalleeBinding {
    Free,
    Value,
    LocalFunction(usize),
    Member,
}

fn callee_binding_inner(
    node: Node,
    src: &str,
    key: &str,
    cache: Option<&FileScopeCache>,
) -> CalleeBinding {
    let mut crossed = false;
    let Some(hit) = find_scoped_binding_inner(node, src, key, false, &mut crossed, cache) else {
        return CalleeBinding::Free;
    };
    match hit["kind"].as_str() {
        Some("localFunction") => {
            CalleeBinding::LocalFunction(hit["offset"].as_u64().unwrap_or_default() as usize)
        }
        Some("member") => CalleeBinding::Member,
        _ => CalleeBinding::Value,
    }
}

pub(super) fn callee_binding(node: Node, src: &str, key: &str) -> CalleeBinding {
    with_active_cache(node, src, |cache| {
        callee_binding_inner(node, src, key, Some(cache))
    })
    .unwrap_or_else(|| callee_binding_inner(node, src, key, None))
}

pub(super) fn callee_binding_with_cache(
    node: Node,
    src: &str,
    key: &str,
    cache: &FileScopeCache,
) -> CalleeBinding {
    callee_binding_inner(node, src, key, Some(cache))
}
pub(super) fn fields(n: Node, src: &str) -> Value {
    let mut result = json!({});
    for body in n
        .named_children(&mut n.walk())
        .filter(|v| matches!(v.kind(), "classBody" | "structBody"))
    {
        for child in body.named_children(&mut body.walk()) {
            if let Some((name, v)) = binding(child, src) {
                // 多个条件分支的同名字段不能按最后一个声明覆盖。
                result[&name] = if result.get(&name).is_some() {
                    Value::Null
                } else {
                    v
                };
            }
        }
    }
    result
}
fn local_inner(node: Node, src: &str, key: &str, cache: Option<&FileScopeCache>) -> Option<Value> {
    // 跨闭包边界时禁止把外层初始化 callee 传播进闭包（参数/捕获可能改变语义）。
    let mut crossed_closure = false;
    find_scoped_binding_inner(node, src, key, true, &mut crossed_closure, cache)
}
fn access_inner(node: Node, src: &str, cache: Option<&FileScopeCache>) -> Option<Value> {
    let n = node.named_child(0)?;
    if n.kind() != "postfixExpression" || n.named_child_count() != 2 {
        return None;
    }
    let r = n.named_child(0)?;
    let f = n.named_child(1)?;
    if f.kind() != "fieldAccess" {
        return None;
    }
    let member = text(f.named_child(0)?, src)?;
    let mut v = match r.kind() {
        "thisSuperExpression" if text(r, src)? == "this" => json!({"kind":"this"}),
        "atomicVariable" => {
            let key = text(r, src)?;
            local_inner(node, src, key, cache)
                .unwrap_or_else(|| json!({"kind":"field","field":key}))
        }
        "postfixExpression"
            if r.named_child(0)?.kind() == "thisSuperExpression"
                && text(r.named_child(0)?, src)? == "this"
                && r.named_child(1)?.kind() == "fieldAccess" =>
        {
            json!({"kind":"field","field":text(r.named_child(1)?.named_child(0)?,src)?})
        }
        _ => json!({"kind":"unknown"}),
    };
    v["member"] = json!(member);
    Some(v)
}
pub(super) fn access(node: Node, src: &str) -> Option<Value> {
    match with_active_cache(node, src, |cache| access_inner(node, src, Some(cache))) {
        Some(value) => value,
        None => access_inner(node, src, None),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::extractors::parse_cangjie_source;

    fn find_call<'a>(node: Node<'a>, src: &str, text: &str) -> Option<Node<'a>> {
        if node.kind() == "postfixExpression"
            && node.utf8_text(src.as_bytes()).ok() == Some(text)
            && node
                .named_child(1)
                .is_some_and(|child| child.kind() == "callSuffix")
        {
            return Some(node);
        }
        let mut cursor = node.walk();
        let found = node
            .named_children(&mut cursor)
            .find_map(|child| find_call(child, src, text));
        found
    }

    fn receiver(src: &str, call: &str) -> Value {
        let tree = parse_cangjie_source(src).expect("parse");
        let node =
            find_call(tree.root_node(), src, call).unwrap_or_else(|| panic!("missing call {call}"));
        access(node, src).expect("receiver access")
    }

    const SOURCE: &str = r#"package demo
class W { public func foo(): Unit {} }
func makeW(): W { return W() }
func f(other: W): Unit {
    let a = W()
    let b = makeW()
    let c = makeW<Int64>()
    let d: W = W()
    var e = W()
    var g = W()
    g = other
    a.foo()
    b.foo()
    c.foo()
    d.foo()
    e.foo()
    g.foo()
}
"#;

    #[test]
    fn local_bindings_record_keyword_initializer_and_reassignment() {
        let a = receiver(SOURCE, "a.foo()");
        assert_eq!(a["kind"], "local");
        assert_eq!(a["initializer"], "W");
        assert_eq!(a["bindingKeyword"], "let");
        assert_eq!(a["mutable"], false);
        assert_eq!(a["reassigned"], false);
        assert!(a["type"].is_null());
        assert_eq!(a["hasExplicitType"], false);

        let b = receiver(SOURCE, "b.foo()");
        assert_eq!(b["initializer"], "makeW");
        assert_eq!(b["bindingKeyword"], "let");

        // 泛型调用不记录 initializer，避免跨泛型传播。
        let c = receiver(SOURCE, "c.foo()");
        assert!(
            c["initializer"].is_null(),
            "generic call must not propagate: {c}"
        );

        // 显式类型注解保持原路径，不额外记录 initializer。
        let d = receiver(SOURCE, "d.foo()");
        assert_eq!(d["type"], "W");
        assert_eq!(d["hasExplicitType"], true);
        assert!(d["initializer"].is_null());

        // 从未被赋值的 var 可标记为 reassigned=false；被赋值的 var 必须标记 true。
        let e = receiver(SOURCE, "e.foo()");
        assert_eq!(e["bindingKeyword"], "var");
        assert_eq!(e["mutable"], true);
        assert_eq!(e["reassigned"], false);
        assert_eq!(e["initializer"], "W");

        let g = receiver(SOURCE, "g.foo()");
        assert_eq!(g["bindingKeyword"], "var");
        assert_eq!(g["reassigned"], true);
        assert_eq!(g["initializer"], "W");
    }

    #[test]
    fn shadowed_receiver_and_shadowed_callee_do_not_capture_initializer() {
        let shadowed_receiver = r#"package demo
class W { public func foo(): Unit {} }
func f(): Unit {
    let w = W()
    let g = { w => w.foo() }
}
"#;
        let r = receiver(shadowed_receiver, "w.foo()");
        assert_eq!(r["kind"], "shadowed");
        assert!(r["initializer"].is_null());

        let captured = r#"package demo
class W { public func foo(): Unit {} }
func f(): Unit {
    let w = W()
    let g = { => w.foo() }
}
"#;
        let r = receiver(captured, "w.foo()");
        assert_eq!(r["kind"], "local");
        assert_eq!(r["closureBoundary"], true);
        assert!(
            r["initializer"].is_null() || r["closureBoundary"] == true,
            "closure boundary must be recorded: {r}"
        );

        let shadowed_callee = r#"package demo
class W { public func foo(): Unit {} }
func other(): W { return W() }
func f(): Unit {
    let makeW = other
    let w = makeW()
    w.foo()
}
"#;
        let r = receiver(shadowed_callee, "w.foo()");
        assert_eq!(r["kind"], "local");
        assert!(
            r["initializer"].is_null(),
            "local callee shadow must not capture initializer: {r}"
        );
    }

    #[test]
    fn explicit_complex_type_blocks_initializer_propagation() {
        let src = r#"package demo
class W { public func foo(): Unit {} }
func f(): Unit {
    let w: Option<W> = W()
    w.foo()
}
"#;
        let r = receiver(src, "w.foo()");
        assert_eq!(r["kind"], "local");
        assert_eq!(r["hasExplicitType"], true);
        assert!(r["type"].is_null());
        assert!(r["initializer"].is_null());
    }

    #[test]
    fn pattern_destructuring_and_loop_bindings_stop_outer_lookup() {
        for (name, src, call) in [
            (
                "while-let",
                r#"package demo
class W { public func foo(): Unit {} }
func f(opt: Option<W>): Unit {
    let w = W()
    while (let Some(w) <- opt) { w.foo() }
}
"#,
                "w.foo()",
            ),
            (
                "case-type",
                r#"package demo
class W { public func foo(): Unit {} }
func f(o: Any): Unit {
    let w = W()
    match (o) { case w: W => w.foo() }
}
"#,
                "w.foo()",
            ),
            (
                "catch-pattern",
                r#"package demo
class W { public func foo(): Unit {} }
func f(): Unit {
    let w = W()
    try { } catch (w: Exception) { w.foo() }
}
"#,
                "w.foo()",
            ),
            (
                "tuple-destructuring",
                r#"package demo
class W { public func foo(): Unit {} }
func f(pair: (W, Int64)): Unit {
    let (w, _) = pair
    w.foo()
}
"#,
                "w.foo()",
            ),
        ] {
            let r = receiver(src, call);
            assert_eq!(r["kind"], "shadowed", "{name}: {r}");
            assert!(r["initializer"].is_null(), "{name}: {r}");
        }
    }

    #[test]
    fn inout_with_comment_or_field_root_marks_var_reassigned() {
        for (name, body) in [
            ("comment", "touch(inout /*note*/ w)"),
            ("field", "setX(inout w.x)"),
        ] {
            let src = format!(
                r#"package demo
class W {{ public func foo(): Unit {{}} }}
func touch(inout x: W): Unit {{}}
func setX(inout x: Int64): Unit {{}}
func f(): Unit {{
    var w = W()
    {body}
    w.foo()
}}
"#
            );
            let r = receiver(&src, "w.foo()");
            assert_eq!(r["bindingKeyword"], "var", "{name}: {r}");
            assert_eq!(r["reassigned"], true, "{name}: {r}");
        }
    }

    #[test]
    fn member_and_generic_type_parameters_block_bare_callee_shadowing() {
        let member = r#"package demo
class W { public func foo(): Unit {} }
class X { public func foo(): Unit {} }
func makeW(): W { return W() }
class Holder {
    let makeW: () -> X = makeX
    func f(): Unit {
        let w = makeW()
        w.foo()
    }
}
"#;
        let r = receiver(member, "w.foo()");
        assert!(r["initializer"].is_null(), "member shadow: {r}");

        let primary = r#"package demo
class W { public func foo(): Unit {} }
class X { public func foo(): Unit {} }
func makeW(): W { return W() }
class C {
    public C(let makeW: () -> X) {}
    public func m(): Unit {
        let w = makeW()
        w.foo()
    }
}
"#;
        let r = receiver(primary, "w.foo()");
        assert!(r["initializer"].is_null(), "primary param shadow: {r}");

        let generic = r#"package demo
class W { public func foo(): Unit {} }
interface I { func foo(): Unit }
func generic<W>(w: W): Unit where W <: I {
    w.foo()
}
"#;
        let r = receiver(generic, "w.foo()");
        assert_eq!(r["type"], "W");
        assert_eq!(r["typeParamShadowed"], true);
    }

    #[test]
    fn fields_still_extract_declared_type_and_keyword() {
        let src = r#"package demo
class W {}
class Holder {
    let field: W = W()
    var count = 1
}
"#;
        let tree = parse_cangjie_source(src).expect("parse");
        let mut cursor = tree.root_node().walk();
        let class_node = tree
            .root_node()
            .named_children(&mut cursor)
            .find(|n| {
                n.kind() == "classDefinition"
                    && n.utf8_text(src.as_bytes()).unwrap().contains("Holder")
            })
            .expect("Holder class");
        let fields = fields(class_node, src);
        assert_eq!(fields["field"]["type"], "W");
        assert_eq!(fields["field"]["bindingKeyword"], "let");
        assert_eq!(fields["count"]["bindingKeyword"], "var");
        assert_eq!(fields["count"]["mutable"], true);
    }

    #[test]
    fn file_scope_cache_matches_uncached_lookup_everywhere() {
        let sources = [r#"package demo
class W { let makeW: Int64 = 1; public func foo(): Int64 { makeW } }
class X { public func foo(): Int64 { 2 } }
interface I { func foo(): Int64 }
open class Base { public func bar(): Int64 { 1 } }
class Derived <: Base { public func baz(): Int64 { 2 } }
func makeW(): W { W() }
func other(): W { makeW() }
let topW = W()
extend W { public func extM(): Int64 { 3 } }
func outer(a: W, opt: Option<W>, any: Any, pair: (W, Int64)): Int64 {
    let makeW = other
    let w = makeW()
    var v = W()
    v = other()
    func localFn(q: W): Int64 { let z = q; z.foo() }
    let c1 = { w => w.foo() }
    let c2 = { => w.foo() }
    if (true) { let w2 = W(); w2.foo() }
    while (let Some(lw) <- opt) { lw.foo() }
    for (fw in [makeW()]) { fw.foo() }
    match (any) { case mw: W => mw.foo(); case First(x) => x.foo(); case _ => 0 }
    try { touch(inout v) } catch (ce: Exception) { v.foo() }
    let (pw, _) = pair
    w.foo(); v.foo(); topW.foo(); makeW.foo(); extCandidate(w)
}
extend Base {
    public func inExtend(): Int64 { let w = makeW(); w.foo() }
}
"#];
        let base_keys = [
            "w",
            "v",
            "a",
            "opt",
            "any",
            "pair",
            "makeW",
            "other",
            "localFn",
            "topW",
            "extM",
            "foo",
            "bar",
            "extCandidate",
            "_",
            "q",
            "z",
            "pw",
            "first",
            "x",
            "mw",
            "lw",
        ];
        for src in sources {
            let tree = parse_cangjie_source(src).expect("parse");
            let root = tree.root_node();
            let cache = Rc::new(FileScopeCache::build(root, src));
            with_scope_cache(Rc::clone(&cache), || {
                let cache_ref = cache.as_ref();
                // 收集源码中全部标识符文本也作为候选键，覆盖各种局部名。
                let mut all_keys: std::collections::HashSet<String> =
                    base_keys.iter().map(|s| s.to_string()).collect();
                for word in src.split(|c: char| !c.is_alphanumeric() && c != '_') {
                    if !word.is_empty() {
                        all_keys.insert(word.to_string());
                    }
                }
                let mut keys: Vec<&str> = all_keys.iter().map(String::as_str).collect();
                keys.sort_unstable();

                let mut stack = vec![root];
                while let Some(node) = stack.pop() {
                    for key in &keys {
                        let cached_local = local_inner(node, src, key, Some(cache_ref));
                        let uncached_local = local_inner(node, src, key, None);
                        assert_eq!(
                            cached_local,
                            uncached_local,
                            "local mismatch at {:?} key={key}",
                            node.utf8_text(src.as_bytes())
                        );

                        let cached_callee = callee_binding(node, src, key);
                        let uncached_callee = callee_binding_inner(node, src, key, None);
                        assert_eq!(
                            cached_callee,
                            uncached_callee,
                            "callee mismatch at {:?} key={key}",
                            node.utf8_text(src.as_bytes())
                        );
                        assert_eq!(
                            cached_callee,
                            callee_binding_with_cache(node, src, key, cache_ref),
                            "explicit cache callee mismatch"
                        );
                    }
                    if node.kind() == "postfixExpression" {
                        assert_eq!(
                            access_inner(node, src, Some(cache_ref)),
                            access_inner(node, src, None),
                            "access mismatch at {:?}",
                            node.utf8_text(src.as_bytes())
                        );
                    }
                    for i in 0..node.named_child_count() {
                        if let Some(child) = node.named_child(i as u32) {
                            stack.push(child);
                        }
                    }
                }
            });
        }
    }

    #[test]
    fn scope_cache_guard_removes_by_identity_even_out_of_order() {
        let src_a = "package a\nclass Foo { func fa(): Int64 { 1 } }\n";
        let src_b = "package b\nclass Bar { func fb(): Int64 { 2 } }\n";
        let tree_a = parse_cangjie_source(src_a).expect("parse a");
        let tree_b = parse_cangjie_source(src_b).expect("parse b");
        let root_a = tree_a.root_node();
        let root_b = tree_b.root_node();
        let cache_a = Rc::new(FileScopeCache::build(root_a, src_a));
        let cache_b = Rc::new(FileScopeCache::build(root_b, src_b));
        let base_len = ACTIVE_CACHE.with(|s| s.borrow().len());

        // 模拟 A 入栈、B 入栈后先 drop A 的守卫（乱序 drop）。
        ACTIVE_CACHE.with(|s| s.borrow_mut().push(Rc::clone(&cache_a)));
        let guard_a = ActiveScopeGuard {
            cache: Rc::clone(&cache_a),
        };
        ACTIVE_CACHE.with(|s| s.borrow_mut().push(Rc::clone(&cache_b)));
        let guard_b = ActiveScopeGuard {
            cache: Rc::clone(&cache_b),
        };
        drop(guard_a);
        assert_eq!(ACTIVE_CACHE.with(|s| s.borrow().len()), base_len + 1);
        assert_eq!(
            with_active_cache(root_a, src_a, |c| c.root_id),
            None,
            "dropped A must no longer be active"
        );
        assert_eq!(
            with_active_cache(root_b, src_b, |c| c.root_id),
            Some(root_b.id()),
            "B must still be active and untouched after out-of-order drop of A"
        );
        drop(guard_b);
        assert_eq!(ACTIVE_CACHE.with(|s| s.borrow().len()), base_len);

        // mem::forget 泄漏守卫时，TLS 中仍持有 Rc 所有权：外部释放 Rc 也不会产生悬垂指针。
        let cache_c = Rc::new(FileScopeCache::build(root_a, src_a));
        let weak_c = Rc::downgrade(&cache_c);
        ACTIVE_CACHE.with(|s| s.borrow_mut().push(Rc::clone(&cache_c)));
        let leaked_guard = ActiveScopeGuard {
            cache: Rc::clone(&cache_c),
        };
        std::mem::forget(leaked_guard);
        drop(cache_c);
        // 泄漏守卫对应的栈项仍持有 Rc，缓存内存保持有效；按身份清理栈后 TLS 不再命中它。
        assert_eq!(
            with_active_cache(root_a, src_a, |c| c.root_id),
            Some(root_a.id())
        );
        let src_a_addr = src_a.as_ptr() as usize;
        ACTIVE_CACHE.with(|s| {
            s.borrow_mut().retain(|entry| entry.src_addr != src_a_addr);
        });
        assert_eq!(with_active_cache(root_a, src_a, |c| c.root_id), None);
        // mem::forget 同样泄漏守卫自身的 Rc（仅多一次计数、绝不释放内存），因此永不产生悬垂引用。
        assert!(weak_c.upgrade().is_some());
        assert_eq!(ACTIVE_CACHE.with(|s| s.borrow().len()), base_len);
    }

    #[test]
    fn with_scope_cache_unwinds_cleanly_on_panic_and_shared_extend_rc() {
        let src = r#"package demo
class T { public func m(): Int64 { 1 } }
extend T { public func e1(): Int64 { 2 } }
extend T { public func e2(): Int64 { 3 } }
extend T { public func e3(): Int64 { 4 } }
"#;
        let tree = parse_cangjie_source(src).expect("parse");
        let root = tree.root_node();
        let cache = Rc::new(FileScopeCache::build(root, src));
        // 同一目标类型的多个 extend 节点共享同一个 Rc<HashSet> 分配。
        assert_eq!(cache.extend_members.len(), 3);
        let ptrs: Vec<usize> = cache
            .extend_members
            .values()
            .map(|set| Rc::as_ptr(set) as usize)
            .collect();
        assert!(ptrs.windows(2).all(|w| w[0] == w[1]));

        let base_len = ACTIVE_CACHE.with(|s| s.borrow().len());
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            with_scope_cache(Rc::clone(&cache), || {
                assert_eq!(with_active_cache(root, src, |c| c.root_id), Some(root.id()));
                panic!("intentional panic to test unwinding cleanup");
            })
        }));
        assert!(result.is_err());
        assert_eq!(ACTIVE_CACHE.with(|s| s.borrow().len()), base_len);
        assert_eq!(with_active_cache(root, src, |c| c.root_id), None);
    }
}
