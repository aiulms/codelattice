# Preflight: Closed-Loop Impact Analysis & Cangjie Precision Milestone

Date: 2026-12-16
Owner: CodeLattice
Governance: `AGENTS.md` + `docs/plans/codelattice-orchestration-rules.md`

## 1. Objective & Problem Statement

Real-world validation against CJGUI (`docs/plans/2026-12-16-real-cjgui-readonly-validation.md`) established strong evidence bucketing, platform `@When` partitions, FFI verification for simple scalars, and pagination, but exposed five blockers preventing closed-loop daily editing workflows:

1. **Confirmed rate bottleneck on concrete receivers**: `CjguiComposableUiWindow.bindRangeTextSession` has 103 statically determinable public calls in `src/`, yet Stage 0 release baseline reports `confirmed = 0 / candidate = 4 / unattributed = 92` because:
   - `type_is_closed` rejects any `class` with non-empty `declaredBases` (even non-`open` concrete classes implementing interfaces), and
   - local `let x = TypeName(...)` constructor bindings and 1-hop explicit return-type helper calls (`let x = makeWindow()`) are not propagated.
2. **Unbound pagination latency**: Even in `release` build, `callers?unboundOnly=true` takes `~1.23–1.28s` per page (`92` sites = ~10s across 8 pages).
3. **Project dependency & consumer scope gaps**: `crates/cangjie/src/manifest.rs::resolve_path_dependency` exists and is unit-tested, yet `build_project_model` / `discover_project_source_files` does not follow local `[dependencies]` (`shared_operation_core` missed by default), `evidence`/`artifacts`/`snapshot` exclusions need explicit default enforcement, and `examples`/`templates`/`probe` need explicit unindexed-consumer reporting + opt-in scope.
4. **High-frequency FFI signature coverage**: Real CJGUI FFI relies on `UInt64`, `CPointer<Unit>` (`void*`), bounded scalar out-pointers (`CPointer<UInt32>`, `CPointer<Int32>`, `CPointer<UInt64>`), and `@C` native callers (`native_to_cj`).
5. **Before/after closed-loop evidence comparison**: No built-in way inside `codelattice_change_review` to compare pre-edit vs post-edit impact evidence, track signature-changed symbol identity, surface remaining review checklists, detect out-of-scope edits, or compute test-set deltas.

## 2. Stage 0 Release Baseline (CJGUI, Read-Only)

- Binary: `target/release/codelattice` (8 language features)
- CLI `analyze`: `1.321s` wall, `1213.6 MiB` peak RSS (`958` source files, `1` package, `18,907` nodes, `34,106` edges, `10,144` CALLS)
- MCP cold search (`bindRangeTextSession`): `7.455s`, MCP RSS `1078.1 MiB`
- MCP `impact` (`bindRangeTextSession`): cold `0.231s`, hot `0.22–0.24s`; `confirmed=0`, `candidate=4`, `unattributed=92`, `excluded=1`
- MCP `unboundPages`: `1.23–1.28s/page` (`total=92`)
- FFI `CjguiAsyncMultilineMeasurePoll`: `status="unverified"`

## 3. Architecture & Risk Assessment

- **Track A (`crates/cangjie/**` + `cangjie_bridge.rs`)**:
  - Risk: False confirmations if `open`/`abstract`/`sealed`/`interface` or mutable/shadowed/ambiguous/generic bindings are allowed.
  - Mitigation: Strictly limit `type_is_closed` to concrete `struct` or non-`open`/non-`abstract`/non-`sealed`/non-`redef` `class`; propagate initializers only for immutable `let` (or provably non-reassigned `var`) with unique scope match and non-generic simple `userType`; verify on real CJGUI oracle (`103` public + `1` internal lifecycle).
- **Track B (`crates/cli/**`)**:
  - Risk 1: Breaking `mcp_server.rs` single-file freeze or adding new top-level MCP tool.
    - Mitigation: Isolate logic in `crates/cli/src/mcp_server/change_compare.rs`, `unbound.rs`, `ffi_index.rs`, `native_bindings.rs`; add zero new top-level MCP tools (reuse `codelattice_change_review` with `mode="compare_impact"`).
  - Risk 2: False ABI confirmations on pointers/aliases/macros.
    - Mitigation: Only accept exact C99 fixed-width scalars, `CPointer<Unit>` ↔ `void*`/`const void*`, and single-level `CPointer<Scalar>` ↔ `Scalar*`; reject `T**`, structs, typedefs, function pointers, variadics, and macros; enforce negative ABI counterexample tests.
- **Stop-lines**:
  - `/Users/jiangxuanyang/Desktop/cangjie/runtime/cjgui` remains strictly read-only.
  - Zero dangling CALLS edges (Active Bug Gate).
  - High/critical `detect-changes` risk pauses before commit/push/local promotion.
