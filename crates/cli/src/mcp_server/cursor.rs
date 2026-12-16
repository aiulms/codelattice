//! 分页 cursor：绑定 sourceFingerprint、查询参数、平台与证据 schema 版本。
//!
//! 旧客户端不传 cursor 时保持原行为；新客户端把 nextCall 原样传回时，若源文件/
//! 参数/平台/schema 已变化，拒绝混用旧页并返回 restartCall。
use super::*;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub(super) const CURSOR_SCHEMA: &str = "codelattice.cursor.v1";

fn canonical(value: &Value, out: &mut String) {
    match value {
        Value::Object(map) => {
            out.push('{');
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            for (i, key) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(key).unwrap_or_default());
                out.push(':');
                canonical(&map[key], out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                canonical(item, out);
            }
            out.push(']');
        }
        other => out.push_str(&serde_json::to_string(other).unwrap_or_default()),
    }
}

pub(super) fn snapshot_token(gv: &GraphView, raw: &Value, meta: &Value) -> String {
    let fp = call_evidence::snapshot_fingerprint(raw, meta).unwrap_or_else(|| "unknown".into());
    let freshness = meta["freshness"].as_str().unwrap_or("unknown");
    // fresh_snapshot 是当前文件的全量新快照；重建原因不构成跨页身份，
    // 否则重建首响应生成的 cursor 会被下一次 fresh hit 判成 stale。
    let stale_reason = if freshness == "fresh_snapshot" {
        ""
    } else {
        meta["staleReason"].as_str().unwrap_or("")
    };
    format!(
        "{}:{}:{}:{}:{}",
        call_evidence::SCHEMA_VERSION,
        gv.language,
        fp,
        freshness,
        stale_reason
    )
}

pub(super) fn diff_fingerprint(diff: &str) -> String {
    format!("{:x}", Sha256::digest(diff.as_bytes()))
}

pub(super) fn review_meta(
    cache: &McpCache,
    params: &Value,
    root: &Path,
    gv: &GraphView,
    meta: &Value,
    data: &Value,
) -> Value {
    // 直接使用本次映射 hunk 的差异，避免二次读取 Git 时暂存区已发生变化。
    let mut snapshot = meta.clone();
    snapshot["diffFingerprint"] = data["diffFingerprint"].clone();
    if change_compare::wants_compare(params) {
        snapshot["comparisonSnapshot"] = change_compare::comparison_snapshot(
            cache,
            params,
            root,
            gv,
            data,
            meta["sourceFingerprint"].as_str().unwrap_or(""),
        );
    }
    snapshot
}

fn cursor_payload(kind: &str, params: &Value, gv: &GraphView, raw: &Value, meta: &Value) -> String {
    let normalized = (kind == "changed_symbols").then(|| review_pages::args(params));
    let params = normalized.as_ref().unwrap_or(params);
    let mut filtered = serde_json::Map::new();
    if let Some(obj) = params.as_object() {
        for (k, v) in obj {
            // 分页/显示传输字段不构成跨页身份；其余查询参数全部绑定。
            if matches!(
                k.as_str(),
                "cursor"
                    | "nextCall"
                    | "startCall"
                    | "page"
                    | "pageSize"
                    | "compact"
                    | "responseProfile"
                    | "includeSnippet"
                    | "snippetContext"
                    | "limit"
                    | "forceSync"
                    | "asyncOnMiss"
                    | "waitMs"
                    | "mode"
                    | "root"
                    // 由服务端从 root/language 派生的路由/项目边界元数据，不是
                    // 客户端查询参数；nextCall 最小调用与回传后的 effective_params
                    // 不应因此被判为 stale。
                    | "sourceBoundaryExcludedPrefixes"
                    | "sourceBoundaryDerived"
                    | "projectScopeSelection"
                    | "projectIdentity"
            ) || v.is_null()
            {
                continue;
            }
            filtered.insert(k.clone(), v.clone());
        }
    }
    if kind == "changed_symbols" {
        filtered.insert("diffFingerprint".into(), meta["diffFingerprint"].clone());
        filtered.insert(
            "comparisonSnapshot".into(),
            meta["comparisonSnapshot"].clone(),
        );
        // 变更列表按图的有效范围绑定。unbound 快路径使用独立的 boundaryScope，
        // 其原始图未裁剪，不能以图上的范围替代查询边界。
        let boundary = gv
            .source_boundary
            .as_ref()
            .map(|b| b.excluded_prefixes.as_slice())
            .unwrap_or_default();
        filtered.insert("sourceBoundaryExcludedPrefixes".into(), json!(boundary));
        filtered
            .entry("section")
            .or_insert_with(|| json!("changedSymbols"));
    }
    let mut text = String::new();
    text.push_str(CURSOR_SCHEMA);
    text.push('|');
    text.push_str(kind);
    text.push('|');
    text.push_str(&snapshot_token(gv, raw, meta));
    text.push('|');
    text.push_str(params["platform"].as_str().unwrap_or("all"));
    text.push('|');
    canonical(&Value::Object(filtered), &mut text);
    text
}

pub(super) fn mint(
    kind: &str,
    params: &Value,
    gv: &GraphView,
    raw: &Value,
    meta: &Value,
) -> String {
    let digest = Sha256::digest(cursor_payload(kind, params, gv, raw, meta).as_bytes());
    let hex: String = digest.iter().take(12).map(|b| format!("{b:02x}")).collect();
    format!("v1:{hex}")
}

pub(super) fn attach_cursor(
    args: &mut Value,
    kind: &str,
    gv: &GraphView,
    raw: &Value,
    meta: &Value,
) {
    let token = mint(kind, args, gv, raw, meta);
    if let Some(obj) = args.as_object_mut() {
        obj.insert("cursor".into(), json!(token));
    }
}

pub(super) fn verify(
    params: &Value,
    kind: &str,
    gv: &GraphView,
    raw: &Value,
    meta: &Value,
) -> Result<(), Value> {
    let Some(cursor) = params["cursor"].as_str().filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    let expected = mint(kind, params, gv, raw, meta);
    if cursor == expected {
        return Ok(());
    }
    let mut restart = params.clone();
    if let Some(obj) = restart.as_object_mut() {
        obj.remove("cursor");
        obj.insert("page".into(), json!(0));
    }
    Err(json!({
        "error": "stale_cursor",
        "message": "Cursor no longer matches sourceFingerprint, query parameters, platform, or evidence schema. Restart from page 0.",
        "reason": "fingerprint_params_platform_or_schema_changed",
        "staleCursor": true,
        "restartCall": restart,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn gv(root: &str) -> GraphView {
        GraphView::build(&json!({
            "language": "cangjie",
            "root": root,
            "graph": {"nodes": [], "edges": []},
            "analysis": {"complete": true, "failedFiles": [], "reasons": []},
        }))
    }

    fn meta(fp: &str) -> Value {
        json!({"freshness":"fresh_snapshot","schedule":{"fingerprint":{"fingerprint": fp}}})
    }

    #[test]
    fn binds_fingerprint_query_platform_schema_but_not_display_params() {
        let gv = gv("/tmp/project");
        let raw = json!({"language":"cangjie"});
        let m = meta("fp1");
        let params = json!({"diffMode":"staged","compact":true,"limit":16});
        let token = mint("changed_symbols", &params, &gv, &raw, &m);
        let incoming = json!({
            "diffMode":"staged", "section":"changedSymbols", "page":1, "pageSize":16,
            "cursor": token, "compact": false
        });
        assert!(verify(&incoming, "changed_symbols", &gv, &raw, &m).is_ok());
        // 源指纹变化 -> stale
        assert!(verify(&incoming, "changed_symbols", &gv, &raw, &meta("fp2")).is_err());
        // 查询参数变化 -> stale
        let mut changed = incoming.clone();
        changed["diffMode"] = json!("working-tree");
        assert!(verify(&changed, "changed_symbols", &gv, &raw, &m).is_err());
        // 平台变化 -> stale
        let mut platform = incoming.clone();
        platform["platform"] = json!("Linux");
        assert!(verify(&platform, "changed_symbols", &gv, &raw, &m).is_err());
        // schema 版本变化 -> stale
        let other_schema = format!("{token}-other");
        let mut schema_changed = incoming.clone();
        schema_changed["cursor"] = json!(other_schema);
        assert!(verify(&schema_changed, "changed_symbols", &gv, &raw, &m).is_err());
        // 服务端派生的项目边界元数据不影响最小 nextCall 的回传校验。
        let mut derived = incoming.clone();
        derived["sourceBoundaryExcludedPrefixes"] = json!(["artifacts"]);
        derived["projectScopeSelection"] = json!({"kind":"project-source-boundary"});
        derived["projectIdentity"] = json!({"name":"demo","relativePath":"."});
        assert!(verify(&derived, "changed_symbols", &gv, &raw, &m).is_ok());
    }
}
