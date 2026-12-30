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
}
