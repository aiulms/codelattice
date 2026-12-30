pub mod builder;
pub mod component;
pub mod state;
pub mod ui;

pub use builder::{extract_arkts_decorated_fns, ArkTsDecoratedFn, ArkTsDecoratedFnKind};
pub use component::{extract_components_from_source, ArkTsComponent, ArkTsComponentMethod};
pub use state::{is_state_decorator, normalize_decorator_name, ArkTsStateProperty};
pub use ui::{is_arkui_builtin_component, ArkTsUiCall};

/// Check whether the ArkTS parser is available at runtime.
pub fn is_arkts_parser_available() -> bool {
    cfg!(feature = "tree-sitter-arkts")
}
