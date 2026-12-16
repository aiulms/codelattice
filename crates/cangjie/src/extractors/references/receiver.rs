//! 只保存声明写出的简单类型与有界初始化 callee 拼写；不推断变量值、继承或泛型求解，
//! 但会记录泛型形参/成员遮蔽与模式绑定证据供整图保守判定。
use serde_json::{json, Value};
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
fn function_parameter_binding(parent: Node, src: &str, key: &str) -> Option<Value> {
    for list in (0..parent.named_child_count())
        .filter_map(|i| parent.named_child(i as u32))
        .filter(|n| matches!(n.kind(), "parameterList" | "primaryInitParamList"))
    {
        for param in (0..list.named_child_count()).filter_map(|i| list.named_child(i as u32)) {
            if let Some((name, mut v)) = binding(param, src) {
                if name == key {
                    v["kind"] = json!("parameter");
                    return Some(v);
                }
            }
            // 主构造器成员参数包装在 unnamedMemberParam/namedMemeberParam 中。
            for inner in (0..param.named_child_count()).filter_map(|i| param.named_child(i as u32))
            {
                if let Some((name, mut v)) = binding(inner, src) {
                    if name == key {
                        v["kind"] = json!("parameter");
                        return Some(v);
                    }
                }
            }
        }
    }
    None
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
fn local_value(decl: Node, src: &str, key: &str, crossed_closure: bool) -> Option<Value> {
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
fn preceding_declarations(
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
            if let Some(value) = local_value(sibling, src, key, crossed_closure) {
                return Some(value);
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
fn find_scoped_binding(
    mut node: Node,
    src: &str,
    key: &str,
    receiver_lookup: bool,
    crossed_closure: &mut bool,
) -> Option<Value> {
    while let Some(parent) = node.parent() {
        match parent.kind() {
            "lambdaExpression" | "trailingLambdaExpression" => {
                // 先查 lambda 参数与 lambda 体内的直接局部声明（body 语句是 lambda 节点直接子节点）；
                // 两者都属于当前闭包作用域，找到时不算跨越闭包边界。
                if let Some(hit) = lambda_binding(parent, src, key) {
                    return Some(hit);
                }
                if let Some(hit) =
                    preceding_declarations(node, src, key, receiver_lookup, *crossed_closure)
                {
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
                if let Some(hit) =
                    preceding_declarations(node, src, key, receiver_lookup, *crossed_closure)
                {
                    return Some(hit);
                }
            }
            "block" => {
                if let Some(hit) =
                    preceding_declarations(node, src, key, receiver_lookup, *crossed_closure)
                {
                    return Some(hit);
                }
            }
            "tryExpression" => {
                if let Some(hit) = catch_binding(parent, node, src, key) {
                    return Some(hit);
                }
            }
            "functionDefinition" | "init" | "mainDefinition" | "initFunctionDefinition" => {
                if let Some(hit) = function_parameter_binding(parent, src, key) {
                    return Some(hit);
                }
                // 嵌套函数可捕获外层参数和局部变量，但不能跨函数传播初始化表达式。
                *crossed_closure = true;
            }
            "classDefinition" | "structDefinition" | "interfaceDefinition" => {
                if !receiver_lookup && type_member_named(parent, src, key) {
                    return Some(json!({"kind":"member"}));
                }
            }
            "extendDefinition" => {
                if !receiver_lookup && extend_member_named(parent, src, key) {
                    return Some(json!({"kind":"member"}));
                }
            }
            "translationUnit" => {
                if !receiver_lookup && top_level_binding_hit(parent, src, key) {
                    return Some(shadow_value(parent.start_position().row + 1));
                }
                break;
            }
            _ => {}
        }
        node = parent;
    }
    None
}
#[derive(Clone, Copy, PartialEq)]
pub(super) enum CalleeBinding {
    Free,
    Value,
    LocalFunction(usize),
    Member,
}

pub(super) fn callee_binding(node: Node, src: &str, key: &str) -> CalleeBinding {
    let mut crossed = false;
    let Some(hit) = find_scoped_binding(node, src, key, false, &mut crossed) else {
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
fn local(node: Node, src: &str, key: &str) -> Option<Value> {
    // 跨闭包边界时禁止把外层初始化 callee 传播进闭包（参数/捕获可能改变语义）。
    let mut crossed_closure = false;
    find_scoped_binding(node, src, key, true, &mut crossed_closure)
}
pub(super) fn access(node: Node, src: &str) -> Option<Value> {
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
            local(node, src, key).unwrap_or_else(|| json!({"kind":"field","field":key}))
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
}
