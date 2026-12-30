//! ArkTS component, builder, and lifecycle `CALLS` edge resolution.
//!
//! Connects `build()` / `@Builder` / lifecycle methods to custom child
//! components, same-component `this.method()` helpers, and imported symbols
//! while filtering ArkUI built-in widgets and JS/ArkUI stdlib chains.

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

use gitnexus_typescript::call_evidence::{
    receiver_from_dotted_callee, CallEvidenceCollector, UnresolvedCallRecord,
};
use gitnexus_typescript::graph::{TsEdgeKind, TsGraphEdge, TsGraphOutput};
use gitnexus_typescript::{TsReference, TsReferenceKind};

use crate::extractors::component::ArkTsComponent;
use crate::extractors::ui::is_arkui_builtin_component;

const CONFIDENCE_THIS_METHOD: f64 = 0.92;
const CONFIDENCE_CHILD_COMPONENT: f64 = 0.90;
const CONFIDENCE_BUILDER_CALL: f64 = 0.90;
const CONFIDENCE_IMPORTED_CALL: f64 = 0.88;
const CONFIDENCE_SAME_FILE_MEMBER: f64 = 0.88;
const CONFIDENCE_SAME_FILE_CALL: f64 = 0.85;
const CONFIDENCE_UNIQUE_PROJECT: f64 = 0.60;

#[derive(Debug, Clone)]
struct ArkTsTarget {
    id: String,
    arkts_kind: Option<String>,
}

struct ArkTsCallerRange {
    name: String,
    start_line: usize,
    end_line: usize,
    id: String,
    owner_component: Option<String>,
}

struct CallAgg {
    first_line: usize,
    lines: Vec<usize>,
    call_count: usize,
    callee: String,
    confidence: f64,
    reason: &'static str,
}

enum ArkTsCallResolution {
    Resolved {
        target_id: String,
        confidence: f64,
        reason: &'static str,
    },
    Ambiguous {
        candidates: Vec<String>,
        reason: &'static str,
    },
    Unresolved,
}

fn is_arkts_or_js_bare_builtin(name: &str) -> bool {
    matches!(
        name,
        "String"
            | "Number"
            | "Boolean"
            | "Array"
            | "Object"
            | "Error"
            | "TypeError"
            | "RangeError"
            | "Map"
            | "Set"
            | "WeakMap"
            | "WeakSet"
            | "RegExp"
            | "Promise"
            | "Date"
            | "Symbol"
            | "BigInt"
            | "parseInt"
            | "parseFloat"
            | "isNaN"
            | "isFinite"
            | "setTimeout"
            | "setInterval"
            | "clearTimeout"
            | "clearInterval"
            | "encodeURIComponent"
            | "decodeURIComponent"
            | "super"
            | "getContext"
            | "vp2px"
            | "px2vp"
            | "fp2px"
            | "px2fp"
            | "lpx2px"
            | "px2lpx"
            | "ArrayList"
            | "HashMap"
            | "HashSet"
            | "LinkedList"
            | "animateTo"
            | "$r"
            | "$rawfile"
            | "getUIContext"
    )
}

fn is_arkts_or_js_stdlib_prefix(callee: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "console.",
        "router.",
        "Math.",
        "JSON.",
        "Object.",
        "Array.",
        "Promise.",
        "Number.",
        "Date.",
        "Reflect.",
        "Symbol.",
        "window.",
        "globalThis.",
        "AppStorage.",
        "LocalStorage.",
        "PersistentStorage.",
        "hilog.",
        "LengthMetrics.",
        "ColorMetrics.",
        "ResourceManager.",
        "systemDateTime.",
    ];
    PREFIXES.iter().any(|p| callee.starts_with(p))
}

fn is_common_chain_or_proto_method(method: &str) -> bool {
    matches!(
        method,
        "map"
            | "filter"
            | "forEach"
            | "reduce"
            | "reduceRight"
            | "flatMap"
            | "flat"
            | "push"
            | "pop"
            | "shift"
            | "unshift"
            | "slice"
            | "splice"
            | "concat"
            | "join"
            | "split"
            | "trim"
            | "trimStart"
            | "trimEnd"
            | "replace"
            | "replaceAll"
            | "match"
            | "includes"
            | "indexOf"
            | "lastIndexOf"
            | "startsWith"
            | "endsWith"
            | "find"
            | "findIndex"
            | "some"
            | "every"
            | "sort"
            | "reverse"
            | "fill"
            | "get"
            | "set"
            | "has"
            | "delete"
            | "clear"
            | "keys"
            | "values"
            | "entries"
            | "add"
            | "then"
            | "catch"
            | "finally"
            | "toString"
            | "valueOf"
            | "toLowerCase"
            | "toUpperCase"
            | "onClick"
            | "onChange"
            | "width"
            | "height"
            | "fontSize"
            | "fontWeight"
            | "fontColor"
            | "padding"
            | "margin"
            | "backgroundColor"
            | "borderRadius"
            | "layoutWeight"
            | "tabBar"
            | "onKeyEvent"
            | "onAppear"
            | "onDisappear"
            | "onAreaChange"
            | "onTouch"
            | "onFocus"
            | "onBlur"
            | "getUIContext"
    )
}

fn is_arkts_callable_kind(arkts_kind: &str) -> bool {
    matches!(
        arkts_kind,
        "buildMethod" | "componentMethod" | "builder" | "extend" | "styles" | "concurrent"
    )
}

/// 解析 ArkTS 组件方法 / `build()` / 顶层 `@Builder` 发起的 `CALLS` 边并合入 `base`。
pub(crate) fn append_arkts_call_edges(
    base: &mut TsGraphOutput,
    components_by_file: &BTreeMap<PathBuf, Vec<ArkTsComponent>>,
    references_by_file: &BTreeMap<PathBuf, Vec<TsReference>>,
) {
    if references_by_file.is_empty() {
        return;
    }

    // 收集 ArkTS struct 字段类型提示，用于解析 `this.<field>.<method>()`。
    let mut component_field_types: BTreeMap<(String, String, String), String> = BTreeMap::new();
    for (file, components) in components_by_file {
        let file_id = format!("file:{}", file.display());
        for comp in components {
            for (field, ty) in &comp.field_types {
                component_field_types.insert(
                    (file_id.clone(), comp.name.clone(), field.clone()),
                    ty.clone(),
                );
            }
        }
    }

    // 1. 收集已有 IMPORTS 边构建 (file_id, imported_name) -> target_file_id。
    let mut imported_targets: BTreeMap<(String, String), String> = BTreeMap::new();
    let mut existing_edge_triples: HashSet<(TsEdgeKind, Option<String>, String)> = HashSet::new();

    for edge in &base.edges {
        existing_edge_triples.insert((edge.kind, edge.source.clone(), edge.target.clone()));
        if edge.kind == TsEdgeKind::Imports {
            if let (Some(ref src), Some(names)) = (
                &edge.source,
                edge.properties
                    .as_ref()
                    .and_then(|p| p.get("names"))
                    .and_then(|v| v.as_array()),
            ) {
                for n in names {
                    if let Some(name) = n.as_str() {
                        imported_targets
                            .insert((src.clone(), name.to_string()), edge.target.clone());
                    }
                }
            }
        }
    }

    // 2. 收集目标索引（覆盖 TS 符号 + ArkTS 组件/方法/builder）与调用者行号区间。
    let mut by_file_name: BTreeMap<(String, String), Vec<ArkTsTarget>> = BTreeMap::new();
    let mut by_file_owner_name: BTreeMap<(String, String, String), Vec<ArkTsTarget>> =
        BTreeMap::new();
    let mut by_owner_name: BTreeMap<(String, String), Vec<ArkTsTarget>> = BTreeMap::new();
    let mut by_global_name: BTreeMap<String, Vec<ArkTsTarget>> = BTreeMap::new();
    let mut arkts_callers_by_file: BTreeMap<String, Vec<ArkTsCallerRange>> = BTreeMap::new();
    let mut ts_callers_by_file: BTreeMap<String, Vec<(usize, usize)>> = BTreeMap::new();

    for node in &base.nodes {
        let props = &node.properties;
        let Some(file_id) = props.get("fileId").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(name) = props.get("name").and_then(|v| v.as_str()) else {
            continue;
        };
        let arkts_kind = props
            .get("arktsKind")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let owner = props
            .get("parentName")
            .or_else(|| props.get("ownerName"))
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let start_line = props
            .get("lineStart")
            .or_else(|| props.get("startLine"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as usize;
        let end_line = props
            .get("lineEnd")
            .or_else(|| props.get("endLine"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as usize;

        if arkts_kind.as_deref() != Some("stateProperty") {
            let target = ArkTsTarget {
                id: node.id.clone(),
                arkts_kind: arkts_kind.clone(),
            };
            by_file_name
                .entry((file_id.to_string(), name.to_string()))
                .or_default()
                .push(target.clone());
            if let Some(ref own) = owner {
                by_file_owner_name
                    .entry((file_id.to_string(), own.clone(), name.to_string()))
                    .or_default()
                    .push(target.clone());
                by_owner_name
                    .entry((own.clone(), name.to_string()))
                    .or_default()
                    .push(target.clone());
            }
            by_global_name
                .entry(name.to_string())
                .or_default()
                .push(target);
        }

        if let Some(ref ak) = arkts_kind {
            if is_arkts_callable_kind(ak) && start_line > 0 {
                arkts_callers_by_file
                    .entry(file_id.to_string())
                    .or_default()
                    .push(ArkTsCallerRange {
                        name: name.to_string(),
                        start_line,
                        end_line: end_line.max(start_line),
                        id: node.id.clone(),
                        owner_component: owner,
                    });
            }
        } else if start_line > 0 {
            let sym_kind = props
                .get("symbolKind")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if matches!(sym_kind, "function" | "method" | "arrowFunction") {
                ts_callers_by_file
                    .entry(file_id.to_string())
                    .or_default()
                    .push((start_line, end_line.max(start_line)));
            }
        }
    }

    let mut resolved_calls: BTreeMap<(String, String), CallAgg> = BTreeMap::new();
    let mut call_evidence = CallEvidenceCollector::default();

    for (file, refs) in references_by_file {
        let file_id = format!("file:{}", file.display());
        let Some(callers) = arkts_callers_by_file.get(&file_id) else {
            continue;
        };
        let ts_ranges = ts_callers_by_file
            .get(&file_id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);

        for rf in refs {
            if !matches!(
                rf.kind,
                TsReferenceKind::Call | TsReferenceKind::NewExpression
            ) {
                continue;
            }
            let Some(caller) = callers
                .iter()
                .filter(|c| c.start_line <= rf.line && rf.line <= c.end_line)
                .min_by_key(|c| c.end_line.saturating_sub(c.start_line))
            else {
                continue;
            };
            // 若该行已被更内层的普通 TS 函数/方法覆盖，避免与 build_ts_graph 重复归属。
            let caller_span = caller.end_line.saturating_sub(caller.start_line);
            if ts_ranges.iter().any(|(ts_s, ts_e)| {
                *ts_s <= rf.line && rf.line <= *ts_e && ts_e.saturating_sub(*ts_s) < caller_span
            }) {
                continue;
            }

            let raw_name = rf.name.trim();
            if raw_name.is_empty()
                || raw_name.starts_with('.')
                || is_arkui_builtin_component(raw_name)
                || is_arkts_or_js_stdlib_prefix(raw_name)
                || is_arkts_or_js_bare_builtin(raw_name)
            {
                continue;
            }
            // 忽略方法签名行自身被 tree-sitter ERROR 误报的 call_expression（如 `build() {` 自调用）。
            if rf.line == caller.start_line && raw_name == caller.name {
                continue;
            }
            // 忽略多行链式属性修饰器调用，例如 `Column() {\n...\n}\n.width("100%")`。
            if raw_name.contains('\n') && raw_name.contains(").") {
                continue;
            }

            // 若 TS AST 因 ArkTS `struct` ERROR 未采集到字段类型，则回退查结构扫描得到的组件字段类型表。
            let effective_hint = rf.receiver_type_hint.as_deref().or_else(|| {
                let comp = caller.owner_component.as_deref()?;
                let rest = raw_name.strip_prefix("this.")?;
                let (field, method) = rest.split_once('.')?;
                if method.contains('.') {
                    return None;
                }
                component_field_types
                    .get(&(file_id.clone(), comp.to_string(), field.to_string()))
                    .map(String::as_str)
            });

            match resolve_arkts_callee(
                &file_id,
                caller.owner_component.as_deref(),
                raw_name,
                effective_hint,
                rf.line,
                &imported_targets,
                &by_file_name,
                &by_file_owner_name,
                &by_owner_name,
                &by_global_name,
                &mut base.diagnostics,
            ) {
                ArkTsCallResolution::Resolved {
                    target_id,
                    confidence,
                    reason,
                } => {
                    if existing_edge_triples.contains(&(
                        TsEdgeKind::Calls,
                        Some(caller.id.clone()),
                        target_id.clone(),
                    )) {
                        continue;
                    }
                    let agg = resolved_calls
                        .entry((caller.id.clone(), target_id))
                        .or_insert_with(|| CallAgg {
                            first_line: rf.line,
                            lines: Vec::new(),
                            call_count: 0,
                            callee: raw_name.to_string(),
                            confidence,
                            reason,
                        });
                    agg.call_count += 1;
                    if rf.line < agg.first_line {
                        agg.first_line = rf.line;
                    }
                    if !agg.lines.contains(&rf.line) {
                        agg.lines.push(rf.line);
                    }
                    if confidence > agg.confidence {
                        agg.confidence = confidence;
                        agg.reason = reason;
                    }
                }
                ArkTsCallResolution::Ambiguous { candidates, reason } => {
                    call_evidence.record(UnresolvedCallRecord {
                        caller_id: caller.id.clone(),
                        line: rf.line,
                        column: 0,
                        expression: raw_name.to_string(),
                        reason,
                        candidate_basis: Some("ambiguous_symbol_name"),
                        candidate_ids: candidates,
                        receiver: receiver_from_dotted_callee(raw_name),
                    });
                }
                ArkTsCallResolution::Unresolved => {
                    // 跳过通用原型/链式方法及未命中的框架 helper（如 this.getUIContext），仅记录真实未确认调用。
                    let method_tail = raw_name.rsplit('.').next().unwrap_or(raw_name);
                    if !is_common_chain_or_proto_method(method_tail)
                        && raw_name != "this.getUIContext"
                    {
                        call_evidence.record(UnresolvedCallRecord {
                            caller_id: caller.id.clone(),
                            line: rf.line,
                            column: 0,
                            expression: raw_name.to_string(),
                            reason: if raw_name.contains('.') {
                                "receiver-call-unresolved"
                            } else {
                                "call-target-unresolved"
                            },
                            candidate_basis: None,
                            candidate_ids: Vec::new(),
                            receiver: receiver_from_dotted_callee(raw_name),
                        });
                    }
                }
            }
        }
    }

    for ((source_id, target_id), mut agg) in resolved_calls {
        agg.lines.sort_unstable();
        base.edges.push(TsGraphEdge {
            kind: TsEdgeKind::Calls,
            source: Some(source_id),
            target: target_id,
            properties: Some(serde_json::json!({
                "line": agg.first_line,
                "lines": agg.lines,
                "callCount": agg.call_count,
                "callee": agg.callee,
                "confidence": agg.confidence,
                "reason": agg.reason,
            })),
        });
    }

    // 与 build_ts_graph 阶段已有的 unresolvedCalls 安全合并并重建反向索引。
    call_evidence.attach_to_ts_nodes(&mut base.nodes);
}

#[allow(clippy::too_many_arguments)]
fn resolve_arkts_callee(
    file_id: &str,
    owner_component: Option<&str>,
    raw_name: &str,
    receiver_type_hint: Option<&str>,
    line: usize,
    imported_targets: &BTreeMap<(String, String), String>,
    by_file_name: &BTreeMap<(String, String), Vec<ArkTsTarget>>,
    by_file_owner_name: &BTreeMap<(String, String, String), Vec<ArkTsTarget>>,
    by_owner_name: &BTreeMap<(String, String), Vec<ArkTsTarget>>,
    by_global_name: &BTreeMap<String, Vec<ArkTsTarget>>,
    diagnostics: &mut Vec<serde_json::Value>,
) -> ArkTsCallResolution {
    // 0.5) 显式类型注解/单次 `new` 构造接收者（如 `this.service.run()`）。
    if let Some(hint_type) = receiver_type_hint {
        let method = raw_name.rsplit('.').next().unwrap_or(raw_name);
        if let Some(matches) = by_file_owner_name.get(&(
            file_id.to_string(),
            hint_type.to_string(),
            method.to_string(),
        )) {
            if matches.len() == 1 {
                return ArkTsCallResolution::Resolved {
                    target_id: matches[0].id.clone(),
                    confidence: 0.86,
                    reason: "arkts-typed-receiver-method",
                };
            }
        }
        if let Some(target_file_id) =
            imported_targets.get(&(file_id.to_string(), hint_type.to_string()))
        {
            if let Some(matches) = by_file_owner_name.get(&(
                target_file_id.clone(),
                hint_type.to_string(),
                method.to_string(),
            )) {
                if matches.len() == 1 {
                    return ArkTsCallResolution::Resolved {
                        target_id: matches[0].id.clone(),
                        confidence: 0.86,
                        reason: "arkts-typed-receiver-method",
                    };
                }
            }
        }
        // 全仓唯一 owner+method 兜底，覆盖跨文件未直接命名导入的类型接收者。
        if let Some(matches) = by_owner_name.get(&(hint_type.to_string(), method.to_string())) {
            if matches.len() == 1 {
                return ArkTsCallResolution::Resolved {
                    target_id: matches[0].id.clone(),
                    confidence: 0.78,
                    reason: "arkts-typed-receiver-method-unique",
                };
            }
        }
    }

    // 1. this.<method>()：仅在当前 ArkTS 组件内匹配。
    if let Some(member) = raw_name.strip_prefix("this.") {
        if !member.contains('.') {
            let method = member;
            if let Some(comp) = owner_component {
                if let Some(matches) = by_file_owner_name.get(&(
                    file_id.to_string(),
                    comp.to_string(),
                    method.to_string(),
                )) {
                    if matches.len() == 1 {
                        return ArkTsCallResolution::Resolved {
                            target_id: matches[0].id.clone(),
                            confidence: CONFIDENCE_THIS_METHOD,
                            reason: "arkts-this-component-method-call",
                        };
                    }
                    if matches.len() > 1 {
                        return ArkTsCallResolution::Ambiguous {
                            candidates: matches.iter().map(|m| m.id.clone()).collect(),
                            reason: "multiple-component-methods-match",
                        };
                    }
                }
            }
        }
        return ArkTsCallResolution::Unresolved;
    }

    // 2. 成员调用 Prefix.method（例如 Logger.info）。
    if let Some((prefix, rest)) = raw_name.split_once('.') {
        let method = rest.rsplit('.').next().unwrap_or(rest);
        if let Some(target_file_id) =
            imported_targets.get(&(file_id.to_string(), prefix.to_string()))
        {
            if let Some(owned) = by_file_owner_name.get(&(
                target_file_id.clone(),
                prefix.to_string(),
                method.to_string(),
            )) {
                if owned.len() == 1 {
                    return ArkTsCallResolution::Resolved {
                        target_id: owned[0].id.clone(),
                        confidence: CONFIDENCE_IMPORTED_CALL,
                        reason: "arkts-imported-callee-call",
                    };
                }
                if owned.len() > 1 {
                    return ArkTsCallResolution::Ambiguous {
                        candidates: owned.iter().map(|m| m.id.clone()).collect(),
                        reason: "multiple-imported-members-match",
                    };
                }
            }
            if let Some(any_in_file) =
                by_file_name.get(&(target_file_id.clone(), method.to_string()))
            {
                if any_in_file.len() == 1 {
                    return ArkTsCallResolution::Resolved {
                        target_id: any_in_file[0].id.clone(),
                        confidence: CONFIDENCE_IMPORTED_CALL,
                        reason: "arkts-imported-callee-call",
                    };
                }
                if any_in_file.len() > 1 {
                    return ArkTsCallResolution::Ambiguous {
                        candidates: any_in_file.iter().map(|m| m.id.clone()).collect(),
                        reason: "multiple-imported-members-match",
                    };
                }
            }
        }
        if let Some(owned) =
            by_file_owner_name.get(&(file_id.to_string(), prefix.to_string(), method.to_string()))
        {
            if owned.len() == 1 {
                return ArkTsCallResolution::Resolved {
                    target_id: owned[0].id.clone(),
                    confidence: CONFIDENCE_SAME_FILE_MEMBER,
                    reason: "arkts-same-file-member-call",
                };
            }
            if owned.len() > 1 {
                return ArkTsCallResolution::Ambiguous {
                    candidates: owned.iter().map(|m| m.id.clone()).collect(),
                    reason: "multiple-same-file-members-match",
                };
            }
        }
        return ArkTsCallResolution::Unresolved;
    }

    // 3. 导入的裸调用（如 Second({...})、formatLog(...)、导入的 @Builder）。
    if let Some(target_file_id) = imported_targets.get(&(file_id.to_string(), raw_name.to_string()))
    {
        if let Some(matches) = by_file_name.get(&(target_file_id.clone(), raw_name.to_string())) {
            if let Some(picked) = pick_preferred_target(matches) {
                let (conf, reason) = match picked.arkts_kind.as_deref() {
                    Some("component") => {
                        (CONFIDENCE_CHILD_COMPONENT, "arkts-child-component-render")
                    }
                    Some("builder" | "extend" | "styles") => {
                        (CONFIDENCE_BUILDER_CALL, "arkts-builder-call")
                    }
                    _ => (CONFIDENCE_IMPORTED_CALL, "arkts-imported-callee-call"),
                };
                return ArkTsCallResolution::Resolved {
                    target_id: picked.id.clone(),
                    confidence: conf,
                    reason,
                };
            }
            if matches.len() > 1 {
                return ArkTsCallResolution::Ambiguous {
                    candidates: matches.iter().map(|m| m.id.clone()).collect(),
                    reason: "multiple-imported-symbols-match",
                };
            }
        }
    }

    // 4. 同文件自定义组件 / @Builder / 函数调用。
    if let Some(matches) = by_file_name.get(&(file_id.to_string(), raw_name.to_string())) {
        if let Some(picked) = pick_preferred_target(matches) {
            let (conf, reason) = match picked.arkts_kind.as_deref() {
                Some("component") => (CONFIDENCE_CHILD_COMPONENT, "arkts-child-component-render"),
                Some("builder" | "extend" | "styles") => {
                    (CONFIDENCE_BUILDER_CALL, "arkts-builder-call")
                }
                _ => (CONFIDENCE_SAME_FILE_CALL, "arkts-same-file-call"),
            };
            return ArkTsCallResolution::Resolved {
                target_id: picked.id.clone(),
                confidence: conf,
                reason,
            };
        }
        if matches.len() > 1 {
            return ArkTsCallResolution::Ambiguous {
                candidates: matches.iter().map(|m| m.id.clone()).collect(),
                reason: "multiple-same-file-symbols-match",
            };
        }
    }

    // 5. 全仓唯一匹配兜底（忽略通用链式/原型方法）；多个候选则报歧义且不出边。
    if is_common_chain_or_proto_method(raw_name) {
        return ArkTsCallResolution::Unresolved;
    }
    if let Some(matches) = by_global_name.get(raw_name) {
        if matches.len() == 1 {
            return ArkTsCallResolution::Resolved {
                target_id: matches[0].id.clone(),
                confidence: CONFIDENCE_UNIQUE_PROJECT,
                reason: "arkts-unique-project-callee",
            };
        }
        if matches.len() > 1 {
            diagnostics.push(serde_json::json!({
                "kind": "arkts-call-ambiguous",
                "severity": "info",
                "source": file_id,
                "callee": raw_name,
                "line": line,
                "candidateCount": matches.len(),
                "reason": "multiple-symbols-match-callee",
            }));
            return ArkTsCallResolution::Ambiguous {
                candidates: matches.iter().map(|m| m.id.clone()).collect(),
                reason: "multiple-symbols-match-callee",
            };
        }
    }

    ArkTsCallResolution::Unresolved
}

fn pick_preferred_target(matches: &[ArkTsTarget]) -> Option<&ArkTsTarget> {
    if matches.len() == 1 {
        return Some(&matches[0]);
    }
    for pref in ["component", "builder", "extend", "styles", "concurrent"] {
        let filtered: Vec<&ArkTsTarget> = matches
            .iter()
            .filter(|m| m.arkts_kind.as_deref() == Some(pref))
            .collect();
        if filtered.len() == 1 {
            return Some(filtered[0]);
        }
    }
    None
}
