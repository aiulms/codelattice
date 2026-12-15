//! 导入表只记录可达声明，函数签名与条件在整图齐备后再校验。
use super::*;
use crate::extractors::imports::{CangjieImport, ImportVisibility};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

#[derive(Default)]
pub(crate) struct FunctionImports {
    pub(crate) names: HashMap<String, ImportedName>,
    pub(crate) unknown_stars: BTreeSet<String>,
}

#[derive(Default)]
pub(crate) struct ImportedName {
    // 同一声明被显式和通配重复导入时保留较强的证据。
    pub(crate) targets: BTreeMap<String, ImportKind>,
    pub(crate) unknown: BTreeSet<String>,
}

impl FunctionImports {
    pub(super) fn wildcard(
        &mut self,
        import: &CangjieImport,
        package: Option<&str>,
        packages: &BTreeMap<PathBuf, String>,
        imports: &BTreeMap<PathBuf, Vec<CangjieImport>>,
    ) {
        // 外部包、未找到声明包或含重导出时，不能把缺少索引当成没有同名导出。
        let mut found = false;
        for (path, name) in packages {
            if Some(name.as_str()) != package {
                continue;
            }
            found = true;
            if imports
                .get(path)
                .into_iter()
                .flatten()
                .any(|i| i.visibility != ImportVisibility::Private)
            {
                found = false;
                break;
            }
        }
        if !found {
            self.unknown_stars.insert(import.raw_path.clone());
        }
    }
}

// 只索引被导入的文件。用与图相同的 ID 生成顺序，避免重载或条件分支共用身份。
type FileSymbols<'a> = HashMap<&'a str, Vec<(&'a CangjieSymbol, String)>>;
pub(super) struct Targets<'a> {
    files: HashMap<String, FileSymbols<'a>>,
    index: &'a CrossFileSymbolIndex,
    symbols: &'a BTreeMap<PathBuf, Vec<CangjieSymbol>>,
    root: &'a Path,
}
impl<'a> Targets<'a> {
    pub(super) fn new(
        index: &'a CrossFileSymbolIndex,
        symbols: &'a BTreeMap<PathBuf, Vec<CangjieSymbol>>,
        root: &'a Path,
    ) -> Self {
        Self {
            files: HashMap::new(),
            index,
            symbols,
            root,
        }
    }
    pub(super) fn record(
        &mut self,
        entry: &mut ImportedName,
        file: &str,
        name: &str,
        kind: ImportKind,
        import: &CangjieImport,
    ) {
        let index = self.index;
        let source = &import.file_path;
        let by_name = self.files.entry(file.to_owned()).or_insert_with(|| {
            let path = Path::new(file);
            let mut names: HashMap<_, Vec<_>> = HashMap::new();
            for (s, id, _) in crate::graph::symbol_ids(path, self.root, &self.symbols[path]) {
                if s.owner_name.is_none() {
                    names.entry(s.name.as_str()).or_default().push((s, id));
                }
            }
            names
        });
        for (s, id) in by_name.get(name).into_iter().flatten() {
            if !import_visibility_allows(
                s.effective_visibility,
                index.packages_by_file.get(file).map(String::as_str),
                index.packages_by_file.get(source).map(String::as_str),
                index.shares_module(file, Some(source)),
            ) {
                continue;
            }
            if s.kind != CangjieSymbolKind::Function {
                // 同名非函数不能转成自由函数调用。构造器仍走原解析路径。
                entry.unknown.insert(import.raw_path.clone());
                continue;
            }
            let previous = entry.targets.entry(id.clone()).or_insert(kind);
            if kind == ImportKind::ExplicitImport {
                *previous = kind;
            }
        }
    }
}
