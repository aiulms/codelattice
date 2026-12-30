//! 调用建模：C 直接调用、ObjC 消息（含嵌套）、未解析 receiver、端点完整性。
#![cfg(feature = "tree-sitter-objc")]

mod common;

use common::*;
use gitnexus_objc::{
    CallResolution, ObjcAnalysis, ObjcDeclarationKind, ObjcEdgeKind, ObjcMessage, ObjcSymbolKind,
    ReceiverKind, UnresolvedCall, CONFIDENCE_C_HEADER_DECLARED, CONFIDENCE_C_NAME_ONLY,
    CONFIDENCE_C_SAME_FILE, CONFIDENCE_MESSAGE_CLASS, CONFIDENCE_MESSAGE_SELF,
    CONFIDENCE_MESSAGE_TYPED_VARIABLE,
};

// Review8：按调用所在函数断言目标身份，防止同名 selector 掩盖错边。
fn messages_from<'a>(analysis: &'a ObjcAnalysis, function: &str) -> Vec<&'a ObjcMessage> {
    let caller = find(analysis, None, ObjcSymbolKind::Function, function);
    assert_eq!(caller.len(), 1, "{function}");
    messages_in(analysis, "Foo.m")
        .iter()
        .filter(|message| message.enclosing_symbol_id.as_deref() == Some(&caller[0].id))
        .collect()
}

fn assert_ping_target(analysis: &ObjcAnalysis, message: &ObjcMessage, class_method: Option<bool>) {
    let edges: Vec<_> = analysis
        .graph
        .edges
        .iter()
        .filter(|edge| {
            edge.kind == ObjcEdgeKind::Calls
                && edge.source == message.enclosing_symbol_id
                && edge
                    .properties
                    .as_ref()
                    .and_then(|p| p.get("line"))
                    .and_then(|v| v.as_u64())
                    == Some(message.line as u64)
        })
        .collect();
    match class_method {
        None => {
            assert_eq!(message.receiver_kind, ReceiverKind::Variable, "{message:?}");
            assert_eq!(
                message.resolution,
                CallResolution::Unresolved,
                "{message:?}"
            );
            assert_eq!(message.reason.as_deref(), Some("unresolved-receiver"));
            assert!(message.target_symbol_id.is_none());
            // 同一行可能还有循环外的合法类消息；按源位置区分，不删除合法边。
            assert!(edges.iter().all(|edge| {
                edge.properties
                    .as_ref()
                    .and_then(|p| p.get("column"))
                    .and_then(|v| v.as_u64())
                    != Some(message.column as u64)
            }));
            assert!(analysis.report.unresolved_calls.iter().any(|call| {
                call.file == message.file
                    && call.line == message.line
                    && call.column == message.column
            }));
        }
        Some(is_class) => {
            assert_eq!(message.resolution, CallResolution::Resolved, "{message:?}");
            assert_eq!(
                message.receiver_kind,
                if is_class {
                    ReceiverKind::Class
                } else {
                    ReceiverKind::Variable
                }
            );
            let target = analysis
                .symbols()
                .find(|symbol| Some(&symbol.id) == message.target_symbol_id.as_ref())
                .unwrap();
            assert_eq!(target.owner.as_deref(), Some("Foo"));
            assert_eq!(target.is_class_method, is_class);
            assert!(edges.iter().any(|edge| edge.target == target.id));
        }
    }
}

#[test]
fn review8_declaration_fields_cover_bare_initialized_and_pointer_bindings() {
    let analysis = analyze("declaration-bindings");
    assert!(analysis.report.complete, "{:?}", analysis.report);
    for function in [
        "bare",
        "initialized",
        "multipleBare",
        "multipleInitialized",
        "mixed",
    ] {
        let messages = messages_from(&analysis, function);
        assert_eq!(messages.len(), 1, "{function}");
        assert_ping_target(&analysis, messages[0], None);
    }
    for function in [
        "pointerBare",
        "pointerInitialized",
        "pointersBare",
        "pointersInitialized",
        "trueClass",
    ] {
        let messages = messages_from(&analysis, function);
        assert_eq!(messages.len(), 1, "{function}");
        assert_ping_target(&analysis, messages[0], Some(function == "trueClass"));
    }
}

#[test]
fn review8_for_in_body_scopes_cover_statements_without_leaking() {
    let analysis = analyze("for-in-bodies");
    assert!(analysis.report.complete, "{:?}", analysis.report);
    for function in [
        "singleDynamic",
        "blockDynamic",
        "nestedDynamic",
        "singleTyped",
        "blockTyped",
    ] {
        let messages = messages_from(&analysis, function);
        assert_eq!(messages.len(), 2, "{function}");
        assert_ping_target(
            &analysis,
            messages[0],
            function.ends_with("Typed").then_some(false),
        );
        assert_ping_target(&analysis, messages[1], Some(true));
    }
}

// ---------------------------------------------------------------------------
// C direct calls
// ---------------------------------------------------------------------------

#[test]
fn resolves_c_calls_by_layer_and_never_dangles() {
    let analysis = analyze("calls");

    // 同文件：helper 在 Calls.m 中被调用（定义也在 Calls.m）
    let same_file = find_c_call(&analysis, "Calls.m", "helper");
    assert_eq!(same_file.resolution, CallResolution::Resolved);
    assert_eq!(same_file.confidence, Some(CONFIDENCE_C_SAME_FILE));
    assert_eq!(same_file.resolution_rule.as_deref(), Some("same-file"));

    // Review5 R4：`helper` 在 Calls.m 是 static（内部链接），Main.m 跨文件调用
    // 不得连接——旧契约按 name-only-unique 0.65 连过去正是本包修的反例。
    let cross_file_static = find_c_call(&analysis, "Main.m", "helper");
    assert_eq!(cross_file_static.resolution, CallResolution::Unresolved);
    assert_eq!(
        cross_file_static.reason.as_deref(),
        Some("static-internal-linkage")
    );
    assert!(cross_file_static.target_symbol_id.is_none());

    // 头文件声明 + 别的文件实现
    let header_declared = find_c_call(&analysis, "Main.m", "declared_in_header");
    assert_eq!(header_declared.resolution, CallResolution::Resolved);
    assert_eq!(
        header_declared.confidence,
        Some(CONFIDENCE_C_HEADER_DECLARED)
    );
    assert_eq!(
        header_declared.resolution_rule.as_deref(),
        Some("header-declared")
    );

    let header_only = find_c_call(&analysis, "Main.m", "header_only");
    assert_eq!(header_only.resolution, CallResolution::Resolved);
    assert_eq!(header_only.confidence, Some(CONFIDENCE_C_HEADER_DECLARED));

    // 多候选：两个 .m 都定义了 ambiguous_fn -> 歧义、无目标
    let ambiguous = find_c_call(&analysis, "Main.m", "ambiguous_fn");
    assert_eq!(ambiguous.resolution, CallResolution::Ambiguous);
    assert_eq!(ambiguous.reason.as_deref(), Some("ambiguous-callee"));
    assert!(ambiguous.target_symbol_id.is_none());

    // 项目内不存在
    let missing = find_c_call(&analysis, "Main.m", "missing_fn");
    assert_eq!(missing.resolution, CallResolution::Unresolved);
    assert_eq!(missing.reason.as_deref(), Some("call-target-unresolved"));

    // 函数指针（声明为 fp 的间接调用 + 括号形式）
    let function_pointer = find_c_call(&analysis, "Main.m", "fp");
    assert_eq!(function_pointer.resolution, CallResolution::Unresolved);
    assert_eq!(function_pointer.reason.as_deref(), Some("function-pointer"));
    let indirect = find_c_call(&analysis, "Main.m", "(*fp)");
    assert_eq!(indirect.resolution, CallResolution::Unresolved);
    assert_eq!(indirect.reason.as_deref(), Some("function-pointer"));

    // 没有 CALLS 边指向歧义/未解析的 callee（helper 在 Calls.m 内的同文件调用
    // 是合法边，其 Main.m 跨文件调用已按 target/边行号断言无目标）。
    for callee in ["ambiguous_fn", "missing_fn", "fp", "(*fp)"] {
        assert!(
            !analysis.graph.edges.iter().any(|edge| {
                edge.kind == ObjcEdgeKind::Calls
                    && edge
                        .properties
                        .as_ref()
                        .and_then(|properties| properties.get("calleeName"))
                        .and_then(|value| value.as_str())
                        == Some(callee)
            }),
            "{callee} 不得产 CALLS 边"
        );
    }
}

#[test]
fn c_call_targets_are_project_function_symbols() {
    let analysis = analyze("calls");

    let call = find_c_call(&analysis, "Main.m", "header_only");
    let target_id = call.target_symbol_id.as_deref().expect("应解析到目标");
    let target = analysis
        .symbols()
        .find(|symbol| symbol.id == target_id)
        .expect("目标必须是已存在符号节点");
    assert_eq!(target.kind, ObjcSymbolKind::Function);
    assert_eq!(target.name, "header_only");
    assert_eq!(target.file, "Impl.m");

    // 调用方是 Main.m 的 main 定义
    let source_id = call.enclosing_symbol_id.as_deref().expect("调用外层符号");
    let source = analysis
        .symbols()
        .find(|symbol| symbol.id == source_id)
        .expect("source 必须是已存在符号节点");
    assert_eq!(source.name, "main");
    assert_eq!(source.file, "Main.m");
}

// ---------------------------------------------------------------------------
// Objective-C messages
// ---------------------------------------------------------------------------

#[test]
fn resolves_self_super_class_and_typed_variable_messages() {
    let analysis = analyze("messages");

    // self -> 容器（category 的方法归属被扩展类）方法
    let self_message = find_message(&analysis, "Models.m", "work", "self");
    assert_eq!(self_message.receiver_kind, ReceiverKind::SelfReceiver);
    assert_eq!(self_message.resolution, CallResolution::Resolved);
    assert_eq!(self_message.confidence, Some(CONFIDENCE_MESSAGE_SELF));
    assert_eq!(
        self_message.resolution_rule.as_deref(),
        Some("self-message")
    );
    assert_eq!(
        owner_of(&analysis, self_message.target_symbol_id.as_deref().unwrap()).as_deref(),
        Some("Widget")
    );

    // 多段消息 selector 与实参数
    let multi = find_message(&analysis, "Models.m", "multi:other:", "self");
    assert_eq!(multi.selector_parts, vec!["multi", "other"]);
    assert_eq!(multi.argument_count, 2);
    assert_eq!(multi.resolution, CallResolution::Resolved);

    // super -> 唯一项目父类方法（fixture 中两处 [super shared]）
    let super_messages = find_messages(&analysis, "Models.m", "shared", "super");
    assert_eq!(super_messages.len(), 2);
    for super_message in &super_messages {
        assert_eq!(super_message.receiver_kind, ReceiverKind::SuperReceiver);
        assert_eq!(super_message.resolution, CallResolution::Resolved);
        assert_eq!(
            super_message.resolution_rule.as_deref(),
            Some("super-message")
        );
        assert_eq!(
            owner_of(
                &analysis,
                super_message.target_symbol_id.as_deref().unwrap()
            )
            .as_deref(),
            Some("Base")
        );
    }

    // [ClassName ...] -> 类方法
    let class_message = find_message(&analysis, "Models.m", "classWork", "Widget");
    assert_eq!(class_message.receiver_kind, ReceiverKind::Class);
    assert_eq!(class_message.resolution, CallResolution::Resolved);
    assert_eq!(class_message.confidence, Some(CONFIDENCE_MESSAGE_CLASS));
    assert!(
        analysis
            .symbols()
            .find(|symbol| Some(symbol.id.as_str()) == class_message.target_symbol_id.as_deref())
            .expect("目标")
            .is_class_method
    );

    // 显式类型局部变量
    let typed = find_message(&analysis, "Models.m", "work", "typed");
    assert_eq!(typed.receiver_kind, ReceiverKind::Variable);
    assert_eq!(typed.resolution, CallResolution::Resolved);
    assert_eq!(typed.confidence, Some(CONFIDENCE_MESSAGE_TYPED_VARIABLE));
    assert_eq!(typed.resolution_rule.as_deref(), Some("typed-variable"));
    assert_eq!(
        owner_of(&analysis, typed.target_symbol_id.as_deref().unwrap()).as_deref(),
        Some("Widget")
    );

    // ivar 显式类型
    let ivar = find_message(&analysis, "Models.m", "work", "_backref");
    assert_eq!(ivar.resolution, CallResolution::Resolved);
    assert_eq!(ivar.resolution_rule.as_deref(), Some("typed-variable"));

    // 类方法里的 self / super 查类方法（`+`），不能错查实例方法
    let class_self = find_message(&analysis, "Models.m", "classHelper", "self");
    assert_eq!(class_self.receiver_kind, ReceiverKind::SelfReceiver);
    assert_eq!(class_self.resolution, CallResolution::Resolved);
    assert!(
        analysis
            .symbols()
            .find(|symbol| Some(symbol.id.as_str()) == class_self.target_symbol_id.as_deref())
            .expect("目标")
            .is_class_method
    );
    let class_super = find_message(&analysis, "Models.m", "classShared", "super");
    assert_eq!(class_super.receiver_kind, ReceiverKind::SuperReceiver);
    assert_eq!(class_super.resolution, CallResolution::Resolved);
    assert!(
        analysis
            .symbols()
            .find(|symbol| Some(symbol.id.as_str()) == class_super.target_symbol_id.as_deref())
            .expect("目标")
            .is_class_method
    );

    // 同 selector 不同 owner：unrelated 解析到 Unrelated 而不是 Widget
    let unrelated = find_message(&analysis, "Models.m", "work", "unrelated");
    assert_eq!(unrelated.resolution, CallResolution::Resolved);
    assert_eq!(
        owner_of(&analysis, unrelated.target_symbol_id.as_deref().unwrap()).as_deref(),
        Some("Unrelated")
    );
}

#[test]
fn records_nested_messages_separately() {
    let analysis = analyze("messages");

    // [[Widget alloc] init] -> init（外层，expression receiver）+ alloc（内层，class receiver）
    let init = find_message(&analysis, "Models.m", "init", "[Widget alloc]");
    assert_eq!(init.receiver_kind, ReceiverKind::Expression);
    assert_eq!(init.resolution, CallResolution::Unresolved);
    assert_eq!(init.reason.as_deref(), Some("unresolved-receiver"));
    assert!(init.target_symbol_id.is_none());

    let alloc = find_message(&analysis, "Models.m", "alloc", "Widget");
    assert_eq!(alloc.receiver_kind, ReceiverKind::Class);
    assert_eq!(alloc.resolution, CallResolution::Unresolved);
    assert_eq!(alloc.reason.as_deref(), Some("selector-not-found"));

    // 两条都出现在同一条语句上
    assert_eq!(init.line, alloc.line);
    assert_eq!(analysis.messages_by_file["Models.m"].len(), 19);
}

#[test]
fn unresolved_receivers_keep_evidence_and_produce_no_edges() {
    let analysis = analyze("messages");

    // 无类型变量
    let unknown = find_message(&analysis, "Models.m", "doSomething", "unknownThing");
    assert_eq!(unknown.receiver_kind, ReceiverKind::Variable);
    assert_eq!(unknown.reason.as_deref(), Some("unresolved-receiver"));
    assert_eq!(unknown.selector_parts, vec!["doSomething"]);
    assert_eq!(unknown.argument_count, 0);
    assert!(unknown.target_symbol_id.is_none());
    assert!(unknown.confidence.is_none());

    // id 动态类型
    let dynamic = find_message(&analysis, "Models.m", "work", "dynamic");
    assert_eq!(dynamic.reason.as_deref(), Some("unresolved-receiver"));

    // 表达式 receiver（属性访问）
    let expression = find_message(&analysis, "Models.m", "work", "self.sibling");
    assert_eq!(expression.receiver_kind, ReceiverKind::Expression);
    assert_eq!(expression.reason.as_deref(), Some("unresolved-receiver"));

    // 项目外类
    let external = find_message(&analysis, "Models.m", "array", "NSArray");
    assert_eq!(external.receiver_kind, ReceiverKind::Class);
    assert_eq!(external.reason.as_deref(), Some("unknown-class"));

    // 目标 owner 已存在但没有该 selector
    let not_found = find_message(&analysis, "Models.m", "baseWork", "self");
    assert_eq!(not_found.reason.as_deref(), Some("selector-not-found"));

    // 同 owner 重复实现 -> ambiguous-selector
    let ambiguous = find_message(&analysis, "Models.m", "dupMethod", "dup");
    assert_eq!(ambiguous.resolution, CallResolution::Ambiguous);
    assert_eq!(ambiguous.reason.as_deref(), Some("ambiguous-selector"));

    // 以上消息都没有 CALLS 边（按 line + selector 交叉核对）
    for message in analysis.messages_by_file["Models.m"].iter() {
        if message.target_symbol_id.is_some() {
            continue;
        }
        let has_edge = analysis.graph.edges.iter().any(|edge| {
            if edge.kind != ObjcEdgeKind::Calls {
                return false;
            }
            let Some(properties) = edge.properties.as_ref() else {
                return false;
            };
            properties.get("callKind").and_then(|value| value.as_str()) == Some("objc-message")
                && properties.get("line").and_then(|value| value.as_u64())
                    == Some(message.line as u64)
                && properties.get("selector").and_then(|value| value.as_str())
                    == Some(message.selector.as_str())
        });
        assert!(
            !has_edge,
            "未解析消息 {}:{} 不得产 CALLS 边",
            message.line, message.selector
        );
    }
}

#[test]
fn message_edges_carry_selector_and_confidence() {
    let analysis = analyze("messages");

    let edges: Vec<&gitnexus_objc::ObjcGraphEdge> = analysis
        .graph
        .edges
        .iter()
        .filter(|edge| {
            edge.kind == ObjcEdgeKind::Calls
                && edge
                    .properties
                    .as_ref()
                    .and_then(|properties| properties.get("callKind"))
                    .and_then(|value| value.as_str())
                    == Some("objc-message")
        })
        .collect();
    assert!(!edges.is_empty(), "解析命中的消息应产边");
    for edge in edges {
        let properties = edge.properties.as_ref().expect("边属性");
        assert_eq!(properties["language"], "objc");
        assert_eq!(properties["resolution"], "resolved");
        assert!(properties["selector"]
            .as_str()
            .is_some_and(|s| !s.is_empty()));
        assert!(properties["confidence"].as_f64().is_some());
        assert!(properties["receiverKind"].as_str().is_some());
        assert!(edge.source.is_some());
    }
}

// ---------------------------------------------------------------------------
// Endpoint integrity
// ---------------------------------------------------------------------------

#[test]
fn every_calls_endpoint_exists_in_nodes() {
    for fixture in [
        "selectors",
        "headers",
        "calls",
        "messages",
        "parse_errors",
        "failed_only",
    ] {
        let analysis: ObjcAnalysis = analyze(fixture);
        let ids = node_ids(&analysis);
        for edge in &analysis.graph.edges {
            assert!(
                ids.contains(&edge.target),
                "{fixture}: 边 target 不存在于节点集合: {}",
                edge.target
            );
            if let Some(source) = &edge.source {
                assert!(
                    ids.contains(source),
                    "{fixture}: 边 source 不存在于节点集合: {source}"
                );
            }
            if edge.kind == ObjcEdgeKind::Calls {
                assert!(
                    edge.source.is_some(),
                    "{fixture}: CALLS 边必须有 source（禁止半悬空边）"
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 未解析调用保留（preflight §6：selector / receiver / reason 必须可复核）
// ---------------------------------------------------------------------------

/// 某条未产边调用是否真的没有对应 CALLS 边（按 file + line + callKind + 名字交叉核对）。
fn assert_no_calls_edge_for(analysis: &ObjcAnalysis, record: &UnresolvedCall) {
    let name = record
        .selector
        .as_deref()
        .or(record.callee_name.as_deref())
        .unwrap_or("");
    for edge in &analysis.graph.edges {
        if edge.kind != ObjcEdgeKind::Calls {
            continue;
        }
        let properties = edge.properties.as_ref().expect("CALLS 边属性");
        let same_call_kind =
            properties.get("callKind").and_then(|value| value.as_str()) == Some(&record.call_kind);
        let same_line =
            properties.get("line").and_then(|value| value.as_u64()) == Some(record.line as u64);
        let same_name = properties
            .get("selector")
            .and_then(|value| value.as_str())
            .or_else(|| {
                properties
                    .get("calleeName")
                    .and_then(|value| value.as_str())
            })
            == Some(name);
        let same_file = edge
            .source
            .as_deref()
            .and_then(|source| symbol_file(analysis, source))
            .as_deref()
            == Some(record.file.as_str());
        assert!(
            !(same_call_kind && same_line && same_name && same_file),
            "未解析调用 {}:{} {} 不得产 CALLS 边",
            record.file,
            record.line,
            name
        );
    }
}

#[test]
fn unresolved_messages_are_preserved_in_report() {
    let analysis = analyze("messages");
    let report = &analysis.report;
    let stats = &report.call_stats;

    // 字段名必须序列化为 camelCase `unresolvedCalls`
    let json = serde_json::to_value(report).expect("report JSON");
    assert!(
        json.get("unresolvedCalls")
            .is_some_and(|value| value.is_array()),
        "report 必须有 unresolvedCalls 数组"
    );

    let messages: Vec<&UnresolvedCall> = report
        .unresolved_calls
        .iter()
        .filter(|call| call.call_kind == "objc-message")
        .collect();
    // 无边的消息（未解析 + 歧义）全部保留
    assert_eq!(
        messages.len(),
        stats.messages_total - stats.messages_resolved,
        "未产边的消息必须全部出现在 unresolvedCalls"
    );
    // 其中非歧义的未解析条数
    let unresolved_only = messages
        .iter()
        .filter(|call| call.resolution == "unresolved")
        .count();
    assert_eq!(
        unresolved_only,
        stats.messages_total - stats.messages_resolved - stats.messages_ambiguous
    );
    assert!(stats.messages_ambiguous >= 1, "fixture 含歧义 selector");
    // 每条未产边调用都有记录（stats 不变式）
    assert_eq!(report.unresolved_calls.len(), stats.calls_without_edge);

    // 具体一条：未知 receiver 保留 selector / receiver / reason，且不产边
    let message = find_message(&analysis, "Models.m", "doSomething", "unknownThing");
    let record = report
        .unresolved_calls
        .iter()
        .find(|call| {
            call.call_kind == "objc-message"
                && call.line == message.line
                && call.selector.as_deref() == Some("doSomething")
        })
        .expect("未解析消息必须保留记录");
    assert_eq!(record.file, "Models.m");
    assert_eq!(record.selector_parts, vec!["doSomething"]);
    assert_eq!(record.receiver_text.as_deref(), Some("unknownThing"));
    assert_eq!(record.receiver_kind.as_deref(), Some("variable"));
    assert_eq!(record.container_owner.as_deref(), Some("Widget"));
    assert_eq!(record.argument_count, 0);
    assert_eq!(record.resolution, "unresolved");
    assert_eq!(record.reason.as_deref(), Some("unresolved-receiver"));
    assert_eq!(record.column, message.column);
    assert_no_calls_edge_for(&analysis, record);

    // 歧义 selector 同样保留（resolution=ambiguous）
    let ambiguous = report
        .unresolved_calls
        .iter()
        .find(|call| call.selector.as_deref() == Some("dupMethod"))
        .expect("歧义消息必须保留记录");
    assert_eq!(ambiguous.resolution, "ambiguous");
    assert_eq!(ambiguous.reason.as_deref(), Some("ambiguous-selector"));
    assert_no_calls_edge_for(&analysis, ambiguous);

    // 每条未产边调用都有诊断（不只计数）
    let diagnostics = analysis
        .graph
        .diagnostics
        .iter()
        .filter(|diagnostic| {
            diagnostic.get("kind").and_then(|value| value.as_str()) == Some("call-without-endpoint")
        })
        .count();
    assert_eq!(diagnostics, report.unresolved_calls.len());

    for record in &report.unresolved_calls {
        assert_no_calls_edge_for(&analysis, record);
    }
}

#[test]
fn unresolved_c_calls_are_preserved_in_report() {
    let analysis = analyze("calls");
    let report = &analysis.report;

    let records: Vec<&UnresolvedCall> = report
        .unresolved_calls
        .iter()
        .filter(|call| call.call_kind == "c-function")
        .collect();
    assert_eq!(
        records.len(),
        5,
        "歧义 + 未找到 + 两个函数指针 + 跨文件 static"
    );

    let by_name: std::collections::BTreeMap<&str, &UnresolvedCall> = records
        .iter()
        .map(|record| {
            (
                record
                    .callee_name
                    .as_deref()
                    .expect("C 调用必须有 calleeName"),
                *record,
            )
        })
        .collect();

    assert_eq!(by_name["ambiguous_fn"].resolution, "ambiguous");
    assert_eq!(
        by_name["ambiguous_fn"].reason.as_deref(),
        Some("ambiguous-callee")
    );
    assert_eq!(
        by_name["missing_fn"].reason.as_deref(),
        Some("call-target-unresolved")
    );
    assert_eq!(by_name["fp"].reason.as_deref(), Some("function-pointer"));
    assert_eq!(by_name["(*fp)"].reason.as_deref(), Some("function-pointer"));
    assert_eq!(
        by_name["helper"].reason.as_deref(),
        Some("static-internal-linkage")
    );
    assert_eq!(by_name["missing_fn"].argument_count, 1);
    for record in by_name.values() {
        assert!(record.selector.is_none());
        assert!(record.callee_name.is_some());
        assert_no_calls_edge_for(&analysis, record);
    }

    assert_eq!(
        report.unresolved_calls.len(),
        report.call_stats.calls_without_edge
    );
}

#[test]
fn unresolved_calls_are_recorded_for_every_fixture() {
    for fixture in ["selectors", "calls", "messages", "parse_errors"] {
        let analysis = analyze(fixture);
        assert_eq!(
            analysis.report.unresolved_calls.len(),
            analysis.report.call_stats.calls_without_edge,
            "{fixture}: 每条未产边调用都必须有记录"
        );
        for record in &analysis.report.unresolved_calls {
            assert!(
                record.resolution == "unresolved" || record.resolution == "ambiguous",
                "{fixture}: 无用端点记录的 resolution 只能是 unresolved/ambiguous"
            );
            assert!(
                record.reason.is_some(),
                "{fixture}: 未产边调用必须带 reason"
            );
            assert_no_calls_edge_for(&analysis, record);
        }
    }
}

// ---------------------------------------------------------------------------
// Review5 R4 — C 链接性与词法作用域
// ---------------------------------------------------------------------------

#[test]
fn static_definitions_do_not_link_across_files() {
    let analysis = analyze("static-cross-file");

    // B.m 的调用：同文件 extern 声明是词法精确目标，绝不连到 A.m 的 static 定义。
    let call = find_c_call(&analysis, "B.m", "hidden");
    assert_eq!(call.resolution, CallResolution::Resolved);
    assert_eq!(
        call.resolution_rule.as_deref(),
        Some("same-file-declaration")
    );
    let target_id = call.target_symbol_id.as_deref().expect("目标");
    let target_file = symbol_file(&analysis, target_id).expect("目标符号存在");
    assert_eq!(target_file, "B.m", "不得连接 A.m 的内部链接定义");
    let target = analysis
        .symbols()
        .find(|symbol| symbol.id == target_id)
        .expect("目标符号");
    assert_eq!(target.declaration_kind, ObjcDeclarationKind::Declaration);

    // 不存在任何指向 A.m hidden 定义的 CALLS 边。
    let a_definition = find(&analysis, None, ObjcSymbolKind::Function, "hidden")
        .into_iter()
        .find(|symbol| {
            symbol.file == "A.m" && symbol.declaration_kind == ObjcDeclarationKind::Definition
        })
        .expect("A.m static 定义存在");
    assert!(
        !analysis
            .graph
            .edges
            .iter()
            .any(|edge| { edge.kind == ObjcEdgeKind::Calls && edge.target == a_definition.id }),
        "CALLS 不得跨文件指向 static 定义"
    );
}

#[test]
fn same_file_static_helper_beats_global_name_ambiguity() {
    let analysis = analyze("static-same-file");

    // 同文件精确目标先于全局同名歧义：两个文件各自调用本文件 static hidden。
    for (file, rule_expected_confidence) in [
        ("A.m", CONFIDENCE_C_SAME_FILE),
        ("B.m", CONFIDENCE_C_SAME_FILE),
    ] {
        let call = find_c_call(&analysis, file, "hidden");
        assert_eq!(call.resolution, CallResolution::Resolved, "{file}");
        assert_eq!(call.confidence, Some(rule_expected_confidence), "{file}");
        assert_eq!(call.resolution_rule.as_deref(), Some("same-file"), "{file}");
        let target_file = symbol_file(&analysis, call.target_symbol_id.as_deref().expect("目标"))
            .expect("目标符号存在");
        assert_eq!(target_file, file, "{file} 必须命中本文件定义");
    }
}

#[test]
fn parameter_shadows_class_name_receiver() {
    let analysis = analyze("class-shadow");

    // `void invoke(id Foo) { [Foo ping]; }`：Foo 是形参（动态类型 id），
    // 词法遮蔽先于类名匹配——不产边，reason 保留 receiver 证据。
    let message = find_message(&analysis, "Foo.m", "ping", "Foo");
    assert_eq!(message.receiver_kind, ReceiverKind::Variable);
    assert_eq!(message.resolution, CallResolution::Unresolved);
    assert_eq!(message.reason.as_deref(), Some("unresolved-receiver"));
    assert!(message.target_symbol_id.is_none());

    // 不存在从 invoke 指向 +ping 的 CALLS 边（旧缺陷 0.85 连到类方法）。
    let invoke = find(&analysis, None, ObjcSymbolKind::Function, "invoke")
        .into_iter()
        .find(|symbol| symbol.file == "Foo.m")
        .expect("invoke 存在");
    assert!(
        !analysis.graph.edges.iter().any(|edge| {
            edge.kind == ObjcEdgeKind::Calls && edge.source.as_deref() == Some(invoke.id.as_str())
        }),
        "invoke 的消息不得产 CALLS 边"
    );
}

// ---------------------------------------------------------------------------
// Review6 S1 — 多个词法绑定不得回退成类 receiver
// ---------------------------------------------------------------------------

#[test]
fn nested_shadow_with_multiple_bindings_never_becomes_class_message() {
    let analysis = analyze("nested-shadow");

    let message = find_message(&analysis, "Foo.m", "ping", "Foo");
    // 名字被局部声明遮蔽（即使内层是 id、外层参数类型与类同名）：是变量，不是类。
    assert_eq!(message.receiver_kind, ReceiverKind::Variable);
    assert_eq!(message.resolution, CallResolution::Unresolved);
    assert!(
        matches!(
            message.reason.as_deref(),
            Some("unresolved-receiver") | Some("ambiguous-receiver-binding")
        ),
        "不确定绑定的 reason 必须保留：{:?}",
        message.reason
    );
    assert!(message.target_symbol_id.is_none());

    // 不存在从 invoke 出发、selector=ping 的 CALLS 边（不得连到 +ping/-ping）。
    let invoke = find(&analysis, None, ObjcSymbolKind::Function, "invoke")
        .into_iter()
        .find(|symbol| symbol.file == "Foo.m")
        .expect("invoke 存在");
    assert!(
        !analysis.graph.edges.iter().any(|edge| {
            edge.kind == ObjcEdgeKind::Calls && edge.source.as_deref() == Some(invoke.id.as_str())
        }),
        "遮蔽消息不得产 CALLS 边"
    );

    // unresolvedCalls 保留证据（不只是计数）。
    assert!(
        analysis
            .report
            .unresolved_calls
            .iter()
            .any(|call| call.selector.as_deref() == Some("ping") && call.file == "Foo.m"),
        "unresolvedCalls 必须保留该消息"
    );

    // 单层 id 参数遮蔽（Review5 已修）与真类消息回归保持：
    let shadow = analyze("class-shadow");
    let single = find_message(&shadow, "Foo.m", "ping", "Foo");
    assert_eq!(single.receiver_kind, ReceiverKind::Variable);
    assert_eq!(single.resolution, CallResolution::Unresolved);

    let messages = analyze("messages");
    let class_message = find_message(&messages, "Models.m", "classWork", "Widget");
    assert_eq!(class_message.receiver_kind, ReceiverKind::Class);
    assert_eq!(class_message.resolution, CallResolution::Resolved);
}

// ---------------------------------------------------------------------------
// Review7 B — 声明列表全部 declarator / for-in 循环变量
// ---------------------------------------------------------------------------

#[test]
fn multi_declarator_and_for_in_bindings_shadow_class() {
    // `id other = 0, Foo = 0;`——第二个 declarator 也是显式 id 绑定。
    let analysis = analyze("multi-declarator");
    let message = find_message(&analysis, "Foo.m", "ping", "Foo");
    assert_eq!(message.receiver_kind, ReceiverKind::Variable);
    assert_eq!(message.resolution, CallResolution::Unresolved);
    assert!(
        matches!(
            message.reason.as_deref(),
            Some("unresolved-receiver") | Some("ambiguous-receiver-binding")
        ),
        "reason 必须保留：{:?}",
        message.reason
    );
    assert!(message.target_symbol_id.is_none());
    assert!(
        !analysis.graph.edges.iter().any(|edge| {
            edge.kind == ObjcEdgeKind::Calls
                && edge
                    .properties
                    .as_ref()
                    .and_then(|p| p.get("selector"))
                    .and_then(|v| v.as_str())
                    == Some("ping")
        }),
        "id 变量不得产类方法 CALLS"
    );
    assert!(
        analysis
            .report
            .unresolved_calls
            .iter()
            .any(|call| call.selector.as_deref() == Some("ping") && call.file == "Foo.m"),
        "unresolvedCalls 必须保留证据"
    );

    // `for (id Foo in xs)`——循环变量在循环体内是显式 id 绑定。
    let analysis = analyze("for-in");
    let message = find_message(&analysis, "Foo.m", "ping", "Foo");
    assert_eq!(message.receiver_kind, ReceiverKind::Variable);
    assert_eq!(message.resolution, CallResolution::Unresolved);
    assert!(
        matches!(
            message.reason.as_deref(),
            Some("unresolved-receiver") | Some("ambiguous-receiver-binding")
        ),
        "reason 必须保留：{:?}",
        message.reason
    );
    assert!(message.target_symbol_id.is_none());
    assert!(
        !analysis.graph.edges.iter().any(|edge| {
            edge.kind == ObjcEdgeKind::Calls
                && edge
                    .properties
                    .as_ref()
                    .and_then(|p| p.get("selector"))
                    .and_then(|v| v.as_str())
                    == Some("ping")
        }),
        "for-in 循环变量不得产类方法 CALLS"
    );
}

#[test]
fn repeated_calls_aggregate_without_duplicate_edge_triples() {
    let dir = std::env::temp_dir().join(format!(
        "codelattice-objc-dedupe-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("Foo.m"),
        r#"@interface Foo
- (void)ping;
- (void)run;
@end
@implementation Foo
- (void)ping {}
- (void)run {
    [self ping];
    [self ping];
}
@end
"#,
    )
    .unwrap();
    let analysis = gitnexus_objc::analyze_objc_project(&dir).expect("analyze objc");
    let _ = std::fs::remove_dir_all(&dir);

    let mut triples = std::collections::HashSet::new();
    for e in &analysis.graph.edges {
        assert!(
            triples.insert((e.kind, e.source.clone(), e.target.clone())),
            "duplicate ObjC edge triple: {e:?}"
        );
    }
    let ping_edges: Vec<_> = analysis
        .graph
        .edges
        .iter()
        .filter(|e| {
            e.kind == ObjcEdgeKind::Calls
                && e.properties
                    .as_ref()
                    .and_then(|p| p.get("selector"))
                    .and_then(|v| v.as_str())
                    == Some("ping")
        })
        .collect();
    assert_eq!(
        ping_edges.len(),
        1,
        "repeated [self ping] must aggregate into 1 CALLS edge"
    );
    let props = ping_edges[0].properties.as_ref().unwrap();
    assert_eq!(props["callCount"].as_u64(), Some(2));
    assert_eq!(props["lines"].as_array().unwrap().len(), 2);
}
