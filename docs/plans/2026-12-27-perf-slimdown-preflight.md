# Preflight: Performance, Peak RSS & 65K Call-Site Index Cap Optimization

Date: 2026-12-27
Owner: CodeLattice
Governance: `AGENTS.md` + `docs/plans/codelattice-orchestration-rules.md`
Worker Model Override (User Requested): Claude Code `k3.2-flash` (`~/.claude/profiles/kimi-k3.2-flash-1m.json`, `--effort max`)
Reviewer / Escalation: Codex CLI `gpt-6.3-astra` (`max` review / `medium` escalation, non-read-only)

## 1. Objective & Empirically Measured Stage 0 Baseline

CPU sampling (`sample` 1ms) and memory benchmarking on strictly read-only CJGUI (`/Users/jiangxuanyang/Desktop/cangjie/runtime/cjgui`, `1,138` `.cj` files, `2` packages, `23,463` nodes, `41,229` edges, `88,027` unresolved call sites) using `target/release/codelattice` (8 language features, commit `17a028f9`) established the following Stage 0 baseline:

| Metric | Stage 0 Baseline (HEAD `17a028f9`) | Target Direction |
|---|---:|---|
| CLI `analyze` wall time (cold cache) | `14.590s` | **≤ 5.0s** (parallel parse + parallel `extract_with_facts` + cached query + O(1) receiver lookup) |
| CLI `analyze` peak RSS | `2259.6 MiB` | **Substantial drop** (drop AST `Tree` & `source` promptly; avoid holding all trees simultaneously) |
| MCP cold `search` (`bindRangeTextSession`) | `16.956s` | Follow cold `analyze` speedup |
| MCP hot `impact` (`compact=false`, 3 runs) | `1.759s / 1.860s / 1.729s` | **≤ 0.40s** (eliminate double-clone of 108 MiB `Value` + cache scoped view) |
| MCP hot `impact` (`compact=true`, 3 runs) | `1.725s / 1.734s / 1.726s` | **≤ 0.40s** |
| MCP `unboundOnly` pagination (pages 0..2) | `0.327s / 0.319s / 0.315s` | Preserve or improve |
| MCP steady RSS after queries | `2120.8 MiB` | **Substantial drop** (eliminate 400–600 MiB transient clone churn) |
| `callSiteIndexLimited` on CJGUI (`88,027` sites) | **Triggered (`65,536 / 88,027`), `excluded: null`** | **Eliminated (`262,144` default cap; `excluded` exact & non-null)** |
| `bindRangeTextSession` soundness | `confirmed=0 / cand=4 / unattr=92 / 0 FP / 0 dangling` | **100% identical semantics (zero regression)** |

## 2. Profile-Verified Root Causes

### Track A — Cangjie Engine (`crates/cangjie/`)
1. **Per-file `tree_sitter::Query::new` recompilation (`extractors/symbol.rs:353`)**:
   - Recompiles constant `SYMBOL_QUERY` on every single file (`1,138` times), spending `639ms` (13.4% of early CPU samples).
   - Fix: Cache compiled `tree_sitter::Query` in `std::sync::OnceLock` (zero new dependencies).
2. **Parallel parsing bypassed whenever `FileStore` is present (`graph/pipeline.rs:337`)**:
   - `if store.is_none() && limits.max_parallel_parses > 1` forces single-threaded parsing for CLI `analyze` and MCP cold start (both pass `DiskFileStore`).
   - Fix: Support parallel parsing for cache-miss files even when `store.is_some()`, preserving exact admission order (`max_file_bytes`, `max_total_bytes`, `max_memory_bytes`), deterministic merge order, and `ReuseStats`.
3. **Single-threaded `extract_with_facts` + retaining all AST `Tree`s (`graph/pipeline.rs:596-650`)**:
   - Reference & fact extraction runs single-threaded across all 1,138 files (~7s), while holding all `tree_sitter::Tree`s in `parsed: BTreeMap<PathBuf, ParsedFile>` simultaneously (driving peak RSS to `2,259.6 MiB`).
   - Fix: Run `extract_with_facts` across cache-miss/rebound files in bounded parallel batches using `std::thread::scope` (respecting `limits.max_parallel_parses`, zero new dependencies), extract imports during parse so cached files drop `Tree` immediately, and drop each file's `Tree` & `source` immediately once its references/facts are extracted and persisted.
4. **O(N²) AST ancestor/sibling walks in `extractors/references/receiver.rs`**:
   - Late-phase CPU profile showed `extract_with_facts::walk` consuming **71% of CPU**, dominated by `ts_node__child` (`1,318ms`), `ts_node_child_iterator_next` (`787ms`), `ts_node_child_with_descendant` (`371ms`), and `ts_node__prev_sibling` (`110ms`).
   - Every call site (`88,027` sites) repeatedly scans `translationUnit` top-level declarations, enclosing class/struct/interface/extend bodies, and preceding block siblings.
   - Fix: Precompute per-file read-only lookup structures (e.g. `FileScopeCache`: top-level `variableDeclaration` names, per-type/extend node member sets, per-block statement declaration summaries) once per AST before `walk`, keeping exact scoping/shadowing/reassignment semantics.
5. **Linear scan in `graph/package_calls.rs::resolve_type_reference`**:
   - Scans all `type_nodes` entries linearly for qualified type references (`pkg.Type`).
   - Fix: Index `type_nodes_by_pkg: HashMap<(&str, &str), Vec<&GraphNode>>` for O(1) lookup.

### Track B — MCP Hot Path, Memory Churn & 65K Cap (`crates/cli/src/mcp_server/`)
1. **Un-cached double-clone of 108 MiB `serde_json::Value` in `get_scoped_analysis` (`mcp_server.rs:6110`, `7077`, `7321`, `28572`)**:
   - Every hot `impact` call runs `boundary.scope_analysis_result(&result)` which deep-clones the entire 108 MiB `result` JSON, clones `nodes` again, clones `edges` again, allocates 11 `String`s per node in `excludes_node`, and calls `format!("{prefix}/")` + `format!("/{prefix}/")` in `workspace_evidence_path_matches_prefix` (`314ms` in `StrSearcher::new` + `108ms` in `alloc::fmt::format`), then rebuilds `GraphView::scoped_to(&boundary)` over all 23,463 nodes and 41,229 edges.
   - Fix:
     - Rewrite `workspace_evidence_path_matches_prefix` and `excludes_node` to be zero-allocation (`&str` byte/segment matching, no `format!`, no `Vec<String>`).
     - Add a no-op fast path: when `boundary` excludes zero nodes/diagnostics in `gv`, reuse `Arc::clone(&result)` and `gv.clone_shallow()` with `source_boundary = Some(boundary)` — zero deep-clone!
     - When `boundary` does exclude nodes, build the filtered graph `Value` in a single pass without cloning the full `result` twice.
     - Add a bounded `ScopedViewCache` (in new submodule `crates/cli/src/mcp_server/scoped_cache.rs`, keeping `mcp_server.rs` edits minimal) keyed by `(root, language, source_fingerprint, boundary_key)` and cleared on `McpCache` invalidation/eviction. Freshness checks remain strictly intact!
2. **`callSiteIndexLimited` 65,536 cap hit on CJGUI (`88,027` sites)**:
   - `CallSiteIndex::DEFAULT_SITE_LIMIT` (`call_evidence.rs:16`) and `CODELATTICE_CJ_UNBOUND_LIMIT` default (`unbound.rs:170`) are both `65,536`. Each `SiteRef` is only 16 bytes (`Arc<Value>` + `usize`).
   - Fix: Raise both defaults to `262,144` (~4 MiB for 256K sites, env-overridable, update `(262144 default)` text in `call_evidence.rs:3038`), and optimize `site_member(site) -> Option<&str>` in `CallSiteIndex::build` to eliminate 88,027 per-site heap `String` allocations. Also borrow `additionalCallerOffsets` instead of cloning in `call_evidence.rs:1745`.

## 3. Risks & Mitigations

- **Determinism risk (Track A parallel execution)**: Parallel worker results MUST be merged strictly in `project.source_files` order, and graph nodes/edges/diagnostics must remain byte-for-byte deterministic across two runs.
- **Soundness risk (Track A receiver caching)**: Any caching of `receiver.rs` scoping/shadowing/reassignment MUST preserve 100% exact behavior on nested blocks, closures, destructuring patterns, `inout` mutations, `if let`/`while let`/`match`/`catch` bindings, and `open`/`abstract`/`sealed` guards. All `closed_receiver_binding` + `call_evidence` + `graph_contract` tests must pass unchanged.
- **Staleness / cross-boundary leakage risk (Track B scoped cache)**: `ScopedViewCache` MUST include `source_fingerprint` AND canonicalized `boundary` key (`excluded_prefixes` + `project_scope`), MUST run AFTER `cache.get_or_analyze` freshness check, MUST be cleared on cache clear/eviction/invalidation, and MUST be bounded (e.g. max 8 entries) so RSS never grows unbounded.
- **Single-file freeze (`crates/cli/src/mcp_server.rs`)**: New caching/matching helpers go into `crates/cli/src/mcp_server/scoped_cache.rs`; `mcp_server.rs` receives only minimal delegation edits and zero new top-level MCP tools.
- **Zero new crate dependencies**: Track A uses `std::sync::OnceLock` and `std::thread::scope` (no `rayon` added to `crates/cangjie/Cargo.toml`).
