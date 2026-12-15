//! 只在已屏蔽注释和字面量的片段里识别条件。这里不求值，也不推断控制流。
use super::{word, BTreeSet};
use std::collections::BTreeMap;

pub(super) struct Guard<'a> {
    pub lines: Vec<usize>,
    pub key: Option<&'a str>,
}

/// 同时保留条件的闭括号和紧随的处理。遇到嵌套判断不把下一组的开头截进来。
pub(super) fn group<'a>(code: &[&'a str], start: usize, hi: usize) -> Option<Guard<'a>> {
    let head = code[start].trim_start_matches(|c: char| c.is_whitespace() || c == '}');
    let head = head.strip_prefix("else").unwrap_or(head).trim_start();
    let tail = head.strip_prefix("if")?.trim_start().strip_prefix('(')?;
    let key = tail
        .split_once("==")
        .map(|(k, _)| k.trim())
        .filter(|s| !s.is_empty() && s.chars().all(word));
    let mut lines = vec![];
    let mut depth = 1;
    for i in start..=hi.min(start + 20) {
        let s = if i == start { tail } else { code[i] };
        if i != start && s.trim().is_empty() {
            continue;
        }
        lines.push(i);
        for (j, b) in s.bytes().enumerate() {
            match b {
                b'(' => depth += 1,
                b')' => depth -= 1,
                _ => continue,
            }
            if depth != 0 {
                continue;
            }
            let rest = s[j + 1..].trim();
            if rest.is_empty() || rest == "{" {
                for n in i + 1..=hi.min(i + 8) {
                    let body = code[n].trim();
                    if body.is_empty() || body == "{" {
                        continue;
                    }
                    if !body.starts_with(['}', '#']) && !body.starts_with("if") {
                        lines.push(n)
                    }
                    break;
                }
            }
            return Some(Guard { lines, key });
        }
    }
    None
}

pub(super) fn choose(
    code: &[&str],
    lo: usize,
    hi: usize,
    anchor: usize,
    count: usize,
) -> BTreeSet<usize> {
    if hi - lo < count {
        return (lo..=hi).collect();
    }
    let mut chosen = BTreeSet::from([lo, anchor, hi]);
    let mut groups = vec![];
    let mut keys = BTreeMap::new();
    let mut calls = vec![];
    let mut returns = vec![];
    let mut covered = BTreeSet::new();
    for i in lo..=hi {
        let s = code[i].trim();
        if let Some(g) = group(code, i, hi) {
            if let Some(k) = g.key {
                *keys.entry(k).or_insert(0usize) += 1
            }
            covered.extend(g.lines.iter().copied());
            groups.push(g)
        } else if s.starts_with("return") || s.starts_with("throw") {
            returns.push(i)
        } else if s.contains('(') || s.contains('[') {
            calls.push(i)
        }
    }
    // 同一判别量的不同取值往往决定相反的结果，优先并列展示，再按源码顺序补齐。
    groups.sort_by_key(|g| !g.key.is_some_and(|k| keys[k] > 1));
    if let Some(&i) = returns.last().filter(|i| !covered.contains(*i)) {
        chosen.insert(i);
    }
    if let Some(&i) = calls
        .iter()
        .filter(|n| !covered.contains(*n))
        .max_by_key(|&&i| {
            code[i]
                .split('(')
                .next()
                .unwrap_or("")
                .trim_end()
                .split(|c: char| !word(c))
                .next_back()
                .unwrap_or("")
                .len()
        })
    {
        chosen.insert(i);
    }
    for g in groups {
        if chosen.len() + g.lines.iter().filter(|i| !chosen.contains(*i)).count() <= count {
            chosen.extend(g.lines);
        }
    }
    for i in returns.into_iter().chain(calls).chain(lo..=hi) {
        if chosen.len() >= count {
            break;
        }
        if !covered.contains(&i) && !code[i].trim().is_empty() {
            chosen.insert(i);
        }
    }
    chosen
}
