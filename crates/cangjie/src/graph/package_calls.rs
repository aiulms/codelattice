//! 包内和导入的简单自由函数与方法调用统一消歧。按模块、声明包和名称建索引，不按文件先后决胜。
use super::*;
use crate::extractors::references::{ImportBindingTable, ImportKind};
use method_calls::{
    attempt_confirmation, condition, visibility_disposition, Attempt, PartitionOutcome,
    VisibilityDecision,
};
use serde_json::{json, Map, Value};

// 失败输入只提供负面排除依据。包含该词（甚至注释中出现）也不能认定没有重载。
// 从同一份源码采集，不二次读盘。不可读、发现失败、缺失原文一律拒绝唯一性。
#[derive(Default)]
pub(super) struct Missing {
    overflow: bool,
    unscoped: bool,
    files: HashSet<String>,
    names: HashSet<String>,
    scopes: HashMap<(String, String), HashSet<String>>,
}
impl Missing {
    pub(super) fn record(&mut self, file: &str, source: &str, module: Option<String>) {
        let Some(module) = module else {
            // 无法归属 module 的失败文件可能包含任意同名/同类型声明，保守阻断确认。
            self.unscoped = true;
            self.files.insert(file.into());
            return;
        };
        self.files.insert(file.into());
        let words = source
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .filter(|s| !s.is_empty());
        // 仅用文件开头无修饰的单行包声明排除其它包，其他形式保守降级。
        let package = source
            .trim_start()
            .lines()
            .next()
            .and_then(|l| l.strip_prefix("package "))
            .map(str::trim)
            .filter(|s| {
                !s.is_empty()
                    && s.chars()
                        .all(|c| c.is_alphanumeric() || c == '_' || c == '.')
            })
            .unwrap_or("");
        let scope = self.scopes.entry((module, package.into())).or_default();
        for word in words {
            // 失败输入过大时保守停止确认，避免残缺大文件留下无界词表。
            if self.names.len() >= 65536 || word.len() > 1024 {
                self.overflow = true;
                break;
            }
            scope.insert(word.into());
            self.names.insert(word.into());
        }
    }
}

fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(default)
}

// 候选扫描预算：阻止同名重载组 × 大量调用点的无界笛卡尔积；耗尽时必须显式
// 标记 indexLimited/candidateIndexIncomplete 并把未知总数保留为 null。
fn charge_scan(budget: &mut usize, cost: usize) -> bool {
    if *budget >= cost {
        *budget -= cost;
        true
    } else {
        *budget = 0;
        false
    }
}

// 前向页只展示 12 个 ID。额外关联仅在建图期间保留，随后转换成目标侧的位置索引。
// 按整图额外 ID 字节计费，防止同名组与大量调用点产生无界笛卡尔积。
// 超预算时保留真实 candidateCount，但明确 indexLimited，并让 attach 阶段把图标记为不完整。
fn site_candidate_display_limit() -> usize {
    static LIMIT: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *LIMIT.get_or_init(|| env_usize("CODELATTICE_CJ_SITE_CANDIDATE_LIMIT", 12).clamp(1, 64))
}

fn site_candidate_index_limit() -> usize {
    static LIMIT: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *LIMIT.get_or_init(|| env_usize("CODELATTICE_CJ_SITE_CANDIDATE_MAX", 4096).clamp(1, 100_000))
}

fn record_candidates<T: AsRef<str>>(site: &mut Value, ids: &[T], budget: &mut usize) {
    let display_limit = site_candidate_display_limit();
    let index_limit = site_candidate_index_limit();
    let split = ids.len().min(display_limit).min(index_limit);
    site["candidateCount"] = json!(ids.len());
    site["candidateIds"] = json!(ids[..split]
        .iter()
        .map(|id| id.as_ref().to_string())
        .collect::<Vec<_>>());
    if ids.len() > index_limit {
        site["siteCandidateLimit"] = json!(index_limit);
        site["indexLimited"] = json!(true);
        site["candidateIndexIncomplete"] = json!(true);
    }
    if split < ids.len() {
        site["candidatesTruncated"] = json!(true);
        site["candidateDisplayLimit"] = json!(display_limit);
        let index_end = ids.len().min(index_limit);
        let extra: Vec<&str> = ids[split..index_end].iter().map(|id| id.as_ref()).collect();
        if !extra.is_empty() {
            let cost = extra.iter().map(|id| id.len() + 64).sum::<usize>();
            if let Some(rest) = budget.checked_sub(cost) {
                *budget = rest;
                site["indexOnlyIds"] = json!(extra);
            } else {
                // 预算耗尽不能伪造完整的反向索引；保留展示候选并显式标记不完整。
                site["indexLimited"] = json!(true);
                site["candidateIndexIncomplete"] = json!(true);
            }
        }
    }
}

fn partitions_json(parts: &[PartitionOutcome]) -> Value {
    Value::Array(
        parts
            .iter()
            .filter(|p| p.status != "inactive")
            .map(|p| {
                json!({
                    "platforms": p.platforms,
                    "status": p.status,
                    "targetIds": p.target_ids,
                    "reason": p.reason,
                })
            })
            .collect(),
    )
}

// 失败文件词表与当前作用域：仅同 module 且同 package（或空包声明）的失败输入
// 才可能遮蔽当前包/类型/方法名；无法归属 module 时保守阻断。
// wildcard_packages 来自上下文文件的通配导入目标包：这些包中的失败文件可能参与
// 解析（例如隐藏的重载或 helper），即便词表未直接命中也要阻断确认。
fn missing_conflicts(
    missing: &Missing,
    complete: bool,
    scopes: &[Option<&(String, String)>],
    wildcard_packages: &[String],
    words: &[String],
) -> bool {
    if complete {
        return false;
    }
    if missing.overflow || missing.unscoped {
        return true;
    }
    if !wildcard_packages.is_empty()
        && missing
            .scopes
            .iter()
            .any(|((_, package), _)| wildcard_packages.iter().any(|w| w == package))
    {
        return true;
    }
    missing.scopes.iter().any(|((module, package), set)| {
        let scope_match = scopes
            .iter()
            .flatten()
            .any(|(m, p)| m == module && (package.is_empty() || package == p.as_str()));
        scope_match && words.iter().any(|word| set.contains(word))
    })
}

fn simple_ident(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c == '_' || c.is_alphabetic() => {}
        _ => return false,
    }
    chars.all(|c| c == '_' || c.is_alphanumeric())
}

/// 仅 `let` 或块内可证从未被重新赋值的 `var` 可参与初始化类型传播；
/// 旧缓存缺少 bindingKeyword/reassigned 时一律视为不可传播。
fn binding_is_propagatable(decl: &Value) -> bool {
    match decl["bindingKeyword"].as_str() {
        Some("let") => true,
        Some("var") => decl["reassigned"] == false,
        _ => false,
    }
}

/// 从函数声明 signature 中提取显式、非泛型、简单的 userType 返回类型名。
///
/// 只接受 `(...): Type` 且 Type 为单个简单标识符；泛型函数（以 `<` 开头）、
/// 泛型返回（`Option<W>`）、限定名、可选/函数类型与泛型约束一律返回 None。
fn simple_return_type_from_signature(signature: &str) -> Option<String> {
    let mut chars = signature.char_indices();
    if !matches!(chars.next(), Some((_, '('))) {
        return None;
    }
    let mut depth = 0usize;
    let mut close = None;
    for (index, ch) in signature.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    close = Some(index);
                    break;
                }
            }
            _ => {}
        }
    }
    let rest = signature.get(close? + 1..)?.trim_start();
    let type_part = rest.strip_prefix(':')?.trim();
    simple_ident(type_part).then(|| type_part.to_string())
}

enum GroupOutcome {
    IndexLimited,
    Confirmed,
    Partial {
        residual_ids: Vec<String>,
        partitions: Vec<PartitionOutcome>,
    },
    NotConfirmed {
        reason: &'static str,
        partitions: Option<Vec<PartitionOutcome>>,
    },
    /// 分组存在但无法尝试确认（例如类型声明不唯一）；候选 id 已按原逻辑收集。
    Retained,
}

#[allow(clippy::too_many_arguments)]
fn evaluate_method_group(
    edges: &mut Vec<GraphEdge>,
    facts: &HashMap<String, Map<String, Value>>,
    caller: &GraphNode,
    caller_file: &str,
    type_same_scope: bool,
    type_node: Option<&GraphNode>,
    group: &[&GraphNode],
    site: &Value,
    owner_key: &str,
    receiver_kind: &str,
    receiver_type: &str,
    receiver_binding: &Value,
    conflict: bool,
    inheritance_blocked: Option<&'static str>,
    scan_budget: &mut usize,
    ids: &mut Vec<String>,
) -> GroupOutcome {
    if !charge_scan(scan_budget, group.len().saturating_mul(2)) {
        return GroupOutcome::IndexLimited;
    }
    for target in group {
        let private = target.properties["visibility"] == "private";
        if private && (caller.properties["ownerName"] != owner_key || !type_same_scope) {
            continue;
        }
        if !type_same_scope && target.properties["visibility"] != "public" {
            continue;
        }
        let fixed = site["argumentFormUnknown"] != true
            && site["argumentCount"].is_number()
            && target.properties["arity"].is_number()
            && facts.get(&target.id).is_some_and(|f| {
                f.contains_key("signature") && !f.contains_key("hasNamedParameters")
            });
        if !fixed || site["argumentCount"] == target.properties["arity"] {
            ids.push(target.id.clone());
        }
    }
    let Some(t) = type_node else {
        return GroupOutcome::Retained;
    };
    match attempt_confirmation(
        edges,
        facts,
        caller,
        caller_file,
        type_same_scope,
        t,
        group,
        site,
        receiver_kind,
        receiver_type,
        receiver_binding,
        conflict,
        inheritance_blocked,
    ) {
        Attempt::FullyConfirmed => GroupOutcome::Confirmed,
        Attempt::PartiallyConfirmed {
            residual_ids,
            partitions,
        } => GroupOutcome::Partial {
            residual_ids,
            partitions,
        },
        Attempt::NotConfirmed { reason, partitions } => {
            GroupOutcome::NotConfirmed { reason, partitions }
        }
    }
}

pub(super) fn resolve(
    output: &mut CangjieGraphOutput,
    facts: &mut HashMap<String, Map<String, Value>>,
    packages: &BTreeMap<PathBuf, String>,
    project: &CangjieProject,
    imports: &ImportBindingTable,
    missing: &Missing,
) {
    let unreadable = missing.overflow
        || !output.analysis.complete
            && (output.analysis.failed_files.is_empty()
                || output
                    .analysis
                    .failed_files
                    .iter()
                    .any(|f| f.stage != "parse" || !missing.files.contains(&f.file)));
    let complete = output.analysis.complete;
    // 统一文件身份：project.source_files 一律为规范化绝对路径，图/imports 键以相对路径表达。
    let mut source_by_rel: HashMap<String, String> = HashMap::new();
    for file in &project.source_files {
        let rel = crate::project::relative_path(&project.root, file);
        source_by_rel.insert(rel, file.to_string_lossy().into_owned());
    }
    for path in imports.functions.keys() {
        let rel = crate::project::relative_path(&project.root, Path::new(path));
        source_by_rel.entry(rel).or_insert_with(|| path.clone());
    }
    let source_for = |rel: &str| -> String {
        source_by_rel.get(rel).cloned().unwrap_or_else(|| {
            let path = project.root.join(rel);
            let normalized = path.canonicalize().unwrap_or(path);
            normalized.to_string_lossy().into_owned()
        })
    };
    let wildcard_packages_for = |files: &[&str]| -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for file in files {
            let source = source_for(file);
            if let Some(packages) = imports.wildcard_packages_for(&source) {
                for package in packages {
                    if !out.iter().any(|existing| existing == package) {
                        out.push(package.clone());
                    }
                }
            }
        }
        out
    };
    let missing_conflicts_for =
        |scopes: &[Option<&(String, String)>], files: &[&str], words: &[String]| -> bool {
            unreadable
                || missing_conflicts(
                    missing,
                    complete,
                    scopes,
                    &wildcard_packages_for(files),
                    words,
                )
        };
    let mut scopes: HashMap<String, (String, String)> = HashMap::new();
    let mut by_file = HashMap::new();
    for (path, table) in &imports.functions {
        let rel = crate::project::relative_path(&project.root, Path::new(path));
        by_file.insert(rel, table);
    }
    for (file, package) in packages {
        let Some(module) = crate::extractors::references::module_root_for_file(project, file)
        else {
            continue;
        };
        let rel = crate::project::relative_path(&project.root, file);
        scopes.insert(rel, (module, (*package).clone()));
    }
    let mut inherited = HashSet::new();
    let mut methods = HashMap::<_, Vec<_>>::new();
    let mut fields = HashMap::new();
    let mut unbound = HashMap::new();
    let mut names: HashMap<_, Vec<_>> = HashMap::new();
    let mut type_nodes: HashMap<_, Vec<_>> = HashMap::new();
    // 按 (包名, 类型名) 预索引类型节点，避免限定名基类解析每次线性扫描全部 type_nodes。
    let mut type_nodes_by_pkg: HashMap<(&str, &str), Vec<&GraphNode>> = HashMap::new();
    let mut nodes = HashMap::new();
    let mut owners = HashMap::new();
    let mut callers = Vec::new();
    for n in &output.nodes {
        let p = &n.properties;
        let Some(file) = p["sourcePath"].as_str() else {
            continue;
        };
        let scope = scopes.get(file);
        if p["ownerName"].is_string() {
            owners.insert(n.id.as_str(), (n, file, scope));
        }
        if facts
            .get(&n.id)
            .is_some_and(|f| f.contains_key("unresolvedCalls"))
        {
            callers.push((n, file, scope));
        }
        if facts
            .get(&n.id)
            .is_some_and(|f| f.contains_key("declaredBases"))
        {
            inherited.insert((file, n.label.as_str()));
        }
        if let Some(scope) = scope {
            if matches!(
                p["symbolKind"].as_str(),
                Some("class" | "struct" | "interface" | "enum")
            ) {
                type_nodes
                    .entry((scope, n.label.as_str()))
                    .or_default()
                    .push(n);
                type_nodes_by_pkg
                    .entry((scope.1.as_str(), n.label.as_str()))
                    .or_default()
                    .push(n);
            }
            if matches!(
                p["symbolKind"].as_str(),
                Some("class" | "struct" | "interface")
            ) {
                let mut values = facts
                    .get(&n.id)
                    .and_then(|f| f.get("declaredFields"))
                    .cloned()
                    .unwrap_or_default();
                if let Some(map) = values.as_object_mut() {
                    for field in map.values_mut().filter(|v| v.is_object()) {
                        field["file"] = json!(file);
                    }
                }
                fields
                    .entry((scope, n.label.as_str()))
                    .and_modify(|v| *v = Value::Null)
                    .or_insert(values);
            }
        }
        if p["symbolKind"] == "method" {
            if let Some(owner) = p["ownerName"].as_str() {
                methods
                    .entry((scope, owner, n.label.rsplit('.').next().unwrap()))
                    .or_default()
                    .push(n);
            }
        }
        if n.kind == NodeKind::Symbol && p["ownerName"].is_null() {
            nodes.insert(n.id.as_str(), n);
            if let Some(scope) = scope {
                names.entry((scope, n.label.as_str())).or_default().push(n);
            }
        }
    }
    let mut budget = env_usize("CODELATTICE_CJ_CANDIDATE_BUDGET_BYTES", 8 * 1024 * 1024);
    let mut scan_budget = env_usize("CODELATTICE_CJ_CANDIDATE_SCAN_BUDGET", 4_000_000);
    callers.sort_unstable_by(|a, b| a.0.id.cmp(&b.0.id));
    // 先把待处理调用点取出，避免可变借用 facts 与只读解析闭包冲突。
    let mut work = Vec::new();
    for (caller, file, scope) in callers {
        let Some(Value::Array(gaps)) = facts
            .get_mut(&caller.id)
            .and_then(|fact| fact.remove("unresolvedCalls"))
        else {
            continue;
        };
        work.push((caller, file, scope, gaps));
    }
    let mut pending_gaps: Vec<(String, Value)> = Vec::new();
    {
        // 合并同包可见声明、显式/通配导入目标与未知导入证据，按声明 ID 去重。
        // 任一未排除竞争者或未知重导出都阻断唯一性证明（初始化与返回类型解析共用）。
        let resolve_visible_symbol = |name: &str,
                                      context_file: &str,
                                      context_scope: Option<&(String, String)>|
         -> Result<
            Option<(String, String, String, String)>,
            &'static str,
        > {
            if !simple_ident(name) {
                return Ok(None);
            }
            let source = source_for(context_file);
            let mut found: HashMap<String, (String, String, String, String)> = HashMap::new();
            if let Some(sc) = context_scope {
                if let Some(group) = names.get(&(sc, name)) {
                    for symbol in group {
                        let p = &symbol.properties;
                        let same_file = p["sourcePath"] == context_file;
                        if same_file || p["visibility"] != "private" {
                            found.insert(
                                symbol.id.clone(),
                                (
                                    p["symbolKind"].as_str().unwrap_or("").to_owned(),
                                    symbol.id.clone(),
                                    symbol.label.clone(),
                                    p["sourcePath"].as_str().unwrap_or("").to_owned(),
                                ),
                            );
                        }
                    }
                }
            }
            if let Some(table) = imports.functions.get(&source) {
                if !table.unknown_stars.is_empty() {
                    return Err("ambiguous_initializer_import");
                }
                if let Some(item) = table.names.get(name) {
                    for id in item.targets.keys() {
                        let Some(node) = nodes.get(id.as_str()) else {
                            return Err("ambiguous_initializer_import");
                        };
                        let p = &node.properties;
                        if !p["ownerName"].is_null() {
                            return Err("ambiguous_initializer_import");
                        }
                        found.insert(
                            node.id.clone(),
                            (
                                p["symbolKind"].as_str().unwrap_or("").to_owned(),
                                node.id.clone(),
                                node.label.clone(),
                                p["sourcePath"].as_str().unwrap_or("").to_owned(),
                            ),
                        );
                    }
                    if !item.unknown.is_empty() {
                        // 非函数导入（class/struct 等）也会进入 unknown 词集；只有能由
                        // 唯一合法绑定完整解释时才视为已知导入，否则保守拒绝。
                        if !item.targets.is_empty() {
                            return Err("ambiguous_initializer_import");
                        }
                        let mut explained = 0usize;
                        let mut bindings_resolved = Vec::new();
                        if let Some(list) =
                            imports.bindings.get(&(source.clone(), name.to_string()))
                        {
                            for binding in list {
                                if binding.target_file.is_empty()
                                    || binding.target_name.is_empty()
                                    || binding.import_kind == ImportKind::PackageAlias
                                {
                                    return Err("ambiguous_initializer_import");
                                }
                                let rel = crate::project::relative_path(
                                    &project.root,
                                    Path::new(&binding.target_file),
                                );
                                let target_scope = scopes.get(rel.as_str());
                                let symbols: Vec<&GraphNode> = target_scope
                                    .and_then(|sc| names.get(&(sc, binding.target_name.as_str())))
                                    .into_iter()
                                    .flatten()
                                    .filter(|symbol| symbol.properties["sourcePath"] == rel)
                                    .copied()
                                    .collect();
                                if symbols.len() != 1 {
                                    return Err("ambiguous_initializer_import");
                                }
                                let node = symbols[0];
                                let p = &node.properties;
                                let visible = p["visibility"] == "public"
                                    || (target_scope == context_scope
                                        && p["visibility"] != "private");
                                if !visible {
                                    return Err("ambiguous_initializer_import");
                                }
                                explained += 1;
                                bindings_resolved.push((node, rel.to_string()));
                            }
                        }
                        if explained == 0 || item.unknown.len() > explained {
                            return Err("ambiguous_initializer_import");
                        }
                        for (node, rel) in bindings_resolved {
                            let p = &node.properties;
                            found.insert(
                                node.id.clone(),
                                (
                                    p["symbolKind"].as_str().unwrap_or("").to_owned(),
                                    node.id.clone(),
                                    node.label.clone(),
                                    rel,
                                ),
                            );
                        }
                    }
                }
            } else if let Some(list) = imports.bindings.get(&(source.clone(), name.to_string())) {
                for binding in list {
                    if binding.target_file.is_empty()
                        || binding.target_name.is_empty()
                        || binding.import_kind == ImportKind::PackageAlias
                    {
                        return Err("ambiguous_initializer_import");
                    }
                    let rel = crate::project::relative_path(
                        &project.root,
                        Path::new(&binding.target_file),
                    );
                    let target_scope = scopes.get(rel.as_str());
                    let symbols: Vec<&GraphNode> = target_scope
                        .and_then(|sc| names.get(&(sc, binding.target_name.as_str())))
                        .into_iter()
                        .flatten()
                        .filter(|symbol| symbol.properties["sourcePath"] == rel)
                        .copied()
                        .collect();
                    if symbols.len() != 1 {
                        return Err("ambiguous_initializer_import");
                    }
                    let node = symbols[0];
                    let p = &node.properties;
                    let visible = p["visibility"] == "public"
                        || (target_scope == context_scope && p["visibility"] != "private");
                    if !visible {
                        return Err("ambiguous_initializer_import");
                    }
                    found.insert(
                        node.id.clone(),
                        (
                            p["symbolKind"].as_str().unwrap_or("").to_owned(),
                            node.id.clone(),
                            node.label.clone(),
                            rel.to_string(),
                        ),
                    );
                }
            }
            match found.len() {
                0 => Ok(None),
                1 => Ok(found.into_values().next()),
                _ => Err("ambiguous_initializer_symbol"),
            }
        };
        let resolve_initializer_symbol =
            |name: &str, context_file: &str, context_scope: Option<&(String, String)>| {
                resolve_visible_symbol(name, context_file, context_scope)
            };
        let generic_params_for =
            |caller: &GraphNode, scope: Option<&(String, String)>| -> Vec<String> {
                let mut out: Vec<String> = Vec::new();
                let mut push = |value: &str| {
                    if !out.iter().any(|existing| existing == value) {
                        out.push(value.to_string());
                    }
                };
                if let Some(fact) = facts.get(&caller.id) {
                    if let Some(items) = fact.get("typeParameters").and_then(Value::as_array) {
                        for item in items.iter().filter_map(Value::as_str) {
                            push(item);
                        }
                    }
                }
                if let Some(owner) = caller.properties["ownerName"].as_str() {
                    if let Some(group) = scope.and_then(|sc| type_nodes.get(&(sc, owner))) {
                        for node in group {
                            if let Some(items) = facts
                                .get(&node.id)
                                .and_then(|fact| fact.get("typeParameters"))
                                .and_then(Value::as_array)
                            {
                                for item in items.iter().filter_map(Value::as_str) {
                                    push(item);
                                }
                            }
                        }
                    }
                }
                out
            };
        // 类型引用解析（成员竞争与继承检查共用）：
        // - 保留完整限定路径（`lib.Base` / `demo.lib.Base`），依据声明文件 import 语句解析包限定符；
        // - 简单名走同包可见声明 + 显式/通配导入（含重导出证据）；
        // - 无法唯一证明目标时返回 Err，由调用方保守阻断确认。
        let resolve_type_reference =
            |raw: &str,
             ctx_file: &str,
             ctx_scope: Option<&(String, String)>|
             -> Result<(String, String, String, String), &'static str> {
                let base = raw.trim();
                let base = base.split('<').next().unwrap_or(base).trim();
                if base.is_empty() {
                    return Err("inherited_base_unresolved");
                }
                if let Some((qualifier, type_name)) = base.rsplit_once('.') {
                    let source = source_for(ctx_file);
                    let Some(package) = imports.package_qualifier(&source, qualifier) else {
                        return Err("inherited_base_unresolved");
                    };
                    let ctx_package = ctx_scope.map(|(_, package)| package.as_str());
                    let ctx_module = ctx_scope.map(|(module, _)| module.as_str());
                    let mut found: Vec<(String, String, String, String)> = Vec::new();
                    if let Some(group) = type_nodes_by_pkg.get(&(package.as_str(), type_name)) {
                        for node in group {
                            let kind = node.properties["symbolKind"]
                                .as_str()
                                .unwrap_or("")
                                .to_string();
                            if !matches!(kind.as_str(), "class" | "struct" | "interface" | "enum") {
                                continue;
                            }
                            let file = node.properties["sourcePath"]
                                .as_str()
                                .unwrap_or("")
                                .to_string();
                            let visible = if file == ctx_file {
                                true
                            } else {
                                match node.properties["visibility"].as_str() {
                                    Some("public") => true,
                                    Some("internal") => match ctx_package {
                                        Some(importer) => {
                                            importer == package.as_str()
                                                || importer.starts_with(&format!("{package}."))
                                        }
                                        None => false,
                                    },
                                    Some("protected") => ctx_module.is_some_and(|module| {
                                        scopes.get(file.as_str()).is_some_and(
                                            |(target_module, _)| target_module == module,
                                        )
                                    }),
                                    _ => false,
                                }
                            };
                            if visible && !found.iter().any(|(_, id, _, _)| id == &node.id) {
                                found.push((kind, node.id.clone(), node.label.clone(), file));
                            }
                        }
                    }
                    if found.len() == 1 {
                        return Ok(found.remove(0));
                    }
                    return Err("inherited_base_unresolved");
                }
                match resolve_visible_symbol(base, ctx_file, ctx_scope) {
                    Ok(Some((kind, id, label, file)))
                        if matches!(kind.as_str(), "class" | "struct" | "interface" | "enum") =>
                    {
                        Ok((kind, id, label, file))
                    }
                    _ => Err("inherited_base_unresolved"),
                }
            };
        // 裸 callee 的成员竞争检查：owner 自身/继承链/extend 的同名成员会遮蔽顶层 helper。
        let member_competition = |caller: &GraphNode,
                                  caller_file: &str,
                                  scope: Option<&(String, String)>,
                                  callee: &str|
         -> bool {
            let Some(owner) = caller.properties["ownerName"].as_str() else {
                return false;
            };
            let mut stack: Vec<(String, String, Option<(String, String)>)> =
                vec![(owner.to_string(), caller_file.to_string(), scope.cloned())];
            let mut visited: HashSet<String> = HashSet::new();
            while let Some((type_ref, ctx_file, ctx_scope)) = stack.pop() {
                let mut resolved: Vec<(String, String, String, String)> = Vec::new();
                if let Some(sc) = ctx_scope.as_ref() {
                    if let Some(group) = type_nodes.get(&(sc, type_ref.as_str())) {
                        for node in group {
                            let kind = node.properties["symbolKind"]
                                .as_str()
                                .unwrap_or("")
                                .to_string();
                            if !matches!(kind.as_str(), "class" | "struct" | "interface" | "enum") {
                                continue;
                            }
                            let file = node.properties["sourcePath"]
                                .as_str()
                                .unwrap_or(&ctx_file)
                                .to_string();
                            resolved.push((kind, node.id.clone(), node.label.clone(), file));
                        }
                    }
                }
                if resolved.is_empty() {
                    match resolve_type_reference(&type_ref, &ctx_file, ctx_scope.as_ref()) {
                        Ok(entry) => resolved.push(entry),
                        // 无法解析 owner/基类型时不能排除成员遮蔽。
                        Err(_) => return true,
                    }
                }
                for (_kind, id, label, node_file) in resolved {
                    if !visited.insert(id.clone()) {
                        continue;
                    }
                    let node_scope = scopes.get(node_file.as_str()).cloned();
                    if let Some(sc) = node_scope.as_ref() {
                        if methods
                            .get(&(Some(sc), label.as_str(), callee))
                            .is_some_and(|group| !group.is_empty())
                        {
                            return true;
                        }
                        if fields
                            .get(&(sc, label.as_str()))
                            .and_then(Value::as_object)
                            .is_some_and(|map| map.contains_key(callee))
                        {
                            return true;
                        }
                    }
                    if facts
                        .get(&id)
                        .and_then(|fact| fact.get("declaredMemberNames"))
                        .and_then(Value::as_array)
                        .is_some_and(|items| {
                            items.iter().any(|value| value.as_str() == Some(callee))
                        })
                    {
                        return true;
                    }
                    if let Some(items) = facts
                        .get(&id)
                        .and_then(|fact| fact.get("declaredBases"))
                        .and_then(Value::as_array)
                    {
                        for raw in items.iter().filter_map(Value::as_str) {
                            let base = raw
                                .trim()
                                .split('<')
                                .next()
                                .unwrap_or(raw)
                                .trim()
                                .to_string();
                            if !base.is_empty() {
                                stack.push((base, node_file.clone(), node_scope.clone()));
                            }
                        }
                    }
                }
            }
            false
        };
        // 继承链检查：封闭类型仍可能继承父类/接口的同名方法参与重载决议。
        // 接口抽象方法由 concrete 同 arity 实现视为同一槽位；默认方法或父类方法冲突一律保守拒绝。
        let inheritance_blocked_for = |caller: &GraphNode,
                                       caller_file: &str,
                                       type_node: &GraphNode,
                                       member: &str,
                                       site: &Value,
                                       type_scope: Option<&(String, String)>|
         -> Option<&'static str> {
            let Some(bases) = facts
                .get(&type_node.id)
                .and_then(|fact| fact.get("declaredBases"))
                .and_then(Value::as_array)
            else {
                return None;
            };
            if bases.is_empty() {
                return None;
            }
            let arg_count =
                if site["argumentFormUnknown"] == true || !site["argumentCount"].is_number() {
                    None
                } else {
                    site["argumentCount"].as_u64()
                };
            let concrete_group: Vec<&GraphNode> = methods
                .get(&(type_scope, type_node.label.as_str(), member))
                .cloned()
                .unwrap_or_default();
            let type_file = type_node.properties["sourcePath"]
                .as_str()
                .unwrap_or("")
                .to_string();
            let type_file_scope = scopes.get(type_file.as_str()).cloned();
            let initial_scope = type_file_scope.or_else(|| type_scope.cloned());
            let mut stack: Vec<(String, String, Option<(String, String)>)> = Vec::new();
            for raw in bases.iter().filter_map(Value::as_str) {
                let base = raw
                    .trim()
                    .split('<')
                    .next()
                    .unwrap_or(raw)
                    .trim()
                    .to_string();
                if !base.is_empty() {
                    stack.push((base, type_file.clone(), initial_scope.clone()));
                }
            }
            let mut visited: HashSet<String> = HashSet::new();
            while let Some((base_name, ctx_file, ctx_scope)) = stack.pop() {
                let (base_kind, base_id, base_label, base_file) =
                    match resolve_type_reference(&base_name, &ctx_file, ctx_scope.as_ref()) {
                        Ok(entry) => entry,
                        // 无法解析基类型时不能排除继承重载。
                        Err(_) => return Some("inherited_base_unresolved"),
                    };
                let Some(base_node) = nodes.get(base_id.as_str()).copied() else {
                    return Some("inherited_base_unresolved");
                };
                if !visited.insert(base_node.id.clone()) {
                    continue;
                }
                let base_scope = scopes.get(base_file.as_str());
                // 基类包的失败文件可能含扩展方法，所有继承层都必须检查。
                if missing_conflicts_for(
                    &[base_scope],
                    &[&base_file],
                    &[base_label.clone(), member.to_owned()],
                ) {
                    return Some("incomplete_analysis_or_missing_conflict");
                }
                let base_methods: Vec<&GraphNode> = methods
                    .get(&(base_scope, base_label.as_str(), member))
                    .cloned()
                    .unwrap_or_default();
                for target in base_methods {
                    let props = &target.properties;
                    let visibility = visibility_disposition(
                        props,
                        &caller.properties,
                        caller_file,
                        base_scope == type_scope,
                    );
                    match visibility {
                        VisibilityDecision::Excluded => continue,
                        VisibilityDecision::Uncertain => return Some("inherited_method_overload"),
                        VisibilityDecision::Visible => {}
                    }
                    let fixed = facts.get(&target.id).is_some_and(|fact| {
                        fact.contains_key("signature") && !fact.contains_key("hasNamedParameters")
                    }) && props["arity"].is_number();
                    let arity = props["arity"].as_u64();
                    if let Some(count) = arg_count {
                        if fixed && arity != Some(count) {
                            continue;
                        }
                    }
                    let abstract_interface = base_kind == "interface"
                        && facts
                            .get(&target.id)
                            .is_some_and(|fact| fact.contains_key("declarationOnly"));
                    if abstract_interface {
                        if let Some(required) = arity {
                            let implemented = concrete_group.iter().any(|concrete| {
                                let concrete_fixed = facts.get(&concrete.id).is_some_and(|fact| {
                                    fact.contains_key("signature")
                                        && !fact.contains_key("hasNamedParameters")
                                });
                                concrete_fixed
                                    && concrete.properties["arity"].as_u64() == Some(required)
                            });
                            if implemented {
                                continue;
                            }
                        }
                    }
                    return Some("inherited_method_overload");
                }
                if let Some(items) = facts
                    .get(&base_node.id)
                    .and_then(|fact| fact.get("declaredBases"))
                    .and_then(Value::as_array)
                {
                    let base_ctx_scope = scopes.get(base_file.as_str()).cloned();
                    for raw in items.iter().filter_map(Value::as_str) {
                        let base = raw
                            .trim()
                            .split('<')
                            .next()
                            .unwrap_or(raw)
                            .trim()
                            .to_string();
                        if !base.is_empty() {
                            stack.push((base, base_file.clone(), base_ctx_scope.clone()));
                        }
                    }
                }
            }
            None
        };
        // 提前生成的自由函数边也要排除继承字段等竞争，且不得参与后续返回值传播。
        output.edges.retain(|edge| {
            if edge.kind != EdgeKind::Calls {
                return true;
            }
            let Some((caller, file, scope)) = owners.get(edge.source_id.as_str()) else {
                return true;
            };
            let Some(target) = nodes.get(edge.target_id.as_str()) else {
                return true;
            };
            target.properties["symbolKind"] != "function"
                || !member_competition(caller, file, *scope, &target.label)
        });
        // 只复用已生成且位置明确的唯一调用边，重复位置存在竞争时拒绝传播。
        let mut early = HashMap::<String, HashMap<(u64, u64), Option<String>>>::new();
        for edge in &output.edges {
            if edge.kind != EdgeKind::Calls {
                continue;
            }
            if let (Some(line), Some(column)) = (
                edge.properties["line"].as_u64(),
                edge.properties["column"].as_u64(),
            ) {
                early
                    .entry(edge.source_id.clone())
                    .or_default()
                    .entry((line, column))
                    .and_modify(|old| {
                        if old.as_ref() != Some(&edge.target_id) {
                            *old = None;
                        }
                    })
                    .or_insert_with(|| Some(edge.target_id.clone()));
            }
        }
        for (caller, file, scope, gaps) in work {
            let mut slots: Vec<Option<Value>> = gaps.into_iter().map(Some).collect();
            // 每个调用点的实际决议结果（line,column -> 已确认 target id 或 None）。
            // 初始化传播只允许在对应位置调用点已唯一干净解析时继续。
            let mut call_outcomes = early.remove(&caller.id).unwrap_or_default();
            {
                let is_receiver_site = |site: &Value| {
                    site["receiver"].is_object() && site["receiver"]["kind"] != "this"
                };
                let mut process = |site: &mut Value| -> bool {
                    let Some(name) = site["expression"].as_str().map(str::to_owned) else {
                        return true;
                    };
                    // 裸/this 调用点先记为未确认；若后续唯一干净解析则覆盖为 Some(target)。
                    if !(site["receiver"].is_object() && site["receiver"]["kind"] != "this") {
                        if let (Some(line), Some(column)) =
                            (site["line"].as_u64(), site["column"].as_u64())
                        {
                            call_outcomes.entry((line, column)).or_insert(None);
                        }
                    }
                    // 调用点平台取自 caller 声明条件；复杂表达式保留 unknown，不冒充全平台。
                    let caller_platform = condition(facts, &caller.id);
                    site["platformStatus"] = json!(caller_platform.status());
                    if let Some(platforms) = caller_platform.platforms() {
                        site["platforms"] = json!(platforms);
                    } else if let Some(raw) = caller_platform.raw_unknown() {
                        site["conditionRaw"] = json!(raw);
                    }
                    // 明确接收者查声明类型或有界初始化证据；纯词法缺口只标缺口，不挂给同名方法。
                    if site["receiver"].is_object() && site["receiver"]["kind"] != "this" {
                        let member = site["receiver"]["member"]
                            .as_str()
                            .unwrap_or_default()
                            .to_owned();
                        let mut decl = site["receiver"].clone();
                        if let (Some(scope), Some(owner), Some(key)) = (
                            scope,
                            caller.properties["ownerName"].as_str(),
                            decl["field"].as_str(),
                        ) {
                            if let Some(field) =
                                fields.get(&(scope, owner)).and_then(|v| v.get(key))
                            {
                                decl["type"] = field["type"].clone();
                                decl["line"] = field["line"].clone();
                                decl["file"] = field["file"].clone();
                            }
                        }
                        let mut ids: Vec<String> = Vec::new();
                        let mut candidate_basis = "declared_receiver_type";
                        let caller_generic_params = generic_params_for(caller, scope);
                        if let Some(ty) = decl["type"].as_str().map(str::to_owned) {
                            if decl["typeParamShadowed"] == true
                                || caller_generic_params.iter().any(|param| param == &ty)
                            {
                                site["confirmationBlocked"] =
                                    json!("generic_type_parameter_shadowing");
                            } else {
                                // extend 中使用原声明文件的导入上下文。导入冲突不能回落到同名本地类型。
                                let decl_file = decl["file"].as_str().unwrap_or(file).to_owned();
                                let source = source_for(&decl_file);
                                let imported = imports.resolve(&source, &ty);
                                let ambiguous = imported.is_none()
                                    && (imports
                                        .bindings
                                        .contains_key(&(source.clone(), ty.clone()))
                                        || by_file
                                            .get(decl_file.as_str())
                                            .and_then(|t| t.names.get(&ty))
                                            .is_some_and(|i| !i.unknown.is_empty()));
                                let mut key = (scope, ty.as_str(), member.as_str());
                                if let Some(binding) = imported {
                                    let rel = crate::project::relative_path(
                                        &project.root,
                                        Path::new(&binding.target_file),
                                    );
                                    key = (
                                        scopes.get(rel.as_str()),
                                        binding.target_name.as_str(),
                                        member.as_str(),
                                    );
                                }
                                let visible = key
                                    .0
                                    .and_then(|sc| names.get(&(sc, key.1)))
                                    .is_some_and(|group| {
                                        group.iter().any(|t| {
                                            matches!(
                                                t.properties["symbolKind"].as_str(),
                                                Some("class" | "struct" | "interface" | "enum")
                                            ) && (t.properties["sourcePath"] == decl_file.as_str()
                                                || t.properties["visibility"] == "public"
                                                || (key.0 == scope
                                                    && t.properties["visibility"] != "private"))
                                        })
                                    });
                                decl["bindingFile"] = json!(decl_file.as_str());
                                if decl["line"].is_number() {
                                    decl["bindingLine"] = decl["line"].clone();
                                }
                                let type_group = key.0.and_then(|sc| type_nodes.get(&(sc, key.1)));
                                let type_unique =
                                    type_group.and_then(|g| (g.len() == 1).then_some(g[0]));
                                if let Some(t) = type_unique {
                                    decl["resolvedOwner"] = json!(key.1);
                                    decl["resolvedTypeFile"] = t.properties["sourcePath"].clone();
                                    decl["resolvedTypeLine"] = t.properties["lineStart"].clone();
                                }
                                if let Some(group) =
                                    methods.get(&key).filter(|_| visible && !ambiguous)
                                {
                                    let target_type = type_unique.filter(|_| !ambiguous);
                                    let conflict = target_type.is_some_and(|_| {
                                        let words =
                                            vec![ty.clone(), key.1.to_string(), member.clone()];
                                        missing_conflicts_for(
                                            &[scope, key.0],
                                            &[file, decl_file.as_str()],
                                            &words,
                                        )
                                    });
                                    let inheritance_blocked = target_type.and_then(|target| {
                                        inheritance_blocked_for(
                                            caller,
                                            file,
                                            target,
                                            member.as_str(),
                                            site,
                                            key.0,
                                        )
                                    });
                                    // 只有唯一可定位的接收者类型声明、导入不歧义时才尝试安全确认；
                                    // 其余继续走保守候选，不伪装成 CALLS。
                                    match evaluate_method_group(
                                        &mut output.edges,
                                        facts,
                                        caller,
                                        file,
                                        key.0 == scope,
                                        target_type,
                                        group,
                                        site,
                                        key.1,
                                        decl["kind"].as_str().unwrap_or("receiver"),
                                        &ty,
                                        &decl,
                                        conflict,
                                        inheritance_blocked,
                                        &mut scan_budget,
                                        &mut ids,
                                    ) {
                                        GroupOutcome::IndexLimited => {
                                            site["indexLimited"] = json!(true);
                                            site["candidateIndexIncomplete"] = json!(true);
                                            site["candidateCount"] = Value::Null;
                                            site["candidateCountUnknown"] = json!(true);
                                            site["receiver"] = decl;
                                            site["dispatch"] = json!("unverified");
                                            return true;
                                        }
                                        GroupOutcome::Confirmed => return false,
                                        GroupOutcome::Partial {
                                            residual_ids,
                                            partitions,
                                        } => {
                                            site["platformPartitions"] =
                                                partitions_json(&partitions);
                                            site["reason"] = json!("partial_platform_binding");
                                            site["dispatch"] = json!("unverified");
                                            site["candidateBasis"] = json!("platform_partitioned");
                                            site["receiver"] = decl;
                                            record_candidates(site, &residual_ids, &mut budget);
                                            return true;
                                        }
                                        GroupOutcome::NotConfirmed { reason, partitions } => {
                                            site["confirmationBlocked"] = json!(reason);
                                            if let Some(parts) = partitions {
                                                site["platformPartitions"] =
                                                    partitions_json(&parts);
                                            }
                                        }
                                        GroupOutcome::Retained => {}
                                    }
                                } else if visible && ambiguous {
                                    site["confirmationBlocked"] = json!("ambiguous_import_or_type");
                                } else if let Some(t) = type_unique.filter(|_| !ambiguous) {
                                    // 没有方法组但可能有同名方法在继承/接口；记录解析类型供报告排除证据。
                                    let words = vec![ty.clone(), key.1.to_string(), member.clone()];
                                    let conflict = missing_conflicts_for(
                                        &[scope, key.0],
                                        &[file, decl_file.as_str()],
                                        &words,
                                    );
                                    let _ = (t, conflict);
                                }
                            }
                        }
                        // 无任何显式类型注解的局部绑定：有界初始化表达式推断（Stage A1）。
                        // 仅唯一可见 class/struct 构造器，或唯一可见自由函数的显式简单返回类型；
                        // 显式复杂类型（hasExplicitType）与泛型/成员遮蔽一律不传播。
                        if decl["type"].is_null()
                            && decl["hasExplicitType"] == false
                            && decl["kind"] == "local"
                            && decl["initializer"].is_string()
                        {
                            if decl["closureBoundary"] == true {
                                site["confirmationBlocked"] = json!("receiver_binding_in_closure");
                            } else if !binding_is_propagatable(&decl) {
                                site["confirmationBlocked"] =
                                    json!("receiver_binding_mutable_or_reassigned");
                            } else {
                                let callee = decl["initializer"].as_str().unwrap_or("").to_owned();
                                if caller_generic_params.iter().any(|param| param == &callee) {
                                    site["confirmationBlocked"] =
                                        json!("generic_type_parameter_shadowing");
                                } else if member_competition(caller, file, scope, &callee) {
                                    site["confirmationBlocked"] =
                                        json!("receiver_binding_member_competition");
                                } else {
                                    let mut conflict_extra: Vec<String> = vec![callee.clone()];
                                    let mut helper_scope_for_conflict: Option<&(String, String)> =
                                        None;
                                    let mut helper_file_for_conflict: Option<String> = None;
                                    let mut helper_call_clean: Option<bool> = None;
                                    match resolve_initializer_symbol(&callee, file, scope) {
                                        Err(reason) => site["confirmationBlocked"] = json!(reason),
                                        Ok(None) => {}
                                        Ok(Some((kind, symbol_id, label, symbol_file))) => {
                                            conflict_extra.push(label.clone());
                                            let mut inferred: Option<(
                                                String,
                                                String,
                                                &'static str,
                                            )> = None;
                                            if matches!(kind.as_str(), "class" | "struct") {
                                                // Case 1: 直接构造器初始化。
                                                if caller_generic_params
                                                    .iter()
                                                    .any(|param| param == &label)
                                                {
                                                    site["confirmationBlocked"] =
                                                        json!("generic_type_parameter_shadowing");
                                                } else {
                                                    inferred = Some((
                                                        label,
                                                        symbol_file,
                                                        "local_constructor_initializer",
                                                    ));
                                                }
                                            } else if kind == "function" {
                                                // Case 2: 单跳自由函数显式返回类型。
                                                let helper_fact =
                                                    facts.get(&symbol_id).filter(|fact| {
                                                        !fact.contains_key("condition")
                                                            && !fact.contains_key("declarationOnly")
                                                            && !fact.contains_key("abiMarker")
                                                    });
                                                let helper_file = nodes
                                                    .get(symbol_id.as_str())
                                                    .and_then(|node| {
                                                        node.properties["sourcePath"].as_str()
                                                    })
                                                    .unwrap_or(symbol_file.as_str())
                                                    .to_owned();
                                                helper_file_for_conflict =
                                                    Some(helper_file.clone());
                                                // 绑定到变量声明所在位置的调用点决议：仅当该调用点已唯一、
                                                // 干净解析到当前 helper 声明时才允许返回类型传播。
                                                let clean_call = match (
                                                    decl["initializerLine"].as_u64(),
                                                    decl["initializerColumn"].as_u64(),
                                                ) {
                                                    (Some(line), Some(column)) => {
                                                        call_outcomes
                                                            .get(&(line, column))
                                                            .and_then(Option::as_ref)
                                                            == Some(&symbol_id)
                                                    }
                                                    _ => false,
                                                };
                                                helper_call_clean = Some(clean_call);
                                                let return_name = helper_fact
                                                    .and_then(|fact| fact.get("signature"))
                                                    .and_then(Value::as_str)
                                                    .and_then(simple_return_type_from_signature);
                                                if helper_fact.is_none() {
                                                    site["confirmationBlocked"] = json!(
                                                        "helper_function_not_statically_safe"
                                                    );
                                                } else if let Some(return_name) = return_name {
                                                    conflict_extra.push(return_name.clone());
                                                    let helper_scope =
                                                        scopes.get(helper_file.as_str());
                                                    helper_scope_for_conflict = helper_scope;
                                                    let generic_return = caller_generic_params
                                                        .iter()
                                                        .any(|param| param == &return_name)
                                                        || helper_fact.is_some_and(|fact| {
                                                            fact.get("typeParameters")
                                                                .and_then(Value::as_array)
                                                                .is_some_and(|items| {
                                                                    items.iter().any(|value| {
                                                                        value.as_str()
                                                                            == Some(
                                                                                return_name
                                                                                    .as_str(),
                                                                            )
                                                                    })
                                                                })
                                                        });
                                                    if generic_return {
                                                        site["confirmationBlocked"] = json!(
                                                            "generic_type_parameter_shadowing"
                                                        );
                                                    } else {
                                                        match resolve_initializer_symbol(
                                                            &return_name,
                                                            &helper_file,
                                                            helper_scope,
                                                        ) {
                                                            Err(reason) => {
                                                                site["confirmationBlocked"] =
                                                                    json!(reason)
                                                            }
                                                            Ok(Some((
                                                                target_kind,
                                                                _id,
                                                                target_label,
                                                                target_file,
                                                            ))) if matches!(
                                                                target_kind.as_str(),
                                                                "class" | "struct"
                                                            ) =>
                                                            {
                                                                if caller_generic_params.iter().any(
                                                                    |param| param == &target_label,
                                                                ) {
                                                                    site["confirmationBlocked"] =
                                                        json!("generic_type_parameter_shadowing");
                                                                } else {
                                                                    inferred = Some((
                                                                        target_label,
                                                                        target_file,
                                                                        "explicit_return_type",
                                                                    ));
                                                                }
                                                            }
                                                            Ok(Some(_)) => {
                                                                site["confirmationBlocked"] =
                                                                    json!(
                                                    "explicit_return_type_not_class_or_struct"
                                                );
                                                            }
                                                            Ok(None) => {
                                                                site["confirmationBlocked"] =
                                                                    json!(
                                                                "explicit_return_type_unresolved"
                                                            );
                                                            }
                                                        }
                                                    }
                                                } else {
                                                    site["confirmationBlocked"] =
                                                        json!("explicit_return_type_not_simple");
                                                }
                                            } else {
                                                site["confirmationBlocked"] = json!(
                                                    "initializer_not_constructor_or_function"
                                                );
                                            }
                                            if let Some((ty, type_file, receiver_kind)) = inferred {
                                                if caller_generic_params
                                                    .iter()
                                                    .any(|param| param == &ty)
                                                {
                                                    site["confirmationBlocked"] =
                                                        json!("generic_type_parameter_shadowing");
                                                } else {
                                                    let type_scope = scopes.get(type_file.as_str());
                                                    let type_group = type_scope.and_then(|sc| {
                                                        type_nodes.get(&(sc, ty.as_str()))
                                                    });
                                                    let type_unique =
                                                        type_group.and_then(|group| {
                                                            (group.len() == 1
                                                                && group[0].properties
                                                                    ["sourcePath"]
                                                                    == type_file.as_str())
                                                            .then_some(group[0])
                                                        });
                                                    if let Some(t) = type_unique {
                                                        decl["type"] = json!(ty);
                                                        decl["file"] = json!(file);
                                                        decl["bindingFile"] = json!(file);
                                                        if decl["line"].is_number() {
                                                            decl["bindingLine"] =
                                                                decl["line"].clone();
                                                        }
                                                        decl["resolvedOwner"] = json!(ty);
                                                        decl["resolvedTypeFile"] =
                                                            t.properties["sourcePath"].clone();
                                                        decl["resolvedTypeLine"] =
                                                            t.properties["lineStart"].clone();
                                                        candidate_basis = "inferred_receiver_type";
                                                        let key = (
                                                            type_scope,
                                                            t.label.as_str(),
                                                            member.as_str(),
                                                        );
                                                        if let Some(group) = methods.get(&key) {
                                                            let mut words = vec![
                                                                ty.clone(),
                                                                key.1.to_string(),
                                                                member.clone(),
                                                            ];
                                                            words.extend(
                                                                conflict_extra.iter().cloned(),
                                                            );
                                                            let conflict = missing_conflicts_for(
                                                                &[
                                                                    scope,
                                                                    key.0,
                                                                    helper_scope_for_conflict,
                                                                    type_scope,
                                                                ],
                                                                &[
                                                                    file,
                                                                    helper_file_for_conflict
                                                                        .as_deref()
                                                                        .unwrap_or(file),
                                                                    type_file.as_str(),
                                                                ],
                                                                &words,
                                                            );
                                                            if conflict {
                                                                site["confirmationBlocked"] =
                                                                json!("incomplete_analysis_or_missing_conflict");
                                                            } else if helper_call_clean
                                                                == Some(false)
                                                            {
                                                                site["confirmationBlocked"] = json!(
                                                                    "initializer_call_not_proven"
                                                                );
                                                            } else {
                                                                let inheritance_blocked =
                                                                    inheritance_blocked_for(
                                                                        caller,
                                                                        file,
                                                                        t,
                                                                        member.as_str(),
                                                                        site,
                                                                        key.0,
                                                                    );
                                                                match evaluate_method_group(
                                                            &mut output.edges,
                                                            facts,
                                                            caller,
                                                            file,
                                                            key.0 == scope,
                                                            Some(t),
                                                            group,
                                                            site,
                                                            key.1,
                                                            receiver_kind,
                                                            &ty,
                                                            &decl,
                                                            false,
                                                            inheritance_blocked,
                                                            &mut scan_budget,
                                                            &mut ids,
                                                        ) {
                                                            GroupOutcome::IndexLimited => {
                                                                site["indexLimited"] = json!(true);
                                                                site["candidateIndexIncomplete"] =
                                                                    json!(true);
                                                                site["candidateCount"] =
                                                                    Value::Null;
                                                                site["candidateCountUnknown"] =
                                                                    json!(true);
                                                                site["receiver"] = decl;
                                                                site["dispatch"] =
                                                                    json!("unverified");
                                                                return true;
                                                            }
                                                            GroupOutcome::Confirmed => {
                                                                return false
                                                            }
                                                            GroupOutcome::Partial {
                                                                residual_ids,
                                                                partitions,
                                                            } => {
                                                                site["platformPartitions"] =
                                                                    partitions_json(&partitions);
                                                                site["reason"] = json!(
                                                                    "partial_platform_binding"
                                                                );
                                                                site["dispatch"] =
                                                                    json!("unverified");
                                                                site["candidateBasis"] =
                                                                    json!("platform_partitioned");
                                                                site["receiver"] = decl;
                                                                record_candidates(
                                                                    site,
                                                                    &residual_ids,
                                                                    &mut budget,
                                                                );
                                                                return true;
                                                            }
                                                            GroupOutcome::NotConfirmed {
                                                                reason,
                                                                partitions,
                                                            } => {
                                                                site["confirmationBlocked"] =
                                                                    json!(reason);
                                                                if let Some(parts) = partitions {
                                                                    site["platformPartitions"] =
                                                                        partitions_json(&parts);
                                                                }
                                                            }
                                                            GroupOutcome::Retained => {}
                                                        }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        if ids.is_empty() {
                            // 同包同名分组只用于源码导航，不能混入 possibleCallerIds。
                            let next = unbound.len();
                            let group = *unbound.entry((scope, member)).or_insert(next);
                            if let Some(sc) = scope.filter(|_| {
                                decl["type"].is_null()
                                    && (site["argumentCount"].is_number()
                                        || site["argumentFormUnknown"] == true)
                            }) {
                                site["unboundGroup"] = json!(group);
                                if let Some([f]) = decl["initializer"]
                                    .as_str()
                                    .and_then(|key| names.get(&(sc, key)))
                                    .map(Vec::as_slice)
                                {
                                    if f.properties["symbolKind"] == "function"
                                        && (f.properties["visibility"] == "public"
                                            || f.properties["sourcePath"] == file)
                                    {
                                        decl["sameNameFunction"] = json!(f.id);
                                    }
                                }
                            }
                        } else {
                            site["candidateBasis"] = json!(candidate_basis);
                        }
                        site["receiver"] = decl;
                        site["dispatch"] = json!("unverified");
                        record_candidates(site, &ids, &mut budget);
                        return true;
                    }
                    // 显式 this 在封闭类型且继承链无冲突时才尝试确认；隐式裸调用与无法排除的
                    // 继承/默认参数/条件情形仍保留保守候选，不合成方法 CALLS。
                    let explicit = site["thisMember"].as_str().map(str::to_owned);
                    let member = explicit.as_deref().unwrap_or(&name);
                    let member_only = site["reason"] == "member_binding";
                    let mut member_ids = Vec::new();
                    if matches!(
                        site["reason"].as_str(),
                        Some(
                            "no_unique_binding"
                                | "ambiguous_definition"
                                | "receiver_unknown"
                                | "member_binding"
                        )
                    ) && !member.contains('.')
                    {
                        if explicit.is_some() {
                            // 显式 this 不得借用同文件其他类型的方法。
                            site["candidateIds"] = json!([]);
                            site["candidateCount"] = json!(0);
                        }
                        if let Some(group) = caller.properties["ownerName"]
                            .as_str()
                            .and_then(|owner| methods.get(&(scope, owner, member)))
                        {
                            if !charge_scan(&mut scan_budget, group.len().saturating_mul(2)) {
                                site["indexLimited"] = json!(true);
                                site["candidateIndexIncomplete"] = json!(true);
                                site["candidateCount"] = Value::Null;
                                site["candidateCountUnknown"] = json!(true);
                                site["dispatch"] = json!("unverified");
                                return true;
                            }
                            for target in group {
                                if scope.is_none() && target.properties["sourcePath"] != file {
                                    continue;
                                }
                                let fixed = site["argumentFormUnknown"] != true
                                    && site["argumentCount"].is_number()
                                    && target.properties["arity"].is_number()
                                    && facts.get(&target.id).is_some_and(|f| {
                                        f.contains_key("signature")
                                            && !f.contains_key("hasNamedParameters")
                                    });
                                if !fixed || site["argumentCount"] == target.properties["arity"] {
                                    member_ids.push(&target.id);
                                }
                            }

                            // 直接 this.member() 可在 owner 类型封闭、方法唯一时确认；
                            // 隐式裸调用仍保留保守候选（优先级未证明）。
                            if let (Some(_), Some(owner)) =
                                (explicit.as_deref(), caller.properties["ownerName"].as_str())
                            {
                                if let Some(t) = scope
                                    .and_then(|sc| type_nodes.get(&(sc, owner)))
                                    .filter(|g| g.len() == 1)
                                    .map(|g| g[0])
                                {
                                    let words = vec![owner.to_string(), member.to_string()];
                                    let conflict = missing_conflicts_for(&[scope], &[file], &words);
                                    let inheritance_blocked = inheritance_blocked_for(
                                        caller, file, t, member, site, scope,
                                    );
                                    let receiver_binding = site["receiver"].clone();
                                    match attempt_confirmation(
                                        &mut output.edges,
                                        facts,
                                        caller,
                                        file,
                                        true,
                                        t,
                                        group,
                                        site,
                                        "this",
                                        owner,
                                        &receiver_binding,
                                        conflict,
                                        inheritance_blocked,
                                    ) {
                                        Attempt::FullyConfirmed => return false,
                                        Attempt::PartiallyConfirmed {
                                            residual_ids,
                                            partitions,
                                        } => {
                                            site["platformPartitions"] =
                                                partitions_json(&partitions);
                                            site["reason"] = json!("partial_platform_binding");
                                            site["dispatch"] = json!("unverified");
                                            site["candidateBasis"] = json!("platform_partitioned");
                                            record_candidates(site, &residual_ids, &mut budget);
                                            return true;
                                        }
                                        Attempt::NotConfirmed { reason, partitions } => {
                                            site["confirmationBlocked"] = json!(reason);
                                            if let Some(parts) = partitions {
                                                site["platformPartitions"] =
                                                    partitions_json(&parts);
                                            }
                                        }
                                    }
                                }
                            }

                            site["reason"] = json!(if member_ids.is_empty() {
                                "no_matching_visible_signature"
                            } else if explicit.is_some() {
                                "explicit_this_candidate"
                            } else {
                                "implicit_this_candidate"
                            });
                            site["dispatch"] = json!("unverified");
                            if member_only
                                || explicit.is_some()
                                || !site["argumentCount"].is_number()
                            {
                                record_candidates(site, &member_ids, &mut budget);
                                return true;
                            }
                        }
                    }
                    if !matches!(
                        site["reason"].as_str(),
                        Some(
                            "no_unique_binding"
                                | "ambiguous_definition"
                                | "implicit_this_candidate"
                                | "no_matching_visible_signature"
                        )
                    ) || !site["argumentCount"].is_number()
                    {
                        return true;
                    }
                    let group = scope.and_then(|scope| names.get(&(scope, name.as_str())));
                    let table = by_file.get(file);
                    let imported = table.and_then(|t| t.names.get(&name));
                    let unknown: Vec<_> = table
                        .into_iter()
                        .flat_map(|t| &t.unknown_stars)
                        .chain(imported.into_iter().flat_map(|i| &i.unknown))
                        .collect();
                    if !unknown.is_empty() {
                        site["uncertainImports"] = json!(unknown);
                    }
                    if group.is_none() && imported.is_none() {
                        if site["dispatch"] == "unverified" {
                            record_candidates(site, &member_ids, &mut budget);
                        }
                        return true;
                    }
                    let source = source_for(file);
                    let wildcard_failed =
                        imports
                            .wildcard_packages_for(&source)
                            .is_some_and(|packages| {
                                packages.iter().any(|package| {
                                    missing
                                        .scopes
                                        .iter()
                                        .any(|((_, failed_package), _)| failed_package == package)
                                })
                            });
                    let mut blocked = unreadable
                        || wildcard_failed
                        || (!complete
                            && (scope.is_none_or(|(module, pkg)| {
                                missing
                                    .scopes
                                    .get(&(module.clone(), String::new()))
                                    .is_some_and(|set| set.contains(&name))
                                    || missing
                                        .scopes
                                        .get(&(module.clone(), (*pkg).clone()))
                                        .is_some_and(|set| set.contains(&name))
                            }) || table.is_some() && missing.names.contains(&name)));
                    // 有基类时，省略接收者还可能引用未索引的继承方法。
                    let inherited_unknown = caller.properties["ownerName"]
                        .as_str()
                        .is_some_and(|owner| inherited.contains(&(file, owner)));
                    if inherited_unknown {
                        site["inheritedDispatchUnknown"] = json!(true);
                    }
                    let mut uncertain = member_competition(caller, file, scope, &name)
                        || inherited_unknown
                        || !member_ids.is_empty()
                        || !unknown.is_empty()
                        || site["argumentFormUnknown"] == true;
                    let mut candidates = member_ids;
                    let mut same_file_target = false;
                    let mut provenance = None;
                    let free_scan_cost =
                        group.map_or(0, |g| g.len()) + imported.map_or(0, |i| i.targets.len());
                    if !charge_scan(&mut scan_budget, free_scan_cost) {
                        site["indexLimited"] = json!(true);
                        site["candidateIndexIncomplete"] = json!(true);
                        site["candidateCount"] = Value::Null;
                        site["candidateCountUnknown"] = json!(true);
                        return true;
                    }
                    let local = group.into_iter().flatten().map(|target| (*target, None));
                    let external = imported
                        .into_iter()
                        .flat_map(|i| &i.targets)
                        .filter_map(|(id, kind)| {
                            // 缺端点时禁止发边，也不能据此认定其他候选唯一。
                            let target = nodes.get(id.as_str());
                            if target.is_none() {
                                uncertain = true;
                            }
                            target.map(|n| (*n, Some(*kind)))
                        })
                        .collect::<Vec<_>>();
                    let mut seen = HashSet::new();
                    for (target, origin) in local.chain(external) {
                        if !seen.insert(&target.id) {
                            continue;
                        }
                        let p = &target.properties;
                        let same_file = p["sourcePath"] == file;
                        if !same_file
                            && !matches!(
                                p["visibility"].as_str(),
                                Some("public" | "internal" | "protected")
                            )
                        {
                            continue;
                        }
                        if p["symbolKind"] != "function" {
                            // 构造器仍由原引用解析器处理，不在此处按函数名绑定。
                            uncertain = true;
                            continue;
                        }
                        let fixed = facts.get(&target.id).is_some_and(|f| {
                            f.contains_key("signature") && !f.contains_key("hasNamedParameters")
                        });
                        if fixed
                            && site["argumentFormUnknown"] != true
                            && p["arity"].is_number()
                            && p["arity"] != site["argumentCount"]
                        {
                            continue;
                        }
                        // 条件、默认或命名参数只作为候选，不假定目标平台或实际传参方式。
                        uncertain |= !fixed
                            || !p["arity"].is_number()
                            || facts.get(&target.id).is_some_and(|f| {
                                f.contains_key("condition")
                                    || (f.contains_key("declarationOnly")
                                        && !f.get("abiMarker").is_some_and(|m| m == "foreign"))
                            });
                        blocked |= origin.is_some() && missing.names.contains(&target.label);
                        provenance = origin;
                        same_file_target = same_file;
                        candidates.push(&target.id);
                    }
                    if blocked {
                        site["incompleteScope"] = json!(true);
                        uncertain = true;
                    }
                    if let [id] = candidates.as_slice() {
                        if !uncertain {
                            // 保持原导入置信度和来源。包别名只引入限定名，不能证明裸函数调用。
                            let (confidence, reason) = match provenance {
                                Some(ImportKind::ExplicitImport) => (
                                    0.85,
                                    "cangjie-function-call (cross-file via explicit import)",
                                ),
                                Some(ImportKind::WildcardImport) => (
                                    0.70,
                                    "cangjie-function-call (cross-file via wildcard import)",
                                ),
                                Some(ImportKind::PackageAlias) => return true,
                                None if same_file_target => (0.80, "cangjie-function-call"),
                                None => (0.80, "cangjie-same-module-package-function"),
                            };
                            output.edges.push(GraphEdge {
                                kind: EdgeKind::Calls,
                                source_id: caller.id.clone(),
                                target_id: id.to_string(),
                                properties: json!({
                                    "reason": reason,
                                    "confidence": confidence,
                                    "confidenceBasis": "rule_grade_not_probability",
                                    "line": site["line"],
                                    "column": site["column"],
                                }),
                            });
                            if let (Some(line), Some(column)) =
                                (site["line"].as_u64(), site["column"].as_u64())
                            {
                                call_outcomes.insert((line, column), Some(id.to_string()));
                            }
                            return false;
                        }
                    }
                    site["reason"] = json!(match candidates.len() {
                        0 if !unknown.is_empty() => "binding_not_proven",
                        0 => "no_matching_visible_signature",
                        1 => "binding_not_proven",
                        _ => "ambiguous_definition",
                    });
                    record_candidates(site, &candidates, &mut budget);
                    true
                };
                // 第一遍先处理裸/this 调用点（初始化 callee 所在位置），记录真实决议结果；
                // 第二遍再处理显式接收者调用点，读取同位置结果决定是否允许初始化传播。
                for slot in slots.iter_mut() {
                    if let Some(site) = slot.as_mut() {
                        if !is_receiver_site(site) && !process(site) {
                            *slot = None;
                        }
                    }
                }
                for slot in slots.iter_mut() {
                    if let Some(site) = slot.as_mut() {
                        if is_receiver_site(site) && !process(site) {
                            *slot = None;
                        }
                    }
                }
            }
            let gaps: Vec<Value> = slots.into_iter().flatten().collect();
            if !gaps.is_empty() {
                pending_gaps.push((caller.id.clone(), Value::Array(gaps)));
            }
        }
        // 闭包到此结束；恢复未解析调用点后再写反查索引。
    }
    for (caller_id, gaps) in pending_gaps {
        facts
            .get_mut(&caller_id)
            .unwrap()
            .insert("unresolvedCalls".into(), gaps);
    }
    // 未知接收者不会写反查位置，只阻止从同名方法零入边推导安全。
    for ((scope, _, member), group) in methods {
        if let Some(key) = unbound.get(&(scope, member.to_owned())) {
            for target in group {
                facts
                    .entry(target.id.clone())
                    .or_default()
                    .insert("unboundGroup".into(), json!(key));
                facts
                    .entry(target.id.clone())
                    .or_default()
                    .insert("receiverCoverageUnknown".into(), json!(true));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simple_return_type_accepts_only_explicit_simple_user_type() {
        assert_eq!(
            simple_return_type_from_signature("(): Window"),
            Some("Window".to_string())
        );
        assert_eq!(
            simple_return_type_from_signature("(a: Int64, cb: (Int64) -> Unit): Window"),
            Some("Window".to_string())
        );
        assert_eq!(
            simple_return_type_from_signature("(a: Window):Window"),
            Some("Window".to_string())
        );
        for rejected in [
            "<T>(): Window",
            "(): Option<Window>",
            "(): pkg.Window",
            "(): ?Window",
            "(): (Window)",
            "()",
            "(): Unit where T <: Drawable",
            "(a: Int64):",
        ] {
            assert_eq!(
                simple_return_type_from_signature(rejected),
                None,
                "must reject {rejected}"
            );
        }
    }

    #[test]
    fn binding_propagation_requires_let_or_never_reassigned_var() {
        assert!(binding_is_propagatable(&json!({
            "bindingKeyword": "let", "mutable": false, "reassigned": false
        })));
        assert!(binding_is_propagatable(&json!({
            "bindingKeyword": "var", "mutable": true, "reassigned": false
        })));
        assert!(!binding_is_propagatable(&json!({
            "bindingKeyword": "var", "mutable": true, "reassigned": true
        })));
        assert!(!binding_is_propagatable(&json!({})));
        assert!(!binding_is_propagatable(&json!({
            "bindingKeyword": "const", "mutable": false
        })));
    }
}
