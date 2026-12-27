# Closure Review: Performance, Peak RSS & 65K Call-Site Index Cap Optimization

Date: 2026-12-27
Baseline Commit: `17a028f9`
Governance: `AGENTS.md` + `docs/plans/codelattice-orchestration-rules.md`
Worker / Review Pipeline: Claude Code `k3.2-flash` (`~/.claude/profiles/kimi-k3.2-flash-1m.json`, `--effort max`) primary workers + Codex `gpt-6.3-astra` (`max`, non-read-only) reviewer + 1 surgical `gpt-6.3-astra` (`medium`, non-read-only) escalation for Track A test-hook observability.

## 1. Delivered Capabilities

1. **Track A — Cangjie Analysis Engine Speedup & Memory Hygiene (`crates/cangjie/`)**:
   - **`extractors/symbol.rs`**: Compiled `SYMBOL_QUERY` cached once per process in `std::sync::OnceLock` (eliminates 1,138 redundant `ts_query_new` compilations per CJGUI run).
   - **`extractors/references/receiver.rs` & `references.rs`**: Added per-file read-only `FileScopeCache` (top-level `variableDeclaration` set, shared `Rc<HashSet<String>>` transitive `type_members`/`extend_members` by node ID, precomputed per-block/lambda/matchCase declaration indexes + memoized `local_value`/`assignment_in_block`) bound via a 100% safe `Rc` TLS stack (`with_scope_cache`, zero `unsafe`, panic/out-of-order-drop safe).
   - **`graph/pipeline.rs`**:
     - Enabled bounded parallel parsing (`std::thread::scope`, zero new crate dependencies) even when `FileStore` is attached, using a dynamic `cursor` batcher that stops at any pending budget boundary so every file is read at most once, skipped files are never read, and admission/failure/load/save ordering matches serial byte-for-byte.
     - Parallelized `extract_with_facts` across cache-miss/rebound files in bounded chunks with deterministic merge order and immediate `Tree`/`source` drop after each file finishes.
     - Updated `AnalysisLimits::default().max_parallel_parses` from `1` to `available_parallelism().clamp(1, 8)` (still overridable `1..=16` via `CODELATTICE_CJ_MAX_PARALLEL_PARSES`).
   - **`graph/package_calls.rs`**: Added `type_nodes_by_pkg` secondary index for O(1) qualified type lookup in `resolve_type_reference`.
   - **`tests/parallel_pipeline_equivalence.rs` + `pipeline::tests::budget_read_attempts_per_path`**: Byte-for-byte serial vs parallel parity (cold/warm/rebind), determinism, exact per-path read-attempt assertions (`[1, 1]` and `[1, 1, 0]` under `max_total_bytes` and `max_memory_bytes` independently), and accurate `parallel_parses_used` accounting (`0` on warm reuse/read failure, `1` on malformed parse).
2. **Track B — MCP Hot-Path Speedup, Bounded Memory & 262K Index Cap (`crates/cli/src/mcp_server/`)**:
   - **`mcp_server/scoped_cache.rs` (new submodule)**: Zero-allocation `path_matches_prefix` & `boundary_excludes_node`, no-op fast path returning `Arc::clone(&result)` without deep-cloning 108 MiB JSON when nothing is excluded, single-pass filtered `Value` construction when paths are excluded, and bounded LRU `ScopedViewCache` with `Weak` + `Arc::ptr_eq` ABA-safe baseline checks.
   - **`mcp_server/memory.rs` & `memory_tests.rs`**: `IdleTimer::tick` clears `scoped_views` on idle; `trim` removes scoped views tied to evicted bases; `estimate_scoped_view_bytes` accounts for derived JSON/containers inside the 256 MiB cache budget without double-counting shared baseline `Arc`s.
   - **`mcp_server/call_evidence.rs` & `unbound.rs`**: Raised default `DEFAULT_SITE_LIMIT` and `CODELATTICE_CJ_UNBOUND_LIMIT` from `65,536` to `262,144` (env-overridable), changed `site_member` to return `Option<&str>` (eliminating 88K per-site heap `String` allocations), and borrowed `additionalCallerOffsets` instead of cloning.
   - **`mcp_server.rs`**: Minimal delegation hooks only (`+54/-19` lines, zero new top-level MCP tools, single-file freeze respected).

## 2. Stage 0 vs Stage N Apples-to-Apples Release Benchmark (Read-Only CJGUI `/Users/jiangxuanyang/Desktop/cangjie/runtime/cjgui`)

Binary: `target/release/codelattice` (8 language features), isolated temp `CODELATTICE_CACHE_DIR`, `1,138` `.cj` files / `2` packages / `23,463` nodes / `41,229` edges / `88,027` unresolved call sites.

| Metric | Stage 0 Baseline (`17a028f9`) | Stage N (After) | Improvement / Parity |
|---|---:|---:|---|
| CLI `analyze` wall time (cold) | `14.590s` | **`7.646s`** | **1.91× faster (-47.6%)** |
| CLI `analyze` peak RSS | `2259.6 MiB` | `2224.8 MiB` | `-34.8 MiB` (downstream `package_calls` JSON/facts now dominates RSS) |
| MCP cold `search` (`bindRangeTextSession`) | `16.956s` | **`9.323s`** | **1.82× faster (-45.0%)** |
| MCP hot `impact` (`compact=false`, 3 runs) | `1.759s / 1.860s / 1.729s` | **`0.877s / 0.853s / 0.884s`** | **~2.05× faster (-51%)** |
| MCP hot `impact` (`compact=true`, 3 runs) | `1.725s / 1.734s / 1.726s` | **`0.845s / 0.859s / 0.857s`** | **~2.03× faster (-50%)** |
| MCP `unboundOnly` pagination (pages 0..2) | `0.327s / 0.319s / 0.315s` | **`0.321s / 0.314s / 0.300s`** | Preserved / slightly faster |
| `callSiteIndexLimited` (`88,027` sites) | **Triggered (`65,536 / 88,027`), `excluded: null`** | **`null` (0 truncation), `excluded: 1`** | **Cap wall eliminated** |
| `bindRangeTextSession` soundness & graph | `confirmed=0 / cand=4 / unattr=92 / 0 dangling` | `confirmed=0 / cand=4 / unattr=92 / 0 dangling` | **100% identical** |
| Synthetic 12K-fn × 8-boundary idle memory (`review_b2`) | `428.7 MiB` peak / `377.3 MiB` leaked at idle | **`224.38 MiB` bounded peak / `31 KiB` live heap at idle** | **Idle leak eliminated** |

## 3. Multi-Model Audit & Verification Closure

- **Track B**: `k3.2-flash (max)` Wave 1 → `gpt-6.3-astra (max)` `review_b1` (`REWORK`, 2 memory-accounting items) → `k3.2-flash (max)` Rework 1 → `gpt-6.3-astra (max)` `review_b2` (**`VERDICT: PASS`**).
- **Track A**: `k3.2-flash (max)` Wave 1 → `review_a1` (`REWORK`, 3 items) → `k3.2-flash (max)` Rework 1 → `review_a2` (`REWORK`, 2 `pipeline.rs` items) → `k3.2-flash (max)` Rework 2 → `review_a3` (`REWORK`, 1 test-hook observability item; production code verified clean) → `gpt-6.3-astra (medium)` Escalation A4 → `gpt-6.3-astra (max)` `review_a4` (**`VERDICT: PASS`**).
- **Integrated Workspace Verification**:
  - `cargo fmt --check` & `git diff --check`: **PASS**
  - `cargo test -p gitnexus-cangjie --features tree-sitter-cangjie`: **352 passed, 0 failed, 1 ignored**
  - `cargo test -p gitnexus-cangjie` (no-feature): **107 passed, 0 failed**
  - `cargo test -p gitnexus-rust-core-cli --features <all-8> --lib --test call_evidence_report --test change_compare --test cangjie_editor_regressions --test project_scope_contract`: **187 passed, 0 failed** (147 + 12 + 7 + 13 + 8)
  - `scripts/codelattice-mcp-memory-smoke.py target/release/codelattice`: **PASS** (`idle`: `entryCount=0`, `processEstimatedBytes=0`, live heap `112 KiB`; persistent hits on resume/restart)
  - `scripts/codelattice-precommit-check.sh`: **PASS (exit 0)**
  - Native `detect-changes`: reported **`risk: critical`** (`13` tracked files, `100` changed symbols, `17` affected projects — expected structural fan-out from `crates/cli/src/mcp_server.rs` + `crates/cangjie/`). Paused before commit/push per `AGENTS.md` governance rule.

## 4. Honest Remaining Follow-Ups

1. **CLI `analyze` peak RSS (`2224.8 MiB`) and MCP steady RSS on 108 MiB CJGUI JSON (`~2.3 GiB`)**: Because `unresolvedCalls` alone accounts for `33.18 MiB` of serialized JSON (`88,027` sites) and `package_calls::resolve` + `serde_json::Value` graph materialization dominate peak memory, bringing peak RSS down below `1 GiB` requires a separate compact/typed internal representation milestone (replacing intermediate `serde_json::Value` maps in `cangjie/graph` and `McpCache`).
2. **Remaining ~0.85s hot `impact` latency on CJGUI**: With `scope_analysis_result` double-clone eliminated, remaining time is genuine per-request work (`source_schedule` filesystem stat freshness scan + `impact_evidence` + `doc_scanner` + `ffi` + 112 KB response serialization). Further speedup would require an incremental/stat-cached freshness or evidence memoization pass.
