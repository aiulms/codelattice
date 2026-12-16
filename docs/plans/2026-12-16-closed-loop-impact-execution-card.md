# Execution Card: Closed-Loop Impact & Cangjie Precision Milestone

Date: 2026-12-16
Orchestration: `docs/plans/codelattice-orchestration-rules.md` (`deepseek-v4.1-flash-1214` max workers + `gpt-6.3-astra` max non-read-only reviewer + `gpt-6.3-astra` medium escalation)

## Write Sets

### Track A (`feat/wave1-cangjie-precision-scope`)
- **Stage A1 (Confirmed-rate precision)**:
  - `crates/cangjie/src/extractors/references/receiver.rs`
  - `crates/cangjie/src/graph/method_calls.rs`
  - `crates/cangjie/src/graph/package_calls.rs`
  - `crates/cangjie/tests/**`
- **Stage A2 (Path-dep closure, consumer scopes, 2 parse failures)**:
  - `crates/cangjie/src/manifest.rs`
  - `crates/cangjie/src/project.rs`
  - `crates/cangjie/src/lib.rs`
  - `crates/cli/src/cangjie_bridge.rs`
  - `crates/cangjie/vendor/tree-sitter-cangjie/**` (only if clean regeneration passes)
  - `crates/cangjie/tests/**`

### Track B (`feat/wave1-ffi-perf-compare`)
- **Stage B1 (CJGUI FFI + unbound pagination speedup)**:
  - `crates/cli/src/native_bindings.rs`
  - `crates/cli/src/mcp_server/ffi_index.rs`
  - `crates/cli/src/mcp_server/unbound.rs`
  - `crates/cli/src/mcp_server/freshness.rs` (if needed)
  - `crates/cli/src/mcp_server.rs` (minimal hook only)
  - `crates/cli/tests/**`
- **Stage B2 (Before/after comparison closed loop)**:
  - `crates/cli/src/mcp_server/change_compare.rs` (new submodule)
  - `crates/cli/src/mcp_server/impact_report.rs`
  - `crates/cli/src/mcp_server.rs` (minimal mode dispatch + bounded LRU baseline cache)
  - `crates/cli/tests/change_compare.rs`

## Forbidden Set
- Live repos (`/Users/jiangxuanyang/Desktop/cangjie/runtime/cjgui`, open-nwe, etc.): READ-ONLY (editable dogfood MUST run in `/tmp/codelattice-dogfood-cjgui/` and be deleted afterward).
- GitNexus-RC runtime/adapter/schema.
- Unrelated untracked workspace files (`apps/desktop/__preview.html`, `apps/desktop/__preview.tsx`).
- New top-level MCP tools or broad refactoring of `crates/cli/src/mcp_server.rs`.

## Stop-Lines
1. Zero dangling CALLS edges.
2. Zero false confirmed CALLS edges on `bindRangeTextSession` or `open`/`abstract`/`interface`/shadowed/`var`/generic receivers.
3. Zero false FFI ABI confirmations on double pointers, structs, typedefs, macros, or mismatched widths/signedness.
4. `scripts/codelattice-precommit-check.sh` must exit 0; stop and report to user before commit/push if `detect-changes` reports `high` or `critical`.
