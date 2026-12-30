//! GitNexus Go 语言适配器。
//!
//! 基于 `tree-sitter-go` 提取 Go 包、函数、方法（含值/指针接收者）、结构体嵌入、
//! 接口、import 以及调用图与 `callEvidence.v1` 未确认/歧义证据；不调用 `go` 工具链。

pub mod extractors;
pub mod graph;
pub mod module_resolution;
pub mod project;

pub use extractors::{
    extract_go_file, is_common_go_method, is_go_builtin, is_go_parser_available, is_go_stdlib_pkg,
    GoCall, GoExtraction, GoImport, GoSymbol, GoSymbolKind, GoVisibility,
};
#[cfg(feature = "tree-sitter-go")]
pub use extractors::{extract_go_file_with_parser, try_init_go_parser};
pub use graph::{build_go_graph, GoEdgeKind, GoGraphEdge, GoGraphNode, GoGraphOutput, GoNodeKind};
pub use module_resolution::{pkg_rel_dir_for_file, GoImportKind, GoPackageIndex};
pub use project::{
    find_go_project_root, find_go_project_root_explicit, list_go_source_files, parse_go_mod,
    GoModuleManifest, GoProject, GoProjectKind,
};
