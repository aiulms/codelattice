//! 调度、异步阈值和项目分析使用同一 CJPM 源码范围。
use gitnexus_analysis_scheduler::{
    self as scheduler, AnalysisRequest, AnalysisSchedule, ScheduleError,
};

pub(crate) fn build_schedule(request: &AnalysisRequest) -> Result<AnalysisSchedule, ScheduleError> {
    #[cfg(feature = "tree-sitter-cangjie")]
    if matches!(request.language.as_str(), "cangjie" | "cj") {
        let paths = inputs(std::path::Path::new(&request.root)).map_err(ScheduleError::Io)?;
        return scheduler::build_schedule_with_files(request, Some(&paths));
    }
    scheduler::build_schedule(request)
}

#[cfg(feature = "tree-sitter-cangjie")]
pub(crate) fn inputs(root: &std::path::Path) -> Result<Vec<std::path::PathBuf>, String> {
    use gitnexus_cangjie::{
        manifest::{active_members, resolve_workspace_manifest},
        project::discover_source_files,
    };
    let root = root.canonicalize().map_err(|e| e.to_string())?;
    let ws = resolve_workspace_manifest(&root).map_err(|e| e.to_string())?;
    // 项目模型容忍缺少成员清单，但不能因此继续复用旧版图。
    if ws
        .root
        .workspace
        .as_ref()
        .is_some_and(|w| active_members(w).len() != ws.members.len())
    {
        return Err("CJPM member unavailable, check active member manifests".into());
    }
    let mut paths = std::collections::BTreeSet::new();
    for (dir, m) in
        std::iter::once(("", &ws.root)).chain(ws.members.iter().map(|(dir, m)| (dir.as_str(), m)))
    {
        let base = root.join(dir);
        paths.insert(base.join("cjpm.toml"));
        if let Some(pkg) = m
            .package
            .as_ref()
            .filter(|p| p.name.as_ref().is_some_and(|n| !n.is_empty()))
        {
            // 从声明根起步。只在根之下沿用分析器跳过隐藏子目录与 target 的规则。
            let src = base.join(&pkg.src_dir);
            if !src.canonicalize().is_ok_and(|p| p.starts_with(&root)) {
                return Err(format!(
                    "CJPM source root unavailable or outside project: {}",
                    src.display()
                ));
            }
            let discovery = discover_source_files(&src);
            if let Some(e) = discovery.errors.first() {
                return Err(format!("{}: {}", e.path, e.reason));
            }
            paths.extend(discovery.files);
        }
    }
    Ok(paths.into_iter().collect())
}
