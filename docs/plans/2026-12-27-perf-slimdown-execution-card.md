# Execution Card: Performance, Peak RSS & 65K Index Cap Optimization

Date: 2026-12-27
Preflight: `docs/plans/2026-12-27-perf-slimdown-preflight.md`
Orchestration: `docs/plans/codelattice-orchestration-rules.md` (Primary Workers: Claude Code `k3.2-flash` `max` via `~/.claude/profiles/kimi-k3.2-flash-1m.json`; Reviewer: Codex `gpt-6.3-astra` `max` non-read-only; Escalation: Codex `gpt-6.3-astra` `medium` non-read-only)

## Write Sets (Strictly Disjoint for Parallel Worktrees)

### Track A (`feat/perf-track-a-cangjie-engine`)
- `crates/cangjie/src/extractors/symbol.rs` (`OnceLock<Query>` cache)
- `crates/cangjie/src/extractors/references.rs` (pass per-file `FileScopeCache` into `walk`)
- `crates/cangjie/src/extractors/references/receiver.rs` (`FileScopeCache` + O(1) scoped lookups, 100% behavior-equivalent)
- `crates/cangjie/src/graph/pipeline.rs` (parallel parse with `FileStore`, parallel `extract_with_facts` via `std::thread::scope`, early `Tree`/`source` drop)
- `crates/cangjie/src/graph/package_calls.rs` (`type_nodes_by_pkg` O(1) index)
- `crates/cangjie/tests/**` (determinism, parallel-with-store equivalence, receiver-cache equivalence tests)

### Track B (`feat/perf-track-b-mcp-hotpath`)
- `crates/cli/src/mcp_server/scoped_cache.rs` (new helper submodule: zero-alloc prefix matching, fast single-pass scoping, bounded `ScopedViewCache`)
- `crates/cli/src/mcp_server/memory.rs` & `crates/cli/src/mcp_server/memory_tests.rs` (expanded after `review_b1`: idle clear + trim eviction + 256 MiB budget accounting for derived scoped views)
- `crates/cli/src/mcp_server/call_evidence.rs` (`DEFAULT_SITE_LIMIT = 262_144`, zero-alloc `site_member(&Value) -> Option<&str>`, avoid cloning `additionalCallerOffsets`, update default limit text)
- `crates/cli/src/mcp_server/unbound.rs` (`CODELATTICE_CJ_UNBOUND_LIMIT` default `262_144`)
- `crates/cli/src/mcp_server.rs` (minimal delegation hook to `scoped_cache.rs` + `McpCache` field/invalidation; respects single-file freeze)
- `crates/cli/tests/**` (scoped-cache hit/invalidation/boundary isolation tests, 262K default + env-override limit tests)

## Forbidden Set
- Live repos (`/Users/jiangxuanyang/Desktop/cangjie/runtime/cjgui`, open-nwe, etc.): strictly READ-ONLY.
- Adding new Cargo dependencies (`Cargo.toml` / `Cargo.lock` untouched).
- Adding new top-level MCP tools or broad refactoring of `crates/cli/src/mcp_server.rs`.
- Unrelated untracked workspace files (`apps/desktop/__preview.html`, `apps/desktop/__preview.tsx`).
- Relaxing any static soundness rule, skipping freshness checks, or altering graph node/edge semantics (except lifting the 65K index cap so `excluded` is computed instead of truncated at 65,536).

## Stop-Lines
1. Zero dangling CALLS edges and byte-for-byte deterministic JSON output across two runs (`gitnexus-cangjie` + `gitnexus-rust-core-cli`).
2. Zero behavior drift on `closed_receiver_binding`, `call_evidence`, `graph_contract`, `project_scope`, `change_compare`, and `call_evidence_report` test suites.
3. No stale cache hits after file edits or boundary changes in MCP tests.
4. `scripts/codelattice-precommit-check.sh` must exit 0; pause and report to user before commit/push if native `detect-changes` reports `high` or `critical`.
