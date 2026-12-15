//! 静态图的唯一构建路径。只保存汇合前的文件证据，每次都重新进行项目级决策。
use super::*;
use crate::extractors::references::{ImportBinding, ImportBindingTable};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Project,
    Parse,
    Imports,
    Bindings,
    References,
    Graph,
}

#[derive(Default, Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ReuseStats {
    pub source_reads: usize,
    pub source_bytes: usize,
    pub parsed_files: usize,
    pub reused_files: usize,
    pub reused_references: usize,
    pub rebound_files: usize,
}

// extract_with_facts 只读取该文件的名字绑定和是否有待解析的导入函数。
// 不缓存最终签名匹配、平台条件结论、CALLS、反查或图节点。
#[derive(Default, PartialEq, Serialize, Deserialize)]
struct Inputs {
    names: BTreeMap<String, Vec<ImportBinding>>,
    pending: BTreeSet<String>,
}

fn inputs_by_file(table: &ImportBindingTable) -> HashMap<String, Inputs> {
    let mut out: HashMap<String, Inputs> = HashMap::new();
    for ((file, name), bindings) in &table.bindings {
        out.entry(file.clone())
            .or_default()
            .names
            .insert(name.clone(), bindings.clone());
    }
    for (file, functions) in &table.functions {
        for (name, item) in &functions.names {
            if !item.targets.is_empty() {
                out.entry(file.clone())
                    .or_default()
                    .pending
                    .insert(name.clone());
            }
        }
    }
    out
}

type Evidence = HashMap<String, serde_json::Map<String, serde_json::Value>>;
#[derive(Serialize, Deserialize)]
struct LocalReferences {
    inputs: Inputs,
    refs: Vec<CangjieReference>,
    facts: Evidence,
}

#[derive(Serialize, Deserialize)]
pub struct FileFacts {
    symbols: Vec<CangjieSymbol>,
    package: Option<String>,
    imports: Vec<CangjieImport>,
    evidence: Option<LocalReferences>,
}

pub trait FileStore {
    fn begin(&mut self, project: &CangjieProject);
    fn load(&mut self, path: &Path, source: &str) -> Option<FileFacts>;
    fn admits(&self, path: &Path) -> bool;
    fn save(&mut self, path: &Path, unit: &FileFacts);
}

struct ParsedFile {
    source: String,
    tree: Option<tree_sitter::Tree>,
    local: FileFacts,
}

fn failure(relative: &str, stage: &str, reason: String) -> CangjieFileFailure {
    CangjieFileFailure {
        file: relative.into(),
        stage: stage.into(),
        reason,
    }
}
fn parse(
    source: &str,
    rel: &str,
    stats: &mut ReuseStats,
) -> Result<tree_sitter::Tree, CangjieFileFailure> {
    stats.parsed_files += 1;
    let tree = crate::extractors::parse_cangjie_source(source)
        .map_err(|e| failure(rel, "parse", e.to_string()))?;
    // 不缓存恢复树，失败时也不能借用上个版本的符号。
    if crate::extractors::tree_has_material_error_nodes(&tree, source) {
        return Err(failure(
            rel,
            "parse",
            "tree-sitter recovery contains ERROR/MISSING nodes".into(),
        ));
    }
    Ok(tree)
}

fn parse_file(
    path: &Path,
    rel: &str,
    store: &mut Option<&mut dyn FileStore>,
    stats: &mut ReuseStats,
) -> Result<ParsedFile, CangjieFileFailure> {
    stats.source_reads += 1;
    let source = std::fs::read_to_string(path).map_err(|e| failure(rel, "read", e.to_string()))?;
    stats.source_bytes += source.len();
    if let Some(local) = store.as_mut().and_then(|cache| cache.load(path, &source)) {
        stats.reused_files += 1;
        return Ok(ParsedFile {
            source,
            tree: None,
            local,
        });
    }
    let tree = parse(&source, rel, stats)?;
    let symbols = crate::extractors::symbol::extract_cangjie_symbols_from_tree(&source, &tree)
        .map_err(|e| failure(rel, "extract", e.to_string()))?;
    let package = crate::extractors::imports::extract_package_name(&source);
    let local = FileFacts {
        symbols,
        package,
        imports: vec![],
        evidence: None,
    };
    Ok(ParsedFile {
        source,
        tree: Some(tree),
        local,
    })
}

pub fn inspect_observed(
    root: &Path,
    observe: impl FnMut(Stage, usize),
) -> Result<CangjieGraphOutput, crate::CangjieManifestError> {
    inspect_cached(root, observe, None, &mut ReuseStats::default())
}

pub fn inspect_cached(
    root: &Path,
    mut observe: impl FnMut(Stage, usize),
    mut store: Option<&mut dyn FileStore>,
    stats: &mut ReuseStats,
) -> Result<CangjieGraphOutput, crate::CangjieManifestError> {
    let project = crate::project::build_project_model(root)?;
    if let Some(cache) = store.as_mut() {
        cache.begin(&project)
    }
    observe(Stage::Project, project.source_files.len());
    let mut symbols_by_file = BTreeMap::new();
    let mut packages_by_file = BTreeMap::new();
    let mut parsed = BTreeMap::new();
    let mut discovered_files = Vec::new();
    let mut analyzed_files = Vec::new();
    let mut failed_files = Vec::new();
    for file in &project.source_files {
        let rel = file
            .strip_prefix(&project.root)
            .unwrap_or(file)
            .to_string_lossy()
            .into_owned();
        discovered_files.push(rel.clone());
        match parse_file(file, &rel, &mut store, stats) {
            Ok(mut unit) => {
                if let Some(package) = &unit.local.package {
                    packages_by_file.insert(file.clone(), package.clone());
                }
                // 外层 owner 可能改变，必须从局部可见性重新计算。
                let symbols = if store.as_ref().is_some_and(|s| s.admits(file)) {
                    unit.local.symbols.clone()
                } else {
                    std::mem::take(&mut unit.local.symbols)
                };
                symbols_by_file.insert(file.clone(), symbols);
                parsed.insert(file.clone(), unit);
                analyzed_files.push(rel);
            }
            Err(e) => failed_files.push(e),
        }
    }
    crate::extractors::symbol::apply_project_effective_visibility(&mut symbols_by_file);
    observe(Stage::Parse, parsed.len());
    let mut imports_by_file = BTreeMap::new();
    for (path, unit) in &mut parsed {
        if let Some(tree) = &unit.tree {
            unit.local.imports =
                crate::extractors::imports::extract_cangjie_imports(&unit.source, path, tree);
        }
        if !unit.local.imports.is_empty() {
            imports_by_file.insert(path.clone(), unit.local.imports.clone());
        }
    }
    observe(Stage::Imports, imports_by_file.len());
    let import_bindings = ImportBindingTable::build_with_packages(
        &symbols_by_file,
        &imports_by_file,
        &project,
        &packages_by_file,
    );
    let mut inputs = if store.is_some() {
        inputs_by_file(&import_bindings)
    } else {
        HashMap::new()
    };
    observe(Stage::Bindings, imports_by_file.len());
    let mut all_references = Vec::new();
    let mut facts = HashMap::new();
    for (file, mut unit) in parsed {
        let current = inputs
            .remove(file.to_string_lossy().as_ref())
            .unwrap_or_default();
        if let Some(old) = unit.local.evidence.take().filter(|e| e.inputs == current) {
            stats.reused_references += 1;
            all_references.extend(old.refs);
            facts.extend(old.facts);
            continue;
        }
        let rel = file
            .strip_prefix(&project.root)
            .unwrap_or(&file)
            .to_string_lossy();
        // 导入目标改变时仅重新解析相关引用，不从磁盘再读一遍源码。
        let tree = match unit.tree {
            Some(tree) => tree,
            None => {
                stats.rebound_files += 1;
                match parse(&unit.source, &rel, stats) {
                    Ok(t) => t,
                    Err(e) => {
                        failed_files.push(e);
                        continue;
                    }
                }
            }
        };
        let mut local = HashMap::new();
        match crate::extractors::references::extract_with_facts(
            &unit.source,
            &file,
            &symbols_by_file[&file],
            &tree,
            Some(&import_bindings),
            &project.root,
            &mut local,
        ) {
            Ok(refs) => {
                unit.local.evidence = Some(LocalReferences {
                    inputs: current,
                    refs,
                    facts: local,
                });
                if let Some(cache) = store.as_mut() {
                    cache.save(&file, &unit.local)
                }
                let ev = unit.local.evidence.unwrap();
                all_references.extend(ev.refs);
                facts.extend(ev.facts);
            }
            Err(e) => failed_files.push(failure(&rel, "references", e.to_string())),
        }
    }
    let mut analysis = CangjieAnalysisReport {
        complete: failed_files.is_empty(),
        discovered_files,
        analyzed_files,
        reasons: failed_files
            .iter()
            .map(|failure| {
                format!(
                    "{}: {} failed: {}",
                    failure.file, failure.stage, failure.reason
                )
            })
            .collect(),
        failed_files,
    };

    // 发现阶段（read_dir / DirEntry）失败同样意味着扫描不完整，必须并入
    // failedFiles；否则部分扫描会被下游当作完整分析。
    let discovery = crate::project::discover_project_source_files(&project);
    merge_discovery_into_analysis(&mut analysis, &discovery, &project.root);

    let mut output = emit_cangjie_graph(&project, &symbols_by_file);
    output.analysis = analysis;
    attach_declaration_facts(
        &mut output,
        facts,
        &packages_by_file,
        &project,
        &import_bindings,
    );

    // Reference edges (Uses/Accesses/Modifies) + resolved source IDs
    let (ref_edges, resolved_source_ids) =
        emit_cangjie_reference_edges(&all_references, &symbols_by_file, &project.root);
    output.edges.extend(ref_edges);

    // Synthetic source nodes (fix dangling source endpoints, skip resolved)
    let synthetic_nodes = emit_synthetic_source_nodes(&all_references, &resolved_source_ids);
    output.nodes.extend(synthetic_nodes);

    // Import edges (Imports)
    let import_edges = emit_cangjie_import_edges(&imports_by_file, &project);
    output.edges.extend(import_edges);

    // 去重：同一 source file 中同一函数引用同一 struct 多次会产重复 (kind, sourceId, targetId) edge。
    // 这些 edge 代表不同的 reference occurrence，但在 graph identity 层面构成 multigraph 噪音，
    // 因此做确定性去重（保留首次出现）。
    {
        let mut seen_edges: HashSet<(EdgeKind, String, String)> = HashSet::new();
        output
            .edges
            .retain(|e| seen_edges.insert((e.kind, e.source_id.clone(), e.target_id.clone())));
    }

    // Re-sort for determinism after merging
    output.nodes.sort_by(|a, b| a.id.cmp(&b.id));
    output.edges.sort_by(|a, b| {
        a.kind
            .cmp(&b.kind)
            .then_with(|| a.source_id.cmp(&b.source_id))
            .then_with(|| a.target_id.cmp(&b.target_id))
    });

    observe(Stage::Graph, output.nodes.len());
    Ok(output)
}
