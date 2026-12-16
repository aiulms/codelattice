//! 预览与分页分开。分页只裁剪返回集合，全局统计先在完整变更集上计算。
use super::*;
const SECTIONS: [&str; 4] = [
    "changedSymbols",
    "changedFiles",
    "fileOwners",
    "unknownHunks",
];
pub(super) fn requested(p: &Value) -> bool {
    p["page"].is_number() || p["pageSize"].is_number() || p["section"].is_string()
}
pub(super) fn args(p: &Value) -> Value {
    // 游标和续页复用同一份查询，去掉传输字段，保留显式边界和比较参数。
    let mut args = p.clone();
    if let Some(map) = args.as_object_mut() {
        for key in [
            "page",
            "pageSize",
            "cursor",
            "startCall",
            "nextCall",
            "sourceBoundaryDerived",
            "projectScopeSelection",
            "projectIdentity",
        ] {
            map.remove(key);
        }
    }
    args["mode"] = json!("changed_symbols");
    args["compact"] = json!(p["compact"] != false);
    args
}

pub(super) fn apply_limit(data: &mut Value, p: &Value) {
    if change_compare::wants_compare(p) {
        let limit = p["limit"].as_u64().unwrap_or(100).clamp(1, 5000) as usize;
        if let Some(rows) = data["changedSymbols"].as_array_mut() {
            if rows.len() > limit {
                rows.truncate(limit);
                data["truncated"] = json!(true);
            }
        }
    }
}

/// changed_symbols 基线对比覆盖上限披露字段；分页/预览输出也原样透传。
const COMPARISON_DISCLOSURE_KEYS: [&str; 5] = [
    "baselineComparisonsTruncated",
    "baselineComparisonLimit",
    "baselineComparisonsTotal",
    "baselineComparisonsCovered",
    "baselineComparisonCoverage",
];

fn copy_comparison_disclosure(out: &mut Value, data: &Value) {
    for key in COMPARISON_DISCLOSURE_KEYS {
        if !data[key].is_null() {
            out[key] = data[key].clone();
        }
    }
}
pub(super) fn preview(data: Value, p: &Value) -> Value {
    let token = data["cursor"].clone();
    let report = data.get("impactReport").cloned().unwrap_or(Value::Null);
    let mut out = review_view::brief(data.clone());
    copy_comparison_disclosure(&mut out, &data);
    if !report.is_null() {
        out["impactReport"] = report;
    }
    if out["preview"].is_object() {
        // 风险预览并非第零页，按文件顺序从头取全量。
        let mut start = args(p);
        start["page"] = json!(0);
        start["pageSize"] = json!(16);
        start["section"] = json!("changedSymbols");
        if token.is_string() {
            start["cursor"] = token;
        }
        out["startCall"] = start;
        out["detail"]=json!("Risk preview. Start from page 0; section=changedSymbols, changedFiles, fileOwners or unknownHunks.");
    }
    tool_result(&out)
}
pub(super) fn page(mut data: Value, p: &Value) -> Result<Value, Value> {
    let token = data["cursor"].clone();
    let impact_report = data.get("impactReport").cloned().unwrap_or(Value::Null);
    let key = p["section"].as_str().unwrap_or("changedSymbols");
    if !SECTIONS.contains(&key) {
        return Err(mcp_error(
            "invalid_parameter",
            "Use changedSymbols, changedFiles, fileOwners or unknownHunks",
        ));
    }
    let page = p["page"].as_u64().unwrap_or(0) as usize;
    let size = p["pageSize"]
        .as_u64()
        .or_else(|| p["limit"].as_u64())
        .unwrap_or(16)
        .clamp(1, 200) as usize;
    let start = page.saturating_mul(size);
    let mut totals = json!({});
    for section in SECTIONS {
        totals[section] = json!(data[section].as_array().map_or(0, Vec::len))
    }
    let mut rows = data[key]
        .take()
        .as_array_mut()
        .map(std::mem::take)
        .unwrap_or_default();
    let total = rows.len();
    let next = (start.saturating_add(size) < total).then(|| page + 1);
    let mut out = json!({"section":key,"page":page,"pageSize":size,"total":total,"nextPage":next,"truncated":next.is_some(),"totals":totals,"summary":data["summary"],"analysisComplete":data["analysisComplete"],"sourceView":data["sourceView"],"diffMode":data["diffMode"],"freshness":data["freshness"],"analysisLanguage":p["language"],"staticOnly":true,"possiblyTruncated":data["possiblyTruncated"],"detail":"section=changedFiles | fileOwners | unknownHunks | changedSymbols, page=0; compact=false for details"});
    copy_comparison_disclosure(&mut out, &data);
    if p["limit"].is_number() {
        out["limitPolicy"] = json!("pageSize overrides limit; totals cover the entire review")
    }
    if let Some(n) = next {
        let mut call = args(p);
        call["section"] = json!(key);
        call["page"] = json!(n);
        call["pageSize"] = json!(size);
        if token.is_string() {
            call["cursor"] = token;
        }
        out["nextCall"] = call;
    }
    if !impact_report.is_null() {
        out["impactReport"] = impact_report;
    }
    if start < total {
        rows.truncate(start.saturating_add(size));
        rows.drain(..start);
    } else {
        rows.clear()
    }
    if p["compact"] != false {
        for row in &mut rows {
            if let Some(coverage) = row.get_mut("callCoverage") {
                review_view::compact_call_coverage(coverage);
            }
        }
    }
    if matches!(key, "changedFiles" | "unknownHunks") {
        let owners: std::collections::HashMap<_, _> = data["fileOwners"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| Some((v["file"].as_str()?, v)))
            .collect();
        for row in &mut rows {
            if let Some(owner) = row["file"]
                .as_str()
                .or_else(|| row["path"].as_str())
                .and_then(|k| owners.get(k))
            {
                row["fileLanguage"] = owner["fileLanguage"].clone();
                row["ownerLanguage"] = owner["ownerLanguage"].clone();
            }
        }
    }
    out[key] = Value::Array(rows);
    Ok(tool_result(&out))
}
pub(super) fn ask(mut a: Value) -> Value {
    // 仅压缩已识别的调用者问题，保留可执行交接、待查证据和真实任务状态。
    a.as_object_mut().unwrap().retain(|k, v| {
        !v.is_null()
            && matches!(
                k.as_str(),
                "schemaVersion"
                    | "intent"
                    | "targetQuery"
                    | "effectiveRoot"
                    | "effectiveLanguage"
                    | "answerSummary"
                    | "confidence"
                    | "evidence"
                    | "missingEvidence"
                    | "recommendedNextCalls"
                    | "job"
                    | "jobWait"
                    | "analysisSemantics"
            )
    });
    if let Some(items) = a["evidence"].as_array_mut() {
        for row in items {
            if let Some(obj) = row.as_object_mut() {
                obj.retain(|k, _| {
                    !matches!(k.as_str(), "root" | "language" | "callees" | "staticOnly")
                });
            }
            if let Some(c) = row.get_mut("coverage").and_then(Value::as_object_mut) {
                c.remove("possibleCallerIds");
                if c.remove("sites").is_some()
                    && c.get("unresolvedCount")
                        .and_then(Value::as_u64)
                        .unwrap_or(0)
                        > 0
                {
                    c.insert("outgoingSitesTruncated".into(), json!(true));
                }
                if let Some(sites) = c.get_mut("pendingCallers").and_then(Value::as_array_mut) {
                    for site in sites {
                        site.as_object_mut().unwrap().remove("id");
                    }
                }
            }
        }
    }
    tool_result(&a)
}
