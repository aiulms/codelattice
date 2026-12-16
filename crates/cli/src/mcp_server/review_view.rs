//! 暂存审查只读 Git 对象。临时物化让原有路径分析器、片段和工作区共用同一份输入。
use super::*;
use sha2::{Digest, Sha256};
use std::io::{self, BufRead, Read, Write};
use std::process::{Command, Stdio};

fn git(root: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(root)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.quotePath=false",
            "--no-replace-objects",
        ]);
    cmd
}

fn read(root: &Path, args: &[&str]) -> io::Result<Vec<u8>> {
    let out = git(root).args(args).output()?;
    if !out.status.success() {
        return Err(io::Error::other(
            String::from_utf8_lossy(&out.stderr).into_owned(),
        ));
    }
    Ok(out.stdout)
}

// 批量读取原始 blob，不走 checkout、smudge、textconv 或外部 diff。逐个流式复制。
fn materialize(repo: &Path, dest: &Path, listing: &str) -> io::Result<()> {
    let mut child = git(repo)
        .args(["cat-file", "--batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let result = (|| {
        let mut input = child.stdin.take().unwrap();
        let mut output = io::BufReader::new(child.stdout.take().unwrap());
        for item in listing.split_terminator('\0') {
            let (meta, name) = item
                .split_once('\t')
                .ok_or_else(|| io::Error::other("invalid index record"))?;
            let fields: Vec<_> = meta.split_whitespace().collect();
            let path = Path::new(name);
            // 不跟随符号链接或子模块，也不把冲突版本当成完整文件。
            let normal = path.components().all(|segment| match segment {
                std::path::Component::Normal(part) => !part.eq_ignore_ascii_case(".git"),
                _ => false,
            });
            if fields.len() != 3
                || !matches!(fields[0], "100644" | "100755")
                || fields[2] != "0"
                || name.contains(['\n', '\r', '\t', '"', '\\'])
                || !normal
            {
                let reason = format!("unsupported index entry or unresolved conflict: {name}");
                return Err(io::Error::other(reason));
            }
            let target = dest.join(path);
            std::fs::create_dir_all(target.parent().unwrap())?;
            let mut file = std::fs::File::create_new(target)?;
            writeln!(input, "{}", fields[1])?;
            let mut header = String::new();
            output.read_line(&mut header)?;
            let size = header
                .trim_end()
                .strip_prefix(&format!("{} blob ", fields[1]))
                .and_then(|s| s.parse::<u64>().ok())
                .ok_or_else(|| io::Error::other("missing index blob"))?;
            let mut end = [0];
            if io::copy(&mut output.by_ref().take(size), &mut file)? != size {
                return Err(io::Error::other("short blob"));
            }
            output.read_exact(&mut end)?;
            if end != [b'\n'] {
                return Err(io::Error::other("invalid blob boundary"));
            }
            // 内容已进入视图键，固定临时副本时间保证同一快照可跨进程命中。
            file.set_modified(
                std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000),
            )?;
        }
        Ok(())
    })();
    let status = child.wait()?;
    result?;
    if !status.success() {
        return Err(io::Error::other("git cat-file failed"));
    }
    Ok(())
}

pub(super) struct IndexContext {
    pub diff: String,
    pub slot: String,
    /// 原始仓库内项目根：git 基线解析/仓库身份使用它，分析证据使用物化临时目录。
    pub origin_root: PathBuf,
}

struct Snapshot {
    head: Option<String>,
    _dir: tempfile::TempDir,
    root: PathBuf,
    diff: String,
    fingerprint: String,
}
fn capture(root: &Path) -> io::Result<Snapshot> {
    let repo = find_git_root_upwards(root).ok_or_else(|| io::Error::other("not a Git worktree"))?;
    let rel = root.strip_prefix(&repo).unwrap();
    let list = ["ls-files", "--stage", "-z"];
    let before = read(&repo, &list)?;
    let head = || read(&repo, &["rev-parse", "--verify", "--quiet", "HEAD"]).unwrap_or_default();
    let base = head();
    let relative = format!("--relative={}", rel.display());
    let mut args = vec![
        "diff",
        "--cached",
        "--no-ext-diff",
        "--no-textconv",
        "--no-color",
        "--unified=0",
        "--src-prefix=a/",
        "--dst-prefix=b/",
    ];
    if !rel.as_os_str().is_empty() {
        args.push(&relative)
    }
    args.push("--");
    let listing = std::str::from_utf8(&before).map_err(io::Error::other)?;
    let mut hash = Sha256::new();
    hash.update(repo.as_os_str().as_encoded_bytes());
    hash.update([0]);
    hash.update(&before);
    let fingerprint = format!("{:x}", hash.finalize());
    // 不共享可写目录。并发审查遇到同名占用时使用独立副本。
    let dir = if let Some(cache) = get_persistent_cache_dir() {
        tempfile::Builder::new()
            .prefix(&format!("index-{fingerprint}"))
            .rand_bytes(0)
            .tempdir_in(cache)
            .or_else(|_| tempfile::tempdir())?
    } else {
        tempfile::tempdir()?
    };
    let top = dir
        .path()
        .canonicalize()?
        .join(repo.file_name().unwrap_or_default());
    std::fs::create_dir(&top)?;
    materialize(&repo, &top, listing)?;
    let diff = raw_diff(&repo, Some(&top), &args)?;
    if before != read(&repo, &list)? || base != head() {
        return Err(io::Error::other(
            "index or HEAD changed during capture; retry",
        ));
    }
    let root = if rel.as_os_str().is_empty() {
        top
    } else {
        top.join(rel)
    };
    if !root.is_dir() {
        return Err(io::Error::other("requested directory absent in index"));
    }
    Ok(Snapshot {
        head: String::from_utf8(base)
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty()),
        _dir: dir,
        root,
        diff: String::from_utf8_lossy(&diff).into_owned(),
        fingerprint,
    })
}

fn rebase(value: &mut Value, from: &str, to: &str) {
    match value {
        Value::String(s) if s.contains(from) => *s = s.replace(from, to),
        Value::Array(a) => a.iter_mut().for_each(|v| rebase(v, from, to)),
        Value::Object(o) => o.values_mut().for_each(|v| rebase(v, from, to)),
        _ => {}
    }
}

pub(super) fn staged(params: &Value) -> bool {
    params["diffMode"] == "staged"
        || (params.get("diffMode").is_none() && params["scope"] == "staged")
}

fn run(
    cache: &mut McpCache,
    params: &Value,
    f: impl FnOnce(&mut McpCache, &Value, &Path) -> Result<Value, Value>,
) -> Result<Value, Value> {
    if !params["baseRef"].is_null() {
        return Err(mcp_error(
            "unsupported_snapshot",
            "staged + baseRef is ambiguous; omit baseRef",
        ));
    }
    let original = validate_root_path(params["root"].as_str().unwrap_or(""))?;
    let view =
        capture(&original).map_err(|e| mcp_error("index_snapshot_unavailable", &e.to_string()))?;
    let mut args = params.clone();
    args["root"] = json!(view.root);
    args["diffMode"] = json!("staged");
    let lang = crate::resolve_language(params["language"].as_str().unwrap_or("auto"), &view.root)
        .map_err(|e| mcp_error("index_snapshot_unavailable", &e))?;
    if lang == "cangjie" && !view.root.join("cjpm.toml").is_file() {
        return Err(mcp_error(
            "index_snapshot_unavailable",
            "No cjpm.toml at this index root. Stage the manifest or select its project root; worktree files are excluded.",
        ));
    }
    args["language"] = json!(lang);
    cache.index_diff = Some(IndexContext {
        diff: view.diff,
        slot: format!("index:{}", original.display()),
        origin_root: original.clone(),
    });
    let result = f(cache, &args, &view.root);
    cache.index_diff = None;
    let mut data = match result {
        Ok(data) => data,
        Err(mut err) => {
            // 错误路径也要把临时物化根路径替换回调用方 root（例如 stale_cursor.restartCall）。
            rebase(
                &mut err,
                &view.root.to_string_lossy(),
                &original.to_string_lossy(),
            );
            return Err(err);
        }
    };
    rebase(
        &mut data,
        &view.root.to_string_lossy(),
        &original.to_string_lossy(),
    );
    data["sourceView"] =
        json!({"kind":"index","fingerprint":view.fingerprint,"baseHead":view.head});
    Ok(data)
}

pub(super) fn tool(
    cache: &mut McpCache,
    params: &Value,
    handler: fn(&mut McpCache, &Value) -> Result<Value, Value>,
) -> Result<Value, Value> {
    // 临时视图只能由当前请求持有，异步任务不能在清理后继续读取。
    if matches!(
        params["mode"].as_str(),
        Some("job" | "job_status" | "job_detail" | "job_cancel")
    ) {
        return Err(mcp_error(
            "unsupported_snapshot",
            "Use mode=changed_symbols with diffMode=staged; jobs analyze the working tree",
        ));
    }
    let result = run(cache, params, |cache, args, _| {
        let r = handler(cache, args)?;
        Ok(unwrap_tool_result(&r))
    })?;
    Ok(tool_result(&result))
}

pub(crate) fn cli(
    params: &Value,
    scope: &str,
    policy: crate::WorkspaceImpactPolicy,
) -> Result<Value, Value> {
    // CLI 与原生 MCP 共用同一个进程缓存，避免两个独立子进程分别选取审查版本。
    let build = |cache: &mut McpCache, args: &Value, path: &Path| {
        let changed = unwrap_tool_result(&handle_changed_symbols(cache, args)?);
        let assist = unwrap_tool_result(&handle_production_assist(cache, args)?);
        let files = changed["changedFiles"]
            .as_array()
            .ok_or_else(|| mcp_error("index_snapshot_unavailable", "missing file list"))?;
        let mode = args["diffMode"].as_str().unwrap_or("head");
        let untracked = if mode == "head" {
            crate::collect_untracked_files(path)
        } else {
            vec![]
        };
        let mut all = files.clone();
        all.extend(untracked.iter().map(|f| json!({"path":f})));
        let owners = crate::map_files_to_owners(&all, path);
        let impact = crate::compute_workspace_impact(path, &owners, policy);
        Ok(crate::build_detect_changes_report(
            path,
            args["language"].as_str().unwrap(),
            scope,
            mode,
            args["compact"] == true,
            changed,
            assist,
            untracked,
            impact,
            owners,
        ))
    };
    let mut cache = McpCache::new();
    if staged(params) {
        run(&mut cache, params, build)
    } else {
        guard(params, || {
            build(
                &mut cache,
                params,
                Path::new(params["root"].as_str().unwrap()),
            )
        })
    }
}

impl McpCache {
    // 工作树和暂存视图分槽。暂存槽只留最近版本，切回先前内容也要重新核验根身份。
    pub(super) fn review_cache_key(
        &mut self,
        canonical: &Path,
        language: &str,
        strict: bool,
    ) -> CacheKey {
        let key = CacheKey {
            root: self.index_diff.as_ref().map_or_else(
                || canonical.to_string_lossy().into_owned(),
                |ctx| ctx.slot.clone(),
            ),
            language: language.into(),
            strict,
        };
        if self.index_diff.is_some()
            && self
                .entries
                .get(&key)
                .is_some_and(|e| Path::new(&e.root_canonical) != canonical)
        {
            self.entries.remove(&key);
            self.total_evictions += 1;
        }
        key
    }

    pub(super) fn review_git_root(&self, root: &Path) -> Option<PathBuf> {
        if self.index_diff.is_some() {
            Some(root.into())
        } else {
            find_git_root_upwards(root)
        }
    }
}

// HEAD/baseRef 是比较基线，图对应差异右侧的工作树。未提交首版沿用 index 基线。
pub(super) fn working_diff(
    repo: &Path,
    root: &Path,
    mode: &str,
    base: Option<&str>,
) -> Result<String, Value> {
    let relative = root
        .strip_prefix(repo)
        .map_err(|_| mcp_error("git_error", "outside Git worktree"))?;
    let rel = format!("--relative={}", relative.display());
    let mut args = vec![
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "--no-color",
        "--unified=0",
        "--src-prefix=a/",
        "--dst-prefix=b/",
    ];
    if let Some(base) = base {
        if base.starts_with('-') {
            return Err(mcp_error("git_error", "invalid baseRef"));
        }
        args.extend(["--merge-base", base]);
    } else if mode == "head"
        || (matches!(mode, "working-tree" | "working")
            && read(repo, &["rev-parse", "--verify", "HEAD"]).is_ok())
    {
        args.push("HEAD");
    }
    if !relative.as_os_str().is_empty() {
        args.push(&rel)
    }
    args.push("--");
    let out = raw_diff(repo, None, &args).map_err(|e| mcp_error("git_error", &e.to_string()))?;
    Ok(String::from_utf8_lossy(&out).into_owned())
}

pub(super) fn attach_owners(data: &mut Value, root: &Path) {
    if let Some(files) = data["changedFiles"].as_array() {
        let owners = crate::map_files_to_owners(files, root);
        data["fileOwners"] = Value::Array(owners);
    }
}

const PREVIEW_LIMITS: [(&str, usize); 4] = [
    ("changedFiles", 12),
    ("fileOwners", 12),
    ("changedSymbols", 16),
    ("unknownHunks", 8),
];
pub(super) fn large_preview(data: &Value) -> bool {
    PREVIEW_LIMITS
        .iter()
        .any(|(key, max)| data[*key].as_array().is_some_and(|rows| rows.len() > *max))
}
/// compact changed_symbols 行内 callCoverage 裁剪：移除空平台过滤与默认 platform 标签，
/// 并保持旧有零/false 字段折叠，确保 5 行分页仍低于 7KB 预算。
pub(super) fn compact_call_coverage(coverage: &mut Value) {
    if let Some(obj) = coverage.as_object_mut() {
        obj.retain(|k, v| {
            if k == "platformFilteredOut" && v["total"].as_u64().unwrap_or(0) == 0 {
                return false;
            }
            if k == "platform" && v.as_str() == Some("all") {
                return false;
            }
            !matches!(
                k.as_str(),
                "analysisComplete" | "incomingEdges" | "failedFileCount"
            ) && *v != false
                && *v != 0
        });
    }
}

// 默认 AI 路径只带定位、调用数与未映射块；完整原始证据仍可按需展开。
pub(super) fn brief(mut data: Value) -> Value {
    let mut result = json!({"staticOnly":true,"detail":"compact=false"});
    for key in [
        "analysisComplete",
        "changedSymbols",
        "changedFiles",
        "fileOwners",
        "summary",
        "diffMode",
        "sourceView",
        "unknownHunks",
        "possiblyTruncated",
        "cacheLayer",
        "freshness",
    ] {
        if !data[key].is_null() {
            result[key] = data[key].take()
        }
    }
    // 缩短默认预览，保留完整计数和显式补读参数。CLI 与展开模式保留明细。
    for (key, max) in PREVIEW_LIMITS {
        if let Some(rows) = result[key].as_array_mut() {
            if key == "changedSymbols" {
                rows.sort_by(|a, b| {
                    // 未知需要人工核对，预览中优先于已知低风险。
                    let priority = |v: &Value| match v["risk"].as_str() {
                        Some("LOW") => 0,
                        Some("UNKNOWN") | None => 1,
                        Some(level) => crate::severity_rank(level),
                    };
                    priority(b)
                        .cmp(&priority(a))
                        .then(a["id"].as_str().cmp(&b["id"].as_str()))
                });
                for row in &mut *rows {
                    if let Some(coverage) = row.get_mut("callCoverage") {
                        compact_call_coverage(coverage);
                    }
                }
            }
            if rows.len() > max {
                let available = rows.len();
                rows.truncate(max);
                result["preview"][key] = json!({"available":available,"shown":max});
                result["possiblyTruncated"] = json!(true);
                result["expandWith"] = json!({"compact":false,"limit":5000});
            }
        }
    }
    result
}

// 工作树会被编辑器改写。校验索引身份、HEAD 与可见文件元数据，漂移时拒绝混合回答。
// 这是乐观校验，不保证识别同尺寸、保留时间戳的原地重写。
fn stamp(root: &Path) -> io::Result<Vec<u8>> {
    let mut hash = Sha256::new();
    hash.update(read(root, &["ls-files", "-z", "--stage"])?);
    hash.update(read(root, &["rev-parse", "--verify", "--quiet", "HEAD"]).unwrap_or_default());
    let files = read(
        root,
        &[
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ],
    )?;
    hash.update(&files);
    for item in std::str::from_utf8(&files)
        .map_err(io::Error::other)?
        .split_terminator('\0')
    {
        match root.join(item).symlink_metadata() {
            Ok(m) => hash.update(format!("{:?}:{};", m.modified()?, m.len())),
            Err(e) if e.kind() == io::ErrorKind::NotFound => hash.update(b"deleted;"),
            Err(e) => return Err(e),
        }
    }
    Ok(hash.finalize().to_vec())
}

pub(super) fn guard(
    params: &Value,
    run: impl FnOnce() -> Result<Value, Value>,
) -> Result<Value, Value> {
    if staged(params)
        || params["mode"].as_str().is_some_and(|m| {
            !matches!(
                m,
                "changed_symbols" | "production_assist" | "native_review" | "full_review"
            )
        })
    {
        return run();
    }
    let Some(root) = params["root"].as_str() else {
        return run();
    };
    let path = validate_root_path(root)?;
    if find_git_root_upwards(&path).is_none() {
        return run();
    }
    let current = || stamp(&path).map_err(|e| mcp_error("worktree_unavailable", &e.to_string()));
    let before = current()?;
    let data = run()?;
    if before != current()? {
        return Err(mcp_error(
            "worktree_changed",
            "HEAD, index or files changed during review; retry",
        ));
    }
    Ok(data)
}

// 工作树 diff 可能隐式调用 clean/process。命令级禁用驱动，只比较原始内容。
// 暂存 diff 的 attributes 也从暂存副本读取，不能采用随后编辑的 .gitattributes。
fn raw_diff(repo: &Path, view: Option<&Path>, args: &[&str]) -> io::Result<Vec<u8>> {
    let mut cmd = git(repo);
    if let Some(view) = view {
        cmd.arg(format!("--work-tree={}", view.display()));
    } else {
        let names = git(repo)
            .args([
                "config",
                "--name-only",
                "--get-regexp",
                r"^filter\..*\.(clean|process)$",
            ])
            .output()?;
        if !matches!(names.status.code(), Some(0 | 1)) {
            return Err(io::Error::other("cannot check Git filters"));
        }
        for name in std::str::from_utf8(&names.stdout)
            .map_err(io::Error::other)?
            .lines()
        {
            let (driver, _) = name
                .rsplit_once('.')
                .ok_or_else(|| io::Error::other("invalid filter name"))?;
            cmd.arg("-c")
                .arg(format!("{name}="))
                .arg("-c")
                .arg(format!("{driver}.required=false"));
        }
    }
    let out = cmd.args(args).output()?;
    if !out.status.success() {
        return Err(io::Error::other(
            String::from_utf8_lossy(&out.stderr).into_owned(),
        ));
    }
    Ok(out.stdout)
}

#[test]
fn reject_worktree_drift_during_review() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    assert!(git(root)
        .args(["init", "-q"])
        .env_remove("GIT_INDEX_FILE")
        .status()
        .unwrap()
        .success());
    let path = root.join("entry.rs");
    std::fs::write(&path, "fn old() {}").unwrap();
    let err = guard(&json!({"root":root}), || {
        std::fs::write(path, "fn after_change() {}").unwrap();
        Ok(json!({}))
    })
    .unwrap_err();
    assert_eq!(err["error"], "worktree_changed");
}
