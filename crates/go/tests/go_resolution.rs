//! Go 语言适配器端到端测试：go.mod、跨文件同包、跨包 import、/v2 别名、
//! 值/指针接收者、结构体嵌入 BFS、接口实现匹配、`go`/`defer`、泛型解包、降噪与 callEvidence.v1。

#[cfg(feature = "tree-sitter-go")]
mod tests {
    use std::collections::{BTreeMap, HashSet};
    use std::path::PathBuf;

    use gitnexus_go::{
        build_go_graph, extract_go_file, find_go_project_root, GoEdgeKind, GoPackageIndex,
    };

    fn temp_project(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "codelattice-go-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn analyze(dir: &PathBuf) -> gitnexus_go::GoGraphOutput {
        let project = find_go_project_root(dir).expect("should find go project");
        let mut syms = BTreeMap::new();
        let mut imps = BTreeMap::new();
        let mut calls = BTreeMap::new();
        for f in &project.source_files {
            let src = std::fs::read_to_string(f).unwrap();
            let rel = f
                .strip_prefix(&project.root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            let ext = extract_go_file(&src, &rel);
            syms.insert(f.clone(), ext.symbols);
            imps.insert(f.clone(), ext.imports);
            calls.insert(f.clone(), ext.calls);
        }
        let mod_path = project.manifest.as_ref().map(|m| m.module_path.as_str());
        let replaces = project
            .manifest
            .as_ref()
            .map(|m| m.replaces.as_slice())
            .unwrap_or(&[]);
        let idx = GoPackageIndex::build(&project.root, mod_path, replaces, &project.source_files);
        build_go_graph(&project, &syms, &imps, &calls, &idx)
    }

    fn assert_integrity(graph: &gitnexus_go::GoGraphOutput) {
        let mut ids = HashSet::new();
        for n in &graph.nodes {
            assert!(ids.insert(n.id.clone()), "duplicate node id: {}", n.id);
        }
        let mut triples = HashSet::new();
        for e in &graph.edges {
            if let Some(ref s) = e.source {
                assert!(ids.contains(s), "dangling source: {s}");
            }
            assert!(ids.contains(&e.target), "dangling target: {}", e.target);
            assert!(
                triples.insert((e.kind, e.source.clone(), e.target.clone())),
                "duplicate edge triple: {e:?}"
            );
        }
    }

    fn call_pairs(graph: &gitnexus_go::GoGraphOutput) -> HashSet<(String, String)> {
        let qname = |id: &str| {
            graph
                .nodes
                .iter()
                .find(|n| n.id == id)
                .and_then(|n| n.properties["qualifiedName"].as_str())
                .unwrap_or("")
                .to_string()
        };
        graph
            .edges
            .iter()
            .filter(|e| e.kind == GoEdgeKind::Calls)
            .map(|e| (qname(e.source.as_deref().unwrap_or("")), qname(&e.target)))
            .collect()
    }

    #[test]
    fn go_module_embedding_interface_generics_and_denoise() {
        let dir = temp_project("full");
        std::fs::create_dir_all(dir.join("internal/svc")).unwrap();
        std::fs::write(
            dir.join("go.mod"),
            "module example.com/app/v2\n\ngo 1.22\n\nrequire github.com/gin-gonic/gin v1.9.1\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("internal/svc/helper.go"),
            r#"package svc

type Base struct{}

func (b *Base) Audit() {}

func FormatTag(s string) string { return s }
"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("internal/svc/service.go"),
            r#"package svc

type Store interface {
	Save(id string) error
}

type SqlStore struct{}

func (s *SqlStore) Save(id string) error { return nil }

type Service struct {
	Base
	store Store
}

func (s *Service) Run(id string) {
	defer s.Cleanup()
	go s.Audit()
	_ = FormatTag(id)
	_ = s.store.Save(id)
	_ = Identity[string](id)
}

func (s *Service) Cleanup() {}

func Identity[T any](v T) T { return v }
"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("main.go"),
            r#"package main

import (
	"fmt"
	"example.com/app/v2/internal/svc"
)

func main() {
	s := &svc.Service{}
	s.Run("42")
	_ = len("abc")
	fmt.Println("ok")
	unknownExternal()
}
"#,
        )
        .unwrap();

        let graph = analyze(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_integrity(&graph);

        assert!(
            graph.edges.iter().any(|e| {
                e.kind == GoEdgeKind::Imports
                    && e.source.as_deref() == Some("go:file:main.go")
                    && e.target == "go:pkg:internal/svc"
            }),
            "main.go must import internal/svc (handling /v2 module path)"
        );

        let calls = call_pairs(&graph);
        for (src, tgt) in [
            ("Service.Run", "Service.Cleanup"),
            ("Service.Run", "Base.Audit"),
            ("Service.Run", "FormatTag"),
            ("Service.Run", "SqlStore.Save"),
            ("Service.Run", "Identity"),
            ("main", "Service.Run"),
        ] {
            assert!(
                calls.contains(&(src.to_string(), tgt.to_string())),
                "missing Go CALLS edge {src} -> {tgt}; got: {calls:?}"
            );
        }

        let main_node = graph
            .nodes
            .iter()
            .find(|n| n.properties["qualifiedName"] == "main")
            .unwrap();
        let sites = main_node.properties["unresolvedCalls"]
            .as_array()
            .expect("unknownExternal must be recorded");
        assert!(sites.iter().any(|s| s["expression"] == "unknownExternal"));
        for noise in ["len", "fmt.Println"] {
            assert!(
                sites.iter().all(|s| s["expression"] != noise),
                "stdlib/builtin {noise} must be denoised: {sites:?}"
            );
        }
    }

    #[test]
    fn go_ambiguous_calls_emit_call_evidence_reverse_index_and_handle_embed_cycles() {
        let dir = temp_project("evidence");
        std::fs::create_dir_all(dir.join("a")).unwrap();
        std::fs::create_dir_all(dir.join("b")).unwrap();
        std::fs::write(dir.join("go.mod"), "module example.com/ev\n\ngo 1.22\n").unwrap();
        std::fs::write(dir.join("a/a.go"), "package a\nfunc Ping() {}\n").unwrap();
        std::fs::write(dir.join("b/b.go"), "package b\nfunc Ping() {}\n").unwrap();
        std::fs::write(
            dir.join("main.go"),
            r#"package main

type A struct{ B }
type B struct{ A }

func (a *A) Loop() {
	a.Missing()
}

func caller() {
	Ping()
}
"#,
        )
        .unwrap();

        let graph = analyze(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_integrity(&graph);

        let caller = graph
            .nodes
            .iter()
            .find(|n| n.properties["qualifiedName"] == "caller")
            .unwrap();
        let sites = caller.properties["unresolvedCalls"].as_array().unwrap();
        let ping_site = sites
            .iter()
            .find(|s| s["expression"] == "Ping")
            .expect("ambiguous Ping must be recorded");
        assert_eq!(ping_site["candidateCount"], 2);

        let pings: Vec<_> = graph
            .nodes
            .iter()
            .filter(|n| n.properties["name"] == "Ping")
            .collect();
        assert_eq!(pings.len(), 2);
        for p in pings {
            let possible = p.properties["possibleCallerIds"].as_array().unwrap();
            assert!(possible.iter().any(|id| id.as_str() == Some(&caller.id)));
        }
    }
}
