//! ArkTS declarative UI call extraction.
//!
//! ArkTS uses declarative UI in `build()` methods with chained calls
//! like `Text(this.message).fontSize(30).fontColor(Color.Blue)`.

/// A UI component call extracted from an ArkTS build() method.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArkTsUiCall {
    /// The component name (e.g., "Column", "Text", "Button").
    pub component: String,
    /// 1-based line number.
    pub line: usize,
    /// Chained attribute calls (e.g., ["fontSize", "fontColor"]).
    pub attributes: Vec<String>,
}

/// Known ArkUI declarative built-in UI components and control-flow builders.
pub const ARKUI_COMPONENTS: &[&str] = &[
    "Column",
    "Row",
    "Stack",
    "Flex",
    "List",
    "ListItem",
    "Grid",
    "GridItem",
    "GridRow",
    "GridCol",
    "Scroll",
    "Tabs",
    "TabContent",
    "Text",
    "Span",
    "Image",
    "ImageSpan",
    "SymbolGlyph",
    "Button",
    "TextInput",
    "Checkbox",
    "Radio",
    "Toggle",
    "Slider",
    "Progress",
    "Divider",
    "Blank",
    "Navigation",
    "NavRouter",
    "NavDestination",
    "NavPathStack",
    "Menu",
    "MenuItem",
    "Swiper",
    "Video",
    "Web",
    "Canvas",
    "Clock",
    "Calendar",
    "AlphabetIndexer",
    "SideBarContainer",
    "Panel",
    "AlertDialog",
    "ActionSheet",
    "Toast",
    "LoadingProgress",
    "Marquee",
    "RichEditor",
    "Search",
    "Select",
    "Counter",
    "Rating",
    "Stepper",
    "TimePicker",
    "DatePicker",
    "TextPicker",
    "DataPanel",
    "Gauge",
    "QRCode",
    "Shape",
    "Path",
    "Circle",
    "Rect",
    "Ellipse",
    "Polyline",
    "Polygon",
    "Line",
    "Arc",
    "WaterFlow",
    "RelativeContainer",
    "Refresh",
    "ForEach",
    "LazyForEach",
];

/// 判断名称是否为 ArkUI 内置声明式组件，避免误匹配或作为用户自定义调用边输出。
pub fn is_arkui_builtin_component(name: &str) -> bool {
    ARKUI_COMPONENTS.contains(&name)
}

/// 从代码片段中提取按出现顺序去重的 ArkUI 内置组件调用名（跳过注释与字符串字面量）。
pub fn extract_arkui_calls_from_slice(slice: &str) -> Vec<String> {
    let bytes = slice.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut in_block_comment = false;
    let mut quote: Option<u8> = None;
    let mut found = Vec::new();

    while i < len {
        let b = bytes[i];
        if in_block_comment {
            if b == b'*' && i + 1 < len && bytes[i + 1] == b'/' {
                in_block_comment = false;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if let Some(q) = quote {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            in_block_comment = true;
            i += 2;
            continue;
        }
        if matches!(b, b'\'' | b'"' | b'`') {
            quote = Some(b);
            i += 1;
            continue;
        }
        if b.is_ascii_alphabetic() || b == b'_' {
            // 跳过 `.method()` 链式属性调用，避免把 `.Row()` 等误当成组件构造。
            let is_member_access = i > 0 && bytes[i - 1] == b'.';
            let start = i;
            i += 1;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            if is_member_access {
                continue;
            }
            let ident = &slice[start..i];
            if !is_arkui_builtin_component(ident) {
                continue;
            }
            let mut j = i;
            while j < len && (bytes[j] == b' ' || bytes[j] == b'\t') {
                j += 1;
            }
            if j < len && bytes[j] == b'(' && !found.iter().any(|x| x == ident) {
                found.push(ident.to_string());
            }
            continue;
        }
        i += 1;
    }

    found
}
