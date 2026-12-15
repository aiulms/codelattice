//! 按需读取源码。词法位置只作候选，不产生调用边或绑定结论。
mod guards;
use super::*;
use std::io::Read;

const FILE_CAP: u64 = 6 * 1024 * 1024;
const TOTAL_CAP: u64 = 32 * 1024 * 1024;

fn read(root: &Path, rel: &Path, left: &mut u64) -> Option<String> {
    let path = root.join(rel);
    let real = path.canonicalize().ok()?;
    if real != path || !real.starts_with(root) {
        return None;
    }
    let m = real.symlink_metadata().ok()?;
    if !m.is_file() || m.len() > FILE_CAP || m.len() > *left {
        return None;
    }
    let mut text = String::new();
    *left -= m.len();
    std::fs::File::open(real)
        .ok()?
        .take(m.len() + 1)
        .read_to_string(&mut text)
        .ok()?;
    (text.len() as u64 == m.len()).then_some(text)
}

// 屏蔽普通注释及字面量，保留字节偏移。宏、条件编译与特殊字符串仍属未知。
fn mask(s: &str) -> String {
    let mut b = s.as_bytes().to_vec();
    let mut i = 0;
    while i < b.len() {
        let start = i;
        match b[i] {
            b'/' if b.get(i + 1) == Some(&b'/') => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1
                }
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i < b.len() && !b[i..].starts_with(b"*/") {
                    i += 1
                }
                i = (i + 2).min(b.len())
            }
            quote @ (b'"' | b'\'') => {
                i += 1;
                while i < b.len() {
                    let c = b[i];
                    i += 1;
                    if c == quote {
                        break;
                    }
                    if c == b'\\' {
                        i = (i + 1).min(b.len())
                    }
                }
            }
            _ => {
                i += 1;
                continue;
            }
        }
        for c in &mut b[start..i] {
            if *c != b'\n' {
                *c = b' '
            }
        }
    }
    String::from_utf8(b).unwrap_or_default()
}

fn word(c: char) -> bool {
    c == '_' || c.is_alphanumeric()
}

fn range(code: &[&str], line: usize, q: &str) -> (bool, usize, usize) {
    let s = code[line].trim();
    let prefix = s.split_once(q).map(|p| p.0.trim()).unwrap_or("");
    // 跨行条件中的调用也可能紧跟左花括号。行首标识符必须另有返回类型线索。
    let type_prefix = |s: &str| {
        !s.is_empty()
            && s.chars().next().is_some_and(char::is_alphabetic)
            && !s.starts_with("return")
            && s.chars()
                .all(|c| word(c) || c.is_whitespace() || matches!(c, '*' | '<' | '>' | ','))
    };
    let previous = line.checked_sub(1).map(|n| code[n].trim()).unwrap_or("");
    let suffix = s.split_once(q).map(|p| p.1.trim_start()).unwrap_or("");
    let decl =
        (s.starts_with(['+', '-']) && prefix.contains(')') && suffix.starts_with([':', '{']))
            || (suffix.starts_with('(')
                && (prefix.ends_with("func")
                    || prefix.ends_with("fn")
                    || type_prefix(prefix)
                    || (prefix.is_empty() && type_prefix(previous))));
    if decl {
        let mut depth = 0;
        let mut opened = false;
        for (n, part) in code.iter().enumerate().skip(line).take(1600) {
            if !opened && (n > line + 12 || (n > line && part.contains("func "))) {
                break;
            }
            for c in part.bytes() {
                match c {
                    b'{' => {
                        opened = true;
                        depth += 1
                    }
                    b'}' if !opened => return (false, line.saturating_sub(1), n),
                    b'}' => {
                        depth -= 1;
                        if depth == 0 {
                            return (true, line, n);
                        }
                    }
                    b';' if !opened => return (false, line.saturating_sub(1), n),
                    _ => {}
                }
            }
        }
    }
    (
        false,
        line.saturating_sub(3),
        (line + 4).min(code.len() - 1),
    )
}

// 在整段选取决策和返回位置，首尾都留证据。缺口给出未展示行号，不把节选解释为完整控制流。
fn window(
    lines: &[&str],
    code: &[&str],
    lo: usize,
    hi: usize,
    anchor: usize,
    count: usize,
) -> Value {
    let chosen = guards::choose(code, lo, hi, anchor, count);
    let mut omitted = vec![];
    let mut next = lo;
    let mut rows = vec![];
    let mut clipped = vec![];
    for i in chosen {
        if next < i {
            omitted.push([next + 1, i])
        }
        let s = lines[i].trim();
        let end = s.floor_char_boundary(150.min(s.len()));
        if end < s.len() {
            clipped.push(i + 1)
        }
        rows.push(json!([i + 1, &s[..end]]));
        next = i + 1;
    }
    json!({"range":[lo+1,hi+1],"lines":rows,"omitted":omitted,"clipped":clipped})
}

pub(super) fn graph_site(root: &Path, node: &Value, budget: usize) -> Option<Value> {
    let rel = node_source_path(node);
    let mut left = FILE_CAP;
    let text = read(root, Path::new(&rel), &mut left)?;
    let lines: Vec<_> = text.lines().collect();
    let start = (node_line_start(node) as usize).checked_sub(1)?;
    let end = (node["properties"]
        .get("lineEnd")
        .unwrap_or(&node["properties"]["endLine"])
        .as_u64()? as usize)
        .checked_sub(1)?;
    if start > end || end >= lines.len() {
        return None;
    }
    let masked = mask(&text);
    let code: Vec<_> = masked.lines().collect();
    // 仓颉方法的限定名含所属类型。用当前文件的声明事实核验，不在注释或调用点找名字。
    if rel.ends_with(".cj") {
        #[cfg(feature = "tree-sitter-cangjie")]
        {
            let prop = &node["properties"];
            let symbols = gitnexus_cangjie::extractors::extract_cangjie_symbols(&text).ok()?;
            let mut matching = symbols.iter().filter(|sym| {
                sym.start_line == start + 1
                    && sym.end_line == end + 1
                    && sym.name == prop["name"]
                    && sym.owner_name.as_deref() == prop["ownerName"].as_str()
                    && sym.arity.map(|n| n as u64) == prop["arity"].as_u64()
                    && format!("{:?}", sym.kind) == prop["kind"]
            });
            matching.next()?;
            if matching.next().is_some() {
                return None;
            }
        }
        #[cfg(not(feature = "tree-sitter-cangjie"))]
        return None;
    } else if !code[start..=end.min(start + 3)].iter().any(|s| {
        s.split(|c: char| !word(c))
            .any(|w| w == node_display_name(node))
    }) {
        return None;
    }
    let mut result = window(&lines, &code, start, end, start, budget);
    follow(root, Path::new(&rel), &mut result);
    result["file"] = json!(rel);
    result["id"] = node["id"].clone();
    Some(result)
}

fn follow(root: &Path, path: &Path, row: &mut Value) {
    if let Some(span) = row["omitted"].as_array().and_then(|a| {
        a.iter().max_by_key(|r| {
            r[1].as_u64()
                .unwrap_or(0)
                .saturating_sub(r[0].as_u64().unwrap_or(0))
        })
    }) {
        let start = span[0].as_u64().unwrap_or(1);
        let end = span[1].as_u64().unwrap_or(start);
        row["read"] = json!({"mode":"source","root":root,"file":path,"line":(start+end)/2});
    }
}

fn files(root: &Path, scope: &ProjectSourceBoundary) -> (Vec<PathBuf>, usize) {
    let mut files = vec![];
    let mut skipped = 0;
    let mut dirs = vec![PathBuf::new()];
    let mut visited = 0;
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = std::fs::read_dir(root.join(&dir)) else {
            skipped += 1;
            continue;
        };
        for entry in entries {
            visited += 1;
            if visited > 8192 {
                return (files, skipped + 1);
            }
            let Ok(e) = entry else {
                skipped += 1;
                continue;
            };
            let rel = dir.join(e.file_name());
            let name = e.file_name();
            if name.to_string_lossy().starts_with('.')
                || scope.excludes_path(&rel.to_string_lossy())
            {
                continue;
            }
            let Ok(kind) = e.file_type() else {
                skipped += 1;
                continue;
            };
            if kind.is_symlink() {
                skipped += 1;
                continue;
            }
            if kind.is_dir() {
                if matches!(
                    name.to_str(),
                    Some("target" | "build" | "node_modules" | "out" | "vendor" | "dist")
                ) {
                    continue;
                }
                if ["cjpm.toml", "Cargo.toml", "package.json"]
                    .iter()
                    .any(|m| e.path().join(m).exists())
                {
                    skipped += 1;
                    continue;
                }
                dirs.push(rel)
            } else if kind.is_file()
                && matches!(
                    rel.extension().and_then(|e| e.to_str()),
                    Some("cj" | "m" | "mm" | "inc" | "h" | "c" | "cc" | "cpp" | "rs")
                )
            {
                files.push(rel);
            }
        }
    }
    files.sort();
    (files, skipped)
}

pub(super) fn query(root: &Path, p: &Value) -> Result<Value, Value> {
    let q = p["query"]
        .as_str()
        .or_else(|| p["name"].as_str())
        .unwrap_or("")
        .trim()
        .trim_end_matches(':');
    let direct = q.is_empty() && p["line"].is_number() && p["file"].is_string();
    if !direct && (q.len() < 2 || q.len() > 200 || !q.chars().all(word)) {
        return Err(mcp_error(
            "invalid_query",
            "传完整标识符 query，或同时传相对 file 和 line",
        ));
    }
    if p.get("line").is_some() && (!p["file"].is_string() || p["line"].as_u64().unwrap_or(0) == 0) {
        return Err(mcp_error(
            "invalid_line",
            "line 需与 file 一起使用，从 1 开始",
        ));
    }
    let scope = ProjectSourceBoundary::from_params(p);
    let (mut paths, mut skipped) = files(root, &scope);
    if let Some(file) = p["file"].as_str() {
        paths.retain(|path| path == Path::new(file));
        if paths.is_empty() {
            return Err(mcp_error(
                "outside_source_scope",
                "file 需项目内相对源码路径",
            ));
        }
    }
    let mut left = TOTAL_CAP;
    let mut hits = vec![];
    let mut count = 0;
    let mut scanned = 0;
    let mut expanded = 0;
    let mut partial = false;
    for path in paths {
        let Some(text) = read(root, &path, &mut left) else {
            skipped += 1;
            continue;
        };
        scanned += 1;
        if !text.contains(q) {
            continue;
        }
        let masked = mask(&text);
        let lines: Vec<_> = text.lines().collect();
        let code: Vec<_> = masked.lines().collect();
        if let Some(n) = p["line"].as_u64() {
            let anchor = n as usize - 1;
            if anchor >= lines.len() {
                return Err(mcp_error("invalid_line", "行号超出文件范围"));
            }
            if !direct && !masked.split(|c: char| !word(c)).any(|s| s == q) {
                continue;
            }
            let lo = anchor.saturating_sub(6);
            let hi = (anchor + 7).min(lines.len() - 1);
            let mut row = window(&lines, &code, lo, hi, anchor, 18);
            row["file"] = json!(path);
            row["line"] = json!(n);
            row["kind"] = json!("requested_window");
            return Ok(tool_result(
                &json!({"root":root,"basis":"lexical_only","runtimeVerified":false,"sites":[row],
                "truncated":lo>0||hi+1<lines.len(),"fileLines":lines.len(),"scope":"requested lines only"}),
            ));
        }
        let mut last_mention = None;
        for (line, s) in code.iter().enumerate() {
            if !s.split(|c: char| !word(c)).any(|w| w == q) {
                continue;
            }
            count += 1;
            if count > 256 {
                partial = true;
                break;
            }
            let (body, lo, hi) = range(&code, line, q);
            let guard = guards::group(&code, line, code.len() - 1);
            let decision = guard.as_ref().is_some_and(|g| g.key == Some(q));
            let rank = if body {
                0
            } else if decision || s.contains("func ") {
                1
            } else if guard.is_some() {
                2
            } else {
                3
            };
            // 合并普通邻近文本的展示位置，条件头和声明不受已采样邻域影响。
            if rank == 3 && last_mention.is_some_and(|i| line <= i + 4) {
                partial = true;
                continue;
            }
            if rank == 3 {
                last_mention = Some(line)
            }
            if hits.len() >= 6 && hits.last().is_some_and(|(r, _)| *r <= rank) {
                continue;
            }
            let mut row = if body {
                window(&lines, &code, lo, hi, line, 30)
            } else if let Some(g) = guard {
                let end = *g.lines.last().unwrap_or(&line);
                window(&lines, &code, line, end, line, end - line + 1)
            } else {
                window(&lines, &code, lo, hi, line, 8)
            };
            follow(root, &path, &mut row);
            row["file"] = json!(path);
            row["line"] = json!(line + 1);
            row["kind"] = json!(if body { "possible_body" } else { "mention" });
            hits.push((rank, row));
            hits.sort_by_key(|(r, _)| *r);
            hits.truncate(6);
        }
        if count > 256 {
            break;
        }
    }
    let mut sites = vec![];
    for (_, site) in hits {
        let bytes = site.to_string().len();
        if expanded + bytes > 5400 {
            partial = true;
            continue;
        }
        partial |= ["omitted", "clipped"]
            .iter()
            .any(|k| site[*k].as_array().is_some_and(|a| !a.is_empty()));
        sites.push(site);
        expanded += bytes
    }
    Ok(tool_result(
        &json!({"root":root,"basis":"lexical_only","runtimeVerified":false,
        "scope":"CJ/Rust/C-family source, excluding hidden, build and nested projects; live reads",
        "query":q,"scannedFiles":scanned,"skipped":skipped,"matchedLines":count,"truncated":partial||count>sites.len()||skipped>0,
        "sites":sites,"next":"同名位置未证明调用或绑定。可直接传 read 补读，或传 file+line。omitted 为省略行，clipped 为裁短行。"}),
    ))
}
