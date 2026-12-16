//! 包内和导入的简单自由函数与方法调用统一消歧。按模块、声明包和名称建索引，不按文件先后决胜。
use super::*;
use crate::extractors::references::{ImportBindingTable, ImportKind};
use method_calls::{attempt_confirmation, condition, Attempt, PartitionOutcome};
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
fn missing_conflicts(
    missing: &Missing,
    complete: bool,
    scopes: &[Option<&(String, &String)>],
    words: &[&str],
) -> bool {
    if complete {
        return false;
    }
    if missing.overflow || missing.unscoped {
        return true;
    }
    missing.scopes.iter().any(|((module, package), set)| {
        let scope_match = scopes
            .iter()
            .flatten()
            .any(|(m, p)| m == module && (package.is_empty() || package == p.as_str()));
        scope_match && words.iter().any(|word| set.contains(*word))
    })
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
    let mut scopes = HashMap::new();
    let mut by_file = HashMap::new();
    for (path, table) in &imports.functions {
        if let Ok(rel) = Path::new(path).strip_prefix(&project.root) {
            by_file.insert(rel.to_string_lossy().into_owned(), table);
        }
    }
    for (file, package) in packages {
        let Some(module) = crate::extractors::references::module_root_for_file(project, file)
        else {
            continue;
        };
        let Ok(rel) = file.strip_prefix(&project.root) else {
            continue;
        };
        let rel = rel.to_string_lossy().into_owned();
        scopes.insert(rel, (module, package));
    }
    let mut inherited = HashSet::new();
    let mut methods = HashMap::<_, Vec<_>>::new();
    let mut fields = HashMap::new();
    let mut unbound = HashMap::new();
    let mut names: HashMap<_, Vec<_>> = HashMap::new();
    let mut type_nodes: HashMap<_, Vec<_>> = HashMap::new();
    let mut nodes = HashMap::new();
    let mut callers = Vec::new();
    for n in &output.nodes {
        let p = &n.properties;
        let Some(file) = p["sourcePath"].as_str() else {
            continue;
        };
        let scope = scopes.get(file);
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
    for (caller, file, scope) in callers {
        let Some(Value::Array(mut gaps)) =
            facts.get_mut(&caller.id).unwrap().remove("unresolvedCalls")
        else {
            continue;
        };
        gaps.retain_mut(|site| {
            let Some(name) = site["expression"].as_str().map(str::to_owned) else {
                return true;
            };
            // 调用点平台取自 caller 声明条件；复杂表达式保留 unknown，不冒充全平台。
            let caller_platform = condition(facts, &caller.id);
            site["platformStatus"] = json!(caller_platform.status());
            if let Some(platforms) = caller_platform.platforms() {
                site["platforms"] = json!(platforms);
            } else if let Some(raw) = caller_platform.raw_unknown() {
                site["conditionRaw"] = json!(raw);
            }
            // 明确接收者只查声明类型；无类型证据只标词法缺口，不挂给同名方法。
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
                    if let Some(field) = fields.get(&(scope, owner)).and_then(|v| v.get(key)) {
                        decl["type"] = field["type"].clone();
                        decl["line"] = field["line"].clone();
                        decl["file"] = field["file"].clone();
                    }
                }
                let mut ids = Vec::new();
                if let Some(ty) = decl["type"].as_str().map(str::to_owned) {
                    // extend 中使用原声明文件的导入上下文。导入冲突不能回落到同名本地类型。
                    let decl_file = decl["file"].as_str().unwrap_or(file).to_owned();
                    let source = project.root.join(&decl_file).to_string_lossy().into_owned();
                    let imported = imports.resolve(&source, &ty);
                    let ambiguous = imported.is_none()
                        && (imports.bindings.contains_key(&(source.clone(), ty.clone()))
                            || by_file
                                .get(decl_file.as_str())
                                .and_then(|t| t.names.get(&ty))
                                .is_some_and(|i| !i.unknown.is_empty()));
                    let mut key = (scope, ty.as_str(), member.as_str());
                    if let Some(binding) = imported {
                        let rel = Path::new(&binding.target_file)
                            .strip_prefix(&project.root)
                            .ok()
                            .and_then(|s| s.to_str());
                        key = (
                            rel.and_then(|f| scopes.get(f)),
                            binding.target_name.as_str(),
                            member.as_str(),
                        );
                    }
                    let visible =
                        key.0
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
                    let type_unique = type_group.and_then(|g| (g.len() == 1).then_some(g[0]));
                    if let Some(t) = type_unique {
                        decl["resolvedOwner"] = json!(key.1);
                        decl["resolvedTypeFile"] = t.properties["sourcePath"].clone();
                        decl["resolvedTypeLine"] = t.properties["lineStart"].clone();
                    }
                    if let Some(group) = methods.get(&key).filter(|_| visible && !ambiguous) {
                        if !charge_scan(&mut scan_budget, group.len().saturating_mul(2)) {
                            site["indexLimited"] = json!(true);
                            site["candidateIndexIncomplete"] = json!(true);
                            site["candidateCount"] = Value::Null;
                            site["candidateCountUnknown"] = json!(true);
                            site["receiver"] = decl;
                            site["dispatch"] = json!("unverified");
                            return true;
                        }
                        for target in group {
                            let private = target.properties["visibility"] == "private";
                            if private
                                && (caller.properties["ownerName"] != key.1 || key.0 != scope)
                            {
                                continue;
                            }
                            if key.0 != scope && target.properties["visibility"] != "public" {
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
                                ids.push(&target.id)
                            }
                        }
                        // 只有唯一可定位的接收者类型声明、导入不歧义时才尝试安全确认；
                        // 其余继续走保守候选，不伪装成 CALLS。
                        if let Some(t) = type_unique.filter(|_| !ambiguous) {
                            let conflict = missing_conflicts(
                                missing,
                                output.analysis.complete,
                                &[scope, key.0],
                                &[ty.as_str(), key.1, member.as_str()],
                            );
                            match attempt_confirmation(
                                &mut output.edges,
                                facts,
                                caller,
                                file,
                                key.0 == scope,
                                t,
                                group,
                                site,
                                decl["kind"].as_str().unwrap_or("receiver"),
                                &ty,
                                &decl,
                                conflict,
                            ) {
                                Attempt::FullyConfirmed => return false,
                                Attempt::PartiallyConfirmed {
                                    residual_ids,
                                    partitions,
                                } => {
                                    site["platformPartitions"] = partitions_json(&partitions);
                                    site["reason"] = json!("partial_platform_binding");
                                    site["dispatch"] = json!("unverified");
                                    site["candidateBasis"] = json!("platform_partitioned");
                                    site["receiver"] = decl;
                                    record_candidates(site, &residual_ids, &mut budget);
                                    return true;
                                }
                                Attempt::NotConfirmed { reason, partitions } => {
                                    site["confirmationBlocked"] = json!(reason);
                                    if let Some(parts) = partitions {
                                        site["platformPartitions"] = partitions_json(&parts);
                                    }
                                }
                            }
                        }
                    } else if visible && ambiguous {
                        site["confirmationBlocked"] = json!("ambiguous_import_or_type");
                    } else if let Some(t) = type_unique.filter(|_| !ambiguous) {
                        // 没有方法组但可能有同名方法在继承/接口；记录解析类型供报告排除证据。
                        let conflict = missing_conflicts(
                            missing,
                            output.analysis.complete,
                            &[scope, key.0],
                            &[ty.as_str(), key.1, member.as_str()],
                        );
                        let _ = (t, conflict);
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
                    site["candidateBasis"] = json!("declared_receiver_type");
                }
                site["receiver"] = decl;
                site["dispatch"] = json!("unverified");
                record_candidates(site, &ids, &mut budget);
                return true;
            }
            // 只给同包同一声明类型的候选。无论 this、继承、默认参数或条件，绝不合成方法 CALLS。
            let explicit = site["thisMember"].as_str().map(str::to_owned);
            let member = explicit.as_deref().unwrap_or(&name);
            let mut member_ids = Vec::new();
            if matches!(
                site["reason"].as_str(),
                Some("no_unique_binding" | "ambiguous_definition" | "receiver_unknown")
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
                                f.contains_key("signature") && !f.contains_key("hasNamedParameters")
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
                            let conflict = missing_conflicts(
                                missing,
                                output.analysis.complete,
                                &[scope],
                                &[owner, member],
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
                            ) {
                                Attempt::FullyConfirmed => return false,
                                Attempt::PartiallyConfirmed {
                                    residual_ids,
                                    partitions,
                                } => {
                                    site["platformPartitions"] = partitions_json(&partitions);
                                    site["reason"] = json!("partial_platform_binding");
                                    site["dispatch"] = json!("unverified");
                                    site["candidateBasis"] = json!("platform_partitioned");
                                    record_candidates(site, &residual_ids, &mut budget);
                                    return true;
                                }
                                Attempt::NotConfirmed { reason, partitions } => {
                                    site["confirmationBlocked"] = json!(reason);
                                    if let Some(parts) = partitions {
                                        site["platformPartitions"] = partitions_json(&parts);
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
                    if explicit.is_some() || !site["argumentCount"].is_number() {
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
            let mut blocked = unreadable
                || (!output.analysis.complete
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
            let mut uncertain = inherited_unknown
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
        });
        if !gaps.is_empty() {
            facts
                .get_mut(&caller.id)
                .unwrap()
                .insert("unresolvedCalls".into(), Value::Array(gaps));
        }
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
