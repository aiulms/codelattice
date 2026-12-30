//! Integration tests for TypeScript `this.method()` disambiguation and
//! builtin/prototype method denoising.

#[cfg(feature = "tree-sitter-typescript")]
mod tests {
    use std::collections::{BTreeMap, HashSet};
    use std::path::PathBuf;

    use gitnexus_typescript::extractors::{extract_ts_file, TsLanguage};
    use gitnexus_typescript::graph::{build_ts_graph, TsEdgeKind};
    use gitnexus_typescript::{TsProject, TsProjectKind};

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "codelattice-ts-{tag}-{}-{}",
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
    fn this_method_disambiguates_and_builtins_do_not_false_bind() {
        let dir = temp_dir("accuracy");
        let file = dir.join("app.ts");
        let src = r#"class Alpha {
  helper(): number {
    return 1;
  }
  run(): number {
    return this.helper();
  }
}

class Beta {
  helper(): number {
    return 2;
  }
  log(msg: string): void {}
  map(fn: () => void): void {}
}

function useBuiltins(items: number[]): number[] {
  console.log("hello");
  return items.map((x) => x + 1);
}
"#;
        std::fs::write(&file, src).unwrap();

        let ext = extract_ts_file(src, TsLanguage::TypeScript);
        let mut syms = BTreeMap::new();
        let mut imps = BTreeMap::new();
        let mut refs = BTreeMap::new();
        syms.insert(file.clone(), ext.symbols);
        imps.insert(file.clone(), ext.imports);
        refs.insert(file.clone(), ext.references);

        let project = TsProject {
            root: dir.clone(),
            kind: TsProjectKind::TypeScript,
            manifest: None,
            source_files: vec![file],
        };
        let graph = build_ts_graph(&project, &syms, &imps, &refs, None);
        let _ = std::fs::remove_dir_all(&dir);

        let mut seen = HashSet::new();
        for e in &graph.edges {
            assert!(seen.insert((e.kind, e.source.clone(), e.target.clone())));
        }

        let name_of = |id: &str| {
            graph
                .nodes
                .iter()
                .find(|n| n.id == id)
                .map(|n| {
                    let name = n.properties["name"].as_str().unwrap_or("");
                    if let Some(owner) = n.properties["ownerName"].as_str() {
                        format!("{owner}.{name}")
                    } else {
                        name.to_string()
                    }
                })
                .unwrap_or_default()
        };

        let calls: HashSet<(String, String)> = graph
            .edges
            .iter()
            .filter(|e| e.kind == TsEdgeKind::Calls)
            .map(|e| {
                (
                    name_of(e.source.as_deref().unwrap_or("")),
                    name_of(&e.target),
                )
            })
            .collect();

        assert!(
            calls.contains(&("Alpha.run".to_string(), "Alpha.helper".to_string())),
            "expected Alpha.run -> Alpha.helper; got: {calls:?}"
        );
        assert!(
            !calls.contains(&("Alpha.run".to_string(), "Beta.helper".to_string())),
            "Alpha.run must not bind to Beta.helper"
        );
        assert!(
            !calls.contains(&("useBuiltins".to_string(), "Beta.log".to_string())),
            "console.log must not bind to Beta.log"
        );
        assert!(
            !calls.contains(&("useBuiltins".to_string(), "Beta.map".to_string())),
            "items.map must not bind to Beta.map"
        );
    }

    #[test]
    fn ambiguous_and_unresolved_calls_emit_call_evidence_and_reverse_index() {
        let dir = temp_dir("evidence");
        let file = dir.join("amb.ts");
        let src = r#"class ServiceA {
  execute(): number {
    return 1;
  }
}

class ServiceB {
  execute(): number {
    return 2;
  }
}

export function caller(svc: any): number {
  externalCall();
  return svc.execute();
}
"#;
        std::fs::write(&file, src).unwrap();

        let ext = extract_ts_file(src, TsLanguage::TypeScript);
        let mut syms = BTreeMap::new();
        let mut imps = BTreeMap::new();
        let mut refs = BTreeMap::new();
        syms.insert(file.clone(), ext.symbols);
        imps.insert(file.clone(), ext.imports);
        refs.insert(file.clone(), ext.references);

        let project = TsProject {
            root: dir.clone(),
            kind: TsProjectKind::TypeScript,
            manifest: None,
            source_files: vec![file],
        };
        let graph = build_ts_graph(&project, &syms, &imps, &refs, None);
        let _ = std::fs::remove_dir_all(&dir);

        let caller = graph
            .nodes
            .iter()
            .find(|n| n.properties["name"] == "caller")
            .expect("caller node must exist");
        let sites = caller.properties["unresolvedCalls"]
            .as_array()
            .expect("caller should have unresolvedCalls");
        let exec_site = sites
            .iter()
            .find(|s| s["receiver"]["member"] == "execute")
            .expect("ambiguous execute site must exist");
        assert_eq!(exec_site["candidateCount"], 2);
        assert!(
            sites
                .iter()
                .any(|s| s["expression"] == "externalCall" && s["candidateCount"] == 0),
            "unresolved externalCall must be recorded: {sites:?}"
        );

        let targets: Vec<_> = graph
            .nodes
            .iter()
            .filter(|n| n.properties["name"] == "execute")
            .collect();
        assert_eq!(targets.len(), 2);
        for t in targets {
            let possible = t.properties["possibleCallerIds"]
                .as_array()
                .expect("execute target must have possibleCallerIds");
            assert!(
                possible.iter().any(|id| id.as_str() == Some(&caller.id)),
                "possibleCallerIds must include caller: {possible:?}"
            );
        }
    }

    #[test]
    fn layer2_await_generic_optional_chain_typed_receivers_inheritance_and_jsx() {
        let dir = temp_dir("layer2");
        let file = dir.join("view.tsx");
        let src = r#"async function fetchJson<T>(url: string): Promise<T> {
  return {} as T;
}

class BaseRunner {
  baseStep(): void {}
}

class ServiceA extends BaseRunner {
  save(): void {}
}

class ServiceB {
  save(): void {}
}

class Controller {
  private repo: ServiceA = new ServiceA();

  async load(svc: ServiceA): Promise<void> {
    await fetchJson<string>("/api");
    svc?.save();
    this.repo.save();
    this.repo.baseStep();
    void import("./lazy");
  }
}

class Derived extends BaseRunner {
  exec(): void {
    this.baseStep();
  }
}

function UserCard() {
  return <div>card</div>;
}

function Page() {
  return <div><UserCard /></div>;
}
"#;
        std::fs::write(&file, src).unwrap();

        let ext = extract_ts_file(src, TsLanguage::Tsx);
        let mut syms = BTreeMap::new();
        let mut imps = BTreeMap::new();
        let mut refs = BTreeMap::new();
        syms.insert(file.clone(), ext.symbols);
        imps.insert(file.clone(), ext.imports);
        refs.insert(file.clone(), ext.references);

        let project = TsProject {
            root: dir.clone(),
            kind: TsProjectKind::Tsx,
            manifest: None,
            source_files: vec![file],
        };
        let graph = build_ts_graph(&project, &syms, &imps, &refs, None);
        let _ = std::fs::remove_dir_all(&dir);

        let name_of = |id: &str| {
            graph
                .nodes
                .iter()
                .find(|n| n.id == id)
                .map(|n| {
                    let name = n.properties["name"].as_str().unwrap_or("");
                    if let Some(owner) = n.properties["ownerName"].as_str() {
                        format!("{owner}.{name}")
                    } else {
                        name.to_string()
                    }
                })
                .unwrap_or_default()
        };

        let calls: HashSet<(String, String)> = graph
            .edges
            .iter()
            .filter(|e| e.kind == TsEdgeKind::Calls)
            .map(|e| {
                (
                    name_of(e.source.as_deref().unwrap_or("")),
                    name_of(&e.target),
                )
            })
            .collect();

        assert!(
            calls.contains(&("Controller.load".to_string(), "fetchJson".to_string())),
            "await fetchJson<string>() should resolve to fetchJson: {calls:?}"
        );
        assert!(
            calls.contains(&("Controller.load".to_string(), "ServiceA.save".to_string())),
            "typed param/field should resolve to ServiceA.save: {calls:?}"
        );
        assert!(
            !calls.contains(&("Controller.load".to_string(), "ServiceB.save".to_string())),
            "typed ServiceA must not bind to ServiceB.save: {calls:?}"
        );
        assert!(
            calls.contains(&(
                "Controller.load".to_string(),
                "BaseRunner.baseStep".to_string()
            )),
            "this.repo.baseStep() should resolve through ServiceA extends BaseRunner: {calls:?}"
        );
        assert!(
            calls.contains(&(
                "Derived.exec".to_string(),
                "BaseRunner.baseStep".to_string()
            )),
            "Derived.exec should inherit BaseRunner.baseStep: {calls:?}"
        );
        assert!(
            calls.contains(&("Page".to_string(), "UserCard".to_string())),
            "TSX <UserCard /> should emit Page -> UserCard CALLS edge: {calls:?}"
        );
    }

    #[test]
    fn implements_interface_receiver_resolves_to_sole_impl_class() {
        let dir = temp_dir("implements");
        let file = dir.join("bridge.ts");
        let src = r#"interface TextBridge {
  logInfo(msg: string): void;
}

class RealBridge implements TextBridge {
  logInfo(msg: string): void {}
}

class OtherHost {
  logInfo(msg: string): void {}
}

class Consumer {
  private bridge: TextBridge = new RealBridge();

  run(): void {
    this.bridge.logInfo("hi");
  }
}
"#;
        std::fs::write(&file, src).unwrap();
        let ext = extract_ts_file(src, TsLanguage::TypeScript);
        let mut syms = BTreeMap::new();
        let mut imps = BTreeMap::new();
        let mut refs = BTreeMap::new();
        syms.insert(file.clone(), ext.symbols);
        imps.insert(file.clone(), ext.imports);
        refs.insert(file.clone(), ext.references);

        let project = TsProject {
            root: dir.clone(),
            kind: TsProjectKind::TypeScript,
            manifest: None,
            source_files: vec![file],
        };
        let graph = build_ts_graph(&project, &syms, &imps, &refs, None);
        let _ = std::fs::remove_dir_all(&dir);

        let name_of = |id: &str| {
            graph
                .nodes
                .iter()
                .find(|n| n.id == id)
                .map(|n| {
                    let name = n.properties["name"].as_str().unwrap_or("");
                    if let Some(owner) = n.properties["ownerName"].as_str() {
                        format!("{owner}.{name}")
                    } else {
                        name.to_string()
                    }
                })
                .unwrap_or_default()
        };
        let calls: HashSet<(String, String)> = graph
            .edges
            .iter()
            .filter(|e| e.kind == TsEdgeKind::Calls)
            .map(|e| {
                (
                    name_of(e.source.as_deref().unwrap_or("")),
                    name_of(&e.target),
                )
            })
            .collect();

        assert!(
            calls.contains(&("Consumer.run".to_string(), "RealBridge.logInfo".to_string())),
            "interface receiver should resolve to sole implements class: {calls:?}"
        );
        assert!(
            !calls.contains(&("Consumer.run".to_string(), "OtherHost.logInfo".to_string())),
            "must not bind to unrelated class: {calls:?}"
        );
    }

    #[test]
    fn ts_denoises_super_ctor_expect_node_and_nested_this_array_push() {
        let dir = temp_dir("ts-denoise");
        let file = dir.join("spec.ts");
        let src = r#"class Base {
  baseMethod(): void {}
}

class Child extends Base {
  arr: string[] = [];

  constructor() {
    super();
  }

  run(): void {
    super.baseMethod();
    expect(1);
    this.arr.push("a");
    fs.readFileSync("x");
    Float32Array.from([1, 2]);
    new Float32Array(4);
    $r("app.string.title");
    LengthMetrics.vp(12);
    realMissingTsCall();
  }
}
"#;
        std::fs::write(&file, src).unwrap();
        let ext = extract_ts_file(src, TsLanguage::TypeScript);
        let mut syms = BTreeMap::new();
        let mut imps = BTreeMap::new();
        let mut refs = BTreeMap::new();
        syms.insert(file.clone(), ext.symbols);
        imps.insert(file.clone(), ext.imports);
        refs.insert(file.clone(), ext.references);

        let project = TsProject {
            root: dir.clone(),
            kind: TsProjectKind::TypeScript,
            manifest: None,
            source_files: vec![file],
        };
        let graph = build_ts_graph(&project, &syms, &imps, &refs, None);
        let _ = std::fs::remove_dir_all(&dir);

        let name_of = |id: &str| {
            graph
                .nodes
                .iter()
                .find(|n| n.id == id)
                .map(|n| {
                    let name = n.properties["name"].as_str().unwrap_or("");
                    if let Some(owner) = n.properties["ownerName"].as_str() {
                        format!("{owner}.{name}")
                    } else {
                        name.to_string()
                    }
                })
                .unwrap_or_default()
        };
        let calls: HashSet<(String, String)> = graph
            .edges
            .iter()
            .filter(|e| e.kind == TsEdgeKind::Calls)
            .map(|e| {
                (
                    name_of(e.source.as_deref().unwrap_or("")),
                    name_of(&e.target),
                )
            })
            .collect();
        assert!(
            calls.contains(&("Child.run".to_string(), "Base.baseMethod".to_string())),
            "super.baseMethod() must still resolve: {calls:?}"
        );

        let run_node = graph
            .nodes
            .iter()
            .find(|n| n.properties["name"] == "run" && n.properties["ownerName"] == "Child")
            .unwrap();
        let sites = run_node.properties["unresolvedCalls"]
            .as_array()
            .expect("realMissingTsCall must remain recorded");
        assert!(
            sites.iter().any(|s| s["expression"] == "realMissingTsCall"),
            "real unresolved call must stay: {sites:?}"
        );
        for noise in [
            "super",
            "expect",
            "this.arr.push",
            "fs.readFileSync",
            "Float32Array",
            "$r",
            "LengthMetrics.vp",
        ] {
            assert!(
                sites.iter().all(|s| s["expression"] != noise),
                "noise {noise} should be filtered: {sites:?}"
            );
        }
    }
}
