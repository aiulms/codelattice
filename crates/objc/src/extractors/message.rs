//! Objective-C 消息表达式与 C 直接调用的原始提取。
//!
//! 只收集语法事实（selector / 分段 / receiver 文本与形态 / 位置 / 外层符号），
//! **不做** receiver 类型推断：`receiverKind` 的最终取值由 resolver 结合
//! 项目类表与显式类型声明收窄（见 `crate::resolve`）。
//!
//! 嵌套消息逐条记录：`[[Foo alloc] init]` 产生 `init`（外层）与 `alloc`（内层）
//! 两条记录，内层是外层 receiver 的一部分。

#[cfg(feature = "tree-sitter-objc")]
use std::collections::BTreeMap;

/// receiver 的语法形态（resolver 会进一步收窄为 self/super/class/variable/expression）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReceiverProbe {
    /// 字面 `self`。
    SelfReceiver,
    /// 字面 `super`。
    SuperReceiver,
    /// 单个标识符（可能是类名、变量、属性、ivar）。
    Identifier,
    /// 复合表达式（含嵌套消息、调用、字段访问等）。
    Expression,
    /// 无法识别的形态（例如泛型说明符）。
    Unknown,
}

/// 未解析的消息记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjcMessageRaw {
    pub file: String,
    /// 重建后的 selector（`setValue:forKey:` / `doIt`）。
    pub selector: String,
    pub selector_parts: Vec<String>,
    /// receiver 原文（去首尾空白）。
    pub receiver_text: String,
    pub receiver_probe: ReceiverProbe,
    /// 外层容器（类 / protocol / category 扩展的类名）。
    pub container_owner: Option<String>,
    /// 参数个数（message 里 `:` 的个数，等价于实参个数）。
    pub argument_count: usize,
    pub line: usize,
    pub column: usize,
    /// receiver 起始字节（词法作用域遮蔽判定用，不序列化）。
    pub receiver_start_byte: usize,
    /// 外层方法 / C 函数的符号 ID（CALLS 边的 source 端点候选）。
    pub enclosing_symbol_id: Option<String>,
}

/// 未解析的 C 直接调用记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjcCCallRaw {
    pub file: String,
    /// callee 原文。
    pub callee_name: String,
    /// callee 节点种类（`identifier` = 直接调用；其他 = 间接调用）。
    pub callee_node_kind: String,
    /// 实参个数（参数列表里的命名表达式数）。
    pub argument_count: usize,
    pub line: usize,
    pub column: usize,
    pub enclosing_symbol_id: Option<String>,
}

/// feature 关闭时的占位实现。
#[cfg(not(feature = "tree-sitter-objc"))]
pub fn extract_objc_calls(_source: &str, _file: &str) -> (Vec<ObjcMessageRaw>, Vec<ObjcCCallRaw>) {
    (Vec::new(), Vec::new())
}

/// 提取单个文件的消息与 C 调用（feature 开启）。
#[cfg(feature = "tree-sitter-objc")]
pub fn extract_objc_calls(source: &str, file: &str) -> (Vec<ObjcMessageRaw>, Vec<ObjcCCallRaw>) {
    let mut parser = match super::try_init_objc_parser() {
        Some(parser) => parser,
        None => return (Vec::new(), Vec::new()),
    };
    let tree = match parser.parse(source, None) {
        Some(tree) => tree,
        None => return (Vec::new(), Vec::new()),
    };
    let root = tree.root_node();
    let enclosing: BTreeMap<usize, (String, Option<String>)> = BTreeMap::new();
    extract_objc_calls_from_root(&root, source, file, &enclosing)
}

/// 从语法树提取消息与 C 调用。
///
/// `enclosing`：定义节点起始字节 -> (符号 ID, owner)。由调用方用同一次解析的
/// 符号表构建，保证 CALLS 的 source 端点一定已存在。
#[cfg(feature = "tree-sitter-objc")]
pub fn extract_objc_calls_from_root(
    root: &tree_sitter::Node<'_>,
    source: &str,
    file: &str,
    enclosing: &BTreeMap<usize, (String, Option<String>)>,
) -> (Vec<ObjcMessageRaw>, Vec<ObjcCCallRaw>) {
    let mut messages = Vec::new();
    let mut calls = Vec::new();
    let mut stack: Vec<(String, Option<String>)> = Vec::new();
    walk_calls(
        root,
        source,
        file,
        enclosing,
        &mut stack,
        &mut messages,
        &mut calls,
    );
    (messages, calls)
}

#[cfg(feature = "tree-sitter-objc")]
fn walk_calls(
    node: &tree_sitter::Node<'_>,
    source: &str,
    file: &str,
    enclosing: &BTreeMap<usize, (String, Option<String>)>,
    stack: &mut Vec<(String, Option<String>)>,
    messages: &mut Vec<ObjcMessageRaw>,
    calls: &mut Vec<ObjcCCallRaw>,
) {
    // 进入方法/函数定义：压入外层符号（CALLS 的 source 端点）。
    let pushed = match node.kind() {
        "method_definition" | "function_definition" => match enclosing.get(&node.start_byte()) {
            Some(entry) => {
                stack.push(entry.clone());
                true
            }
            None => false,
        },
        _ => false,
    };

    match node.kind() {
        "message_expression" => {
            if let Some(message) = build_message(node, source, file, stack) {
                messages.push(message);
            }
        }
        "call_expression" => {
            // `#import MACRO(...)` 的 path 也可能是 call_expression：跳过，避免误报 C 调用。
            let is_import_path = node
                .parent()
                .map(|parent| parent.kind() == "preproc_include")
                .unwrap_or(false);
            if !is_import_path {
                if let Some(call) = build_c_call(node, source, file, stack) {
                    calls.push(call);
                }
            }
        }
        _ => {}
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        walk_calls(&child, source, file, enclosing, stack, messages, calls);
    }

    if pushed {
        stack.pop();
    }
}

#[cfg(feature = "tree-sitter-objc")]
fn build_message(
    node: &tree_sitter::Node<'_>,
    source: &str,
    file: &str,
    stack: &[(String, Option<String>)],
) -> Option<ObjcMessageRaw> {
    let receiver = node.child_by_field_name("receiver")?;
    let receiver_text = source[receiver.byte_range()].trim().to_string();
    let receiver_probe = match receiver.kind() {
        "identifier" => match receiver_text.as_str() {
            "self" => ReceiverProbe::SelfReceiver,
            "super" => ReceiverProbe::SuperReceiver,
            _ => ReceiverProbe::Identifier,
        },
        "message_expression"
        | "call_expression"
        | "field_expression"
        | "subscript_expression"
        | "parenthesized_expression"
        | "cast_expression"
        | "conditional_expression"
        | "array_literal"
        | "dictionary_literal" => ReceiverProbe::Expression,
        _ => ReceiverProbe::Unknown,
    };

    // selector 重建：`method` field 是分段标识符，紧随其后的 `:` 数量是实参个数。
    let mut parts: Vec<String> = Vec::new();
    let mut argument_count = 0usize;
    let mut cursor = node.walk();
    for (index, child) in node.children(&mut cursor).enumerate() {
        match child.kind() {
            // 只取 `method` field 的 identifier：receiver 也可能是 identifier，
            // 绝不能把 receiver 当成 selector 分段。
            "identifier" if node.field_name_for_child(index as u32) == Some("method") => {
                let part = source[child.byte_range()].trim();
                if !part.is_empty() {
                    parts.push(part.to_string());
                }
            }
            ":" => argument_count += 1,
            _ => {}
        }
    }
    if parts.is_empty() {
        return None;
    }

    let selector = if argument_count == 0 {
        parts.join(":")
    } else if parts.len() == argument_count {
        parts.iter().map(|part| format!("{part}:")).collect()
    } else {
        // `[obj foo:a :b]` 这类一段多参数的写法：按冒号数补足（selector 原样）。
        let mut selector = String::new();
        for (index, part) in parts.iter().enumerate() {
            selector.push_str(part);
            let colons = if index + 1 == parts.len() {
                argument_count.saturating_sub(parts.len() - 1)
            } else {
                1
            };
            selector.push_str(&":".repeat(colons.max(1)));
        }
        selector
    };

    let (enclosing_symbol_id, container_owner) = match stack.last() {
        Some((id, owner)) => (Some(id.clone()), owner.clone()),
        None => (None, None),
    };

    Some(ObjcMessageRaw {
        file: file.to_string(),
        selector,
        selector_parts: parts,
        receiver_text,
        receiver_probe,
        container_owner,
        argument_count,
        line: node.start_position().row + 1,
        column: node.start_position().column + 1,
        receiver_start_byte: receiver.start_byte(),
        enclosing_symbol_id,
    })
}

#[cfg(feature = "tree-sitter-objc")]
fn build_c_call(
    node: &tree_sitter::Node<'_>,
    source: &str,
    file: &str,
    stack: &[(String, Option<String>)],
) -> Option<ObjcCCallRaw> {
    let function = node.child_by_field_name("function")?;
    let callee_name = source[function.byte_range()].trim().to_string();
    if callee_name.is_empty() {
        return None;
    }
    Some(ObjcCCallRaw {
        file: file.to_string(),
        callee_name,
        callee_node_kind: function.kind().to_string(),
        argument_count: node
            .child_by_field_name("arguments")
            .map(|arguments| arguments.named_child_count())
            .unwrap_or(0),
        line: node.start_position().row + 1,
        column: node.start_position().column + 1,
        enclosing_symbol_id: stack.last().map(|(id, _)| id.clone()),
    })
}
