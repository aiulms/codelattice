use super::*;
use serde_json::{json, Map, Value};
use std::collections::VecDeque;

pub(crate) type Facts = HashMap<String, Map<String, Value>>;
pub(super) struct Evidence<'a> {
    pub(super) project: bool,
    pub(super) package_scope: bool,
    declarations: HashMap<(String, usize, usize), VecDeque<(String, String)>>,
    types: HashMap<(String, usize), VecDeque<String>>,
    local: HashMap<String, Vec<String>>,
    methods: HashMap<String, Vec<String>>,
    facts: &'a mut Facts,
}

// 仅保留声明与外层类型、foreign 块上的原始条件，不计算运行平台。
fn conditions(mut node: tree_sitter::Node, source: &str, fact: &mut Map<String, Value>) {
    let mut tags = Vec::new();
    let mut own = true;
    loop {
        if own
            || TYPE_DECLARATION_KINDS.contains(&node.kind())
            || node.kind() == "foreignDeclaration"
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
        fact.insert("condition".into(), json!(tags.join(" ")));
    }
}

impl<'a> Evidence<'a> {
    pub fn new(file: &Path, root: &Path, symbols: &[CangjieSymbol], facts: &'a mut Facts) -> Self {
        let mut out = Self {
            project: false,
            package_scope: false,
            declarations: HashMap::new(),
            types: HashMap::new(),
            local: HashMap::new(),
            methods: HashMap::new(),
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
            if s.kind == CangjieSymbolKind::Function && s.owner_name.is_some() {
                out.methods
                    .entry(s.name.rsplit('.').next().unwrap().into())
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
            conditions(node, source, self.facts.entry(id.clone()).or_default());
            if !bases.is_empty() {
                self.facts
                    .entry(id)
                    .or_default()
                    .insert("declaredBases".into(), json!(bases));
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
        let expression = node
            .utf8_text(source.as_bytes())
            .unwrap_or_default()
            .split('(')
            .next()
            .unwrap_or("")
            .trim();
        let (reason, candidates) = match name {
            _ if shadowed => ("local_binding_unknown", None),
            Some(n) if self.local.contains_key(n) => ("ambiguous_definition", self.local.get(n)),
            Some(_) => ("no_unique_binding", None),
            None if expression.contains('.') => (
                "receiver_unknown",
                self.methods.get(expression.rsplit('.').next().unwrap()),
            ),
            None => ("unsupported_callee", None),
        };
        // 同文件同名只能作为复核线索，尤其不能据此推断 receiver 或发 CALLS。
        let ids = candidates.map(Vec::as_slice).unwrap_or_default();
        let mut item = json!({"line":node.start_position().row+1,"column":node.start_position().column+1,
            "expression":expression.chars().take(160).collect::<String>(),"reason":reason,
            "candidateIds":&ids[..ids.len().min(12)],"candidateCount":ids.len()});
        if matches!(reason, "no_unique_binding" | "ambiguous_definition")
            && expression.chars().count() <= 160
            && name == Some(expression)
            && node.named_child_count() == 2
            && node
                .named_child(0)
                .is_some_and(|n| n.kind() == "atomicVariable")
        {
            if let Some(args) = node.named_child(1).filter(|n| n.kind() == "callSuffix") {
                // 只数直接子节点，嵌套表达式内的逗号与命名参数冒号不能混入。
                let mut cursor = args.walk();
                let mut count = 0;
                for arg in args.children(&mut cursor) {
                    if arg.kind() == ":" || arg.kind() == "inout" {
                        item["argumentFormUnknown"] = json!(true);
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
