//! 包内和导入的简单自由函数统一消歧。按模块、声明包和名称建索引，不按文件先后决胜。
use super::*;
use crate::extractors::references::{ImportBindingTable, ImportKind};
use serde_json::{json, Map, Value};

pub(super) fn resolve(
    output: &mut CangjieGraphOutput,
    facts: &mut HashMap<String, Map<String, Value>>,
    packages: &BTreeMap<PathBuf, String>,
    project: &CangjieProject,
    imports: &ImportBindingTable,
) {
    if !output.analysis.complete {
        return;
    }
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
    let mut names: HashMap<_, Vec<_>> = HashMap::new();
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
        if n.kind == NodeKind::Symbol && p["ownerName"].is_null() {
            nodes.insert(n.id.as_str(), n);
            if let Some(scope) = scope {
                names.entry((scope, n.label.as_str())).or_default().push(n);
            }
        }
    }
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
            if !matches!(
                site["reason"].as_str(),
                Some("no_unique_binding" | "ambiguous_definition")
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
                return true;
            }
            let mut uncertain = !unknown.is_empty() || site["argumentFormUnknown"] == true;
            let mut candidates = Vec::new();
            let mut same_file_target = false;
            let mut provenance = None;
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
                provenance = origin;
                same_file_target = same_file;
                candidates.push(&target.id);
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
                        properties: json!({"reason":reason,"confidence":confidence}),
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
            site["candidateCount"] = json!(candidates.len());
            candidates.truncate(12);
            site["candidateIds"] = json!(candidates);
            true
        });
        if !gaps.is_empty() {
            facts
                .get_mut(&caller.id)
                .unwrap()
                .insert("unresolvedCalls".into(), Value::Array(gaps));
        }
    }
}
