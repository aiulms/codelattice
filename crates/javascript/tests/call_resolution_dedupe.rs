//! Integration tests for JavaScript `CALLS` edge deduplication,
//! import-scoped resolution, and builtin/prototype method denoising.

#[cfg(feature = "tree-sitter-javascript")]
mod tests {
    use std::collections::{BTreeMap, HashSet};
    use std::path::PathBuf;

    use gitnexus_javascript::extractors::{extract_js_file, JsLanguage};
    use gitnexus_javascript::graph::{build_js_graph, JsEdgeKind};
    use gitnexus_javascript::{JsModuleResolver, JsProject, JsProjectKind};

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "codelattice-js-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn js_calls_dedupe_imports_and_builtin_guard() {
        let dir = temp_dir("dedupe");
        let helper_file = dir.join("helper.js");
        let main_file = dir.join("main.js");

        let helper_src = r#"export function helper(x) {
  return x + 1;
}

export class Noise {
  log() {}
  map() {}
}
"#;
        let main_src = r#"import { helper } from "./helper.js";

export function caller(items) {
  console.log("start");
  const a = helper(1);
  const b = helper(a);
  return items.map((n) => n + b);
}
"#;
        std::fs::write(&helper_file, helper_src).unwrap();
        std::fs::write(&main_file, main_src).unwrap();

        let mut syms = BTreeMap::new();
        let mut imps = BTreeMap::new();
        let mut refs = BTreeMap::new();

        for (file, src) in [(&helper_file, helper_src), (&main_file, main_src)] {
            let ext = extract_js_file(src, JsLanguage::JavaScript);
            syms.insert(file.clone(), ext.symbols);
            imps.insert(file.clone(), ext.imports);
            refs.insert(file.clone(), ext.references);
        }

        let project = JsProject {
            root: dir.clone(),
            kind: JsProjectKind::JavaScript,
            manifest: None,
            source_files: vec![helper_file, main_file],
        };
        let resolver = JsModuleResolver::new(dir.clone());
        let graph = build_js_graph(&project, &syms, &imps, &refs, Some(&resolver));
        let _ = std::fs::remove_dir_all(&dir);

        // 严守边三元组唯一性（duplicate_edges == 0）。
        let mut seen = HashSet::new();
        for e in &graph.edges {
            assert!(
                seen.insert((e.kind, e.source.clone(), e.target.clone())),
                "duplicate JS edge triple: {e:?}"
            );
        }

        let name_of = |id: &str| {
            graph
                .nodes
                .iter()
                .find(|n| n.id == id)
                .and_then(|n| n.properties["name"].as_str())
                .unwrap_or("")
                .to_string()
        };

        let call_edges: Vec<_> = graph
            .edges
            .iter()
            .filter(|e| e.kind == JsEdgeKind::Calls)
            .collect();

        let caller_to_helper = call_edges
            .iter()
            .find(|e| {
                name_of(e.source.as_deref().unwrap_or("")) == "caller"
                    && name_of(&e.target) == "helper"
            })
            .expect("caller -> helper CALLS edge must exist");

        assert_eq!(
            caller_to_helper.properties.as_ref().unwrap()["callCount"],
            2,
            "repeated calls to helper must aggregate into callCount == 2"
        );
        assert!(
            !call_edges
                .iter()
                .any(|e| matches!(name_of(&e.target).as_str(), "log" | "map")),
            "console.log / items.map must not bind to Noise methods: {call_edges:?}"
        );
    }
}
