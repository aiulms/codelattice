//! Integration tests for C++ out-of-line member definitions, anonymous
//! namespace isolation, overload-safe indexing, and function-level `CALLS`.

#[cfg(feature = "tree-sitter-cpp")]
mod tests {
    use std::collections::{BTreeMap, HashSet};
    use std::path::{Path, PathBuf};

    use gitnexus_cpp::{
        build_cpp_graph, extract_cpp_calls_from_root, extract_cpp_includes_from_root,
        extract_cpp_symbols_from_root, find_cpp_project_root, list_cpp_source_files,
        load_compile_commands, CppCall, CppEdgeKind, CppGraphOutput, CppInclude,
        CppIncludeResolver, CppSymbol, CppSymbolKind,
    };

    fn fixture_dir(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/cpp")
            .join(name)
    }

    fn analyze_cpp(root: &Path) -> CppGraphOutput {
        let project = find_cpp_project_root(root).expect("should detect C++ project");
        let (source_files, header_files) =
            list_cpp_source_files(&project).expect("should list C++ files");
        let mut parser =
            gitnexus_cpp::extractors::try_init_cpp_parser().expect("cpp parser available");

        let mut symbols_by_file: BTreeMap<PathBuf, Vec<CppSymbol>> = BTreeMap::new();
        let mut includes_by_file: BTreeMap<PathBuf, Vec<CppInclude>> = BTreeMap::new();
        let mut parsed = Vec::new();

        for file in source_files.iter().chain(header_files.iter()) {
            let source = std::fs::read_to_string(file).expect("read C++ file");
            let tree =
                gitnexus_cpp::extractors::parse_cpp_source(&mut parser, &source).expect("parse");
            let root_node = tree.root_node();
            let syms = extract_cpp_symbols_from_root(&root_node, &source);
            let incs = extract_cpp_includes_from_root(&root_node, &source);
            if !syms.is_empty() {
                symbols_by_file.insert(file.clone(), syms);
            }
            if !incs.is_empty() {
                includes_by_file.insert(file.clone(), incs);
            }
            parsed.push((file.clone(), source, tree));
        }

        let project_fn_names: Vec<String> = symbols_by_file
            .values()
            .flat_map(|syms| {
                syms.iter()
                    .filter(|s| {
                        matches!(
                            s.kind,
                            CppSymbolKind::FunctionDefinition
                                | CppSymbolKind::FunctionDeclaration
                                | CppSymbolKind::MethodDefinition
                                | CppSymbolKind::MethodDeclaration
                        )
                    })
                    .flat_map(|s| [s.qualified_name.clone(), s.name.clone()])
            })
            .collect();

        let mut calls_by_file: BTreeMap<PathBuf, Vec<CppCall>> = BTreeMap::new();
        for (file, source, tree) in &parsed {
            let rel = file.strip_prefix(root).unwrap_or(file);
            let calls = extract_cpp_calls_from_root(
                &tree.root_node(),
                source,
                &rel.to_string_lossy(),
                &project_fn_names,
            );
            if !calls.is_empty() {
                calls_by_file.insert(file.clone(), calls);
            }
        }

        let db = root
            .join("compile_commands.json")
            .exists()
            .then(|| load_compile_commands(&root.join("compile_commands.json")))
            .transpose()
            .ok()
            .flatten();
        let resolver = CppIncludeResolver::build(root, &source_files, &header_files, db);

        build_cpp_graph(
            &project,
            &symbols_by_file,
            &includes_by_file,
            &calls_by_file,
            Some(&resolver),
        )
    }

    fn assert_graph_integrity(graph: &CppGraphOutput) {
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

    fn call_pairs(graph: &CppGraphOutput) -> HashSet<(String, String)> {
        let qnames: BTreeMap<&str, String> = graph
            .nodes
            .iter()
            .map(|n| {
                let q = n
                    .properties
                    .get("qualifiedName")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| n.id.clone());
                (n.id.as_str(), q)
            })
            .collect();

        graph
            .edges
            .iter()
            .filter(|e| e.kind == CppEdgeKind::Calls)
            .map(|e| {
                let src = e.source.as_deref().unwrap_or("");
                (
                    qnames.get(src).cloned().unwrap_or_else(|| src.to_string()),
                    qnames
                        .get(e.target.as_str())
                        .cloned()
                        .unwrap_or_else(|| e.target.clone()),
                )
            })
            .collect()
    }

    fn temp_project(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "codelattice-cpp-{tag}-{}-{}",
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
    fn portable_smoke_cpp_function_level_calls_and_out_of_line_methods() {
        let graph = analyze_cpp(&fixture_dir("portable-smoke"));
        assert_graph_integrity(&graph);

        for qname in [
            "utils::Logger::log",
            "utils::MathUtils::add",
            "utils::MathUtils::multiply",
            "utils::MathUtils::compute",
            "utils::Point::distance",
        ] {
            assert!(
                graph.nodes.iter().any(|n| {
                    n.properties.get("qualifiedName").and_then(|v| v.as_str()) == Some(qname)
                        && n.properties.get("symbolKind").and_then(|v| v.as_str())
                            == Some("methodDefinition")
                }),
                "missing methodDefinition for {qname}"
            );
        }

        // 匿名命名空间内函数应标记为 static 且不破坏外层 utils 命名空间。
        let internal = graph
            .nodes
            .iter()
            .find(|n| n.label == "internal_helper")
            .expect("internal_helper should exist");
        assert_eq!(internal.properties["storageClass"], "static");
        assert_eq!(
            internal.properties["qualifiedName"],
            "utils::internal_helper"
        );

        // 重载构造函数 Logger::Logger() 应有两个独立定义节点。
        let logger_ctors: Vec<_> = graph
            .nodes
            .iter()
            .filter(|n| {
                n.properties.get("qualifiedName").and_then(|v| v.as_str())
                    == Some("utils::Logger::Logger()")
                    && n.properties.get("symbolKind").and_then(|v| v.as_str())
                        == Some("constructorDefinition")
            })
            .collect();
        assert_eq!(
            logger_ctors.len(),
            2,
            "both overloaded Logger constructors must exist with distinct IDs"
        );

        let calls = call_pairs(&graph);
        let expected = [
            ("main", "utils::Logger::log"),
            ("main", "utils::MathUtils::add"),
            ("main", "utils::MathUtils::multiply"),
            ("main", "utils::Point::distance"),
            ("main", "utils::apply_operation"),
            ("main", "utils::MathUtils::compute"),
            ("main", "utils::initialize_logging"),
            ("utils::Logger::~Logger()", "utils::Logger::log"),
            ("utils::initialize_logging", "utils::Logger::enable"),
            ("utils::initialize_logging", "utils::Logger::log"),
            ("utils::apply_operation", "utils::MathUtils::add"),
            ("utils::apply_operation", "utils::MathUtils::multiply"),
        ];
        for (src, tgt) in expected {
            assert!(
                calls.contains(&(src.to_string(), tgt.to_string())),
                "missing expected call {src} -> {tgt}; got: {calls:?}"
            );
        }
    }

    #[test]
    fn cpp_this_pointer_static_isolation_and_ambiguous_untyped_receiver() {
        let dir = temp_project("scope-iso");
        std::fs::write(dir.join("CMakeLists.txt"), "project(demo)\n").unwrap();
        std::fs::write(
            dir.join("a.cpp"),
            r#"namespace {
int secret_helper() { return 1; }
}

class Alpha {
public:
    void ping() {}
    void run() { this->ping(); }
};

class Beta {
public:
    void ping() {}
};

void caller_a() { secret_helper(); }
"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("b.cpp"),
            r#"int secret_helper();

void caller_b(int unknown_obj) {
    secret_helper();
    unknown_obj.ping();
}
"#,
        )
        .unwrap();

        let graph = analyze_cpp(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_graph_integrity(&graph);

        let calls = call_pairs(&graph);
        assert!(calls.contains(&("Alpha::run".to_string(), "Alpha::ping".to_string())));
        assert!(calls.contains(&("caller_a".to_string(), "secret_helper".to_string())));
        assert!(
            !calls.contains(&("caller_b".to_string(), "secret_helper".to_string())),
            "anonymous-namespace helper in a.cpp must not be callable from b.cpp"
        );
        assert!(
            !calls.contains(&("caller_b".to_string(), "Alpha::ping".to_string()))
                && !calls.contains(&("caller_b".to_string(), "Beta::ping".to_string())),
            "untyped ambiguous receiver must not guess ping target"
        );
        assert!(
            graph.diagnostics.iter().any(|d| {
                d.get("kind").and_then(|v| v.as_str()) == Some("cpp-call-ambiguous")
                    && d.get("callee").and_then(|v| v.as_str()) == Some("ping")
            }),
            "expected cpp-call-ambiguous diagnostic for ping: {:?}",
            graph.diagnostics
        );

        let caller_b = graph
            .nodes
            .iter()
            .find(|n| n.label == "caller_b")
            .expect("caller_b node must exist");
        let sites = caller_b.properties["unresolvedCalls"]
            .as_array()
            .expect("caller_b should have unresolvedCalls");
        let ping_site = sites
            .iter()
            .find(|s| s["receiver"]["member"] == "ping")
            .expect("ambiguous ping site must be recorded with receiver.member");
        assert_eq!(ping_site["candidateCount"], 2);
        assert_eq!(ping_site["candidateBasis"], "ambiguous_symbol_name");

        for qname in ["Alpha::ping", "Beta::ping"] {
            let target = graph
                .nodes
                .iter()
                .find(|n| n.properties.get("qualifiedName").and_then(|v| v.as_str()) == Some(qname))
                .unwrap_or_else(|| panic!("missing node for {qname}"));
            let possible = target.properties["possibleCallerIds"]
                .as_array()
                .expect("ambiguous target must have possibleCallerIds");
            assert!(
                possible.iter().any(|id| id.as_str() == Some(&caller_b.id)),
                "{qname} possibleCallerIds must contain caller_b: {possible:?}"
            );
        }
    }

    #[test]
    fn cpp_layer2_cast_filter_smart_ptr_field_and_inheritance() {
        let dir = temp_project("layer2");
        std::fs::write(dir.join("CMakeLists.txt"), "project(demo)\n").unwrap();
        std::fs::write(
            dir.join("types.hpp"),
            r#"#include <memory>

class BaseWorker {
public:
    void base_run();
};

class Worker : public BaseWorker {
public:
    void work();
};

class Rival {
public:
    void work();
    void get();
};

class Host {
public:
    std::shared_ptr<Worker> worker_;
    void dispatch();
};
"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("impl.cpp"),
            r#"#include "types.hpp"

void BaseWorker::base_run() {}
void Worker::work() { this->base_run(); }
void Rival::work() {}
void Rival::get() {}

void Host::dispatch() {
    std::unique_ptr<Worker> local;
    auto raw = reinterpret_cast<void*>(0);
    auto n = static_cast<int>(0);
    (void)raw;
    (void)n;
    local->work();
    local.get();
    worker_->base_run();
}
"#,
        )
        .unwrap();

        let graph = analyze_cpp(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_graph_integrity(&graph);

        let calls = call_pairs(&graph);
        assert!(
            calls.contains(&(
                "Worker::work".to_string(),
                "BaseWorker::base_run".to_string()
            )),
            "this->base_run() should resolve through inheritance: {calls:?}"
        );
        assert!(
            calls.contains(&("Host::dispatch".to_string(), "Worker::work".to_string())),
            "unique_ptr<Worker>->work() should unwrap and resolve to Worker::work: {calls:?}"
        );
        assert!(
            !calls.contains(&("Host::dispatch".to_string(), "Rival::work".to_string())),
            "must not bind typed Worker call to Rival::work: {calls:?}"
        );
        assert!(
            calls.contains(&("Host::dispatch".to_string(), "BaseWorker::base_run".to_string())),
            "field shared_ptr<Worker> worker_->base_run() should resolve via header field + inheritance: {calls:?}"
        );
        assert!(
            !calls.contains(&("Host::dispatch".to_string(), "Rival::get".to_string())),
            "smart-ptr .get() must not bind to Rival::get: {calls:?}"
        );

        let dispatch = graph
            .nodes
            .iter()
            .find(|n| n.properties["qualifiedName"] == "Host::dispatch")
            .unwrap();
        if let Some(sites) = dispatch.properties["unresolvedCalls"].as_array() {
            for s in sites {
                let expr = s["expression"].as_str().unwrap_or("");
                assert!(
                    !expr.contains("reinterpret_cast") && !expr.contains("static_cast"),
                    "C++ cast syntax must not appear in unresolvedCalls: {sites:?}"
                );
            }
        }
    }

    #[test]
    fn cpp_denoises_stl_methods_and_gtest_log_macros() {
        let dir = temp_project("denoise");
        std::fs::write(dir.join("CMakeLists.txt"), "project(demo)\n").unwrap();
        std::fs::write(
            dir.join("main.cpp"),
            r#"void check_noise(int vec, int s) {
    EXPECT_EQ(1, 1);
    LOG_ERROR("boom");
    vec.push_back(1);
    s.c_str();
    real_missing_fn();
}
"#,
        )
        .unwrap();

        let graph = analyze_cpp(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_graph_integrity(&graph);

        let f = graph
            .nodes
            .iter()
            .find(|n| n.properties["qualifiedName"] == "check_noise")
            .unwrap();
        let sites = f.properties["unresolvedCalls"]
            .as_array()
            .expect("real_missing_fn must remain recorded");
        assert!(
            sites.iter().any(|s| s["expression"] == "real_missing_fn"),
            "real unresolved call must stay: {sites:?}"
        );
        for noise in ["EXPECT_EQ", "LOG_ERROR", "push_back", "c_str"] {
            assert!(
                sites.iter().all(|s| s["expression"] != noise),
                "noise {noise} should be filtered: {sites:?}"
            );
        }
    }
}
