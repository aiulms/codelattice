//! Integration tests for Python symbol denoising, attribute/import AST fixes,
//! and function-level `CALLS` edge resolution.

#[cfg(feature = "tree-sitter-python")]
mod tests {
    use std::collections::{BTreeMap, HashSet};
    use std::path::{Path, PathBuf};

    use gitnexus_python::{
        build_python_graph, extract_python_calls, extract_python_imports, extract_python_symbols,
        find_python_project_root, list_python_source_files, PythonCall, PythonEdgeKind,
        PythonGraphOutput, PythonImport, PythonModuleIndex, PythonSymbol, PythonSymbolKind,
    };

    fn fixture_dir(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/python")
            .join(name)
    }

    fn analyze_dir(root: &Path) -> PythonGraphOutput {
        let project = find_python_project_root(root).expect("should detect Python project");
        let (source_files, stub_files) =
            list_python_source_files(&project).expect("should list Python files");
        let all_files: Vec<PathBuf> = source_files
            .iter()
            .chain(stub_files.iter())
            .cloned()
            .collect();

        let mut symbols_by_file: BTreeMap<PathBuf, Vec<PythonSymbol>> = BTreeMap::new();
        let mut imports_by_file: BTreeMap<PathBuf, Vec<PythonImport>> = BTreeMap::new();
        let mut source_by_file: BTreeMap<PathBuf, String> = BTreeMap::new();

        for file in &all_files {
            let source = std::fs::read_to_string(file).expect("read python file");
            let rel_path = file
                .strip_prefix(&project.root)
                .unwrap_or(file)
                .to_string_lossy()
                .to_string();
            let syms = extract_python_symbols(&source, &rel_path);
            let imps = extract_python_imports(&source);
            source_by_file.insert(file.clone(), source);
            if !syms.is_empty() {
                symbols_by_file.insert(file.clone(), syms);
            }
            if !imps.is_empty() {
                imports_by_file.insert(file.clone(), imps);
            }
        }

        let project_fn_names: Vec<String> = symbols_by_file
            .values()
            .flat_map(|syms| {
                syms.iter()
                    .filter(|s| {
                        matches!(
                            s.kind,
                            PythonSymbolKind::Function
                                | PythonSymbolKind::AsyncFunction
                                | PythonSymbolKind::Method
                                | PythonSymbolKind::Constructor
                        )
                    })
                    .flat_map(|s| [s.qualified_name.clone(), s.name.clone()])
            })
            .collect();

        let mut calls_by_file: BTreeMap<PathBuf, Vec<PythonCall>> = BTreeMap::new();
        for (file, source) in &source_by_file {
            let rel_path = file
                .strip_prefix(&project.root)
                .unwrap_or(file)
                .to_string_lossy()
                .to_string();
            let calls = extract_python_calls(source, &rel_path, &project_fn_names);
            if !calls.is_empty() {
                calls_by_file.insert(file.clone(), calls);
            }
        }

        let module_index = PythonModuleIndex::build(&project.root, &project.source_files);
        build_python_graph(
            &project,
            &symbols_by_file,
            &imports_by_file,
            &calls_by_file,
            Some(&module_index),
        )
    }

    fn call_pairs(graph: &PythonGraphOutput) -> HashSet<(String, String)> {
        let labels: BTreeMap<&str, String> = graph
            .nodes
            .iter()
            .map(|n| {
                let name = n
                    .properties
                    .get("qualifiedName")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| n.id.clone());
                (n.id.as_str(), name)
            })
            .collect();

        graph
            .edges
            .iter()
            .filter(|e| e.kind == PythonEdgeKind::Calls)
            .map(|e| {
                let src = e.source.as_deref().unwrap_or("");
                (
                    labels.get(src).cloned().unwrap_or_else(|| src.to_string()),
                    labels
                        .get(e.target.as_str())
                        .cloned()
                        .unwrap_or_else(|| e.target.clone()),
                )
            })
            .collect()
    }

    fn assert_graph_integrity(graph: &PythonGraphOutput) {
        let node_ids: HashSet<&str> = graph.nodes.iter().map(|n| n.id.as_str()).collect();
        assert_eq!(
            node_ids.len(),
            graph.nodes.len(),
            "duplicate node IDs detected"
        );

        let mut seen = HashSet::new();
        for edge in &graph.edges {
            if let Some(ref src) = edge.source {
                assert!(
                    node_ids.contains(src.as_str()),
                    "dangling edge source: {src}"
                );
            }
            assert!(
                node_ids.contains(edge.target.as_str()),
                "dangling edge target: {}",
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
            "codelattice-py-{tag}-{}-{}",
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
    fn portable_smoke_function_level_calls_and_zero_synthetic_nodes() {
        let graph = analyze_dir(&fixture_dir("portable-smoke"));
        assert_graph_integrity(&graph);

        assert!(
            graph
                .nodes
                .iter()
                .all(|n| !n.id.starts_with("py:call-target:")),
            "must never synthesize py:call-target nodes"
        );

        let sym_names: HashSet<&str> = graph
            .nodes
            .iter()
            .filter(|n| n.properties.get("symbolKind").is_some())
            .map(|n| n.label.as_str())
            .collect();

        for local in ["result", "product", "user"] {
            assert!(
                !sym_names.contains(local),
                "local variable '{local}' must not be extracted as a symbol"
            );
        }
        assert!(sym_names.contains("PI"), "top-level constant PI must exist");
        assert!(
            sym_names.contains("__version__"),
            "dunder __version__ must exist"
        );

        let calls = call_pairs(&graph);
        let expected = [
            ("main", "add"),
            ("main", "multiply"),
            ("main", "UserService.__init__"),
            ("main", "UserService.run"),
            ("UserService.__init__", "add"),
            ("UserService.run", "multiply"),
            ("UserService._private_helper", "add"),
            ("process_items", "add"),
            ("test_add", "add"),
            ("test_multiply", "multiply"),
            ("test_add_with_multiply", "add"),
            ("test_add_with_multiply", "multiply"),
            ("py:src:src/sample_app/main.py", "main"),
        ];
        for (src, tgt) in expected {
            assert!(
                calls.contains(&(src.to_string(), tgt.to_string())),
                "missing expected call edge {src} -> {tgt}; got: {calls:?}"
            );
        }
    }

    #[test]
    fn builtin_and_stdlib_method_calls_do_not_false_bind_to_project_methods() {
        let dir = temp_project("builtins");
        std::fs::write(dir.join("pyproject.toml"), "[project]\nname = \"demo\"\n").unwrap();
        std::fs::write(
            dir.join("app.py"),
            r#"class CustomStream:
    def open(self):
        return self

    def read(self):
        return "data"


def use_io(path):
    handle = open(path)
    return handle.read()
"#,
        )
        .unwrap();

        let graph = analyze_dir(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_graph_integrity(&graph);

        assert!(graph
            .nodes
            .iter()
            .all(|n| !n.id.starts_with("py:call-target:")));

        let calls = call_pairs(&graph);
        assert!(
            !calls.contains(&("use_io".to_string(), "CustomStream.open".to_string())),
            "bare builtin open() must not bind to CustomStream.open: {calls:?}"
        );
        assert!(
            !calls.contains(&("use_io".to_string(), "CustomStream.read".to_string())),
            "unannotated handle.read() must not bind to CustomStream.read: {calls:?}"
        );
    }

    #[test]
    fn self_super_annotated_and_reassigned_receiver_rules() {
        let dir = temp_project("receivers");
        std::fs::write(dir.join("pyproject.toml"), "[project]\nname = \"demo\"\n").unwrap();
        std::fs::write(
            dir.join("svc.py"),
            r#"class Base:
    def save(self):
        return True


class Child(Base):
    def helper(self):
        return 1

    def run(self):
        super().save()
        return self.helper()


class OrderService:
    def create(self):
        return "ok"


class Foo:
    def shared(self):
        return 1


class Bar:
    def shared(self):
        return 2


def with_annotation(svc: OrderService):
    return svc.create()


def with_single_ctor():
    svc = OrderService()
    return svc.create()


def with_reassigned():
    x = Foo()
    x = Bar()
    return x.shared()
"#,
        )
        .unwrap();

        let graph = analyze_dir(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_graph_integrity(&graph);

        let calls = call_pairs(&graph);
        assert!(calls.contains(&("Child.run".to_string(), "Child.helper".to_string())));
        assert!(calls.contains(&("Child.run".to_string(), "Base.save".to_string())));
        assert!(calls.contains(&(
            "with_annotation".to_string(),
            "OrderService.create".to_string()
        )));
        assert!(calls.contains(&(
            "with_single_ctor".to_string(),
            "OrderService.create".to_string()
        )));
        assert!(
            !calls.contains(&("with_reassigned".to_string(), "Foo.shared".to_string())),
            "reassigned receiver must not bind to Foo.shared"
        );
        assert!(
            !calls.contains(&("with_reassigned".to_string(), "Bar.shared".to_string())),
            "reassigned receiver must not bind to Bar.shared"
        );
        assert!(
            graph.diagnostics.iter().any(|d| {
                d.get("kind").and_then(|v| v.as_str()) == Some("python-call-ambiguous")
                    && d.get("callee").and_then(|v| v.as_str()) == Some("shared")
            }),
            "reassigned ambiguous call should emit python-call-ambiguous diagnostic: {:?}",
            graph.diagnostics
        );
    }

    #[test]
    fn import_extractor_handles_from_import_aliases_and_relative_imports() {
        let root = fixture_dir("import-resolution");
        let api_path = root.join("src/shop/api.py");
        let api_src = std::fs::read_to_string(&api_path).unwrap();
        let api_imports = extract_python_imports(&api_src);

        assert!(api_imports.iter().any(|i| {
            i.level == 1
                && i.module_path == "services"
                && i.imported_name.as_deref() == Some("OrderService")
                && i.alias.is_none()
        }));
        assert!(api_imports.iter().any(|i| {
            i.level == 1
                && i.module_path == "config"
                && i.imported_name.as_deref() == Some("DEFAULT_CURRENCY")
                && i.alias.as_deref() == Some("CURRENCY")
        }));
        assert!(api_imports.iter().any(|i| {
            i.level == 1
                && i.module_path.is_empty()
                && i.imported_name.as_deref() == Some("config")
                && i.alias.as_deref() == Some("sibling_config")
        }));

        let init_src = std::fs::read_to_string(root.join("src/shop/__init__.py")).unwrap();
        let init_imports = extract_python_imports(&init_src);
        assert!(init_imports.iter().any(|i| {
            i.level == 1 && i.module_path == "models" && i.imported_name.as_deref() == Some("Order")
        }));

        let graph = analyze_dir(&root);
        assert_graph_integrity(&graph);

        // `from . import config as sibling_config` 应直接解析到子模块 shop/config.py（target_symbol = None）。
        let project = find_python_project_root(&root).expect("should detect Python project");
        let (source_files, _) =
            list_python_source_files(&project).expect("should list Python files");
        let module_index = PythonModuleIndex::build(&project.root, &source_files);
        let sibling_resolved = module_index
            .resolve_import("", Some("config"), Some("sibling_config"), 1, &api_path)
            .expect("from . import config as sibling_config should resolve");
        assert_eq!(sibling_resolved.target_module, "shop.config");
        assert_eq!(
            sibling_resolved.target_file.as_deref(),
            Some(root.join("src/shop/config.py").as_path())
        );
        assert_eq!(sibling_resolved.target_symbol, None);
        assert_eq!(sibling_resolved.alias.as_deref(), Some("sibling_config"));

        // 图中同一 (src, Imports, target) 三元组会去重保留首条，断言指向 shop/config.py 的边存在。
        assert!(
            graph.edges.iter().any(|e| {
                e.kind == PythonEdgeKind::Imports
                    && e.source.as_deref() == Some("py:src:src/shop/api.py")
                    && e.target == "py:src:src/shop/config.py"
            }),
            "expected import edge from shop/api.py to shop/config.py"
        );

        // `src/shop/__init__.py` 的 `from .models import Order` 应成功解析到 shop/models.py。
        assert!(
            graph.edges.iter().any(|e| {
                e.kind == PythonEdgeKind::Imports
                    && e.source.as_deref() == Some("py:src:src/shop/__init__.py")
                    && e.target == "py:src:src/shop/models.py"
            }),
            "expected __init__.py relative import edge to shop/models.py"
        );
    }

    #[test]
    fn ambiguous_and_unresolved_calls_emit_call_evidence_and_reverse_index() {
        let dir = temp_project("evidence");
        std::fs::write(dir.join("pyproject.toml"), "[project]\nname = \"demo\"\n").unwrap();
        std::fs::write(
            dir.join("app.py"),
            r#"class Alpha:
    def dispatch(self):
        return 1


class Beta:
    def dispatch(self):
        return 2


class Clean:
    def noop(self):
        return 0


def caller(target):
    external_magic()
    return target.dispatch()
"#,
        )
        .unwrap();

        let graph = analyze_dir(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_graph_integrity(&graph);

        let caller_node = graph
            .nodes
            .iter()
            .find(|n| n.label == "caller")
            .expect("caller node must exist");
        let sites = caller_node.properties["unresolvedCalls"]
            .as_array()
            .expect("caller should have unresolvedCalls");
        let dispatch_site = sites
            .iter()
            .find(|s| s["receiver"]["member"] == "dispatch")
            .expect("dispatch ambiguous site must be recorded");
        assert_eq!(dispatch_site["candidateCount"], 2);
        assert_eq!(dispatch_site["candidateBasis"], "ambiguous_symbol_name");
        assert!(
            sites
                .iter()
                .any(|s| s["expression"] == "external_magic" && s["candidateCount"] == 0),
            "non-builtin unresolved call should be recorded with 0 candidates: {sites:?}"
        );

        let alpha_dispatch = graph
            .nodes
            .iter()
            .find(|n| n.properties["qualifiedName"] == "Alpha.dispatch")
            .expect("Alpha.dispatch node must exist");
        let beta_dispatch = graph
            .nodes
            .iter()
            .find(|n| n.properties["qualifiedName"] == "Beta.dispatch")
            .expect("Beta.dispatch node must exist");
        for target in [alpha_dispatch, beta_dispatch] {
            let possible = target.properties["possibleCallerIds"]
                .as_array()
                .expect("candidate target must have possibleCallerIds");
            assert!(
                possible
                    .iter()
                    .any(|id| id.as_str() == Some(&caller_node.id)),
                "possibleCallerIds must reference caller: {possible:?}"
            );
        }

        // 无未解析调用的干净节点不得挂载空 unresolvedCalls。
        let clean_noop = graph
            .nodes
            .iter()
            .find(|n| n.properties["qualifiedName"] == "Clean.noop")
            .expect("Clean.noop node must exist");
        assert!(clean_noop.properties.get("unresolvedCalls").is_none());
        assert!(clean_noop.properties.get("possibleCallerIds").is_none());
    }

    #[test]
    fn layer2_self_attr_multilevel_inheritance_with_and_cycle_safety() {
        let dir = temp_project("layer2");
        std::fs::write(dir.join("pyproject.toml"), "[project]\nname = \"demo\"\n").unwrap();
        std::fs::write(
            dir.join("app.py"),
            r#"class ErrorHandler:
    def status(self):
        return 200


class OtherHandler:
    def status(self):
        return 500


class Client:
    def fetch(self):
        return "ok"


class GrandBase:
    def deep_action(self):
        return 42


class Mid(GrandBase):
    pass


class Leaf(Mid):
    def __init__(self):
        self.eh = ErrorHandler()

    def run(self):
        self.eh.status()
        with Client() as c:
            c.fetch()
        super().deep_action()
        return self.deep_action()


class CycleA(CycleB):
    pass


class CycleB(CycleA):
    def trigger(self):
        return self.nonexistent_cyclic()
"#,
        )
        .unwrap();

        let graph = analyze_dir(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_graph_integrity(&graph);

        let calls = call_pairs(&graph);
        assert!(
            calls.contains(&("Leaf.run".to_string(), "ErrorHandler.status".to_string())),
            "self.eh.status() should resolve via __init__ self.eh = ErrorHandler(): {calls:?}"
        );
        assert!(
            !calls.contains(&("Leaf.run".to_string(), "OtherHandler.status".to_string())),
            "self.eh.status() must not bind to OtherHandler.status: {calls:?}"
        );
        assert!(
            calls.contains(&("Leaf.run".to_string(), "Client.fetch".to_string())),
            "with Client() as c: c.fetch() should resolve to Client.fetch: {calls:?}"
        );
        assert!(
            calls.contains(&("Leaf.run".to_string(), "GrandBase.deep_action".to_string())),
            "multilevel inheritance should resolve Leaf.run -> GrandBase.deep_action: {calls:?}"
        );
    }

    #[test]
    fn python_denoises_unittest_pytest_mock_and_asyncio_run() {
        let dir = temp_project("py-denoise");
        std::fs::write(dir.join("pyproject.toml"), "[project]\nname = \"demo\"\n").unwrap();
        std::fs::write(
            dir.join("app.py"),
            r#"class Runner:
    def run(self):
        return 1


class TestSuite:
    def test_case(self):
        super().__init__()
        self.assertEqual(1, 1)
        m = MagicMock()
        pytest.raises(ValueError)
        asyncio.run(self.test_case)
        uuid.uuid4()
        copy.deepcopy(m)
        real_missing_call()
"#,
        )
        .unwrap();

        let graph = analyze_dir(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_graph_integrity(&graph);

        let calls = call_pairs(&graph);
        assert!(
            !calls.contains(&("TestSuite.test_case".to_string(), "Runner.run".to_string())),
            "asyncio.run must not falsely collide with Runner.run: {calls:?}"
        );

        let test_node = graph
            .nodes
            .iter()
            .find(|n| n.properties["qualifiedName"] == "TestSuite.test_case")
            .unwrap();
        let sites = test_node.properties["unresolvedCalls"]
            .as_array()
            .expect("real_missing_call must stay");
        assert!(
            sites.iter().any(|s| s["expression"] == "real_missing_call"),
            "real unresolved call must stay: {sites:?}"
        );
        for noise in [
            "self.assertEqual",
            "MagicMock",
            "pytest.raises",
            "asyncio.run",
            "uuid.uuid4",
            "copy.deepcopy",
            "super.__init__",
        ] {
            assert!(
                sites.iter().all(|s| s["expression"] != noise),
                "noise {noise} should be filtered: {sites:?}"
            );
        }
    }
}
