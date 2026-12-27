use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::io;
use std::path::{Component, Path, PathBuf};

use crate::manifest::{
    load_cjpm_manifest, path_dependencies, resolve_workspace_manifest, CangjieManifest,
    CangjieManifestError, WorkspaceManifest,
};

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

/// 包在项目模型中的来源，供调用方区分默认索引范围与显式引入范围。
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "camelCase")]
pub enum CangjiePackageOrigin {
    #[default]
    Root,
    WorkspaceMember,
    PathDependency,
    Consumer,
}

/// Minimal Cangjie project model.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CangjieProject {
    /// Absolute path to the project root (directory containing cjpm.toml).
    pub root: PathBuf,
    /// Parsed root cjpm.toml manifest.
    pub manifest: CangjieManifest,
    /// All packages in the project (workspace members, path deps, or single root package).
    pub packages: Vec<CangjiePackageInfo>,
    /// All Cangjie source files (.cj) discovered under src-dirs.
    pub source_files: Vec<PathBuf>,
    /// 包括只声明 workspace 的依赖根清单。
    #[serde(default)]
    pub manifest_files: Vec<PathBuf>,
    /// 默认索引范围之外、但位于项目根目录附近的 consumer 子项目（examples/templates/probe）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unindexed_consumers: Vec<CangjieUnindexedConsumer>,
    /// 本次显式启用的 consumer scope 目录名（默认空）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub consumer_scopes: Vec<String>,
    /// 项目模型构建与 consumer 扫描阶段记录的发现错误（读取失败、manifest 解析失败等）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub discovery_errors: Vec<CjDiscoveryError>,
}

/// Metadata for a single package within a Cangjie project.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CangjiePackageInfo {
    /// Package name from [package].name.
    pub name: String,
    /// Module directory relative to project root (empty string for root package).
    pub module_dir: String,
    /// Source directory relative to module_dir.
    pub src_dir: String,
    /// Package version.
    pub version: Option<String>,
    /// cjc-version constraint.
    pub cjc_version: Option<String>,
    /// output-type.
    pub output_type: Option<String>,
    /// 包的来源（root / workspace member / local path dependency / opt-in consumer）。
    #[serde(default)]
    pub origin: CangjiePackageOrigin,
}

/// 附近未被默认索引的 consumer 子项目描述。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CangjieUnindexedConsumer {
    /// 相对项目根的 consumer 目录（例如 `examples`）。
    pub path: String,
    /// 顶层 consumer 目录自身的 cjpm.toml（存在时）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest_path: Option<String>,
    /// 是否在 consumer 目录下发现任意 cjpm.toml。
    #[serde(default)]
    pub has_manifest: bool,
    /// consumer 目录下发现的 `.cj` 文件总数（跳过默认排除目录）。
    #[serde(default)]
    pub source_file_count: usize,
    /// consumer 目录下发现的 cjpm.toml 总数（包含嵌套子项目）。
    #[serde(default)]
    pub nested_manifest_count: usize,
}

/// 项目模型构建选项；默认不索引 examples/templates/probe。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CangjieProjectOptions {
    /// 显式启用的 consumer scope，例如 `["examples", "probe"]` 或 `["all"]`。
    #[serde(default)]
    pub consumer_scopes: Vec<String>,
}

/// 环境变量：逗号分隔的 consumer scope（`examples,templates,probe` 或 `all`）。
pub const CONSUMER_SCOPES_ENV: &str = "CODELATTICE_CJ_CONSUMER_SCOPES";

/// 默认识别的 consumer 子项目目录名。
pub const CONSUMER_SCOPE_DIRS: &[&str] = &["examples", "templates", "probe"];

/// 递归源码发现默认排除的目录名（`platforms/*/snapshot`、`platforms/*/evidence` 也由名称规则覆盖）。
pub const DEFAULT_EXCLUDED_DIRS: &[&str] = &[
    "evidence",
    "artifacts",
    "snapshot",
    "target",
    "node_modules",
    ".git",
];

impl CangjieProjectOptions {
    /// 固定顺序展开 all，忽略重复和不支持的选项，使缓存身份与选择规则一致。
    pub fn normalized_scopes(&self) -> Vec<&'static str> {
        CONSUMER_SCOPE_DIRS
            .iter()
            .copied()
            .filter(|name| scope_selected(self, name))
            .collect()
    }

    /// 从环境变量读取 consumer scope 选择；未设置时保持默认（不索引 consumer）。
    pub fn from_env() -> Self {
        let scopes = match std::env::var(CONSUMER_SCOPES_ENV) {
            Ok(raw) => raw
                .split(',')
                .map(str::trim)
                .filter(|scope| !scope.is_empty())
                .map(str::to_string)
                .collect(),
            Err(_) => Vec::new(),
        };
        Self {
            consumer_scopes: scopes,
        }
    }

    pub fn with_consumer_scopes<I, S>(scopes: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            consumer_scopes: scopes
                .into_iter()
                .map(Into::into)
                .map(|scope: String| scope.trim().to_string())
                .filter(|scope| !scope.is_empty())
                .collect(),
        }
    }
}

// ---------------------------------------------------------------------------
// Project root detection
// ---------------------------------------------------------------------------

/// Walk up from `start` until a `cjpm.toml` is found.
///
/// Returns the directory containing cjpm.toml, or `None` if not found
/// before reaching the filesystem root.
pub fn find_project_root(start: &Path) -> Option<PathBuf> {
    let mut current = if start.is_dir() {
        start.to_path_buf()
    } else {
        start.parent()?.to_path_buf()
    };

    loop {
        if current.join("cjpm.toml").is_file() {
            return Some(current);
        }
        if !current.pop() {
            return None;
        }
    }
}

// ---------------------------------------------------------------------------
// Source file discovery
// ---------------------------------------------------------------------------

/// Cangjie source file extension.
const CJ_EXTENSION: &str = "cj";

/// 测试专用故障注入环境变量：值为 `:` 分隔的路径子串。
///
/// 生产环境不会设置。root/特权环境对 chmod 000 目录仍可 read_dir，该 hook
/// 让"不可读目录必须报错"的测试不依赖进程权限。
pub const TEST_FAIL_READ_DIR_ENV: &str = "CODELATTICE_TEST_FAIL_READ_DIR";

/// 单条发现错误：出错路径 + 带类别前缀的原因。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CjDiscoveryError {
    pub path: String,
    pub reason: String,
}

/// 带错误回报的源文件发现结果。
///
/// `errors` 非空表示扫描不完整；调用方不得据此给出完整范围的结论。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CjDiscovery {
    pub files: Vec<PathBuf>,
    pub errors: Vec<CjDiscoveryError>,
}

/// 读取测试注入模式；环境变量未设置时返回空，hook 完全不生效。
fn test_fail_read_dir_patterns() -> Vec<String> {
    match std::env::var(TEST_FAIL_READ_DIR_ENV) {
        Ok(raw) => raw
            .split(':')
            .map(str::trim)
            .filter(|pattern| !pattern.is_empty())
            .map(str::to_string)
            .collect(),
        Err(_) => Vec::new(),
    }
}

/// 命中测试注入模式时返回合成的权限错误。
fn injected_read_dir_error(dir: &Path, patterns: &[String]) -> Option<io::Error> {
    let dir = dir.to_string_lossy();
    patterns
        .iter()
        .find(|pattern| dir.contains(pattern.as_str()))
        .map(|pattern| {
            io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("EACCES: injected test failure (matched {pattern:?})"),
            )
        })
}

fn excluded_dir_name(name: &str) -> bool {
    name.starts_with('.')
        || matches!(name, ".cache" | ".generated")
        || DEFAULT_EXCLUDED_DIRS.contains(&name)
}

/// 递归发现 `.cj` 文件，并回报所有文件系统错误。
///
/// 与 [`list_source_files`] 的差别：`read_dir` 失败与 DirEntry 级失败都会
/// 记入 `errors` 后继续扫描兄弟目录，不再把"部分可读"伪装成"扫描完整"。
/// hidden / target / .cache / .generated / evidence / artifacts / snapshot /
/// node_modules 的跳过规则在递归子目录时生效（显式指定的扫描根仍会被扫描）。
pub fn discover_source_files(dir: &Path) -> CjDiscovery {
    discover_source_files_with_skips(dir, &HashSet::new())
}

/// 递归发现 `.cj` 文件，同时跳过 `skip_dirs` 中列出的目录（用于项目级 consumer 边界）。
fn discover_source_files_with_skips(dir: &Path, skip_dirs: &HashSet<PathBuf>) -> CjDiscovery {
    let patterns = test_fail_read_dir_patterns(); // 测试 hook：仅环境变量存在时非空
    let mut discovery = CjDiscovery::default();
    // 扫描根只在入口 canonicalize 一次；非符号链接子项直接继承 canonical 父路径，
    // 只有符号链接或入口未规范化时才继续做 realpath。
    let canonical_root = dir.canonicalize();
    let dir_canonical = canonical_root.is_ok();
    let root = canonical_root.unwrap_or_else(|_| dir.to_path_buf());
    collect_cj_files(
        &root,
        &root,
        dir_canonical,
        &mut discovery,
        &patterns,
        skip_dirs,
        &mut HashSet::new(),
    );
    discovery
}

/// 项目根下的 consumer 根目录（`examples/`、`templates/`、`probe/`）。
///
/// 默认与 opt-in 模式下，根包 `src-dir = "."` 的递归扫描都必须跳过这些目录：
/// 默认模式排除未索引 consumer；opt-in 模式由 consumer 包条目自己索引，避免
/// 根包先占文件造成归属与范围不一致。
fn consumer_root_dirs(root: &Path) -> HashSet<PathBuf> {
    let base = canonical_key(root);
    CONSUMER_SCOPE_DIRS
        .iter()
        .map(|name| base.join(name))
        .collect()
}

/// 把 `path` 表达为相对 `root` 的规范化路径（`/` 分隔；外部依赖可含 `..`）。
pub fn relative_path(root: &Path, path: &Path) -> String {
    if let Ok(rel) = path.strip_prefix(root) {
        return rel.to_string_lossy().replace('\\', "/");
    }
    let root_canon = canonical_key(root);
    let path_canon = canonical_key(path);
    if let Ok(rel) = path_canon.strip_prefix(&root_canon) {
        return rel.to_string_lossy().replace('\\', "/");
    }
    let root_components: Vec<Component> = root_canon.components().collect();
    let path_components: Vec<Component> = path_canon.components().collect();
    let mut common = 0usize;
    while common < root_components.len()
        && common < path_components.len()
        && root_components[common] == path_components[common]
    {
        common += 1;
    }
    let mut out = PathBuf::new();
    for _ in common..root_components.len() {
        out.push("..");
    }
    for component in &path_components[common..] {
        out.push(component.as_os_str());
    }
    out.to_string_lossy().replace('\\', "/")
}

/// 解析包的实际源码目录：模块目录与源码目录均做规范化（覆盖 `../addon`、`src-dir="."`）。
pub(crate) fn package_src_dir(root: &Path, package: &CangjiePackageInfo) -> PathBuf {
    let base = if Path::new(&package.module_dir).is_absolute() {
        PathBuf::from(&package.module_dir)
    } else {
        root.join(&package.module_dir)
    };
    let base = base.canonicalize().unwrap_or(base);
    let src = if Path::new(&package.src_dir).is_absolute() {
        PathBuf::from(&package.src_dir)
    } else {
        base.join(&package.src_dir)
    };
    src.canonicalize().unwrap_or(src)
}

/// 返回项目建模时按各包 src-dir 发现的源码和错误。
///
/// 目录口径与 [`build_project_model`] 一致（`module_dir` + `src_dir`），
/// 包含 workspace member、本地 path dependency 与显式启用的 consumer scope；
/// 供分析报告把发现阶段错误并入 failedFiles。
pub fn discover_project_source_files(project: &CangjieProject) -> CjDiscovery {
    // 复用建模时筛选的快照，避免合成包重新扫描并越过嵌套清单的 src-dir。
    CjDiscovery {
        files: project.source_files.clone(),
        errors: project.discovery_errors.clone(),
    }
}

fn push_discovery_error(errors: &mut Vec<CjDiscoveryError>, error: CjDiscoveryError) {
    if !errors
        .iter()
        .any(|existing| existing.path == error.path && existing.reason == error.reason)
    {
        errors.push(error);
    }
}

/// 递归列出所有 `.cj` 文件（兼容旧 API）。
///
/// 等价于 [`discover_source_files`] 的 `files`，错误被忽略；新代码应使用
/// `discover_source_files` 以拿到不完整的证据。
pub fn list_source_files(dir: &Path) -> Result<Vec<PathBuf>, io::Error> {
    Ok(discover_source_files(dir).files)
}

// 两种遍历共用真实路径边界。链接不能离开扫描根，也不能跳进被排除目录的后代。
fn scanned_path(root: &Path, path: &Path) -> Option<PathBuf> {
    let real = path.canonicalize().ok()?;
    let relative = real.strip_prefix(root).ok()?;
    if relative
        .iter()
        .any(|part| excluded_dir_name(&part.to_string_lossy()))
    {
        return None;
    }
    Some(real)
}

/// 解析 DirEntry 的真实路径与是否为目录；返回 Some 时第一个元素必为 canonical 路径。
///
/// 热路径优化：`dir_canonical` 为真（父目录已是 canonical 且在扫描根内）且 entry 非符号链接时，
/// `dir.join(entry.file_name())` 本身就是 canonical 真实路径，且相对根的路径段均已通过排除检查，
/// 无需再调 canonicalize()；`DirEntry::file_type()` 在 macOS/Linux 走 d_type，通常零额外 stat。
/// 但必须补一次 `fs::metadata(&joined)`（stat）与 `canonicalize()` 的失败跳过语义对齐：
/// 可列（`r`）但缺 search（`+x`）权限的目录仍能被 `read_dir` 列出条目且 `d_type` 可用，而绝对路径超长时
/// 深层目录项同样会出现在 `read_dir` 结果里；这两类路径在 `canonicalize()` 下分别因 `EACCES`、`ENAMETOOLONG`
/// 失败跳过，若直接拼接会把不可达文件误收进扫描结果并改变 `analysis.complete` 与 source 节点数。
/// 单次 stat 仍避免 canonicalize 逐祖先目录解析的 O(depth) 系统调用；符号链接、`file_type()` 失败或
/// 父目录未规范化时才回退 `scanned_path` 做 `canonicalize()`，保持链接环（ELOOP）、断链、根外逃逸与
/// 链接指向排除目录的拒绝行为完全一致。
fn scanned_child(
    root: &Path,
    dir: &Path,
    path: &Path,
    entry: &std::fs::DirEntry,
    dir_canonical: bool,
) -> Option<(PathBuf, bool)> {
    if dir_canonical {
        if let Ok(file_type) = entry.file_type() {
            if !file_type.is_symlink() {
                let joined = dir.join(entry.file_name());
                if std::fs::metadata(&joined).is_err() {
                    return None;
                }
                return Some((joined, file_type.is_dir()));
            }
        }
    }
    let real = scanned_path(root, path)?;
    let is_dir = real.is_dir();
    Some((real, is_dir))
}

fn collect_cj_files(
    root: &Path,
    dir: &Path,
    dir_canonical: bool,
    discovery: &mut CjDiscovery,
    injected: &[String],
    skip_dirs: &HashSet<PathBuf>,
    visited: &mut HashSet<PathBuf>,
) {
    // dir 在递归调用中恒为 canonical；入口未规范化时 canonical_key(dir) 原本也回退为 dir 本身。
    if !visited.insert(dir.to_path_buf()) {
        return;
    }
    // 测试 hook 先于真实 read_dir：特权环境下真实读取不会失败，靠注入复现。
    if let Some(error) = injected_read_dir_error(dir, injected) {
        discovery.errors.push(CjDiscoveryError {
            path: dir.display().to_string(),
            reason: format!("read-dir-error: {error}"),
        });
        return;
    }

    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) => {
            // 不可读目录必须留证据：静默跳过会把缺文件误报为完整分析。
            discovery.errors.push(CjDiscoveryError {
                path: dir.display().to_string(),
                reason: format!("read-dir-error: {error}"),
            });
            return;
        }
    };

    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                // 旧实现用 flatten() 丢弃条目级错误；这里保留为证据后继续。
                discovery.errors.push(CjDiscoveryError {
                    path: dir.display().to_string(),
                    reason: format!("dir-entry-error: {error}"),
                });
                continue;
            }
        };
        let path = entry.path();
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy())
            .unwrap_or_default();

        if excluded_dir_name(&file_name) {
            continue;
        }

        let Some((path, is_dir)) = scanned_child(root, dir, &path, &entry, dir_canonical) else {
            continue;
        };
        // 检查真实路径，防止链接直接指向 consumer 的子目录或单个文件。
        if skip_dirs
            .iter()
            .any(|skip| path.starts_with(skip) && !dir.starts_with(skip))
        {
            continue;
        }
        if is_dir {
            collect_cj_files(root, &path, true, discovery, injected, skip_dirs, visited);
        } else if path.extension().map(|e| e == CJ_EXTENSION).unwrap_or(false) {
            discovery.files.push(path);
        }
    }
}

// ---------------------------------------------------------------------------
// Project model builder
// ---------------------------------------------------------------------------

fn canonical_key(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

/// 计算 `dir` 相对 `root` 的模块目录；不在 root 下时用 `..` 保留可 join 的相对路径。
fn relative_module_dir(root: &Path, dir: &Path) -> String {
    relative_path(root, dir)
}

#[allow(clippy::too_many_arguments)]
fn push_package(
    packages: &mut Vec<CangjiePackageInfo>,
    source_files: &mut Vec<PathBuf>,
    seen_files: &mut HashSet<PathBuf>,
    errors: &mut Vec<CjDiscoveryError>,
    package_base: &Path,
    name: String,
    module_dir: String,
    src_dir: String,
    version: Option<String>,
    cjc_version: Option<String>,
    output_type: Option<String>,
    origin: CangjiePackageOrigin,
    skip_dirs: &HashSet<PathBuf>,
) {
    let base = package_base.to_path_buf();
    let src_path = if Path::new(&src_dir).is_absolute() {
        PathBuf::from(&src_dir)
    } else {
        base.join(&src_dir)
    };
    let src_path = src_path.canonicalize().unwrap_or(src_path);
    let discovery = discover_source_files_with_skips(&src_path, skip_dirs);
    for file in discovery.files {
        // discovery.files 已由 collect_cj_files 保证为 canonical 路径，无需逐文件再次 realpath。
        if seen_files.insert(file.clone()) {
            source_files.push(file);
        }
    }
    packages.push(CangjiePackageInfo {
        name,
        module_dir,
        src_dir,
        version,
        cjc_version,
        output_type,
        origin,
    });
    for error in discovery.errors {
        push_discovery_error(errors, error);
    }
}

struct ConsumerScan {
    manifests: Vec<PathBuf>,
    cj_count: usize,
    errors: Vec<CjDiscoveryError>,
}

/// 递归扫描 consumer scope 根目录。
///
/// 不再使用固定深度上限；使用 canonical visited 防止符号链接环，读取失败与条目
/// 级错误全部记入 `errors`，不允许静默截断。
fn scan_consumer_scope(
    root: &Path,
    dir: &Path,
    dir_canonical: bool,
    out: &mut ConsumerScan,
    visited: &mut HashSet<PathBuf>,
) {
    // dir 在递归调用中恒为 canonical，visited 键与 canonical_key(dir) 一致。
    if !visited.insert(dir.to_path_buf()) {
        return;
    }
    let patterns = test_fail_read_dir_patterns();
    if let Some(error) = injected_read_dir_error(dir, &patterns) {
        out.errors.push(CjDiscoveryError {
            path: dir.display().to_string(),
            reason: format!("read-dir-error: {error}"),
        });
        return;
    }
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) => {
            out.errors.push(CjDiscoveryError {
                path: dir.display().to_string(),
                reason: format!("read-dir-error: {error}"),
            });
            return;
        }
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                out.errors.push(CjDiscoveryError {
                    path: dir.display().to_string(),
                    reason: format!("dir-entry-error: {error}"),
                });
                continue;
            }
        };
        let path = entry.path();
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if excluded_dir_name(&file_name) {
            continue;
        }
        let Some((path, is_dir)) = scanned_child(root, dir, &path, &entry, dir_canonical) else {
            continue;
        };
        if is_dir {
            scan_consumer_scope(root, &path, true, out, visited);
        } else if file_name == "cjpm.toml" {
            out.manifests.push(path);
        } else if path.extension().map(|e| e == CJ_EXTENSION).unwrap_or(false) {
            out.cj_count += 1;
        }
    }
}

fn scope_selected(options: &CangjieProjectOptions, name: &str) -> bool {
    options.consumer_scopes.iter().any(|scope| {
        scope.trim().eq_ignore_ascii_case("all") || scope.trim().eq_ignore_ascii_case(name)
    })
}

/// Build a minimal `CangjieProject` from a workspace manifest.
///
/// 默认包含 root package、workspace members 与递归本地 path dependencies；
/// examples/templates/probe 只记录到 `unindexed_consumers`，除非通过
/// `CODELATTICE_CJ_CONSUMER_SCOPES` 或 [`build_project_model_with_options`] 显式启用。
pub fn build_project_model(root: &Path) -> Result<CangjieProject, CangjieManifestError> {
    build_project_model_with_options(root, &CangjieProjectOptions::from_env())
}

/// 显式启用指定 consumer scope 的项目模型构建入口。
pub fn build_project_model_with_consumer_scopes(
    root: &Path,
    scopes: &[&str],
) -> Result<CangjieProject, CangjieManifestError> {
    let scopes: Vec<&str> = scopes.iter().map(|scope| *scope).collect();
    build_project_model_with_options(root, &CangjieProjectOptions::with_consumer_scopes(scopes))
}

pub fn build_project_model_with_options(
    root: &Path,
    options: &CangjieProjectOptions,
) -> Result<CangjieProject, CangjieManifestError> {
    // 统一根路径身份：符号链接根解析到实际目录，模块目录/图路径均从同一规范根计算。
    let root = canonical_key(root);
    let ws: WorkspaceManifest = resolve_workspace_manifest(&root)?;
    let skip_dirs = consumer_root_dirs(&root);

    let mut packages = Vec::new();
    let mut source_files = Vec::new();
    let mut seen_files: HashSet<PathBuf> = HashSet::new();
    let mut visited_dirs: HashSet<PathBuf> = HashSet::new();
    let mut discovery_errors: Vec<CjDiscoveryError> = Vec::new();
    visited_dirs.insert(root.clone());
    let mut pending: Vec<(PathBuf, CangjieManifest)> = vec![(root.clone(), ws.root.clone())];

    // Root package
    if let Some(ref pkg) = ws.root.package {
        if let Some(ref name) = pkg.name {
            if !name.is_empty() {
                push_package(
                    &mut packages,
                    &mut source_files,
                    &mut seen_files,
                    &mut discovery_errors,
                    &root,
                    name.clone(),
                    String::new(),
                    pkg.src_dir.clone(),
                    pkg.version.clone(),
                    pkg.cjc_version.clone(),
                    pkg.output_type.clone(),
                    CangjiePackageOrigin::Root,
                    &skip_dirs,
                );
            }
        }
    }

    // Workspace members + 待处理的 manifest 依赖队列
    for (member_dir, member_manifest) in &ws.members {
        let member_abs = canonical_key(&root.join(member_dir));
        if !visited_dirs.insert(member_abs.clone()) {
            continue;
        }
        if let Some(ref pkg) = member_manifest.package {
            if let Some(ref name) = pkg.name {
                if !name.is_empty() {
                    let module_dir = relative_module_dir(&root, &member_abs);
                    push_package(
                        &mut packages,
                        &mut source_files,
                        &mut seen_files,
                        &mut discovery_errors,
                        &member_abs,
                        name.clone(),
                        module_dir,
                        pkg.src_dir.clone(),
                        pkg.version.clone(),
                        pkg.cjc_version.clone(),
                        pkg.output_type.clone(),
                        CangjiePackageOrigin::WorkspaceMember,
                        &skip_dirs,
                    );
                }
            }
        }
        pending.push((member_abs, member_manifest.clone()));
    }

    // 检测 consumer scopes：默认只登记不索引；显式选择时才加入 packages，并把
    // 选中的 consumer manifest 放入同一个递归依赖队列，闭包其本地 path 依赖。
    let mut unindexed_consumers = Vec::new();
    let mut indexed_scopes = Vec::new();
    for scope_name in CONSUMER_SCOPE_DIRS {
        let scope_dir = canonical_key(&root.join(scope_name));
        if scope_dir != root.join(scope_name) || !scope_dir.is_dir() {
            continue;
        }
        let mut scan = ConsumerScan {
            manifests: Vec::new(),
            cj_count: 0,
            errors: Vec::new(),
        };
        let mut scan_visited: HashSet<PathBuf> = HashSet::new();
        let scope_dir_canonical = scope_dir.canonicalize().is_ok();
        scan_consumer_scope(
            &scope_dir,
            &scope_dir,
            scope_dir_canonical,
            &mut scan,
            &mut scan_visited,
        );
        scan.manifests.sort();
        scan.manifests.dedup();
        for error in scan.errors {
            push_discovery_error(&mut discovery_errors, error);
        }
        if scan.manifests.is_empty() && scan.cj_count == 0 {
            continue;
        }
        if scope_selected(options, scope_name) {
            indexed_scopes.push((*scope_name).to_string());
            let mut manifest_dirs: Vec<PathBuf> = Vec::new();
            for manifest_path in &scan.manifests {
                let Some(manifest_dir) = manifest_path.parent() else {
                    continue;
                };
                // scan.manifests 中的路径均已是 canonical，其父目录自然也是 canonical。
                let manifest_dir = manifest_dir.to_path_buf();
                manifest_dirs.push(manifest_dir.clone());
                let manifest = match load_cjpm_manifest(manifest_path) {
                    Ok(manifest) => manifest,
                    Err(error) => {
                        push_discovery_error(
                            &mut discovery_errors,
                            CjDiscoveryError {
                                path: manifest_path.display().to_string(),
                                reason: format!("manifest-error: {error}"),
                            },
                        );
                        continue;
                    }
                };
                let is_new = visited_dirs.insert(manifest_dir.clone());
                if is_new {
                    if let Some(ref pkg) = manifest.package {
                        if let Some(ref name) = pkg.name {
                            if !name.is_empty() {
                                let module_dir = relative_module_dir(&root, &manifest_dir);
                                push_package(
                                    &mut packages,
                                    &mut source_files,
                                    &mut seen_files,
                                    &mut discovery_errors,
                                    &manifest_dir,
                                    name.clone(),
                                    module_dir,
                                    pkg.src_dir.clone(),
                                    pkg.version.clone(),
                                    pkg.cjc_version.clone(),
                                    pkg.output_type.clone(),
                                    CangjiePackageOrigin::Consumer,
                                    &skip_dirs,
                                );
                            }
                        }
                    }
                }
                pending.push((manifest_dir, manifest));
            }
            // consumer scope 下无 cjpm.toml 覆盖的散落 `.cj` 文件按 scope 根作为合成包纳入。
            let scope_discovery = discover_source_files_with_skips(&scope_dir, &skip_dirs);
            for error in &scope_discovery.errors {
                push_discovery_error(&mut discovery_errors, error.clone());
            }
            let loose: Vec<&PathBuf> = scope_discovery
                .files
                .iter()
                .filter(|file| {
                    // scope_discovery.files 已是 canonical 路径，直接做前缀判断即可。
                    !manifest_dirs
                        .iter()
                        .any(|manifest_dir| file.starts_with(manifest_dir))
                })
                .collect();
            if !loose.is_empty() {
                let name = scope_dir
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "consumer".to_string());
                let module_dir = relative_module_dir(&root, &scope_dir);
                if visited_dirs.insert(scope_dir.clone()) {
                    for file in loose {
                        if seen_files.insert(file.clone()) {
                            source_files.push(file.clone());
                        }
                    }
                    packages.push(CangjiePackageInfo {
                        name,
                        module_dir,
                        src_dir: ".".into(),
                        version: None,
                        cjc_version: None,
                        output_type: None,
                        origin: CangjiePackageOrigin::Consumer,
                    });
                }
            }
        } else {
            let direct_manifest = scan
                .manifests
                .iter()
                .find(|path| path.parent() == Some(scope_dir.as_path()))
                .or_else(|| scan.manifests.first())
                .map(|path| {
                    path.strip_prefix(&root)
                        .unwrap_or(path)
                        .to_string_lossy()
                        .replace('\\', "/")
                });
            unindexed_consumers.push(CangjieUnindexedConsumer {
                path: (*scope_name).to_string(),
                manifest_path: direct_manifest,
                has_manifest: !scan.manifests.is_empty(),
                source_file_count: scan.cj_count,
                nested_manifest_count: scan.manifests.len(),
            });
        }
    }

    // 递归本地 path dependency 闭包（canonical visited 防止循环与重复包）；
    // workspace member、显式 consumer 与 path dependency 共用同一队列。
    let mut processed_manifests: HashSet<PathBuf> = HashSet::new();
    while let Some((manifest_dir, manifest)) = pending.pop() {
        // pending 入队项（root、member_abs、manifest_dir、dep_dir）均已是 canonical 路径。
        if !processed_manifests.insert(manifest_dir.clone()) {
            continue;
        }
        if let Some(workspace) = &manifest.workspace {
            for member in crate::manifest::active_members(workspace) {
                let path = manifest_dir.join(member).join("cjpm.toml");
                // 活动成员必须有可用的包声明，文件存在本身不能证明已纳入模型。
                let usable = load_cjpm_manifest(&path)
                    .ok()
                    .and_then(|m| m.package)
                    .is_some();
                if !usable && !discovery_errors.iter().any(|e| Path::new(&e.path) == path) {
                    push_discovery_error(
                        &mut discovery_errors,
                        CjDiscoveryError {
                            path: path.display().to_string(),
                            reason: "manifest-error: active workspace member unavailable".into(),
                        },
                    );
                }
            }
        }
        for (dep_name, dep_dir) in path_dependencies(&manifest, &manifest_dir) {
            let dep_dir = canonical_key(&dep_dir);
            if !visited_dirs.insert(dep_dir.clone()) {
                continue;
            }
            let manifest_path = dep_dir.join("cjpm.toml");
            if manifest_path.is_file() {
                match load_cjpm_manifest(&manifest_path) {
                    Ok(dep_manifest) => {
                        let mut added = false;
                        if let Some(ref pkg) = dep_manifest.package {
                            if let Some(ref name) = pkg.name {
                                if !name.is_empty() {
                                    let module_dir = relative_module_dir(&root, &dep_dir);
                                    push_package(
                                        &mut packages,
                                        &mut source_files,
                                        &mut seen_files,
                                        &mut discovery_errors,
                                        &dep_dir,
                                        name.clone(),
                                        module_dir,
                                        pkg.src_dir.clone(),
                                        pkg.version.clone(),
                                        pkg.cjc_version.clone(),
                                        pkg.output_type.clone(),
                                        CangjiePackageOrigin::PathDependency,
                                        &skip_dirs,
                                    );
                                    added = true;
                                }
                            }
                        }
                        if !added {
                            if let Some(ref dep_ws) = dep_manifest.workspace {
                                let mut any_member = false;
                                for member in crate::manifest::active_members(dep_ws) {
                                    let member_abs = canonical_key(&dep_dir.join(member));
                                    if !visited_dirs.insert(member_abs.clone()) {
                                        continue;
                                    }
                                    let member_manifest_path = member_abs.join("cjpm.toml");
                                    match load_cjpm_manifest(&member_manifest_path) {
                                        Ok(member_manifest) => {
                                            if let Some(ref pkg) = member_manifest.package {
                                                if let Some(ref name) = pkg.name {
                                                    if !name.is_empty() {
                                                        let module_dir =
                                                            relative_module_dir(&root, &member_abs);
                                                        push_package(
                                                            &mut packages,
                                                            &mut source_files,
                                                            &mut seen_files,
                                                            &mut discovery_errors,
                                                            &member_abs,
                                                            name.clone(),
                                                            module_dir,
                                                            pkg.src_dir.clone(),
                                                            pkg.version.clone(),
                                                            pkg.cjc_version.clone(),
                                                            pkg.output_type.clone(),
                                                            CangjiePackageOrigin::PathDependency,
                                                            &skip_dirs,
                                                        );
                                                        any_member = true;
                                                    }
                                                }
                                            }
                                            pending.push((member_abs, member_manifest));
                                        }
                                        Err(error) => {
                                            push_discovery_error(
                                                &mut discovery_errors,
                                                CjDiscoveryError {
                                                    path: member_manifest_path
                                                        .display()
                                                        .to_string(),
                                                    reason: format!("manifest-error: {error}"),
                                                },
                                            );
                                        }
                                    }
                                }
                                added = any_member;
                            }
                        }
                        if !added {
                            let name = if dep_name.is_empty() {
                                dep_dir
                                    .file_name()
                                    .map(|n| n.to_string_lossy().into_owned())
                                    .unwrap_or_else(|| "dependency".to_string())
                            } else {
                                dep_name.clone()
                            };
                            let module_dir = relative_module_dir(&root, &dep_dir);
                            push_package(
                                &mut packages,
                                &mut source_files,
                                &mut seen_files,
                                &mut discovery_errors,
                                &dep_dir,
                                name,
                                module_dir,
                                "src".to_string(),
                                None,
                                None,
                                None,
                                CangjiePackageOrigin::PathDependency,
                                &skip_dirs,
                            );
                        }
                        pending.push((dep_dir, dep_manifest));
                    }
                    Err(error) => {
                        push_discovery_error(
                            &mut discovery_errors,
                            CjDiscoveryError {
                                path: manifest_path.display().to_string(),
                                reason: format!("manifest-error: {error}"),
                            },
                        );
                        // manifest 解析失败时回退到 `<dep_dir>/src`（保持既有保守行为，
                        // 但发现错误已显式记录，不再静默）。
                        let name = if dep_name.is_empty() {
                            dep_dir
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_else(|| "dependency".to_string())
                        } else {
                            dep_name.clone()
                        };
                        let module_dir = relative_module_dir(&root, &dep_dir);
                        push_package(
                            &mut packages,
                            &mut source_files,
                            &mut seen_files,
                            &mut discovery_errors,
                            &dep_dir,
                            name,
                            module_dir,
                            "src".to_string(),
                            None,
                            None,
                            None,
                            CangjiePackageOrigin::PathDependency,
                            &skip_dirs,
                        );
                    }
                }
                continue;
            }
            // 无 cjpm.toml 时回退到 `<dep_dir>/src`。
            let name = if dep_name.is_empty() {
                dep_dir
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "dependency".to_string())
            } else {
                dep_name.clone()
            };
            let module_dir = relative_module_dir(&root, &dep_dir);
            push_package(
                &mut packages,
                &mut source_files,
                &mut seen_files,
                &mut discovery_errors,
                &dep_dir,
                name,
                module_dir,
                "src".to_string(),
                None,
                None,
                None,
                CangjiePackageOrigin::PathDependency,
                &skip_dirs,
            );
        }
    }

    Ok(CangjieProject {
        root,
        manifest: ws.root,
        manifest_files: {
            let mut files: Vec<_> = visited_dirs
                .into_iter()
                .map(|d| d.join("cjpm.toml"))
                .filter(|p| p.is_file())
                .collect();
            files.sort();
            files
        },
        packages,
        source_files,
        unindexed_consumers,
        consumer_scopes: indexed_scopes,
        discovery_errors,
    })
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_project_root_finds_workspace_fixture() {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("fixtures")
            .join("cangjie")
            .join("cjpm-workspace");
        let root = find_project_root(&fixture).unwrap();
        assert!(root.join("cjpm.toml").exists());
    }

    #[test]
    fn find_project_root_from_subdirectory_finds_nearest() {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("fixtures")
            .join("cangjie")
            .join("cjpm-workspace")
            .join("pkg1");
        // pkg1 has its own cjpm.toml, so find_project_root returns pkg1
        let root = find_project_root(&fixture).unwrap();
        assert!(root.join("cjpm.toml").exists());
        assert!(root.ends_with("pkg1"));
    }

    #[test]
    fn find_project_root_returns_none_at_filesystem_root() {
        let root = find_project_root(Path::new("/"));
        assert!(root.is_none());
    }

    #[test]
    fn list_source_files_finds_cj_files() {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("fixtures")
            .join("cangjie")
            .join("cjpm-basic")
            .join("src");
        let files = list_source_files(&fixture).unwrap();
        assert!(!files.is_empty());
        for f in &files {
            assert!(f.extension().unwrap() == "cj");
        }
    }

    #[test]
    fn list_source_files_empty_for_nonexistent_dir() {
        let files = list_source_files(Path::new("/nonexistent/path")).unwrap();
        assert!(files.is_empty());
    }

    #[test]
    fn discover_source_files_reports_read_dir_error() {
        let discovery = discover_source_files(Path::new("/nonexistent/path"));
        assert!(discovery.files.is_empty());
        // 旧 API 兼容路径忽略错误，但新 API 必须留下不可读证据。
        assert_eq!(discovery.errors.len(), 1);
        assert_eq!(discovery.errors[0].path, "/nonexistent/path");
        assert!(
            discovery.errors[0].reason.starts_with("read-dir-error:"),
            "{:?}",
            discovery.errors[0]
        );
    }

    #[test]
    fn discover_source_files_readable_fixture_has_no_errors() {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("fixtures")
            .join("cangjie")
            .join("cjpm-basic")
            .join("src");
        let discovery = discover_source_files(&fixture);
        assert!(discovery.errors.is_empty(), "{:?}", discovery.errors);
        assert!(discovery.files.iter().any(|f| f.ends_with("main.cj")));
    }

    #[test]
    fn build_project_model_single_package() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("fixtures")
            .join("cangjie")
            .join("cjpm-basic");
        let project = build_project_model(&root).unwrap();
        assert_eq!(project.packages.len(), 1);
        assert_eq!(project.packages[0].name, "basic");
        assert_eq!(project.packages[0].src_dir, "src");
        assert_eq!(project.packages[0].origin, CangjiePackageOrigin::Root);
        assert!(!project.source_files.is_empty());
        // main.cj should be found
        let has_main = project
            .source_files
            .iter()
            .any(|f| f.to_string_lossy().contains("main.cj"));
        assert!(has_main);
    }

    #[test]
    fn build_project_model_workspace() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("fixtures")
            .join("cangjie")
            .join("cjpm-workspace");
        let project = build_project_model(&root).unwrap();
        assert_eq!(project.packages.len(), 2);
        let names: Vec<&str> = project.packages.iter().map(|p| p.name.as_str()).collect();
        assert!(names.contains(&"pkg1"));
        assert!(names.contains(&"pkg2"));
        assert!(project
            .packages
            .iter()
            .all(|p| p.origin == CangjiePackageOrigin::WorkspaceMember));
    }
}
