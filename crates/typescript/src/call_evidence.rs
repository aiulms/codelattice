//! 共享的 `callEvidence.v1` 调用证据收集与节点挂载辅助模块。
//!
//! 供 TypeScript、JavaScript 与 ArkTS 复用，输出结构与仓颉适配及
//! `crates/cli/src/mcp_server/call_evidence.rs` 完全对齐：
//! - 调用者节点写入 `properties.unresolvedCalls`（前向预览最多 12 个候选，单调用者最多 64 条）
//! - 候选目标节点写入 `properties.possibleCallerIds` 与 `properties.additionalCallerOffsets`
//!   （反向索引最多覆盖前 64 个合法候选，避免大仓爆体积）
//! - 所有写入 `candidateIds` / `possibleCallerIds` / `additionalCallerOffsets` 的 ID
//!   必须存在于最终节点集合内，禁止悬空引用。

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{json, Value};

/// 前向站点预览 `candidateIds` 最多保留的候选数量（与仓颉保持一致）。
pub const MAX_PREVIEW_CANDIDATES: usize = 12;
/// 反向索引 `possibleCallerIds` / `additionalCallerOffsets` 最多覆盖的候选数量。
pub const MAX_INDEX_CANDIDATES: usize = 64;
/// 单个调用者节点最多挂载的 `unresolvedCalls` 条数，优先保留有候选的歧义站点。
pub const MAX_SITES_PER_CALLER: usize = 64;
/// 表达式文本截断长度，防止超大链式调用膨胀图 JSON。
pub const MAX_EXPRESSION_CHARS: usize = 160;

/// 成员/方法调用的接收者证据（供 `CallSiteIndex::site_member` 精确提取成员名）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceiverEvidence {
    /// `"this"` 或 `"unknown"`。
    pub kind: &'static str,
    /// 被调用成员名（如 `run`、`fetchData`）。
    pub member: String,
    /// 非 `this` 接收者变量/表达式名（如 `svc`、`a.b`）。
    pub name: Option<String>,
    /// 若存在显式类型注解提示，记录于此。
    pub type_hint: Option<String>,
}

impl ReceiverEvidence {
    pub fn to_json(&self) -> Value {
        let mut obj = json!({
            "kind": self.kind,
            "member": self.member,
        });
        if let Some(ref name) = self.name {
            obj["name"] = json!(name);
        }
        if let Some(ref ty) = self.type_hint {
            obj["type"] = json!(ty);
        }
        obj
    }
}

/// 从点号调用表达式拆分接收者证据。
///
/// - `this.foo` / `this.a.foo` -> `kind = "this"`, `member = "foo"`
/// - `svc.run` / `a.b.run` -> `kind = "unknown"`, `member = "run"`, `name = "svc"` / `"a.b"`
/// - 裸调用 `helper` -> `None`
pub fn receiver_from_dotted_callee(callee: &str) -> Option<ReceiverEvidence> {
    let trimmed = callee.trim();
    let (prefix, member) = trimmed.rsplit_once('.')?;
    let member = member.trim();
    if member.is_empty() {
        return None;
    }
    if prefix == "this" || prefix.starts_with("this.") {
        Some(ReceiverEvidence {
            kind: "this",
            member: member.to_string(),
            name: None,
            type_hint: None,
        })
    } else {
        let name = prefix.trim();
        Some(ReceiverEvidence {
            kind: "unknown",
            member: member.to_string(),
            name: (!name.is_empty()).then(|| name.to_string()),
            type_hint: None,
        })
    }
}

/// 待挂载到某个调用者节点的一条未确认/歧义调用记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnresolvedCallRecord {
    pub caller_id: String,
    pub line: usize,
    pub column: usize,
    pub expression: String,
    pub reason: &'static str,
    pub candidate_basis: Option<&'static str>,
    pub candidate_ids: Vec<String>,
    pub receiver: Option<ReceiverEvidence>,
}

/// 调用证据收集器，支持在已有节点证据基础上安全合并并构建反向索引。
#[derive(Debug, Default, Clone)]
pub struct CallEvidenceCollector {
    by_caller: BTreeMap<String, Vec<UnresolvedCallRecord>>,
}

impl CallEvidenceCollector {
    pub fn record(&mut self, record: UnresolvedCallRecord) {
        self.by_caller
            .entry(record.caller_id.clone())
            .or_default()
            .push(record);
    }

    pub fn is_empty(&self) -> bool {
        self.by_caller.is_empty()
    }

    /// 便捷挂载到 `TsGraphNode` 切片。
    pub fn attach_to_ts_nodes(&self, nodes: &mut [crate::graph::TsGraphNode]) {
        self.attach_to_properties(nodes, |n| n.id.as_str(), |n| &mut n.properties);
    }

    /// 将收集到的证据合并挂载到任意图节点集合，并重建反向候选索引。
    ///
    /// 注意：为防止 ArkTS 在 `build_ts_graph` 之后调用时重复或丢失原有站点，
    /// 这里会先读取节点上已有的 `unresolvedCalls`，按 `(line, expression, reason)`
    /// 去重合并后再排序截断（优先保留带候选的歧义站点），最后统一重建
    /// `possibleCallerIds` 与 `additionalCallerOffsets`。
    pub fn attach_to_properties<T, FId, FProps>(
        &self,
        nodes: &mut [T],
        id_of: FId,
        mut props_of: FProps,
    ) where
        FId: Fn(&T) -> &str,
        FProps: FnMut(&mut T) -> &mut Value,
    {
        if self.by_caller.is_empty() {
            return;
        }

        let valid_ids: BTreeSet<String> = nodes.iter().map(|n| id_of(n).to_string()).collect();

        // 1. 逐个有新记录的调用者合并新旧站点，过滤悬空 ID，去重并按优先级有界截断。
        let mut updated_callers: BTreeMap<String, Vec<Value>> = BTreeMap::new();
        for node in nodes.iter() {
            let caller_id = id_of(node);
            if !self.by_caller.contains_key(caller_id) {
                continue;
            }
            if !valid_ids.contains(caller_id) {
                continue;
            }
            updated_callers.insert(caller_id.to_string(), Vec::new());
        }

        for node in nodes.iter_mut() {
            let caller_id = id_of(node).to_string();
            let Some(new_records) = self.by_caller.get(&caller_id) else {
                continue;
            };
            if !valid_ids.contains(&caller_id) {
                continue;
            }

            let props = props_of(node);
            let mut merged: BTreeMap<(u64, String, String), Value> = BTreeMap::new();

            // 先保留已有合法站点（例如 ArkTS 阶段合并 build_ts_graph 的证据）。
            if let Some(existing_sites) = props.get("unresolvedCalls").and_then(Value::as_array) {
                for site in existing_sites {
                    let Some(sanitized) = sanitize_existing_site(site, &valid_ids) else {
                        continue;
                    };
                    let key = site_dedupe_key(&sanitized);
                    merged
                        .entry(key)
                        .and_modify(|prev| merge_site_value(prev, &sanitized))
                        .or_insert(sanitized);
                }
            }

            // 合并新增记录。
            for rec in new_records {
                let Some((site, index_ids)) = build_site_value(rec, &valid_ids) else {
                    continue;
                };
                let mut site_with_extra = site;
                if index_ids.len() > MAX_PREVIEW_CANDIDATES {
                    // 临时保存超出预览的合法候选 ID，供后续统一构建反向索引后移除。
                    site_with_extra["_indexOnlyIds"] = json!(&index_ids[MAX_PREVIEW_CANDIDATES..]);
                }
                let key = site_dedupe_key(&site_with_extra);
                merged
                    .entry(key)
                    .and_modify(|prev| merge_site_value(prev, &site_with_extra))
                    .or_insert(site_with_extra);
            }

            // 优先保留有候选的歧义调用，其次按行号、列号、表达式、原因稳定排序后截断。
            let mut sites: Vec<Value> = merged.into_values().collect();
            sites.sort_by(|a, b| {
                let a_has_cands = a["candidateCount"].as_u64().unwrap_or(0) > 0;
                let b_has_cands = b["candidateCount"].as_u64().unwrap_or(0) > 0;
                b_has_cands
                    .cmp(&a_has_cands)
                    .then_with(|| {
                        a["line"]
                            .as_u64()
                            .unwrap_or(0)
                            .cmp(&b["line"].as_u64().unwrap_or(0))
                    })
                    .then_with(|| {
                        a["column"]
                            .as_u64()
                            .unwrap_or(0)
                            .cmp(&b["column"].as_u64().unwrap_or(0))
                    })
                    .then_with(|| {
                        a["expression"]
                            .as_str()
                            .unwrap_or("")
                            .cmp(b["expression"].as_str().unwrap_or(""))
                    })
                    .then_with(|| {
                        a["reason"]
                            .as_str()
                            .unwrap_or("")
                            .cmp(b["reason"].as_str().unwrap_or(""))
                    })
            });
            sites.truncate(MAX_SITES_PER_CALLER);

            if !sites.is_empty() {
                updated_callers.insert(caller_id, sites);
            }
        }

        // 先把合并后的 unresolvedCalls 写回对应调用者节点（暂存 `_indexOnlyIds` 用于反向索引）。
        for node in nodes.iter_mut() {
            let caller_id = id_of(node).to_string();
            if let Some(sites) = updated_callers.remove(&caller_id) {
                let props = ensure_props_object(props_of(node));
                props.insert("unresolvedCalls".to_string(), Value::Array(sites));
            }
        }

        // 2. 基于全图最终 `unresolvedCalls` 统一重建反向索引，并清理临时字段 `_indexOnlyIds`。
        rebuild_reverse_candidate_index(nodes, &valid_ids, id_of, props_of);
    }
}

/// 在节点裁剪（如 ArkTS 移除伪 ArkUI 方法节点）后清理悬空的证据引用并重建反向索引。
pub fn prune_invalid_evidence_ids<T, FId, FProps>(nodes: &mut [T], id_of: FId, mut props_of: FProps)
where
    FId: Fn(&T) -> &str,
    FProps: FnMut(&mut T) -> &mut Value,
{
    let valid_ids: BTreeSet<String> = nodes.iter().map(|n| id_of(n).to_string()).collect();

    let mut has_any_evidence = false;
    for node in nodes.iter_mut() {
        let props = props_of(node);
        if let Some(obj) = props.as_object_mut() {
            if let Some(Value::Array(sites)) = obj.get_mut("unresolvedCalls") {
                has_any_evidence = true;
                for site in sites.iter_mut() {
                    if let Some(site_obj) = site.as_object_mut() {
                        if let Some(Value::Array(ids)) = site_obj.get("candidateIds") {
                            let filtered: Vec<Value> = ids
                                .iter()
                                .filter_map(Value::as_str)
                                .filter(|id| valid_ids.contains(*id))
                                .map(|id| json!(id))
                                .collect();
                            let prev_count = site_obj.get("candidateCount").and_then(Value::as_u64);
                            let removed = ids.len().saturating_sub(filtered.len()) as u64;
                            site_obj.insert("candidateIds".to_string(), Value::Array(filtered));
                            if let Some(pc) = prev_count {
                                site_obj.insert(
                                    "candidateCount".to_string(),
                                    json!(pc.saturating_sub(removed)),
                                );
                            }
                        }
                    }
                }
            }
            if obj.contains_key("possibleCallerIds") || obj.contains_key("additionalCallerOffsets")
            {
                has_any_evidence = true;
            }
        }
    }

    if has_any_evidence {
        rebuild_reverse_candidate_index(nodes, &valid_ids, id_of, props_of);
    }
}

fn ensure_props_object(props: &mut Value) -> &mut serde_json::Map<String, Value> {
    if !props.is_object() {
        *props = json!({});
    }
    props.as_object_mut().expect("props ensured to be object")
}

fn site_dedupe_key(site: &Value) -> (u64, String, String) {
    (
        site["line"].as_u64().unwrap_or(0),
        site["expression"].as_str().unwrap_or("").to_string(),
        site["reason"].as_str().unwrap_or("").to_string(),
    )
}

fn truncate_expression(expr: &str) -> String {
    expr.trim().chars().take(MAX_EXPRESSION_CHARS).collect()
}

fn build_site_value(
    rec: &UnresolvedCallRecord,
    valid_ids: &BTreeSet<String>,
) -> Option<(Value, Vec<String>)> {
    let expr = truncate_expression(&rec.expression);
    if expr.is_empty() {
        return None;
    }

    // 仅保留真实存在于图中的候选 ID，去重并按字典序保证确定性。
    let mut unique_valid: BTreeSet<String> = BTreeSet::new();
    for id in &rec.candidate_ids {
        if valid_ids.contains(id) {
            unique_valid.insert(id.clone());
        }
    }
    let total_valid = unique_valid.len();
    let index_ids: Vec<String> = unique_valid
        .into_iter()
        .take(MAX_INDEX_CANDIDATES)
        .collect();
    let preview_len = index_ids.len().min(MAX_PREVIEW_CANDIDATES);

    let mut obj = json!({
        "line": rec.line as u64,
        "column": rec.column as u64,
        "expression": expr,
        "reason": rec.reason,
        "candidateIds": &index_ids[..preview_len],
        "candidateCount": total_valid as u64,
    });
    if let Some(basis) = rec.candidate_basis {
        obj["candidateBasis"] = json!(basis);
    }
    if total_valid > MAX_PREVIEW_CANDIDATES {
        obj["candidatesTruncated"] = json!(true);
    }
    if total_valid > MAX_INDEX_CANDIDATES {
        obj["candidateIndexIncomplete"] = json!(true);
    }
    if let Some(ref recv) = rec.receiver {
        obj["receiver"] = recv.to_json();
    }
    Some((obj, index_ids))
}

fn sanitize_existing_site(site: &Value, valid_ids: &BTreeSet<String>) -> Option<Value> {
    let mut obj = site.as_object()?.clone();
    let expr = obj
        .get("expression")
        .and_then(Value::as_str)
        .map(truncate_expression)?;
    if expr.is_empty() {
        return None;
    }
    obj.insert("expression".to_string(), json!(expr));

    let mut all_ids: BTreeSet<String> = BTreeSet::new();
    if let Some(ids) = obj.get("candidateIds").and_then(Value::as_array) {
        for id in ids.iter().filter_map(Value::as_str) {
            if valid_ids.contains(id) {
                all_ids.insert(id.to_string());
            }
        }
    }
    let had_extra = obj
        .remove("_indexOnlyIds")
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default();
    for id in had_extra.iter().filter_map(Value::as_str) {
        if valid_ids.contains(id) {
            all_ids.insert(id.to_string());
        }
    }
    let raw_count = obj
        .get("candidateCount")
        .and_then(Value::as_u64)
        .unwrap_or(all_ids.len() as u64);
    let total_count = raw_count.max(all_ids.len() as u64);
    let indexed: Vec<String> = all_ids.into_iter().take(MAX_INDEX_CANDIDATES).collect();
    let preview_len = indexed.len().min(MAX_PREVIEW_CANDIDATES);

    obj.insert("candidateIds".to_string(), json!(&indexed[..preview_len]));
    obj.insert("candidateCount".to_string(), json!(total_count));
    if indexed.len() > MAX_PREVIEW_CANDIDATES {
        obj.insert(
            "_indexOnlyIds".to_string(),
            json!(&indexed[MAX_PREVIEW_CANDIDATES..]),
        );
    }
    if total_count > MAX_PREVIEW_CANDIDATES as u64 {
        obj.insert("candidatesTruncated".to_string(), json!(true));
    }
    if total_count > MAX_INDEX_CANDIDATES as u64 {
        obj.insert("candidateIndexIncomplete".to_string(), json!(true));
    }
    Some(Value::Object(obj))
}

fn merge_site_value(prev: &mut Value, next: &Value) {
    let mut all_ids: BTreeSet<String> = BTreeSet::new();
    for src in [prev.clone(), next.clone()] {
        for key in ["candidateIds", "_indexOnlyIds"] {
            if let Some(arr) = src.get(key).and_then(Value::as_array) {
                for id in arr.iter().filter_map(Value::as_str) {
                    all_ids.insert(id.to_string());
                }
            }
        }
    }
    let prev_count = prev["candidateCount"].as_u64().unwrap_or(0);
    let next_count = next["candidateCount"].as_u64().unwrap_or(0);
    let total_count = prev_count.max(next_count).max(all_ids.len() as u64);
    let indexed: Vec<String> = all_ids.into_iter().take(MAX_INDEX_CANDIDATES).collect();
    let preview_len = indexed.len().min(MAX_PREVIEW_CANDIDATES);

    if let Some(obj) = prev.as_object_mut() {
        obj.insert("candidateIds".to_string(), json!(&indexed[..preview_len]));
        obj.insert("candidateCount".to_string(), json!(total_count));
        if indexed.len() > MAX_PREVIEW_CANDIDATES {
            obj.insert(
                "_indexOnlyIds".to_string(),
                json!(&indexed[MAX_PREVIEW_CANDIDATES..]),
            );
        } else {
            obj.remove("_indexOnlyIds");
        }
        if total_count > MAX_PREVIEW_CANDIDATES as u64 {
            obj.insert("candidatesTruncated".to_string(), json!(true));
        }
        if total_count > MAX_INDEX_CANDIDATES as u64 {
            obj.insert("candidateIndexIncomplete".to_string(), json!(true));
        }
        if !obj.contains_key("candidateBasis") {
            if let Some(basis) = next.get("candidateBasis") {
                obj.insert("candidateBasis".to_string(), basis.clone());
            }
        }
        if !obj.contains_key("receiver") {
            if let Some(recv) = next.get("receiver") {
                obj.insert("receiver".to_string(), recv.clone());
            }
        }
    }
}

fn rebuild_reverse_candidate_index<T, FId, FProps>(
    nodes: &mut [T],
    valid_ids: &BTreeSet<String>,
    id_of: FId,
    mut props_of: FProps,
) where
    FId: Fn(&T) -> &str,
    FProps: FnMut(&mut T) -> &mut Value,
{
    let mut possible: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut overflow: BTreeMap<String, BTreeMap<String, Vec<usize>>> = BTreeMap::new();

    for node in nodes.iter_mut() {
        let caller_id = id_of(node).to_string();
        if !valid_ids.contains(&caller_id) {
            continue;
        }
        let props = props_of(node);
        let Some(sites) = props
            .as_object_mut()
            .and_then(|obj| obj.get_mut("unresolvedCalls"))
            .and_then(Value::as_array_mut)
        else {
            continue;
        };

        for (offset, site) in sites.iter_mut().enumerate() {
            let Some(site_obj) = site.as_object_mut() else {
                continue;
            };
            let extra = site_obj.remove("_indexOnlyIds");
            let preview_ids: Vec<String> = site_obj
                .get("candidateIds")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter(|id| valid_ids.contains(*id))
                .map(str::to_string)
                .collect();
            let shown = preview_ids.len();
            let extra_ids: Vec<String> = extra
                .as_ref()
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter(|id| valid_ids.contains(*id))
                .map(str::to_string)
                .collect();

            for (idx, target_id) in preview_ids.into_iter().chain(extra_ids).enumerate() {
                possible
                    .entry(target_id.clone())
                    .or_default()
                    .insert(caller_id.clone());
                if idx >= shown {
                    let offsets = overflow
                        .entry(target_id)
                        .or_default()
                        .entry(caller_id.clone())
                        .or_default();
                    if offsets.last().copied() != Some(offset) {
                        offsets.push(offset);
                    }
                }
            }
        }
    }

    // 写回前先清除旧的反向索引，保证裁剪或重算后不残留过期引用。
    for node in nodes.iter_mut() {
        let target_id = id_of(node).to_string();
        let props = props_of(node);
        let Some(obj) = props.as_object_mut() else {
            continue;
        };
        match possible.remove(&target_id) {
            Some(ids) if !ids.is_empty() => {
                obj.insert(
                    "possibleCallerIds".to_string(),
                    json!(ids.into_iter().collect::<Vec<_>>()),
                );
            }
            _ => {
                obj.remove("possibleCallerIds");
            }
        }
        match overflow.remove(&target_id) {
            Some(mut map) if !map.is_empty() => {
                for offsets in map.values_mut() {
                    offsets.sort_unstable();
                    offsets.dedup();
                }
                obj.insert("additionalCallerOffsets".to_string(), json!(map));
            }
            _ => {
                obj.remove("additionalCallerOffsets");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct DummyNode {
        id: String,
        properties: Value,
    }

    #[test]
    fn truncates_preview_and_index_candidates_and_populates_overflow_offsets() {
        let mut nodes = vec![DummyNode {
            id: "caller".to_string(),
            properties: json!({}),
        }];
        let mut candidates = Vec::new();
        for i in 0..70 {
            let id = format!("sym:{i:03}");
            nodes.push(DummyNode {
                id: id.clone(),
                properties: json!({}),
            });
            candidates.push(id);
        }
        candidates.push("sym:dangling".to_string());

        let mut collector = CallEvidenceCollector::default();
        collector.record(UnresolvedCallRecord {
            caller_id: "caller".to_string(),
            line: 12,
            column: 0,
            expression: "svc.run".to_string(),
            reason: "multiple-symbols-match-callee",
            candidate_basis: Some("ambiguous_symbol_name"),
            candidate_ids: candidates,
            receiver: receiver_from_dotted_callee("svc.run"),
        });

        collector.attach_to_properties(&mut nodes, |n| n.id.as_str(), |n| &mut n.properties);

        let caller_sites = nodes[0].properties["unresolvedCalls"]
            .as_array()
            .expect("caller should have unresolvedCalls");
        assert_eq!(caller_sites.len(), 1);
        let site = &caller_sites[0];
        assert_eq!(site["candidateCount"], json!(70));
        assert_eq!(site["candidateIds"].as_array().unwrap().len(), 12);
        assert_eq!(site["candidatesTruncated"], json!(true));
        assert_eq!(site["candidateIndexIncomplete"], json!(true));
        assert_eq!(site["receiver"]["member"], json!("run"));
        assert_eq!(site["receiver"]["name"], json!("svc"));
        assert!(site.get("_indexOnlyIds").is_none());

        // 前 12 个候选只进 possibleCallerIds，不进 additionalCallerOffsets。
        let first = nodes.iter().find(|n| n.id == "sym:000").unwrap();
        assert_eq!(first.properties["possibleCallerIds"], json!(["caller"]));
        assert!(first.properties.get("additionalCallerOffsets").is_none());

        // 12..64 的候选同时进 possibleCallerIds 与 additionalCallerOffsets。
        let mid = nodes.iter().find(|n| n.id == "sym:015").unwrap();
        assert_eq!(mid.properties["possibleCallerIds"], json!(["caller"]));
        assert_eq!(
            mid.properties["additionalCallerOffsets"],
            json!({"caller": [0]})
        );

        // 第 64 个之后的候选超出索引预算，不写反向索引。
        let beyond = nodes.iter().find(|n| n.id == "sym:069").unwrap();
        assert!(beyond.properties.get("possibleCallerIds").is_none());
    }

    #[test]
    fn merges_sites_dedupes_and_prioritizes_ambiguous_before_cap() {
        let mut nodes = vec![
            DummyNode {
                id: "caller".to_string(),
                properties: json!({}),
            },
            DummyNode {
                id: "cand:a".to_string(),
                properties: json!({}),
            },
            DummyNode {
                id: "cand:b".to_string(),
                properties: json!({}),
            },
        ];

        let mut first = CallEvidenceCollector::default();
        for i in 1..=70 {
            first.record(UnresolvedCallRecord {
                caller_id: "caller".to_string(),
                line: i,
                column: 0,
                expression: format!("unknown_{i}"),
                reason: "call-target-unresolved",
                candidate_basis: None,
                candidate_ids: vec![],
                receiver: None,
            });
        }
        first.attach_to_properties(&mut nodes, |n| n.id.as_str(), |n| &mut n.properties);

        let mut second = CallEvidenceCollector::default();
        second.record(UnresolvedCallRecord {
            caller_id: "caller".to_string(),
            line: 200,
            column: 0,
            expression: "dup".to_string(),
            reason: "multiple-symbols-match-callee",
            candidate_basis: Some("ambiguous_symbol_name"),
            candidate_ids: vec!["cand:a".to_string()],
            receiver: None,
        });
        second.record(UnresolvedCallRecord {
            caller_id: "caller".to_string(),
            line: 200,
            column: 0,
            expression: "dup".to_string(),
            reason: "multiple-symbols-match-callee",
            candidate_basis: Some("ambiguous_symbol_name"),
            candidate_ids: vec!["cand:b".to_string()],
            receiver: None,
        });
        second.attach_to_properties(&mut nodes, |n| n.id.as_str(), |n| &mut n.properties);

        let sites = nodes[0].properties["unresolvedCalls"].as_array().unwrap();
        assert_eq!(sites.len(), MAX_SITES_PER_CALLER);
        assert_eq!(sites[0]["expression"], json!("dup"));
        assert_eq!(sites[0]["candidateCount"], json!(2));
        assert_eq!(sites[0]["candidateIds"], json!(["cand:a", "cand:b"]));
    }

    #[test]
    fn prune_removes_deleted_node_ids_and_rebuilds_reverse_index() {
        let mut nodes = vec![
            DummyNode {
                id: "caller".to_string(),
                properties: json!({
                    "unresolvedCalls": [{
                        "line": 5,
                        "column": 0,
                        "expression": "build",
                        "reason": "multiple-symbols-match-callee",
                        "candidateIds": ["keep", "fake_removed"],
                        "candidateCount": 2
                    }]
                }),
            },
            DummyNode {
                id: "keep".to_string(),
                properties: json!({"possibleCallerIds": ["caller"]}),
            },
        ];

        prune_invalid_evidence_ids(&mut nodes, |n| n.id.as_str(), |n| &mut n.properties);

        let site = &nodes[0].properties["unresolvedCalls"][0];
        assert_eq!(site["candidateIds"], json!(["keep"]));
        assert_eq!(site["candidateCount"], json!(1));
        assert_eq!(nodes[1].properties["possibleCallerIds"], json!(["caller"]));
    }
}
