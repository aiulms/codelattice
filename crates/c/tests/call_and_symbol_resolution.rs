//! Integration tests for C function-level `CALLS` edges, header-aware
//! disambiguation, `static` isolation, and symbol metadata.

#[cfg(feature = "tree-sitter-c")]
mod tests {
    use std::collections::{BTreeMap, HashSet};
    use std::path::{Path, PathBuf};

    use gitnexus_c::{
        build_c_graph_with_calls, extract_c_file, find_c_project_root, list_c_source_files,
        load_compile_commands, CCall, CEdgeKind, CGraphOutput, CInclude, CIncludeResolver, CSymbol,
    };

    fn fixture_dir(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/c")
            .join(name)
    }

    fn analyze_c(root: &Path) -> CGraphOutput {
        let project = find_c_project_root(root).expect("should detect C project");
        let (source_files, header_files) =
            list_c_source_files(&project).expect("should list C files");

        let mut symbols_by_file: BTreeMap<PathBuf, Vec<CSymbol>> = BTreeMap::new();
        let mut includes_by_file: BTreeMap<PathBuf, Vec<CInclude>> = BTreeMap::new();
        let mut calls_by_file: BTreeMap<PathBuf, Vec<CCall>> = BTreeMap::new();

        for file in source_files.iter().chain(header_files.iter()) {
            let source = std::fs::read_to_string(file).expect("read C file");
            let ext = extract_c_file(&source);
            if !ext.symbols.is_empty() {
                symbols_by_file.insert(file.clone(), ext.symbols);
            }
            if !ext.includes.is_empty() {
                includes_by_file.insert(file.clone(), ext.includes);
            }
            if !ext.calls.is_empty() {
                calls_by_file.insert(file.clone(), ext.calls);
            }
        }

        let db = root
            .join("compile_commands.json")
            .exists()
            .then(|| load_compile_commands(&root.join("compile_commands.json")))
            .transpose()
            .ok()
            .flatten();
        let resolver = CIncludeResolver::build(root, &source_files, &header_files, db);

        build_c_graph_with_calls(
            &project,
            &symbols_by_file,
            &includes_by_file,
            &calls_by_file,
            Some(&resolver),
        )
    }

    fn assert_graph_integrity(graph: &CGraphOutput) {
        let node_ids: HashSet<&str> = graph.nodes.iter().map(|n| n.id.as_str()).collect();
        assert_eq!(node_ids.len(), graph.nodes.len(), "duplicate node IDs");

        let mut seen = HashSet::new();
        for edge in &graph.edges {
            if let Some(ref src) = edge.source {
                assert!(node_ids.contains(src.as_str()), "dangling source: {src}");
            }
            assert!(
                node_ids.contains(edge.target.as_str()),
                "dangling target: {}",
                edge.target
            );
            assert!(
                seen.insert((edge.kind, edge.source.clone(), edge.target.clone())),
                "duplicate edge triple: {:?} {:?} -> {}",
                edge.kind,
                edge.source,
                edge.target
            );
        }
    }

    fn temp_project(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "codelattice-c-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp project");
        dir
    }

    #[test]
    fn portable_smoke_c_function_level_calls_and_metadata() {
        let graph = analyze_c(&fixture_dir("portable-smoke"));
        assert_graph_integrity(&graph);

        let by_id: BTreeMap<&str, _> = graph.nodes.iter().map(|n| (n.id.as_str(), n)).collect();

        // 每个 symbol 节点都必须具备完整坐标与名称属性。
        for node in &graph.nodes {
            if node.properties.get("symbolKind").is_some() {
                assert!(node
                    .properties
                    .get("name")
                    .and_then(|v| v.as_str())
                    .is_some());
                assert!(node
                    .properties
                    .get("sourcePath")
                    .and_then(|v| v.as_str())
                    .is_some());
                assert!(node
                    .properties
                    .get("lineStart")
                    .and_then(|v| v.as_u64())
                    .is_some());
                assert!(node
                    .properties
                    .get("lineEnd")
                    .and_then(|v| v.as_u64())
                    .is_some());
            }
        }

        // static 可见性必须真实提取（clamp_result）。
        let clamp = graph
            .nodes
            .iter()
            .find(|n| n.label == "clamp_result")
            .expect("clamp_result should exist");
        assert_eq!(clamp.properties["visibility"], "static");

        // main -> 各外部模块定义函数（指向 .c 实现定义而非 .h 声明或 file 节点）。
        let expected = [
            "logger_init",
            "logger_log",
            "math_add",
            "math_subtract",
            "math_multiply",
            "logger_shutdown",
        ];
        let main_calls: Vec<_> = graph
            .edges
            .iter()
            .filter(|e| e.kind == CEdgeKind::Calls)
            .filter_map(|e| {
                let src = by_id.get(e.source.as_deref()?)?;
                let tgt = by_id.get(e.target.as_str())?;
                if src.label == "main" {
                    Some(tgt)
                } else {
                    None
                }
            })
            .collect();

        for callee in expected {
            let hit = main_calls
                .iter()
                .find(|n| n.label == callee)
                .unwrap_or_else(|| panic!("missing main -> {callee}; got {main_calls:?}"));
            assert_eq!(
                hit.properties["isDefinition"], true,
                "{callee} should resolve to its definition node"
            );
            assert_eq!(
                hit.properties["symbolKind"], "functionDefinition",
                "{callee} should target functionDefinition"
            );
        }

        // 不应把标准库函数 printf / strncpy 连成项目边。
        for std_name in ["printf", "strncpy"] {
            assert!(
                !main_calls.iter().any(|n| n.label == std_name),
                "stdlib {std_name} must not emit CALLS edge"
            );
        }
    }

    #[test]
    fn static_helpers_in_different_files_are_isolated_and_unique() {
        let dir = temp_project("static-iso");
        std::fs::write(dir.join("Makefile"), "all:\n").unwrap();
        std::fs::write(
            dir.join("a.c"),
            r#"static int helper(void) { return 1; }
int call_a(void) { return helper(); }
"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("b.c"),
            r#"static int helper(void) { return 2; }
int call_b(void) { return helper(); }
"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("c.c"),
            r#"int helper(void);
int call_c(void) { return helper(); }
"#,
        )
        .unwrap();

        let graph = analyze_c(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_graph_integrity(&graph);

        let by_id: BTreeMap<&str, _> = graph.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
        let calls: Vec<(&str, &str, &str)> = graph
            .edges
            .iter()
            .filter(|e| e.kind == CEdgeKind::Calls)
            .filter_map(|e| {
                let src = by_id.get(e.source.as_deref()?)?;
                let tgt = by_id.get(e.target.as_str())?;
                Some((
                    src.label.as_str(),
                    tgt.label.as_str(),
                    tgt.properties["sourcePath"].as_str().unwrap_or(""),
                ))
            })
            .collect();

        assert!(calls.contains(&("call_a", "helper", "a.c")));
        assert!(calls.contains(&("call_b", "helper", "b.c")));
        assert!(
            !calls
                .iter()
                .any(|(s, t, _)| *s == "call_c" && *t == "helper"),
            "call_c must not bind to another file's static helper: {calls:?}"
        );
    }

    #[test]
    fn ambiguous_and_unresolved_calls_emit_call_evidence_and_reverse_index() {
        let dir = temp_project("evidence");
        std::fs::write(dir.join("Makefile"), "all:\n").unwrap();
        std::fs::write(
            dir.join("impl_a.c"),
            "int compute(int x) { return x + 1; }\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("impl_b.c"),
            "int compute(int x) { return x + 2; }\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("main.c"),
            r#"int compute(int x);
int external_hook(int x);
int caller(int x) {
    return compute(x) + external_hook(x);
}
"#,
        )
        .unwrap();

        let graph = analyze_c(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_graph_integrity(&graph);

        let caller = graph
            .nodes
            .iter()
            .find(|n| n.label == "caller")
            .expect("caller node must exist");
        let sites = caller.properties["unresolvedCalls"]
            .as_array()
            .expect("caller should have unresolvedCalls");
        let amb = sites
            .iter()
            .find(|s| s["expression"] == "compute")
            .expect("ambiguous compute call must be recorded");
        assert_eq!(amb["candidateCount"], 2);
        assert_eq!(amb["candidateBasis"], "ambiguous_symbol_name");
        assert!(
            sites
                .iter()
                .any(|s| s["expression"] == "external_hook" && s["candidateCount"] == 0),
            "unresolved external_hook must be recorded with 0 candidates: {sites:?}"
        );

        let compute_defs: Vec<_> = graph
            .nodes
            .iter()
            .filter(|n| n.label == "compute" && n.properties["isDefinition"] == true)
            .collect();
        assert_eq!(compute_defs.len(), 2);
        for def in compute_defs {
            let possible = def.properties["possibleCallerIds"]
                .as_array()
                .expect("compute definition must list possibleCallerIds");
            assert!(
                possible.iter().any(|id| id.as_str() == Some(&caller.id)),
                "possibleCallerIds must reference caller: {possible:?}"
            );
        }
    }
}
