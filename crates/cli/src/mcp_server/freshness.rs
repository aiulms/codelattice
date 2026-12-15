//! 单类增量只能覆盖同一类文件变化。审查和混合变化必须走完整快照。
use super::*;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum ReadMode {
    Query,
    Review,
    CacheOnly,
}

pub(super) const MIXED: &str = "mixed_file_changes";

pub(super) fn classify(
    root: &Path,
    cached: &HashMap<String, u64>,
    current: HashMap<String, u64>,
) -> Option<StaleReason> {
    let mut added = Vec::new();
    let mut removed = Vec::new();
    let mut modified = Vec::new();
    for path in current.keys() {
        if !cached.contains_key(path) && !should_ignore_for_fingerprint(path, root) {
            added.push(path.clone());
        }
    }
    for (path, old) in cached {
        if should_ignore_for_fingerprint(path, root) {
            continue;
        }
        match current.get(path) {
            Some(now) if old == now => {}
            Some(_) => modified.push(path.clone()),
            None => removed.push(path.clone()),
        }
    }
    // 重命名同时出现删除与新增，不能让其中一侧盖住另一侧。
    match (added.is_empty(), removed.is_empty(), modified.is_empty()) {
        (true, true, true) => None,
        (false, true, true) => Some(StaleReason::FileAdded(added)),
        (true, false, true) => Some(StaleReason::FileRemoved(removed)),
        (true, true, false) => Some(StaleReason::FileModified(modified)),
        _ => Some(StaleReason::MixedFiles),
    }
}

pub(super) fn file_changes(entry: &CacheEntry, root: &Path, language: &str) -> Option<StaleReason> {
    let change = check_stale(root, &entry.file_mtimes, language);
    if !entry.delta.applied {
        return change;
    }
    // 内存叠加层相对原始基线计算。撤销一次新增、恢复删除或改动集合缩小时，
    // 旧 overlay 里可能还有本轮不会被清理的节点，不能再当作新鲜基线。
    let covered = match &change {
        Some(StaleReason::FileAdded(files) | StaleReason::FileModified(files)) => {
            entry.delta.removed_files.is_empty() && covers(files, &entry.delta.replaced_files)
        }
        Some(StaleReason::FileRemoved(files)) => {
            entry.delta.replaced_files.is_empty() && covers(files, &entry.delta.removed_files)
        }
        _ => false,
    };
    if covered {
        change
    } else {
        Some(StaleReason::MixedFiles)
    }
}

fn covers(files: &[String], previous: &BTreeSet<String>) -> bool {
    let paths: BTreeSet<_> = files.iter().collect();
    previous.iter().all(|file| paths.contains(file))
}

pub(super) fn requires_full(mode: ReadMode, language: &str, change: Option<&StaleReason>) -> bool {
    mode != ReadMode::Query
        || language == "cangjie"
        || matches!(change, Some(StaleReason::MixedFiles))
}

/// job 读取源码和图进入门面之间可能再次编辑。无法核对时不发布此快照。
pub(super) fn verify_job(trace: Option<&Value>, schedule: &Value) -> Result<(), String> {
    let before = trace.and_then(|v| v["sourceFingerprint"].as_str());
    if before.is_none() || before != scheduler_fingerprint(schedule).as_deref() {
        return Err(
            "Cangjie source changed or fingerprint unavailable. Retry the project job.".into(),
        );
    }
    Ok(())
}

#[test]
fn job_rejects_unverified_or_changed_sources() {
    let schedule = json!({"fingerprint":{"fingerprint":"after"}});
    assert!(verify_job(None, &schedule).is_err());
    assert!(verify_job(Some(&json!({"sourceFingerprint":"before"})), &schedule).is_err());
    assert!(verify_job(Some(&json!({"sourceFingerprint":"after"})), &schedule).is_ok());
}
