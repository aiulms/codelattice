//! Integration tests for ArkTS components, state properties, builders,
//! `@Extend`/`@Styles`, and component/builder/lifecycle `CALLS` edges.

#[cfg(feature = "tree-sitter-arkts")]
mod tests {
    use std::collections::{BTreeMap, HashSet};
    use std::path::{Path, PathBuf};

    use gitnexus_arkts::graph::augment_graph_with_arkts_full;
    use gitnexus_arkts::{
        build_ts_graph, extract_arkts_file, load_ts_manifest, project, TsProject, TsProjectKind,
    };
    use gitnexus_typescript::graph::{TsEdgeKind, TsGraphOutput};
    use gitnexus_typescript::TsModuleResolver;

    fn fixture_dir(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/arkts")
            .join(name)
    }

    fn analyze_arkts(root: &Path) -> TsGraphOutput {
        let proj_root = project::find_arkts_project_root(root).expect("should find ArkTS project");
        let files = project::list_arkts_source_files(&proj_root).expect("list .ets files");
        let manifest = load_ts_manifest(&proj_root).ok();

        let mut symbols_by_file = BTreeMap::new();
        let mut imports_by_file = BTreeMap::new();
        let mut references_by_file = BTreeMap::new();
        let mut components_by_file = BTreeMap::new();
        let mut decorated_fns_by_file = BTreeMap::new();

        for file in &files {
            let source = std::fs::read_to_string(file).expect("read .ets file");
            let ext = extract_arkts_file(&source);
            symbols_by_file.insert(file.clone(), ext.base.symbols);
            imports_by_file.insert(file.clone(), ext.base.imports);
            references_by_file.insert(file.clone(), ext.base.references);
            if !ext.components.is_empty() {
                components_by_file.insert(file.clone(), ext.components);
            }
            if !ext.decorated_fns.is_empty() {
                decorated_fns_by_file.insert(file.clone(), ext.decorated_fns);
            }
        }

        let ts_project = TsProject {
            root: proj_root.clone(),
            kind: TsProjectKind::ArkTS,
            manifest,
            source_files: files.clone(),
        };
        let resolver = TsModuleResolver::build(&proj_root, &files);
        let mut graph = build_ts_graph(
            &ts_project,
            &symbols_by_file,
            &imports_by_file,
            &references_by_file,
            Some(&resolver),
        );
        augment_graph_with_arkts_full(
            &mut graph,
            &components_by_file,
            &decorated_fns_by_file,
            &references_by_file,
        );
        graph
    }

    fn assert_graph_integrity(graph: &TsGraphOutput) {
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

    fn call_pairs(graph: &TsGraphOutput) -> HashSet<(String, String)> {
        let label_of = |id: &str| -> String {
            graph
                .nodes
                .iter()
                .find(|n| n.id == id)
                .map(|n| {
                    let name = n.properties["name"].as_str().unwrap_or(&n.label);
                    if let Some(parent) = n.properties["parentName"]
                        .as_str()
                        .or_else(|| n.properties["ownerName"].as_str())
                    {
                        format!("{parent}.{name}")
                    } else {
                        name.to_string()
                    }
                })
                .unwrap_or_else(|| id.to_string())
        };

        graph
            .edges
            .iter()
            .filter(|e| e.kind == TsEdgeKind::Calls)
            .map(|e| {
                (
                    label_of(e.source.as_deref().unwrap_or("")),
                    label_of(&e.target),
                )
            })
            .collect()
    }

    fn temp_project(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "codelattice-arkts-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("entry/src/main/ets/pages")).expect("create dirs");
        dir
    }

    #[test]
    fn cross_file_arkts_components_state_and_calls() {
        let graph = analyze_arkts(&fixture_dir("cross-file"));
        assert_graph_integrity(&graph);

        let has_node = |arkts_kind: &str, name: &str, parent: Option<&str>| {
            graph.nodes.iter().any(|n| {
                n.properties["arktsKind"].as_str() == Some(arkts_kind)
                    && n.properties["name"].as_str() == Some(name)
                    && n.properties["parentName"].as_str() == parent
                    && n.properties["sourcePath"].as_str().is_some()
                    && n.properties["lineStart"].as_u64().is_some()
                    && n.properties["lineEnd"].as_u64().is_some()
            })
        };

        assert!(has_node("component", "Index", None));
        assert!(has_node("component", "Second", None));
        assert!(has_node("buildMethod", "build", Some("Index")));
        assert!(has_node("buildMethod", "build", Some("Second")));
        assert!(has_node("componentMethod", "aboutToAppear", Some("Second")));
        assert!(has_node("stateProperty", "message", Some("Index")));
        assert!(has_node("stateProperty", "count", Some("Index")));
        assert!(has_node("stateProperty", "count", Some("Second")));
        assert!(has_node("stateProperty", "initialCount", Some("Second")));

        let calls = call_pairs(&graph);
        let expected = [
            ("Index.build", "Second"),
            ("Index.build", "Logger.info"),
            ("Second.aboutToAppear", "Logger.info"),
            ("Second.aboutToAppear", "formatLog"),
            ("Second.build", "Logger.info"),
        ];
        for (src, tgt) in expected {
            assert!(
                calls.contains(&(src.to_string(), tgt.to_string())),
                "missing ArkTS CALLS edge {src} -> {tgt}; got: {calls:?}"
            );
        }
    }

    #[test]
    fn arkts_export_struct_builders_extend_styles_and_this_calls() {
        let dir = temp_project("builders");
        std::fs::write(dir.join("oh-package.json5"), r#"{"name": "demo"}"#).unwrap();
        std::fs::write(
            dir.join("entry/src/main/ets/pages/Card.ets"),
            r#"@Builder
function pageHeader(title: string) {
  Text(title)
}

@Extend(Text)
function fancy() {
  .fontSize(24)
}

@Styles
function boxStyle() {
  .padding(8)
}

@Component
export struct Card {
  @State label: string = "hi";

  @Builder
  renderBadge() {
    Text(this.label)
  }

  build() {
    Column() {
      pageHeader(this.label)
      this.renderBadge()
    }
  }
}
"#,
        )
        .unwrap();

        let graph = analyze_arkts(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_graph_integrity(&graph);

        let has_kind = |arkts_kind: &str, name: &str| {
            graph.nodes.iter().any(|n| {
                n.properties["arktsKind"].as_str() == Some(arkts_kind)
                    && n.properties["name"].as_str() == Some(name)
            })
        };

        assert!(has_kind("component", "Card"));
        assert!(has_kind("stateProperty", "label"));
        assert!(has_kind("componentMethod", "renderBadge"));
        assert!(has_kind("builder", "pageHeader"));
        assert!(has_kind("extend", "fancy"));
        assert!(has_kind("styles", "boxStyle"));

        let calls = call_pairs(&graph);
        assert!(
            calls.contains(&("Card.build".to_string(), "Card.renderBadge".to_string())),
            "expected Card.build -> Card.renderBadge; got: {calls:?}"
        );
        assert!(
            calls.contains(&("Card.build".to_string(), "pageHeader".to_string())),
            "expected Card.build -> pageHeader; got: {calls:?}"
        );
    }

    #[test]
    fn arkts_ambiguous_calls_emit_call_evidence_without_dangling_pruned_ids() {
        let dir = temp_project("evidence");
        std::fs::write(dir.join("oh-package.json5"), r#"{"name": "demo"}"#).unwrap();
        std::fs::write(
            dir.join("entry/src/main/ets/pages/One.ets"),
            r#"export function handleEvent(): void {}
"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("entry/src/main/ets/pages/Two.ets"),
            r#"export function handleEvent(): void {}
"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("entry/src/main/ets/pages/Host.ets"),
            r#"@Component
struct Host {
  build() {
    Column() {
      Text("hi")
      handleEvent()
      unknownArkAction()
    }
  }
}
"#,
        )
        .unwrap();

        let graph = analyze_arkts(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_graph_integrity(&graph);

        let valid_ids: HashSet<&str> = graph.nodes.iter().map(|n| n.id.as_str()).collect();
        for node in &graph.nodes {
            if let Some(sites) = node.properties["unresolvedCalls"].as_array() {
                for site in sites {
                    if let Some(cands) = site["candidateIds"].as_array() {
                        for id in cands.iter().filter_map(|v| v.as_str()) {
                            assert!(
                                valid_ids.contains(id),
                                "dangling candidateId {id} on {}",
                                node.id
                            );
                        }
                    }
                }
            }
            if let Some(possible) = node.properties["possibleCallerIds"].as_array() {
                for id in possible.iter().filter_map(|v| v.as_str()) {
                    assert!(
                        valid_ids.contains(id),
                        "dangling possibleCallerId {id} on {}",
                        node.id
                    );
                }
            }
        }

        let host_build = graph
            .nodes
            .iter()
            .find(|n| {
                n.properties["arktsKind"] == "buildMethod" && n.properties["parentName"] == "Host"
            })
            .expect("Host.build must exist");
        let sites = host_build.properties["unresolvedCalls"]
            .as_array()
            .expect("Host.build should have unresolvedCalls");
        let amb = sites
            .iter()
            .find(|s| s["expression"] == "handleEvent")
            .expect("ambiguous handleEvent must be recorded");
        assert_eq!(amb["candidateCount"], 2);
        assert!(
            sites
                .iter()
                .any(|s| s["expression"] == "unknownArkAction" && s["candidateCount"] == 0),
            "unresolved unknownArkAction must be recorded: {sites:?}"
        );

        let targets: Vec<_> = graph
            .nodes
            .iter()
            .filter(|n| n.properties["name"] == "handleEvent")
            .collect();
        assert_eq!(targets.len(), 2);
        for t in targets {
            let possible = t.properties["possibleCallerIds"]
                .as_array()
                .expect("handleEvent target must have possibleCallerIds");
            assert!(
                possible
                    .iter()
                    .any(|id| id.as_str() == Some(&host_build.id)),
                "possibleCallerIds must reference Host.build: {possible:?}"
            );
        }
    }

    #[test]
    fn arkts_denoises_hilog_string_error_and_resolves_typed_field_calls() {
        let dir = temp_project("layer2");
        std::fs::write(dir.join("oh-package.json5"), r#"{"name": "demo"}"#).unwrap();
        std::fs::write(
            dir.join("entry/src/main/ets/pages/Service.ets"),
            r#"export class ProxyRegistry {
  isCurrent(): boolean {
    return true;
  }
}

export class OtherRegistry {
  isCurrent(): boolean {
    return false;
  }
}
"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("entry/src/main/ets/pages/Main.ets"),
            r#"import { ProxyRegistry } from "./Service";

@Component
struct Main {
  private registry: ProxyRegistry = new ProxyRegistry();

  build() {
    Column() {
      hilog.info(0, "tag", String(123))
      Text(new Error("boom").message)
      $r("app.string.ok")
      this.getUIContext()
      this.registry.isCurrent()
    }
  }
}
"#,
        )
        .unwrap();

        let graph = analyze_arkts(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_graph_integrity(&graph);

        let calls = call_pairs(&graph);
        assert!(
            calls.contains(&(
                "Main.build".to_string(),
                "ProxyRegistry.isCurrent".to_string()
            )),
            "typed this.registry.isCurrent() should resolve to ProxyRegistry.isCurrent: {calls:?}"
        );
        assert!(
            !calls.contains(&(
                "Main.build".to_string(),
                "OtherRegistry.isCurrent".to_string()
            )),
            "must not bind to OtherRegistry.isCurrent: {calls:?}"
        );

        let main_build = graph
            .nodes
            .iter()
            .find(|n| {
                n.properties["arktsKind"] == "buildMethod" && n.properties["parentName"] == "Main"
            })
            .unwrap();
        if let Some(sites) = main_build.properties["unresolvedCalls"].as_array() {
            for s in sites {
                let expr = s["expression"].as_str().unwrap_or("");
                assert!(
                    !matches!(
                        expr,
                        "hilog.info" | "String" | "Error" | "$r" | "this.getUIContext"
                    ),
                    "builtin/hilog noise must be filtered from unresolvedCalls: {sites:?}"
                );
            }
        }
    }

    #[test]
    fn arkts_strips_inline_block_comments_and_resolves_interface_implements() {
        let dir = temp_project("inline-comment-implements");
        std::fs::write(dir.join("oh-package.json5"), r#"{"name": "demo"}"#).unwrap();
        std::fs::write(
            dir.join("entry/src/main/ets/pages/Bridge.ets"),
            r#"export interface TextBridge {
  logInfo(msg: string): void;
}

export class RealBridge implements TextBridge {
  logInfo(msg: string): void {}
}

export class UnrelatedHost {
  logInfo(msg: string): void {}
}

export class ProxyRegistry {
  private bridge: TextBridge = new RealBridge();

  isCurrent(): boolean {
    this.bridge.logInfo("ok");
    return true;
  }
}
"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("entry/src/main/ets/pages/Main.ets"),
            r#"import { ProxyRegistry } from "./Bridge";

@Component
struct Main {
  /* package */ proxyRegistry: ProxyRegistry = new ProxyRegistry();

  build() {
    Column() {
      this.proxyRegistry.isCurrent()
    }
  }
}
"#,
        )
        .unwrap();

        let graph = analyze_arkts(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_graph_integrity(&graph);

        let calls = call_pairs(&graph);
        assert!(
            calls.contains(&(
                "Main.build".to_string(),
                "ProxyRegistry.isCurrent".to_string()
            )),
            "/* package */ typed field should resolve: {calls:?}"
        );
        assert!(
            calls.contains(&(
                "ProxyRegistry.isCurrent".to_string(),
                "RealBridge.logInfo".to_string()
            )),
            "interface receiver should resolve to sole implements class RealBridge.logInfo: {calls:?}"
        );
        assert!(
            !calls.contains(&(
                "ProxyRegistry.isCurrent".to_string(),
                "UnrelatedHost.logInfo".to_string()
            )),
            "must not bind to unrelated class: {calls:?}"
        );
    }
}
