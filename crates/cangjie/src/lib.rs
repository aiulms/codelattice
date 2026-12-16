pub mod diagnostics;
pub mod extractors;
pub mod graph;
pub mod manifest;
pub mod project;
pub mod subprocess;

// Re-export key types for convenience
pub use diagnostics::{CangjieDiagnostic, DiagnosticSeverity};
pub use extractors::{
    parse_import_targets, parse_named_import_candidates, resolve_import_target, CangjieImport,
    CangjieReference, CangjieSymbol, CangjieSymbolKind, CangjieVisibility, ImportCandidate,
    ImportVisibility, PackageAlias, ReferenceKind, ResolutionKind, ResolvedImport,
    VisibilitySource,
};
pub use manifest::{
    active_members, load_cjpm_manifest, parse_cjpm_lock, parse_cjpm_toml, path_dependencies,
    resolve_path_dependency, resolve_workspace_manifest, CangjieDependency, CangjieManifest,
    CangjieManifestError, CangjiePackage, CangjieWorkspace, CjpmLock, CjpmLockEntry,
    WorkspaceManifest,
};
pub use project::{
    build_project_model, build_project_model_with_consumer_scopes,
    build_project_model_with_options, discover_project_source_files, discover_source_files,
    find_project_root, list_source_files, CangjiePackageInfo, CangjiePackageOrigin, CangjieProject,
    CangjieProjectOptions, CangjieUnindexedConsumer, CjDiscovery, CjDiscoveryError,
    CONSUMER_SCOPES_ENV, CONSUMER_SCOPE_DIRS, DEFAULT_EXCLUDED_DIRS, TEST_FAIL_READ_DIR_ENV,
};
