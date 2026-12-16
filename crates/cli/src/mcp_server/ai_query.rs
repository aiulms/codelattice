//! 默认六工具的短查询。异步契约、分析引擎和缓存仍由原门面管理。
use super::*;

pub(super) fn enabled() -> bool {
    current_toolset() == McpToolset::Ai
        && std::env::var("CODELATTICE_MCP_DAILY").as_deref() != Ok("0")
}

pub(super) fn describe(tools: &mut [Value]) {
    for tool in tools {
        if tool["name"] == "codelattice_symbol" {
            tool["description"]=json!("root 传项目绝对路径，单包启动目录可省。source 用 query 直查跨文件源码候选（含 .m/.inc，file+line 补读），search 用 query，context/callers/callees/call_chains 用 name 或 ID。evidence 查仓颉平台和绑定。analyzing 时原样传 resume 参数。compact=false 展开。");
            tool["inputSchema"]["properties"]["waitMs"] =
                json!({"type":"integer","minimum":0,"maximum":30000});
            // 未指定时短答，显式 compact 沿用旧客户端约定。
            tool["inputSchema"]["properties"]["compact"]
                .as_object_mut()
                .unwrap()
                .remove("default");
        }
    }
}

pub(super) fn brief(p: &Value) -> bool {
    enabled()
        && (p.get("compact").is_none() || p.get("waitMs").is_some())
        && p["compact"] != false
        && (p.get("includeSnippet").is_none()
            || (p["mode"] == "context" && p.get("compact").is_none()))
        && matches!(
            p["mode"].as_str().unwrap_or("search"),
            "search" | "context" | "callers" | "callees"
        )
        && [
            "responseProfile",
            "snippetContext",
            "depth",
            "direction",
            "page",
            "pageSize",
            "forceSync",
            "asyncOnMiss",
        ]
        .iter()
        .all(|k| p.get(k).is_none())
}

// 只认启动目录本身。显式错误路径交原校验，不向上搜索、不记忆上次请求。
fn startup_root() -> Option<String> {
    let cwd = std::env::current_dir().ok()?.canonicalize().ok()?;
    let home = PathBuf::from(std::env::var_os("HOME")?)
        .canonicalize()
        .ok()?;
    if cwd == home || cwd.parent().is_none() {
        return None;
    }
    let manifests = [
        "cjpm.toml",
        "Cargo.toml",
        "package.json",
        "pyproject.toml",
        "go.mod",
        "CMakeLists.txt",
    ];
    let mut present = manifests.iter().filter(|m| cwd.join(m).exists());
    let name = *present.next()?;
    if present.next().is_some() {
        return None;
    }
    let file = cwd.join(name);
    let meta = file.symlink_metadata().ok()?;
    if !meta.is_file() || meta.len() > 1024 * 1024 {
        return None;
    }
    match name {
        #[cfg(feature = "tree-sitter-cangjie")]
        "cjpm.toml" => {
            let m = gitnexus_cangjie::manifest::load_cjpm_manifest(&file).ok()?;
            let pkg = m.package?;
            let src = cwd.join(pkg.src_dir).canonicalize().ok()?;
            if m.workspace.is_some()
                || pkg.name?.trim().is_empty()
                || !src.is_dir()
                || !src.starts_with(&cwd)
            {
                return None;
            }
        }
        "Cargo.toml" => {
            if !gitnexus_project_model::manifest::is_standalone_package(&file)
                || !["src/lib.rs", "src/main.rs"].iter().any(|p| {
                    cwd.join(p).is_file()
                        && cwd
                            .join(p)
                            .canonicalize()
                            .is_ok_and(|f| f.starts_with(&cwd))
                })
            {
                return None;
            }
        }
        _ => return None,
    }
    Some(cwd.to_str()?.to_owned())
}

pub(super) fn status(tool: &str, p: &Value, result: Value) -> Value {
    if !enabled()
        || tool != "codelattice_symbol"
        || p["mode"] != "job_status"
        || p.get("compact").is_some()
        || p.get("responseProfile").is_some()
    {
        return result;
    }
    let v = unwrap_tool_result(&result);
    if !v["status"].is_string() {
        return result;
    }
    let mut out = json!({"jobId":v["jobId"],"status":v["status"],"root":v["root"],"language":v["language"],
        "progress":v["progress"],"error":v["error"],"analysisSemantics":v["analysisSemantics"],
        "next":"job_detail 或 compact=false 展开"});
    if let Some(summary) = v["summary"].as_object() {
        for k in [
            "facadeCacheReady",
            "snapshotSource",
            "file_count",
            "facadeCacheWarmError",
        ] {
            if let Some(val) = summary.get(k) {
                out["summary"][k] = val.clone()
            }
        }
    }
    tool_result(&out)
}

pub(super) fn dispatch(mut req: Value, cache: &Mutex<McpCache>) -> Option<Value> {
    let id = req["id"].clone();
    let tool = req["params"]["name"].as_str().unwrap_or("").to_owned();
    let p = &mut req["params"]["arguments"];
    let symbol = tool == "codelattice_symbol";
    let infer = enabled()
        && (symbol
            || matches!(
                tool.as_str(),
                "codelattice_project" | "codelattice_change_review"
            ))
        && p.get("root").is_none();
    if infer {
        if let Some(root) = startup_root() {
            p["root"] = json!(root)
        } else {
            return Some(make_response(
                &id,
                tool_error(
                    "missing_parameter",
                    "请传 root（项目绝对路径）。启动目录无法唯一确认单个项目。",
                ),
            ));
        }
    }
    let short = symbol && brief(p);
    let args = p.clone();
    let run = || match cache.lock() {
        Ok(mut c) => handle_request(&req, &mut c),
        Err(_) => Some(make_error_response(
            &id,
            -32000,
            "Internal MCP cache lock is poisoned",
        )),
    };
    let response = run()?;
    if !short {
        return Some(response);
    }
    let mut v = unwrap_tool_result(&response["result"]);
    if v["status"] != "analyzing" {
        return Some(response);
    }
    let Some(job) = v["jobId"].as_str() else {
        return Some(response);
    };
    // 每个 stdio 进程只保留少量等待线程，超出直接给续查参数。
    static WAITING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    struct Waiting;
    impl Drop for Waiting {
        fn drop(&mut self) {
            WAITING.fetch_sub(1, Ordering::Relaxed);
        }
    }
    let _slot = Waiting;
    let can_wait = WAITING.fetch_add(1, Ordering::Relaxed) < 4;
    let budget = Duration::from_millis(args["waitMs"].as_u64().unwrap_or(1200).min(30000));
    let start = Instant::now();
    // 只在 worker 中等。任务表锁不跨 sleep，不能拿缓存锁等预热。
    while can_wait && start.elapsed() < budget {
        if let Some(h) = crate::mcp_job::MCP_JOBS.get(job) {
            match h.status {
                JobStatus::Succeeded
                    if h.summary
                        .as_ref()
                        .is_some_and(|s| s["facadeCacheReady"] == true) =>
                {
                    return run()
                }
                JobStatus::Running | JobStatus::Queued => {}
                _ => {
                    return Some(make_response(
                        &id,
                        tool_result(
                            &json!({"jobId":job,"status":if h.status==JobStatus::Cancelled{"cancelled"}else{"failed"},"error":h.error,"next":"重发原查询或 job_detail"}),
                        ),
                    ))
                }
            }
        } else {
            break;
        }
        std::thread::sleep(Duration::from_millis(20).min(budget.saturating_sub(start.elapsed())));
    }
    // 无状态续查只回传原参数，永不凭进程局部 jobId 取另一个请求的内容。
    let mut resume = args;
    resume["waitMs"] = json!(30000);
    if let Some(root) = resume["root"]
        .as_str()
        .and_then(|s| std::fs::canonicalize(s).ok())
    {
        resume["root"] = json!(root)
    }
    let out = json!({"status":"analyzing","jobId":v["jobId"].take(),"resume":resume,"next":"同一工具直接传 resume，或 job_cancel + jobId"});
    Some(make_response(&id, tool_result(&out)))
}

fn card(n: &Value) -> Value {
    let mut out = symbol_candidate_card(n);
    out["endLine"] = n["properties"]
        .get("lineEnd")
        .unwrap_or(&n["properties"]["endLine"])
        .clone();
    out
}

fn excerpt(out: &mut Value, root: &Path, node: &Value, basis: &str) {
    if let Some(site) = source_windows::graph_site(root, node, 14) {
        out["source"] = site;
        out["sourceBasis"] = json!(format!("live {basis}, not runtime proof"));
    } else {
        out["sourceMissing"] = json!("无法核对当前声明。用 read 复查附近源码。");
        out["read"] = json!({"mode":"source","root":root,"file":node_source_path(node),"line":node_line_start(node)});
    }
}

pub(super) fn lookup(
    cache: &mut McpCache,
    root: &Path,
    lang: &str,
    p: &Value,
) -> Result<Value, Value> {
    let mode = p["mode"].as_str().unwrap_or("search");
    let q = if mode == "search" {
        p.get("query").or_else(|| p.get("name"))
    } else {
        p.get("name")
            .or_else(|| p.get("symbol"))
            .or_else(|| p.get("query"))
    }
    .and_then(Value::as_str)
    .map(str::trim)
    .filter(|s| !s.is_empty())
    .ok_or_else(|| mcp_error("missing_parameter", "传 query 搜索或 name 查具体符号"))?;
    // 显式日常配置的关系查询已有影响评估契约。复用它的风险、扇入扇出和分页证据。
    if daily::enabled()
        && matches!(mode, "callers" | "callees")
        && p.get("kind").is_none()
        && p.get("limit").is_none()
    {
        let mut answer = unwrap_tool_result(&daily::overview(cache, p)?);
        answer["root"] = json!(root);
        answer["language"] = json!(lang);
        return Ok(tool_result(&answer));
    }
    let mut out = json!({"root":root,"language":lang,"staticOnly":true});
    if mode == "search" {
        let boundary = ProjectSourceBoundary::from_params(p);
        let mut args = p.clone();
        args["query"] = json!(q);
        args["pageSize"] = json!(p["limit"].as_u64().unwrap_or(5).min(5));
        let mut inner = unwrap_tool_result(&handle_symbol_search_with_boundary(
            cache, &args, &boundary,
        )?);
        let complete = &inner["resultContract"]["completeness"];
        out["analysisStatus"] = complete["analysisStatus"].clone();
        out["freshness"] = inner["freshness"].clone();
        out["truncated"] = json!(
            complete["resultTruncatedByLimit"] == true
                || inner["matches"].as_array().is_some_and(|m| m.len() > 5)
        );
        if let Some(a) = inner["matches"].as_array_mut() {
            a.truncate(5)
        }
        out.as_object_mut()
            .unwrap()
            .extend(page(&inner).as_object().unwrap().clone());
        next_page(&args, &mut out);
        out["matches"] = inner["matches"].take();
        out["suggestions"] = inner["suggestions"].take();
        out["next"] = if out["matches"].as_array().is_some_and(|m| !m.is_empty()) {
            json!("context 传精确 ID。compact=false 展开。")
        } else {
            json!("当前范围没有匹配。核对 root 或缩短 query，完整标识符可用 source 查源码。")
        };
        return Ok(tool_result(&out));
    }
    let (gv, raw, meta, _) = get_scoped_analysis(cache, root, lang, p)?;
    out["freshness"] = meta["freshness"].clone();
    let report = raw.get("analysis").unwrap_or(&raw["graph"]["analysis"]);
    out["analysisComplete"] = report["complete"].clone();
    // 按完整名称索引检查所有同名项，不能把前六个模糊匹配中的唯一项当作唯一实现。
    let name = q.trim_end_matches("()");
    let mut named: Vec<_> = gv
        .symbols_by_name
        .get(&name.to_lowercase())
        .into_iter()
        .flatten()
        .filter(|n| {
            node_display_name(n) == name
                && p["kind"]
                    .as_str()
                    .is_none_or(|k| node_symbol_kind(n).eq_ignore_ascii_case(k))
        })
        .map(|n| n.as_ref())
        .collect();
    named.sort_by_key(|n| n["id"].as_str());
    let found = if !named.is_empty() && !gv.nodes_by_id.contains_key(q) {
        out["candidateCount"] = json!(named.len());
        named.into_iter().take(6).cloned().collect()
    } else if q.starts_with("sym:") && !gv.nodes_by_id.contains_key(q) {
        vec![]
    } else {
        gv.find_symbols(q, p["kind"].as_str(), 6)
    };
    let exact = |n: &&Value| node_display_name(n) == q.trim_end_matches("()") || n["id"] == q;
    let matches: Vec<_> = found.iter().filter(exact).collect();
    // 子串或同名不能代替唯一声明。
    if matches.len() != 1 {
        out["candidates"] = json!(found.iter().take(5).map(card).collect::<Vec<_>>());
        out["truncated"] = json!(found.len() > 5);
        out["next"] = json!("未确认目标。核对 root，换短词 search 或完整标识符 source。");
        if !found.is_empty() {
            out["next"] = json!("核对候选，用对应 select 参数查精确声明。");
            for (i, n) in found.iter().take(5).enumerate() {
                out["candidates"][i]["select"] =
                    json!({"mode":"context","root":root,"language":lang,"name":n["id"]});
            }
            // 只展示单个短名候选自身的声明，不把它当作已选定的调用目标。
            if mode == "context"
                && p["includeSnippet"] != false
                && found.len() == 1
                && node_symbol_kind(&found[0]) == "method"
                && node_display_name(&found[0]).rsplit('.').next() == Some(name)
            {
                excerpt(&mut out, root, &found[0], "candidate");
            }
        }
        return Ok(tool_result(&out));
    }
    let node = matches[0];
    let id = node["id"].as_str().unwrap_or("");
    out["symbol"] = card(node);
    out.as_object_mut().unwrap().remove("candidateCount");
    if mode == "context" && p["includeSnippet"] != false {
        excerpt(&mut out, root, node, "exact declaration");
    }
    out["coverage"] = daily::evidence(&gv, node, &raw, &meta);
    let mut truncated = out["coverage"]["unresolvedCount"]
        .as_u64()
        .unwrap_or_default()
        > 8;
    for (k, edges, key) in [
        ("callers", &gv.incoming, "source"),
        ("callees", &gv.outgoing, "target"),
    ] {
        let mut list = Vec::new();
        for edge in edges
            .get(id)
            .into_iter()
            .flatten()
            .filter(|e| e["type"] == "CALLS")
        {
            if list.len() >= p["limit"].as_u64().unwrap_or(4).min(5) as usize {
                truncated = true;
                break;
            }
            if let Some(n) = edge[key].as_str().and_then(|s| gv.nodes_by_id.get(s)) {
                let mut item = card(n);
                if k == "callers" {
                    if let Some(site) = review_evidence::file_site(n, edge) {
                        item.as_object_mut()
                            .unwrap()
                            .extend(site.as_object().unwrap().clone());
                    }
                }
                for field in ["confidence", "reason", "line", "callLine"] {
                    if let Some(v) = edge["properties"].get(field) {
                        item[if field == "line" { "callLine" } else { field }] = v.clone()
                    }
                }
                if mode == "context"
                    && p["includeSnippet"] != false
                    && list.is_empty()
                    && node_source_path(n) != node_source_path(node)
                {
                    item["source"] = json!(source_windows::graph_site(root, n, 6));
                }
                list.push(item);
            } else {
                truncated = true
            }
        }
        out[k] = json!(list);
    }
    // 限制反向候选和未解析站点扇出，准确数量及详情仍由展开模式提供。
    if let Some(ids) = out["coverage"]["possibleCallerIds"].as_array_mut() {
        truncated |= ids.len() > 5;
        ids.truncate(5);
    }
    if let Some(sites) = out["coverage"]["sites"].as_array_mut() {
        truncated |= sites.len() > 4;
        sites.truncate(4);
        for site in sites {
            if let Some(items) = site["candidates"].as_array_mut() {
                truncated |= items.len() > 3;
                items.truncate(3);
            }
        }
    }
    out["truncated"] = json!(truncated);
    if truncated {
        out["next"] = json!("compact=false 展开关系与缺口。")
    }
    Ok(tool_result(&out))
}

// 限定完整问句与单个标识符，避免把两项比较、否定句或自然语言尾词当目标。
pub(super) fn caller_target(question: &str) -> Option<&str> {
    let q = question
        .trim()
        .trim_end_matches(['?', '？', '。', '.'])
        .trim();
    let lower = q.to_ascii_lowercase();
    for (prefix, suffix) in [
        ("who calls ", ""),
        ("where is ", " called"),
        ("哪些代码调用了", ""),
        ("哪些代码调用", ""),
        ("谁调用了", ""),
        ("谁调用", ""),
    ] {
        if lower.starts_with(prefix)
            && lower.ends_with(suffix)
            && q.len() > prefix.len() + suffix.len()
        {
            let name = q[prefix.len()..q.len() - suffix.len()]
                .trim()
                .trim_matches('`')
                .trim_end_matches("()");
            if name.split("::").flat_map(|s| s.split('.')).all(|s| {
                s.starts_with(|c: char| c.is_alphabetic() || c == '_' || c == '$')
                    && s.chars()
                        .all(|c| c.is_alphanumeric() || c == '_' || c == '$')
            }) {
                return Some(name);
            }
        }
    }
    None
}

// 延续同一选择范围，避免第二页因默认页长不同而跳过条目。
pub(super) fn next_page(args: &Value, out: &mut Value) {
    if let Some(page) = out["nextPage"].as_u64() {
        // 只回传公开的查询参数。派生边界随根重新计算，不能把内部范围说明当输入。
        let mut next = json!({"mode":"search","root":args["root"],"language":args["language"],
            "query":args["query"],"compact":true,"page":page,"pageSize":out["pageSize"]});
        if args["kind"].is_string() {
            next["kind"] = args["kind"].clone();
        }
        out["nextCall"] = next;
    }
}
pub(super) fn page(inner: &Value) -> Value {
    json!({"page":inner["page"],"pageSize":inner["pageSize"],"total":inner["total"],"nextPage":inner["nextPage"],"truncated":inner["truncated"]})
}

pub(super) fn compact_page(root: &str, language: &str, mut inner: Value) -> Value {
    compact_strip_schedule(&mut inner);
    review_evidence::bound(&mut inner);
    tool_result(
        &json!({"schemaVersion":"facade.v1","tool":"codelattice_symbol","mode":"search","language":language,"root":root,"compact":true,"summary":page(&inner),"result":inner,"nextActions":if inner["nextPage"].is_number(){json!(["Continue with result.nextCall or select an exact ID."])}else{json!([])}}),
    )
}

pub(super) fn execute_callers(
    cache: &mut McpCache,
    args: &Value,
    job: &mut Value,
    gaps: &mut Vec<Value>,
    evidence: &mut Vec<Value>,
) {
    match handle_symbol(cache, args) {
        Ok(v) => {
            let result = unwrap_tool_result(&v);
            if result["status"] == "analyzing" {
                *job = result;
            } else if result["error"].is_string() {
                gaps.push(result);
            } else {
                evidence.push(result);
            }
        }
        Err(_) => gaps.push(json!({"kind":"callers_unavailable"})),
    }
}
