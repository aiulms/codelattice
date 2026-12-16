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
    /// 配置的并发解析上限（默认 1；无文件事实缓存时可并行，否则顺序解析）。
    pub max_parallel_parses: usize,
    /// 本批分析实际达到的并发解析数（不超过 max_parallel_parses）。
    pub parallel_parses_used: usize,
    /// 已准入并保留在内存中的源码字节峰值（retained source bytes；不是进程 RSS 峰值）。
    pub peak_in_memory_source_bytes: u64,
}

/// 显式、可配置、可观测的文件读取预算。在读取/分配前执行准入。
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnalysisLimits {
    /// 单文件字节上限（默认 8 MiB，可由 CODELATTICE_CJ_MAX_FILE_BYTES 覆盖）。
    pub max_file_bytes: u64,
    /// 本次分析总读取字节上限（默认 512 MiB，可由 CODELATTICE_CJ_MAX_TOTAL_BYTES 覆盖）。
    pub max_total_bytes: u64,
    /// 并发解析上限（默认 1；CODELATTICE_CJ_MAX_PARALLEL_PARSES，范围 1..=16）。
    pub max_parallel_parses: usize,
    /// 已准入并保留在内存中的源码字节预算（retained source bytes budget，默认
    /// 256 MiB；CODELATTICE_CJ_MAX_MEMORY_BYTES 覆盖）。超限在读取前跳过并诊断。
    /// 注意：它只是 retained source bytes 预算，不是进程 RSS 硬上限，也不限制
    /// tree-sitter 语法树、图节点/边或 JSON 序列化总内存。
    pub max_memory_bytes: u64,
}

impl Default for AnalysisLimits {
    fn default() -> Self {
        let max_file_bytes = std::env::var("CODELATTICE_CJ_MAX_FILE_BYTES")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|v| *v > 0)
            .unwrap_or(8 * 1024 * 1024);
        let max_total_bytes = std::env::var("CODELATTICE_CJ_MAX_TOTAL_BYTES")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|v| *v > 0)
            .unwrap_or(512 * 1024 * 1024);
        let max_parallel_parses = std::env::var("CODELATTICE_CJ_MAX_PARALLEL_PARSES")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .filter(|v| *v > 0)
            .unwrap_or(1)
            .clamp(1, 16);
        let max_memory_bytes = std::env::var("CODELATTICE_CJ_MAX_MEMORY_BYTES")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|v| *v > 0)
            .unwrap_or(256 * 1024 * 1024);
        Self {
            max_file_bytes,
            max_total_bytes,
            max_parallel_parses,
            max_memory_bytes,
        }
    }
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

/// MCP 持久缓存头的整图契约版本。
pub const CANGJIE_GRAPH_SEMANTICS_VERSION: u32 = 10;

/// 引用解析规则独立升级。文件事实和 MCP 项目指纹共用此版本，防止复用旧候选。
pub const CANGJIE_REFERENCE_VERSION: u32 = 11;

#[derive(Serialize, Deserialize)]
struct LocalReferences {
    /// 旧缓存（A1）缺少该字段时为 0，必须视为语义不匹配并重新提取。
    #[serde(default)]
    semantics_version: u32,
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
    if let Some(pos) = crate::extractors::material_error_position(&tree, source) {
        return Err(failure(
            rel,
            "parse",
            format!(
                "tree-sitter recovery contains ERROR/MISSING nodes at {}:{} (line:byte column)",
                pos.row + 1,
                pos.column + 1
            ),
        ));
    }
    Ok(tree)
}

fn parse_file(
    project: &CangjieProject,
    missing: &mut package_calls::Missing,
    path: &Path,
    rel: &str,
    store: &mut Option<&mut dyn FileStore>,
    stats: &mut ReuseStats,
    limits: &AnalysisLimits,
    read_bytes: &mut u64,
    memory_bytes: &mut u64,
    syntax_only_call_sites: &mut Vec<serde_json::Value>,
) -> Result<ParsedFile, CangjieFileFailure> {
    // tree-sitter 必须完整读入源码；因此在读取和分配前先做大小/总量准入，
    // 超限文件显式记入 failedFiles（stage=size-limit/total-size-limit），
    // 不复制源码内容，不让覆盖率结论保持 complete。
    let meta = std::fs::metadata(path).map_err(|e| failure(rel, "read", e.to_string()))?;
    if !meta.is_file() {
        return Err(failure(rel, "read", "not a regular file".into()));
    }
    if meta.len() > limits.max_file_bytes {
        return Err(failure(
            rel,
            "size-limit",
            format!(
                "file size {} bytes exceeds configured max_file_bytes {}; skipped before read",
                meta.len(),
                limits.max_file_bytes
            ),
        ));
    }
    if *read_bytes + meta.len() > limits.max_total_bytes {
        return Err(failure(
            rel,
            "total-size-limit",
            format!(
                "total read budget {} bytes would be exceeded (already {}, this file {}); skipped before read",
                limits.max_total_bytes, *read_bytes, meta.len()
            ),
        ));
    }
    if *memory_bytes + meta.len() > limits.max_memory_bytes {
        return Err(failure(
            rel,
            "memory-limit",
            format!(
                "retained in-memory source bytes budget {} would be exceeded (already {}, this file {}); skipped before read",
                limits.max_memory_bytes, *memory_bytes, meta.len()
            ),
        ));
    }
    stats.source_reads += 1;
    let source = std::fs::read_to_string(path).map_err(|e| failure(rel, "read", e.to_string()))?;
    *read_bytes += source.len() as u64;
    *memory_bytes += source.len() as u64;
    stats.source_bytes += source.len();
    stats.peak_in_memory_source_bytes = stats.peak_in_memory_source_bytes.max(*memory_bytes);
    if let Some(local) = store.as_mut().and_then(|cache| cache.load(path, &source)) {
        stats.reused_files += 1;
        return Ok(ParsedFile {
            source,
            tree: None,
            local,
        });
    }
    let tree = match parse(&source, rel, stats) {
        Ok(tree) => tree,
        Err(error) => {
            if error.stage == "parse" {
                syntax_only_call_sites.extend(crate::graph::syntax_fallback::extract_call_sites(
                    rel, &source, 512,
                ));
            }
            missing.record(
                rel,
                &source,
                crate::extractors::references::module_root_for_file(project, path),
            );
            return Err(error);
        }
    };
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
    inspect_observed_with_limits(root, observe, &AnalysisLimits::default())
}

pub fn inspect_observed_with_limits(
    root: &Path,
    observe: impl FnMut(Stage, usize),
    limits: &AnalysisLimits,
) -> Result<CangjieGraphOutput, crate::CangjieManifestError> {
    inspect_cached_limits(root, observe, None, &mut ReuseStats::default(), limits)
}

pub fn inspect_cached(
    root: &Path,
    observe: impl FnMut(Stage, usize),
    store: Option<&mut dyn FileStore>,
    stats: &mut ReuseStats,
) -> Result<CangjieGraphOutput, crate::CangjieManifestError> {
    inspect_cached_limits(root, observe, store, stats, &AnalysisLimits::default())
}

pub fn inspect_cached_limits(
    root: &Path,
    observe: impl FnMut(Stage, usize),
    store: Option<&mut dyn FileStore>,
    stats: &mut ReuseStats,
    limits: &AnalysisLimits,
) -> Result<CangjieGraphOutput, crate::CangjieManifestError> {
    inspect_cached_limits_with_project(root, observe, store, stats, limits)
        .map(|(output, _)| output)
}

/// 与 [`inspect_cached_limits`] 相同，但同时返回本次图分析实际使用的项目模型，
/// 供上层直接使用同一份 scope/origin 元数据，避免再次扫描磁盘导致元数据与图不一致。
pub fn inspect_cached_limits_with_project(
    root: &Path,
    mut observe: impl FnMut(Stage, usize),
    mut store: Option<&mut dyn FileStore>,
    stats: &mut ReuseStats,
    limits: &AnalysisLimits,
) -> Result<(CangjieGraphOutput, CangjieProject), crate::CangjieManifestError> {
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
    let mut syntax_only_call_sites: Vec<serde_json::Value> = Vec::new();
    let mut read_bytes = 0u64;
    let mut memory_bytes = 0u64;
    let mut missing = package_calls::Missing::default();
    stats.max_parallel_parses = limits.max_parallel_parses.max(1).min(16);
    if store.is_none() && limits.max_parallel_parses > 1 && project.source_files.len() > 1 {
        // 无文件事实缓存时按配置上限分批并行解析；读取前仍先做大小/总量/内存准入，
        // 合并顺序严格按 project.source_files 顺序，保证输出确定性。
        let limit = limits.max_parallel_parses.clamp(1, 16);
        for chunk in project.source_files.chunks(limit) {
            let mut planned: Vec<(&PathBuf, String, Result<u64, CangjieFileFailure>)> =
                Vec::with_capacity(chunk.len());
            let mut reserved = 0u64;
            for file in chunk {
                let rel = crate::project::relative_path(&project.root, file);
                discovered_files.push(rel.clone());
                let admission = std::fs::metadata(file)
                    .map_err(|e| failure(&rel, "read", e.to_string()))
                    .and_then(|meta| {
                        if !meta.is_file() {
                            return Err(failure(&rel, "read", "not a regular file".into()));
                        }
                        if meta.len() > limits.max_file_bytes {
                            return Err(failure(
                                &rel,
                                "size-limit",
                                format!(
                                    "file size {} bytes exceeds configured max_file_bytes {}; skipped before read",
                                    meta.len(),
                                    limits.max_file_bytes
                                ),
                            ));
                        }
                        if read_bytes + reserved + meta.len() > limits.max_total_bytes {
                            return Err(failure(
                                &rel,
                                "total-size-limit",
                                format!(
                                    "total read budget {} bytes would be exceeded (already {}, this file {}); skipped before read",
                                    limits.max_total_bytes,
                                    read_bytes + reserved,
                                    meta.len()
                                ),
                            ));
                        }
                        if memory_bytes + reserved + meta.len() > limits.max_memory_bytes {
                            return Err(failure(
                                &rel,
                                "memory-limit",
                                format!(
                                    "retained in-memory source bytes budget {} would be exceeded (already {}, this file {}); skipped before read",
                                    limits.max_memory_bytes,
                                    memory_bytes + reserved,
                                    meta.len()
                                ),
                            ));
                        }
                        reserved += meta.len();
                        Ok(meta.len())
                    });
                planned.push((file, rel, admission));
            }
            let admitted: Vec<(&PathBuf, &str)> = planned
                .iter()
                .filter_map(|(file, rel, admission)| {
                    admission.as_ref().ok().map(|_| (*file, rel.as_str()))
                })
                .collect();
            stats.source_reads += admitted.len();
            stats.parallel_parses_used = stats.parallel_parses_used.max(admitted.len().min(limit));
            let parsed_results: Vec<(
                String,
                Result<
                    (
                        String,
                        tree_sitter::Tree,
                        Vec<CangjieSymbol>,
                        Option<String>,
                        usize,
                    ),
                    (CangjieFileFailure, Option<String>),
                >,
            )> = if admitted.is_empty() {
                Vec::new()
            } else {
                let mut results = Vec::with_capacity(admitted.len());
                std::thread::scope(|scope| {
                    let mut handles = Vec::with_capacity(admitted.len());
                    for (file, rel) in &admitted {
                        let rel_s = (*rel).to_string();
                        let path = file.as_path();
                        handles.push(scope.spawn(move || {
                            let source = match std::fs::read_to_string(path) {
                                Ok(s) => s,
                                Err(e) => {
                                    return (
                                        rel_s.clone(),
                                        Err((failure(&rel_s, "read", e.to_string()), None)),
                                    );
                                }
                            };
                            let mut local_stats = ReuseStats::default();
                            let tree = match parse(&source, &rel_s, &mut local_stats) {
                                Ok(t) => t,
                                Err(e) => return (rel_s, Err((e, Some(source)))),
                            };
                            match crate::extractors::symbol::extract_cangjie_symbols_from_tree(
                                &source, &tree,
                            ) {
                                Ok(symbols) => {
                                    let package =
                                        crate::extractors::imports::extract_package_name(&source);
                                    (
                                        rel_s,
                                        Ok((
                                            source,
                                            tree,
                                            symbols,
                                            package,
                                            local_stats.parsed_files,
                                        )),
                                    )
                                }
                                Err(e) => {
                                    let failure = failure(&rel_s, "extract", e.to_string());
                                    (rel_s, Err((failure, None)))
                                }
                            }
                        }));
                    }
                    for handle in handles {
                        results.push(handle.join().expect("parse worker panicked"));
                    }
                });
                results
            };
            let mut parsed_iter = parsed_results.into_iter();
            for (file, rel, admission) in planned {
                match admission {
                    Err(e) => failed_files.push(e),
                    Ok(_) => {
                        let Some((_, result)) = parsed_iter.next() else {
                            failed_files.push(failure(
                                &rel,
                                "read",
                                "parallel worker result missing".into(),
                            ));
                            continue;
                        };
                        match result {
                            Ok((source, tree, symbols, package, parsed_count)) => {
                                stats.parsed_files += parsed_count;
                                stats.source_bytes += source.len();
                                read_bytes += source.len() as u64;
                                memory_bytes += source.len() as u64;
                                stats.peak_in_memory_source_bytes =
                                    stats.peak_in_memory_source_bytes.max(memory_bytes);
                                if let Some(package) = &package {
                                    packages_by_file.insert(file.clone(), package.clone());
                                }
                                symbols_by_file.insert(file.clone(), symbols);
                                let local = FileFacts {
                                    symbols: vec![],
                                    package,
                                    imports: vec![],
                                    evidence: None,
                                };
                                parsed.insert(
                                    file.clone(),
                                    ParsedFile {
                                        source,
                                        tree: Some(tree),
                                        local,
                                    },
                                );
                                analyzed_files.push(rel);
                            }
                            Err((e, source)) => {
                                if e.stage == "parse" {
                                    if let Some(source) = source {
                                        syntax_only_call_sites.extend(
                                            crate::graph::syntax_fallback::extract_call_sites(
                                                &rel, &source, 512,
                                            ),
                                        );
                                        missing.record(
                                            &rel,
                                            &source,
                                            crate::extractors::references::module_root_for_file(
                                                &project, file,
                                            ),
                                        );
                                    }
                                }
                                failed_files.push(e);
                            }
                        }
                    }
                }
            }
        }
    } else {
        for file in &project.source_files {
            let rel = crate::project::relative_path(&project.root, file);
            discovered_files.push(rel.clone());
            match parse_file(
                &project,
                &mut missing,
                file,
                &rel,
                &mut store,
                stats,
                limits,
                &mut read_bytes,
                &mut memory_bytes,
                &mut syntax_only_call_sites,
            ) {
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
        if stats.source_reads > 0 {
            stats.parallel_parses_used = stats.parallel_parses_used.max(1);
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
        if let Some(old) = unit
            .local
            .evidence
            .take()
            .filter(|e| e.semantics_version == CANGJIE_REFERENCE_VERSION && e.inputs == current)
        {
            stats.reused_references += 1;
            all_references.extend(old.refs);
            facts.extend(old.facts);
            continue;
        }
        let rel = crate::project::relative_path(&project.root, &file);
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
                    semantics_version: CANGJIE_REFERENCE_VERSION,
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
    syntax_only_call_sites.sort_by(|a, b| {
        (
            a["file"].as_str().unwrap_or(""),
            a["line"].as_u64().unwrap_or(0),
            a["column"].as_u64().unwrap_or(0),
            a["member"].as_str().unwrap_or(""),
        )
            .cmp(&(
                b["file"].as_str().unwrap_or(""),
                b["line"].as_u64().unwrap_or(0),
                b["column"].as_u64().unwrap_or(0),
                b["member"].as_str().unwrap_or(""),
            ))
    });
    syntax_only_call_sites.dedup_by(|a, b| {
        a["file"] == b["file"]
            && a["line"] == b["line"]
            && a["column"] == b["column"]
            && a["member"] == b["member"]
    });
    output.syntax_only_call_sites = syntax_only_call_sites;
    package_calls::resolve(
        &mut output,
        &mut facts,
        &packages_by_file,
        &project,
        &import_bindings,
        &missing,
    );
    attach_declaration_facts_inner(&mut output, facts, &packages_by_file, &project);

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
    Ok((output, project))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// 内存 FileStore：模拟文件事实缓存，便于注入 A1 旧格式证据。
    #[derive(Default)]
    struct MemoryStore {
        saved: HashMap<PathBuf, String>,
        admitted: HashSet<PathBuf>,
    }

    impl FileStore for MemoryStore {
        fn begin(&mut self, _project: &CangjieProject) {}
        fn load(&mut self, path: &Path, _source: &str) -> Option<FileFacts> {
            self.admitted.insert(path.to_path_buf());
            let raw = self.saved.get(path)?;
            serde_json::from_str(raw).ok()
        }
        fn admits(&self, path: &Path) -> bool {
            self.admitted.contains(path)
        }
        fn save(&mut self, path: &Path, unit: &FileFacts) {
            if let Ok(raw) = serde_json::to_string(unit) {
                self.saved.insert(path.to_path_buf(), raw);
            }
        }
    }

    fn temp_project(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "cl-pipeline-cache-{}-{name}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(
            root.join("cjpm.toml"),
            "[package]\nname = \"demo\"\nversion = \"1.0.0\"\nsrc-dir = \"src\"\n",
        )
        .unwrap();
        std::fs::write(
            root.join("src/main.cj"),
            "package demo\n\
             public class W { public func hello(): Unit {} }\n\
             public func makeW(): W { return W() }\n\
             func f(): Unit {\n    let w = makeW()\n    w.hello()\n}\n",
        )
        .unwrap();
        root
    }

    #[test]
    fn stale_a1_evidence_cache_re_extracts_same_as_fresh_analysis() {
        let root = temp_project("equivalence");
        let fresh = inspect_observed(&root, |_, _| {}).unwrap();
        let fresh_json = serde_json::to_value(&fresh).unwrap();

        let mut store = MemoryStore::default();
        let first = inspect_cached(
            &root,
            |_, _| {},
            Some(&mut store),
            &mut ReuseStats::default(),
        )
        .unwrap();
        assert_eq!(serde_json::to_value(&first).unwrap(), fresh_json);
        assert!(!store.saved.is_empty());

        // 模拟 A1 写入的文件事实：缺少 semantics_version 且引用证据陈旧（空引用）。
        for raw in store.saved.values_mut() {
            let mut value: serde_json::Value = serde_json::from_str(raw).unwrap();
            if let Some(evidence) = value.get_mut("evidence").and_then(|v| v.as_object_mut()) {
                evidence.remove("semantics_version");
                evidence.insert("refs".into(), serde_json::json!([]));
                evidence.insert("facts".into(), serde_json::json!({}));
            }
            *raw = serde_json::to_string(&value).unwrap();
        }
        store.admitted.clear();
        let mut stats = ReuseStats::default();
        let replayed = inspect_cached(&root, |_, _| {}, Some(&mut store), &mut stats).unwrap();
        assert_eq!(stats.reused_files, 1, "cache should be read, not ignored");
        assert!(
            stats.rebound_files >= 1,
            "stale semantics must force reference re-extraction: {stats:?}"
        );
        assert_eq!(serde_json::to_value(&replayed).unwrap(), fresh_json);
        let _ = std::fs::remove_dir_all(root);
    }
}
