//! 集成测试共享工具：fixture 定位与查询辅助。
#![allow(dead_code)]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use gitnexus_objc::{
    analyze_objc_project, ObjcAnalysis, ObjcCCall, ObjcDeclarationKind, ObjcMessage, ObjcSymbol,
    ObjcSymbolKind,
};

/// 仓库根 `fixtures/objc/<name>` 的绝对路径。
pub fn fixture(name: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/objc")
        .join(name);
    path.canonicalize()
        .unwrap_or_else(|error| panic!("fixture {} 不存在: {error}", path.display()))
}

/// 分析一个 fixture 项目。
pub fn analyze(name: &str) -> ObjcAnalysis {
    analyze_objc_project(&fixture(name))
        .unwrap_or_else(|error| panic!("fixture {name} 分析失败: {error}"))
}

/// 某文件（相对路径）的符号。
pub fn symbols_in<'a>(analysis: &'a ObjcAnalysis, file: &str) -> &'a [ObjcSymbol] {
    analysis
        .symbols_by_file
        .get(file)
        .map(|symbols| symbols.as_slice())
        .unwrap_or(&[])
}

/// 全部符号。
pub fn all_symbols(analysis: &ObjcAnalysis) -> Vec<&ObjcSymbol> {
    analysis.symbols().collect()
}

/// 按 (owner, kind, name) 过滤符号。
pub fn find<'a>(
    analysis: &'a ObjcAnalysis,
    owner: Option<&str>,
    kind: ObjcSymbolKind,
    name: &str,
) -> Vec<&'a ObjcSymbol> {
    analysis
        .symbols()
        .filter(|symbol| {
            symbol.kind == kind
                && symbol.name == name
                && match owner {
                    Some(owner) => symbol.owner.as_deref() == Some(owner),
                    None => symbol.owner.is_none(),
                }
        })
        .collect()
}

/// 按 (owner, selector, isClassMethod) 过滤方法符号。
pub fn find_method<'a>(
    analysis: &'a ObjcAnalysis,
    owner: &str,
    selector: &str,
    is_class_method: bool,
) -> Vec<&'a ObjcSymbol> {
    analysis
        .symbols()
        .filter(|symbol| {
            symbol.kind == ObjcSymbolKind::Method
                && symbol.owner.as_deref() == Some(owner)
                && symbol.selector.as_deref() == Some(selector)
                && symbol.is_class_method == is_class_method
        })
        .collect()
}

/// 某文件的消息记录。
pub fn messages_in<'a>(analysis: &'a ObjcAnalysis, file: &str) -> &'a [ObjcMessage] {
    analysis
        .messages_by_file
        .get(file)
        .map(|messages| messages.as_slice())
        .unwrap_or(&[])
}

/// 按 selector + receiver 文本查消息（可能多次出现同一调用形态）。
pub fn find_messages<'a>(
    analysis: &'a ObjcAnalysis,
    file: &str,
    selector: &str,
    receiver_text: &str,
) -> Vec<&'a ObjcMessage> {
    messages_in(analysis, file)
        .iter()
        .filter(|message| message.selector == selector && message.receiver_text == receiver_text)
        .collect()
}

/// 按 selector + receiver 文本查唯一消息（重复形态用 `find_messages`）。
pub fn find_message<'a>(
    analysis: &'a ObjcAnalysis,
    file: &str,
    selector: &str,
    receiver_text: &str,
) -> &'a ObjcMessage {
    let matches = find_messages(analysis, file, selector, receiver_text);
    assert_eq!(
        matches.len(),
        1,
        "期望唯一消息 {selector} / {receiver_text}，实际 {} 条",
        matches.len()
    );
    matches[0]
}

/// 某 C 调用记录。
pub fn find_c_call<'a>(analysis: &'a ObjcAnalysis, file: &str, callee: &str) -> &'a ObjcCCall {
    let matches: Vec<&ObjcCCall> = analysis
        .c_calls_by_file
        .get(file)
        .map(|calls| calls.as_slice())
        .unwrap_or(&[])
        .iter()
        .filter(|call| call.callee_name == callee)
        .collect();
    assert_eq!(
        matches.len(),
        1,
        "期望唯一 C 调用 {callee}，实际 {} 条",
        matches.len()
    );
    matches[0]
}

/// graph 节点 ID 集合。
pub fn node_ids(analysis: &ObjcAnalysis) -> BTreeSet<String> {
    analysis
        .graph
        .nodes
        .iter()
        .map(|node| node.id.clone())
        .collect()
}

/// 声明/定义对（按 declarationKind 过滤）。
pub fn with_declaration_kind<'a>(
    symbols: &[&'a ObjcSymbol],
    kind: ObjcDeclarationKind,
) -> Vec<&'a ObjcSymbol> {
    symbols
        .iter()
        .copied()
        .filter(|symbol| symbol.declaration_kind == kind)
        .collect()
}

/// 符号所属文件（用符号表而不是解析 ID 字符串）。
pub fn symbol_file(analysis: &ObjcAnalysis, symbol_id: &str) -> Option<String> {
    analysis
        .symbols()
        .find(|symbol| symbol.id == symbol_id)
        .map(|symbol| symbol.file.clone())
}

/// 目标符号的 owner / selector（用于断言解析目标身份）。
pub fn owner_of(analysis: &ObjcAnalysis, symbol_id: &str) -> Option<String> {
    analysis
        .symbols()
        .find(|symbol| symbol.id == symbol_id)
        .and_then(|symbol| symbol.owner.clone())
}
