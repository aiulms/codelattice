//! 临时协调同一图槽的首次生成。文件只做互斥，内容与版本仍由正常读路径校验。
use super::*;
use std::fs::{File, OpenOptions};

fn enabled() -> bool {
    std::env::var("CODELATTICE_CJ_COORDINATE").as_deref() != Ok("off")
}

/// 只在既有同步阈值以内、没有本地任务需续查时跳过 probe。
/// 随后的 lookup 仍执行正常新鲜度校验，避免探测与实际读取分别解码整图。
#[cfg_attr(not(feature = "tree-sitter-cangjie"), allow(unused_variables))]
pub(super) fn direct(root: &str, lang: &str, limit: usize) -> bool {
    #[cfg(feature = "tree-sitter-cangjie")]
    if lang == "cangjie" && enabled() && !crate::mcp_job::MCP_JOBS.has_root_job(root, lang) {
        return crate::source_schedule::inputs(Path::new(root)).is_ok_and(|files| {
            files
                .iter()
                .filter(|p| p.extension().is_some_and(|e| e == "cj"))
                .count()
                <= limit
        });
    }
    false
}

pub(super) fn claim(key: &str, lang: &str, mode: ReadMode) -> Option<File> {
    if lang != "cangjie" || mode != ReadMode::Query || !enabled() {
        return None;
    }
    let path = get_persistent_cache_dir()?.join(persistent_cache_filename(key, lang));
    acquire(&path, Duration::from_millis(500), || false)
}

fn acquire(path: &Path, budget: Duration, cancelled: impl Fn() -> bool) -> Option<File> {
    if path.exists() {
        return None;
    }
    // 常驻空锁文件保证竞争者面对同一 inode。进程退出时内核释放锁。
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_extension("lock"))
        .ok()?;
    let start = Instant::now();
    loop {
        if cancelled() || path.exists() {
            return None;
        }
        match lock.try_lock() {
            Ok(()) => return Some(lock),
            Err(std::fs::TryLockError::WouldBlock) if start.elapsed() < budget => {
                std::thread::sleep(Duration::from_millis(5));
            }
            // 共享盘不支持、长任务或用户关闭时独立分析。等待者始终重新验证来源。
            Err(_) => return None,
        }
    }
}

use crate::engine_bridge::{graph_counts, ProjectAnalysisRun};

/// 只在已启动的自动 job 中调用。等待文件锁期间不持有门面或任务表锁。
/// 持有者沿用正常分析直至原子发布，竞争者只消费通过现有全部校验的图。
pub(crate) fn automatic(root: &Path, id: &str) -> (Option<File>, Option<ProjectAnalysisRun>) {
    let cancelled = || crate::mcp_job::MCP_JOBS.is_cancelled(id);
    let (Ok(root), Some(dir)) = (root.canonicalize(), get_persistent_cache_dir()) else {
        return (None, None);
    };
    if !enabled() {
        return (None, None);
    }
    let key = format!("{}:cangjie:false", root.to_string_lossy());
    let path = dir.join(persistent_cache_filename(&key, "cangjie"));
    let started = Instant::now();
    let guard = acquire(&path, Duration::from_secs(5), cancelled);
    if cancelled() || !path.exists() {
        return (guard, None);
    }
    let hit = try_load_persistent(
        &key,
        "cangjie",
        false,
        &root,
        &mut PersistentStaleContext::default(),
    );
    let PersistentLookupResult::FreshHit(hit) = hit else {
        return (guard, None);
    };
    (guard, restored(hit, &root, started))
}

fn restored(hit: PersistentCacheHit, root: &Path, started: Instant) -> Option<ProjectAnalysisRun> {
    let raw = hit.analyze_result;
    let graph = &raw["graph"];
    let report = &graph["analysis"];
    if raw["language"] != "cangjie" || report["complete"] != true {
        return None;
    }
    // 显式声明根和活动成员下的文件必须逐个吻合。缺失或重叠范围交还本地分析。
    let expected: BTreeSet<_> = hit
        .scheduler_files
        .iter()
        .filter(|f| f.path.ends_with(".cj"))
        .map(|f| f.path.as_str())
        .collect();
    for key in ["discoveredFiles", "analyzedFiles"] {
        let paths = report[key].as_array()?;
        if paths.len() != expected.len()
            || paths
                .iter()
                .filter_map(Value::as_str)
                .collect::<BTreeSet<_>>()
                != expected
        {
            return None;
        }
    }
    let (node_count, edge_count, symbol_count, call_edge_count) =
        graph_counts(graph["nodes"].as_array()?, graph["edges"].as_array()?);
    if symbol_count == 0 {
        return None;
    }
    let fingerprint = scheduler_fingerprint(&hit.scheduler)?;
    let trace = json!({
        "schemaVersion":"codelattice.languageAnalysisTrace.v1","language":"cangjie","root":root,
        "sourceFingerprint":fingerprint,"granularity":"persistent_restore","sourceFileCount":expected.len(),
        "nodeCount":node_count,"edgeCount":edge_count,"symbolCount":symbol_count,"callEdgeCount":call_edge_count,
        "totalMs":started.elapsed().as_millis() as u64,
        "stages":{"parsePassesPerFile":0,"sourceReadPasses":0,"fileReuse":{"sourceReads":0,"sourceBytes":0,
            "parsedFiles":0,"reusedFiles":0,"reusedReferences":0,"reboundFiles":0}},
        "generatedFrom":{"staticAnalysis":true,"projectOnceAnalyzer":false,"diagnosticsExecuted":false,
            "targetCodeExecuted":false,"runtimeVerified":false,"cacheLayer":"persistent"},
        "notes":["Validated persistent graph. No local parse. Scheduler reads for source validation are separate."]
    });
    Some(ProjectAnalysisRun {
        analyze_value: raw,
        node_count,
        edge_count,
        symbol_count,
        call_edge_count,
        analysis_trace: Some(trace),
    })
}
