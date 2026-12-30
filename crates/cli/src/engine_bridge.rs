//! Engine bridge — connect existing run_*_analysis() functions
//! to the Analysis Engine 1.3 LanguageAdapter trait.
//!
//! Adapters wrap project-level analysis functions. The engine
//! manages parallelism at the workspace level (multi-project).
//! File-level parallelism will come with deeper adapter refactoring.

use gitnexus_analysis_engine::adapter::{
    AdapterCapabilities, CallEntry, FileUnit, ImportEntry, ImportOutput, LanguageAdapter,
    ParseOutput, ReferenceOutput, SymbolEntry, SymbolOutput,
};
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

// ═══════════════════════════════════════════════════════════════
// Helper: run project analysis and extract results
// ═══════════════════════════════════════════════════════════════

#[derive(Debug, Clone)]
pub struct ProjectAnalysisRun {
    pub analyze_value: serde_json::Value,
    pub node_count: usize,
    pub edge_count: usize,
    pub symbol_count: usize,
    pub call_edge_count: usize,
    pub analysis_trace: Option<serde_json::Value>,
}

pub(crate) fn graph_counts(
    nodes: &[serde_json::Value],
    edges: &[serde_json::Value],
) -> (usize, usize, usize, usize) {
    let symbol_count = nodes
        .iter()
        .filter(|n| {
            n.get("label").and_then(|v| v.as_str()) == Some("symbol")
                || n.get("kind").and_then(|v| v.as_str()) == Some("symbol")
                || n.get("properties")
                    .and_then(|p| p.get("symbolKind"))
                    .is_some()
        })
        .count();
    let call_edge_count = edges
        .iter()
        .filter(|e| {
            // 仓颉原始图以 kind=calls 序列化；类型引用 uses 仍不计入调用。
            e.get("type").and_then(|v| v.as_str()) == Some("CALLS")
                || e.get("kind").and_then(|v| v.as_str()) == Some("calls")
                || e.get("properties")
                    .and_then(|p| p.get("callKind"))
                    .is_some()
        })
        .count();
    (nodes.len(), edges.len(), symbol_count, call_edge_count)
}

fn source_file_count(nodes: &[serde_json::Value]) -> usize {
    nodes
        .iter()
        .filter(|n| {
            matches!(
                n.get("label").and_then(|v| v.as_str()),
                Some("source-file" | "source")
            ) || matches!(
                n.get("kind").and_then(|v| v.as_str()),
                Some("source-file" | "sourceFile" | "SourceFile")
            ) || n
                .get("properties")
                .and_then(|p| p.get("sourcePath"))
                .is_some_and(|_| {
                    n.get("label").and_then(|v| v.as_str()) == Some("source-file")
                        || n.get("kind").and_then(|v| v.as_str()) == Some("source-file")
                })
        })
        .count()
}

fn coarse_analysis_trace(
    root: &Path,
    language: &str,
    total_ms: u64,
    node_count: usize,
    edge_count: usize,
    symbol_count: usize,
    source_file_count: usize,
    call_edge_count: usize,
) -> serde_json::Value {
    serde_json::json!({
        "schemaVersion": "codelattice.languageAnalysisTrace.v1",
        "language": language,
        "root": root.to_string_lossy(),
        "granularity": "coarse",
        "totalMs": total_ms.max(1),
        "sourceFileCount": source_file_count,
        "symbolCount": symbol_count,
        "callEdgeCount": call_edge_count,
        "nodeCount": node_count,
        "edgeCount": edge_count,
        "stages": {
            "projectAnalysisMs": total_ms.max(1)
        },
        "generatedFrom": {
            "staticAnalysis": true,
            "projectOnceAnalyzer": true,
            "targetCodeExecuted": false,
            "scriptsExecuted": false,
            "runtimeVerified": false
        },
        "notes": [
            "Coarse trace measures project-once wall-clock analysis for this language adapter.",
            "Detailed sub-stage timing is not available yet for this adapter."
        ]
    })
}

/// Run the existing project-level analyzer exactly once and return the analyze
/// shape expected by the MCP facade cache.
///
/// The language adapters in this file intentionally wrap project-level
/// analyzers (`file_granularity=false`). Job workers must not schedule one
/// Symbol task per file for those adapters, otherwise a TypeScript project with
/// 250 files can accidentally run the whole TypeScript analysis 250 times.
pub fn run_project_analysis_once(
    root: &Path,
    language: &str,
) -> Result<ProjectAnalysisRun, String> {
    let analysis_start = Instant::now();
    let normalized = match language.to_lowercase().as_str() {
        "rust" | "rs" => "rust",
        "typescript" | "ts" => "typescript",
        "javascript" | "js" => "javascript",
        "python" | "py" => "python",
        "go" | "golang" => "go",
        "c" => "c",
        "cpp" | "c++" => "cpp",
        "objc" | "objective-c" | "objectivec" => "objc",
        "shell" | "sh" | "bash" | "zsh" => "shell",
        "arkts" | "ets" => "arkts",
        "cangjie" | "cj" => "cangjie",
        other => return Err(format!("No project-level analyzer for language: {other}")),
    };

    let (graph, nodes, edges, mut analysis_trace) = match normalized {
        "rust" => {
            let (graph, nodes, edges, trace) = crate::run_rust_analysis(root)?;
            (
                graph,
                nodes,
                edges,
                trace.map(|t| serde_json::to_value(t).unwrap_or_default()),
            )
        }
        "typescript" => {
            let (graph, nodes, edges, trace) = crate::run_typescript_analysis_with_trace(root)?;
            (graph, nodes, edges, Some(trace))
        }
        "javascript" => {
            let (graph, nodes, edges, trace) = crate::run_javascript_analysis_with_trace(root)?;
            (graph, nodes, edges, Some(trace))
        }
        "python" => {
            let (graph, nodes, edges, trace) = crate::run_python_analysis_with_trace(root)?;
            (graph, nodes, edges, Some(trace))
        }
        "go" => {
            let (graph, nodes, edges, trace) = crate::run_go_analysis_with_trace(root)?;
            (graph, nodes, edges, Some(trace))
        }
        "c" => {
            let (graph, nodes, edges, trace) = crate::run_c_analysis_with_trace(root)?;
            (graph, nodes, edges, Some(trace))
        }
        "cpp" => {
            let (graph, nodes, edges, trace) = crate::run_cpp_analysis_with_trace(root)?;
            (graph, nodes, edges, Some(trace))
        }
        "objc" => {
            let (graph, nodes, edges, trace) = crate::run_objc_analysis_with_trace(root)?;
            (graph, nodes, edges, Some(trace))
        }
        "shell" => {
            let (graph, nodes, edges, trace) = crate::run_shell_analysis_with_trace(root)?;
            (graph, nodes, edges, Some(trace))
        }
        "arkts" => {
            let (graph, nodes, edges, trace) = crate::run_arkts_analysis_with_trace(root)?;
            (graph, nodes, edges, Some(trace))
        }
        "cangjie" => {
            // 预热发布时核对任务开始的源码版本，核对失败仍保留分析报告。
            use gitnexus_analysis_scheduler::AnalysisRequest;
            let fingerprint =
                crate::source_schedule::build_schedule(&AnalysisRequest::new(root, normalized))
                    .ok()
                    .map(|s| s.fingerprint.fingerprint);
            let (graph, nodes, edges, mut trace) = crate::run_cangjie_analysis_with_trace(root)?;
            trace["sourceFingerprint"] = serde_json::json!(fingerprint);
            (graph, nodes, edges, Some(trace))
        }
        _ => unreachable!(),
    };

    let (node_count, edge_count, symbol_count, call_edge_count) = graph_counts(&nodes, &edges);
    let source_file_count = source_file_count(&nodes);
    if analysis_trace.is_none() {
        analysis_trace = Some(coarse_analysis_trace(
            root,
            normalized,
            analysis_start.elapsed().as_millis() as u64,
            node_count,
            edge_count,
            symbol_count,
            source_file_count,
            call_edge_count,
        ));
    }
    let analyze_value = serde_json::json!({
        "language": normalized,
        "root": root.to_string_lossy(),
        "graph": graph,
    });

    Ok(ProjectAnalysisRun {
        analyze_value,
        node_count,
        edge_count,
        symbol_count,
        call_edge_count,
        analysis_trace,
    })
}

// ── File discovery with recursion ────────────────────────────────

fn find_files_recursive(root: &Path, extensions: &[&str], max_depth: usize) -> Vec<String> {
    let mut files = Vec::new();
    if max_depth == 0 {
        return files;
    }
    if let Ok(entries) = std::fs::read_dir(root) {
        for e in entries.flatten() {
            let p = e.path();
            let fname = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            // skip hidden dirs and node_modules/target
            if p.is_dir() && !fname.starts_with('.') && fname != "node_modules" && fname != "target"
            {
                files.extend(find_files_recursive(&p, extensions, max_depth - 1));
            } else if p.is_file() {
                if let Some(ext) = p.extension().and_then(|e| e.to_str()) {
                    if extensions.contains(&ext) {
                        files.push(p.to_string_lossy().to_string());
                    }
                }
            }
        }
    }
    files
}

fn get_rust_project_files(root: &Path) -> Vec<String> {
    find_files_recursive(root, &["rs"], 4)
}

fn get_ts_project_files(root: &Path) -> Vec<String> {
    find_files_recursive(root, &["ts", "tsx"], 4)
}

fn get_js_project_files(root: &Path) -> Vec<String> {
    find_files_recursive(root, &["js", "jsx", "mjs", "cjs"], 4)
}

fn get_py_project_files(root: &Path) -> Vec<String> {
    find_files_recursive(root, &["py"], 4)
}

// ═══════════════════════════════════════════════════════════════
// Rust Adapter
// ═══════════════════════════════════════════════════════════════

pub struct RustEngineAdapter;

impl LanguageAdapter for RustEngineAdapter {
    fn capabilities(&self) -> AdapterCapabilities {
        AdapterCapabilities {
            language: "rust".into(),
            adapter_version: "1.3".into(),
            parser_version: "tree-sitter-rust".into(),
            supports_parse: true,
            supports_symbols: true,
            supports_imports: true,
            supports_references: true,
            supports_calls: true,
            file_granularity: false,
            max_preferred_concurrency: Some(4),
            notes: vec!["Project-level analysis via run_rust_analysis".into()],
        }
    }

    fn discover_files(&self, root: &str) -> Result<Vec<FileUnit>, String> {
        let root_path = Path::new(root);
        let files = get_rust_project_files(root_path);
        Ok(files
            .into_iter()
            .enumerate()
            .map(|(i, p)| FileUnit {
                id: format!("rust:{}", i),
                path: p,
                language: "rust".into(),
                content_hash: Some(format!("rs{:x}", i)),
                size_bytes: 0,
            })
            .collect())
    }

    fn parse_file(&self, _unit: &FileUnit) -> Result<ParseOutput, String> {
        Ok(ParseOutput {
            unit_id: _unit.id.clone(),
            filename: _unit.path.clone(),
            ast_node_count: 0,
            tree_sitter_success: true,
            diagnostics: vec![],
            parse_duration_ms: 0,
        })
    }

    fn extract_symbols(&self, _unit: &FileUnit) -> Result<SymbolOutput, String> {
        // Delegate to project-level analysis, filter for this file
        let path = Path::new(&_unit.path);
        let root = path.parent().unwrap_or(Path::new("."));
        match crate::run_rust_analysis(root) {
            Ok((graph, _, _, _)) => {
                let nodes = graph["nodes"]
                    .as_array()
                    .map(|a| a.as_slice())
                    .unwrap_or(&[]);
                let syms: Vec<SymbolEntry> = nodes
                    .iter()
                    .filter(|n| n["file"].as_str().map(|f| f == _unit.path).unwrap_or(false))
                    .map(|n| SymbolEntry {
                        name: n["name"].as_str().unwrap_or("?").into(),
                        kind: n["kind"].as_str().unwrap_or("symbol").into(),
                        start_line: n
                            .get("startLine")
                            .and_then(|v| v.as_u64())
                            .map(|v| v as usize),
                        end_line: n
                            .get("endLine")
                            .and_then(|v| v.as_u64())
                            .map(|v| v as usize),
                        signature: n["signature"].as_str().map(|s| s.to_string()),
                    })
                    .collect();
                Ok(SymbolOutput {
                    unit_id: _unit.id.clone(),
                    symbol_count: syms.len(),
                    symbols: syms,
                    duration_ms: 0,
                })
            }
            Err(_e) => Ok(SymbolOutput {
                unit_id: _unit.id.clone(),
                symbol_count: 0,
                symbols: vec![],
                duration_ms: 0,
            }),
        }
    }

    fn extract_imports(&self, _unit: &FileUnit) -> Result<ImportOutput, String> {
        let path = Path::new(&_unit.path);
        let root = path.parent().unwrap_or(Path::new("."));
        match crate::run_rust_analysis(root) {
            Ok((graph, _, _, _)) => {
                let edges = graph["edges"]
                    .as_array()
                    .map(|a| a.as_slice())
                    .unwrap_or(&[]);
                let imps: Vec<ImportEntry> = edges
                    .iter()
                    .filter(|e| e["type"].as_str() == Some("IMPORTS"))
                    .map(|e| ImportEntry {
                        source: e["source"].as_str().unwrap_or("?").into(),
                        target: e["target"].as_str().unwrap_or("?").into(),
                        kind: "import".into(),
                        resolved: true,
                    })
                    .collect();
                Ok(ImportOutput {
                    unit_id: _unit.id.clone(),
                    import_count: imps.len(),
                    imports: imps,
                    duration_ms: 0,
                })
            }
            Err(_) => Ok(ImportOutput {
                unit_id: _unit.id.clone(),
                import_count: 0,
                imports: vec![],
                duration_ms: 0,
            }),
        }
    }

    fn extract_references(&self, _unit: &FileUnit) -> Result<ReferenceOutput, String> {
        let path = Path::new(&_unit.path);
        let root = path.parent().unwrap_or(Path::new("."));
        match crate::run_rust_analysis(root) {
            Ok((graph, _, _, _)) => {
                let edges = graph["edges"]
                    .as_array()
                    .map(|a| a.as_slice())
                    .unwrap_or(&[]);
                let calls: Vec<CallEntry> = edges
                    .iter()
                    .filter(|e| e["type"].as_str() == Some("CALLS"))
                    .map(|e| CallEntry {
                        caller: e["source"].as_str().unwrap_or("?").into(),
                        callee: e["target"].as_str().unwrap_or("?").into(),
                        confidence: e
                            .get("properties")
                            .and_then(|p| p["confidence"].as_f64())
                            .unwrap_or(0.5),
                        reason: e
                            .get("properties")
                            .and_then(|p| p["reason"].as_str())
                            .unwrap_or("static-call")
                            .into(),
                    })
                    .collect();
                Ok(ReferenceOutput {
                    unit_id: _unit.id.clone(),
                    call_count: calls.len(),
                    reference_count: 0,
                    calls,
                    duration_ms: 0,
                })
            }
            Err(_) => Ok(ReferenceOutput {
                unit_id: _unit.id.clone(),
                call_count: 0,
                reference_count: 0,
                calls: vec![],
                duration_ms: 0,
            }),
        }
    }
}

// ═══════════════════════════════════════════════════════════════
// TypeScript Adapter
// ═══════════════════════════════════════════════════════════════

pub struct TypeScriptEngineAdapter;

impl LanguageAdapter for TypeScriptEngineAdapter {
    fn capabilities(&self) -> AdapterCapabilities {
        AdapterCapabilities {
            language: "typescript".into(),
            adapter_version: "1.3".into(),
            parser_version: "tree-sitter-typescript".into(),
            supports_parse: true,
            supports_symbols: true,
            supports_imports: true,
            supports_references: true,
            supports_calls: true,
            file_granularity: false,
            max_preferred_concurrency: Some(4),
            notes: vec!["Project-level via run_typescript_analysis".into()],
        }
    }

    fn discover_files(&self, root: &str) -> Result<Vec<FileUnit>, String> {
        let root_path = Path::new(root);
        let files = get_ts_project_files(root_path);
        Ok(files
            .into_iter()
            .enumerate()
            .map(|(i, p)| FileUnit {
                id: format!("ts:{}", i),
                path: p,
                language: "typescript".into(),
                content_hash: Some(format!("ts{:x}", i)),
                size_bytes: 0,
            })
            .collect())
    }

    fn parse_file(&self, _unit: &FileUnit) -> Result<ParseOutput, String> {
        Ok(ParseOutput {
            unit_id: _unit.id.clone(),
            filename: _unit.path.clone(),
            ast_node_count: 0,
            tree_sitter_success: true,
            diagnostics: vec![],
            parse_duration_ms: 0,
        })
    }

    fn extract_symbols(&self, _unit: &FileUnit) -> Result<SymbolOutput, String> {
        let path = Path::new(&_unit.path);
        let root = path.parent().unwrap_or(Path::new("."));
        match crate::run_typescript_analysis(root) {
            Ok((graph, _, _)) => {
                let nodes = graph["nodes"]
                    .as_array()
                    .map(|a| a.as_slice())
                    .unwrap_or(&[]);
                let syms: Vec<SymbolEntry> = nodes
                    .iter()
                    .filter(|n| {
                        n["kind"].as_str() == Some("symbol")
                            && n["properties"]["sourcePath"]
                                .as_str()
                                .map(|sp| {
                                    sp == _unit.path
                                        || _unit.path.ends_with(&format!("/{sp}"))
                                        || _unit.path.ends_with(&format!("\\{sp}"))
                                })
                                .unwrap_or(false)
                    })
                    .map(|n| SymbolEntry {
                        name: n["label"].as_str().unwrap_or("?").into(),
                        kind: n["properties"]["symbolKind"]
                            .as_str()
                            .unwrap_or("symbol")
                            .into(),
                        start_line: n["properties"]["lineStart"].as_u64().map(|l| l as usize),
                        end_line: n["properties"]["lineEnd"].as_u64().map(|l| l as usize),
                        signature: None,
                    })
                    .collect();
                Ok(SymbolOutput {
                    unit_id: _unit.id.clone(),
                    symbol_count: syms.len(),
                    symbols: syms,
                    duration_ms: 0,
                })
            }
            Err(_) => Ok(SymbolOutput {
                unit_id: _unit.id.clone(),
                symbol_count: 0,
                symbols: vec![],
                duration_ms: 0,
            }),
        }
    }

    fn extract_imports(&self, _unit: &FileUnit) -> Result<ImportOutput, String> {
        let path = Path::new(&_unit.path);
        let root = path.parent().unwrap_or(Path::new("."));
        match crate::run_typescript_analysis(root) {
            Ok((graph, _, _)) => {
                let edges = graph["edges"]
                    .as_array()
                    .map(|a| a.as_slice())
                    .unwrap_or(&[]);
                let imps: Vec<ImportEntry> = edges
                    .iter()
                    .filter(|e| e["type"].as_str() == Some("IMPORTS"))
                    .map(|e| ImportEntry {
                        source: e["source"].as_str().unwrap_or("?").into(),
                        target: e["target"].as_str().unwrap_or("?").into(),
                        kind: "import".into(),
                        resolved: true,
                    })
                    .collect();
                Ok(ImportOutput {
                    unit_id: _unit.id.clone(),
                    import_count: imps.len(),
                    imports: imps,
                    duration_ms: 0,
                })
            }
            Err(_) => Ok(ImportOutput {
                unit_id: _unit.id.clone(),
                import_count: 0,
                imports: vec![],
                duration_ms: 0,
            }),
        }
    }

    fn extract_references(&self, _unit: &FileUnit) -> Result<ReferenceOutput, String> {
        Ok(ReferenceOutput {
            unit_id: _unit.id.clone(),
            call_count: 0,
            reference_count: 0,
            calls: vec![],
            duration_ms: 0,
        })
    }
}

// ═══════════════════════════════════════════════════════════════
// JavaScript Adapter
// ═══════════════════════════════════════════════════════════════

pub struct JavaScriptEngineAdapter;

impl LanguageAdapter for JavaScriptEngineAdapter {
    fn capabilities(&self) -> AdapterCapabilities {
        AdapterCapabilities {
            language: "javascript".into(),
            adapter_version: "1.3".into(),
            parser_version: "tree-sitter-typescript".into(),
            supports_parse: true,
            supports_symbols: true,
            supports_imports: true,
            supports_references: true,
            supports_calls: true,
            file_granularity: false,
            max_preferred_concurrency: Some(4),
            notes: vec!["Project-level via run_javascript_analysis".into()],
        }
    }

    fn discover_files(&self, root: &str) -> Result<Vec<FileUnit>, String> {
        let root_path = Path::new(root);
        let files = get_js_project_files(root_path);
        Ok(files
            .into_iter()
            .enumerate()
            .map(|(i, p)| FileUnit {
                id: format!("js:{}", i),
                path: p,
                language: "javascript".into(),
                content_hash: Some(format!("js{:x}", i)),
                size_bytes: 0,
            })
            .collect())
    }

    fn parse_file(&self, _unit: &FileUnit) -> Result<ParseOutput, String> {
        Ok(ParseOutput {
            unit_id: _unit.id.clone(),
            filename: _unit.path.clone(),
            ast_node_count: 0,
            tree_sitter_success: true,
            diagnostics: vec![],
            parse_duration_ms: 0,
        })
    }

    fn extract_symbols(&self, _unit: &FileUnit) -> Result<SymbolOutput, String> {
        let path = Path::new(&_unit.path);
        let root = path.parent().unwrap_or(Path::new("."));
        match crate::run_javascript_analysis(root) {
            Ok((graph, _, _)) => {
                let nodes = graph["nodes"]
                    .as_array()
                    .map(|a| a.as_slice())
                    .unwrap_or(&[]);
                let syms: Vec<SymbolEntry> = nodes
                    .iter()
                    .filter(|n| {
                        n["kind"].as_str() == Some("symbol")
                            && n["properties"]["sourcePath"]
                                .as_str()
                                .map(|sp| {
                                    sp == _unit.path
                                        || _unit.path.ends_with(&format!("/{sp}"))
                                        || _unit.path.ends_with(&format!("\\{sp}"))
                                })
                                .unwrap_or(false)
                    })
                    .map(|n| SymbolEntry {
                        name: n["label"].as_str().unwrap_or("?").into(),
                        kind: n["properties"]["symbolKind"]
                            .as_str()
                            .unwrap_or("symbol")
                            .into(),
                        start_line: n["properties"]["lineStart"].as_u64().map(|l| l as usize),
                        end_line: n["properties"]["lineEnd"].as_u64().map(|l| l as usize),
                        signature: None,
                    })
                    .collect();
                Ok(SymbolOutput {
                    unit_id: _unit.id.clone(),
                    symbol_count: syms.len(),
                    symbols: syms,
                    duration_ms: 0,
                })
            }
            Err(_) => Ok(SymbolOutput {
                unit_id: _unit.id.clone(),
                symbol_count: 0,
                symbols: vec![],
                duration_ms: 0,
            }),
        }
    }

    fn extract_imports(&self, _unit: &FileUnit) -> Result<ImportOutput, String> {
        let path = Path::new(&_unit.path);
        let root = path.parent().unwrap_or(Path::new("."));
        match crate::run_javascript_analysis(root) {
            Ok((graph, _, _)) => {
                let edges = graph["edges"]
                    .as_array()
                    .map(|a| a.as_slice())
                    .unwrap_or(&[]);
                let imps: Vec<ImportEntry> = edges
                    .iter()
                    .filter(|e| e["type"].as_str() == Some("IMPORTS"))
                    .map(|e| ImportEntry {
                        source: e["source"].as_str().unwrap_or("?").into(),
                        target: e["target"].as_str().unwrap_or("?").into(),
                        kind: "import".into(),
                        resolved: true,
                    })
                    .collect();
                Ok(ImportOutput {
                    unit_id: _unit.id.clone(),
                    import_count: imps.len(),
                    imports: imps,
                    duration_ms: 0,
                })
            }
            Err(_) => Ok(ImportOutput {
                unit_id: _unit.id.clone(),
                import_count: 0,
                imports: vec![],
                duration_ms: 0,
            }),
        }
    }

    fn extract_references(&self, _unit: &FileUnit) -> Result<ReferenceOutput, String> {
        Ok(ReferenceOutput {
            unit_id: _unit.id.clone(),
            call_count: 0,
            reference_count: 0,
            calls: vec![],
            duration_ms: 0,
        })
    }
}

// ═══════════════════════════════════════════════════════════════
// Python Adapter
// ═══════════════════════════════════════════════════════════════

pub struct PythonEngineAdapter;

impl LanguageAdapter for PythonEngineAdapter {
    fn capabilities(&self) -> AdapterCapabilities {
        AdapterCapabilities {
            language: "python".into(),
            adapter_version: "1.3".into(),
            parser_version: "tree-sitter-python".into(),
            supports_parse: true,
            supports_symbols: true,
            supports_imports: true,
            supports_references: true,
            supports_calls: true,
            file_granularity: false,
            max_preferred_concurrency: Some(4),
            notes: vec!["Project-level via run_python_analysis".into()],
        }
    }

    fn discover_files(&self, root: &str) -> Result<Vec<FileUnit>, String> {
        let root_path = Path::new(root);
        let files = get_py_project_files(root_path);
        Ok(files
            .into_iter()
            .enumerate()
            .map(|(i, p)| FileUnit {
                id: format!("py:{}", i),
                path: p,
                language: "python".into(),
                content_hash: Some(format!("py{:x}", i)),
                size_bytes: 0,
            })
            .collect())
    }

    fn parse_file(&self, _unit: &FileUnit) -> Result<ParseOutput, String> {
        Ok(ParseOutput {
            unit_id: _unit.id.clone(),
            filename: _unit.path.clone(),
            ast_node_count: 0,
            tree_sitter_success: true,
            diagnostics: vec![],
            parse_duration_ms: 0,
        })
    }

    fn extract_symbols(&self, _unit: &FileUnit) -> Result<SymbolOutput, String> {
        let path = Path::new(&_unit.path);
        let root = path.parent().unwrap_or(Path::new("."));
        match crate::run_python_analysis(root) {
            Ok((graph, _, _)) => {
                let nodes = graph["nodes"]
                    .as_array()
                    .map(|a| a.as_slice())
                    .unwrap_or(&[]);
                let syms: Vec<SymbolEntry> = nodes
                    .iter()
                    .filter(|n| {
                        n["kind"].as_str() == Some("symbol")
                            && n["properties"]["sourcePath"]
                                .as_str()
                                .map(|sp| {
                                    sp == _unit.path
                                        || _unit.path.ends_with(&format!("/{sp}"))
                                        || _unit.path.ends_with(&format!("\\{sp}"))
                                })
                                .unwrap_or(false)
                    })
                    .map(|n| SymbolEntry {
                        name: n["label"].as_str().unwrap_or("?").into(),
                        kind: n["properties"]["symbolKind"]
                            .as_str()
                            .unwrap_or("symbol")
                            .into(),
                        start_line: n["properties"]["lineStart"].as_u64().map(|l| l as usize),
                        end_line: n["properties"]["lineEnd"].as_u64().map(|l| l as usize),
                        signature: None,
                    })
                    .collect();
                Ok(SymbolOutput {
                    unit_id: _unit.id.clone(),
                    symbol_count: syms.len(),
                    symbols: syms,
                    duration_ms: 0,
                })
            }
            Err(_) => Ok(SymbolOutput {
                unit_id: _unit.id.clone(),
                symbol_count: 0,
                symbols: vec![],
                duration_ms: 0,
            }),
        }
    }

    fn extract_imports(&self, _unit: &FileUnit) -> Result<ImportOutput, String> {
        let path = Path::new(&_unit.path);
        let root = path.parent().unwrap_or(Path::new("."));
        match crate::run_python_analysis(root) {
            Ok((graph, _, _)) => {
                let edges = graph["edges"]
                    .as_array()
                    .map(|a| a.as_slice())
                    .unwrap_or(&[]);
                let imps: Vec<ImportEntry> = edges
                    .iter()
                    .filter(|e| e["type"].as_str() == Some("IMPORTS"))
                    .map(|e| ImportEntry {
                        source: e["source"].as_str().unwrap_or("?").into(),
                        target: e["target"].as_str().unwrap_or("?").into(),
                        kind: "import".into(),
                        resolved: true,
                    })
                    .collect();
                Ok(ImportOutput {
                    unit_id: _unit.id.clone(),
                    import_count: imps.len(),
                    imports: imps,
                    duration_ms: 0,
                })
            }
            Err(_) => Ok(ImportOutput {
                unit_id: _unit.id.clone(),
                import_count: 0,
                imports: vec![],
                duration_ms: 0,
            }),
        }
    }

    fn extract_references(&self, _unit: &FileUnit) -> Result<ReferenceOutput, String> {
        Ok(ReferenceOutput {
            unit_id: _unit.id.clone(),
            call_count: 0,
            reference_count: 0,
            calls: vec![],
            duration_ms: 0,
        })
    }
}

// ═══════════════════════════════════════════════════════════════
// C / C++ Project-once Adapters
// ═══════════════════════════════════════════════════════════════

struct ProjectOnceBridgeAdapter {
    language: &'static str,
    file_prefix: &'static str,
    parser_version: &'static str,
    extensions: &'static [&'static str],
    supports_calls: bool,
    notes: &'static str,
}

impl LanguageAdapter for ProjectOnceBridgeAdapter {
    fn capabilities(&self) -> AdapterCapabilities {
        AdapterCapabilities {
            language: self.language.into(),
            adapter_version: "1.3".into(),
            parser_version: self.parser_version.into(),
            supports_parse: true,
            supports_symbols: true,
            supports_imports: true,
            supports_references: self.supports_calls,
            supports_calls: self.supports_calls,
            file_granularity: false,
            max_preferred_concurrency: Some(4),
            notes: vec![self.notes.into()],
        }
    }

    fn discover_files(&self, root: &str) -> Result<Vec<FileUnit>, String> {
        let root_path = Path::new(root);
        #[cfg(feature = "tree-sitter-cangjie")]
        let files = if self.language == "cangjie" && root_path.join("cjpm.toml").is_file() {
            crate::source_schedule::inputs(root_path)?
                .into_iter()
                .filter(|p| p.extension().is_some_and(|e| e == "cj"))
                .map(|p| p.to_string_lossy().into_owned())
                .collect()
        } else {
            find_files_recursive(root_path, self.extensions, 8)
        };
        #[cfg(not(feature = "tree-sitter-cangjie"))]
        let files = find_files_recursive(root_path, self.extensions, 8);
        Ok(files
            .into_iter()
            .enumerate()
            .map(|(i, p)| FileUnit {
                id: format!("{}:{}", self.file_prefix, i),
                path: p,
                language: self.language.into(),
                content_hash: Some(format!("{}{:x}", self.file_prefix, i)),
                size_bytes: 0,
            })
            .collect())
    }

    fn parse_file(&self, _unit: &FileUnit) -> Result<ParseOutput, String> {
        Ok(ParseOutput {
            unit_id: _unit.id.clone(),
            filename: _unit.path.clone(),
            ast_node_count: 0,
            tree_sitter_success: true,
            diagnostics: vec![],
            parse_duration_ms: 0,
        })
    }

    fn extract_symbols(&self, _unit: &FileUnit) -> Result<SymbolOutput, String> {
        Ok(SymbolOutput {
            unit_id: _unit.id.clone(),
            symbol_count: 0,
            symbols: vec![],
            duration_ms: 0,
        })
    }

    fn extract_imports(&self, _unit: &FileUnit) -> Result<ImportOutput, String> {
        Ok(ImportOutput {
            unit_id: _unit.id.clone(),
            import_count: 0,
            imports: vec![],
            duration_ms: 0,
        })
    }

    fn extract_references(&self, _unit: &FileUnit) -> Result<ReferenceOutput, String> {
        Ok(ReferenceOutput {
            unit_id: _unit.id.clone(),
            call_count: 0,
            reference_count: 0,
            calls: vec![],
            duration_ms: 0,
        })
    }
}

// ═══════════════════════════════════════════════════════════════
// Factory
// ═══════════════════════════════════════════════════════════════

pub fn get_adapter_for_language(language: &str) -> Option<Box<dyn LanguageAdapter>> {
    match language.to_lowercase().as_str() {
        "rust" => Some(Box::new(RustEngineAdapter)),
        "typescript" | "ts" => Some(Box::new(TypeScriptEngineAdapter)),
        "javascript" | "js" => Some(Box::new(JavaScriptEngineAdapter)),
        "python" | "py" => Some(Box::new(PythonEngineAdapter)),
        "go" | "golang" => Some(Box::new(ProjectOnceBridgeAdapter {
            language: "go",
            file_prefix: "go",
            parser_version: "tree-sitter-go",
            extensions: &["go"],
            supports_calls: true,
            notes: "Project-level via run_go_analysis",
        })),
        "c" => Some(Box::new(ProjectOnceBridgeAdapter {
            language: "c",
            file_prefix: "c",
            parser_version: "tree-sitter-c",
            extensions: &["c", "h"],
            supports_calls: true,
            notes: "Project-level via run_c_analysis",
        })),
        "cpp" | "c++" => Some(Box::new(ProjectOnceBridgeAdapter {
            language: "cpp",
            file_prefix: "cpp",
            parser_version: "tree-sitter-cpp",
            extensions: &["cpp", "cxx", "cc", "hpp", "hxx", "hh", "h"],
            supports_calls: true,
            notes: "Project-level via run_cpp_analysis",
        })),
        "objc" | "objective-c" | "objectivec" => Some(Box::new(ProjectOnceBridgeAdapter {
            language: "objc",
            file_prefix: "objc",
            parser_version: "tree-sitter-objc",
            extensions: &["m", "mm", "h"],
            supports_calls: true,
            notes: "Project-level via run_objc_analysis; Objective-C++ (.mm) unsupported",
        })),
        "shell" | "sh" | "bash" | "zsh" => Some(Box::new(ProjectOnceBridgeAdapter {
            language: "shell",
            file_prefix: "shell",
            parser_version: "shell-static",
            extensions: &["sh", "bash", "zsh", "ksh", "bats"],
            supports_calls: true,
            notes: "Project-level via run_shell_analysis",
        })),
        "arkts" | "ets" => Some(Box::new(ProjectOnceBridgeAdapter {
            language: "arkts",
            file_prefix: "arkts",
            parser_version: "tree-sitter-arkts",
            extensions: &["ets"],
            supports_calls: true,
            notes: "Project-level via run_arkts_analysis",
        })),
        "cangjie" | "cj" => Some(Box::new(ProjectOnceBridgeAdapter {
            language: "cangjie",
            file_prefix: "cangjie",
            parser_version: "tree-sitter-cangjie",
            extensions: &["cj"],
            supports_calls: true,
            notes: "Project-level via run_cangjie_analysis",
        })),
        _ => None,
    }
}

/// Run engine-backed analysis: builds plan, executes with chosen executor.
pub fn run_engine_analysis(
    root: &Path,
    language: &str,
    parallel: bool,
) -> Result<serde_json::Value, String> {
    use gitnexus_analysis_engine::dag::{AnalysisPlan, AnalysisStage, AnalysisTask};
    use gitnexus_analysis_engine::executor::{ParallelExecutor, SerialExecutor};

    let adapter = get_adapter_for_language(language)
        .ok_or_else(|| format!("No engine adapter for language: {}", language))?;

    let files = adapter.discover_files(root.to_str().unwrap_or("."))?;
    if files.is_empty() {
        return Ok(serde_json::json!({
            "engine": "1.3",
            "mode": if parallel { "parallel" } else { "serial" },
            "warning": "No source files found",
            "tasks": 0
        }));
    }

    let tasks: Vec<AnalysisTask> = files
        .iter()
        .flat_map(|f| {
            [
                AnalysisStage::Parse,
                AnalysisStage::Symbol,
                AnalysisStage::Import,
                AnalysisStage::Reference,
            ]
            .iter()
            .map(|s| AnalysisTask {
                id: format!("task:{}:{}", s.name(), f.id),
                stage: *s,
                root: root.to_string_lossy().to_string(),
                language: language.to_string(),
                unit_id: f.id.clone(),
                depends_on: vec![],
                cache_key: None,
                parallelizable: s.is_file_parallelizable(),
            })
        })
        .collect();

    let plan = AnalysisPlan {
        schema_version: "codelattice.plan.v1".into(),
        root: root.to_string_lossy().to_string(),
        language: language.to_string(),
        total_tasks: tasks.len(),
        stages: vec![
            AnalysisStage::Parse,
            AnalysisStage::Symbol,
            AnalysisStage::Import,
            AnalysisStage::Reference,
        ],
        parallelizable_tasks: tasks.iter().filter(|t| t.parallelizable).count(),
        tasks,
        estimated_stages: [
            ("parse".into(), files.len()),
            ("symbol".into(), files.len()),
            ("import".into(), files.len()),
            ("reference".into(), files.len()),
        ]
        .into(),
    };

    let result = if parallel {
        let adapter_arc: Arc<dyn LanguageAdapter> = adapter.into();
        ParallelExecutor::new(4).execute(&plan, adapter_arc)
    } else {
        SerialExecutor.execute(&plan, adapter.as_ref())
    };

    Ok(serde_json::json!({
        "engine": "1.3",
        "mode": if parallel { "parallel" } else { "serial" },
        "root": root.to_string_lossy(),
        "language": language,
        "total_tasks": result.total_tasks,
        "completed": result.completed,
        "failed": result.failed,
        "duration_ms": result.total_duration_ms,
        "executor_mode": result.executor_mode,
        "stage_times": result.stage_times,
        "static_analysis_only": true,
        "target_code_executed": false,
    }))
}

#[cfg(test)]
mod tests {
    use super::graph_counts;
    use serde_json::json;

    #[test]
    fn graph_counts_supports_adapter_call_formats_without_counting_uses() {
        let nodes = vec![
            json!({"label": "symbol"}),
            json!({"kind": "symbol", "label": "target"}),
            json!({"kind": "sourceFile"}),
        ];
        let edges = vec![
            json!({"type": "CALLS"}),
            json!({"kind": "calls"}),
            json!({"properties": {"callKind": "direct"}}),
            json!({"kind": "uses"}),
            json!({"type": "USES"}),
            json!({"type": "REFERENCES"}),
        ];
        assert_eq!(graph_counts(&nodes, &edges), (3, 6, 2, 3));
    }
}
