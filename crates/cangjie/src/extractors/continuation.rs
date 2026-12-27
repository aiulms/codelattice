//! 换行既是空白也是语句终结符。仅当恢复树把行首成员点号单独判错时，
//! 再以原输入、原 Point/byte 坐标跳过该换行，且逐点验证新的 fieldAccess。
//!
//! 另处理三类 tree-sitter-cangjie 已确认的语法/词法缺口（仅当初判含 ERROR/MISSING 时）：
//! 1. 单行字符串内的 `//`：字符串内容 1 字符规则 `/[^"\\]/` 输给 `lineComment` 的最大匹配；
//! 2. 调用实参列表尾的孤立逗号 `,)`（参数表 `parameterList` 不在此列）；
//! 3. `foreign` 声明函数参数表尾的 C 可变参 `, ...` 或 `...`（普通仓颉函数 `...` 不跳过）。
//!
//! 所有跳过都通过 `set_included_ranges` 作用于原始 `source`，不修改任何字节与 Point/行列坐标。
//! 四类排除区间排序合并后重解析；若初判树被 `//` 级联掩盖了其他候选（如 URL 修复后才暴露出的
//! `ERROR "."`），在最多 4 轮有界轮次内从上轮树上补收集并合并区间再试。
//! 每一轮返回 `Some` 前都必须通过全部逐点 AST 校验，且 `material_error_position` 为空；
//! 否则返回 `None` 保留原始解析失败。逐点校验拒绝伪造/丢失的插值边界、`runeLiteral`/`byteLiteral`
//! 内的斜杠、非本层 `callSuffix`/`parameterList` 闭合的逗号或省略号，宁可不恢复也不制造错误语义。
use super::material_error_position;
use tree_sitter::{Node, Parser, Point, Range, Tree};

const MAX_RETRY_PASSES: usize = 4;

/// foreign 可变参跳过校验项：可选的前置 `,`、省略号 `...` 起点与其紧邻的闭合 `)`。
#[derive(Clone, Copy, PartialEq, Eq)]
struct VariadicCheck {
    comma_byte: Option<usize>,
    dots_pos: usize,
    close_paren: usize,
}

impl VariadicCheck {
    fn span(&self) -> (usize, usize) {
        (self.comma_byte.unwrap_or(self.dots_pos), self.dots_pos + 3)
    }
}

pub(super) fn retry(parser: &mut Parser, source: &str, tree: &Tree) -> Option<Tree> {
    if !tree.root_node().has_error() {
        return None;
    }

    // 词法状态机独立于 tree-sitter 错误恢复：即使解析器已被字符串内 `//` 带偏，
    // 仍能准确区分代码、单行/多行/原始/rune/byte 字面量与注释，避免误跳真实注释或字符串文本。
    let lex = scan_lexical(source.as_bytes());
    let mut excluded: Vec<(usize, usize)> = lex.slashes.iter().map(|&off| (off, off + 2)).collect();
    let mut dot_offsets: Vec<usize> = Vec::new();
    let mut comma_offsets: Vec<usize> = Vec::new();
    let mut variadic_checks: Vec<VariadicCheck> = Vec::new();
    let mut variadic_commas: Vec<usize> = Vec::new();

    let first_added = collect_tree_candidates(
        source,
        tree,
        &lex,
        &mut excluded,
        &mut dot_offsets,
        &mut comma_offsets,
        &mut variadic_checks,
        &mut variadic_commas,
    );
    if first_added == 0 && lex.slashes.is_empty() {
        return None;
    }

    let mut prev_tree: Option<Tree> = None;
    for pass in 0..MAX_RETRY_PASSES {
        if pass > 0 {
            let base = prev_tree.as_ref()?;
            let added = collect_tree_candidates(
                source,
                base,
                &lex,
                &mut excluded,
                &mut dot_offsets,
                &mut comma_offsets,
                &mut variadic_checks,
                &mut variadic_commas,
            );
            // 排除集合是只增不减的：没有新增候选则重解析结果不会变化，提前结束。
            if added == 0 {
                return None;
            }
        }

        let ranges = build_included_ranges(source, &excluded)?;
        parser.set_included_ranges(&ranges).ok()?;
        let parsed = parser.parse(source, None);
        // 恢复 parser 默认全区间设置，避免调用方复用 parser 时泄漏排除区间；
        // 放在读取/校验恢复树之后，确保读取树时 parser 状态未被改动。
        let _ = parser.set_included_ranges(&[]);
        let parsed = parsed?;

        // 全局门槛：任何实质错误（MISSING 或非空白 ERROR）都不能作为成功结果返回。
        if material_error_position(&parsed, source).is_none() {
            let root = parsed.root_node();
            let bytes = source.as_bytes();
            if verify_dots(&root, &dot_offsets)
                && verify_slashes(&root, bytes, &lex)
                && verify_commas(&root, bytes, &comma_offsets)
                && verify_variadics(&root, bytes, &variadic_checks)
            {
                return Some(parsed);
            }
            // 实质错误已清零但逐点形状不符，继续追加排除区间无法修正已排除位置，直接拒绝。
            return None;
        }
        prev_tree = Some(parsed);
    }
    None
}

/// 在给定 AST（首轮为初判树，后续轮为中间恢复树）上收集 `\n.`、尾逗号、foreign 可变参候选。
/// 已收集过的位置不重复计入，返回新增候选项数量。
#[allow(clippy::too_many_arguments)]
fn collect_tree_candidates(
    source: &str,
    tree: &Tree,
    lex: &LexScan,
    excluded: &mut Vec<(usize, usize)>,
    dot_offsets: &mut Vec<usize>,
    comma_offsets: &mut Vec<usize>,
    variadic_checks: &mut Vec<VariadicCheck>,
    variadic_commas: &mut Vec<usize>,
) -> usize {
    let mut added = 0usize;
    let bytes = source.as_bytes();

    // `\n.` 候选：保留行首空白缩进、非 `..`、前一行非空且不以 `;` 结尾的前置守卫。
    let mut stack = vec![tree.root_node()];
    while let Some(node) = stack.pop() {
        if !node.has_error() {
            continue;
        }
        if node.is_error() && node.utf8_text(bytes).ok() == Some(".") {
            let pos = node.start_position();
            let dot = node.start_byte();
            if pos.row > 0 && !dot_offsets.contains(&dot) {
                if let Some(start) = dot.checked_sub(pos.column) {
                    if source[start..dot]
                        .bytes()
                        .all(|c| matches!(c, b' ' | b'\t'))
                        && !source[dot..].starts_with("..")
                    {
                        if let Some((excl_s, excl_e)) =
                            dot_excluded_span(source, start, &lex.line_comments)
                        {
                            excluded.push((excl_s, excl_e));
                            dot_offsets.push(dot);
                            added += 1;
                        }
                    }
                }
            }
        }
        let mut cursor = node.walk();
        stack.extend(node.children(&mut cursor).filter(|n| n.has_error()));
    }

    // foreign 可变参候选：先在当前树中确认 `parameterList` 错误与 foreign 直接父级上下文，
    // 并把其前置 `,` 记录下来，避免同时被当作普通尾逗号候选。
    for &(comma_pos, dots_pos, close_paren) in &lex.ellipses {
        if !is_foreign_variadic_context(bytes, &tree.root_node(), comma_pos, dots_pos, close_paren)
        {
            continue;
        }
        let key = VariadicCheck {
            comma_byte: comma_pos,
            dots_pos,
            close_paren,
        };
        if variadic_checks.contains(&key) {
            continue;
        }
        if let Some(cp) = comma_pos {
            excluded.push((cp, cp + 1));
            variadic_commas.push(cp);
        }
        excluded.push((dots_pos, dots_pos + 3));
        variadic_checks.push(key);
        added += 1;
    }

    // 孤立尾逗号候选：排除 `,,`、`(,)`，且必须落在调用实参列表错误上下文中。
    for &(b, close_paren) in &lex.commas {
        if comma_offsets.contains(&b) || variadic_commas.contains(&b) {
            continue;
        }
        if !is_isolated_comma_before_paren(bytes, b, close_paren)
            || !is_call_comma_error_context(&tree.root_node(), b)
        {
            continue;
        }
        excluded.push((b, b + 1));
        comma_offsets.push(b);
        added += 1;
    }

    added
}

fn dot_excluded_span(
    source: &str,
    start: usize,
    line_comments: &[usize],
) -> Option<(usize, usize)> {
    let prefix = source[..start].strip_suffix('\n')?.trim_end_matches('\r');
    let prev = prefix.rsplit('\n').next()?;
    if prev.trim().is_empty() || prev.trim_end().ends_with(';') {
        return None;
    }
    // 前一行若含真实 `//` 行注释，跳过其换行会把下一行点号并入该注释文本；
    // 字符串内部的 `//`（已单独跳过并校验）不是行注释，不应阻止 `\n.` 组合恢复。
    let prev_start_byte = prefix.len() - prev.len();
    let idx = line_comments.partition_point(|&c| c < prefix.len());
    if idx > 0 && line_comments[idx - 1] >= prev_start_byte {
        return None;
    }
    Some((prefix.len(), start))
}

fn verify_dots(root: &Node, dots: &[usize]) -> bool {
    for &dot in dots {
        let Some(n) = root.named_descendant_for_byte_range(dot, dot + 1) else {
            return false;
        };
        if n.kind() != "fieldAccess" || n.start_byte() != dot || n.has_error() {
            return false;
        }
    }
    true
}

/// 每个被跳过的 `//` 必须严格落在恢复后无错误的 `stringLiteral` 节点内，且插值边界与原文完全一致：
/// - 最小覆盖命名节点必须是 `stringLiteral`（排除 `runeLiteral`/`byteLiteral`/`blockComment` 等）；
/// - 该 `stringLiteral` 的直接子节点不得混入 `lineComment`/`blockComment`（tree-sitter `extras` 会吞掉
///   字符串正文的 `/*...*/`，进而吞掉其中的 `${...}` 或伪造边界）；
/// - 其直接 `inlineExpression` 子节点的 `(start_byte, end_byte)` 集合必须与词法扫描在同一字符串层
///   记录到的原始 `${...}` 精确相等，且每个 `inlineExpression` 起点在原文中确实是字面 `${`。
///   这样 `"$//{ghost()}"`（伪造 `${`）和 `"https://x/*${ghost()}*/"`（丢失 `${...}`）都会被安全拒绝。
fn verify_slashes(root: &Node, bytes: &[u8], lex: &LexScan) -> bool {
    for &off in &lex.slashes {
        let Some(node) = root.named_descendant_for_byte_range(off, off + 2) else {
            return false;
        };
        if node.kind() != "stringLiteral"
            || node.has_error()
            || node.is_missing()
            || !(node.start_byte() < off && off + 2 <= node.end_byte())
        {
            return false;
        }

        // `strings` 按起始引号字节升序压入，二分定位该 `stringLiteral` 对应的词法记录。
        let pos = lex
            .strings
            .partition_point(|s| s.start_byte < node.start_byte());
        let Some(info) = lex
            .strings
            .get(pos)
            .filter(|s| s.start_byte == node.start_byte())
        else {
            return false;
        };
        if info.end_byte != Some(node.end_byte()) {
            return false;
        }

        let mut ast_interps: Vec<(usize, usize)> = Vec::new();
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            if matches!(child.kind(), "lineComment" | "blockComment") {
                return false;
            }
            if child.kind() == "inlineExpression" {
                // `set_included_ranges` 的已知行为：若前一个排除区间（如 `//`）与 `${` 之间隔着
                // 未排除的空白，则紧跟其后区间起点开始的节点 `start_byte` 会回落到区间起点（空白字节）。
                // 因此从 `start_byte` 向前越过纯空白字节定位真实非空白起点 `$`；若 `${` 是由跳过 `//`
                // 拼接出来的（如 `"$//{x}"`），起点落在 `{` 上，下方 `${` 原文断言立即拒绝。
                let mut p = child.start_byte();
                while p < child.end_byte() && bytes.get(p).is_some_and(|b| b.is_ascii_whitespace())
                {
                    p += 1;
                }
                let e = child.end_byte();
                if bytes.get(p..p + 2) != Some(b"${")
                    || p < node.start_byte()
                    || e > node.end_byte()
                {
                    return false;
                }
                ast_interps.push((p, e));
            }
        }
        ast_interps.sort_unstable();
        let mut expected = info.interpolations.clone();
        expected.sort_unstable();
        if ast_interps != expected {
            return false;
        }
    }
    true
}

/// 尾逗号初判上下文：位于 ERROR 节点内，或所在 `callSuffix` 含错误；显式排除 `parameterList`。
fn is_call_comma_error_context(root: &Node, comma_byte: usize) -> bool {
    let Some(mut node) = root.descendant_for_byte_range(comma_byte, comma_byte + 1) else {
        return false;
    };
    loop {
        if node.is_error() {
            return true;
        }
        if node.kind() == "callSuffix" {
            return node.has_error();
        }
        if node.kind() == "parameterList" {
            return false;
        }
        let Some(parent) = node.parent() else {
            return false;
        };
        node = parent;
    }
}

fn is_isolated_comma_before_paren(bytes: &[u8], b: usize, close_paren: usize) -> bool {
    if bytes.get(b) != Some(&b',') || bytes.get(close_paren) != Some(&b')') || close_paren < b + 1 {
        return false;
    }
    // 词法扫描已用上一个有效代码符号排除 `,` 与 `(` 前置项（防 `,,`、`(,)`）；
    // 这里确认 `,` 与 `)` 之间只有空白或注释（防 `f(1,,)` 中首个分隔逗号）。
    skip_ws_comments(bytes, b + 1) == close_paren
}

fn verify_commas(root: &Node, bytes: &[u8], commas: &[usize]) -> bool {
    for &b in commas {
        let close = skip_ws_comments(bytes, b + 1);
        if bytes.get(b) != Some(&b',') || bytes.get(close) != Some(&b')') || b >= close {
            return false;
        }
        let Some(mut node) = root.descendant_for_byte_range(b, b + 1) else {
            return false;
        };
        // 向上找最近的 `callSuffix`（若先遇到参数表或非 `callSuffix` 的括号语境则拒绝）；
        // `!node.has_error()` 递归保证其所有后代均无错误。
        loop {
            if node.kind() == "parameterList" {
                return false;
            }
            if node.kind() == "callSuffix" {
                break;
            }
            let Some(parent) = node.parent() else {
                return false;
            };
            node = parent;
        }
        if node.has_error() || node.is_missing() || node.end_byte() != close + 1 {
            return false;
        }

        // `)` 必须是该 `callSuffix` 自身最后一个直接子 token（位于 close_paren_byte）。
        // 这排除了 `f((1,))`（内层 `)` 提前闭合元组）与 `f(if (true,) {...})`（闭合的是条件括号）。
        let mut last_cursor = node.walk();
        let Some(last_child) = node.children(&mut last_cursor).last() else {
            return false;
        };
        if last_child.kind() != ")"
            || last_child.start_byte() != close
            || last_child.end_byte() != close + 1
        {
            return false;
        }

        // `,` 必须严格位于 `callSuffix` 最后一个实参之后、闭合 `)` 之前，
        // 且与最后一个实参之间只有空白/注释（防嵌套实参内部的逗号被误认作尾逗号）。
        let mut cursor = node.walk();
        let mut last_arg_end: Option<usize> = None;
        for c in node.named_children(&mut cursor) {
            if matches!(c.kind(), "lineComment" | "blockComment") {
                continue;
            }
            last_arg_end = Some(match last_arg_end {
                Some(cur) => cur.max(c.end_byte()),
                None => c.end_byte(),
            });
        }
        let Some(arg_end) = last_arg_end else {
            return false;
        };
        if arg_end > b || skip_ws_comments(bytes, arg_end) != b {
            return false;
        }
    }
    true
}

/// 初判树中的 foreign 可变参上下文：所在 `parameterList` 必须已产生错误、其所属
/// `functionDefinition` 的直接父节点为 `foreignDeclaration` 或 `foreignBody`，
/// 且 `...` 直接位于该参数表层级（不在 `parameter`/`arrowType` 等嵌套参数内部），
/// `close_paren` 确实是 `...` 后紧邻的 `)`。普通非 foreign 函数 `func f(...)` 与普通嵌套函数
/// 类型 `cb: (Int32, ...) -> Int32` 在此处即被排除；恢复后还会再做严格逐点校验。
fn is_foreign_variadic_context(
    bytes: &[u8],
    root: &Node,
    comma_pos: Option<usize>,
    dots_pos: usize,
    close_paren: usize,
) -> bool {
    if dots_pos + 3 > close_paren
        || bytes.get(dots_pos..dots_pos + 3) != Some(b"...")
        || bytes.get(close_paren) != Some(&b')')
        || skip_ws_comments(bytes, dots_pos + 3) != close_paren
    {
        return false;
    }
    if let Some(cp) = comma_pos {
        if bytes.get(cp) != Some(&b',') || skip_ws_comments(bytes, cp + 1) != dots_pos {
            return false;
        }
    }
    let Some(mut node) = root.descendant_for_byte_range(dots_pos, dots_pos + 3) else {
        return false;
    };
    loop {
        if matches!(
            node.kind(),
            "parameter" | "namedParameter" | "arrowType" | "functionDefinition"
        ) {
            return false;
        }
        if node.kind() == "parameterList" {
            if !node.has_error()
                || !(node.start_byte() < dots_pos
                    && dots_pos + 3 <= node.end_byte()
                    && close_paren < node.end_byte())
            {
                return false;
            }
            let Some(fd) = node.parent().filter(|p| p.kind() == "functionDefinition") else {
                return false;
            };
            let Some(owner) = fd.parent() else {
                return false;
            };
            return matches!(owner.kind(), "foreignDeclaration" | "foreignBody");
        }
        let Some(parent) = node.parent() else {
            return false;
        };
        node = parent;
    }
}

/// 每个被跳过的可变参片段必须通过严格恢复后校验：
/// 1. 所在 `parameterList` 无错误，其直接父节点是 foreign 声明/块下的 `functionDefinition`；
/// 2. `...` 紧邻的 `close_paren` 就是这个 `parameterList` 自己的闭合 `)`（末尾 token 为 `)` 且
///    `end_byte == close_paren + 1`），不能是嵌套函数类型参数 `cb: (Int32, ...)` 的内层 `)`；
/// 3. 若同时跳过了前置 `,`，参数表必须在 `,` 之前已有至少一个真实 `parameter`/`namedParameter`
///    节点（`param_count >= 1` 且 `last_param.end_byte() <= comma_byte`），拒绝 `f(, ...)`。
fn verify_variadics(root: &Node, bytes: &[u8], checks: &[VariadicCheck]) -> bool {
    for check in checks {
        let dots_pos = check.dots_pos;
        let close_paren = check.close_paren;
        let (check_start, check_end) = check.span();
        if bytes.get(dots_pos..dots_pos + 3) != Some(b"...")
            || bytes.get(close_paren) != Some(&b')')
            || skip_ws_comments(bytes, dots_pos + 3) != close_paren
        {
            return false;
        }
        let Some(mut node) = root.descendant_for_byte_range(check_start, check_end) else {
            return false;
        };
        let pl = loop {
            if node.kind() == "parameterList" {
                break node;
            }
            let Some(parent) = node.parent() else {
                return false;
            };
            node = parent;
        };
        if pl.has_error()
            || pl.is_missing()
            || !(pl.start_byte() < check_start && check_end < pl.end_byte())
            || pl.end_byte() != close_paren + 1
        {
            return false;
        }
        if pl.child_count() == 0 {
            return false;
        }
        let mut pl_cursor = pl.walk();
        let Some(last_child) = pl.children(&mut pl_cursor).last() else {
            return false;
        };
        if last_child.kind() != ")"
            || last_child.start_byte() != close_paren
            || last_child.end_byte() != close_paren + 1
        {
            return false;
        }
        let Some(fd) = pl.parent().filter(|p| p.kind() == "functionDefinition") else {
            return false;
        };
        let Some(owner) = fd.parent() else {
            return false;
        };
        if !matches!(owner.kind(), "foreignDeclaration" | "foreignBody") {
            return false;
        }

        if let Some(cp) = check.comma_byte {
            if bytes.get(cp) != Some(&b',') || skip_ws_comments(bytes, cp + 1) != dots_pos {
                return false;
            }
            let mut param_count = 0usize;
            let mut last_param_end: Option<usize> = None;
            let mut cursor = pl.walk();
            for c in pl.named_children(&mut cursor) {
                if matches!(c.kind(), "parameter" | "namedParameter") {
                    param_count += 1;
                    last_param_end = Some(match last_param_end {
                        Some(cur) => cur.max(c.end_byte()),
                        None => c.end_byte(),
                    });
                }
            }
            let Some(last_end) = last_param_end else {
                return false;
            };
            if param_count < 1 || last_end > cp || skip_ws_comments(bytes, last_end) != cp {
                return false;
            }
        }
    }
    true
}

/// 前向跳过空白与注释（支持嵌套 `/* ... */`）。只在已知代码位置调用。
fn skip_ws_comments(bytes: &[u8], mut pos: usize) -> usize {
    while pos < bytes.len() {
        let b = bytes[pos];
        if b.is_ascii_whitespace() {
            pos += 1;
        } else if b == b'/' && bytes.get(pos + 1) == Some(&b'/') {
            pos += 2;
            while pos < bytes.len() && !matches!(bytes[pos], b'\n' | b'\r') {
                pos += 1;
            }
        } else if b == b'/' && bytes.get(pos + 1) == Some(&b'*') {
            pos += 2;
            let mut depth = 1usize;
            while pos < bytes.len() && depth > 0 {
                if bytes[pos] == b'/' && bytes.get(pos + 1) == Some(&b'*') {
                    depth += 1;
                    pos += 2;
                } else if bytes[pos] == b'*' && bytes.get(pos + 1) == Some(&b'/') {
                    depth -= 1;
                    pos += 2;
                } else {
                    pos += 1;
                }
            }
        } else {
            break;
        }
    }
    pos
}

struct LexScan {
    slashes: Vec<usize>,
    line_comments: Vec<usize>,
    commas: Vec<(usize, usize)>,
    ellipses: Vec<(Option<usize>, usize, usize)>,
    /// 单行/多行字符串的词法边界与本层 `${...}` 跨度，按 `start_byte` 严格升序排列。
    strings: Vec<StringLexInfo>,
}

struct StringLexInfo {
    start_byte: usize,
    /// 匹配闭合引号后的字节位置；若因未转义换行异常中止则为 `None`。
    end_byte: Option<usize>,
    interpolations: Vec<(usize, usize)>,
}

#[derive(Clone, Copy)]
enum Frame {
    Code {
        braces: usize,
        /// `Some((string_id, dollar_pos))` 表示位于 `${` 内部，`}` 闭合时回填插值跨度。
        interp: Option<(usize, usize)>,
    },
    LineString {
        quote: u8,
        id: usize,
    },
    MultiLineString {
        id: usize,
    },
    RawString {
        hashes: usize,
    },
    /// `r'...'` / `r"..."` rune 字面量与 `b'...'` / `b"..."` byte 字面量（单 token，无插值）。
    RuneByte {
        quote: u8,
    },
    BlockComment {
        depth: usize,
    },
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80
}

/// 判断删除一段连续被排除区间后，`before` 与 `after` 紧邻是否会拼出新的词法定界符。
/// - `${`：会把原本的普通字符串文本伪造成可执行 `inlineExpression` 调用（如 `"$//{ghost()}"`）；
/// - `/*`：会开启块注释吞噬后续字符串或代码（如 `"///*..."` 删除 `[1,3)` 后 `/` 与 `*` 相邻）；
/// - `\"` / `\\`（及 `\'`）：反斜杠紧邻引号会改变字符串闭合边界。
fn would_fuse_delimiter(before: Option<u8>, after: Option<u8>) -> bool {
    match (before, after) {
        (Some(b'$'), Some(b'{')) => true,
        (Some(b'/'), Some(b'*')) => true,
        (Some(b'\\'), Some(b'"' | b'\\' | b'\'')) => true,
        _ => false,
    }
}

/// 将词法收集到的非重叠 `//` 偏移先按相邻/连续关系合并成最大删除段，再逐段检查边界字符融合；
/// 被判定为会融合出危险定界符的删除段整段保留原文（不跳过），其 `/` 字节同时充当安全隔离。
fn filter_slash_fusions(bytes: &[u8], slashes: &[usize]) -> Vec<usize> {
    let mut kept = Vec::with_capacity(slashes.len());
    let mut idx = 0usize;
    while idx < slashes.len() {
        let start = slashes[idx];
        let mut end = start + 2;
        idx += 1;
        while idx < slashes.len() && slashes[idx] <= end {
            end = end.max(slashes[idx] + 2);
            idx += 1;
        }
        let before = start.checked_sub(1).map(|p| bytes[p]);
        let after = bytes.get(end).copied();
        if !would_fuse_delimiter(before, after) {
            let mut off = start;
            while off < end {
                kept.push(off);
                off += 2;
            }
        }
    }
    kept
}

/// 单次 O(n) 精确词法状态机。处理：
/// - `//...` 行注释与可嵌套的 `/*...*/` 块注释；
/// - `"..."` / `'...'` 单行字符串（支持 `\"`/`\\`/`\$` 等反斜杠转义与 `${...}` 平衡花括号插值，
///   插值内还可再嵌套字符串；未转义换行结束单行字符串以防未闭合引号吞噬后续真实注释）；
/// - `r'...'` / `r"..."` / `b'...'` / `b"..."` rune/byte 字面量（单 token、无插值、内部 `//` 绝不跳过）；
/// - `"""` 后接换行的多行字符串（含 `${...}` 插值）；
/// - `#"..."#` / `##"..."##` 等原始字符串（闭合为 `"` 加精确数量 `#`，不支持转义与插值，与 scanner.c 一致）。
///
/// UTF-8 续字节均 >= 0x80，不会与任何 ASCII 定界符混淆，因此逐字节扫描安全。
fn scan_lexical(bytes: &[u8]) -> LexScan {
    let mut out = LexScan {
        slashes: Vec::new(),
        line_comments: Vec::new(),
        commas: Vec::new(),
        ellipses: Vec::new(),
        strings: Vec::new(),
    };
    let mut stack = vec![Frame::Code {
        braces: 0,
        interp: None,
    }];
    // 上一个有效代码符号（非空白、非注释字节）的位置与值，用于判断 `,`/`...` 前置项。
    let mut prev_sig: Option<(usize, u8)> = None;
    let mut i = 0usize;

    while i < bytes.len() {
        let Some(&frame) = stack.last() else {
            break;
        };
        let b = bytes[i];
        match frame {
            Frame::Code { braces, interp } => {
                if b.is_ascii_whitespace() {
                    i += 1;
                    continue;
                }
                if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
                    out.line_comments.push(i);
                    i += 2;
                    while i < bytes.len() && !matches!(bytes[i], b'\n' | b'\r') {
                        i += 1;
                    }
                    continue;
                }
                if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
                    stack.push(Frame::BlockComment { depth: 1 });
                    i += 2;
                    continue;
                }
                // 顶层代码与 `${...}` 插值内部共用 `Frame::Code`，rune/byte 字面量必须在识别
                // 普通引号字符串之前识别，否则 `"${r'///'}"` 中的 `r` 会被当成普通标识符字节而漏判。
                let rune_byte_quote =
                    if matches!(b, b'r' | b'b') && (i == 0 || !is_ident_byte(bytes[i - 1])) {
                        bytes
                            .get(i + 1)
                            .copied()
                            .filter(|&q| q == b'\'' || q == b'"')
                    } else {
                        None
                    };
                if let Some(q) = rune_byte_quote {
                    stack.push(Frame::RuneByte { quote: q });
                    i += 2;
                    continue;
                }
                if b == b'"' && bytes.get(i + 1) == Some(&b'"') && bytes.get(i + 2) == Some(&b'"') {
                    // grammar `_multiLineStringLiteral` 要求 `"""` 后紧跟 `\r?\n`。
                    if bytes.get(i + 3) == Some(&b'\n') {
                        let id = out.strings.len();
                        out.strings.push(StringLexInfo {
                            start_byte: i,
                            end_byte: None,
                            interpolations: Vec::new(),
                        });
                        stack.push(Frame::MultiLineString { id });
                        i += 4;
                        continue;
                    } else if bytes.get(i + 3) == Some(&b'\r') && bytes.get(i + 4) == Some(&b'\n') {
                        let id = out.strings.len();
                        out.strings.push(StringLexInfo {
                            start_byte: i,
                            end_byte: None,
                            interpolations: Vec::new(),
                        });
                        stack.push(Frame::MultiLineString { id });
                        i += 5;
                        continue;
                    }
                }
                if b == b'"' || b == b'\'' {
                    let id = out.strings.len();
                    out.strings.push(StringLexInfo {
                        start_byte: i,
                        end_byte: None,
                        interpolations: Vec::new(),
                    });
                    stack.push(Frame::LineString { quote: b, id });
                    i += 1;
                    continue;
                }
                if b == b'#' {
                    let mut hash_end = i;
                    while bytes.get(hash_end) == Some(&b'#') {
                        hash_end += 1;
                    }
                    let hashes = hash_end - i;
                    // scanner.c 的 delimiter_length 为 uint8_t，且要求 `#` 后跟 `"`。
                    if (1..=255).contains(&hashes) && bytes.get(hash_end) == Some(&b'"') {
                        stack.push(Frame::RawString { hashes });
                        i = hash_end + 1;
                        continue;
                    }
                    // 非原始字符串定界符：一次性跳过整个 `#` 串，避免逐字节回扫形成 O(n²)。
                    prev_sig = Some((hash_end - 1, b));
                    i = hash_end;
                    continue;
                }
                if b == b'{' {
                    if let Some(Frame::Code {
                        braces: ref mut br, ..
                    }) = stack.last_mut()
                    {
                        *br += 1;
                    }
                    prev_sig = Some((i, b));
                    i += 1;
                    continue;
                }
                if b == b'}' {
                    if braces == 0 {
                        if let Some((id, dollar_pos)) = interp {
                            // `${...}` 闭合：记录本层精确 `${`..`}` 跨度并返回外层字符串上下文。
                            stack.pop();
                            out.strings[id].interpolations.push((dollar_pos, i + 1));
                            prev_sig = Some((i, b));
                            i += 1;
                            continue;
                        }
                    }
                    if let Some(Frame::Code {
                        braces: ref mut br, ..
                    }) = stack.last_mut()
                    {
                        *br = br.saturating_sub(1);
                    }
                    prev_sig = Some((i, b));
                    i += 1;
                    continue;
                }
                if b == b',' {
                    let close = skip_ws_comments(bytes, i + 1);
                    if bytes.get(close) == Some(&b')')
                        && !matches!(prev_sig, Some((_, b',' | b'(')))
                    {
                        out.commas.push((i, close));
                    }
                    prev_sig = Some((i, b));
                    i += 1;
                    continue;
                }
                if b == b'.'
                    && bytes.get(i + 1) == Some(&b'.')
                    && bytes.get(i + 2) == Some(&b'.')
                    && bytes.get(i + 3) != Some(&b'.')
                    && (i == 0 || bytes[i - 1] != b'.')
                {
                    let close = skip_ws_comments(bytes, i + 3);
                    if bytes.get(close) == Some(&b')') {
                        match prev_sig {
                            Some((cp, b',')) => out.ellipses.push((Some(cp), i, close)),
                            Some((_, b'(')) => out.ellipses.push((None, i, close)),
                            _ => {}
                        }
                    }
                    prev_sig = Some((i + 2, b'.'));
                    i += 3;
                    continue;
                }
                prev_sig = Some((i, b));
                i += 1;
            }
            Frame::LineString { quote, id } => {
                if b == b'\\' {
                    // `\"`、`\\`、`\$`、`\u{...}` 等：跳过反斜杠与后一字节即可避免把 `\$` 误判为插值。
                    i = (i + 2).min(bytes.len());
                    continue;
                }
                if b == quote {
                    out.strings[id].end_byte = Some(i + 1);
                    stack.pop();
                    prev_sig = Some((i, quote));
                    i += 1;
                    continue;
                }
                if b == b'\n' || b == b'\r' {
                    // 单行字符串不允许跨未转义换行；异常未闭合时到此为止，不污染下一行词法状态。
                    stack.pop();
                    continue;
                }
                if b == b'$' && bytes.get(i + 1) == Some(&b'{') {
                    stack.push(Frame::Code {
                        braces: 0,
                        interp: Some((id, i)),
                    });
                    prev_sig = Some((i + 1, b'{'));
                    i += 2;
                    continue;
                }
                if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
                    // 非重叠收集 `//` 对；扫描结束后统一做跨相邻区间的融合守卫过滤。
                    out.slashes.push(i);
                    i += 2;
                    continue;
                }
                i += 1;
            }
            Frame::MultiLineString { id } => {
                if b == b'\\' {
                    i = (i + 2).min(bytes.len());
                    continue;
                }
                if b == b'"' && bytes.get(i + 1) == Some(&b'"') && bytes.get(i + 2) == Some(&b'"') {
                    out.strings[id].end_byte = Some(i + 3);
                    stack.pop();
                    prev_sig = Some((i, b'"'));
                    i += 3;
                    continue;
                }
                if b == b'$' && bytes.get(i + 1) == Some(&b'{') {
                    stack.push(Frame::Code {
                        braces: 0,
                        interp: Some((id, i)),
                    });
                    prev_sig = Some((i + 1, b'{'));
                    i += 2;
                    continue;
                }
                i += 1;
            }
            Frame::RuneByte { quote } => {
                if b == b'\\' {
                    i = (i + 2).min(bytes.len());
                    continue;
                }
                if b == quote {
                    stack.pop();
                    prev_sig = Some((i, quote));
                    i += 1;
                    continue;
                }
                if b == b'\n' || b == b'\r' {
                    stack.pop();
                    continue;
                }
                i += 1;
            }
            Frame::RawString { hashes } => {
                if b == b'"' {
                    let mut after_hashes = 0usize;
                    while bytes.get(i + 1 + after_hashes) == Some(&b'#') {
                        after_hashes += 1;
                    }
                    // 与 scanner.c 一致：`#` 个数精确相等才算闭合。
                    if after_hashes == hashes {
                        stack.pop();
                        prev_sig = Some((i, b'"'));
                        i += 1 + hashes;
                        continue;
                    }
                }
                i += 1;
            }
            Frame::BlockComment { depth } => {
                if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
                    if let Some(Frame::BlockComment { depth: ref mut d }) = stack.last_mut() {
                        *d += 1;
                    }
                    i += 2;
                    continue;
                }
                if b == b'*' && bytes.get(i + 1) == Some(&b'/') {
                    if depth <= 1 {
                        stack.pop();
                    } else if let Some(Frame::BlockComment { depth: ref mut d }) = stack.last_mut()
                    {
                        *d -= 1;
                    }
                    i += 2;
                    continue;
                }
                i += 1;
            }
        }
    }
    // 跨相邻删除段统一做融合守卫过滤，保证只把不会拼出 `${`/`/*`/转义序列的 `//` 放入排除集。
    out.slashes = filter_slash_fusions(bytes, &out.slashes);
    out
}

/// 将四类排除区间排序、合并重叠/相邻项，再求其在 `[0, source.len())` 上的补集得到 included ranges。
/// 每个 Range 的 Point 由原始 `source` 字节直接计算，保证行/列与字节坐标 100% 一致。
fn build_included_ranges(source: &str, excluded: &[(usize, usize)]) -> Option<Vec<Range>> {
    let mut sorted: Vec<(usize, usize)> = excluded
        .iter()
        .copied()
        .filter(|&(s, e)| s < e && e <= source.len())
        .collect();
    sorted.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(sorted.len());
    for (s, e) in sorted {
        if let Some(last) = merged.last_mut() {
            if s <= last.1 {
                last.1 = last.1.max(e);
                continue;
            }
        }
        merged.push((s, e));
    }

    let mut line_starts = vec![0usize];
    for (idx, &b) in source.as_bytes().iter().enumerate() {
        if b == b'\n' {
            line_starts.push(idx + 1);
        }
    }
    let point_at = |byte: usize| -> Point {
        let row = line_starts
            .partition_point(|&ls| ls <= byte)
            .saturating_sub(1);
        Point::new(row, byte - line_starts[row])
    };

    let mut ranges = Vec::with_capacity(merged.len() + 1);
    let mut cur = 0usize;
    for (s, e) in merged {
        if s > cur {
            ranges.push(Range {
                start_byte: cur,
                start_point: point_at(cur),
                end_byte: s,
                end_point: point_at(s),
            });
        }
        cur = e;
    }
    if source.len() > cur {
        ranges.push(Range {
            start_byte: cur,
            start_point: point_at(cur),
            end_byte: source.len(),
            end_point: point_at(source.len()),
        });
    }
    if ranges.is_empty() {
        return None;
    }
    Some(ranges)
}

#[cfg(test)]
mod tests {
    use super::scan_lexical;
    use std::time::{Duration, Instant};

    #[test]
    fn slash_fusion_guard_rejects_dollar_brace_block_and_escape_boundaries() {
        // 每个数组依次是：开引号 `"`、字符串正文、闭引号 `"`。
        // 1) `$` + `{` 融合成 `${`（含相邻多段 `//` 合并后的跨界融合）。
        for body in [&b"$//{ghost()}"[..], b"$////{x}", b"$////////{x}"] {
            let mut src = vec![b'"'];
            src.extend_from_slice(body);
            src.push(b'"');
            assert!(
                scan_lexical(&src).slashes.is_empty(),
                "must not skip `//` that fuses dollar-brace interpolation: {body:?}"
            );
        }

        // 2) `/` + `*` 融合成 `/*`（`\` 跳过前两个字节使保留的 `/` 紧邻删除段前端）。
        let block_open = [b'"', b'\\', b'/', b'/', b'/', b'*', b'"'];
        assert!(scan_lexical(&block_open).slashes.is_empty());

        // 3) `\` + `"` / `\` / `'` 融合成 `\"` / `\\` / `\'`（`\\` 转义序列的第二个反斜杠紧邻 `//`）。
        let escape_fusion_cases: &[&[u8]] = &[
            &[b'"', b'\\', b'\\', b'/', b'/', b'"'],
            &[b'"', b'\\', b'\\', b'/', b'/', b'\\'],
            &[b'\'', b'\\', b'\\', b'/', b'/', b'\''],
        ];
        for src in escape_fusion_cases {
            assert!(
                scan_lexical(src).slashes.is_empty(),
                "must not skip `//` that fuses backslash escape: {src:?}"
            );
        }

        // 正常 URL 内部 `//` 不受影响（前后是 `:` 与字母）。
        let url = scan_lexical(b"\"https://api.example.com/v\"");
        assert_eq!(url.slashes.len(), 1);
    }

    #[test]
    fn rune_and_byte_literals_are_never_slash_candidates() {
        for src in [
            &b"let a = r'///'"[..],
            b"let a = r\"///\"",
            b"let a = b'///'",
            b"let a = b\"///\"",
            b"\"${r'///'}\"",
            b"\"${b'///'}\"",
            b"\"${r\"///\"}\"",
            b"\"${b\"///\"}\"",
            b"'${r'///'}'",
            b"let a = r'/' + b'/'",
        ] {
            assert!(
                scan_lexical(src).slashes.is_empty(),
                "rune/byte literal must not schedule `//` exclusion: {:?}",
                std::str::from_utf8(src).unwrap()
            );
        }
    }

    #[test]
    fn hash_runs_not_followed_by_quote_scan_linearly() {
        for n in [8_000usize, 16_000, 32_000] {
            let mut src = b"let x = ".to_vec();
            src.extend(std::iter::repeat(b'#').take(n));
            let t0 = Instant::now();
            let lex = scan_lexical(&src);
            let elapsed = t0.elapsed();
            assert!(lex.slashes.is_empty());
            // 线性扫描 32K 字节仅需微秒级；给足调试构建调度裕量，仍远小于旧 O(n²) 实现。
            assert!(
                elapsed < Duration::from_millis(200),
                "scan_lexical on {n} `#` took {elapsed:?}, expected linear-time completion"
            );
        }
    }
}
