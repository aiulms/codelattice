use super::tests::shared_graph_fixture;
use super::*;

fn insert_fixture(cache: &mut McpCache, i: usize) {
    let root = format!("/fixture/{i}");
    let value = shared_graph_fixture();
    cache.insert_memory_entry(
        CacheKey {
            root: root.clone(),
            language: "rust".into(),
            strict: false,
        },
        Arc::new(value.clone()),
        Arc::new(GraphView::build(&value)),
        HashMap::new(),
        HashMap::new(),
        HashMap::new(),
        Path::new(&root),
        1,
        Value::Null,
        vec![],
    );
}

#[test]
fn memory_limits_restore_and_replace() {
    let mut cache = McpCache::new();
    for i in (0..20).chain([19]) {
        insert_fixture(&mut cache, i);
    }
    assert_eq!(cache.entries.len(), 16);
    assert_eq!(cache.total_evictions, 4);
}
#[test]
fn memory_limits_warm_baseline() {
    use gitnexus_analysis_engine::dag::{AnalysisArtifact, AnalysisStage, ArtifactSemantics};
    let dir = tempfile::tempdir().unwrap();
    let mut result = SerializableResult {
        total_tasks: 1,
        completed: 1,
        failed: 0,
        total_duration_ms: 0,
        stage_times: HashMap::new(),
        executor_mode: "project-once".into(),
        artifacts: vec![AnalysisArtifact {
            schema_version: "1.0".into(),
            task_id: "fixture".into(),
            stage: AnalysisStage::Merge,
            language: "rust".into(),
            unit_id: "__project__".into(),
            cache_key: None,
            data: json!({"analyzeValue":shared_graph_fixture()}),
            error: None,
            duration_ms: 0,
            generated_from: ArtifactSemantics::default(),
        }],
    };
    let (mut entry, _) =
        build_warm_cache_entry_from_result(dir.path(), "rust", &mut result).unwrap();
    assert!(Arc::ptr_eq(
        &entry.analyze_result,
        &entry.baseline_analyze_result
    ));
    entry.reweigh();
    let initial = entry.estimated_bytes;
    graph_view_arc_mut(&mut entry.graph_view)
        .nodes_by_id
        .remove("symbol:fixture::foo");
    finalize_delta_snapshot(&mut entry, "fixture");
    entry.reweigh();
    assert!(entry.estimated_bytes > initial);
    assert_eq!(*entry.baseline_analyze_result, shared_graph_fixture());
    assert_eq!(
        entry.analyze_result["graph"]["nodes"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn memory_limits_byte_budget_and_singleton() {
    let mut cache = McpCache::new();
    insert_fixture(&mut cache, 1);
    let first = cache.entries.keys().next().unwrap().clone();
    // 模拟刚好达到预算，下一次插入即应触发字节淘汰，无需分配大图。
    cache.entries.get_mut(&first).unwrap().estimated_bytes = memory::BUDGET;
    insert_fixture(&mut cache, 2);
    assert!(!cache.entries.contains_key(&first));
    let current = cache.entries.keys().next().unwrap().clone();
    cache.entries.get_mut(&current).unwrap().estimated_bytes = memory::BUDGET + 1;
    cache.trim(&current);
    assert!(cache.entries.contains_key(&current));
    assert_eq!(cache.total_evictions, 1);
    cache.clear(None, None, "memory");
    assert_eq!(cache.memory_bytes(), 0);
}

#[test]
fn memory_limits_busy_and_locked_cache_survive_idle_tick() {
    let mut cache = McpCache::new();
    insert_fixture(&mut cache, 1);
    let cache = Mutex::new(cache);
    let mut timer = memory::IdleTimer::new();
    timer.expire_for_test();
    timer.tick(&cache, true);
    timer.tick(&cache, false);
    assert_eq!(cache.lock().unwrap().entries.len(), 1);
    timer.expire_for_test();
    let lock = cache.lock().unwrap();
    timer.tick(&cache, false);
    assert_eq!(lock.entries.len(), 1);
    drop(lock);
    timer.tick(&cache, false);
    let cache = cache.lock().unwrap();
    assert_eq!(cache.memory_bytes(), 0);
    assert_eq!(cache.total_evictions, 1);
}

/// 空闲清理必须连同 `scoped_views` 一起释放：带排除前缀的真实有界工具查询
/// 生成的派生 `GraphView` 与过滤 JSON 在 idle tick 后 `Weak::upgrade()` 必须为 `None`。
#[test]
fn idle_clear_drops_scoped_views_and_releases_bounded_query_refs() {
    let fixture = tempfile::tempdir().expect("temp fixture");
    let root = fixture.path();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(root.join("artifacts")).unwrap();
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"scoped-idle-fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/lib.rs"),
        "pub fn target_fn() {}\npub fn helper_fn() {}\n",
    )
    .unwrap();
    std::fs::write(root.join("artifacts/gen.rs"), "pub fn target_fn_gen() {}\n").unwrap();

    let canonical = root.canonicalize().unwrap();
    let raw = json!({
        "language": "rust",
        "root": canonical.to_string_lossy(),
        "summary": {"symbolCount": 3, "nodeCount": 3, "edgeCount": 1},
        "graph": {
            "nodes": [
                {"id": "a", "kind": "function", "label": "target_fn", "properties": {"sourcePath": "src/lib.rs", "name": "target_fn", "symbolKind": "function", "lineStart": 1, "lineEnd": 1}},
                {"id": "b", "kind": "function", "label": "helper_fn", "properties": {"sourcePath": "src/lib.rs", "name": "helper_fn", "symbolKind": "function", "lineStart": 2, "lineEnd": 2}},
                {"id": "c", "kind": "function", "label": "target_fn_gen", "properties": {"sourcePath": "artifacts/gen.rs", "name": "target_fn_gen", "symbolKind": "function", "lineStart": 1, "lineEnd": 1}}
            ],
            "edges": [{"type": "CALLS", "source": "a", "target": "b"}],
            "diagnostics": []
        }
    });

    let mut cache = McpCache::ephemeral();
    let file_mtimes = scan_file_mtimes(&canonical, "rust");
    let manifest_hashes = compute_manifest_hashes(&canonical);
    let docs_mtimes: HashMap<String, u64> = file_mtimes
        .iter()
        .filter(|(p, _)| p.ends_with(".md"))
        .map(|(k, v)| (k.clone(), *v))
        .collect();
    let scheduler = build_scheduler_metadata(&canonical, "rust", false, None, None);
    let base_result = Arc::new(raw);
    let base_gv = Arc::new(GraphView::build(&base_result));
    let base_result_weak = Arc::downgrade(&base_result);
    cache.insert_memory_entry(
        CacheKey {
            root: canonical.to_string_lossy().to_string(),
            language: "rust".to_string(),
            strict: false,
        },
        Arc::clone(&base_result),
        Arc::clone(&base_gv),
        file_mtimes,
        manifest_hashes,
        docs_mtimes,
        &canonical,
        1,
        scheduler.value,
        scheduler.file_snapshot,
    );
    drop(base_result);
    drop(base_gv);

    // 真实有界查询路径（非绕过 scoped 缓存的 symbol_search）：排除 artifacts 目录。
    let params = json!({
        "root": canonical.to_string_lossy(),
        "language": "rust",
        "name": "target_fn",
        "sourceBoundaryExcludedPrefixes": ["artifacts"],
    });
    let res = handle_symbol_context(&mut cache, &params).expect("bounded symbol_context");
    // handle_symbol_context 返回 MCP content 信封，内层 text 为 JSON 结果。
    let inner: Value =
        serde_json::from_str(res["content"][0]["text"].as_str().expect("content text"))
            .expect("inner json");
    assert_eq!(inner["matchCount"].as_u64(), Some(1), "{inner}");
    assert_eq!(
        inner["selected"]["file"].as_str(),
        Some("src/lib.rs"),
        "{inner}"
    );
    assert_eq!(
        inner["scopeSelection"]["excludedSourcePrefixes"],
        json!(["artifacts"]),
        "{inner}"
    );
    assert_eq!(
        cache.scoped_views.len(),
        1,
        "bounded query must populate scoped_views"
    );
    assert!(cache.scoped_views.bytes() > 0);

    // 从缓存命中同一份派生 Arc，验证强引用确实由缓存持有，随后释放本地句柄。
    let (scoped_gv, scoped_result, _, _) =
        get_scoped_analysis(&mut cache, &canonical, "rust", &params).expect("cached scoped");
    assert!(!scoped_gv.nodes_by_id.contains_key("c"));
    assert!(scoped_gv.nodes_by_id.contains_key("a"));
    let scoped_gv_weak = Arc::downgrade(&scoped_gv);
    let scoped_res_weak = Arc::downgrade(&scoped_result);
    drop(scoped_gv);
    drop(scoped_result);
    assert!(scoped_gv_weak.upgrade().is_some());
    assert!(scoped_res_weak.upgrade().is_some());
    assert!(base_result_weak.upgrade().is_some());

    let shared = Mutex::new(cache);
    let mut timer = memory::IdleTimer::new();
    timer.expire_for_test();
    timer.tick(&shared, false);

    assert!(
        scoped_gv_weak.upgrade().is_none(),
        "idle clear must release scoped GraphView strong Arc"
    );
    assert!(
        scoped_res_weak.upgrade().is_none(),
        "idle clear must release scoped JSON strong Arc"
    );
    assert!(
        base_result_weak.upgrade().is_none(),
        "idle clear must release baseline JSON strong Arc"
    );
    let guard = shared.lock().unwrap();
    assert!(guard.entries.is_empty());
    assert_eq!(guard.scoped_views.len(), 0);
    assert_eq!(guard.scoped_views.bytes(), 0);
    assert_eq!(guard.memory_bytes(), 0);
}

/// `trim` 淘汰主缓存条目时必须同步释放关联派生视图，并将派生视图计入总字节预算。
#[test]
fn trim_eviction_drops_associated_scoped_views_and_enforces_total_budget() {
    let mut cache = McpCache::new();
    insert_fixture(&mut cache, 1);
    insert_fixture(&mut cache, 2);
    let key1 = CacheKey {
        root: "/fixture/1".into(),
        language: "rust".into(),
        strict: false,
    };
    let key2 = CacheKey {
        root: "/fixture/2".into(),
        language: "rust".into(),
        strict: false,
    };

    let b = ProjectSourceBoundary {
        excluded_prefixes: vec!["nonexistent_dir".to_string()],
        project_scope: None,
        explicit_prefixes: true,
    };
    let (base_gv, base_res, scoped_gv, scoped_res) = {
        let e1 = cache.entries.get(&key1).unwrap();
        let sg = Arc::new(e1.graph_view.scoped_to(&b));
        let sr = Arc::new(b.scope_analysis_result(&e1.analyze_result));
        (e1.graph_view.clone(), e1.analyze_result.clone(), sg, sr)
    };
    let scoped_gv_weak = Arc::downgrade(&scoped_gv);
    let scoped_res_weak = Arc::downgrade(&scoped_res);
    cache.scoped_views.put(
        scoped_cache::ScopedViewKey {
            root: key1.root.clone(),
            language: key1.language.clone(),
            source_fingerprint: "fp1".into(),
            boundary: scoped_cache::boundary_key(&b),
        },
        &base_gv,
        &base_res,
        scoped_gv,
        scoped_res,
        memory::BUDGET,
    );
    drop(base_gv);
    drop(base_res);
    assert!(cache.scoped_views.bytes() > 0);
    assert_eq!(
        cache.memory_bytes(),
        cache.entries_bytes() + cache.scoped_views.bytes()
    );

    // 制造字节预算压力触发 trim 淘汰 key1。
    cache.entries.get_mut(&key1).unwrap().estimated_bytes = memory::BUDGET;
    cache.trim(&key2);
    assert!(!cache.entries.contains_key(&key1));
    assert!(cache.entries.contains_key(&key2));
    assert_eq!(
        cache.scoped_views.len(),
        0,
        "trim must drop scoped views of evicted base entry"
    );
    assert!(scoped_gv_weak.upgrade().is_none());
    assert!(scoped_res_weak.upgrade().is_none());

    // 主条目未超条目数但派生视图挤占剩余预算时，trim 末尾的 enforce_budget 兜底淘汰派生视图。
    let (gv2, res2) = {
        let e2 = cache.entries.get(&key2).unwrap();
        (e2.graph_view.clone(), e2.analyze_result.clone())
    };
    let rem = memory::BUDGET.saturating_sub(cache.entries_bytes());
    cache.scoped_views.put(
        scoped_cache::ScopedViewKey {
            root: key2.root.clone(),
            language: key2.language.clone(),
            source_fingerprint: "fp2".into(),
            boundary: scoped_cache::boundary_key(&b),
        },
        &gv2,
        &res2,
        Arc::new(gv2.scoped_to(&b)),
        Arc::new(b.scope_analysis_result(&res2)),
        rem,
    );
    drop(gv2);
    drop(res2);
    cache.entries.get_mut(&key2).unwrap().estimated_bytes = memory::BUDGET - 64;
    cache.trim(&key2);
    assert_eq!(cache.scoped_views.len(), 0);
    assert_eq!(cache.memory_bytes(), memory::BUDGET - 64);
}
