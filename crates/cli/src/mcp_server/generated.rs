//! 生成代码溯源：版本化 manifest 或受控文件头（spec → generator identity → generated file）。
//!
//! 不凭 `*_generated.cj` 文件名猜来源，不执行生成器，不做宏展开。
//! 没有符号映射时只报告文件级潜在影响；manifest 可判定 SDK snapshot/artifacts 的消费面。
use super::*;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;

const MANIFEST_CANDIDATES: [&str; 2] =
    ["codelattice.generated.json", ".codelattice/generated.json"];
const MAX_MANIFEST_BYTES: u64 = 512 * 1024;
const MAX_HEADER_BYTES: usize = 2048;

#[derive(Clone, Debug)]
pub(super) struct Entry {
    pub generated_file: String,
    pub spec: Option<String>,
    pub generator: Option<String>,
    pub role: Option<String>,
    pub surface: Option<String>,
    /// `(target symbol id or name, generated symbol or spec ref)` 符号映射（可选）。
    pub symbols: Vec<(String, Option<String>)>,
    pub basis: &'static str,
}

impl Entry {
    fn json(&self, symbol_mapped: bool) -> Value {
        json!({
            "generatedFile": self.generated_file,
            "spec": self.spec,
            "generator": self.generator,
            "role": self.role,
            "surface": self.surface,
            "symbolMapped": symbol_mapped,
            "basis": self.basis,
        })
    }
}

pub(super) struct Index {
    pub loaded: bool,
    pub manifest_path: Option<String>,
    pub entries: Vec<Entry>,
    pub gaps: Vec<Value>,
    headers: Mutex<HashMap<String, Option<Entry>>>,
}

fn clean_rel(path: &str) -> Option<String> {
    let p = path.trim().replace('\\', "/");
    let p = p.trim_start_matches("./");
    if p.is_empty() || p.starts_with('/') || p.split('/').any(|s| s == ".." || s.is_empty()) {
        return None;
    }
    Some(p.to_string())
}

fn generator_identity(v: &Value) -> Option<String> {
    match v {
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
        Value::Object(map) => {
            let id = map.get("id").and_then(Value::as_str)?.trim();
            if id.is_empty() {
                return None;
            }
            match map.get("version").and_then(Value::as_str) {
                Some(version) if !version.trim().is_empty() => {
                    Some(format!("{id}@{}", version.trim()))
                }
                _ => Some(id.to_string()),
            }
        }
        _ => None,
    }
}

fn parse_entry(raw: &Value, basis: &'static str) -> Result<Entry, String> {
    let generated_file = raw["generatedFile"]
        .as_str()
        .and_then(clean_rel)
        .ok_or_else(|| "missing or invalid generatedFile".to_string())?;
    let spec = raw["spec"].as_str().and_then(clean_rel);
    let generator = if raw.get("generator").is_some() {
        generator_identity(&raw["generator"])
    } else {
        None
    };
    if spec.is_none() || generator.is_none() {
        return Err("entry requires both spec and generator identity".into());
    }
    let role = raw["role"].as_str().and_then(|r| match r {
        "production" | "test" | "example" | "sdkSnapshot" => Some(r.to_string()),
        _ => None,
    });
    let surface = raw["surface"].as_str().and_then(|s| match s {
        "independent" | "duplicate" | "unknown" => Some(s.to_string()),
        _ => None,
    });
    let mut symbols = Vec::new();
    if let Some(items) = raw["symbols"].as_array() {
        for item in items {
            if let Some(target) = item["target"].as_str().filter(|s| !s.trim().is_empty()) {
                symbols.push((
                    target.trim().to_string(),
                    item["generatedSymbol"].as_str().map(str::to_string),
                ));
            }
        }
    }
    Ok(Entry {
        generated_file,
        spec,
        generator,
        role,
        surface,
        symbols,
        basis,
    })
}

fn parse_header(file: &str, content: &str) -> Option<Entry> {
    for line in content.lines().take(20) {
        let line = line.trim();
        let Some(rest) = line.strip_prefix("// codelattice:generated v1") else {
            continue;
        };
        let mut spec = None;
        let mut generator = None;
        let mut role = None;
        let mut surface = None;
        let mut valid = rest.is_empty() || rest.starts_with(char::is_whitespace);
        for token in rest.split_whitespace() {
            let Some((key, value)) = token.split_once('=') else {
                valid = false;
                break;
            };
            match key {
                "spec" => spec = clean_rel(value),
                "generator" => {
                    if !value.is_empty()
                        && value.chars().all(|c| {
                            c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '@' | '/')
                        })
                    {
                        generator = Some(value.to_string());
                    }
                }
                "role" => {
                    if matches!(value, "production" | "test" | "example" | "sdkSnapshot") {
                        role = Some(value.to_string());
                    }
                }
                "surface" => {
                    if matches!(value, "independent" | "duplicate" | "unknown") {
                        surface = Some(value.to_string());
                    }
                }
                _ => valid = false,
            }
        }
        if valid {
            if let (Some(spec), Some(generator)) = (spec, generator) {
                return Some(Entry {
                    generated_file: file.to_string(),
                    spec: Some(spec),
                    generator: Some(generator),
                    role,
                    surface,
                    symbols: Vec::new(),
                    basis: "file-header",
                });
            }
        }
        return None;
    }
    None
}

impl Index {
    pub(super) fn load(root: &Path, _nodes: &HashMap<String, Arc<Value>>) -> Self {
        let mut index = Self {
            loaded: false,
            manifest_path: None,
            entries: Vec::new(),
            gaps: Vec::new(),
            headers: Mutex::new(HashMap::new()),
        };
        if root.as_os_str().is_empty() {
            return index;
        }
        for candidate in MANIFEST_CANDIDATES {
            let path = root.join(candidate);
            let meta = match path.symlink_metadata() {
                Ok(m) if m.is_file() => m,
                _ => continue,
            };
            if meta.len() > MAX_MANIFEST_BYTES {
                index.gaps.push(json!({
                    "kind": "generatedManifestTooLarge",
                    "file": candidate,
                    "limitBytes": MAX_MANIFEST_BYTES,
                    "blocking": true,
                }));
                return index;
            }
            let bytes = match std::fs::read(&path) {
                Ok(b) => b,
                Err(_) => continue,
            };
            let raw: Value = match serde_json::from_slice(&bytes) {
                Ok(v) => v,
                Err(_) => {
                    index.gaps.push(json!({
                        "kind": "generatedManifestInvalid",
                        "file": candidate,
                        "reason": "invalid JSON",
                        "blocking": true,
                    }));
                    return index;
                }
            };
            index.loaded = true;
            index.manifest_path = Some(candidate.to_string());
            if raw["schemaVersion"] != "codelattice.generated.v1" {
                index.gaps.push(json!({
                    "kind": "generatedManifestUnsupportedSchema",
                    "file": candidate,
                    "schemaVersion": raw["schemaVersion"],
                    "blocking": true,
                }));
                return index;
            }
            let Some(entries) = raw["entries"].as_array() else {
                index.gaps.push(json!({
                    "kind": "generatedManifestInvalid",
                    "file": candidate,
                    "reason": "missing entries array",
                    "blocking": true,
                }));
                return index;
            };
            for item in entries {
                match parse_entry(item, "manifest") {
                    Ok(entry) => index.entries.push(entry),
                    Err(reason) => index.gaps.push(json!({
                        "kind": "generatedManifestEntryInvalid",
                        "file": candidate,
                        "reason": reason,
                        "blocking": true,
                    })),
                }
            }
            return index;
        }
        index
    }

    /// manifest 中为文件显式声明的角色/消费面（用于替代纯路径猜测）。
    pub(super) fn file_override(&self, file: &str) -> Option<(String, Option<String>, String)> {
        let file = clean_rel(file)?;
        let entry = self.entries.iter().find(|e| e.generated_file == file)?;
        if entry.role.is_none() && entry.surface.is_none() {
            return None;
        }
        Some((
            entry
                .role
                .clone()
                .unwrap_or_else(|| "production".to_string()),
            entry.surface.clone(),
            format!("manifest:{}", entry.basis),
        ))
    }

    fn header_for(&self, root: &Path, file: &str) -> Option<Entry> {
        let key = clean_rel(file)?;
        if let Ok(mut cache) = self.headers.lock() {
            if let Some(cached) = cache.get(&key) {
                return cached.clone();
            }
            let path = root.join(&key);
            let parsed = (|| {
                let meta = path.metadata().ok()?;
                if !meta.is_file() {
                    return None;
                }
                // 只读文件头固定字节，绝不因超大文件复制整份源码。
                use std::io::Read;
                let mut buf = vec![0u8; MAX_HEADER_BYTES];
                let mut f = std::fs::File::open(&path).ok()?;
                let n = f.read(&mut buf).ok()?;
                buf.truncate(n);
                let text = String::from_utf8_lossy(&buf);
                parse_header(&key, &text)
            })();
            cache.insert(key, parsed.clone());
            return parsed;
        }
        None
    }

    /// 目标节点/文件的生成溯源投影。`symbol` 为节点 id 或显示名。
    pub(super) fn evidence_for(
        &self,
        root: &Path,
        file: &str,
        symbol_id: &str,
        symbol_name: &str,
    ) -> Value {
        let mut provenance: Vec<Value> = Vec::new();
        let mut file_level_only = false;
        let mut gaps: Vec<Value> = self.gaps.clone();
        let clean = clean_rel(file).unwrap_or_default();

        let matches_symbol = |e: &Entry| -> bool {
            !symbol_id.is_empty()
                && e.symbols
                    .iter()
                    .any(|(target, _)| target == symbol_id || target == symbol_name)
        };
        let mut target_entries: Vec<&Entry> = self
            .entries
            .iter()
            .filter(|e| {
                e.generated_file == clean
                    || e.spec.as_deref() == Some(clean.as_str())
                    || matches_symbol(e)
            })
            .collect();
        if let Some(header) = self.header_for(root, &clean) {
            // 同一文件 manifest 已声明时保留两者来源，不静默覆盖。
            if !target_entries
                .iter()
                .any(|e| e.generated_file == clean && e.basis == "file-header")
            {
                let header = Entry {
                    basis: "file-header",
                    ..header
                };
                provenance.push(header.json(false));
                if !matches_symbol(&header) {
                    file_level_only = true;
                }
            }
        }
        for entry in target_entries.drain(..) {
            let mapped = matches_symbol(entry);
            provenance.push(entry.json(mapped));
            if !mapped && entry.generated_file == clean {
                file_level_only = true;
            }
        }
        // 目标是 spec 时列出生成输出（没有符号映射只给文件级）。
        let spec_outputs: Vec<Value> = self
            .entries
            .iter()
            .filter(|e| e.spec.as_deref() == Some(clean.as_str()))
            .map(|e| {
                let mapped = matches_symbol(e);
                if !mapped {
                    file_level_only = true;
                }
                e.json(mapped)
            })
            .collect();
        if file_level_only {
            gaps.push(json!({
                "kind": "generatedFileNoSymbolMapping",
                "file": clean,
                "basis": "manifest_or_header_without_symbol_map",
                "impactGranularity": "file_level_only",
                "blocking": true,
                "generatorExecuted": false,
            }));
        }
        let has_target = !provenance.is_empty() || !spec_outputs.is_empty();
        json!({
            "schemaVersion": "codelattice.generated.v1",
            "status": if has_target { "proven" } else if self.loaded { "not_generated" } else { "not_configured" },
            "manifestPath": self.manifest_path,
            "manifestLoaded": self.loaded,
            "provenance": provenance,
            "specOutputs": spec_outputs,
            "fileLevelOnly": file_level_only,
            "gaps": gaps,
            "generatorExecuted": false,
            "staticOnly": true,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn manifest_provenance_symbol_mapping_and_file_level_gap() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(
            root.join("codelattice.generated.json"),
            r#"{
              "schemaVersion": "codelattice.generated.v1",
              "entries": [
                {
                  "generatedFile": "src/gen.cj",
                  "spec": "spec/ui.yaml",
                  "generator": {"id": "cjgui-gen", "version": "1.0"},
                  "role": "sdkSnapshot",
                  "surface": "duplicate",
                  "symbols": [{"target": "sym:gen", "generatedSymbol": "Ui.build"}]
                },
                {
                  "generatedFile": "src/gen2.cj",
                  "spec": "spec/ui.yaml",
                  "generator": "cjgui-gen@1.0"
                }
              ]
            }"#,
        )
        .unwrap();
        let index = Index::load(root, &HashMap::new());
        assert!(index.loaded);
        assert_eq!(
            index.file_override("src/gen.cj"),
            Some((
                "sdkSnapshot".to_string(),
                Some("duplicate".to_string()),
                "manifest:manifest".to_string()
            ))
        );
        let first = index.evidence_for(root, "src/gen.cj", "sym:gen", "Ui.build");
        assert_eq!(first["status"], "proven");
        assert_eq!(first["fileLevelOnly"], false);
        assert_eq!(first["provenance"][0]["basis"], "manifest");
        assert_eq!(first["provenance"][0]["symbolMapped"], true);
        assert_eq!(first["generatorExecuted"], false);
        let second = index.evidence_for(root, "src/gen2.cj", "sym:gen2", "Ui.other");
        assert_eq!(second["fileLevelOnly"], true);
        assert!(second["gaps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|g| g["kind"] == "generatedFileNoSymbolMapping" && g["blocking"] == true));
        let spec = index.evidence_for(root, "spec/ui.yaml", "", "");
        assert_eq!(spec["specOutputs"].as_array().unwrap().len(), 2);
        assert_eq!(spec["fileLevelOnly"], true);
    }

    #[test]
    fn controlled_header_is_recognized_but_filename_alone_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(
            root.join("src/header_gen.cj"),
            "// codelattice:generated v1 spec=spec/a.yaml generator=gen@2 role=example\npackage demo\n",
        )
        .unwrap();
        std::fs::write(
            root.join("src/foo_generated.cj"),
            "package demo\npublic func notTraceable(): Unit {}\n",
        )
        .unwrap();
        let index = Index::load(root, &HashMap::new());
        let header = index.evidence_for(root, "src/header_gen.cj", "sym:x", "x");
        assert!(header["status"] == "proven", "header={header:#}");
        assert_eq!(header["provenance"][0]["basis"], "file-header");
        assert_eq!(header["provenance"][0]["generator"], "gen@2");
        assert_eq!(header["provenance"][0]["role"], "example");
        let untraceable = index.evidence_for(root, "src/foo_generated.cj", "sym:y", "y");
        assert!(
            untraceable["status"] == "not_configured",
            "untraceable={untraceable:#}"
        );
        assert!(untraceable["provenance"].as_array().unwrap().is_empty());
    }

    #[test]
    fn invalid_manifest_schema_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(
            root.join("codelattice.generated.json"),
            r#"{"schemaVersion":"v999","entries":[]}"#,
        )
        .unwrap();
        let index = Index::load(root, &HashMap::new());
        assert!(index.loaded);
        assert_eq!(index.entries.len(), 0);
        assert!(index
            .gaps
            .iter()
            .any(|g| g["kind"] == "generatedManifestUnsupportedSchema" && g["blocking"] == true));
    }

    #[test]
    fn sdk_snapshot_and_artifact_surfaces_are_explicit_not_guessed() {
        let dir = tempfile::tempdir().unwrap();
        let index = Index::load(dir.path(), &HashMap::new());
        let sdk = super::super::call_evidence::classify_file("sdk/api.cj", &index);
        assert_eq!(sdk.role, "sdkSnapshot");
        assert_eq!(sdk.surface.as_deref(), Some("independent"));
        let artifacts = super::super::call_evidence::classify_file("artifacts/api.cj", &index);
        assert_eq!(artifacts.role, "sdkSnapshot");
        assert_eq!(artifacts.surface.as_deref(), Some("unknown"));
        let test = super::super::call_evidence::classify_file("tests/api_test.cj", &index);
        assert_eq!(test.role, "test");
        let example = super::super::call_evidence::classify_file("examples/demo.cj", &index);
        assert_eq!(example.role, "example");
        let prod = super::super::call_evidence::classify_file("src/api.cj", &index);
        assert_eq!(prod.role, "production");
        let _ = Arc::new(0);
    }
}
