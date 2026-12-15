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
