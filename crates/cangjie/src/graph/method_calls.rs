//! 方法调用安全确认的纯辅助逻辑：声明事实读取、保守静态分派判定与平台分区。
//!
//! 这里不访问图输出，只接收调用点与候选的声明事实，保证判定条件可单测、
//! 也避免把复杂分派/平台逻辑继续堆进 package_calls.rs。
use super::*;
use crate::extractors::platform::PlatformCondition;
use serde_json::{json, Map, Value};
use std::collections::BTreeSet;

pub(super) type Facts = HashMap<String, Map<String, Value>>;

/// 读取节点已有条件（原始文本由 evidence.rs 写入 facts；白名单求值可重现）。
pub(super) fn condition(facts: &Facts, id: &str) -> PlatformCondition {
    facts
        .get(id)
        .and_then(|f| f.get("condition"))
        .and_then(Value::as_str)
        .map(|raw| PlatformCondition::evaluate(Some(raw)))
        .unwrap_or(PlatformCondition::All)
}

pub(super) fn declared_modifiers(facts: &Facts, id: &str) -> Vec<String> {
    facts
        .get(id)
        .and_then(|f| f.get("declaredModifiers"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect()
}

/// 仅当接收者类型是封闭 class/struct 时才可能证明静态分派；其余全部返回原因供候选保守保留。
///
/// 仓颉中 `struct` 与非 `open`/`abstract`/`sealed`/`redef` 的 `class` 不能再被继承，
/// 即使 `declaredBases` 非空（例如 `class W <: InterfaceA & InterfaceB`），
/// 变量的静态类型仍唯一决定动态类型；`interface` 与可继承类型一律拒绝。
/// `declaredBases` 带来的继承重载/默认方法冲突由 package_calls 的继承链检查另行保守阻断。
pub(super) fn type_is_closed(
    facts: &Facts,
    type_id: &str,
    type_props: &Value,
) -> Result<(), &'static str> {
    let kind = type_props["symbolKind"].as_str().unwrap_or("");
    if !matches!(kind, "class" | "struct") {
        return Err("receiver_type_not_class_or_struct");
    }
    if !facts.contains_key(type_id) {
        return Err("receiver_type_facts_missing");
    }
    if facts
        .get(type_id)
        .and_then(|f| f.get("declaredModifiersUnknown"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return Err("receiver_type_modifier_unknown");
    }
    if declared_modifiers(facts, type_id)
        .iter()
        .any(|m| matches!(m.as_str(), "open" | "abstract" | "sealed" | "redef"))
    {
        return Err("receiver_type_open_or_abstract");
    }
    Ok(())
}

/// 方法自身必须无 open/override/abstract/static 等未证明静态分派的修饰符，
/// 且有函数体、非 FFI 标记、可见性已知。
pub(super) fn method_is_static_safe(
    facts: &Facts,
    target_id: &str,
    target_props: &Value,
) -> Result<(), &'static str> {
    if target_props["declarationOnly"] == true {
        return Err("method_declaration_only");
    }
    if target_props["abiMarker"].is_string()
        || facts
            .get(target_id)
            .and_then(|f| f.get("abiMarker"))
            .is_some()
    {
        return Err("method_ffi_marker");
    }
    if facts
        .get(target_id)
        .and_then(|f| f.get("declaredModifiersUnknown"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return Err("method_modifier_unknown");
    }
    if facts
        .get(target_id)
        .and_then(|f| f.get("typeParameters"))
        .and_then(Value::as_array)
        .is_some_and(|items| !items.is_empty())
    {
        return Err("method_generic_not_proven");
    }
    if declared_modifiers(facts, target_id).iter().any(|m| {
        matches!(
            m.as_str(),
            "open" | "override" | "abstract" | "redef" | "static" | "unsafe" | "const"
        )
    }) {
        return Err("method_modifier_not_proven_static");
    }
    match target_props["visibility"].as_str() {
        Some("public" | "internal" | "protected" | "private") => Ok(()),
        _ => Err("method_visibility_unknown"),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum VisibilityDecision {
    /// 声明与调用上下文足以证明可见。
    Visible,
    /// 明确不可见（例如另一 owner 的 private 成员），可安全排除。
    Excluded,
    /// 语义可能受继承/子包/未知修饰影响，无法排除也不能确认。
    Uncertain,
}

/// 可见性判定：未知一律 Uncertain；private 仅在非同 owner 时明确排除，
/// 同 owner 但跨文件仍保守 Uncertain；internal/protected 跨作用域保守 Uncertain。
pub(super) fn visibility_disposition(
    target_props: &Value,
    caller_props: &Value,
    caller_file: &str,
    same_scope: bool,
) -> VisibilityDecision {
    let same_owner = target_props["ownerName"].is_string()
        && target_props["ownerName"] == caller_props["ownerName"];
    let same_file = target_props["sourcePath"].as_str() == Some(caller_file);
    match target_props["visibility"].as_str() {
        Some("public") => VisibilityDecision::Visible,
        Some("internal") => {
            if same_scope {
                VisibilityDecision::Visible
            } else {
                VisibilityDecision::Uncertain
            }
        }
        Some("protected") => {
            if same_owner && same_file {
                VisibilityDecision::Visible
            } else {
                VisibilityDecision::Uncertain
            }
        }
        Some("private") => {
            if same_owner && same_file {
                VisibilityDecision::Visible
            } else if same_owner {
                VisibilityDecision::Uncertain
            } else {
                VisibilityDecision::Excluded
            }
        }
        _ => VisibilityDecision::Uncertain,
    }
}

/// 兼容旧调用点：只有明确可见才返回 true。
#[allow(dead_code)]
pub(super) fn visibility_proven(
    target_props: &Value,
    caller_props: &Value,
    caller_file: &str,
    same_scope: bool,
) -> bool {
    visibility_disposition(target_props, caller_props, caller_file, same_scope)
        == VisibilityDecision::Visible
}

#[derive(Clone, Debug)]
pub(super) struct CandidateCond {
    pub id: String,
    pub condition: PlatformCondition,
    pub safe: Result<(), &'static str>,
}

#[derive(Clone, Debug)]
pub(super) struct PartitionOutcome {
    /// 具体平台名；`<other>` 代表未命名平台集合（仅 caller 无条件时出现）。
    pub platforms: Vec<String>,
    /// confirmed / candidate / unresolved / inactive
    pub status: &'static str,
    pub target_ids: Vec<String>,
    pub reason: &'static str,
}

#[derive(Clone, Debug)]
pub(super) struct ConfirmedBinding {
    pub target_id: String,
    /// 空表示所有平台（仅当 caller/binding 均无条件且全部平台确认同一目标）。
    pub platforms: Vec<String>,
    /// 显式平台范围（caller 或声明带条件）时仍需在边与报告上保留。
    pub platform_scoped: bool,
}

#[derive(Clone, Debug)]
pub(super) struct PlatformPlan {
    pub partitions: Vec<PartitionOutcome>,
    pub confirmed: Vec<ConfirmedBinding>,
    /// 是否仍有未确认的平台分区需要保留调用点候选。
    pub residual: bool,
    /// caller/类型/任一候选条件含未知表达式时为 false，禁止确认。
    pub ok: bool,
    pub reason: &'static str,
}

impl PlatformPlan {
    fn rejected(reason: &'static str) -> Self {
        Self {
            partitions: Vec::new(),
            confirmed: Vec::new(),
            residual: true,
            ok: false,
            reason,
        }
    }
}

fn is_active(cond: &PlatformCondition, key: &str) -> bool {
    match cond {
        PlatformCondition::All => true,
        PlatformCondition::Known(set) => key != "<other>" && set.contains(key),
        PlatformCondition::Unknown(_) => false,
    }
}

/// 按平台对候选目标分区并给出可证明的平台级确认。
///
/// - caller 有 Known 集合时只考虑该集合内的平台；
/// - caller 无条件时考虑所有声明出现的平台名 + `<other>`；
/// - 条件未知、复杂表达式一律不确认（ok=false）；
/// - 单平台仅一个候选且安全才 confirmed；多候选/安全失败/unresolved 保留 residual。
pub(super) fn plan_platforms(
    caller: &PlatformCondition,
    binding: &PlatformCondition,
    candidates: &[CandidateCond],
) -> PlatformPlan {
    if caller.is_unknown() || binding.is_unknown() {
        return PlatformPlan::rejected("platform_condition_unknown");
    }
    if candidates.iter().any(|c| c.condition.is_unknown()) {
        return PlatformPlan::rejected("candidate_platform_condition_unknown");
    }
    if caller.is_empty_known() || binding.is_empty_known() {
        return PlatformPlan::rejected("platform_condition_empty");
    }
    let mut named = BTreeSet::new();
    for cond in std::iter::once(caller)
        .chain(std::iter::once(binding))
        .chain(candidates.iter().map(|c| &c.condition))
    {
        if let Some(set) = cond.platforms() {
            named.extend(set.iter().cloned());
        }
    }
    let keys: Vec<String> = match caller.platforms() {
        Some(set) => set.iter().cloned().collect(),
        None => {
            let mut keys: Vec<String> = named.iter().cloned().collect();
            keys.push("<other>".into());
            keys
        }
    };

    let mut partitions = Vec::new();
    for key in &keys {
        if !is_active(caller, key) {
            partitions.push(PartitionOutcome {
                platforms: vec![key.clone()],
                status: "inactive",
                target_ids: Vec::new(),
                reason: "caller_condition_inactive",
            });
            continue;
        }
        if !is_active(binding, key) {
            partitions.push(PartitionOutcome {
                platforms: vec![key.clone()],
                status: "unresolved",
                target_ids: Vec::new(),
                reason: "receiver_type_unavailable_on_platform",
            });
            continue;
        }
        let active: Vec<&CandidateCond> = candidates
            .iter()
            .filter(|c| is_active(&c.condition, key))
            .collect();
        match active.as_slice() {
            [] => partitions.push(PartitionOutcome {
                platforms: vec![key.clone()],
                status: "unresolved",
                target_ids: Vec::new(),
                reason: "no_candidate_on_platform",
            }),
            [one] => match &one.safe {
                Ok(()) => partitions.push(PartitionOutcome {
                    platforms: vec![key.clone()],
                    status: "confirmed",
                    target_ids: vec![one.id.clone()],
                    reason: "unique_static_candidate_on_platform",
                }),
                Err(reason) => partitions.push(PartitionOutcome {
                    platforms: vec![key.clone()],
                    status: "candidate",
                    target_ids: vec![one.id.clone()],
                    reason,
                }),
            },
            many => partitions.push(PartitionOutcome {
                platforms: vec![key.clone()],
                status: "candidate",
                target_ids: many.iter().map(|c| c.id.clone()).collect(),
                reason: "multiple_candidates_on_platform",
            }),
        }
    }

    // 合并相邻/相同结果的平台，并对 `<other>` 的补集语义保持保守：
    // 无法用有限平台数组表达的 confirmed(<other>) 若不能升级为全平台确认，
    // 则降级为 candidate/residual，避免把补集误报成全局确认。
    let all_confirmed_same_target = partitions.iter().all(|p| p.status == "confirmed")
        && partitions
            .first()
            .map(|first| partitions.iter().all(|p| p.target_ids == first.target_ids))
            .unwrap_or(false);
    let mut confirmed: Vec<ConfirmedBinding> = Vec::new();
    let mut residual = false;
    if all_confirmed_same_target && !partitions.is_empty() {
        let target = partitions[0].target_ids[0].clone();
        // named 为空且出现 <other> 说明条件全是无条件，确认覆盖所有平台；
        // 否则条件存在，把确认范围显式记录为具体平台列表，禁止混成全局确认。
        let named_empty = named.is_empty();
        if named_empty {
            confirmed.push(ConfirmedBinding {
                target_id: target,
                platforms: Vec::new(),
                platform_scoped: false,
            });
        } else {
            let mut platforms: Vec<String> = partitions
                .iter()
                .flat_map(|p| p.platforms.iter().cloned())
                .filter(|p| p != "<other>")
                .collect();
            platforms.sort();
            platforms.dedup();
            confirmed.push(ConfirmedBinding {
                target_id: target,
                platforms,
                platform_scoped: true,
            });
        }
    } else {
        // 多目标/部分确认：逐目标收集 named 平台确认。
        let mut by_target: std::collections::BTreeMap<String, Vec<String>> =
            std::collections::BTreeMap::new();
        for p in &partitions {
            if p.status == "confirmed" {
                if let Some(target) = p.target_ids.first() {
                    for key in &p.platforms {
                        if key == "<other>" {
                            residual = true;
                            continue;
                        }
                        by_target
                            .entry(target.clone())
                            .or_default()
                            .push(key.clone());
                    }
                }
            } else if p.status != "inactive" {
                residual = true;
            }
        }
        for (target, mut platforms) in by_target {
            platforms.sort();
            platforms.dedup();
            confirmed.push(ConfirmedBinding {
                target_id: target,
                platforms,
                platform_scoped: true,
            });
        }
    }
    // 若存在任何非 inactive/confirmed 分区，或 confirmed 未覆盖全部命名平台，
    // 需保留残留站点（平台级部分确认）。
    if partitions.iter().any(|p| p.status != "confirmed") {
        residual = true;
    }
    if !confirmed.is_empty() && residual {
        // `<other>` confirmed 但其他平台 candidate 的情况：不能把补集表达成有限数组；
        // 只有其他平台也全 confirmed 时才保留，否则上面已无 by_target entry。
    }
    PlatformPlan {
        partitions,
        confirmed,
        residual,
        ok: true,
        reason: if residual {
            "partial_platform_binding"
        } else {
            "platform_binding_complete"
        },
    }
}

/// 方法确认尝试结果。
pub(super) enum Attempt {
    /// 条件不足/不安全，保留原候选逻辑并记录阻断理由与可选平台分区。
    NotConfirmed {
        reason: &'static str,
        partitions: Option<Vec<PartitionOutcome>>,
    },
    /// 所有相关平台均已证明唯一定向，调用点应从 unresolvedCalls 移除。
    FullyConfirmed,
    /// 部分平台确认；边已产出，其余分区保留为候选/未解析。
    PartiallyConfirmed {
        residual_ids: Vec<String>,
        partitions: Vec<PartitionOutcome>,
    },
}

/// 尝试为显式 receiver 或直接 this 方法调用生成已证明的 CALLS 边。
///
/// 条件严格限制为：接收者类型声明唯一且封闭（非 interface/open/abstract/sealed/redef）、
/// 目标方法唯一且参数个数/形式固定、可见性可证明、条件白名单可求值；任一未知
/// 都返回 NotConfirmed，由调用方按旧保守候选保留。
#[allow(clippy::too_many_arguments)]
pub(super) fn attempt_confirmation(
    edges: &mut Vec<GraphEdge>,
    facts: &Facts,
    caller: &GraphNode,
    caller_file: &str,
    same_scope: bool,
    type_node: &GraphNode,
    group: &[&GraphNode],
    site: &Value,
    receiver_kind: &str,
    receiver_type: &str,
    receiver_binding: &Value,
    incomplete_conflict: bool,
    inheritance_blocked: Option<&'static str>,
) -> Attempt {
    if incomplete_conflict {
        return Attempt::NotConfirmed {
            reason: "incomplete_analysis_or_missing_conflict",
            partitions: None,
        };
    }
    if let Some(reason) = inheritance_blocked {
        return Attempt::NotConfirmed {
            reason,
            partitions: None,
        };
    }
    let arg_form_unknown = site["argumentFormUnknown"] == true;
    let arg_count = site["argumentCount"].as_u64();
    let Some(arg_count) = arg_count.filter(|_| !arg_form_unknown) else {
        return Attempt::NotConfirmed {
            reason: "argument_form_or_count_unknown",
            partitions: None,
        };
    };
    let type_closed = type_is_closed(facts, &type_node.id, &type_node.properties);
    let mut matching: Vec<(&GraphNode, Result<(), &'static str>)> = Vec::new();
    let mut blocked: Option<&'static str> = None;
    for target in group {
        let props = &target.properties;
        if props["symbolKind"].as_str() != Some("method") {
            blocked.get_or_insert("non_method_group_member");
            continue;
        }
        if props["ownerName"].as_str() != Some(type_node.label.as_str()) {
            blocked.get_or_insert("owner_mismatch");
            continue;
        }
        // 先用声明 arity 排除；无法排除时才看可见性是否不确定。
        let fixed = facts
            .get(&target.id)
            .is_some_and(|f| f.contains_key("signature") && !f.contains_key("hasNamedParameters"))
            && props["arity"].is_number();
        if fixed && props["arity"].as_u64() != Some(arg_count) {
            continue;
        }
        match visibility_disposition(props, &caller.properties, caller_file, same_scope) {
            VisibilityDecision::Excluded => continue,
            VisibilityDecision::Uncertain => {
                blocked.get_or_insert("visibility_not_proven");
                continue;
            }
            VisibilityDecision::Visible => {}
        }
        if !fixed {
            blocked.get_or_insert("argument_or_signature_unknown");
            continue;
        }
        let safe = type_closed.and_then(|_| method_is_static_safe(facts, &target.id, props));
        matching.push((target, safe));
    }
    if let Some(reason) = blocked {
        return Attempt::NotConfirmed {
            reason,
            partitions: None,
        };
    }
    if matching.is_empty() {
        return Attempt::NotConfirmed {
            reason: "no_matching_visible_signature",
            partitions: None,
        };
    }
    let caller_cond = condition(facts, &caller.id);
    let type_cond = condition(facts, &type_node.id);
    let candidate_conds: Vec<CandidateCond> = matching
        .iter()
        .map(|(target, safe)| CandidateCond {
            id: target.id.clone(),
            condition: condition(facts, &target.id),
            safe: safe.clone(),
        })
        .collect();
    let has_conditions = !caller_cond.is_all()
        || !type_cond.is_all()
        || candidate_conds.iter().any(|c| !c.condition.is_all());
    let plan = plan_platforms(&caller_cond, &type_cond, &candidate_conds);
    let partitions = (plan.ok && has_conditions).then(|| plan.partitions.clone());
    if !plan.ok {
        return Attempt::NotConfirmed {
            reason: plan.reason,
            partitions,
        };
    }
    if plan.confirmed.is_empty() {
        return Attempt::NotConfirmed {
            reason: plan.reason,
            partitions,
        };
    }
    for binding in &plan.confirmed {
        let Some((target, _)) = matching
            .iter()
            .find(|(target, _)| target.id == binding.target_id)
        else {
            continue;
        };
        let basis = vec![
            match receiver_kind {
                "this" => "direct_this_receiver",
                "local_constructor_initializer" => "local_constructor_initializer",
                "explicit_return_type" => "explicit_return_type_annotation",
                _ => "explicit_receiver_type",
            },
            "unique_type_declaration",
            "unique_method",
            "fixed_arity",
            "visibility_proven",
            "closed_type_no_dynamic_dispatch",
            "platform_proven",
        ];
        // 规则分级，不是实测概率：直接 this 与单跳显式返回类型 0.80，
        // 显式 receiver 类型与直接构造器初始化 0.85。
        let confidence = match receiver_kind {
            "this" | "explicit_return_type" => 0.80,
            _ => 0.85,
        };
        let mut props = json!({
            "reason": "cangjie-method-call",
            "confidence": confidence,
            "confidenceBasis": "rule_grade_not_probability",
            "dispatch": "static_unique",
            "bindingBasis": basis,
            "receiverKind": receiver_kind,
            "receiverType": receiver_type,
            "receiverTypeOwner": type_node.label,
            "receiverTypeFile": type_node.properties["sourcePath"],
            "receiverTypeLine": type_node.properties["lineStart"],
            "receiverBindingLine": receiver_binding["line"],
            "receiverBindingFile": receiver_binding["file"],
            "line": site["line"],
            "column": site["column"],
            "expression": site["expression"],
        });
        if binding.platform_scoped {
            props["platforms"] = json!(binding.platforms);
            props["platformBasis"] = json!("condition_intersection");
        } else {
            props["platformBasis"] = json!("unconditional");
        }
        edges.push(GraphEdge {
            kind: EdgeKind::Calls,
            source_id: caller.id.clone(),
            target_id: target.id.clone(),
            properties: props,
        });
    }
    if !plan.residual {
        return Attempt::FullyConfirmed;
    }
    // 未确认的平台分区（candidate 或 unresolved）保留候选：unresolved 分区虽无
    // 当前平台活跃目标，但该调用点在其他平台仍可能绑定到同名候选，必须保守计入
    // 候选而非消失；平台维度由 platformPartitions 精确区分。
    let all_matching: Vec<String> = matching
        .iter()
        .map(|(target, _)| target.id.clone())
        .collect();
    let mut residual_ids: Vec<String> = Vec::new();
    for p in &plan.partitions {
        if matches!(p.status, "candidate" | "unresolved") {
            if p.target_ids.is_empty() {
                residual_ids.extend(all_matching.iter().cloned());
            } else {
                residual_ids.extend(p.target_ids.iter().cloned());
            }
        }
    }
    residual_ids.sort();
    residual_ids.dedup();
    Attempt::PartiallyConfirmed {
        residual_ids,
        partitions: plan.partitions,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cond(raw: Option<&str>) -> PlatformCondition {
        PlatformCondition::evaluate(raw)
    }

    fn candidate(id: &str, raw: Option<&str>, safe: bool) -> CandidateCond {
        CandidateCond {
            id: id.into(),
            condition: cond(raw),
            safe: if safe { Ok(()) } else { Err("unsafe") },
        }
    }

    #[test]
    fn unconditional_unique_confirms_universally() {
        let plan = plan_platforms(
            &PlatformCondition::All,
            &PlatformCondition::All,
            &[candidate("a", None, true)],
        );
        assert!(plan.ok);
        assert!(!plan.residual);
        assert_eq!(plan.confirmed.len(), 1);
        assert_eq!(plan.confirmed[0].target_id, "a");
        assert!(plan.confirmed[0].platforms.is_empty());
    }

    #[test]
    fn conditional_unique_confirms_only_its_platform() {
        let plan = plan_platforms(
            &PlatformCondition::All,
            &PlatformCondition::All,
            &[candidate("linux", Some("@When[os == \"Linux\"]"), true)],
        );
        assert!(plan.ok);
        assert!(plan.residual);
        assert_eq!(plan.confirmed.len(), 1);
        assert_eq!(plan.confirmed[0].platforms, vec!["Linux"]);
        assert!(plan
            .partitions
            .iter()
            .any(|p| p.platforms == vec!["<other>"] && p.status == "unresolved"));
    }

    #[test]
    fn platform_split_confirms_each_and_keeps_other_residual() {
        let plan = plan_platforms(
            &PlatformCondition::All,
            &PlatformCondition::All,
            &[
                candidate("linux", Some("@When[os == \"Linux\"]"), true),
                candidate("win", Some("@When[os == \"Windows\"]"), true),
            ],
        );
        assert!(plan.ok);
        assert!(plan.residual);
        assert_eq!(plan.confirmed.len(), 2);
        assert_eq!(plan.confirmed[0].target_id, "linux");
        assert_eq!(plan.confirmed[1].target_id, "win");
    }

    #[test]
    fn caller_platform_restricts_confirmation() {
        let plan = plan_platforms(
            &cond(Some("@When[os == \"Linux\"]")),
            &PlatformCondition::All,
            &[candidate("a", None, true)],
        );
        assert!(plan.ok);
        assert!(!plan.residual);
        assert_eq!(plan.confirmed.len(), 1);
        assert_eq!(plan.confirmed[0].platforms, vec!["Linux"]);
    }

    #[test]
    fn unknown_conditions_never_confirm() {
        let plan = plan_platforms(
            &cond(Some("@When[arch == \"arm64\"]")),
            &PlatformCondition::All,
            &[candidate("a", None, true)],
        );
        assert!(!plan.ok);
        assert!(plan.confirmed.is_empty());
        let plan = plan_platforms(
            &PlatformCondition::All,
            &PlatformCondition::All,
            &[candidate("a", Some("@When[os != \"Linux\"]"), true)],
        );
        assert!(!plan.ok);
    }

    fn closed_facts(modifiers: &[&str], bases: &[&str]) -> Facts {
        let mut fact = Map::new();
        if !modifiers.is_empty() {
            fact.insert("declaredModifiers".into(), json!(modifiers));
        }
        if !bases.is_empty() {
            fact.insert("declaredBases".into(), json!(bases));
        }
        let mut facts = Facts::new();
        facts.insert("t".into(), fact);
        facts
    }

    #[test]
    fn closed_class_or_struct_with_interface_bases_is_static_safe() {
        let props = json!({"symbolKind": "class"});
        assert_eq!(
            type_is_closed(&closed_facts(&[], &["<: InterfaceA"]), "t", &props),
            Ok(())
        );
        assert_eq!(
            type_is_closed(
                &closed_facts(&[], &["<: InterfaceA & InterfaceB"]),
                "t",
                &props
            ),
            Ok(())
        );
        let struct_props = json!({"symbolKind": "struct"});
        assert_eq!(
            type_is_closed(&closed_facts(&[], &["<: Drawable"]), "t", &struct_props),
            Ok(())
        );
    }

    #[test]
    fn open_abstract_sealed_redef_and_interface_stay_non_confirmed() {
        let class_props = json!({"symbolKind": "class"});
        for modifier in ["open", "abstract", "sealed", "redef"] {
            assert_eq!(
                type_is_closed(
                    &closed_facts(&[modifier], &["<: InterfaceA"]),
                    "t",
                    &class_props
                ),
                Err("receiver_type_open_or_abstract"),
                "modifier {modifier} must stay non-confirmed"
            );
            assert_eq!(
                type_is_closed(&closed_facts(&[modifier], &[]), "t", &class_props),
                Err("receiver_type_open_or_abstract")
            );
        }
        for kind in ["interface", "enum", "function"] {
            assert_eq!(
                type_is_closed(&closed_facts(&[], &[]), "t", &json!({"symbolKind": kind})),
                Err("receiver_type_not_class_or_struct")
            );
        }
        assert_eq!(
            type_is_closed(&Facts::new(), "t", &class_props),
            Err("receiver_type_facts_missing")
        );
    }

    #[test]
    fn unknown_modifier_tokens_conservatively_reject_closed_type() {
        let mut facts = Facts::new();
        facts.insert(
            "t".into(),
            Map::from_iter([("declaredModifiersUnknown".to_string(), json!(true))]),
        );
        assert_eq!(
            type_is_closed(&facts, "t", &json!({"symbolKind": "class"})),
            Err("receiver_type_modifier_unknown")
        );
        facts.insert(
            "m".into(),
            Map::from_iter([("declaredModifiersUnknown".to_string(), json!(true))]),
        );
        assert_eq!(
            method_is_static_safe(&facts, "m", &json!({"visibility": "public"})),
            Err("method_modifier_unknown")
        );
    }

    #[test]
    fn unsafe_or_multiple_candidates_stay_residual() {
        let plan = plan_platforms(
            &PlatformCondition::All,
            &PlatformCondition::All,
            &[candidate("a", None, false)],
        );
        assert!(plan.ok);
        assert!(plan.residual);
        assert!(plan.confirmed.is_empty());
        let plan = plan_platforms(
            &PlatformCondition::All,
            &PlatformCondition::All,
            &[candidate("a", None, true), candidate("b", None, true)],
        );
        assert!(plan.ok);
        assert!(plan.residual);
        assert!(plan.confirmed.is_empty());
    }
}
