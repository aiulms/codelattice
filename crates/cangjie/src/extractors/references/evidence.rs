use super::*;
use crate::extractors::platform::PlatformCondition;
use serde_json::{json, Map, Value};
use std::collections::VecDeque;

pub(crate) type Facts = HashMap<String, Map<String, Value>>;
pub(super) struct Evidence<'a> {
    pub(super) project: bool,
    pub(super) package_scope: bool,
    declarations: HashMap<(String, usize, usize), VecDeque<(String, String)>>,
    types: HashMap<(String, usize), VecDeque<String>>,
    local: HashMap<String, Vec<String>>,

    facts: &'a mut Facts,
}

// 保留声明、外层类型/extend 与 foreign 块上的原始条件；白名单可求值时同时写入
// platformStatus/platforms，复杂表达式保持 unknown 并保留原文，不猜测平台集合。
fn conditions(mut node: tree_sitter::Node, source: &str, fact: &mut Map<String, Value>) {
    let mut tags = Vec::new();
    let mut own = true;
    loop {
        if own
            || TYPE_DECLARATION_KINDS.contains(&node.kind())
            || matches!(node.kind(), "extendDefinition" | "foreignDeclaration")
        {
            let mut prev = node.prev_named_sibling();
            while let Some(tag) = prev {
                prev = tag.prev_named_sibling();
                if tag.kind().to_lowercase().contains("comment") {
                    continue;
                }
                if !matches!(tag.kind(), "macroExpression" | "annotation") {
                    break;
                }
                let text = tag.utf8_text(source.as_bytes()).unwrap_or_default();
                if own && text == "@C" {
                    fact.insert("abiMarker".into(), json!("@C"));
                }
                if text.starts_with("@When[") && text.ends_with(']') {
                    tags.push(text);
                }
            }
        }
        let Some(parent) = node.parent() else { break };
        node = parent;
        own = false;
    }
    if !tags.is_empty() {
        tags.reverse();
        let raw = tags.join(" ");
        let evaluated = PlatformCondition::evaluate(Some(&raw));
        fact.insert("condition".into(), json!(raw));
        fact.insert("platformStatus".into(), json!(evaluated.status()));
        if let Some(platforms) = evaluated.platforms() {
            fact.insert("platforms".into(), json!(platforms));
        }
    }
}

// 声明修饰符只作为保守判定输入（open/abstract/override/static 等），不推断语义。
fn declared_modifiers(node: tree_sitter::Node, source: &str) -> Vec<String> {
    let mut out = Vec::new();
    for i in 0..node.named_child_count() {
        let Some(child) = node.named_child(i as u32) else {
            continue;
        };
        if child.kind() != "modifiers" {
            continue;
        }
        if let Ok(text) = child.utf8_text(source.as_bytes()) {
            out.extend(text.split_whitespace().map(str::to_string));
        }
    }
    out
}

impl<'a> Evidence<'a> {
    pub fn new(file: &Path, root: &Path, symbols: &[CangjieSymbol], facts: &'a mut Facts) -> Self {
        let mut out = Self {
            project: false,
            package_scope: false,
            declarations: HashMap::new(),
            types: HashMap::new(),
            local: HashMap::new(),

            facts,
        };
        for (s, id, suffix) in crate::graph::symbol_ids(file, root, symbols) {
            if matches!(
                s.kind,
                CangjieSymbolKind::Function | CangjieSymbolKind::Class | CangjieSymbolKind::Struct
            ) {
                out.local
                    .entry(s.name.clone())
                    .or_default()
                    .push(id.clone());
            }
            if matches!(
                s.kind,
                CangjieSymbolKind::Class | CangjieSymbolKind::Struct | CangjieSymbolKind::Interface
            ) {
                out.types
                    .entry((s.name.clone(), s.start_line))
                    .or_default()
                    .push_back(id.clone());
            }
            if let Some(arity) = s.arity {
                out.declarations
                    .entry((s.name.clone(), arity, s.start_line))
                    .or_default()
                    .push_back((id, suffix));
            }
        }
        out
    }
    pub fn record_type(&mut self, node: tree_sitter::Node, source: &str, name: &str) {
        let mut cursor = node.walk();
        let mut line = 0;
        let mut bases = Vec::new();
        for n in node.named_children(&mut cursor) {
            match n.kind() {
                "className" | "structName" | "interfaceName" => line = n.start_position().row + 1,
                "superOrInterface" => {
                    if let Ok(text) = n.utf8_text(source.as_bytes()) {
                        bases.push(text)
                    }
                }
                _ => {}
            }
        }
        // 只记录源码显式列出的父类型，不推断接口满足性或动态分派。
        if let Some(id) = self
            .types
            .get_mut(&(name.to_owned(), line))
            .and_then(VecDeque::pop_front)
        {
            let fact = self.facts.entry(id.clone()).or_default();
            conditions(node, source, fact);
            let modifiers = declared_modifiers(node, source);
            if !modifiers.is_empty() {
                fact.insert("declaredModifiers".into(), json!(modifiers));
            }
            let fields = receiver::fields(node, source);
            if fields.as_object().is_some_and(|m| !m.is_empty()) {
                fact.insert("declaredFields".into(), fields);
            }
            if !bases.is_empty() {
                fact.insert("declaredBases".into(), json!(bases));
            }
        }
    }

    pub fn enter(&mut self, ctx: &mut FuncContext, node: tree_sitter::Node, source: &str) {
        let name = match &ctx.owner_name {
            Some(owner) => format!("{owner}.{}", ctx.func_name),
            None => ctx.func_name.clone(),
        };
        let mut cursor = node.walk();
        let line = node
            .children(&mut cursor)
            .find(|n| matches!(n.kind(), "funcName" | "init" | "main"))
            .unwrap_or(node)
            .start_position()
            .row
            + 1;
        let Some((id, suffix)) = self
            .declarations
            .get_mut(&(name, ctx.arity, line))
            .and_then(VecDeque::pop_front)
        else {
            return;
        };
        let mut cursor = node.walk();
        let mut signature = String::new();
        let mut named = false;
        for n in node.named_children(&mut cursor) {
            if n.kind() == "parameterList" {
                named = n
                    .named_children(&mut n.walk())
                    .any(|p| p.kind() == "namedParameter");
            }
            if matches!(
                n.kind(),
                "parameterList" | "returnType" | "typeParameters" | "genericConstraints"
            ) {
                signature.push_str(n.utf8_text(source.as_bytes()).unwrap_or_default());
            }
        }
        let fact = self.facts.entry(id.clone()).or_default();
        fact.insert("signature".into(), json!(signature));
        if named {
            fact.insert("hasNamedParameters".into(), json!(true));
        }
        if node
            .parent()
            .is_some_and(|n| matches!(n.kind(), "foreignDeclaration" | "foreignBody"))
        {
            fact.insert("abiMarker".into(), json!("foreign"));
        }
        conditions(node, source, fact);
        let modifiers = declared_modifiers(node, source);
        if !modifiers.is_empty() {
            fact.insert("declaredModifiers".into(), json!(modifiers));
        }
        if !(0..node.named_child_count()).any(|i| {
            node.named_child(i as u32)
                .is_some_and(|c| c.kind() == "block")
        }) {
            self.facts
                .entry(id.clone())
                .or_default()
                .insert("declarationOnly".into(), json!(true));
        }
        ctx.id = id;
        ctx.suffix = suffix;
    }
    pub fn gap(
        &mut self,
        ctx: &FuncContext,
        node: tree_sitter::Node,
        source: &str,
        name: Option<&str>,
        shadowed: bool,
    ) {
        if ctx.id.is_empty() {
            return;
        }
        // 取这一层的被调表达式，外层链式调用不能重复登记成内层调用。
        let expression = node
            .named_child(0)
            .and_then(|n| n.utf8_text(source.as_bytes()).ok())
            .unwrap_or_default()
            .trim();
        let recv = receiver::access(node, source);
        let (reason, candidates) = match name {
            _ if shadowed => ("local_binding_unknown", None),
            Some(n) if self.local.contains_key(n) => ("ambiguous_definition", self.local.get(n)),
            Some(_) => ("no_unique_binding", None),
            None if expression.contains('.') => ("receiver_unknown", None),
            None => ("unsupported_callee", None),
        };
        // 同文件同名只能作为复核线索，尤其不能据此推断 receiver 或发 CALLS。
        let ids = candidates.map(Vec::as_slice).unwrap_or_default();
        let mut item = json!({"line":node.start_position().row+1,"column":node.start_position().column+1,
            "expression":expression.chars().take(160).collect::<String>(),"reason":reason,
            "candidateIds":&ids[..ids.len().min(12)],"candidateCount":ids.len()});
        if let Some(r) = &recv {
            // 链式外层调用以实际成员起点定位，避免重复显示内层调用所在列。
            if r["kind"] == "unknown" {
                if let Some(member) = node
                    .named_child(0)
                    .and_then(|n| n.named_child(1))
                    .and_then(|f| f.named_child(0))
                {
                    item["line"] = json!(member.start_position().row + 1);
                    item["column"] = json!(member.start_position().column + 1);
                    item["expression"] = r["member"].clone();
                }
            }
            if r["kind"] == "this" {
                item["thisMember"] = r["member"].clone();
            }
            item["receiver"] = r.clone();
        }
        if (recv.is_some() || expression.chars().count() <= 160)
            && node.named_child_count() == 2
            && ((matches!(reason, "no_unique_binding" | "ambiguous_definition")
                && name == Some(expression)
                && node
                    .named_child(0)
                    .is_some_and(|n| n.kind() == "atomicVariable"))
                || (reason == "receiver_unknown" && recv.is_some()))
        {
            if let Some(args) = node.named_child(1).filter(|n| n.kind() == "callSuffix") {
                // 只数直接子节点，嵌套表达式内的逗号与命名参数冒号不能混入。
                let mut cursor = args.walk();
                let mut count = 0;
                for arg in args.children(&mut cursor) {
                    if arg.kind() == ":" || arg.kind() == "inout" {
                        item["argumentFormUnknown"] = json!(true);
                        item["argumentMatching"] = json!("unknown_named_or_default");
                    }
                    if arg.is_named() && !arg.is_extra() {
                        count += 1;
                    }
                }
                item["argumentCount"] = json!(count);
            }
        }
        self.facts
            .entry(ctx.id.clone())
            .or_default()
            .entry("unresolvedCalls")
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .unwrap()
            .push(item);
    }
}
