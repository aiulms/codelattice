//! 只保存声明写出的简单类型。变量的值、调用返回值、继承和泛型不参与推断。
use serde_json::{json, Value};
use tree_sitter::Node;

fn text<'a>(n: Node, src: &'a str) -> Option<&'a str> {
    n.utf8_text(src.as_bytes()).ok()
}
fn binding(n: Node, src: &str) -> Option<(String, Value)> {
    let name = match n.kind() {
        "parameter" | "namedParameter" => n.child_by_field_name("paraName")?,
        "variableDeclaration" => (0..n.named_child_count())
            .filter_map(|i| n.named_child(i as u32))
            .find(|c| c.kind() == "variableName")?,
        _ => return None,
    };
    let ty = n
        .child_by_field_name("type")
        .filter(|t| t.kind() == "userType" && t.named_child_count() == 1)
        .and_then(|t| text(t, src))
        .filter(|s| s.chars().all(|c| c == '_' || c.is_alphanumeric()));
    Some((
        text(name, src)?.to_string(),
        json!({"type":ty,"line":name.start_position().row+1}),
    ))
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
fn local(mut node: Node, src: &str, key: &str) -> Option<Value> {
    while let Some(parent) = node.parent() {
        // 闭包参数、模式绑定可能遮蔽外层变量。无法证明时不沿用同名字段。
        if matches!(
            parent.kind(),
            "lambdaExpression"
                | "trailingLambdaExpression"
                | "forInExpression"
                | "matchCase"
                | "ifExpression"
        ) {
            for child in parent
                .named_children(&mut parent.walk())
                .take_while(|c| c.start_byte() < node.start_byte())
            {
                if matches!(
                    child.kind(),
                    "lambdaParameters" | "varBindingPattern" | "enumPattern" | "tuplePattern"
                ) {
                    if text(child, src)?
                        .split(|c: char| !c.is_alphanumeric() && c != '_')
                        .any(|s| s == key)
                    {
                        return Some(
                            json!({"kind":"shadowed","line":child.start_position().row+1}),
                        );
                    }
                }
            }
        }
        if parent.kind() == "block" {
            let mut prev = node.prev_named_sibling();
            while let Some(s) = prev {
                if let Some((name, mut v)) = binding(s, src) {
                    if key == name {
                        v["kind"] = json!("local");
                        // 只记录初始化表达式里直接出现的函数拼写，供跳读，不传播返回类型。
                        if v["type"].is_null() {
                            if let Some(init) = s.child_by_field_name("initilizer").filter(|i| {
                                i.kind() == "postfixExpression"
                                    && i.named_child_count() == 2
                                    && i.named_child(1).is_some_and(|c| c.kind() == "callSuffix")
                            }) {
                                if let Some(f) =
                                    init.named_child(0).filter(|n| n.kind() == "atomicVariable")
                                {
                                    v["initializer"] = json!(text(f, src));
                                }
                            }
                        }
                        return Some(v);
                    }
                }
                prev = s.prev_named_sibling();
            }
        }
        if matches!(
            parent.kind(),
            "functionDefinition" | "initFunctionDefinition"
        ) {
            for list in parent
                .named_children(&mut parent.walk())
                .filter(|n| n.kind() == "parameterList")
            {
                for param in list.named_children(&mut list.walk()) {
                    if let Some((name, mut v)) = binding(param, src) {
                        if key == name {
                            v["kind"] = json!("parameter");
                            return Some(v);
                        }
                    }
                }
            }
            break;
        }
        node = parent;
    }
    None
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
