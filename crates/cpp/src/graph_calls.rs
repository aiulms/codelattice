//! Overload-safe, header-aware, function-level `CALLS` edge resolution for C++.
//!
//! Resolves `this->m()`, typed receivers (`Logger logger; logger.log()`),
//! qualified calls (`MathUtils::add()`), implicit `this` calls inside member
//! functions, and header-declared free functions while strictly isolating
//! `static` / anonymous-namespace helpers.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};

use crate::extractors::call::{
    is_cpp_common_stl_method, is_cpp_smart_ptr_or_container_method, is_cpp_stdlib_or_builtin,
    is_cpp_test_or_log_macro, CppCall,
};
use crate::extractors::symbol::CppSymbolKind;
use crate::graph::{CppEdgeKind, CppGraphEdge, CppGraphNode};

const MAX_PREVIEW_CANDIDATES: usize = 12;
const MAX_INDEX_CANDIDATES: usize = 64;
const MAX_SITES_PER_CALLER: usize = 64;
const MAX_EXPRESSION_CHARS: usize = 160;

const CONFIDENCE_THIS_OR_IMPLICIT_MEMBER: f64 = 0.90;
const CONFIDENCE_SAME_FILE: f64 = 0.90;
const CONFIDENCE_QUALIFIED: f64 = 0.88;
const CONFIDENCE_TYPED_RECEIVER: f64 = 0.85;
const CONFIDENCE_HEADER_DECLARED_DEF: f64 = 0.85;
const CONFIDENCE_HEADER_DECL_ONLY: f64 = 0.75;
const CONFIDENCE_UNIQUE_PROJECT_FREE: f64 = 0.65;
const CONFIDENCE_UNIQUE_METHOD_HEURISTIC: f64 = 0.45;

const MAX_INCLUDE_DEPTH: usize = 4;
const MAX_INHERITANCE_DEPTH: usize = 6;
const CONFIDENCE_INHERITED_METHOD: f64 = 0.85;

#[derive(Debug, Clone)]
pub(crate) struct CppSymEntry {
    pub id: String,
    pub file: PathBuf,
    pub name: String,
    pub qualified_name: String,
    pub parent_name: Option<String>,
    pub kind: CppSymbolKind,
    pub start_line: usize,
    pub end_line: usize,
    pub is_definition: bool,
    pub is_static: bool,
    pub base_classes: Vec<String>,
    pub field_type: Option<String>,
}

impl CppSymEntry {
    fn is_callable(&self) -> bool {
        matches!(
            self.kind,
            CppSymbolKind::FunctionDefinition
                | CppSymbolKind::FunctionDeclaration
                | CppSymbolKind::MethodDefinition
                | CppSymbolKind::MethodDeclaration
                | CppSymbolKind::ConstructorDefinition
                | CppSymbolKind::ConstructorDeclaration
                | CppSymbolKind::DestructorDefinition
                | CppSymbolKind::DestructorDeclaration
        )
    }

    fn is_free_fn(&self) -> bool {
        matches!(
            self.kind,
            CppSymbolKind::FunctionDefinition | CppSymbolKind::FunctionDeclaration
        )
    }

    fn is_method(&self) -> bool {
        matches!(
            self.kind,
            CppSymbolKind::MethodDefinition | CppSymbolKind::MethodDeclaration
        )
    }
}

struct CallEdgeAgg {
    first_line: usize,
    lines: Vec<usize>,
    call_count: usize,
    callee: String,
    confidence: f64,
    reason: &'static str,
}

enum CppCallResolution {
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

struct CppReceiverEvidence {
    kind: &'static str,
    member: String,
    name: Option<String>,
    type_hint: Option<String>,
}

impl CppReceiverEvidence {
    fn to_json(&self) -> serde_json::Value {
        let mut obj = serde_json::json!({
            "kind": self.kind,
            "member": self.member,
        });
        if let Some(ref name) = self.name {
            obj["name"] = serde_json::json!(name);
        }
        if let Some(ref ty) = self.type_hint {
            obj["type"] = serde_json::json!(ty);
        }
        obj
    }
}

struct CppUnresolvedCallRecord {
    line: usize,
    expression: String,
    reason: &'static str,
    candidate_basis: Option<&'static str>,
    candidate_ids: Vec<String>,
    receiver: Option<CppReceiverEvidence>,
}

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

/// 从同限定名候选集（如 `.hpp` 声明与 `.cpp` 定义）中优先挑选实现定义；
/// 若出现多个同名定义且无法按优先文件消歧，则保守返回 Ambiguous。
fn pick_preferred_entry<'a>(
    entries: &[&'a CppSymEntry],
    preferred_files: Option<&BTreeSet<PathBuf>>,
    caller_file: &Path,
) -> CppCallResolution {
    let visible: Vec<&'a CppSymEntry> = entries
        .iter()
        .copied()
        .filter(|e| !e.is_static || e.file == caller_file)
        .collect();
    if visible.is_empty() {
        return CppCallResolution::Unresolved;
    }

    let defs: Vec<&'a CppSymEntry> = visible
        .iter()
        .copied()
        .filter(|e| e.is_definition)
        .collect();
    if defs.len() == 1 {
        return CppCallResolution::Resolved {
            target_id: defs[0].id.clone(),
            confidence: 0.0,
            reason: "",
        };
    }
    if defs.len() > 1 {
        let same_file: Vec<&'a CppSymEntry> = defs
            .iter()
            .copied()
            .filter(|e| e.file == caller_file)
            .collect();
        if same_file.len() == 1 {
            return CppCallResolution::Resolved {
                target_id: same_file[0].id.clone(),
                confidence: 0.0,
                reason: "",
            };
        }
        if let Some(pref) = preferred_files {
            let narrowed: Vec<&'a CppSymEntry> = defs
                .iter()
                .copied()
                .filter(|e| pref.contains(&e.file))
                .collect();
            if narrowed.len() == 1 {
                return CppCallResolution::Resolved {
                    target_id: narrowed[0].id.clone(),
                    confidence: 0.0,
                    reason: "",
                };
            }
        }
        return CppCallResolution::Ambiguous {
            candidates: defs.iter().map(|e| e.id.clone()).collect(),
            reason: "multiple-definitions-match-callee",
        };
    }

    // 仅存在声明节点：优先选用同文件或已 include 头文件中的声明。
    if visible.len() == 1 {
        return CppCallResolution::Resolved {
            target_id: visible[0].id.clone(),
            confidence: 0.0,
            reason: "",
        };
    }
    if let Some(pref) = preferred_files {
        let narrowed: Vec<&'a CppSymEntry> = visible
            .iter()
            .copied()
            .filter(|e| e.file == caller_file || pref.contains(&e.file))
            .collect();
        if narrowed.len() == 1 {
            return CppCallResolution::Resolved {
                target_id: narrowed[0].id.clone(),
                confidence: 0.0,
                reason: "",
            };
        }
    }
    CppCallResolution::Ambiguous {
        candidates: visible.iter().map(|e| e.id.clone()).collect(),
        reason: "multiple-declarations-match-callee",
    }
}

fn with_confidence(
    res: CppCallResolution,
    confidence: f64,
    reason: &'static str,
) -> CppCallResolution {
    match res {
        CppCallResolution::Resolved { target_id, .. } => CppCallResolution::Resolved {
            target_id,
            confidence,
            reason,
        },
        other => other,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn append_cpp_call_edges(
    nodes: &mut [CppGraphNode],
    file_ids: &BTreeMap<PathBuf, String>,
    file_rels: &BTreeMap<PathBuf, String>,
    entries: &[CppSymEntry],
    include_pairs: &[(PathBuf, PathBuf)],
    calls_by_file: &BTreeMap<PathBuf, Vec<CppCall>>,
    edges: &mut Vec<CppGraphEdge>,
    diagnostics: &mut Vec<serde_json::Value>,
) {
    if calls_by_file.is_empty() {
        return;
    }

    let include_closure = build_include_closure(include_pairs);

    // 多值索引：避免同名重载函数或 .hpp 声明 / .cpp 定义互相覆盖。
    let mut by_qualified: BTreeMap<&str, Vec<&CppSymEntry>> = BTreeMap::new();
    let mut by_simple_free: BTreeMap<&str, Vec<&CppSymEntry>> = BTreeMap::new();
    let mut by_method_name: BTreeMap<&str, Vec<&CppSymEntry>> = BTreeMap::new();
    let mut callables_by_file: BTreeMap<&Path, Vec<&CppSymEntry>> = BTreeMap::new();
    let mut class_bases: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut class_fields: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();

    for entry in entries {
        if matches!(entry.kind, CppSymbolKind::Class | CppSymbolKind::Struct)
            && !entry.base_classes.is_empty()
        {
            let target = class_bases.entry(entry.qualified_name.clone()).or_default();
            for b in &entry.base_classes {
                if !target.contains(b) {
                    target.push(b.clone());
                }
            }
            if entry.name != entry.qualified_name {
                let simple = class_bases.entry(entry.name.clone()).or_default();
                for b in &entry.base_classes {
                    if !simple.contains(b) {
                        simple.push(b.clone());
                    }
                }
            }
        }
        if entry.kind == CppSymbolKind::GlobalVariable {
            if let (Some(ref parent), Some(ref ftype)) = (&entry.parent_name, &entry.field_type) {
                class_fields
                    .entry(parent.clone())
                    .or_default()
                    .entry(entry.name.clone())
                    .or_insert_with(|| ftype.clone());
            }
        }
        if !entry.is_callable() {
            continue;
        }
        by_qualified
            .entry(entry.qualified_name.as_str())
            .or_default()
            .push(entry);
        if entry.is_free_fn() {
            by_simple_free
                .entry(entry.name.as_str())
                .or_default()
                .push(entry);
        }
        if entry.is_method() {
            by_method_name
                .entry(entry.name.as_str())
                .or_default()
                .push(entry);
        }
        callables_by_file
            .entry(entry.file.as_path())
            .or_default()
            .push(entry);
    }

    let mut resolved_calls: BTreeMap<(String, String), CallEdgeAgg> = BTreeMap::new();
    let mut unresolved_calls: BTreeMap<(String, String), (usize, usize)> = BTreeMap::new();
    let mut evidence_by_caller: BTreeMap<String, Vec<CppUnresolvedCallRecord>> = BTreeMap::new();

    for (file, calls) in calls_by_file {
        let Some(file_id) = file_ids.get(file) else {
            continue;
        };
        let file_rel = file_rels
            .get(file)
            .cloned()
            .unwrap_or_else(|| file.to_string_lossy().to_string());
        let file_callables = callables_by_file
            .get(file.as_path())
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let included = include_closure.get(file);

        for call in calls {
            let source_id =
                resolve_caller_id(file_callables, call).unwrap_or_else(|| file_id.clone());

            match resolve_cpp_callee(
                file,
                call,
                included,
                &by_qualified,
                &by_simple_free,
                &by_method_name,
                &class_bases,
                &class_fields,
            ) {
                CppCallResolution::Resolved {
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
                    if confidence > agg.confidence {
                        agg.confidence = confidence;
                        agg.reason = reason;
                    }
                }
                CppCallResolution::Ambiguous { candidates, reason } => {
                    diagnostics.push(serde_json::json!({
                        "severity": "info",
                        "kind": "cpp-call-ambiguous",
                        "code": "cpp-call-ambiguous",
                        "sourcePath": file_rel,
                        "caller": source_id,
                        "callee": call.callee_name,
                        "line": call.line,
                        "candidateCount": candidates.len(),
                        "reason": reason,
                    }));
                    let receiver = cpp_receiver_evidence(call);
                    let expr = call
                        .callee_qualified
                        .clone()
                        .or_else(|| {
                            call.receiver
                                .as_ref()
                                .map(|r| format!("{r}.{}", call.callee_name))
                        })
                        .unwrap_or_else(|| call.callee_name.clone());
                    evidence_by_caller.entry(source_id).or_default().push(
                        CppUnresolvedCallRecord {
                            line: call.line,
                            expression: expr,
                            reason,
                            candidate_basis: Some("ambiguous_symbol_name"),
                            candidate_ids: candidates,
                            receiver,
                        },
                    );
                }
                CppCallResolution::Unresolved => {
                    let is_std = call
                        .callee_qualified
                        .as_deref()
                        .is_some_and(|q| q.starts_with("std::"));
                    let is_noise = is_std
                        || is_cpp_stdlib_or_builtin(&call.callee_name)
                        || is_cpp_test_or_log_macro(&call.callee_name)
                        || (call.receiver.is_some() && is_cpp_common_stl_method(&call.callee_name));
                    if !is_noise {
                        let callee_display = call
                            .callee_qualified
                            .clone()
                            .unwrap_or_else(|| call.callee_name.clone());
                        let entry = unresolved_calls
                            .entry((file_rel.clone(), callee_display.clone()))
                            .or_insert((call.line, 0));
                        if call.line < entry.0 {
                            entry.0 = call.line;
                        }
                        entry.1 += 1;
                        evidence_by_caller.entry(source_id).or_default().push(
                            CppUnresolvedCallRecord {
                                line: call.line,
                                expression: callee_display,
                                reason: if call.receiver.is_some() {
                                    "receiver-call-unresolved"
                                } else {
                                    "call-target-unresolved"
                                },
                                candidate_basis: None,
                                candidate_ids: Vec::new(),
                                receiver: cpp_receiver_evidence(call),
                            },
                        );
                    }
                }
            }
        }
    }

    for ((source_id, target_id), mut agg) in resolved_calls {
        agg.lines.sort_unstable();
        edges.push(CppGraphEdge {
            kind: CppEdgeKind::Calls,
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

    for ((file_rel, callee_display), (first_line, count)) in unresolved_calls {
        diagnostics.push(serde_json::json!({
            "severity": "info",
            "kind": "cpp-call-unresolved",
            "code": "cpp-call-unresolved",
            "sourcePath": file_rel,
            "callee": callee_display,
            "line": first_line,
            "callCount": count,
        }));
    }

    attach_cpp_call_evidence(nodes, &evidence_by_caller);
}

fn cpp_receiver_evidence(call: &CppCall) -> Option<CppReceiverEvidence> {
    let recv = call.receiver.as_ref()?;
    let is_this = recv == "this";
    Some(CppReceiverEvidence {
        kind: if is_this { "this" } else { "unknown" },
        member: call.callee_name.clone(),
        name: (!is_this).then(|| recv.clone()),
        type_hint: call.receiver_type_hint.clone(),
    })
}

fn attach_cpp_call_evidence(
    nodes: &mut [CppGraphNode],
    evidence_by_caller: &BTreeMap<String, Vec<CppUnresolvedCallRecord>>,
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
            if let Some(ref recv) = rec.receiver {
                site["receiver"] = recv.to_json();
            }
            deduped
                .entry((rec.line as u64, expr, rec.reason.to_string()))
                .or_insert((site, indexed));
        }

        // 优先保留有候选的歧义站点，防止 0 候选未解析调用挤掉真实影响候选。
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

/// 匹配调用所属的函数/构造/析构/方法定义节点；
/// 优先按 `caller_qualified` + 行号区间精确区分同名重载构造函数。
fn resolve_caller_id(file_callables: &[&CppSymEntry], call: &CppCall) -> Option<String> {
    if let Some(ref qname) = call.caller_qualified {
        if let Some(exact) = file_callables
            .iter()
            .filter(|e| {
                e.is_definition
                    && e.qualified_name == *qname
                    && e.start_line <= call.line
                    && call.line <= e.end_line
            })
            .min_by_key(|e| e.end_line.saturating_sub(e.start_line))
        {
            return Some(exact.id.clone());
        }
        if let Some(any_def) = file_callables
            .iter()
            .find(|e| e.is_definition && e.qualified_name == *qname)
        {
            return Some(any_def.id.clone());
        }
    }

    file_callables
        .iter()
        .filter(|e| e.is_definition && e.start_line <= call.line && call.line <= e.end_line)
        .min_by_key(|e| e.end_line.saturating_sub(e.start_line))
        .map(|e| e.id.clone())
}

fn scope_candidates(call: &CppCall, suffix: &str) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(ref ns) = call.caller_namespace {
        out.push(format!("{ns}::{suffix}"));
    }
    for uns in &call.using_namespaces {
        let cand = format!("{uns}::{suffix}");
        if !out.contains(&cand) {
            out.push(cand);
        }
    }
    let plain = suffix.to_string();
    if !out.contains(&plain) {
        out.push(plain);
    }
    out
}

/// 在基类继承链上做有界 BFS 查找方法（max depth = 6，visited 防循环继承）。
fn resolve_method_in_bases(
    file: &Path,
    call: &CppCall,
    start_class: &str,
    method: &str,
    included: Option<&BTreeSet<PathBuf>>,
    by_qualified: &BTreeMap<&str, Vec<&CppSymEntry>>,
    class_bases: &BTreeMap<String, Vec<String>>,
) -> CppCallResolution {
    let mut visited: BTreeSet<String> = BTreeSet::new();
    visited.insert(start_class.to_string());
    let mut frontier: Vec<String> = vec![start_class.to_string()];

    for _depth in 0..MAX_INHERITANCE_DEPTH {
        if frontier.is_empty() {
            break;
        }
        let mut next: Vec<String> = Vec::new();
        for cur in frontier {
            let bases = class_bases.get(&cur).or_else(|| {
                cur.rsplit("::")
                    .next()
                    .and_then(|leaf| class_bases.get(leaf))
            });
            let Some(bases) = bases else {
                continue;
            };
            for base in bases {
                if !visited.insert(base.clone()) {
                    continue;
                }
                let suffix = format!("{base}::{method}");
                let mut hit = false;
                for cand in scope_candidates(call, &suffix) {
                    if let Some(entries) = by_qualified.get(cand.as_str()) {
                        let res = pick_preferred_entry(entries, included, file);
                        if !matches!(res, CppCallResolution::Unresolved) {
                            return res;
                        }
                        hit = true;
                    }
                }
                if !hit {
                    next.push(base.clone());
                }
            }
        }
        frontier = next;
    }
    CppCallResolution::Unresolved
}

/// 在当前类及基类字段表中查找显式声明的成员变量类型（如 `.hpp` 中 `std::shared_ptr<Worker> worker_;`）。
fn lookup_class_field_type(
    start_class: &str,
    field_name: &str,
    class_fields: &BTreeMap<String, BTreeMap<String, String>>,
    class_bases: &BTreeMap<String, Vec<String>>,
) -> Option<String> {
    let mut visited: BTreeSet<String> = BTreeSet::new();
    visited.insert(start_class.to_string());
    let mut frontier: Vec<String> = vec![start_class.to_string()];

    for _depth in 0..MAX_INHERITANCE_DEPTH {
        if frontier.is_empty() {
            break;
        }
        let mut next = Vec::new();
        for cur in frontier {
            let field_map = class_fields.get(&cur).or_else(|| {
                cur.rsplit("::")
                    .next()
                    .and_then(|leaf| class_fields.get(leaf))
            });
            if let Some(ty) = field_map.and_then(|m| m.get(field_name)) {
                return Some(ty.clone());
            }
            if let Some(bases) = class_bases.get(&cur).or_else(|| {
                cur.rsplit("::")
                    .next()
                    .and_then(|leaf| class_bases.get(leaf))
            }) {
                for base in bases {
                    if visited.insert(base.clone()) {
                        next.push(base.clone());
                    }
                }
            }
        }
        frontier = next;
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn resolve_cpp_callee(
    file: &Path,
    call: &CppCall,
    included: Option<&BTreeSet<PathBuf>>,
    by_qualified: &BTreeMap<&str, Vec<&CppSymEntry>>,
    by_simple_free: &BTreeMap<&str, Vec<&CppSymEntry>>,
    by_method_name: &BTreeMap<&str, Vec<&CppSymEntry>>,
    class_bases: &BTreeMap<String, Vec<String>>,
    class_fields: &BTreeMap<String, BTreeMap<String, String>>,
) -> CppCallResolution {
    // 1. this->foo()：先查本类，再沿基类继承链有界查找。
    if call.receiver.as_deref() == Some("this") {
        if let Some(ref cls) = call.caller_class {
            let key = format!("{cls}::{}", call.callee_name);
            if let Some(entries) = by_qualified.get(key.as_str()) {
                return with_confidence(
                    pick_preferred_entry(entries, included, file),
                    CONFIDENCE_THIS_OR_IMPLICIT_MEMBER,
                    "this-pointer-class-method-call",
                );
            }
            let inherited = resolve_method_in_bases(
                file,
                call,
                cls,
                &call.callee_name,
                included,
                by_qualified,
                class_bases,
            );
            if !matches!(inherited, CppCallResolution::Unresolved) {
                return with_confidence(
                    inherited,
                    CONFIDENCE_INHERITED_METHOD,
                    "inherited-class-method-call",
                );
            }
        }
        return CppCallResolution::Unresolved;
    }

    // 2. obj.foo() / ptr->foo() / this->field_->foo()：优先显式局部变量或类字段类型（含智能指针解包），
    // 并沿基类继承链查找；仅对非容器/智能指针辅助方法执行全仓唯一名启发式兜底。
    if let Some(ref recv) = call.receiver {
        let effective_type = call.receiver_type_hint.clone().or_else(|| {
            let cls = call.caller_class.as_deref()?;
            let field_name = recv
                .strip_prefix("this->")
                .or_else(|| recv.strip_prefix("this."))
                .unwrap_or(recv);
            if field_name.contains("->") || field_name.contains('.') {
                return None;
            }
            lookup_class_field_type(cls, field_name, class_fields, class_bases)
        });

        if let Some(ref ty) = effective_type {
            let suffix = format!("{ty}::{}", call.callee_name);
            for cand in scope_candidates(call, &suffix) {
                if let Some(entries) = by_qualified.get(cand.as_str()) {
                    let res = pick_preferred_entry(entries, included, file);
                    if !matches!(res, CppCallResolution::Unresolved) {
                        return with_confidence(
                            res,
                            CONFIDENCE_TYPED_RECEIVER,
                            "typed-receiver-method-call",
                        );
                    }
                }
            }
            let inherited = resolve_method_in_bases(
                file,
                call,
                ty,
                &call.callee_name,
                included,
                by_qualified,
                class_bases,
            );
            if !matches!(inherited, CppCallResolution::Unresolved) {
                return with_confidence(
                    inherited,
                    CONFIDENCE_INHERITED_METHOD,
                    "typed-receiver-inherited-method-call",
                );
            }
        }

        if is_cpp_smart_ptr_or_container_method(&call.callee_name)
            || is_cpp_common_stl_method(&call.callee_name)
        {
            return CppCallResolution::Unresolved;
        }

        if let Some(entries) = by_method_name.get(call.callee_name.as_str()) {
            // 将同一方法的 .hpp 声明和 .cpp 定义视为 1 个逻辑方法，防止误判歧义。
            let logical_methods: BTreeSet<&str> =
                entries.iter().map(|e| e.qualified_name.as_str()).collect();
            return match logical_methods.len() {
                1 => with_confidence(
                    pick_preferred_entry(entries, included, file),
                    CONFIDENCE_UNIQUE_METHOD_HEURISTIC,
                    "unique-project-method-name-heuristic",
                ),
                n if n > 1 => {
                    // 按逻辑方法分组，每个方法优先取实现定义 ID（无定义时退回声明 ID），避免声明+定义双重计数。
                    let mut by_logical: BTreeMap<&str, Vec<&CppSymEntry>> = BTreeMap::new();
                    for e in entries {
                        by_logical
                            .entry(e.qualified_name.as_str())
                            .or_default()
                            .push(e);
                    }
                    let mut candidates: Vec<String> = Vec::new();
                    for group in by_logical.into_values() {
                        let defs: Vec<&&CppSymEntry> =
                            group.iter().filter(|e| e.is_definition).collect();
                        if !defs.is_empty() {
                            for d in defs {
                                candidates.push(d.id.clone());
                            }
                        } else {
                            for d in group {
                                candidates.push(d.id.clone());
                            }
                        }
                    }
                    CppCallResolution::Ambiguous {
                        candidates,
                        reason: "multiple-classes-define-method",
                    }
                }
                _ => CppCallResolution::Unresolved,
            };
        }
        return CppCallResolution::Unresolved;
    }

    // 3. 限定调用 Scope::fn()：跳过 std::*，其余结合命名空间与 using namespace 匹配。
    if let Some(ref q) = call.callee_qualified {
        if q.starts_with("std::") {
            return CppCallResolution::Unresolved;
        }
        let mut candidates = vec![q.clone()];
        for scoped in scope_candidates(call, q) {
            if !candidates.contains(&scoped) {
                candidates.push(scoped);
            }
        }
        for cand in candidates {
            if let Some(entries) = by_qualified.get(cand.as_str()) {
                let res = pick_preferred_entry(entries, included, file);
                if !matches!(res, CppCallResolution::Unresolved) {
                    return with_confidence(res, CONFIDENCE_QUALIFIED, "qualified-cpp-call");
                }
            }
        }
        return CppCallResolution::Unresolved;
    }

    // 4. 未限定调用 foo()：
    // 4a. 类成员函数内隐式 this 调用（如 Logger::~Logger() 调 log(...)，含继承链回退）。
    if let Some(ref cls) = call.caller_class {
        let member_key = format!("{cls}::{}", call.callee_name);
        if let Some(entries) = by_qualified.get(member_key.as_str()) {
            let res = pick_preferred_entry(entries, included, file);
            if !matches!(res, CppCallResolution::Unresolved) {
                return with_confidence(
                    res,
                    CONFIDENCE_THIS_OR_IMPLICIT_MEMBER,
                    "implicit-this-class-method-call",
                );
            }
        }
        let inherited = resolve_method_in_bases(
            file,
            call,
            cls,
            &call.callee_name,
            included,
            by_qualified,
            class_bases,
        );
        if !matches!(inherited, CppCallResolution::Unresolved) {
            return with_confidence(
                inherited,
                CONFIDENCE_INHERITED_METHOD,
                "inherited-class-method-call",
            );
        }
    }

    // 4b. 同文件自由函数定义优先（含 static 及匿名命名空间辅助函数）。
    let cands = scope_candidates(call, &call.callee_name);
    for cand in &cands {
        if let Some(entries) = by_qualified.get(cand.as_str()) {
            let same_defs: Vec<&CppSymEntry> = entries
                .iter()
                .copied()
                .filter(|e| e.is_free_fn() && e.is_definition && e.file == file)
                .collect();
            if same_defs.len() == 1 {
                return CppCallResolution::Resolved {
                    target_id: same_defs[0].id.clone(),
                    confidence: CONFIDENCE_SAME_FILE,
                    reason: "same-file-function-call",
                };
            }
        }
    }

    // 4c. 通过已解析的 `#include` 传递闭包匹配头文件声明 -> 全局非 static 定义。
    if let Some(headers) = included {
        for cand in &cands {
            if let Some(entries) = by_qualified.get(cand.as_str()) {
                let declared_in_header = entries
                    .iter()
                    .any(|e| e.is_free_fn() && headers.contains(&e.file));
                if declared_in_header {
                    let res = pick_preferred_entry(entries, included, file);
                    if let CppCallResolution::Resolved { target_id, .. } = res {
                        let is_def = entries.iter().any(|e| e.id == target_id && e.is_definition);
                        return CppCallResolution::Resolved {
                            target_id,
                            confidence: if is_def {
                                CONFIDENCE_HEADER_DECLARED_DEF
                            } else {
                                CONFIDENCE_HEADER_DECL_ONLY
                            },
                            reason: if is_def {
                                "header-declared-definition-call"
                            } else {
                                "included-header-declaration-call"
                            },
                        };
                    }
                    return res;
                }
            }
        }
    }

    // 4d. 标准库/内建函数不做跨文件盲配。
    if is_cpp_stdlib_or_builtin(&call.callee_name) {
        return CppCallResolution::Unresolved;
    }

    // 4e. 命名空间 / 全仓唯一非 static 自由函数定义兜底。
    for cand in &cands {
        if let Some(entries) = by_qualified.get(cand.as_str()) {
            let visible_defs: Vec<&CppSymEntry> = entries
                .iter()
                .copied()
                .filter(|e| e.is_free_fn() && e.is_definition && (!e.is_static || e.file == file))
                .collect();
            if visible_defs.len() == 1 {
                return CppCallResolution::Resolved {
                    target_id: visible_defs[0].id.clone(),
                    confidence: CONFIDENCE_UNIQUE_PROJECT_FREE,
                    reason: "unique-project-function-call",
                };
            }
            if visible_defs.len() > 1 {
                return CppCallResolution::Ambiguous {
                    candidates: visible_defs.iter().map(|e| e.id.clone()).collect(),
                    reason: "multiple-project-function-definitions",
                };
            }
        }
    }

    if let Some(entries) = by_simple_free.get(call.callee_name.as_str()) {
        let visible_defs: Vec<&CppSymEntry> = entries
            .iter()
            .copied()
            .filter(|e| e.is_definition && (!e.is_static || e.file == file))
            .collect();
        return match visible_defs.len() {
            1 => CppCallResolution::Resolved {
                target_id: visible_defs[0].id.clone(),
                confidence: CONFIDENCE_UNIQUE_PROJECT_FREE,
                reason: "unique-project-function-call",
            },
            n if n > 1 => CppCallResolution::Ambiguous {
                candidates: visible_defs.iter().map(|e| e.id.clone()).collect(),
                reason: "multiple-project-function-definitions",
            },
            _ => CppCallResolution::Unresolved,
        };
    }

    CppCallResolution::Unresolved
}
