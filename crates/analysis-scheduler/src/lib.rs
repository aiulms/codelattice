//! CodeLattice analysis scheduler foundation.
//!
//! This crate does not execute analysis. It normalizes an analysis request,
//! computes a cheap filesystem fingerprint, and produces a deterministic phase
//! plan that higher layers can use for cache and stale-decision reporting.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AnalysisScope {
    Summary,
    Quality,
    Graph,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CacheIntent {
    ReusePreferred,
    FreshRequired,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnalysisRequest {
    pub root: String,
    pub language: String,
    pub strict: bool,
    pub scope: AnalysisScope,
    pub cache_intent: CacheIntent,
    pub previous_fingerprint: Option<String>,
    #[serde(default, skip)]
    pub previous_files: Option<Vec<FileSnapshot>>,
    generated_at_ms: Option<u64>,
}

impl AnalysisRequest {
    pub fn new(root: impl AsRef<Path>, language: impl Into<String>) -> Self {
        Self {
            root: root.as_ref().to_string_lossy().to_string(),
            language: language.into(),
            strict: false,
            scope: AnalysisScope::Graph,
            cache_intent: CacheIntent::ReusePreferred,
            previous_fingerprint: None,
            previous_files: None,
            generated_at_ms: None,
        }
    }

    pub fn with_scope(mut self, scope: AnalysisScope) -> Self {
        self.scope = scope;
        self
    }

    pub fn with_strict(mut self, strict: bool) -> Self {
        self.strict = strict;
        self
    }

    pub fn with_cache_intent(mut self, intent: CacheIntent) -> Self {
        self.cache_intent = intent;
        self
    }

    pub fn with_previous_fingerprint(mut self, fingerprint: impl Into<String>) -> Self {
        self.previous_fingerprint = Some(fingerprint.into());
        self
    }

    pub fn with_previous_files(mut self, files: Vec<FileSnapshot>) -> Self {
        self.previous_files = Some(files);
        self
    }

    pub fn with_generated_at(mut self, generated_at: SystemTime) -> Self {
        self.generated_at_ms = Some(system_time_ms(generated_at));
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnalysisFingerprint {
    pub fingerprint: String,
    pub tracked_file_count: usize,
    pub tracked_extensions: Vec<String>,
    pub total_bytes: u64,
    pub latest_modified_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileSnapshot {
    pub path: String,
    pub len: u64,
    pub modified_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_digest: Option<u64>,
    pub extension: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirtyFileSummary {
    pub added: usize,
    pub modified: usize,
    pub removed: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirtyFile {
    pub path: String,
    pub status: String,
    pub extension: Option<String>,
    pub reason: String,
    pub affected_phases: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IncrementalPlan {
    pub available: bool,
    pub plan_only: bool,
    pub strategy: String,
    pub reason: String,
    pub dirty_file_count: usize,
    pub omitted_dirty_file_count: usize,
    pub summary: DirtyFileSummary,
    pub dirty_files: Vec<DirtyFile>,
    pub affected_phases: Vec<String>,
    pub partial_graph_eligible: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnalysisPhase {
    pub ordinal: u8,
    pub name: String,
    pub cacheable: bool,
    pub input_kinds: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CacheDecision {
    pub cache_intent: CacheIntent,
    pub action: String,
    pub reason: Option<String>,
    pub previous_fingerprint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnalysisSchedule {
    pub request: AnalysisRequest,
    pub fingerprint: AnalysisFingerprint,
    pub phases: Vec<AnalysisPhase>,
    pub decision: CacheDecision,
    pub incremental_plan: IncrementalPlan,
    pub generated_at_ms: u64,
    #[serde(skip)]
    pub file_snapshot: Vec<FileSnapshot>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScheduleError {
    RootNotFound(PathBuf),
    Io(String),
}

impl std::fmt::Display for ScheduleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::RootNotFound(path) => write!(f, "analysis root not found: {}", path.display()),
            Self::Io(message) => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for ScheduleError {}

pub fn build_schedule(request: &AnalysisRequest) -> Result<AnalysisSchedule, ScheduleError> {
    build_schedule_with_files(request, None)
}

/// 适配器可直接传入分析器发现的绝对路径，避免通用递归跳过显式源码根。
pub fn build_schedule_with_files(
    request: &AnalysisRequest,
    paths: Option<&[PathBuf]>,
) -> Result<AnalysisSchedule, ScheduleError> {
    let root = Path::new(&request.root);
    let canonical = canonical_root(root)?;
    let mut normalized = request.clone();
    normalized.root = canonical.to_string_lossy().to_string();

    let (fingerprint, file_snapshot) = fingerprint_root_with_files(
        &canonical,
        matches!(request.language.as_str(), "cangjie" | "cj"),
        paths,
    )?;
    let decision = cache_decision(
        request.cache_intent,
        &request.previous_fingerprint,
        &fingerprint,
    );
    let incremental_plan =
        build_incremental_plan(request.previous_files.as_deref(), &file_snapshot, &decision);
    let generated_at_ms = request
        .generated_at_ms
        .unwrap_or_else(|| system_time_ms(SystemTime::now()));

    Ok(AnalysisSchedule {
        request: normalized,
        fingerprint,
        phases: phases_for_scope(request.scope),
        decision,
        incremental_plan,
        generated_at_ms,
        file_snapshot,
    })
}

pub fn fingerprint_root(root: impl AsRef<Path>) -> Result<AnalysisFingerprint, ScheduleError> {
    fingerprint_root_with_files(root.as_ref(), false, None).map(|(fingerprint, _)| fingerprint)
}

fn fingerprint_root_with_files(
    root: impl AsRef<Path>,
    cangjie: bool,
    paths: Option<&[PathBuf]>,
) -> Result<(AnalysisFingerprint, Vec<FileSnapshot>), ScheduleError> {
    let root = canonical_root(root.as_ref())?;
    let mut files = Vec::new();
    if let Some(paths) = paths {
        for path in paths {
            let rel = path
                .strip_prefix(&root)
                .ok()
                .and_then(Path::to_str)
                .filter(|_| path.canonicalize().is_ok_and(|p| p.starts_with(&root)))
                .ok_or_else(|| {
                    ScheduleError::Io(format!("unverified input: {}", path.display()))
                })?;
            let meta = fs::metadata(path).map_err(|e| ScheduleError::Io(e.to_string()))?;
            if !meta.is_file() {
                return Err(ScheduleError::Io(format!("not a file: {rel}")));
            }
            files.push(FileFact {
                rel_path: rel.to_string(),
                len: meta.len(),
                modified_ms: meta.modified().ok().map(system_time_ms).unwrap_or_default(),
            });
        }
    } else {
        collect_files(&root, &root, &mut files, cangjie)?;
    }
    files.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));

    let mut state = FNV_OFFSET;
    let mut extensions = BTreeSet::new();
    let mut total_bytes = 0u64;
    let mut latest_modified_ms = 0u64;

    let mut snapshot = Vec::with_capacity(files.len());
    for file in &files {
        let mut entry = FileSnapshot::from(file);
        // 仓颉整图命中会绕过文件事实层。必须先校验内容，避免同尺寸保时改写命中旧图。
        if cangjie
            && (entry.extension.as_deref() == Some("cj")
                || Path::new(&file.rel_path).ends_with("cjpm.toml"))
        {
            let mut digest = FNV_OFFSET;
            let bytes = fs::read(root.join(&file.rel_path))
                .map_err(|e| ScheduleError::Io(e.to_string()))?;
            hash_bytes(&mut digest, &bytes);
            entry.content_digest = Some(digest);
            hash_u64(&mut state, digest);
        }
        snapshot.push(entry);
        hash_bytes(&mut state, file.rel_path.as_bytes());
        hash_u64(&mut state, file.len);
        hash_u64(&mut state, file.modified_ms);
        total_bytes = total_bytes.saturating_add(file.len);
        latest_modified_ms = latest_modified_ms.max(file.modified_ms);
        if let Some(ext) = Path::new(&file.rel_path)
            .extension()
            .and_then(|s| s.to_str())
        {
            extensions.insert(ext.to_ascii_lowercase());
        }
    }

    Ok((
        AnalysisFingerprint {
            fingerprint: format!("{state:016x}"),
            tracked_file_count: files.len(),
            tracked_extensions: extensions.into_iter().collect(),
            total_bytes,
            latest_modified_ms,
        },
        snapshot,
    ))
}

fn cache_decision(
    intent: CacheIntent,
    previous: &Option<String>,
    fingerprint: &AnalysisFingerprint,
) -> CacheDecision {
    let (action, reason) = match intent {
        CacheIntent::FreshRequired => ("fresh", Some("cache-bypass")),
        CacheIntent::ReusePreferred => match previous {
            Some(prev) if prev == &fingerprint.fingerprint => ("reuse", Some("fingerprint-match")),
            Some(_) => ("fresh", Some("fingerprint-changed")),
            None => ("fresh", Some("no-previous-fingerprint")),
        },
    };
    CacheDecision {
        cache_intent: intent,
        action: action.to_string(),
        reason: reason.map(str::to_string),
        previous_fingerprint: previous.clone(),
    }
}

fn phases_for_scope(scope: AnalysisScope) -> Vec<AnalysisPhase> {
    let names: &[(&str, &[&str])] = match scope {
        AnalysisScope::Summary => &[
            ("discover", &["manifest", "source-tree"]),
            ("fingerprint", &["source-metadata"]),
            ("parse", &["source"]),
            ("symbols", &["ast"]),
            ("diagnostics", &["graph-facts"]),
        ],
        AnalysisScope::Quality => &[
            ("discover", &["manifest", "source-tree"]),
            ("fingerprint", &["source-metadata"]),
            ("parse", &["source"]),
            ("symbols", &["ast"]),
            ("imports", &["ast", "manifest"]),
            ("calls", &["ast", "symbols"]),
            ("diagnostics", &["graph-facts"]),
        ],
        AnalysisScope::Graph => &[
            ("discover", &["manifest", "source-tree"]),
            ("fingerprint", &["source-metadata"]),
            ("parse", &["source"]),
            ("symbols", &["ast"]),
            ("imports", &["ast", "manifest"]),
            ("calls", &["ast", "symbols"]),
            ("diagnostics", &["graph-facts"]),
            ("graph", &["nodes", "edges", "quality-metrics"]),
        ],
    };

    names
        .iter()
        .enumerate()
        .map(|(idx, (name, inputs))| AnalysisPhase {
            ordinal: idx as u8 + 1,
            name: (*name).to_string(),
            cacheable: *name != "diagnostics",
            input_kinds: inputs.iter().map(|s| (*s).to_string()).collect(),
        })
        .collect()
}

#[derive(Debug, Clone)]
struct FileFact {
    rel_path: String,
    len: u64,
    modified_ms: u64,
}

impl From<&FileFact> for FileSnapshot {
    fn from(file: &FileFact) -> Self {
        let extension = Path::new(&file.rel_path)
            .extension()
            .and_then(|s| s.to_str())
            .map(|s| s.to_ascii_lowercase());
        Self {
            path: file.rel_path.clone(),
            len: file.len,
            modified_ms: file.modified_ms,
            content_digest: None,
            extension,
        }
    }
}

const DIRTY_FILE_PREVIEW_LIMIT: usize = 20;

fn build_incremental_plan(
    previous: Option<&[FileSnapshot]>,
    current: &[FileSnapshot],
    decision: &CacheDecision,
) -> IncrementalPlan {
    let Some(previous) = previous else {
        return IncrementalPlan {
            available: false,
            plan_only: true,
            strategy: "fullAnalysis".to_string(),
            reason: if decision.previous_fingerprint.is_some() {
                "previous-file-snapshot-missing".to_string()
            } else {
                "no-previous-file-snapshot".to_string()
            },
            dirty_file_count: 0,
            omitted_dirty_file_count: 0,
            summary: DirtyFileSummary {
                added: 0,
                modified: 0,
                removed: 0,
            },
            dirty_files: Vec::new(),
            affected_phases: Vec::new(),
            partial_graph_eligible: false,
        };
    };

    let previous_by_path: BTreeMap<&str, &FileSnapshot> = previous
        .iter()
        .map(|file| (file.path.as_str(), file))
        .collect();
    let current_by_path: BTreeMap<&str, &FileSnapshot> = current
        .iter()
        .map(|file| (file.path.as_str(), file))
        .collect();

    let mut dirty_files = Vec::new();
    for (path, current_file) in &current_by_path {
        match previous_by_path.get(path) {
            Some(previous_file)
                if previous_file.len == current_file.len
                    && previous_file.modified_ms == current_file.modified_ms
                    && previous_file.content_digest == current_file.content_digest
                    && previous_file.extension == current_file.extension => {}
            Some(_) => dirty_files.push(build_dirty_file("modified", current_file)),
            None => dirty_files.push(build_dirty_file("added", current_file)),
        }
    }
    for (path, previous_file) in &previous_by_path {
        if !current_by_path.contains_key(path) {
            dirty_files.push(build_dirty_file("removed", previous_file));
        }
    }
    dirty_files.sort_by(|a, b| a.path.cmp(&b.path).then(a.status.cmp(&b.status)));

    let summary = DirtyFileSummary {
        added: dirty_files
            .iter()
            .filter(|file| file.status == "added")
            .count(),
        modified: dirty_files
            .iter()
            .filter(|file| file.status == "modified")
            .count(),
        removed: dirty_files
            .iter()
            .filter(|file| file.status == "removed")
            .count(),
    };
    let mut affected_phases = BTreeSet::new();
    for file in &dirty_files {
        affected_phases.extend(file.affected_phases.iter().cloned());
    }
    let affected_phases: Vec<String> = affected_phases.into_iter().collect();

    let dirty_file_count = dirty_files.len();
    let partial_graph_eligible = dirty_file_count > 0
        && dirty_files.iter().all(|file| {
            file.status == "modified" && is_source_extension(file.extension.as_deref())
        });
    let (strategy, reason) = if dirty_file_count == 0 {
        ("reuse", "no-dirty-files")
    } else if partial_graph_eligible {
        ("fileScopedCandidate", "source-only-dirty-files")
    } else {
        ("fullAnalysis", "non-source-or-structural-change")
    };
    let omitted_dirty_file_count = dirty_file_count.saturating_sub(DIRTY_FILE_PREVIEW_LIMIT);
    dirty_files.truncate(DIRTY_FILE_PREVIEW_LIMIT);

    IncrementalPlan {
        available: true,
        plan_only: true,
        strategy: strategy.to_string(),
        reason: reason.to_string(),
        dirty_file_count,
        omitted_dirty_file_count,
        summary,
        dirty_files,
        affected_phases,
        partial_graph_eligible,
    }
}

fn build_dirty_file(status: &str, file: &FileSnapshot) -> DirtyFile {
    let affected_phases =
        affected_phases_for(file.path.as_str(), file.extension.as_deref(), status);
    DirtyFile {
        path: file.path.clone(),
        status: status.to_string(),
        extension: file.extension.clone(),
        reason: dirty_reason(status, file.path.as_str(), file.extension.as_deref()).to_string(),
        affected_phases,
    }
}

fn affected_phases_for(path: &str, extension: Option<&str>, status: &str) -> Vec<String> {
    let phases = if status == "removed" {
        &[
            "discover",
            "fingerprint",
            "parse",
            "symbols",
            "imports",
            "calls",
            "diagnostics",
            "graph",
        ][..]
    } else if is_source_extension(extension) {
        &[
            "fingerprint",
            "parse",
            "symbols",
            "imports",
            "calls",
            "diagnostics",
            "graph",
        ][..]
    } else if is_manifest_or_config(path, extension) {
        &[
            "discover",
            "fingerprint",
            "imports",
            "calls",
            "diagnostics",
            "graph",
        ][..]
    } else if matches!(extension, Some("md" | "mdx" | "rst")) {
        &["fingerprint", "diagnostics"][..]
    } else {
        &["fingerprint", "diagnostics", "graph"][..]
    };
    phases.iter().map(|phase| (*phase).to_string()).collect()
}

fn dirty_reason(status: &str, path: &str, extension: Option<&str>) -> &'static str {
    if status == "removed" {
        "tracked-file-removed"
    } else if is_source_extension(extension) {
        "source-file-metadata-changed"
    } else if is_manifest_or_config(path, extension) {
        "manifest-or-config-metadata-changed"
    } else if matches!(extension, Some("md" | "mdx" | "rst")) {
        "documentation-metadata-changed"
    } else {
        "tracked-file-metadata-changed"
    }
}

fn is_source_extension(extension: Option<&str>) -> bool {
    matches!(
        extension,
        Some(
            "rs" | "cj"
                | "ets"
                | "ts"
                | "tsx"
                | "js"
                | "jsx"
                | "c"
                | "h"
                | "cpp"
                | "hpp"
                | "py"
                | "sh"
                // Objective-C（Review5 R6）：共享调度器的 .m/.mm 源文件分类。
                | "m"
                | "mm"
        )
    )
}

fn is_manifest_or_config(path: &str, extension: Option<&str>) -> bool {
    let basename = Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(path);
    matches!(
        basename,
        "Cargo.toml"
            | "Cargo.lock"
            | "cjpm.toml"
            | "oh-package.json5"
            | "tsconfig.json"
            | "package.json"
            | "compile_commands.json"
            | "pyproject.toml"
            | "setup.py"
            | "requirements.txt"
    ) || matches!(extension, Some("yaml" | "yml" | "toml" | "json" | "json5"))
        || path.contains("/config/")
}

fn canonical_root(root: &Path) -> Result<PathBuf, ScheduleError> {
    if !root.exists() {
        return Err(ScheduleError::RootNotFound(root.to_path_buf()));
    }
    root.canonicalize()
        .map_err(|e| ScheduleError::Io(format!("cannot canonicalize {}: {e}", root.display())))
}

fn collect_files(
    root: &Path,
    dir: &Path,
    out: &mut Vec<FileFact>,
    cangjie: bool,
) -> Result<(), ScheduleError> {
    let entries = fs::read_dir(dir)
        .map_err(|e| ScheduleError::Io(format!("cannot read {}: {e}", dir.display())))?;
    for entry in entries {
        let entry =
            entry.map_err(|e| ScheduleError::Io(format!("cannot read directory entry: {e}")))?;
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        // 仓颉允许源码包使用 build、out 等目录名，不能套用其他语言的跳过规则。
        let skip = if cangjie {
            name.starts_with('.') || name == "target"
        } else {
            should_skip_name(&name)
        };
        if skip {
            continue;
        }
        let metadata = entry
            .metadata()
            .map_err(|e| ScheduleError::Io(format!("cannot stat {}: {e}", path.display())))?;
        if metadata.is_dir() {
            collect_files(root, &path, out, cangjie)?;
        } else if metadata.is_file() {
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            out.push(FileFact {
                rel_path: rel,
                len: metadata.len(),
                modified_ms: metadata
                    .modified()
                    .ok()
                    .map(system_time_ms)
                    .unwrap_or_default(),
            });
        }
    }
    Ok(())
}

fn should_skip_name(name: &str) -> bool {
    name.starts_with('.')
        || matches!(
            name,
            "target"
                | "dist"
                | "build"
                | "out"
                | ".output"
                | "coverage"
                | ".cache"
                | "node_modules"
                | "__pycache__"
                | ".pytest_cache"
                | ".mypy_cache"
                | ".ruff_cache"
        )
}

fn system_time_ms(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

const FNV_OFFSET: u64 = 0xcbf29ce484222325;
const FNV_PRIME: u64 = 0x00000100000001b3;

fn hash_bytes(state: &mut u64, bytes: &[u8]) {
    for byte in bytes {
        *state ^= u64::from(*byte);
        *state = state.wrapping_mul(FNV_PRIME);
    }
}

fn hash_u64(state: &mut u64, value: u64) {
    hash_bytes(state, &value.to_le_bytes());
}
