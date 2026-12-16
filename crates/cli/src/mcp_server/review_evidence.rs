//! 确认的入边、反向候选、向外缺口和图覆盖分别计量。候选不参与 fanIn。
use super::*;

// 文件节点只定位调用点，不把文件名当成已解析的调用函数。
pub(super) fn file_site(node: &Value, edge: &Value) -> Option<Value> {
    let file = crate::graph_projection::source_file_path(node)?;
    let e = &edge["properties"];
    let line = [&e["line"], &e["callLine"], &e["lineStart"]]
        .into_iter()
        .filter_map(Value::as_u64)
        .find(|l| *l > 0);
    Some(json!({"file":file,"line":line,"granularity":"file"}))
}

pub(super) fn report(raw: &Value) -> &Value {
    raw.get("analysis").unwrap_or(&raw["graph"]["analysis"])
}
pub(super) fn counts(
    gv: &GraphView,
    node: &Value,
    raw: &Value,
    meta: &Value,
    details: bool,
) -> Value {
    counts_page(gv, node, raw, meta, details, 0, 6)
}
pub(super) fn pending(
    cache: &mut McpCache,
    root: &Path,
    lang: &str,
    p: &Value,
) -> Result<Value, Value> {
    let (gv, raw, meta, _) = get_scoped_analysis(cache, root, lang, p)?;
    let id = p["name"]
        .as_str()
        .or_else(|| p["symbol"].as_str())
        .unwrap_or_default();
    let node = gv
        .nodes_by_id
        .get(id)
        .or_else(|| {
            // 仅接受唯一的完整限定名，短名、重载仍需精确 ID。
            let [n] = gv.symbols_by_name.get(&id.to_lowercase())?.as_slice() else {
                return None;
            };
            (id.contains('.') && node_display_name(n) == id).then_some(n)
        })
        .ok_or_else(|| {
            mcp_error(
                "symbol_not_found",
                "Use exact ID from search for caller pages",
            )
        })?;
    let page = p["page"].as_u64().unwrap_or(0) as usize;
    let size = p["pageSize"].as_u64().unwrap_or(6).clamp(1, 50) as usize;
    if p["unboundOnly"] == true {
        cursor::verify(p, "callers_unbound", &gv, &raw, &meta)?;
        return Ok(tool_result(&unbound::page(
            &gv,
            node,
            page,
            size,
            &raw,
            &meta,
            p["platform"].as_str(),
        )));
    }
    cursor::verify(p, "callers_pending", &gv, &raw, &meta)?;
    let coverage = call_evidence::counts_page_with_platform(
        &gv,
        node,
        &raw,
        &meta,
        true,
        page,
        size,
        p["platform"].as_str(),
    );
    Ok(tool_result(
        &json!({"staticOnly":true,"symbol":symbol_candidate_card(node),"freshness":meta["freshness"],"coverage":coverage}),
    ))
}
fn counts_page(
    gv: &GraphView,
    node: &Value,
    raw: &Value,
    meta: &Value,
    details: bool,
    page: usize,
    size: usize,
) -> Value {
    call_evidence::counts_page(gv, node, raw, meta, details, page, size)
}

pub(super) fn risk(callers: usize, e: &Value) -> &'static str {
    if callers > 10 {
        "HIGH"
    } else if callers > 3 || e["freshDeltaCaller"] == true {
        "MEDIUM"
    } else if e["uncertain"] == true {
        "UNKNOWN"
    } else {
        "LOW"
    }
}

pub(super) fn changed(v: &mut Value, gv: &GraphView, raw: &Value, meta: &Value, compact: bool) {
    let v_is_index = v["sourceView"]["kind"] == "index";
    if let Some(rows) = v["changedSymbols"].as_array_mut() {
        for row in rows {
            if row.get("change").is_none_or(Value::is_null) {
                row["change"] = impact_report::change_from_row(row);
            }
            if let Some(n) = row["id"].as_str().and_then(|id| gv.nodes_by_id.get(id)) {
                let mut e = counts(gv, n, raw, meta, !compact);
                // index 快照的候选不可引导至可能已漂移的工作树。
                if v_is_index {
                    for key in ["nextCall", "sourceCall", "unattributed"] {
                        e.as_object_mut().unwrap().remove(key);
                    }
                }
                row["risk"] = json!(risk(
                    row["callerCount"].as_u64().unwrap_or_default() as usize,
                    &e
                ));
                row["callCoverage"] = e;
            }
        }
    }
    v["analysisComplete"] = report(raw)["complete"].clone();
    let rows = v["changedSymbols"].as_array().unwrap();
    v["summary"]["riskLevel"] = json!(if rows.iter().any(|r| r["risk"] == "HIGH") {
        "HIGH"
    } else if rows.iter().any(|r| r["risk"] == "MEDIUM") {
        "MEDIUM"
    } else if rows.is_empty()
        || rows.iter().any(|r| r["risk"] == "UNKNOWN")
        || v["possiblyTruncated"] == true
        || v["summary"]["unknownHunkCount"].as_u64().unwrap_or(0) > 0
    {
        "UNKNOWN"
    } else {
        "LOW"
    });
}

// 只为紧凑输出折叠文件清单。保留总数和重新取得详情的办法。
pub(super) fn bound(v: &mut Value) {
    match v {
        Value::Object(map) => {
            let mut omitted = Vec::new();
            for (k, val) in map.iter_mut() {
                if matches!(
                    k.as_str(),
                    "discoveredFiles"
                        | "analyzedFiles"
                        | "failedFiles"
                        | "historicalFiles"
                        | "replacedFiles"
                        | "discardedFromBaseline"
                        | "reasons"
                        | "diagnostics"
                        | "possibleCallerIds"
                        | "unresolvedCalls"
                ) {
                    let limit = if matches!(
                        k.as_str(),
                        "failedFiles" | "analyzedFiles" | "historicalFiles" | "discoveredFiles"
                    ) {
                        3
                    } else {
                        8
                    };
                    if let Some(list) = val.as_array_mut().filter(|a| a.len() > limit) {
                        omitted.push((k.clone(), list.len()));
                        list.truncate(limit);
                    }
                }
                bound(val)
            }
            for (key, total) in omitted {
                map.insert(format!("{key}Total"), json!(total));
                map.insert("detailsTruncated".into(), json!(true));
                map.insert("expandWith".into(), json!({"compact":false}));
            }
        }
        Value::Array(rows) => rows.iter_mut().for_each(bound),
        _ => {}
    }
}

// 有缺口的工程在带 page 的紧凑模式也要保留方向、理由、身份和分页，避免重复根诊断。
pub(super) fn compact_impact(root: &str, lang: &str, mut inner: Value) -> Value {
    compact_strip_schedule(&mut inner);
    bound(&mut inner);
    tool_result(
        &json!({"schemaVersion":"facade.v1","tool":"codelattice_change_review","mode":"impact",
        "root":root,"language":lang,"compact":true,"staticOnly":true,
        "summary":{"mode":"impact","riskLevel":inner["risk"].as_str().unwrap_or("UNKNOWN").to_lowercase()},
        "result":inner,"nextActions":["Check pending caller sites and failed files. Use compact=false for details."]}),
    )
}
