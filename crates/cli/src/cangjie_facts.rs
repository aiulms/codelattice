//! 仅按需读取磁盘文件事实；不将源码、语法树或整个文件索引留在 MCP 内存。
use gitnexus_analysis_engine::{AnalysisArtifact, AnalysisStage, ArtifactCache, CacheKey};
use gitnexus_cangjie::{
    graph::{FileFacts, FileStore},
    project::CangjieProject,
};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

const VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), "-cj-files-8");
const MAX_SOURCE: usize = 256 * 1024;
const MAX_ENTRY: u64 = 4 * 1024 * 1024;

pub struct Store {
    cache: ArtifactCache,
    keys: HashMap<PathBuf, CacheKey>,
    manifest: Option<String>,
}

fn digest(data: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(data))
}

pub fn open(root: &Path) -> Option<Store> {
    let dir = crate::mcp_server::get_persistent_cache_dir()?;
    let canonical = root.canonicalize().ok()?;
    // 暂存临时副本与工作树不混用，避免按每个 index 版本长期积累文件目录。
    if canonical.starts_with(dir.canonicalize().ok()?) {
        return None;
    }
    let slot = digest(canonical.as_os_str().as_encoded_bytes());
    Some(Store {
        cache: ArtifactCache::new(Some(dir.join("cj-files").join(slot))),
        keys: HashMap::new(),
        manifest: None,
    })
}

fn manifests(project: &CangjieProject) -> Option<String> {
    let mut hash = Sha256::new();
    hash.update(serde_json::to_vec(&project.consumer_scopes).ok()?);
    for manifest_path in &project.manifest_files {
        let dir = manifest_path.as_os_str().as_encoded_bytes();
        hash.update((dir.len() as u64).to_le_bytes());
        hash.update(dir);
        match std::fs::read(&manifest_path) {
            Ok(data) => {
                hash.update([1u8]);
                hash.update(Sha256::digest(data));
            }
            Err(_) => hash.update([0u8]),
        }
    }
    Some(format!("{:x}", hash.finalize()))
}

impl FileStore for Store {
    fn begin(&mut self, project: &CangjieProject) {
        self.keys.clear();
        self.manifest = manifests(project);
    }

    fn load(&mut self, path: &Path, source: &str) -> Option<FileFacts> {
        if source.len() > MAX_SOURCE {
            return None;
        }
        let key = CacheKey {
            path: digest(path.as_os_str().as_encoded_bytes()),
            content_hash: digest(source),
            language: "cangjie".into(),
            adapter_version: format!("{VERSION}:{}", self.manifest.as_ref()?),
            parser_version: "tree-sitter-cangjie-3".into(),
            stage: "file-facts".into(),
            engine_version: "1.3".into(),
        };
        self.keys.insert(path.to_owned(), key.clone());
        let artifact = self.cache.read_verified(&key, MAX_ENTRY)?;
        let raw = artifact.data.as_str()?;
        if artifact.task_id != digest(raw) {
            return None;
        }
        serde_json::from_str(raw).ok()
    }

    fn admits(&self, path: &Path) -> bool {
        self.keys.contains_key(path)
    }

    fn save(&mut self, path: &Path, unit: &FileFacts) {
        let Some(key) = self.keys.remove(path) else {
            return;
        };
        // 巨型单文件不做两层 JSON 展开。超限或写入失败只影响复用。
        let Ok(raw) = serde_json::to_string(unit) else {
            return;
        };
        if raw.len() as u64 + 4096 > MAX_ENTRY {
            return;
        }

        let Ok(cache_key) = serde_json::to_string(&key) else {
            return;
        };

        let artifact = AnalysisArtifact {
            schema_version: "1".into(),
            task_id: digest(&raw),
            stage: AnalysisStage::Reference,
            language: key.language.clone(),
            unit_id: key.path.clone(),
            cache_key: Some(cache_key),
            data: raw.into(),
            error: None,
            duration_ms: 0,
            generated_from: Default::default(),
        };
        self.cache.store_persistent_only(key, &artifact);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gitnexus_cangjie::project::{build_project_model_with_options, CangjieProjectOptions};

    #[test]
    fn manifest_fingerprint_handles_external_path_dependency_module_dir() {
        let base = std::env::temp_dir().join(format!(
            "cl-cangjie-facts-manifest-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&base);
        let app = base.join("app");
        let addon = base.join("addon");
        std::fs::create_dir_all(app.join("src")).unwrap();
        std::fs::create_dir_all(addon.join("src")).unwrap();
        std::fs::write(
            app.join("cjpm.toml"),
            "[package]\nname = \"app\"\nversion = \"1.0.0\"\nsrc-dir = \"src\"\n[dependencies]\naddon = { path = \"../addon\" }\n",
        )
        .unwrap();
        std::fs::write(app.join("src/main.cj"), "package app\n").unwrap();
        std::fs::write(
            addon.join("cjpm.toml"),
            "[package]\nname = \"addon\"\nversion = \"1.0.0\"\nsrc-dir = \"src\"\n",
        )
        .unwrap();
        std::fs::write(addon.join("src/lib.cj"), "package addon\n").unwrap();

        let project =
            build_project_model_with_options(&app, &CangjieProjectOptions::default()).unwrap();
        assert!(project
            .packages
            .iter()
            .any(|package| package.module_dir == "../addon"));
        let first = manifests(&project).expect("manifest fingerprint");
        std::fs::write(
            addon.join("cjpm.toml"),
            "[package]\nname = \"addon\"\nversion = \"1.0.1\"\nsrc-dir = \"src\"\n",
        )
        .unwrap();
        let project =
            build_project_model_with_options(&app, &CangjieProjectOptions::default()).unwrap();
        let second = manifests(&project).expect("manifest fingerprint");
        assert_ne!(
            first, second,
            "external dependency manifest must invalidate cache"
        );
        let _ = std::fs::remove_dir_all(base);
    }
}
