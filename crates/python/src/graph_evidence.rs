//! Python 图的 `callEvidence.v1` 调用证据收集与节点挂载辅助模块。
//!
//! 与 `crates/cli/src/mcp_server/call_evidence.rs` 及仓颉适配契约保持一致：
//! - 调用者节点写入 `properties.unresolvedCalls`（前向预览最多 12 个候选，单调用者最多 64 条）
//! - 候选目标节点写入 `properties.possibleCallerIds` 与 `properties.additionalCallerOffsets`
//!   （反向索引最多覆盖前 64 个合法候选）
//! - 禁止把不存在于节点集合中的悬空 ID 写入任何证据字段。

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{json, Value};

use crate::graph::PythonGraphNode;

const MAX_PREVIEW_CANDIDATES: usize = 12;
const MAX_INDEX_CANDIDATES: usize = 64;
const MAX_SITES_PER_CALLER: usize = 64;
const MAX_EXPRESSION_CHARS: usize = 160;

/// 成员/方法调用的接收者证据。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PythonReceiverEvidence {
    pub kind: &'static str,
    pub member: String,
    pub name: Option<String>,
    pub type_hint: Option<String>,
}

impl PythonReceiverEvidence {
    fn to_json(&self) -> Value {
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PythonUnresolvedCallRecord {
    pub caller_id: String,
    pub line: usize,
    pub column: usize,
    pub expression: String,
    pub reason: &'static str,
    pub candidate_basis: Option<&'static str>,
    pub candidate_ids: Vec<String>,
    pub receiver: Option<PythonReceiverEvidence>,
}

#[derive(Debug, Default)]
pub(crate) struct PythonCallEvidenceCollector {
    by_caller: BTreeMap<String, Vec<PythonUnresolvedCallRecord>>,
}

impl PythonCallEvidenceCollector {
    pub(crate) fn record(&mut self, record: PythonUnresolvedCallRecord) {
        self.by_caller
            .entry(record.caller_id.clone())
            .or_default()
            .push(record);
    }

    pub(crate) fn attach_to_nodes(&self, nodes: &mut [PythonGraphNode]) {
        if self.by_caller.is_empty() {
            return;
        }

        let valid_ids: BTreeSet<String> = nodes.iter().map(|n| n.id.clone()).collect();
        let mut possible: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut overflow: BTreeMap<String, BTreeMap<String, Vec<usize>>> = BTreeMap::new();

        for node in nodes.iter_mut() {
            let Some(records) = self.by_caller.get(&node.id) else {
                continue;
            };
            if !valid_ids.contains(&node.id) {
                continue;
            }

            let mut deduped: BTreeMap<(u64, String, String), (Value, Vec<String>)> =
                BTreeMap::new();
            for rec in records {
                let expr: String = rec
                    .expression
                    .trim()
                    .chars()
                    .take(MAX_EXPRESSION_CHARS)
                    .collect();
                if expr.is_empty() {
                    continue;
                }
                let mut valid_cands: BTreeSet<String> = BTreeSet::new();
                for id in &rec.candidate_ids {
                    if valid_ids.contains(id) {
                        valid_cands.insert(id.clone());
                    }
                }
                let total_valid = valid_cands.len();
                let indexed: Vec<String> =
                    valid_cands.into_iter().take(MAX_INDEX_CANDIDATES).collect();
                let preview_len = indexed.len().min(MAX_PREVIEW_CANDIDATES);

                let mut site = json!({
                    "line": rec.line as u64,
                    "column": rec.column as u64,
                    "expression": expr,
                    "reason": rec.reason,
                    "candidateIds": &indexed[..preview_len],
                    "candidateCount": total_valid as u64,
                });
                if let Some(basis) = rec.candidate_basis {
                    site["candidateBasis"] = json!(basis);
                }
                if total_valid > MAX_PREVIEW_CANDIDATES {
                    site["candidatesTruncated"] = json!(true);
                }
                if total_valid > MAX_INDEX_CANDIDATES {
                    site["candidateIndexIncomplete"] = json!(true);
                }
                if let Some(ref recv) = rec.receiver {
                    site["receiver"] = recv.to_json();
                }

                let key = (rec.line as u64, expr, rec.reason.to_string());
                deduped.entry(key).or_insert((site, indexed));
            }

            // 优先保留带候选的歧义站点，防止 0 候选未解析调用挤掉真实影响候选。
            let mut entries: Vec<(Value, Vec<String>)> = deduped.into_values().collect();
            entries.sort_by(|(a, _), (b, _)| {
                let a_has = a["candidateCount"].as_u64().unwrap_or(0) > 0;
                let b_has = b["candidateCount"].as_u64().unwrap_or(0) > 0;
                b_has
                    .cmp(&a_has)
                    .then_with(|| {
                        a["line"]
                            .as_u64()
                            .unwrap_or(0)
                            .cmp(&b["line"].as_u64().unwrap_or(0))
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
            entries.truncate(MAX_SITES_PER_CALLER);

            if entries.is_empty() {
                continue;
            }

            let mut sites = Vec::with_capacity(entries.len());
            for (offset, (site, indexed)) in entries.into_iter().enumerate() {
                let shown = indexed.len().min(MAX_PREVIEW_CANDIDATES);
                for (idx, target_id) in indexed.into_iter().enumerate() {
                    possible
                        .entry(target_id.clone())
                        .or_default()
                        .insert(node.id.clone());
                    if idx >= shown {
                        overflow
                            .entry(target_id)
                            .or_default()
                            .entry(node.id.clone())
                            .or_default()
                            .push(offset);
                    }
                }
                sites.push(site);
            }

            if !node.properties.is_object() {
                node.properties = json!({});
            }
            node.properties["unresolvedCalls"] = Value::Array(sites);
        }

        for node in nodes.iter_mut() {
            if let Some(ids) = possible.remove(&node.id) {
                if !node.properties.is_object() {
                    node.properties = json!({});
                }
                node.properties["possibleCallerIds"] = json!(ids.into_iter().collect::<Vec<_>>());
            }
            if let Some(mut map) = overflow.remove(&node.id) {
                for offsets in map.values_mut() {
                    offsets.sort_unstable();
                    offsets.dedup();
                }
                if !node.properties.is_object() {
                    node.properties = json!({});
                }
                node.properties["additionalCallerOffsets"] = json!(map);
            }
        }
    }
}
