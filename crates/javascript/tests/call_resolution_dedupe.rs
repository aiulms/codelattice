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

    #[test]
    fn js_ambiguous_calls_emit_call_evidence_and_reverse_index() {
        let dir = temp_dir("evidence");
        let a_file = dir.join("a.js");
        let b_file = dir.join("b.js");
        let main_file = dir.join("main.js");

        let a_src = "export function ping() { return 1; }\n";
        let b_src = "export function ping() { return 2; }\n";
        let main_src = r#"export function caller() {
  missingFn();
  return ping();
}
"#;
        std::fs::write(&a_file, a_src).unwrap();
        std::fs::write(&b_file, b_src).unwrap();
        std::fs::write(&main_file, main_src).unwrap();

        let mut syms = BTreeMap::new();
        let mut imps = BTreeMap::new();
        let mut refs = BTreeMap::new();
        for (file, src) in [(&a_file, a_src), (&b_file, b_src), (&main_file, main_src)] {
            let ext = extract_js_file(src, JsLanguage::JavaScript);
            syms.insert(file.clone(), ext.symbols);
            imps.insert(file.clone(), ext.imports);
            refs.insert(file.clone(), ext.references);
        }

        let project = JsProject {
            root: dir.clone(),
            kind: JsProjectKind::JavaScript,
            manifest: None,
            source_files: vec![a_file, b_file, main_file],
        };
        let resolver = JsModuleResolver::new(dir.clone());
        let graph = build_js_graph(&project, &syms, &imps, &refs, Some(&resolver));
        let _ = std::fs::remove_dir_all(&dir);

        let caller = graph
            .nodes
            .iter()
            .find(|n| n.properties["name"] == "caller")
            .expect("caller node must exist");
        let sites = caller.properties["unresolvedCalls"]
            .as_array()
            .expect("caller should have unresolvedCalls");
        let ping_site = sites
            .iter()
            .find(|s| s["expression"] == "ping")
            .expect("ambiguous ping site must be recorded");
        assert_eq!(ping_site["candidateCount"], 2);
        assert!(
            sites
                .iter()
                .any(|s| s["expression"] == "missingFn" && s["candidateCount"] == 0),
            "unresolved missingFn must be recorded: {sites:?}"
        );

        let pings: Vec<_> = graph
            .nodes
            .iter()
            .filter(|n| n.properties["name"] == "ping")
            .collect();
        assert_eq!(pings.len(), 2);
        for p in pings {
            let possible = p.properties["possibleCallerIds"]
                .as_array()
                .expect("ping candidate must have possibleCallerIds");
            assert!(
                possible.iter().any(|id| id.as_str() == Some(&caller.id)),
                "possibleCallerIds must reference caller: {possible:?}"
            );
        }
    }

    #[test]
    fn js_optional_chain_dynamic_import_and_jsx_component() {
        let dir = temp_dir("jsx-opt");
        let file = dir.join("app.jsx");
        let src = r#"function Badge() {
  return <span>ok</span>;
}

export async function renderView(svc) {
  await import("./chunk.js");
  svc?.customAction();
  return <div><Badge /></div>;
}
"#;
        std::fs::write(&file, src).unwrap();
        let ext = extract_js_file(src, JsLanguage::Jsx);
        let mut syms = BTreeMap::new();
        let mut imps = BTreeMap::new();
        let mut refs = BTreeMap::new();
        syms.insert(file.clone(), ext.symbols);
        imps.insert(file.clone(), ext.imports);
        refs.insert(file.clone(), ext.references);

        let project = JsProject {
            root: dir.clone(),
            kind: JsProjectKind::Jsx,
            manifest: None,
            source_files: vec![file],
        };
        let graph = build_js_graph(&project, &syms, &imps, &refs, None);
        let _ = std::fs::remove_dir_all(&dir);

        let name_of = |id: &str| {
            graph
                .nodes
                .iter()
                .find(|n| n.id == id)
                .and_then(|n| n.properties["name"].as_str())
                .unwrap_or("")
                .to_string()
        };

        assert!(
            graph.edges.iter().any(|e| {
                e.kind == JsEdgeKind::Calls
                    && name_of(e.source.as_deref().unwrap_or("")) == "renderView"
                    && name_of(&e.target) == "Badge"
            }),
            "JSX <Badge /> should emit renderView -> Badge CALLS edge"
        );
        let rv = graph
            .nodes
            .iter()
            .find(|n| n.properties["name"] == "renderView")
            .unwrap();
        let sites = rv.properties["unresolvedCalls"]
            .as_array()
            .expect("svc?.customAction should be tracked");
        assert!(
            sites.iter().all(|s| s["expression"] != "import"),
            "dynamic import() must not appear in unresolvedCalls: {sites:?}"
        );
        assert!(
            sites.iter().any(|s| s["expression"] == "svc.customAction"),
            "optional chain should normalize to svc.customAction: {sites:?}"
        );
    }

    #[test]
    fn js_skips_minified_files_and_dedupes_same_line_node_ids() {
        let dir = temp_dir("minified-and-dup-ids");
        std::fs::write(dir.join("app.js"), "var r = 1; var r = 2;\n").unwrap();
        std::fs::write(dir.join("jquery.min.js"), "var a=1;var a=2;\n").unwrap();
        std::fs::write(dir.join("bundle.MIN.mjs"), "export var b=1;\n").unwrap();

        let listed = gitnexus_javascript::list_source_files(&dir).unwrap();
        assert_eq!(
            listed.len(),
            1,
            "minified JS bundles must be skipped: {listed:?}"
        );
        assert_eq!(listed[0].file_name().unwrap(), "app.js");

        let src = std::fs::read_to_string(&listed[0]).unwrap();
        let ext = extract_js_file(&src, JsLanguage::JavaScript);
        let mut syms = BTreeMap::new();
        syms.insert(listed[0].clone(), ext.symbols);
        let project = JsProject {
            root: dir.clone(),
            kind: JsProjectKind::JavaScript,
            manifest: None,
            source_files: listed,
        };
        let graph = build_js_graph(&project, &syms, &BTreeMap::new(), &BTreeMap::new(), None);
        let _ = std::fs::remove_dir_all(&dir);

        let mut ids = HashSet::new();
        for node in &graph.nodes {
            assert!(
                ids.insert(node.id.clone()),
                "duplicate node ID emitted: {}",
                node.id
            );
        }
        assert!(
            graph
                .nodes
                .iter()
                .filter(|n| n.properties["name"] == "r")
                .count()
                >= 2,
            "same-line declarations should both be preserved with unique IDs"
        );
    }

    #[test]
    fn js_denoises_super_expect_node_and_nested_this_push() {
        let dir = temp_dir("js-denoise");
        let file = dir.join("app.js");
        let src = r#"class Child extends Base {
  constructor() {
    super();
  }
  run() {
    expect(1);
    this.items.push("x");
    fs.readFileSync("a");
    realMissingJs();
  }
}
"#;
        std::fs::write(&file, src).unwrap();
        let ext = extract_js_file(src, JsLanguage::JavaScript);
        let mut syms = BTreeMap::new();
        let mut refs = BTreeMap::new();
        syms.insert(file.clone(), ext.symbols);
        refs.insert(file.clone(), ext.references);
        let project = JsProject {
            root: dir.clone(),
            kind: JsProjectKind::JavaScript,
            manifest: None,
            source_files: vec![file],
        };
        let graph = build_js_graph(&project, &syms, &BTreeMap::new(), &refs, None);
        let _ = std::fs::remove_dir_all(&dir);

        let run_node = graph
            .nodes
            .iter()
            .find(|n| n.properties["name"] == "run")
            .unwrap();
        let sites = run_node.properties["unresolvedCalls"]
            .as_array()
            .expect("realMissingJs must remain recorded");
        assert!(
            sites.iter().any(|s| s["expression"] == "realMissingJs"),
            "real unresolved call must stay: {sites:?}"
        );
        for noise in ["super", "expect", "this.items.push", "fs.readFileSync"] {
            assert!(
                sites.iter().all(|s| s["expression"] != noise),
                "noise {noise} should be filtered: {sites:?}"
            );
        }
    }
}
