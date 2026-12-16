//! 调度、异步阈值和项目分析使用同一 CJPM 源码范围。
use gitnexus_analysis_scheduler::{
    self as scheduler, AnalysisRequest, AnalysisSchedule, ScheduleError,
};

pub(crate) fn build_schedule(request: &AnalysisRequest) -> Result<AnalysisSchedule, ScheduleError> {
    #[cfg(feature = "tree-sitter-cangjie")]
    if matches!(request.language.as_str(), "cangjie" | "cj") {
        let root = std::path::Path::new(&request.root)
            .canonicalize()
            .map_err(|e| ScheduleError::Io(e.to_string()))?;
        let paths = inputs(&root).map_err(ScheduleError::Io)?;
        // 调度器仅允许根下的文件。以共同祖先校验显式白名单，不扫描祖先目录。
        let mut base = root.as_path();
        for path in &paths {
            while !path.starts_with(base) {
                base = base.parent().ok_or_else(|| {
                    ScheduleError::Io(format!("unverified input: {}", path.display()))
                })?;
            }
        }
        let mut scoped = request.clone();
        scoped.root = base.to_string_lossy().into_owned();
        let mut schedule = scheduler::build_schedule_with_files(&scoped, Some(&paths))?;
        schedule.request.root = root.to_string_lossy().into_owned();
        return Ok(schedule);
    }
    scheduler::build_schedule(request)
}

#[cfg(feature = "tree-sitter-cangjie")]
pub(crate) fn inputs(root: &std::path::Path) -> Result<Vec<std::path::PathBuf>, String> {
    let project =
        gitnexus_cangjie::project::build_project_model(root).map_err(|e| e.to_string())?;
    // 输入不完整时不能证明旧图可复用。
    if let Some(e) = project.discovery_errors.first() {
        return Err(format!("{}: {}", e.path, e.reason));
    }
    let mut files = project.source_files;
    files.extend(project.manifest_files);
    files.sort();
    files.dedup();
    Ok(files)
}

#[cfg(feature = "tree-sitter-cangjie")]
pub(crate) fn cache_inputs(
    root: &std::path::Path,
    hashes: &mut std::collections::HashMap<String, u64>,
) {
    use gitnexus_cangjie::project::{build_project_model_with_options, CangjieProjectOptions};
    use std::hash::{Hash, Hasher};
    let options = CangjieProjectOptions::from_env();
    let Ok(project) = build_project_model_with_options(root, &options) else {
        return;
    };
    // 内存命中也必须校验根外源码与工作区清单，不能只依赖根内 mtime。
    let mut state = std::collections::hash_map::DefaultHasher::new();
    // 即使源文件完全不变，引用规则升级也必须让旧图失效。
    gitnexus_cangjie::graph::CANGJIE_REFERENCE_VERSION.hash(&mut state);
    options.normalized_scopes().hash(&mut state);
    project.consumer_scopes.hash(&mut state);
    serde_json::to_vec(&project.unindexed_consumers)
        .ok()
        .hash(&mut state);
    for path in project.manifest_files.iter().chain(
        project
            .source_files
            .iter()
            .filter(|p| !p.starts_with(&project.root)),
    ) {
        path.hash(&mut state);
        std::fs::read(path).ok().hash(&mut state);
    }
    hashes.insert("cangjie:project".into(), state.finish());
}
