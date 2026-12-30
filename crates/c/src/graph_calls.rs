//! Header-aware, function-level `CALLS` edge resolution for C graphs.
//!
//! Resolves direct calls to real `FunctionDefinition` (or unique header
//! `FunctionDeclaration`) nodes while strictly isolating file-local `static`
//! functions and filtering standard library noise.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};

use crate::extractors::call::{is_c_stdlib_function, CCall};
use crate::extractors::symbol::{CSymbolKind, CVisibility};
use crate::graph::{CEdgeKind, CGraphEdge, CGraphNode};

const MAX_PREVIEW_CANDIDATES: usize = 12;
const MAX_INDEX_CANDIDATES: usize = 64;
const MAX_SITES_PER_CALLER: usize = 64;
const MAX_EXPRESSION_CHARS: usize = 160;

/// 同文件直接调用置信度。
const CONFIDENCE_DIRECT_SAME_FILE: f64 = 0.92;
/// 被包含头文件中内联定义调用置信度。
const CONFIDENCE_HEADER_INLINE_DEF: f64 = 0.90;
/// 经头文件声明并唯一匹配到外部定义置信度。
const CONFIDENCE_HEADER_DECLARED_DEF: f64 = 0.85;
/// 经头文件声明但工程内无实现定义时连向声明节点置信度。
const CONFIDENCE_HEADER_DECL_ONLY: f64 = 0.75;
/// 无头文件直接关联时的全仓唯一非 static 定义兜底置信度。
const CONFIDENCE_UNIQUE_GLOBAL_DEF: f64 = 0.65;

/// 头文件传递闭包最大 BFS 深度，防止大型头文件网络退化且规避循环 include。
const MAX_INCLUDE_DEPTH: usize = 4;

#[derive(Debug, Clone)]
pub(crate) struct CSymEntry {
    pub id: String,
    pub file: PathBuf,
    pub name: String,
    pub kind: CSymbolKind,
    pub start_line: usize,
    pub end_line: usize,
    pub visibility: CVisibility,
}

struct CallEdgeAgg {
    first_line: usize,
    lines: Vec<usize>,
    call_count: usize,
    callee: String,
    confidence: f64,
    reason: &'static str,
}

enum CCallResolution {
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

struct CUnresolvedCallRecord {
    line: usize,
    expression: String,
    reason: &'static str,
    candidate_basis: Option<&'static str>,
    candidate_ids: Vec<String>,
}

/// 基于已解析的 `(source_file, included_header)` 关系构建有界传递闭包。
fn build_include_closure(
    include_pairs: &[(PathBuf, PathBuf)],
) -> BTreeMap<PathBuf, BTreeSet<PathBuf>> {
    let mut direct: BTreeMap<PathBuf, Vec<PathBuf>> = BTreeMap::new();
    for (src, tgt) in include_pairs {
        direct.entry(src.clone()).or_default().push(tgt.clone());
    }

    let mut closure: BTreeMap<PathBuf, BTreeSet<PathBuf>> = BTreeMap::new();
    for start in direct.keys() {
        let mut visited: BTreeSet<PathBuf> = BTreeSet::new();
        let mut queue: VecDeque<(PathBuf, usize)> = VecDeque::new();
        queue.push_back((start.clone(), 0));

        while let Some((cur, depth)) = queue.pop_front() {
            if depth >= MAX_INCLUDE_DEPTH {
                continue;
            }
            if let Some(neighbors) = direct.get(&cur) {
                for next in neighbors {
                    if next != start && visited.insert(next.clone()) {
                        queue.push_back((next.clone(), depth + 1));
                    }
                }
            }
        }
        closure.insert(start.clone(), visited);
    }

    closure
}

/// 将函数调用列表解析为函数级 `CALLS` 边并追加到 `edges` 与 `diagnostics`，
/// 同时在节点属性上挂载 `callEvidence.v1` 未确认/歧义调用证据与反向候选索引。
#[allow(clippy::too_many_arguments)]
pub(crate) fn append_c_call_edges(
    nodes: &mut [CGraphNode],
    file_ids: &BTreeMap<PathBuf, String>,
    file_rels: &BTreeMap<PathBuf, String>,
    entries: &[CSymEntry],
    include_pairs: &[(PathBuf, PathBuf)],
    calls_by_file: &BTreeMap<PathBuf, Vec<CCall>>,
    edges: &mut Vec<CGraphEdge>,
    diagnostics: &mut Vec<serde_json::Value>,
) {
    if calls_by_file.is_empty() {
        return;
    }

    let include_closure = build_include_closure(include_pairs);

    // 分别索引同文件定义、全局非 static 定义、文件内声明，严格隔离 static 私有符号。
    let mut defs_by_file: BTreeMap<PathBuf, Vec<&CSymEntry>> = BTreeMap::new();
    let mut defs_by_file_name: BTreeMap<(&Path, &str), Vec<&CSymEntry>> = BTreeMap::new();
    let mut decls_by_file_name: BTreeMap<(&Path, &str), Vec<&CSymEntry>> = BTreeMap::new();
    let mut global_defs_by_name: BTreeMap<&str, Vec<&CSymEntry>> = BTreeMap::new();

    for entry in entries {
        match entry.kind {
            CSymbolKind::FunctionDefinition => {
                defs_by_file
                    .entry(entry.file.clone())
                    .or_default()
                    .push(entry);
                defs_by_file_name
                    .entry((entry.file.as_path(), entry.name.as_str()))
                    .or_default()
                    .push(entry);
                if entry.visibility != CVisibility::Static {
                    global_defs_by_name
                        .entry(entry.name.as_str())
                        .or_default()
                        .push(entry);
                }
            }
            CSymbolKind::FunctionDeclaration => {
                decls_by_file_name
                    .entry((entry.file.as_path(), entry.name.as_str()))
                    .or_default()
                    .push(entry);
            }
            _ => {}
        }
    }

    let mut resolved_calls: BTreeMap<(String, String), CallEdgeAgg> = BTreeMap::new();
    let mut unresolved_calls: BTreeMap<(String, String), (usize, usize)> = BTreeMap::new();
    let mut evidence_by_caller: BTreeMap<String, Vec<CUnresolvedCallRecord>> = BTreeMap::new();

    for (file, calls) in calls_by_file {
        let Some(file_id) = file_ids.get(file) else {
            continue;
        };
        let file_rel = file_rels
            .get(file)
            .cloned()
            .unwrap_or_else(|| file.to_string_lossy().to_string());
        let file_defs = defs_by_file.get(file).map(Vec::as_slice).unwrap_or(&[]);
        let included = include_closure.get(file);

        for call in calls {
            let source_id = resolve_caller_id(file_defs, call).unwrap_or_else(|| file_id.clone());

            match resolve_c_callee(
                file,
                &call.callee_name,
                included,
                &include_closure,
                &defs_by_file_name,
                &decls_by_file_name,
                &global_defs_by_name,
            ) {
                CCallResolution::Resolved {
                    target_id,
                    confidence,
                    reason,
                } => {
                    let agg = resolved_calls
                        .entry((source_id, target_id))
                        .or_insert_with(|| CallEdgeAgg {
                            first_line: call.line,
                            lines: Vec::new(),
                            call_count: 0,
                            callee: call.callee_name.clone(),
                            confidence,
                            reason,
                        });
                    agg.call_count += 1;
                    if call.line < agg.first_line {
                        agg.first_line = call.line;
                    }
                    if !agg.lines.contains(&call.line) {
                        agg.lines.push(call.line);
                    }
                    // 同一 (caller, callee) 存在多处调用时保留最高置信度及其原因。
                    if confidence > agg.confidence {
                        agg.confidence = confidence;
                        agg.reason = reason;
                    }
                }
                CCallResolution::Ambiguous { candidates, reason } => {
                    diagnostics.push(serde_json::json!({
                        "severity": "info",
                        "kind": "c-call-ambiguous",
                        "code": "c-call-ambiguous",
                        "sourcePath": file_rel,
                        "caller": source_id,
                        "callee": call.callee_name,
                        "line": call.line,
                        "candidateCount": candidates.len(),
                        "reason": reason,
                    }));
                    evidence_by_caller
                        .entry(source_id)
                        .or_default()
                        .push(CUnresolvedCallRecord {
                            line: call.line,
                            expression: call.callee_name.clone(),
                            reason,
                            candidate_basis: Some("ambiguous_symbol_name"),
                            candidate_ids: candidates,
                        });
                }
                CCallResolution::Unresolved => {
                    if !is_c_stdlib_function(&call.callee_name) {
                        let entry = unresolved_calls
                            .entry((file_rel.clone(), call.callee_name.clone()))
                            .or_insert((call.line, 0));
                        if call.line < entry.0 {
                            entry.0 = call.line;
                        }
                        entry.1 += 1;
                        evidence_by_caller.entry(source_id).or_default().push(
                            CUnresolvedCallRecord {
                                line: call.line,
                                expression: call.callee_name.clone(),
                                reason: "call-target-unresolved",
                                candidate_basis: None,
                                candidate_ids: Vec::new(),
                            },
                        );
                    }
                }
            }
        }
    }

    for ((source_id, target_id), mut agg) in resolved_calls {
        agg.lines.sort_unstable();
        edges.push(CGraphEdge {
            kind: CEdgeKind::Calls,
            source: Some(source_id),
            target: target_id,
            properties: Some(serde_json::json!({
                "confidence": agg.confidence,
                "reason": agg.reason,
                "line": agg.first_line,
                "lines": agg.lines,
                "callCount": agg.call_count,
                "callee": agg.callee,
            })),
        });
    }

    for ((file_rel, callee), (first_line, count)) in unresolved_calls {
        diagnostics.push(serde_json::json!({
            "severity": "info",
            "kind": "c-call-unresolved",
            "code": "c-call-unresolved",
            "sourcePath": file_rel,
            "callee": callee,
            "line": first_line,
            "callCount": count,
        }));
    }

    attach_c_call_evidence(nodes, &evidence_by_caller);
}

fn attach_c_call_evidence(
    nodes: &mut [CGraphNode],
    evidence_by_caller: &BTreeMap<String, Vec<CUnresolvedCallRecord>>,
) {
    if evidence_by_caller.is_empty() {
        return;
    }
    let valid_ids: BTreeSet<String> = nodes.iter().map(|n| n.id.clone()).collect();
    let mut possible: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut overflow: BTreeMap<String, BTreeMap<String, Vec<usize>>> = BTreeMap::new();

    for node in nodes.iter_mut() {
        let Some(records) = evidence_by_caller.get(&node.id) else {
            continue;
        };
        let mut deduped: BTreeMap<(u64, String, String), (serde_json::Value, Vec<String>)> =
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
            let indexed: Vec<String> = valid_cands.into_iter().take(MAX_INDEX_CANDIDATES).collect();
            let preview_len = indexed.len().min(MAX_PREVIEW_CANDIDATES);

            let mut site = serde_json::json!({
                "line": rec.line as u64,
                "column": 0u64,
                "expression": expr,
                "reason": rec.reason,
                "candidateIds": &indexed[..preview_len],
                "candidateCount": total_valid as u64,
            });
            if let Some(basis) = rec.candidate_basis {
                site["candidateBasis"] = serde_json::json!(basis);
            }
            if total_valid > MAX_PREVIEW_CANDIDATES {
                site["candidatesTruncated"] = serde_json::json!(true);
            }
            if total_valid > MAX_INDEX_CANDIDATES {
                site["candidateIndexIncomplete"] = serde_json::json!(true);
            }
            deduped
                .entry((rec.line as u64, expr, rec.reason.to_string()))
                .or_insert((site, indexed));
        }

        // 优先保留有候选的歧义站点，再按行号/表达式/原因稳定排序并有界截断。
        let mut items: Vec<(serde_json::Value, Vec<String>)> = deduped.into_values().collect();
        items.sort_by(|(a, _), (b, _)| {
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
        items.truncate(MAX_SITES_PER_CALLER);
        if items.is_empty() {
            continue;
        }

        let mut sites = Vec::with_capacity(items.len());
        for (offset, (site, indexed)) in items.into_iter().enumerate() {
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
            node.properties = serde_json::json!({});
        }
        node.properties["unresolvedCalls"] = serde_json::Value::Array(sites);
    }

    for node in nodes.iter_mut() {
        if let Some(ids) = possible.remove(&node.id) {
            if !node.properties.is_object() {
                node.properties = serde_json::json!({});
            }
            node.properties["possibleCallerIds"] =
                serde_json::json!(ids.into_iter().collect::<Vec<_>>());
        }
        if let Some(mut map) = overflow.remove(&node.id) {
            for offsets in map.values_mut() {
                offsets.sort_unstable();
                offsets.dedup();
            }
            if !node.properties.is_object() {
                node.properties = serde_json::json!({});
            }
            node.properties["additionalCallerOffsets"] = serde_json::json!(map);
        }
    }
}

/// 定位调用所属的函数定义节点；仅文件级调用（如宏展开残余）回退到 `file_id`。
fn resolve_caller_id(file_defs: &[&CSymEntry], call: &CCall) -> Option<String> {
    if let Some(ref caller_name) = call.caller_name {
        if let Some(exact) = file_defs
            .iter()
            .find(|e| {
                e.name == *caller_name && e.start_line <= call.line && call.line <= e.end_line
            })
            .or_else(|| file_defs.iter().find(|e| e.name == *caller_name))
        {
            return Some(exact.id.clone());
        }
    }
    file_defs
        .iter()
        .filter(|e| e.start_line <= call.line && call.line <= e.end_line)
        .min_by_key(|e| e.end_line.saturating_sub(e.start_line))
        .map(|e| e.id.clone())
}

fn resolve_c_callee(
    file: &Path,
    callee_name: &str,
    included: Option<&BTreeSet<PathBuf>>,
    include_closure: &BTreeMap<PathBuf, BTreeSet<PathBuf>>,
    defs_by_file_name: &BTreeMap<(&Path, &str), Vec<&CSymEntry>>,
    decls_by_file_name: &BTreeMap<(&Path, &str), Vec<&CSymEntry>>,
    global_defs_by_name: &BTreeMap<&str, Vec<&CSymEntry>>,
) -> CCallResolution {
    // 1. 同文件定义优先（包含本文件 static 私有辅助函数）。
    if let Some(same_file_defs) = defs_by_file_name.get(&(file, callee_name)) {
        if same_file_defs.len() == 1 {
            return CCallResolution::Resolved {
                target_id: same_file_defs[0].id.clone(),
                confidence: CONFIDENCE_DIRECT_SAME_FILE,
                reason: "same-file-function-definition-call",
            };
        }
        if same_file_defs.len() > 1 {
            return CCallResolution::Ambiguous {
                candidates: same_file_defs.iter().map(|e| e.id.clone()).collect(),
                reason: "multiple-same-file-definitions",
            };
        }
    }

    // 2. 通过已解析的 `#include` 传递闭包匹配头文件内联定义或声明 -> 外部定义。
    if let Some(headers) = included {
        let mut header_defs: Vec<&CSymEntry> = Vec::new();
        let mut matched_headers: Vec<&PathBuf> = Vec::new();
        let mut header_decls: Vec<&CSymEntry> = Vec::new();

        for h in headers {
            if let Some(hdefs) = defs_by_file_name.get(&(h.as_path(), callee_name)) {
                header_defs.extend(hdefs.iter().copied());
            }
            if let Some(hdecls) = decls_by_file_name.get(&(h.as_path(), callee_name)) {
                matched_headers.push(h);
                header_decls.extend(hdecls.iter().copied());
            }
        }

        if header_defs.len() == 1 {
            return CCallResolution::Resolved {
                target_id: header_defs[0].id.clone(),
                confidence: CONFIDENCE_HEADER_INLINE_DEF,
                reason: "included-header-inline-definition-call",
            };
        }
        if header_defs.len() > 1 {
            return CCallResolution::Ambiguous {
                candidates: header_defs.iter().map(|e| e.id.clone()).collect(),
                reason: "multiple-included-header-definitions",
            };
        }

        if !matched_headers.is_empty() {
            if let Some(defs) = global_defs_by_name.get(callee_name) {
                if defs.len() == 1 {
                    return CCallResolution::Resolved {
                        target_id: defs[0].id.clone(),
                        confidence: CONFIDENCE_HEADER_DECLARED_DEF,
                        reason: "header-declared-definition-call",
                    };
                }
                // 多个同名全局定义时，收窄到同样 include 了该声明头文件的 .c 实现。
                let narrowed: Vec<&CSymEntry> = defs
                    .iter()
                    .copied()
                    .filter(|d| {
                        include_closure
                            .get(&d.file)
                            .is_some_and(|inc| matched_headers.iter().any(|h| inc.contains(*h)))
                    })
                    .collect();
                if narrowed.len() == 1 {
                    return CCallResolution::Resolved {
                        target_id: narrowed[0].id.clone(),
                        confidence: CONFIDENCE_HEADER_DECLARED_DEF,
                        reason: "header-declared-definition-call",
                    };
                }
                return CCallResolution::Ambiguous {
                    candidates: if narrowed.is_empty() {
                        defs.iter().map(|e| e.id.clone()).collect()
                    } else {
                        narrowed.iter().map(|e| e.id.clone()).collect()
                    },
                    reason: "multiple-definitions-for-header-declaration",
                };
            }
            if header_decls.len() == 1 {
                return CCallResolution::Resolved {
                    target_id: header_decls[0].id.clone(),
                    confidence: CONFIDENCE_HEADER_DECL_ONLY,
                    reason: "included-header-declaration-call",
                };
            }
            return CCallResolution::Ambiguous {
                candidates: header_decls.iter().map(|e| e.id.clone()).collect(),
                reason: "multiple-included-header-declarations",
            };
        }
    }

    // 3. 标准库函数不跨文件盲配到项目符号。
    if is_c_stdlib_function(callee_name) {
        return CCallResolution::Unresolved;
    }

    // 4. 全仓唯一非 static 函数定义兜底（严禁跨文件匹配其他文件的 static 私有函数）。
    if let Some(defs) = global_defs_by_name.get(callee_name) {
        return match defs.len() {
            1 => CCallResolution::Resolved {
                target_id: defs[0].id.clone(),
                confidence: CONFIDENCE_UNIQUE_GLOBAL_DEF,
                reason: "unique-project-function-definition-call",
            },
            n if n > 1 => CCallResolution::Ambiguous {
                candidates: defs.iter().map(|e| e.id.clone()).collect(),
                reason: "multiple-project-function-definitions",
            },
            _ => CCallResolution::Unresolved,
        };
    }

    CCallResolution::Unresolved
}
