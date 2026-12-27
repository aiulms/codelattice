//! Same-file reference extraction from tree-sitter-cangjie parse trees.
//!
//! Ports the TS adapter `extractReferences()` AST walk pattern:
//! - typeStack: tracks enclosing type (class/struct/interface/enum)
//! - funcStack: tracks enclosing function/method/constructor
//! - Same-file symbol index for target resolution (no import/cross-file lookup)
//!
//! Produces [`CangjieReference`] values that map to CALLS/USES/ACCESSES/MODIFIES graph edges.
//!
//! Available only when the `tree-sitter-cangjie` feature is enabled.

#[cfg(feature = "tree-sitter-cangjie")]
use std::collections::HashMap;

#[cfg(feature = "tree-sitter-cangjie")]
use super::symbol::CangjieSymbol;
use super::symbol::CangjieSymbolKind;

// ---------------------------------------------------------------------------
// Reference types
// ---------------------------------------------------------------------------

/// Kind of a reference extracted from Cangjie AST.
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReferenceKind {
    /// 已唯一解析的直接函数/构造调用；与类型使用分开，禁止把 Uses 当调用。
    Calls,
    /// Type annotation reference (variable/parameter/return/generic arg).
    Uses,
    /// Field read access (obj.field without call suffix).
    Accesses,
    /// Write/mutation (assignment, compound assignment, field write).
    Modifies,
}

/// A reference from one symbol (source) to another symbol (target).
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, PartialEq)]
pub struct CangjieReference {
    pub kind: ReferenceKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_position: Option<(usize, usize)>,
    /// Method/Constructor/Function node ID where this reference occurs.
    pub source_id: String,
    /// Name of the referenced symbol.
    pub target_name: String,
    /// Expected target symbol kinds (for same-file index lookup).
    pub target_kinds: Vec<CangjieSymbolKind>,
    /// File path where this reference was found.
    pub file_path: String,
    /// File path of the target symbol's definition (cross-file resolution).
    /// `None` means unresolved or same-file (emitter falls back to `file_path`).
    pub target_file: Option<String>,
    /// Confidence score (0.0–1.0).
    pub confidence: f64,
    /// Reason code for the edge (e.g. "cangjie-type-annotation").
    pub reason: String,
}

// ---------------------------------------------------------------------------
// Builtin type filtering
// ---------------------------------------------------------------------------

/// Cangjie builtin type names — these do NOT produce CALLS/USES edges.
#[cfg(feature = "tree-sitter-cangjie")]
const BUILTIN_TYPES: &[&str] = &[
    "Int8",
    "Int16",
    "Int32",
    "Int64",
    "IntNative",
    "UInt8",
    "UInt16",
    "UInt32",
    "UInt64",
    "UIntNative",
    "Float16",
    "Float32",
    "Float64",
    "String",
    "Rune",
    "Bool",
    "Nothing",
    "Unit",
    "Thistype",
    "Array",
    "Range",
    "Option",
    "VArray",
    "CPointer",
    "CString",
];

#[cfg(feature = "tree-sitter-cangjie")]
fn is_builtin_type(name: &str) -> bool {
    BUILTIN_TYPES.contains(&name)
}

// ---------------------------------------------------------------------------
// AST node type constants (tree-sitter-cangjie)
// ---------------------------------------------------------------------------

/// Type declaration node kinds that introduce an enclosing type scope.
#[cfg(feature = "tree-sitter-cangjie")]
const TYPE_DECLARATION_KINDS: &[&str] = &[
    "classDefinition",
    "structDefinition",
    "interfaceDefinition",
    "enumDefinition",
];

/// Type name node kinds for each type declaration.
#[cfg(feature = "tree-sitter-cangjie")]
fn type_name_kind(parent_kind: &str) -> Option<&'static str> {
    match parent_kind {
        "classDefinition" => Some("className"),
        "structDefinition" => Some("structName"),
        "interfaceDefinition" => Some("interfaceName"),
        "enumDefinition" => Some("enumName"),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Enclosing function/method context
// ---------------------------------------------------------------------------

/// Context for the current enclosing function/method/constructor during AST walk.
#[cfg(feature = "tree-sitter-cangjie")]
mod evidence;
#[cfg(feature = "tree-sitter-cangjie")]
mod function_imports;
#[cfg(feature = "tree-sitter-cangjie")]
mod receiver;
#[cfg(feature = "tree-sitter-cangjie")]
// 注释是树上的额外节点，不能改变裸调用的形状或参数位置。
fn call_parts(node: tree_sitter::Node) -> Option<(tree_sitter::Node, tree_sitter::Node)> {
    let mut cursor = node.walk();
    let mut children = node
        .named_children(&mut cursor)
        .filter(|n| !n.is_extra() && !receiver::is_comment(n.kind()));
    let callee = children.next()?;
    let suffix = children.next()?;
    (suffix.kind() == "callSuffix" && children.next().is_none()).then_some((callee, suffix))
}

#[cfg(feature = "tree-sitter-cangjie")]
struct FuncContext {
    id: String,
    suffix: String,
    /// Function name (funcName for functionDefinition, "init" for init, "main" for mainDefinition).
    func_name: String,
    /// Owner type name for methods (class/struct/interface/enum), None for top-level functions.
    owner_name: Option<String>,
    /// Whether this is an init constructor.
    is_init: bool,
    /// Number of parameters (for Method/Constructor arity suffix in sourceId).
    arity: usize,
}

// ---------------------------------------------------------------------------
// Same-file symbol index
// ---------------------------------------------------------------------------

/// Index of symbols within a single file, keyed by name.
#[cfg(feature = "tree-sitter-cangjie")]
struct SameFileIndex<'a> {
    by_name: HashMap<&'a str, Vec<&'a CangjieSymbol>>,
}

#[cfg(feature = "tree-sitter-cangjie")]
impl<'a> SameFileIndex<'a> {
    fn build(symbols: &'a [CangjieSymbol]) -> Self {
        let mut by_name: HashMap<&str, Vec<&CangjieSymbol>> = HashMap::new();
        for sym in symbols {
            by_name.entry(&sym.name).or_default().push(sym);
        }
        Self { by_name }
    }

    /// Look up a symbol by name, filtering by allowed target kinds.
    ///
    /// Returns `Some(&CangjieSymbol)` if exactly one match is found;
    /// `None` if zero or multiple matches (ambiguous).
    fn resolve(&self, name: &str, target_kinds: &[CangjieSymbolKind]) -> Option<&'a CangjieSymbol> {
        let candidates = self.by_name.get(name)?;
        let filtered: Vec<&&CangjieSymbol> = candidates
            .iter()
            .filter(|s| target_kinds.contains(&s.kind))
            .collect();

        if filtered.len() == 1 {
            Some(filtered[0])
        } else {
            None // ambiguous or no match → no-edge
        }
    }
}

// ---------------------------------------------------------------------------
// Cross-file symbol index (project-wide)
// ---------------------------------------------------------------------------

/// Project-wide symbol index for cross-file reference resolution.
///
/// Unlike [`SameFileIndex`] which is scoped to a single file, this index
/// covers all source files in the project workspace.
#[cfg(feature = "tree-sitter-cangjie")]
struct CrossFileSymbolIndex {
    /// Key: (file_path_string, symbol_name) → all symbols matching that name in that file.
    by_file_and_name: HashMap<(String, String), Vec<CangjieSymbol>>,
    /// file_path_string → 声明的包名（来自文件首个 package 声明）。
    packages_by_file: HashMap<String, String>,
    /// file_path_string → 所属 cjpm 模块根目录（workspace member 各自成模块）。
    modules_by_file: HashMap<String, String>,
}

#[cfg(feature = "tree-sitter-cangjie")]
pub(crate) fn module_root_for_file(
    project: &crate::project::CangjieProject,
    file: &std::path::Path,
) -> Option<String> {
    project
        .packages
        .iter()
        .filter_map(|package| {
            let module_root = if package.module_dir.is_empty() {
                project.root.clone()
            } else {
                let joined = project.root.join(&package.module_dir);
                joined.canonicalize().unwrap_or(joined)
            };
            // 根 package 的 module_dir 为空，会匹配所有文件；取最长
            // module_dir 才能把 workspace member 归到自己的模块。
            file.starts_with(&module_root).then(|| {
                (
                    package.module_dir.len(),
                    module_root.to_string_lossy().to_string(),
                )
            })
        })
        .max_by_key(|(depth, _)| *depth)
        .map(|(_, root)| root)
}

#[cfg(feature = "tree-sitter-cangjie")]
impl CrossFileSymbolIndex {
    #[allow(dead_code)]
    fn build(
        symbols_by_file: &std::collections::BTreeMap<std::path::PathBuf, Vec<CangjieSymbol>>,
        packages_by_file: &std::collections::BTreeMap<std::path::PathBuf, String>,
    ) -> Self {
        Self::build_with_modules(
            symbols_by_file,
            packages_by_file,
            &std::collections::BTreeMap::new(),
        )
    }

    fn build_with_modules(
        symbols_by_file: &std::collections::BTreeMap<std::path::PathBuf, Vec<CangjieSymbol>>,
        packages_by_file: &std::collections::BTreeMap<std::path::PathBuf, String>,
        modules_by_file: &std::collections::BTreeMap<std::path::PathBuf, String>,
    ) -> Self {
        let mut by_file_and_name: HashMap<(String, String), Vec<CangjieSymbol>> = HashMap::new();
        for (file, symbols) in symbols_by_file {
            let file_key = file.to_string_lossy().to_string();
            for sym in symbols {
                let key = (file_key.clone(), sym.name.clone());
                by_file_and_name.entry(key).or_default().push(sym.clone());
            }
        }
        let packages_by_file = packages_by_file
            .iter()
            .map(|(file, package)| (file.to_string_lossy().to_string(), package.clone()))
            .collect();
        let modules_by_file = modules_by_file
            .iter()
            .map(|(file, module)| (file.to_string_lossy().to_string(), module.clone()))
            .collect();
        Self {
            by_file_and_name,
            packages_by_file,
            modules_by_file,
        }
    }

    fn shares_module(&self, declaration_file: &str, importer_file: Option<&str>) -> bool {
        match (
            self.modules_by_file.get(declaration_file),
            importer_file.and_then(|file| self.modules_by_file.get(file)),
        ) {
            (Some(declaration), Some(importer)) => declaration == importer,
            // 任一文件无法归属 cjpm 模块时上下文不足，protected 不产边。
            _ => false,
        }
    }

    /// Look up a symbol in a specific file by name and kind filter.
    /// Returns `Some` only on unique match (same semantics as SameFileIndex).
    #[allow(dead_code)] // reserved for direct cross-file lookup; current path uses find_files_with_symbol_in_dir
    fn resolve(
        &self,
        file: &str,
        name: &str,
        kinds: &[CangjieSymbolKind],
    ) -> Option<&CangjieSymbol> {
        let key = (file.to_string(), name.to_string());
        let candidates = self.by_file_and_name.get(&key)?;
        let filtered: Vec<&CangjieSymbol> = candidates
            .iter()
            .filter(|s| kinds.contains(&s.kind))
            .collect();
        if filtered.len() == 1 {
            Some(filtered[0])
        } else {
            None
        }
    }

    /// 该文件内的声明是否可被 `importer_package` 显式导入。
    ///
    /// 可见性不是 public 的同义词：protected 需要同模块上下文，internal
    /// 要求导入方位于声明包及其子包；private/unknown 不可导入。
    fn is_importable(
        &self,
        file: &str,
        name: &str,
        kinds: &[CangjieSymbolKind],
        importer_package: Option<&str>,
        importer_file: Option<&str>,
    ) -> bool {
        let key = (file.to_string(), name.to_string());
        let declaration_package = self.packages_by_file.get(file).map(String::as_str);
        let same_module = self.shares_module(file, importer_file);
        self.by_file_and_name.get(&key).is_some_and(|symbols| {
            symbols.iter().any(|symbol| {
                symbol.owner_name.is_none()
                    && kinds.contains(&symbol.kind)
                    && import_visibility_allows(
                        symbol.effective_visibility,
                        declaration_package,
                        importer_package,
                        same_module,
                    )
            })
        })
    }

    /// 在指定包（精确包名，非目录前缀）内查找唯一声明文件。
    #[allow(dead_code)]
    fn find_files_with_symbol_in_package(
        &self,
        package: &str,
        name: &str,
        kinds: &[CangjieSymbolKind],
    ) -> Vec<String> {
        self.by_file_and_name
            .iter()
            .filter_map(|((file, sym_name), syms)| {
                if sym_name == name
                    && self.packages_by_file.get(file).map(String::as_str) == Some(package)
                    && syms.iter().any(|s| kinds.contains(&s.kind))
                {
                    Some(file.clone())
                } else {
                    None
                }
            })
            .collect()
    }

    /// 在显式 import 的解析目录内查找目标符号。
    ///
    /// 目录只用于缩小范围，父包的同名声明不能替代未索引子包。
    fn find_files_with_symbol_in_target(
        &self,
        target_dir: &std::path::Path,
        import_package: &str,
        legacy_importer: Option<&str>,
        name: &str,
        kinds: &[CangjieSymbolKind],
    ) -> Vec<String> {
        let module_file = target_dir.with_extension("cj");
        self.by_file_and_name
            .iter()
            .filter_map(|((file, sym_name), syms)| {
                if sym_name != name {
                    return None;
                }
                let path = std::path::Path::new(file);
                if !path.starts_with(target_dir) && path != module_file {
                    return None;
                }
                let declaration_package = self.packages_by_file.get(file).map(String::as_str)?;
                // 无包声明的旧入口允许以包名加文件名直接引用同模块文件。
                // 仅限精确的 .cj 文件，目录、跨模块导入和重导出均不适用。
                let package_compatible = import_package == declaration_package
                    || (path == module_file
                        && !target_dir.is_dir()
                        && legacy_importer.is_some()
                        && self.shares_module(file, legacy_importer)
                        && import_package.rsplit_once('.').is_some_and(|(pkg, stem)| {
                            pkg == declaration_package
                                && path.file_stem().and_then(|s| s.to_str()) == Some(stem)
                        }));
                if package_compatible && syms.iter().any(|s| kinds.contains(&s.kind)) {
                    Some(file.clone())
                } else {
                    None
                }
            })
            .collect()
    }
}

/// Resolve wildcard import package from import statement.
#[cfg(feature = "tree-sitter-cangjie")]
fn resolve_wildcard_package(
    import: &super::imports::CangjieImport,
    project: &crate::project::CangjieProject,
) -> Option<super::imports::ResolvedImport> {
    use super::imports::{resolve_import_target, ImportCandidate};

    // Extract package path from wildcard import (e.g., "demo.math.*" → "demo.math")
    let package_path = import.raw_path.trim_end_matches(".*");
    if package_path.is_empty() {
        return None;
    }

    // Create a simple import candidate for resolution
    let candidate = ImportCandidate {
        package_name: package_path.to_string(),
        exported_name: "*".to_string(), // Wildcard marker
        local_name: "*".to_string(),
    };

    resolve_import_target(&candidate, project)
}

/// 导入可访问性判定：可见性 + 声明包 + 导入方包 + 是否同模块。
///
/// public 全局可导入；protected 仅同一 cjpm 模块；internal 仅声明包及其
/// 子包；private 仅当前文件（跨文件导入不可见）；unknown 上下文不足，
/// 不产边。
#[cfg(feature = "tree-sitter-cangjie")]
fn import_visibility_allows(
    visibility: crate::CangjieVisibility,
    declaration_package: Option<&str>,
    importer_package: Option<&str>,
    same_module: bool,
) -> bool {
    use crate::CangjieVisibility;
    match visibility {
        CangjieVisibility::Public => true,
        CangjieVisibility::Protected => same_module && importer_package.is_some(),
        CangjieVisibility::Internal => match (declaration_package, importer_package) {
            (Some(declaration), Some(importer)) => {
                importer == declaration || importer.starts_with(&format!("{declaration}."))
            }
            _ => false,
        },
        CangjieVisibility::Private | CangjieVisibility::Unknown => false,
    }
}

/// 通配 import 可绑定的声明：目标包（精确包名）内、top-level、且对导入方
/// 可访问。子包成员不属于 `pkg.*` 的绑定范围。
#[cfg(feature = "tree-sitter-cangjie")]
fn find_importable_symbols_in_package(
    cross_index: &CrossFileSymbolIndex,
    package: &str,
    kinds: &[CangjieSymbolKind],
    importer_package: Option<&str>,
    importer_file: &str,
) -> Vec<(String, CangjieSymbol)> {
    let mut importable_symbols = Vec::new();
    for ((file, _name), symbols) in &cross_index.by_file_and_name {
        if cross_index.packages_by_file.get(file).map(String::as_str) != Some(package) {
            continue;
        }
        let declaration_package = cross_index.packages_by_file.get(file).map(String::as_str);
        let same_module = cross_index.shares_module(file, Some(importer_file));
        for symbol in symbols {
            if symbol.owner_name.is_some() {
                continue;
            }
            if !import_visibility_allows(
                symbol.effective_visibility,
                declaration_package,
                importer_package,
                same_module,
            ) {
                continue;
            }
            if kinds.contains(&symbol.kind) {
                importable_symbols.push((file.clone(), symbol.clone()));
            }
        }
    }
    importable_symbols
}

#[cfg(feature = "tree-sitter-cangjie")]
#[derive(Clone, Default)]
struct ExportResolution {
    declarations: Vec<(String, String)>,
    unknown: bool,
}

#[cfg(feature = "tree-sitter-cangjie")]
#[derive(Default)]
struct ExportIndex<'a> {
    packages: HashMap<String, Vec<&'a super::imports::CangjieImport>>,
    // 可见性由导入方的声明包和模块决定。此处所有调用共用同一组符号种类。
    memo: HashMap<(String, String, Option<String>, Option<String>), ExportResolution>,
}

/// 解析某个包对外导出的符号声明：直接声明 + 包内 `public import` 重导出链。
///
/// 递归展开重导出；任何无法证明的重导出（未解析包、wildcard、非 public 重导出、
/// 循环或找不到声明）都保留 `unknown=true`，让调用方阻断唯一性确认。
#[cfg(feature = "tree-sitter-cangjie")]
#[allow(clippy::too_many_arguments)]
fn resolve_exported_symbol(
    package_name: &str,
    target_dir: Option<&std::path::Path>,
    exported_name: &str,
    kinds: &[CangjieSymbolKind],
    importer_package: Option<&str>,
    importer_file: &str,
    project: &crate::project::CangjieProject,
    cross_index: &CrossFileSymbolIndex,
    exports: &mut ExportIndex<'_>,
    stack: &mut Vec<(String, String)>,
) -> ExportResolution {
    use super::imports::{resolve_import_target, ImportVisibility};
    let mut out = ExportResolution::default();
    let key = (package_name.to_string(), exported_name.to_string());
    let cache_key = (
        key.0.clone(),
        key.1.clone(),
        importer_package.map(str::to_owned),
        cross_index.modules_by_file.get(importer_file).cloned(),
    );
    let cacheable = importer_package.is_some() || !stack.is_empty();
    if let Some(hit) = exports.memo.get(&cache_key).filter(|_| cacheable) {
        return hit.clone();
    }
    if stack.len() >= 128 || stack.contains(&key) {
        // 重导出环或超过深度预算时均无法证明唯一目标。
        out.unknown = true;
        return out;
    }
    stack.push(key);
    match target_dir {
        Some(dir) => {
            let candidate_files = cross_index.find_files_with_symbol_in_target(
                dir,
                package_name,
                (stack.len() == 1 && importer_package.is_none()).then_some(importer_file),
                exported_name,
                kinds,
            );
            let found_any = !candidate_files.is_empty();
            let mut any_importable = false;
            for file in candidate_files {
                if cross_index.is_importable(
                    &file,
                    exported_name,
                    kinds,
                    importer_package,
                    Some(importer_file),
                ) {
                    any_importable = true;
                    out.declarations.push((file, exported_name.to_string()));
                }
            }
            if found_any && !any_importable {
                out.unknown = true;
            }
        }
        None => out.unknown = true,
    }
    for import in exports
        .packages
        .get(package_name)
        .cloned()
        .unwrap_or_default()
    {
        if import.visibility == ImportVisibility::Private {
            continue;
        }
        if import.is_wildcard {
            // 非 private 通配导入可能重导出任意名称，无法证明目标不在其中。
            out.unknown = true;
            continue;
        }
        // 无法拆解的公开导入仍可能带来竞争声明。
        let Some(candidate) = &import.candidate else {
            out.unknown = true;
            continue;
        };
        if candidate.local_name != exported_name {
            continue;
        }
        if import.visibility != ImportVisibility::Public {
            // 非 public 重导出对外部导入方不可证明可见，保守保留未知证据。
            out.unknown = true;
            continue;
        }
        let Some(resolved) = resolve_import_target(candidate, project) else {
            out.unknown = true;
            continue;
        };
        if resolved.target_dir.is_none() {
            out.unknown = true;
            continue;
        }
        let sub = resolve_exported_symbol(
            &candidate.package_name,
            resolved.target_dir.as_deref(),
            &candidate.exported_name,
            kinds,
            importer_package,
            importer_file,
            project,
            cross_index,
            exports,
            stack,
        );
        if sub.unknown || sub.declarations.is_empty() {
            out.unknown = true;
        }
        out.declarations.extend(sub.declarations);
    }
    stack.pop();
    out.declarations.sort();
    out.declarations.dedup();
    if cacheable {
        exports.memo.insert(cache_key, out.clone());
    }
    out
}

// ---------------------------------------------------------------------------
// Import binding table (cross-file reference resolution)
// ---------------------------------------------------------------------------

/// The kind of import that produced a cross-file binding.
///
/// Used to differentiate confidence in reference edge emission:
/// explicit imports have higher confidence than wildcard fallbacks.
#[cfg(feature = "tree-sitter-cangjie")]
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportKind {
    /// Explicit named import (simple, grouped, or alias).
    ExplicitImport,
    /// Wildcard import (`import pkg.*`).
    WildcardImport,
    /// Package alias import (`import pkg as p`).
    PackageAlias,
}

/// A resolved import binding for cross-file reference lookup.
#[cfg(feature = "tree-sitter-cangjie")]
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct ImportBinding {
    /// The file containing the target symbol definition.
    pub target_file: String,
    /// The symbol name as defined in the target file.
    pub target_name: String,
    /// Package alias prefix (for `import pkg as p` → can reference "p.Func").
    pub package_prefix: Option<String>,
    /// The kind of import that produced this binding.
    pub import_kind: ImportKind,
}

/// Maps (source_file, local_name) → candidate import bindings.
///
/// Built from the project's import graph and symbol index.
/// Used by reference extraction to resolve cross-file targets.
#[cfg(feature = "tree-sitter-cangjie")]
pub struct ImportBindingTable {
    pub(crate) functions: HashMap<String, function_imports::FunctionImports>,
    pub(crate) bindings: HashMap<(String, String), Vec<ImportBinding>>,
    /// 每个源文件的原始 import 语句，用于限定名基类解析与公开重导出检查。
    pub(crate) raw_imports: HashMap<String, Vec<super::imports::CangjieImport>>,
    /// 每个源文件通配导入解析到的目标包名（用于不完整分析时的解析阻断）。
    pub(crate) wildcard_packages: HashMap<String, std::collections::BTreeSet<String>>,
}

#[cfg(feature = "tree-sitter-cangjie")]
impl ImportBindingTable {
    /// Create a new ImportBindingTable for testing purposes.

    pub fn new(bindings: HashMap<(String, String), Vec<ImportBinding>>) -> Self {
        Self {
            bindings,
            functions: HashMap::new(),
            raw_imports: HashMap::new(),
            wildcard_packages: HashMap::new(),
        }
    }

    /// 把限定符（`lib.Base` 中的 `lib`）解析为源文件 import 语句里的目标包名。
    ///
    /// 只接受唯一、可证明的 import 对应；歧义或缺失返回 None，调用方必须保守阻断。
    pub(crate) fn package_qualifier(&self, source: &str, qualifier: &str) -> Option<String> {
        let imports = self.raw_imports.get(source)?;
        let mut matches: Vec<String> = Vec::new();
        for import in imports {
            if let Some(alias) = &import.package_alias {
                if alias.alias == qualifier {
                    matches.push(alias.package_name.clone());
                    continue;
                }
                if let Some(rest) = qualifier.strip_prefix(&format!("{}.", alias.alias)) {
                    matches.push(format!("{}.{}", alias.package_name, rest));
                    continue;
                }
            }
            let raw = import.raw_path.trim();
            if raw.is_empty() || import.is_wildcard || raw.contains('{') || raw.contains(" as ") {
                continue;
            }
            let segments: Vec<&str> = raw.split('.').filter(|s| !s.is_empty()).collect();
            if segments.len() >= 2 {
                let last = segments[segments.len() - 1];
                if last == qualifier {
                    matches.push(raw.to_string());
                    continue;
                }
                if let Some(rest) = qualifier.strip_prefix(&format!("{last}.")) {
                    matches.push(format!("{raw}.{rest}"));
                    continue;
                }
            }
            if raw == qualifier {
                matches.push(raw.to_string());
            } else if let Some(rest) = qualifier.strip_prefix(&format!("{raw}.")) {
                matches.push(format!("{raw}.{rest}"));
            }
        }
        matches.sort();
        matches.dedup();
        if matches.len() == 1 {
            matches.pop()
        } else {
            None
        }
    }

    pub(crate) fn wildcard_packages_for(
        &self,
        source: &str,
    ) -> Option<&std::collections::BTreeSet<String>> {
        self.wildcard_packages.get(source)
    }

    /// Build the import binding table from the project's imports and symbol index.
    ///
    /// For each named import in each source file:
    /// 1. Resolve the import target to a package directory.
    /// 2. Find source files under that directory that define the imported symbol.
    /// 3. Record the binding if exactly one candidate file is found.
    pub fn build(
        symbols_by_file: &std::collections::BTreeMap<std::path::PathBuf, Vec<CangjieSymbol>>,
        imports_by_file: &std::collections::BTreeMap<
            std::path::PathBuf,
            Vec<super::imports::CangjieImport>,
        >,
        project: &crate::project::CangjieProject,
    ) -> Self {
        Self::build_with_packages(
            symbols_by_file,
            imports_by_file,
            project,
            &std::collections::BTreeMap::new(),
        )
    }

    /// 与 [`Self::build`] 相同，但携带每个文件的包声明。
    ///
    /// 没有包上下文时只能确认 public 导入；protected/internal 需要导入方
    /// 与声明包的证据，不能凭猜测绑定。
    pub fn build_with_packages(
        symbols_by_file: &std::collections::BTreeMap<std::path::PathBuf, Vec<CangjieSymbol>>,
        imports_by_file: &std::collections::BTreeMap<
            std::path::PathBuf,
            Vec<super::imports::CangjieImport>,
        >,
        project: &crate::project::CangjieProject,
        packages_by_file: &std::collections::BTreeMap<std::path::PathBuf, String>,
    ) -> Self {
        use super::imports::resolve_import_target;

        let cross_index = CrossFileSymbolIndex::build_with_modules(
            symbols_by_file,
            packages_by_file,
            &symbols_by_file
                .keys()
                .filter_map(|file| {
                    module_root_for_file(project, file).map(|module| (file.clone(), module))
                })
                .collect(),
        );
        let mut bindings: HashMap<(String, String), Vec<ImportBinding>> = HashMap::new();
        let mut raw_imports: HashMap<String, Vec<super::imports::CangjieImport>> = HashMap::new();
        let mut wildcard_packages: HashMap<String, std::collections::BTreeSet<String>> =
            HashMap::new();

        let mut functions = HashMap::new();
        let mut targets =
            function_imports::Targets::new(&cross_index, symbols_by_file, &project.root);
        let all_kinds = &[
            CangjieSymbolKind::Function,
            CangjieSymbolKind::Class,
            CangjieSymbolKind::Struct,
            CangjieSymbolKind::Enum,
            CangjieSymbolKind::Interface,
            CangjieSymbolKind::TypeAlias,
            CangjieSymbolKind::Macro,
        ];

        let mut exports = ExportIndex::default();
        for (file, items) in imports_by_file {
            if let Some(package) = packages_by_file.get(file) {
                exports.packages.entry(package.clone()).or_default().extend(
                    items
                        .iter()
                        .filter(|i| i.visibility != super::imports::ImportVisibility::Private),
                );
            }
        }
        for (file_path, imports) in imports_by_file {
            let file_key = file_path.to_string_lossy().to_string();
            let importer_package = packages_by_file.get(file_path).map(String::as_str);
            raw_imports.insert(file_key.clone(), imports.clone());

            let calls = functions
                .entry(file_key.clone())
                .or_insert_with(function_imports::FunctionImports::default);
            for import in imports {
                // Handle wildcard imports with conflict detection
                if import.is_wildcard {
                    // Resolve the package for wildcard import
                    let wildcard = resolve_wildcard_package(import, project);
                    if let Some(wildcard_package) = wildcard.as_ref() {
                        wildcard_packages
                            .entry(file_key.clone())
                            .or_default()
                            .insert(wildcard_package.target_package_name.clone());
                    }
                    let known = wildcard.as_ref().filter(|w| w.target_dir.is_some());
                    calls.wildcard(
                        import,
                        known.map(|w| w.target_package_name.as_str()),
                        packages_by_file,
                        imports_by_file,
                    );
                    if let Some(wildcard_package) = known {
                        // Find importable symbols in the exact target package; child
                        // packages are not part of `pkg.*`.
                        let importable_symbols = find_importable_symbols_in_package(
                            &cross_index,
                            &wildcard_package.target_package_name,
                            all_kinds,
                            importer_package,
                            &file_key,
                        );

                        // Create wildcard import bindings.
                        // Conflicts (same symbol in multiple wildcard sources) are
                        // handled at resolve() time — multiple candidates → no-edge.
                        let mut visited = std::collections::HashSet::new();
                        for (target_file, symbol) in &importable_symbols {
                            if visited.insert((target_file, &symbol.name)) {
                                targets.record(
                                    calls.names.entry(symbol.name.clone()).or_default(),
                                    target_file,
                                    &symbol.name,
                                    ImportKind::WildcardImport,
                                    import,
                                );
                            }
                            bindings
                                .entry((file_key.clone(), symbol.name.clone()))
                                .or_default()
                                .push(ImportBinding {
                                    target_file: target_file.clone(),
                                    target_name: symbol.name.clone(),
                                    package_prefix: None,
                                    import_kind: ImportKind::WildcardImport,
                                });
                        }
                    }
                    continue;
                }

                // 语法树把成员别名也标成 packageAlias。只有已知包或缺少成员路径时
                // 才只保留限定名，否则按显式导入验证声明位置和可见性。
                if let Some(package_alias) = import.package_alias.as_ref().filter(|alias| {
                    import.candidate.is_none()
                        || packages_by_file.values().any(|p| p == &alias.package_name)
                }) {
                    calls
                        .names
                        .entry(package_alias.alias.clone())
                        .or_default()
                        .unknown
                        .insert(import.raw_path.clone());
                    // Create a binding that allows "p.Func" references
                    // The binding key is (source_file, "p"), and package_prefix is "pkg"
                    bindings
                        .entry((file_key.clone(), package_alias.alias.clone()))
                        .or_default()
                        .push(ImportBinding {
                            target_file: String::new(), // Placeholder - actual target resolved during reference lookup
                            target_name: String::new(), // Placeholder - actual name resolved during reference lookup
                            package_prefix: Some(package_alias.package_name.clone()),
                            import_kind: ImportKind::PackageAlias,
                        });
                    continue;
                }

                if let Some(candidate) = &import.candidate {
                    let entry = calls.names.entry(candidate.local_name.clone()).or_default();
                    let resolution =
                        if let Some(resolved) = resolve_import_target(candidate, project) {
                            let mut stack = Vec::new();
                            resolve_exported_symbol(
                                &candidate.package_name,
                                resolved.target_dir.as_deref(),
                                &candidate.exported_name,
                                all_kinds,
                                importer_package,
                                &file_key,
                                project,
                                &cross_index,
                                &mut exports,
                                &mut stack,
                            )
                        } else {
                            ExportResolution::default()
                        };
                    let matched = !resolution.declarations.is_empty();
                    for (target_file, target_symbol) in &resolution.declarations {
                        targets.record(
                            entry,
                            target_file,
                            target_symbol,
                            ImportKind::ExplicitImport,
                            import,
                        );
                    }
                    if !matched || resolution.unknown {
                        // 未匹配或重导出目标无法证明：保留未知证据供整图阻断确认。
                        entry.unknown.insert(import.raw_path.clone());
                    }
                    if !resolution.unknown && resolution.declarations.len() == 1 {
                        let (target_file, target_symbol) = &resolution.declarations[0];
                        bindings
                            .entry((file_key.clone(), candidate.local_name.clone()))
                            .or_default()
                            .push(ImportBinding {
                                target_file: target_file.clone(),
                                target_name: target_symbol.clone(),
                                package_prefix: None,
                                import_kind: ImportKind::ExplicitImport,
                            });
                    }
                    // 声明有歧义、不可见或重导出无法证明时，不建立绑定，避免误连。
                }
            }
        }

        Self {
            bindings,
            functions,
            raw_imports,
            wildcard_packages,
        }
    }

    /// Resolve a local name in a source file to a cross-file import binding.
    ///
    /// Handles:
    /// - Exact import: `import pkg.{Func}` → `Func`
    /// - Package alias: `import pkg as p` → `p.Func` resolves to `pkg.Func`
    /// - Wildcard import: `import pkg.*` → `Func` (low-confidence fallback)
    ///
    /// Resolution strategy:
    /// 1. Single candidate → return directly (confidence per ImportKind)
    /// 2. Multiple candidates → disambiguation via ImportKind priority:
    ///    a. Unique ExplicitImport beats everything
    ///    b. Unique PackageAlias wins if no explicit import
    ///    c. Otherwise no unique winner → no-edge
    ///    Principle: 宁可 no-edge，不产生 fake edge
    ///
    /// Returns `Some` only when a single binding can be confidently chosen.
    /// Zero candidates or ambiguous multi-candidate → `None` (no edge emitted).
    pub fn resolve(&self, source_file: &str, name: &str) -> Option<&ImportBinding> {
        // Try exact match first
        let key = (source_file.to_string(), name.to_string());
        if let Some(candidates) = self.bindings.get(&key) {
            if candidates.len() == 1 {
                return Some(&candidates[0]);
            } else if candidates.len() > 1 {
                // Multiple candidates: apply disambiguation heuristics
                if let Some(index) = self.apply_disambiguation_heuristics(candidates, name) {
                    return Some(&candidates[index]);
                }
                // Fallback: return None for truly ambiguous cases
                return None;
            }
        }

        // Try package prefix matching for "p.Func" style references
        if let Some(dot_pos) = name.find('.') {
            let prefix = &name[..dot_pos];
            let symbol_name = &name[dot_pos + 1..];

            // Look for bindings with this prefix (package alias)
            let prefix_key = (source_file.to_string(), prefix.to_string());
            if let Some(candidates) = self.bindings.get(&prefix_key) {
                if candidates.len() == 1 {
                    let binding = &candidates[0];
                    // Check if this binding has a package prefix
                    if let Some(ref package_prefix) = binding.package_prefix {
                        // For package alias "import pkg as p", the reference "p.Func"
                        // should be treated as "pkg.Func" for lookup
                        let full_name = format!("{}.{}", package_prefix, symbol_name);
                        let full_key = (source_file.to_string(), full_name);
                        if let Some(full_candidates) = self.bindings.get(&full_key) {
                            if full_candidates.len() == 1 {
                                return Some(&full_candidates[0]);
                            }
                        }
                    }
                }
            }
        }

        None
    }

    /// Apply disambiguation heuristics when multiple candidates exist.
    ///
    /// Priority order (from AGENTS.md + governance):
    /// 1. ExplicitImport (highest confidence, direct named import)
    /// 2. PackageAlias (indirect, needs prefix resolution)
    /// 3. WildcardImport (lowest confidence, heuristic expansion)
    ///
    /// Returns `Some(index)` into `candidates` for the best match,
    /// or `None` if truly ambiguous (no unique winner).
    #[cfg(feature = "tree-sitter-cangjie")]
    fn apply_disambiguation_heuristics(
        &self,
        candidates: &[ImportBinding],
        _name: &str,
    ) -> Option<usize> {
        // Priority 1: Unique ExplicitImport beats everything else
        let explicit_positions: Vec<usize> = candidates
            .iter()
            .enumerate()
            .filter(|(_, b)| b.import_kind == ImportKind::ExplicitImport)
            .map(|(i, _)| i)
            .collect();
        if explicit_positions.len() == 1 {
            return Some(explicit_positions[0]);
        }

        // Priority 2: If no explicit import, look for unique PackageAlias
        let alias_positions: Vec<usize> = candidates
            .iter()
            .enumerate()
            .filter(|(_, b)| b.import_kind == ImportKind::PackageAlias)
            .map(|(i, _)| i)
            .collect();
        if alias_positions.len() == 1 {
            return Some(alias_positions[0]);
        }

        // Priority 3: Multiple wildcards or mixed without clear winner → ambiguous
        // "宁可 no-edge，也不要错误高置信度 edge"
        None
    }
}

// ---------------------------------------------------------------------------
// AST walk: reference extraction
// ---------------------------------------------------------------------------

#[cfg(feature = "tree-sitter-cangjie")]
use super::CangjieParseError;
/// Extract references from a Cangjie source file using same-file symbol resolution.
///
/// Walks the tree-sitter AST with typeStack + funcStack tracking.
/// For each discovered reference (type annotation, field read, write), looks up
/// the target in the same-file symbol index. Only unique matches produce references.
#[cfg(feature = "tree-sitter-cangjie")]
use std::path::Path;

/// Helper: convert a usize index to u32 for tree-sitter APIs.
#[cfg(feature = "tree-sitter-cangjie")]
fn idx(i: usize) -> u32 {
    i.try_into().unwrap()
}

#[cfg(feature = "tree-sitter-cangjie")]
pub fn extract_cangjie_references(
    source: &str,
    file_path: &Path,
    symbols: &[CangjieSymbol],
    tree: &tree_sitter::Tree,
    import_bindings: Option<&ImportBindingTable>,
) -> Result<Vec<CangjieReference>, CangjieParseError> {
    extract_with_facts(
        source,
        file_path,
        symbols,
        tree,
        import_bindings,
        Path::new(""),
        &mut HashMap::new(),
    )
}

#[cfg(feature = "tree-sitter-cangjie")]
pub fn extract_with_facts(
    source: &str,
    file_path: &Path,
    symbols: &[CangjieSymbol],
    tree: &tree_sitter::Tree,
    import_bindings: Option<&ImportBindingTable>,
    root_dir: &Path,
    facts: &mut HashMap<String, serde_json::Map<String, serde_json::Value>>,
) -> Result<Vec<CangjieReference>, CangjieParseError> {
    // 每文件只读作用域索引：构建一次供本文件所有调用点共享。
    let scope_cache = std::rc::Rc::new(receiver::FileScopeCache::build(tree.root_node(), source));
    // 通过安全的作用域回调绑定到当前线程 TLS（内部私有守卫按 Rc::ptr_eq 清理，无 unsafe），
    // 让 evidence.rs 既有签名的 receiver::access 也复用同一索引；正常返回或 panic 均安全。
    receiver::with_scope_cache(std::rc::Rc::clone(&scope_cache), || {
        extract_with_facts_inner(
            source,
            file_path,
            symbols,
            tree,
            import_bindings,
            root_dir,
            facts,
            &scope_cache,
        )
    })
}

#[cfg(feature = "tree-sitter-cangjie")]
fn extract_with_facts_inner(
    source: &str,
    file_path: &Path,
    symbols: &[CangjieSymbol],
    tree: &tree_sitter::Tree,
    import_bindings: Option<&ImportBindingTable>,
    root_dir: &Path,
    facts: &mut HashMap<String, serde_json::Map<String, serde_json::Value>>,
    scope_cache: &receiver::FileScopeCache,
) -> Result<Vec<CangjieReference>, CangjieParseError> {
    let mut evidence = evidence::Evidence::new(file_path, root_dir, symbols, facts);
    // 单文件提取 API 没有后续项目汇合步骤，保留其本地引用。
    evidence.project = !root_dir.as_os_str().is_empty();
    evidence.package_scope =
        !root_dir.as_os_str().is_empty() && super::imports::extract_package_name(source).is_some();
    let index = SameFileIndex::build(symbols);
    let file_path_str = file_path.to_string_lossy().to_string();
    let root = tree.root_node();

    let mut references: Vec<CangjieReference> = Vec::new();

    // Enclosing type stack — type names only
    let mut type_stack: Vec<String> = Vec::new();
    // Enclosing function/method context stack
    let mut func_stack: Vec<FuncContext> = Vec::new();

    /// Build a sourceId (Method/Constructor/Function node ID) from context.
    fn build_source_id(func_ctx: Option<&FuncContext>, file_path: &str) -> Option<String> {
        let ctx = func_ctx?;

        let base = if ctx.is_init {
            // init → Constructor:<filePath>:<Owner>.init#<arity>
            let owner = ctx.owner_name.as_ref()?; // orphan init: skip
            let qualified = format!("{}.init", owner);
            Some(format!(
                "Constructor:{}:{}#{}",
                file_path, qualified, ctx.arity
            ))
        } else if ctx.owner_name.is_some() {
            // method in type body → Method:<filePath>:<Owner>.<funcName>#<arity>
            let owner = ctx.owner_name.as_ref().unwrap();
            let qualified = format!("{}.{}", owner, ctx.func_name);
            Some(format!("Method:{}:{}#{}", file_path, qualified, ctx.arity))
        } else {
            // top-level function or main → Function:<filePath>:<funcName>#<arity>
            Some(format!(
                "Function:{}:{}#{}",
                file_path, ctx.func_name, ctx.arity
            ))
        }?;
        Some(base + &ctx.suffix)
    }

    /// Extract name from a type declaration node (classDefinition/structDefinition/...).
    fn extract_type_name(node: tree_sitter::Node, source: &str) -> Option<String> {
        let name_kind = type_name_kind(node.kind())?;
        for i in 0..node.named_child_count() {
            if let Some(child) = node.named_child(idx(i)) {
                if child.kind() == name_kind {
                    return child
                        .utf8_text(source.as_bytes())
                        .ok()
                        .map(|t| t.to_string());
                }
            }
        }
        None
    }

    /// Count parameters in a functionDefinition/init node.
    fn count_params(func_node: tree_sitter::Node) -> usize {
        for i in 0..func_node.named_child_count() {
            if let Some(child) = func_node.named_child(idx(i)) {
                if child.kind() == "parameterList" {
                    let mut count = 0;
                    for j in 0..child.named_child_count() {
                        if let Some(p) = child.named_child(idx(j)) {
                            if p.kind() == "parameter" {
                                count += 1;
                            }
                        }
                    }
                    return count;
                }
            }
        }
        0
    }

    /// Extract user-defined type name from a userType node.
    /// Returns None for builtin types.
    fn extract_user_type_name(type_node: tree_sitter::Node, source: &str) -> Option<String> {
        if type_node.kind() != "userType" {
            return None;
        }
        for i in 0..type_node.child_count() {
            let child = type_node.child(idx(i))?;
            match child.kind() {
                "identifier" => {
                    let name = child.utf8_text(source.as_bytes()).ok()?;
                    if is_builtin_type(&name) {
                        return None;
                    }
                    return Some(name.to_string());
                }
                "scoped_identifier" => {
                    // Take the last identifier (package.TypeName → TypeName)
                    let mut last_name: Option<String> = None;
                    for j in 0..child.child_count() {
                        if let Some(part) = child.child(idx(j)) {
                            if part.kind() == "identifier" {
                                last_name = part
                                    .utf8_text(source.as_bytes())
                                    .ok()
                                    .map(|t| t.to_string());
                            }
                        }
                    }
                    if let Some(name) = last_name {
                        if is_builtin_type(&name) {
                            return None;
                        }
                        return Some(name);
                    }
                    return None;
                }
                _ => {}
            }
        }
        None
    }

    /// Find first named child with a specific kind.
    fn find_named_child_by_kind<'a>(
        parent: tree_sitter::Node<'a>,
        kind: &str,
    ) -> Option<tree_sitter::Node<'a>> {
        for i in 0..parent.named_child_count() {
            if let Some(child) = parent.named_child(idx(i)) {
                if child.kind() == kind {
                    return Some(child);
                }
            }
        }
        None
    }

    /// Find last named child with a specific kind.
    fn find_last_named_child_by_kind<'a>(
        parent: tree_sitter::Node<'a>,
        kind: &str,
    ) -> Option<tree_sitter::Node<'a>> {
        let mut result = None;
        for i in 0..parent.child_count() {
            if let Some(child) = parent.child(idx(i)) {
                if child.is_named() && child.kind() == kind {
                    result = Some(child);
                }
            }
        }
        result
    }

    /// Collect named children of a node.
    fn named_children<'a>(parent: tree_sitter::Node<'a>) -> Vec<tree_sitter::Node<'a>> {
        let mut result = Vec::new();
        for i in 0..parent.child_count() {
            if let Some(child) = parent.child(idx(i)) {
                if child.is_named() && !child.is_extra() && !receiver::is_comment(child.kind()) {
                    result.push(child);
                }
            }
        }
        result
    }

    /// Check if a postfixExpression node has a callSuffix (i.e., is a function call).
    fn has_call_suffix(node: tree_sitter::Node) -> bool {
        let children = named_children(node);
        children.last().map_or(false, |c| c.kind() == "callSuffix")
    }

    /// Extract the callee name from a postfixExpression that has a callSuffix.
    ///
    /// Handles two call forms:
    /// - Simple call: `func(args)` or `Type(args)` → last named child before callSuffix
    /// - Qualified call: `pkg.func(args)` → last fieldAccess segment
    ///
    /// Returns `None` for method calls (`obj.method(args)`) which require type inference.
    fn extract_callee_name(node: tree_sitter::Node, source: &str) -> Option<String> {
        let children = named_children(node);
        if children.is_empty() {
            return None;
        }

        // Case 1: Simple call — func(args) or Type(args)
        //   postfixExpression → [atomicVariable, callSuffix]
        if children[0].kind() == "atomicVariable" {
            let var = find_named_child_by_kind(children[0], "varBindingPattern");
            return var.and_then(|v| v.utf8_text(source.as_bytes()).ok().map(|s| s.to_string()));
        }

        // Case 2: Qualified call or method call
        //   postfixExpression → [postfixExpression(...), callSuffix]
        if children[0].kind() == "postfixExpression" {
            let inner_children = named_children(children[0]);

            // Method call detection: inner postfixExpression ends with fieldAccess
            // and does NOT itself have callSuffix → obj.method(), skip
            if let Some(last) = inner_children.last() {
                if last.kind() == "fieldAccess"
                    && (inner_children.len() < 2
                        || inner_children[inner_children.len() - 2].kind() != "callSuffix")
                {
                    // obj.method() — method call, requires type inference
                    return None;
                }
            }

            // Qualified call: pkg.func(args) → extract func from fieldAccess
            let field = find_last_named_child_by_kind(children[0], "fieldAccess");
            if let Some(fa) = field {
                let av = find_named_child_by_kind(fa, "atomicVariable");
                if let Some(av_node) = av {
                    let vb = find_named_child_by_kind(av_node, "varBindingPattern");
                    return vb
                        .and_then(|v| v.utf8_text(source.as_bytes()).ok().map(|s| s.to_string()));
                }
            }
        }

        None
    }

    // Push a reference if the target resolves uniquely.
    // Resolution order: same-file index → import binding table (cross-file).
    fn push_reference(
        references: &mut Vec<CangjieReference>,
        kind: ReferenceKind,
        source_id: Option<String>,
        target_name: &str,
        target_kinds: Vec<CangjieSymbolKind>,
        file_path: &str,
        index: &SameFileIndex,
        import_bindings: Option<&ImportBindingTable>,
        confidence: f64,
        reason: &str,
    ) {
        let source_id = match source_id {
            Some(id) => id,
            None => return, // orphan init, skip
        };

        // Step 1: same-file resolution
        if index.resolve(target_name, &target_kinds).is_some() {
            references.push(CangjieReference {
                call_position: None,
                kind,
                source_id,
                target_name: target_name.to_string(),
                target_kinds,
                file_path: file_path.to_string(),
                target_file: None, // same-file: emitter uses file_path
                confidence,
                reason: reason.to_string(),
            });
            return;
        }

        // 本地重载或条件分支不能被同名 import 覆盖。
        if index
            .by_name
            .get(target_name)
            .is_some_and(|items| items.iter().any(|s| target_kinds.contains(&s.kind)))
        {
            return;
        }
        // Step 2: cross-file resolution via import bindings
        if let Some(bindings) = import_bindings {
            if let Some(binding) = bindings.resolve(file_path, target_name) {
                // 包别名占位不对应声明，不可提前吞掉调用位置。
                if binding.target_file.is_empty() || binding.target_name.is_empty() {
                    return;
                }
                let (import_confidence, import_reason) = match binding.import_kind {
                    ImportKind::ExplicitImport => {
                        (0.85, format!("{} (cross-file via explicit import)", reason))
                    }
                    ImportKind::PackageAlias => {
                        (0.80, format!("{} (cross-file via package alias)", reason))
                    }
                    ImportKind::WildcardImport => {
                        (0.70, format!("{} (cross-file via wildcard import)", reason))
                    }
                };
                references.push(CangjieReference {
                    call_position: None,
                    kind,
                    source_id,
                    target_name: binding.target_name.clone(),
                    target_kinds,
                    file_path: file_path.to_string(),
                    target_file: Some(binding.target_file.clone()),
                    confidence: import_confidence,
                    reason: import_reason,
                });
            }
            // else: ambiguous or no match → no edge (no fake edge)
        }
    }

    /// Recursive AST walk.
    fn walk(
        node: tree_sitter::Node,
        source: &str,
        file_path: &str,
        type_stack: &mut Vec<String>,
        func_stack: &mut Vec<FuncContext>,
        index: &SameFileIndex,
        import_bindings: Option<&ImportBindingTable>,
        references: &mut Vec<CangjieReference>,
        evidence: &mut evidence::Evidence,
        scope_cache: &receiver::FileScopeCache,
    ) {
        let kind = node.kind();

        // ── Track enclosing type context ──
        if TYPE_DECLARATION_KINDS.contains(&kind) || kind == "extendDefinition" {
            let type_name = if kind == "extendDefinition" {
                find_named_child_by_kind(node, "extendType")
                    .and_then(|n| n.utf8_text(source.as_bytes()).ok())
                    .map(str::to_owned)
            } else {
                extract_type_name(node, source)
            };
            if let Some(ref name) = type_name {
                evidence.record_type(node, source, name);
                type_stack.push(name.clone());
            }

            // Walk children (recursive, but type tracking already handled at this level)
            for i in 0..node.child_count() {
                if let Some(child) = node.child(idx(i)) {
                    walk(
                        child,
                        source,
                        file_path,
                        type_stack,
                        func_stack,
                        index,
                        import_bindings,
                        references,
                        evidence,
                        scope_cache,
                    );
                }
            }

            if type_name.is_some() {
                type_stack.pop();
            }
            return;
        }

        // ── Track enclosing function/method/constructor ──
        if kind == "functionDefinition" {
            let func_name = find_named_child_by_kind(node, "funcName")
                .and_then(|n| n.utf8_text(source.as_bytes()).ok())
                .unwrap_or("anonymous")
                .to_string();
            let owner = type_stack.last().cloned();
            let arity = count_params(node);
            func_stack.push(FuncContext {
                id: String::new(),
                suffix: String::new(),
                func_name,
                owner_name: owner,
                is_init: false,
                arity,
            });
            evidence.enter(func_stack.last_mut().unwrap(), node, source);

            for i in 0..node.child_count() {
                if let Some(child) = node.child(idx(i)) {
                    walk(
                        child,
                        source,
                        file_path,
                        type_stack,
                        func_stack,
                        index,
                        import_bindings,
                        references,
                        evidence,
                        scope_cache,
                    );
                }
            }

            func_stack.pop();
            return;
        }

        if kind == "init" {
            let owner = type_stack.last().cloned();
            let arity = count_params(node);
            func_stack.push(FuncContext {
                id: String::new(),
                suffix: String::new(),
                func_name: "init".to_string(),
                owner_name: owner,
                is_init: true,
                arity,
            });
            evidence.enter(func_stack.last_mut().unwrap(), node, source);

            for i in 0..node.child_count() {
                if let Some(child) = node.child(idx(i)) {
                    walk(
                        child,
                        source,
                        file_path,
                        type_stack,
                        func_stack,
                        index,
                        import_bindings,
                        references,
                        evidence,
                        scope_cache,
                    );
                }
            }

            func_stack.pop();
            return;
        }

        if kind == "mainDefinition" {
            func_stack.push(FuncContext {
                id: String::new(),
                suffix: String::new(),
                func_name: "main".to_string(),
                owner_name: None,
                is_init: false,
                arity: 0,
            });
            evidence.enter(func_stack.last_mut().unwrap(), node, source);

            for i in 0..node.child_count() {
                if let Some(child) = node.child(idx(i)) {
                    walk(
                        child,
                        source,
                        file_path,
                        type_stack,
                        func_stack,
                        index,
                        import_bindings,
                        references,
                        evidence,
                        scope_cache,
                    );
                }
            }

            func_stack.pop();
            return;
        }

        // ── Field read access: postfixExpression → last named child is fieldAccess ──
        if kind == "postfixExpression" {
            let children = named_children(node);
            if let Some(last_child) = children.last() {
                if last_child.kind() == "fieldAccess" {
                    // Check that the second-to-last named child is NOT callSuffix
                    let is_field_read = if children.len() >= 2 {
                        children[children.len() - 2].kind() != "callSuffix"
                    } else {
                        true // single named child = fieldAccess = field read
                    };

                    if is_field_read {
                        let atomic_var = find_named_child_by_kind(*last_child, "atomicVariable");
                        if let Some(av) = atomic_var {
                            let var_binding = find_named_child_by_kind(av, "varBindingPattern");
                            if let Some(vb) = var_binding {
                                if let Ok(field_name) = vb.utf8_text(source.as_bytes()) {
                                    let source_id = build_source_id(func_stack.last(), file_path);
                                    push_reference(
                                        references,
                                        ReferenceKind::Accesses,
                                        source_id,
                                        &field_name,
                                        vec![
                                            CangjieSymbolKind::Class,
                                            CangjieSymbolKind::Struct,
                                            CangjieSymbolKind::Enum,
                                        ],
                                        file_path,
                                        index,
                                        import_bindings,
                                        0.65,
                                        "cangjie-field-read",
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }

        // ── Function call: postfixExpression with callSuffix ──
        // 简单函数调用 func(args) / Type(args) / pkg.func(args) → CALLS edge。
        // 不处理 method call（obj.method(args)）— 需要 receiver type inference（stop-line）。
        if kind == "postfixExpression" && has_call_suffix(node) {
            let before = references.len();
            let callee = extract_callee_name(node, source);
            let binding = callee
                .as_ref()
                .map_or(receiver::CalleeBinding::Free, |name| {
                    receiver::callee_binding_with_cache(node, source, name, scope_cache)
                });
            // 简单自由函数交给整图校验。导入表命中仅说明可见，不保证签名与条件成立。
            let pending = evidence.project
                && call_parts(node).is_some_and(|(callee, _)| callee.kind() == "atomicVariable")
                && callee
                    .as_deref()
                    .is_some_and(|name| match index.by_name.get(name) {
                        Some(defs) => {
                            evidence.package_scope
                                && defs.iter().all(|d| {
                                    d.kind == CangjieSymbolKind::Function && d.owner_name.is_none()
                                })
                        }
                        None => import_bindings
                            .and_then(|t| t.functions.get(file_path))
                            .and_then(|f| f.names.get(name))
                            .is_some_and(|n| !n.targets.is_empty()),
                    });
            if let Some(callee_name) = callee
                .as_ref()
                .filter(|_| binding == receiver::CalleeBinding::Free && !pending)
            {
                // 过滤 builtin type 的构造函数调用（如 Array(10)）
                if !is_builtin_type(&callee_name) {
                    let source_id = build_source_id(func_stack.last(), file_path);
                    push_reference(
                        references,
                        ReferenceKind::Calls,
                        source_id,
                        &callee_name,
                        vec![
                            CangjieSymbolKind::Function,
                            CangjieSymbolKind::Class, // 构造函数调用如 Point(1,2)
                            CangjieSymbolKind::Struct, // struct 字面量调用
                        ],
                        file_path,
                        index,
                        import_bindings,
                        0.80, // 同文件函数调用：confidence 0.80
                        "cangjie-function-call",
                    );
                }
            }
            if let Some(call) = references.get_mut(before) {
                let pos = node.start_position();
                call.call_position = Some((pos.row + 1, pos.column + 1));
            }
            if references.len() == before && !callee.as_deref().is_some_and(is_builtin_type) {
                if let Some(ctx) = func_stack.last() {
                    evidence.gap(ctx, node, source, callee.as_deref(), binding);
                }
            }
            // 不 return — 继续递归 walk children（callee 表达式内可能有嵌套调用如 foo(bar())）
        }

        // ── Type annotation: variableDeclaration ──
        if kind == "variableDeclaration" {
            if let Some(type_node) = node.child_by_field_name("type") {
                if let Some(type_name) = extract_user_type_name(type_node, source) {
                    let source_id = build_source_id(func_stack.last(), file_path);
                    push_reference(
                        references,
                        ReferenceKind::Uses,
                        source_id,
                        &type_name,
                        vec![
                            CangjieSymbolKind::Class,
                            CangjieSymbolKind::Struct,
                            CangjieSymbolKind::Enum,
                            CangjieSymbolKind::Interface,
                            CangjieSymbolKind::TypeAlias,
                        ],
                        file_path,
                        index,
                        import_bindings,
                        0.60,
                        "cangjie-type-annotation",
                    );
                }
            }
        }

        // ── Type annotation: parameter ──
        if kind == "parameter" {
            for i in 0..node.child_count() {
                if let Some(child) = node.child(idx(i)) {
                    if child.kind() == "userType" {
                        if let Some(type_name) = extract_user_type_name(child, source) {
                            let source_id = build_source_id(func_stack.last(), file_path);
                            push_reference(
                                references,
                                ReferenceKind::Uses,
                                source_id,
                                &type_name,
                                vec![
                                    CangjieSymbolKind::Class,
                                    CangjieSymbolKind::Struct,
                                    CangjieSymbolKind::Enum,
                                    CangjieSymbolKind::Interface,
                                    CangjieSymbolKind::TypeAlias,
                                ],
                                file_path,
                                index,
                                import_bindings,
                                0.60,
                                "cangjie-type-annotation",
                            );
                        }
                    }
                }
            }
        }

        // ── Type annotation: returnType ──
        if kind == "returnType" {
            for i in 0..node.child_count() {
                if let Some(child) = node.child(idx(i)) {
                    if child.kind() == "userType" {
                        if let Some(type_name) = extract_user_type_name(child, source) {
                            let source_id = build_source_id(func_stack.last(), file_path);
                            push_reference(
                                references,
                                ReferenceKind::Uses,
                                source_id,
                                &type_name,
                                vec![
                                    CangjieSymbolKind::Class,
                                    CangjieSymbolKind::Struct,
                                    CangjieSymbolKind::Enum,
                                    CangjieSymbolKind::Interface,
                                    CangjieSymbolKind::TypeAlias,
                                ],
                                file_path,
                                index,
                                import_bindings,
                                0.60,
                                "cangjie-type-annotation",
                            );
                        }
                    }
                }
            }
        }

        // ── Type annotation: typeArguments (generic) ──
        if kind == "typeArguments" {
            for i in 0..node.child_count() {
                if let Some(child) = node.child(idx(i)) {
                    if child.kind() == "userType" {
                        if let Some(type_name) = extract_user_type_name(child, source) {
                            let source_id = build_source_id(func_stack.last(), file_path);
                            push_reference(
                                references,
                                ReferenceKind::Uses,
                                source_id,
                                &type_name,
                                vec![
                                    CangjieSymbolKind::Class,
                                    CangjieSymbolKind::Struct,
                                    CangjieSymbolKind::Enum,
                                    CangjieSymbolKind::Interface,
                                    CangjieSymbolKind::TypeAlias,
                                ],
                                file_path,
                                index,
                                import_bindings,
                                0.60,
                                "cangjie-type-annotation",
                            );
                        }
                    }
                }
            }
        }

        // ── Write/mutation: assignmentExpression ──
        if kind == "assignmentExpression" {
            let children = named_children(node);
            if children.len() >= 2 {
                let lhs = children[0];

                // Detect compound assignment from source text
                let node_text = node.utf8_text(source.as_bytes()).unwrap_or_default();
                let is_compound = node_text.contains("+=")
                    || node_text.contains("-=")
                    || node_text.contains("*=")
                    || node_text.contains("/=");

                // Simple variable write: x = val, x += val
                if lhs.kind() == "atomicVariable" {
                    let var_binding = find_named_child_by_kind(lhs, "varBindingPattern");
                    if let Some(vb) = var_binding {
                        if let Ok(target_name) = vb.utf8_text(source.as_bytes()) {
                            let source_id = build_source_id(func_stack.last(), file_path);
                            let (confidence, reason) = if is_compound {
                                (0.85, "cangjie-modifies-compound")
                            } else {
                                (0.85, "cangjie-modifies-assignment")
                            };

                            if let Some(sid) = source_id {
                                // Local variable write: lookup in same-file index
                                if index
                                    .resolve(
                                        &target_name,
                                        &[
                                            CangjieSymbolKind::Class,
                                            CangjieSymbolKind::Struct,
                                            CangjieSymbolKind::Enum,
                                        ],
                                    )
                                    .is_some()
                                {
                                    references.push(CangjieReference {
                                        call_position: None,
                                        kind: ReferenceKind::Modifies,
                                        source_id: sid,
                                        target_name: target_name.to_string(),
                                        target_kinds: vec![
                                            CangjieSymbolKind::Class,
                                            CangjieSymbolKind::Struct,
                                            CangjieSymbolKind::Enum,
                                        ],
                                        file_path: file_path.to_string(),
                                        target_file: None,
                                        confidence,
                                        reason: reason.to_string(),
                                    });
                                }
                            }
                        }
                    }
                }
                // Field write: obj.field = val, obj.field += val
                else if lhs.kind() == "postfixExpression" {
                    let field_access = find_last_named_child_by_kind(lhs, "fieldAccess");
                    if let Some(fa) = field_access {
                        let atomic_var = find_named_child_by_kind(fa, "atomicVariable");
                        if let Some(av) = atomic_var {
                            let var_binding = find_named_child_by_kind(av, "varBindingPattern");
                            if let Some(vb) = var_binding {
                                if let Ok(target_name) = vb.utf8_text(source.as_bytes()) {
                                    let source_id = build_source_id(func_stack.last(), file_path);
                                    let (confidence, reason) = if is_compound {
                                        (0.80, "cangjie-modifies-field-compound")
                                    } else {
                                        (0.80, "cangjie-modifies-field-write")
                                    };

                                    if let Some(sid) = source_id {
                                        if index
                                            .resolve(
                                                &target_name,
                                                &[
                                                    CangjieSymbolKind::Class,
                                                    CangjieSymbolKind::Struct,
                                                    CangjieSymbolKind::Enum,
                                                ],
                                            )
                                            .is_some()
                                        {
                                            references.push(CangjieReference {
                                                call_position: None,
                                                kind: ReferenceKind::Modifies,
                                                source_id: sid,
                                                target_name: target_name.to_string(),
                                                target_kinds: vec![
                                                    CangjieSymbolKind::Class,
                                                    CangjieSymbolKind::Struct,
                                                    CangjieSymbolKind::Enum,
                                                ],
                                                file_path: file_path.to_string(),
                                                target_file: None,
                                                confidence,
                                                reason: reason.to_string(),
                                            });
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        // ── Continue recursion for non-special nodes ──
        for i in 0..node.child_count() {
            if let Some(child) = node.child(idx(i)) {
                walk(
                    child,
                    source,
                    file_path,
                    type_stack,
                    func_stack,
                    index,
                    import_bindings,
                    references,
                    evidence,
                    scope_cache,
                );
            }
        }
    }

    walk(
        root,
        source,
        &file_path_str,
        &mut type_stack,
        &mut func_stack,
        &index,
        import_bindings,
        &mut references,
        &mut evidence,
        scope_cache,
    );

    Ok(references)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(all(test, feature = "tree-sitter-cangjie"))]
mod tests {
    use super::*;

    fn visibility_symbol(
        name: &str,
        kind: CangjieSymbolKind,
        owner: Option<&str>,
        visibility: crate::CangjieVisibility,
    ) -> CangjieSymbol {
        CangjieSymbol {
            kind,
            name: name.to_string(),
            start_line: 1,
            end_line: 1,
            owner_name: owner.map(str::to_string),
            arity: None,
            declared_visibility: visibility,
            declared_visibility_source: crate::VisibilitySource::Explicit,
            effective_visibility: visibility,
            visibility_source: crate::VisibilitySource::Explicit,
        }
    }

    #[test]
    fn wildcard_binds_only_public_top_level_symbols_inside_package_boundary() {
        let mut map: HashMap<(String, String), Vec<CangjieSymbol>> = HashMap::new();
        map.insert(
            ("/p/lib/math/util.cj".to_string(), "add".to_string()),
            vec![visibility_symbol(
                "add",
                CangjieSymbolKind::Function,
                None,
                crate::CangjieVisibility::Public,
            )],
        );
        map.insert(
            ("/p/lib/math/util.cj".to_string(), "helper".to_string()),
            vec![visibility_symbol(
                "helper",
                CangjieSymbolKind::Function,
                None,
                crate::CangjieVisibility::Internal,
            )],
        );
        map.insert(
            ("/p/lib/math/util.cj".to_string(), "Point.init".to_string()),
            vec![visibility_symbol(
                "Point.init",
                CangjieSymbolKind::Init,
                Some("Point"),
                crate::CangjieVisibility::Public,
            )],
        );
        // 前缀相同但不是同一目录：不能按字符串 starts_with 误绑
        map.insert(
            ("/p/lib/mathx/util.cj".to_string(), "ghost".to_string()),
            vec![visibility_symbol(
                "ghost",
                CangjieSymbolKind::Function,
                None,
                crate::CangjieVisibility::Public,
            )],
        );
        // 子包成员：`import math.*` 不得递归引入 math.child 的声明
        map.insert(
            (
                "/p/lib/math/child/ghost.cj".to_string(),
                "nestedOnly".to_string(),
            ),
            vec![visibility_symbol(
                "nestedOnly",
                CangjieSymbolKind::Function,
                None,
                crate::CangjieVisibility::Public,
            )],
        );
        let packages = HashMap::from([
            ("/p/lib/math/util.cj".to_string(), "math".to_string()),
            ("/p/lib/mathx/util.cj".to_string(), "mathx".to_string()),
            (
                "/p/lib/math/child/ghost.cj".to_string(),
                "math.child".to_string(),
            ),
        ]);
        let index = CrossFileSymbolIndex {
            by_file_and_name: map,
            packages_by_file: packages,
            modules_by_file: HashMap::from([
                ("/p/lib/math/util.cj".to_string(), "/p/lib".to_string()),
                ("/p/lib/mathx/util.cj".to_string(), "/p/lib".to_string()),
                (
                    "/p/lib/math/child/ghost.cj".to_string(),
                    "/p/lib".to_string(),
                ),
                ("/p/lib/main.cj".to_string(), "/p/lib".to_string()),
            ]),
        };

        let found = find_importable_symbols_in_package(
            &index,
            "math",
            &[CangjieSymbolKind::Function, CangjieSymbolKind::Init],
            Some("demo"),
            "/p/lib/main.cj",
        );
        assert_eq!(found.len(), 1, "found: {found:?}");
        assert_eq!(found[0].1.name, "add");
        assert_eq!(found[0].0, "/p/lib/math/util.cj");
        assert!(index.is_importable(
            "/p/lib/math/util.cj",
            "add",
            &[CangjieSymbolKind::Function],
            Some("demo"),
            Some("/p/lib/main.cj")
        ));
        assert!(!index.is_importable(
            "/p/lib/math/util.cj",
            "helper",
            &[CangjieSymbolKind::Function],
            Some("demo"),
            Some("/p/lib/main.cj")
        ));
    }

    #[test]
    fn import_accessibility_uses_package_module_and_visibility() {
        use crate::CangjieVisibility;
        // public 跨包可导入。
        assert!(import_visibility_allows(
            CangjieVisibility::Public,
            Some("a.b"),
            Some("other"),
            false
        ));
        // protected 仅同模块；跨模块即使知道包也不可导入。
        assert!(import_visibility_allows(
            CangjieVisibility::Protected,
            Some("a.b"),
            Some("a"),
            true
        ));
        assert!(!import_visibility_allows(
            CangjieVisibility::Protected,
            Some("a.b"),
            Some("a"),
            false
        ));
        // internal 仅声明包及子包。
        assert!(import_visibility_allows(
            CangjieVisibility::Internal,
            Some("a.b"),
            Some("a.b"),
            true
        ));
        assert!(import_visibility_allows(
            CangjieVisibility::Internal,
            Some("a.b"),
            Some("a.b.child"),
            true
        ));
        assert!(!import_visibility_allows(
            CangjieVisibility::Internal,
            Some("a.b"),
            Some("a"),
            true
        ));
        // private / unknown 不产边；上下文不足也不产边。
        assert!(!import_visibility_allows(
            CangjieVisibility::Private,
            Some("a.b"),
            Some("a.b"),
            true
        ));
        assert!(!import_visibility_allows(
            CangjieVisibility::Unknown,
            Some("a.b"),
            Some("a.b"),
            true
        ));
        assert!(!import_visibility_allows(
            CangjieVisibility::Internal,
            None,
            Some("a.b"),
            true
        ));
    }

    /// Verify BUILTIN_TYPES covers the full set from the TS adapter.
    #[test]
    fn builtin_types_coverage() {
        assert!(is_builtin_type("Int64"));
        assert!(is_builtin_type("Float64"));
        assert!(is_builtin_type("String"));
        assert!(is_builtin_type("Bool"));
        assert!(is_builtin_type("Unit"));
        assert!(is_builtin_type("Nothing"));
        assert!(is_builtin_type("Array"));
        assert!(is_builtin_type("Option"));
        assert!(is_builtin_type("Range"));
        // Not builtin
        assert!(!is_builtin_type("Point"));
        assert!(!is_builtin_type("Size"));
        assert!(!is_builtin_type("MyClass"));
    }

    #[test]
    fn same_file_index_unique_match() {
        let symbols = vec![
            CangjieSymbol {
                kind: CangjieSymbolKind::Class,
                name: "Point".to_string(),
                start_line: 1,
                end_line: 5,
                owner_name: None,
                arity: None,
                declared_visibility: crate::CangjieVisibility::Internal,
                declared_visibility_source: crate::VisibilitySource::LanguageDefault,
                effective_visibility: crate::CangjieVisibility::Internal,
                visibility_source: crate::VisibilitySource::LanguageDefault,
            },
            CangjieSymbol {
                kind: CangjieSymbolKind::Struct,
                name: "Size".to_string(),
                start_line: 7,
                end_line: 10,
                owner_name: None,
                arity: None,
                declared_visibility: crate::CangjieVisibility::Internal,
                declared_visibility_source: crate::VisibilitySource::LanguageDefault,
                effective_visibility: crate::CangjieVisibility::Internal,
                visibility_source: crate::VisibilitySource::LanguageDefault,
            },
        ];
        let index = SameFileIndex::build(&symbols);

        let result = index.resolve(
            "Point",
            &[
                CangjieSymbolKind::Class,
                CangjieSymbolKind::Struct,
                CangjieSymbolKind::Enum,
                CangjieSymbolKind::Interface,
            ],
        );
        assert!(result.is_some());
        assert_eq!(result.unwrap().name, "Point");
        assert_eq!(result.unwrap().kind, CangjieSymbolKind::Class);
    }

    #[test]
    fn same_file_index_no_match() {
        let symbols = vec![CangjieSymbol {
            kind: CangjieSymbolKind::Class,
            name: "Point".to_string(),
            start_line: 1,
            end_line: 5,
            owner_name: None,
            arity: None,
            declared_visibility: crate::CangjieVisibility::Internal,
            declared_visibility_source: crate::VisibilitySource::LanguageDefault,
            effective_visibility: crate::CangjieVisibility::Internal,
            visibility_source: crate::VisibilitySource::LanguageDefault,
        }];
        let index = SameFileIndex::build(&symbols);

        // name not found
        assert!(index
            .resolve("Unknown", &[CangjieSymbolKind::Class])
            .is_none());
    }

    #[test]
    fn same_file_index_ambiguous_multiple_matches() {
        let symbols = vec![
            CangjieSymbol {
                kind: CangjieSymbolKind::Class,
                name: "Point".to_string(),
                start_line: 1,
                end_line: 5,
                owner_name: None,
                arity: None,
                declared_visibility: crate::CangjieVisibility::Internal,
                declared_visibility_source: crate::VisibilitySource::LanguageDefault,
                effective_visibility: crate::CangjieVisibility::Internal,
                visibility_source: crate::VisibilitySource::LanguageDefault,
            },
            CangjieSymbol {
                kind: CangjieSymbolKind::Struct,
                name: "Point".to_string(),
                start_line: 7,
                end_line: 10,
                owner_name: None,
                arity: None,
                declared_visibility: crate::CangjieVisibility::Internal,
                declared_visibility_source: crate::VisibilitySource::LanguageDefault,
                effective_visibility: crate::CangjieVisibility::Internal,
                visibility_source: crate::VisibilitySource::LanguageDefault,
            },
        ];
        let index = SameFileIndex::build(&symbols);

        // Two matches with same name and kind filter includes both → ambiguous
        let result = index.resolve(
            "Point",
            &[CangjieSymbolKind::Class, CangjieSymbolKind::Struct],
        );
        assert!(result.is_none());
    }

    #[test]
    fn same_file_index_kind_filter_excludes() {
        let symbols = vec![
            CangjieSymbol {
                kind: CangjieSymbolKind::Class,
                name: "Point".to_string(),
                start_line: 1,
                end_line: 5,
                owner_name: None,
                arity: None,
                declared_visibility: crate::CangjieVisibility::Internal,
                declared_visibility_source: crate::VisibilitySource::LanguageDefault,
                effective_visibility: crate::CangjieVisibility::Internal,
                visibility_source: crate::VisibilitySource::LanguageDefault,
            },
            CangjieSymbol {
                kind: CangjieSymbolKind::Function,
                name: "Point".to_string(),
                start_line: 7,
                end_line: 10,
                owner_name: None,
                arity: None,
                declared_visibility: crate::CangjieVisibility::Internal,
                declared_visibility_source: crate::VisibilitySource::LanguageDefault,
                effective_visibility: crate::CangjieVisibility::Internal,
                visibility_source: crate::VisibilitySource::LanguageDefault,
            },
        ];
        let index = SameFileIndex::build(&symbols);

        // Only Class matches because Function is not in target_kinds
        let result = index.resolve(
            "Point",
            &[CangjieSymbolKind::Class, CangjieSymbolKind::Struct],
        );
        assert!(result.is_some());
        assert_eq!(result.unwrap().kind, CangjieSymbolKind::Class);
    }
}
