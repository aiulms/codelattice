#![cfg(feature = "tree-sitter-cangjie")]
use gitnexus_cangjie::graph::{inspect_cangjie_project, EdgeKind};
use std::path::Path;
#[test]
fn exclusive_save_paths() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/cangjie/platform-save")
        .canonicalize()
        .unwrap();
    let out = inspect_cangjie_project(&root).unwrap();
    let saves: Vec<_> = out.nodes.iter().filter(|n| n.label == "saveFile").collect();
    assert_eq!(saves.len(), 2);
    assert_ne!(saves[0].id, saves[1].id);
    for n in saves {
        let os = if n.properties["startLine"] == 6 {
            "Linux"
        } else {
            "Windows"
        };
        assert!(n.properties["condition"].as_str().unwrap().contains(os));
        let edges: Vec<_> = out
            .edges
            .iter()
            .filter(|e| e.kind == EdgeKind::Calls && e.source_id == n.id)
            .collect();
        assert_eq!(edges.len(), 1);
        assert!(edges[0].target_id.ends_with(&format!("save{os}#0")));
    }
    let run = out.nodes.iter().find(|n| n.label == "runSave").unwrap();
    assert_eq!(
        run.properties["unresolvedCalls"][0]["candidateIds"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert!(!out
        .edges
        .iter()
        .any(|e| e.kind == EdgeKind::Calls && e.source_id == run.id));
}

#[test]
fn overloads_and_reversed_platforms_keep_endpoints() {
    let root = std::env::temp_dir().join(format!("cl-platform-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    std::fs::create_dir(root.join("src")).unwrap();
    std::fs::write(
        root.join("cjpm.toml"),
        "[package]\nname='sample'\nversion='0.1.0'\nsrc-dir='src'\n",
    )
    .unwrap();
    let defs = [
        "@When[os == \"Windows\"]\nfunc saveFile(): Unit { windows() }",
        "@When[os == \"Linux\"]\nfunc saveFile(): Unit { linux() }",
    ];
    let unconditional = "func saveFile(): Unit { linux() }";
    for branches in [
        defs.join("\n"),
        defs[0].to_string(),
        unconditional.to_string(),
    ] {
        std::fs::write(root.join("src/main.cj"),format!("package sample\nfunc windows(): Unit {{}}\nfunc linux(): Unit {{}}\n{branches}\nfunc runSave(): Unit {{ saveFile() }}\nfunc write(x: Int32): Unit {{ linux() }}\nfunc write(x: Int64): Unit {{ windows() }}\nfunc ambiguous(): Unit {{ write(1) }}\n")).unwrap();
        let g = inspect_cangjie_project(&root).unwrap();
        assert!(g.analysis.complete);
        let ids: std::collections::HashSet<_> = g.nodes.iter().map(|n| &n.id).collect();
        assert_eq!(ids.len(), g.nodes.len());
        for e in &g.edges {
            assert!(ids.contains(&e.source_id) && ids.contains(&e.target_id));
        }
        let calls: Vec<_> = g
            .edges
            .iter()
            .filter(|e| e.kind == EdgeKind::Calls)
            .collect();
        assert!(!calls.iter().any(|e| e.source_id.contains("ambiguous")));
        assert_eq!(
            calls
                .iter()
                .filter(|e| e.source_id.contains("runSave"))
                .count(),
            usize::from(branches == unconditional)
        );
        // 单个带条件的定义也可能不在当前平台。只有无条件唯一声明可以直接绑定。
        if branches != unconditional {
            let run = g.nodes.iter().find(|n| n.label == "runSave").unwrap();
            assert_eq!(
                run.properties["unresolvedCalls"][0]["candidateCount"],
                if branches == defs[0] { 1 } else { 2 }
            );
        }
        for n in g
            .nodes
            .iter()
            .filter(|n| n.label == "saveFile" || n.label == "write")
        {
            let target = if n.properties["condition"]
                .as_str()
                .is_some_and(|s| s.contains("Windows"))
                || n.properties["signature"] == "(x: Int64): Unit"
            {
                "windows"
            } else {
                "linux"
            };
            assert!(calls
                .iter()
                .any(|e| e.source_id == n.id && e.target_id.contains(target)));
        }
    }
    std::fs::remove_dir_all(root).unwrap();
}
