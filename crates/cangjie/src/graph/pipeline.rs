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
    /// 配置的并发解析上限（默认 available_parallelism().clamp(1, 8)；>1 时有界并行解析与引用提取，=1 时顺序执行）。
    pub max_parallel_parses: usize,
    /// 本批分析实际执行解析 / 重解析 / 引用提取任务达到的并发度（不超过 max_parallel_parses；全部命中缓存时为 0）。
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
    /// 并发解析上限（默认 available_parallelism().clamp(1, 8)；CODELATTICE_CJ_MAX_PARALLEL_PARSES，范围 1..=16）。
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
            .unwrap_or_else(|| {
                std::thread::available_parallelism()
                    .map(|n| n.get())
                    .unwrap_or(4)
                    .clamp(1, 8)
            })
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

#[inline]
fn read_source_file(path: &Path) -> std::io::Result<String> {
    // 在工作线程实际读取前计数，覆盖失败和被丢弃的结果。
    #[cfg(test)]
    tests::record_read_attempt(path);
    std::fs::read_to_string(path)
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
    let source = read_source_file(path).map_err(|e| failure(rel, "read", e.to_string()))?;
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
    // 串行缓存未命中实际进入 parse() 即计 1 个解析任务；读取失败与缓存命中均在上方提前返回，不计入。
    stats.parallel_parses_used = stats.parallel_parses_used.max(1);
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

/// 并行解析 worker 的返回结果：错误所需的源码随结果带回，由主线程按序合并
/// syntax fallback / missing 证据，避免子线程并发修改共享状态。
enum MissParseOutcome {
    Ok {
        source: String,
        tree: tree_sitter::Tree,
        local: FileFacts,
        parsed_count: usize,
    },
    ParseFailed {
        failure: CangjieFileFailure,
        source: String,
        parsed_count: usize,
    },
    ExtractFailed {
        failure: CangjieFileFailure,
        parsed_count: usize,
    },
}

fn parse_miss_worker(file: &Path, rel: &str, source: String) -> MissParseOutcome {
    let mut local_stats = ReuseStats::default();
    let tree = match parse(&source, rel, &mut local_stats) {
        Ok(tree) => tree,
        Err(failure) => {
            return MissParseOutcome::ParseFailed {
                failure,
                source,
                parsed_count: local_stats.parsed_files,
            }
        }
    };
    let symbols = match crate::extractors::symbol::extract_cangjie_symbols_from_tree(&source, &tree)
    {
        Ok(symbols) => symbols,
        Err(e) => {
            return MissParseOutcome::ExtractFailed {
                failure: failure(rel, "extract", e.to_string()),
                parsed_count: local_stats.parsed_files,
            }
        }
    };
    let package = crate::extractors::imports::extract_package_name(&source);
    // 解析阶段一并提取 imports，后续 imports_by_file 直接使用 local.imports。
    let imports = crate::extractors::imports::extract_cangjie_imports(&source, file, &tree);
    MissParseOutcome::Ok {
        source,
        tree,
        local: FileFacts {
            symbols,
            package,
            imports,
            evidence: None,
        },
        parsed_count: local_stats.parsed_files,
    }
}

/// 把解析完成或缓存命中的文件并入索引结构；合并顺序完全由调用方决定。
fn absorb_parsed_unit(
    file: &PathBuf,
    rel: String,
    mut unit: ParsedFile,
    store: &Option<&mut dyn FileStore>,
    symbols_by_file: &mut BTreeMap<PathBuf, Vec<CangjieSymbol>>,
    packages_by_file: &mut BTreeMap<PathBuf, String>,
    parsed: &mut BTreeMap<PathBuf, ParsedFile>,
    analyzed_files: &mut Vec<String>,
) {
    if let Some(package) = &unit.local.package {
        packages_by_file.insert(file.clone(), package.clone());
    }
    // 外层 owner 可能改变，必须从局部可见性重新计算。
    // 与串行一致：store 会接管保存的条目保留 local.symbols 供 store.save 使用。
    let symbols = if store.as_ref().is_some_and(|s| s.admits(file)) {
        unit.local.symbols.clone()
    } else {
        std::mem::take(&mut unit.local.symbols)
    };
    symbols_by_file.insert(file.clone(), symbols);
    parsed.insert(file.clone(), unit);
    analyzed_files.push(rel);
}

/// 单文件引用提取工作项（在工作线程内执行，不触碰共享可变状态）。
/// 缓存命中需重绑（tree=None）时在 worker 内部临时 parse，提取完成后立即释放临时树。
fn run_reference_job(
    file: &Path,
    source: &str,
    existing_tree: Option<&tree_sitter::Tree>,
    symbols: &[CangjieSymbol],
    import_bindings: &ImportBindingTable,
    root_dir: &Path,
    rel: &str,
) -> (
    Result<(Vec<CangjieReference>, Evidence), CangjieFileFailure>,
    usize,
) {
    let mut local_stats = ReuseStats::default();
    let owned_tree;
    let tree = match existing_tree {
        Some(tree) => tree,
        None => {
            owned_tree = match parse(source, rel, &mut local_stats) {
                Ok(tree) => tree,
                Err(e) => return (Err(e), local_stats.parsed_files),
            };
            &owned_tree
        }
    };
    let mut local = HashMap::new();
    let result = crate::extractors::references::extract_with_facts(
        source,
        file,
        symbols,
        tree,
        Some(import_bindings),
        root_dir,
        &mut local,
    );
    match result {
        Ok(refs) => (Ok((refs, local)), local_stats.parsed_files),
        Err(e) => (
            Err(failure(rel, "references", e.to_string())),
            local_stats.parsed_files,
        ),
    }
}

/// 在限定线程数内并行执行 `jobs`，返回按 jobs 原顺序排列的结果。
/// 为栈分配与主线程一致的栈空间，避免深层 AST 递归在默认 2MiB 子线程栈上溢出。
fn run_bounded_parallel<T, R, F>(limit: usize, jobs: Vec<T>, f: F) -> Vec<R>
where
    T: Send,
    R: Send,
    F: Fn(T) -> R + Sync,
{
    if jobs.len() <= 1 || limit <= 1 {
        return jobs.into_iter().map(|job| f(job)).collect();
    }
    let f = &f;
    let mut out = Vec::with_capacity(jobs.len());
    std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(jobs.len());
        for job in jobs {
            let handle = std::thread::Builder::new()
                .stack_size(16 * 1024 * 1024)
                .spawn_scoped(scope, move || f(job))
                .expect("failed to spawn scoped worker");
            handles.push(handle);
        }
        for handle in handles {
            out.push(handle.join().expect("scoped worker panicked"));
        }
    });
    out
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
    let parallel_limit = limits.max_parallel_parses.clamp(1, 16);
    let parallel_parse = parallel_limit > 1 && project.source_files.len() > 1;
    let mut parallel_imports_done = false;
    if parallel_parse {
        // 有界并行解析（有/无 FileStore 均启用）——动态 frontier 批次器：
        // - 按 cursor 在 project.source_files 上单向推进，每个文件最多进入一次并行读取批次，绝不重复读取；
        // - 元数据/size-limit 失败与 reserved == 0 时的预算超限判定不依赖待完成读取，立即定案且不占预算；
        // - 一旦预算判定依赖尚未完成的本批读取（reserved > 0），立即停止组包且不推进 cursor：
        //   先执行并完整保留当前批次所有已完成的读取/解析结果，再用真实水位重新评估该边界文件；
        // - store.load 仅在主线程按序以 &mut self 检查；命中者 tree 恒为 None；
        // - 未命中者在 worker 内并行 parse + symbols + imports，合并严格按 project.source_files 顺序。
        enum SlotOutcome {
            Loaded { source: String, local: FileFacts },
            Parsed(MissParseOutcome),
            Failed(CangjieFileFailure),
        }

        discovered_files.extend(
            project
                .source_files
                .iter()
                .map(|file| crate::project::relative_path(&project.root, file)),
        );

        let mut cursor = 0usize;
        while cursor < project.source_files.len() {
            // 每组槽位严格按 project.source_files 顺序排列（含立即定案失败项与待读取项），
            // 统一在批次完成解析后按序提交，保证 failed_files / analyzed_files 顺序与串行一致。
            let mut group_slots: Vec<(&PathBuf, String, Option<SlotOutcome>)> = Vec::new();
            let mut read_slot_indices: Vec<usize> = Vec::new();
            let mut reserved = 0u64;

            while read_slot_indices.len() < parallel_limit && cursor < project.source_files.len() {
                let file = &project.source_files[cursor];
                let rel = crate::project::relative_path(&project.root, file);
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
                        Ok(meta.len())
                    });
                let size = match admission {
                    Ok(size) => size,
                    Err(e) => {
                        // 元数据 / 单文件 size-limit 失败不依赖待完成读取，立即定案且永不消耗预算。
                        group_slots.push((file, rel, Some(SlotOutcome::Failed(e))));
                        cursor += 1;
                        continue;
                    }
                };

                let over_total = read_bytes + reserved + size > limits.max_total_bytes;
                let over_memory = memory_bytes + reserved + size > limits.max_memory_bytes;
                if over_total || over_memory {
                    if reserved > 0 || !read_slot_indices.is_empty() {
                        // 预算判定依赖本批尚未完成的真实读取（reserved > 0，或含 0 字节待读取文件）：
                        // 立即截断本批且不推进 cursor，不丢弃也不预读该边界文件，先执行当前批次后再重新评估它。
                        break;
                    }
                    // 无待完成读取时 read_bytes / memory_bytes 已是精确真实水位，可直接定案且绝不读取该文件。
                    let error = if over_total {
                        failure(
                            &rel,
                            "total-size-limit",
                            format!(
                                "total read budget {} bytes would be exceeded (already {}, this file {}); skipped before read",
                                limits.max_total_bytes, read_bytes, size
                            ),
                        )
                    } else {
                        failure(
                            &rel,
                            "memory-limit",
                            format!(
                                "retained in-memory source bytes budget {} would be exceeded (already {}, this file {}); skipped before read",
                                limits.max_memory_bytes, memory_bytes, size
                            ),
                        )
                    };
                    group_slots.push((file, rel, Some(SlotOutcome::Failed(error))));
                    cursor += 1;
                    continue;
                }

                reserved += size;
                read_slot_indices.push(group_slots.len());
                group_slots.push((file, rel, None));
                cursor += 1;
            }

            if !read_slot_indices.is_empty() {
                let paths: Vec<&Path> = read_slot_indices
                    .iter()
                    .map(|&idx| group_slots[idx].0.as_path())
                    .collect();
                let read_results: Vec<std::io::Result<String>> =
                    run_bounded_parallel(parallel_limit, paths, read_source_file);

                // 已完成的并行读取结果全部保留并按序入账；失败读取不贡献 read_bytes/memory_bytes，
                // 也不丢弃同批其它文件已完成的结果。
                let mut misses: Vec<(usize, &Path, String, String)> = Vec::new();
                for (&idx, read) in read_slot_indices.iter().zip(read_results) {
                    let (file, rel, slot) = &mut group_slots[idx];
                    let file_ref: &PathBuf = *file;
                    // 与串行 parse_file 一致：预算准入通过即计 source_reads，即使随后 read 失败。
                    stats.source_reads += 1;
                    match read {
                        Err(e) => {
                            *slot = Some(SlotOutcome::Failed(failure(rel, "read", e.to_string())));
                        }
                        Ok(source) => {
                            let len = source.len() as u64;
                            read_bytes += len;
                            memory_bytes += len;
                            stats.source_bytes += source.len();
                            stats.peak_in_memory_source_bytes =
                                stats.peak_in_memory_source_bytes.max(memory_bytes);
                            let cached = store
                                .as_mut()
                                .and_then(|cache| cache.load(file_ref, &source));
                            if let Some(local) = cached {
                                stats.reused_files += 1;
                                *slot = Some(SlotOutcome::Loaded { source, local });
                            } else {
                                misses.push((idx, file_ref.as_path(), rel.clone(), source));
                            }
                        }
                    }
                }

                // parallel_parses_used 只统计真实缓存未命中的解析任务并发度，不包含缓存命中。
                stats.parallel_parses_used = stats
                    .parallel_parses_used
                    .max(misses.len().min(parallel_limit));
                let miss_results =
                    run_bounded_parallel(parallel_limit, misses, |(idx, file, rel, source)| {
                        (idx, parse_miss_worker(file, &rel, source))
                    });
                for (idx, outcome) in miss_results {
                    group_slots[idx].2 = Some(SlotOutcome::Parsed(outcome));
                }
            }

            for (file, rel, slot) in group_slots {
                let Some(slot) = slot else {
                    failed_files.push(failure(
                        &rel,
                        "read",
                        "parallel worker result missing".into(),
                    ));
                    continue;
                };
                match slot {
                    SlotOutcome::Loaded { source, local } => {
                        absorb_parsed_unit(
                            file,
                            rel,
                            ParsedFile {
                                source,
                                tree: None,
                                local,
                            },
                            &store,
                            &mut symbols_by_file,
                            &mut packages_by_file,
                            &mut parsed,
                            &mut analyzed_files,
                        );
                    }
                    SlotOutcome::Parsed(outcome) => match outcome {
                        MissParseOutcome::Ok {
                            source,
                            tree,
                            local,
                            parsed_count,
                        } => {
                            stats.parsed_files += parsed_count;
                            absorb_parsed_unit(
                                file,
                                rel,
                                ParsedFile {
                                    source,
                                    tree: Some(tree),
                                    local,
                                },
                                &store,
                                &mut symbols_by_file,
                                &mut packages_by_file,
                                &mut parsed,
                                &mut analyzed_files,
                            );
                        }
                        MissParseOutcome::ParseFailed {
                            failure,
                            source,
                            parsed_count,
                        } => {
                            stats.parsed_files += parsed_count;
                            syntax_only_call_sites.extend(
                                crate::graph::syntax_fallback::extract_call_sites(
                                    &rel, &source, 512,
                                ),
                            );
                            missing.record(
                                &rel,
                                &source,
                                crate::extractors::references::module_root_for_file(&project, file),
                            );
                            failed_files.push(failure);
                        }
                        MissParseOutcome::ExtractFailed {
                            failure,
                            parsed_count,
                        } => {
                            stats.parsed_files += parsed_count;
                            failed_files.push(failure);
                        }
                    },
                    SlotOutcome::Failed(e) => failed_files.push(e),
                }
            }
        }
        parallel_imports_done = true;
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
                Ok(unit) => {
                    absorb_parsed_unit(
                        file,
                        rel,
                        unit,
                        &store,
                        &mut symbols_by_file,
                        &mut packages_by_file,
                        &mut parsed,
                        &mut analyzed_files,
                    );
                }
                Err(e) => failed_files.push(e),
            }
        }
    }
    crate::extractors::symbol::apply_project_effective_visibility(&mut symbols_by_file);
    observe(Stage::Parse, parsed.len());
    let mut imports_by_file = BTreeMap::new();
    for (path, unit) in &mut parsed {
        if !parallel_imports_done {
            if let Some(tree) = &unit.tree {
                unit.local.imports =
                    crate::extractors::imports::extract_cangjie_imports(&unit.source, path, tree);
            }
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
    // 在 parsed 键序上按有界块并行提取引用；复用与新提取结果都严格按 parsed 键序合并，
    // store.save、all_references、facts、failed_files 顺序与串行完全一致。
    // 每块处理完立即释放该文件的 tree / source / evidence，降低峰值驻留内存。
    let reference_chunk = parallel_limit;
    let parsed_keys: Vec<PathBuf> = parsed.keys().cloned().collect();
    struct SlotPlan {
        current: Inputs,
        needs_reparse: bool,
        reused: bool,
    }
    for key_chunk in parsed_keys.chunks(reference_chunk) {
        let mut plans: Vec<SlotPlan> = Vec::with_capacity(key_chunk.len());
        let mut jobs: Vec<(usize, &PathBuf)> = Vec::new();
        for (pos, key) in key_chunk.iter().enumerate() {
            let unit = &parsed[key];
            let current = inputs
                .remove(key.to_string_lossy().as_ref())
                .unwrap_or_default();
            let reused = unit.local.evidence.as_ref().is_some_and(|e| {
                e.semantics_version == CANGJIE_REFERENCE_VERSION && e.inputs == current
            });
            let needs_reparse = unit.tree.is_none();
            plans.push(SlotPlan {
                current,
                needs_reparse,
                reused,
            });
            if !reused {
                jobs.push((pos, key));
            }
        }

        if !jobs.is_empty() {
            // parallel_parses_used 只统计实际执行的引用提取 / 重解析任务并发度，排除证据复用命中。
            stats.parallel_parses_used = stats
                .parallel_parses_used
                .max(jobs.len().min(reference_chunk));
        }

        let fresh_results = run_bounded_parallel(reference_chunk, jobs, |(pos, key)| {
            let unit = &parsed[key];
            let rel = crate::project::relative_path(&project.root, key);
            let (result, parsed_count) = run_reference_job(
                key,
                &unit.source,
                unit.tree.as_ref(),
                &symbols_by_file[key],
                &import_bindings,
                &project.root,
                &rel,
            );
            (pos, result, parsed_count)
        });

        let mut results_by_pos: Vec<
            Option<(
                Result<(Vec<CangjieReference>, Evidence), CangjieFileFailure>,
                usize,
            )>,
        > = (0..key_chunk.len()).map(|_| None).collect();
        for (pos, result, parsed_count) in fresh_results {
            results_by_pos[pos] = Some((result, parsed_count));
        }

        // 主线程严格按 parsed 键序合并并立即释放源码与语法树。
        for (pos, key) in key_chunk.iter().enumerate() {
            let plan = &mut plans[pos];
            let unit = parsed.get_mut(key).expect("parsed key must exist");
            if plan.reused {
                if let Some(old) = unit.local.evidence.take() {
                    stats.reused_references += 1;
                    all_references.extend(old.refs);
                    facts.extend(old.facts);
                }
            } else if let Some((result, parsed_count)) = results_by_pos[pos].take() {
                stats.parsed_files += parsed_count;
                if plan.needs_reparse {
                    stats.rebound_files += 1;
                }
                match result {
                    Ok((refs, local)) => {
                        unit.local.evidence = Some(LocalReferences {
                            semantics_version: CANGJIE_REFERENCE_VERSION,
                            inputs: std::mem::take(&mut plan.current),
                            refs,
                            facts: local,
                        });
                        if let Some(cache) = store.as_mut() {
                            cache.save(key, &unit.local)
                        }
                        if let Some(ev) = unit.local.evidence.take() {
                            all_references.extend(ev.refs);
                            facts.extend(ev.facts);
                        }
                    }
                    Err(e) => {
                        unit.local.evidence = None;
                        failed_files.push(e);
                    }
                }
            }
            unit.tree = None;
            unit.source = String::new();
            unit.local.symbols = Vec::new();
        }
    }

    // Import edges 只依赖 imports_by_file 与 project；提前物化为边列表后立即释放
    // imports_by_file，连同引用循环结束后不再使用的 parsed / parsed_keys / inputs 一起 drop，
    // 避免它们与后续完整图节点/边、package_calls 解析事实同时驻留内存。
    // 注意 imports_by_file 不能紧接 build_with_packages 后直接 drop：后面还要用它产 import 边，
    // 提前物化既保持 append 顺序（dedup 先到先得与排序结果不变），又压缩了中间表生命周期。
    let import_edges = emit_cangjie_import_edges(&imports_by_file, &project);
    drop(imports_by_file);
    drop(parsed);
    drop(parsed_keys);
    drop(inputs);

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
    // import_bindings 与 missing 仅供包级调用解析使用，解析完成后立即释放，不与成品图共存。
    drop(import_bindings);
    drop(missing);

    attach_declaration_facts_inner(&mut output, facts, &packages_by_file, &project);
    // facts 已按值移入 attach_declaration_facts_inner 并在其返回时释放；packages_by_file 此后不再使用。
    drop(packages_by_file);

    // Reference edges (Uses/Accesses/Modifies) + resolved source IDs
    let (ref_edges, resolved_source_ids) =
        emit_cangjie_reference_edges(&all_references, &symbols_by_file, &project.root);
    // 引用边生成完毕后 symbols_by_file 不再使用。
    drop(symbols_by_file);
    output.edges.extend(ref_edges);

    // Synthetic source nodes (fix dangling source endpoints, skip resolved)
    let synthetic_nodes = emit_synthetic_source_nodes(&all_references, &resolved_source_ids);
    output.nodes.extend(synthetic_nodes);
    // 引用集合与已解析源 ID 集合在合成节点生成后不再使用，去重/排序前先释放。
    drop(all_references);
    drop(resolved_source_ids);

    // Import edges (Imports)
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

    // 仅登记本测试临时项目的完整路径，避免并发运行的其他测试干扰计数。
    static READ_ATTEMPTS: std::sync::Mutex<BTreeMap<PathBuf, usize>> =
        std::sync::Mutex::new(BTreeMap::new());

    pub(super) fn record_read_attempt(path: &Path) {
        if let Some(count) = READ_ATTEMPTS.lock().unwrap().get_mut(path) {
            *count += 1;
        }
    }

    #[test]
    fn budget_read_attempts_per_path() {
        for (parallel, limit, expected) in [(2, 33, &[1, 1][..]), (3, 32, &[1, 1, 0][..])] {
            let root = temp_project("read-attempts");
            for i in 1..parallel {
                std::fs::write(root.join(format!("src/slot{i}.cj")), "").unwrap();
            }
            // 按项目发现顺序布置 1B 非法 UTF-8、32B 源码和可选的 12B 尾文件。
            let paths = crate::project::build_project_model(&root)
                .unwrap()
                .source_files;
            assert_eq!(paths.len(), parallel);
            let sources: [&[u8]; 3] = [
                b"\xff",
                b"package p\nfunc f(): Int64 { 1 }\n",
                b"package p\n \n",
            ];
            for (path, source) in paths.iter().zip(sources) {
                std::fs::write(path, source).unwrap();
            }

            for (total, memory) in [(limit, 4096), (4096, limit), (limit, limit)] {
                for cached in [false, true] {
                    let limits = AnalysisLimits {
                        max_file_bytes: 4096,
                        max_total_bytes: total,
                        max_memory_bytes: memory,
                        max_parallel_parses: parallel,
                    };
                    let mut store = MemoryStore::default();
                    READ_ATTEMPTS
                        .lock()
                        .unwrap()
                        .extend(paths.iter().cloned().map(|p| (p, 0)));
                    inspect_cached_limits(
                        &root,
                        |_, _| {},
                        cached.then_some(&mut store as &mut dyn FileStore),
                        &mut ReuseStats::default(),
                        &limits,
                    )
                    .unwrap();
                    let actual: Vec<_> = {
                        let mut counts = READ_ATTEMPTS.lock().unwrap();
                        paths.iter().map(|p| counts.remove(p).unwrap()).collect()
                    };
                    assert_eq!(
                        actual, expected,
                        "parallel={parallel}, total={total}, memory={memory}, cached={cached}"
                    );
                }
            }
            std::fs::remove_dir_all(root).unwrap();
        }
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
