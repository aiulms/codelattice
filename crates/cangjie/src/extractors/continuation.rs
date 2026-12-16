//! 换行既是空白也是语句终结符。仅当恢复树把行首成员点号单独判错时，
//! 再以原输入、原 Point/byte 坐标跳过该换行，且逐点验证新的 fieldAccess。
use tree_sitter::{Parser, Point, Range, Tree};

pub(super) fn retry(parser: &mut Parser, source: &str, tree: &Tree) -> Option<Tree> {
    if !tree.root_node().has_error() {
        return None;
    }
    let mut stack = vec![tree.root_node()];
    let mut dots = Vec::new();
    while let Some(node) = stack.pop() {
        if !node.has_error() {
            continue;
        }
        if node.is_error() && node.utf8_text(source.as_bytes()).ok()? == "." {
            let pos = node.start_position();
            let dot = node.start_byte();
            let start = dot.checked_sub(pos.column)?;
            if pos.row > 0
                && source[start..dot]
                    .bytes()
                    .all(|c| matches!(c, b' ' | b'\t'))
                && !source[dot..].starts_with("..")
            {
                dots.push((start, pos.row, dot));
            }
        }
        let mut cursor = node.walk();
        stack.extend(node.children(&mut cursor).filter(|n| n.has_error()));
    }
    if dots.is_empty() {
        return None;
    }
    dots.sort_unstable();
    let mut ranges = Vec::new();
    let mut byte = 0;
    let mut point = Point::new(0, 0);
    for &(start, row, _) in &dots {
        let prefix = source[..start].strip_suffix('\n')?.trim_end_matches('\r');
        let prev = prefix.rsplit('\n').next()?;
        if prev.trim().is_empty() || prev.contains("//") || prev.trim_end().ends_with(';') {
            return None;
        }
        ranges.push(Range {
            start_byte: byte,
            start_point: point,
            end_byte: prefix.len(),
            end_point: Point::new(row - 1, prev.len()),
        });
        byte = start;
        point = Point::new(row, 0);
    }
    ranges.push(Range {
        start_byte: byte,
        start_point: point,
        end_byte: source.len(),
        end_point: tree.root_node().end_position(),
    });
    parser.set_included_ranges(&ranges).ok()?;
    let parsed = parser.parse(source, None)?;
    for (_, _, dot) in dots {
        let n = parsed
            .root_node()
            .named_descendant_for_byte_range(dot, dot + 1)?;
        if n.kind() != "fieldAccess" || n.start_byte() != dot || n.has_error() {
            return None;
        }
    }
    Some(parsed)
}
