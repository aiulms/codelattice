# Closure Review: Closed-Loop Impact Analysis & Cangjie Precision Milestone

Date: 2026-12-16
Branch: `feat/closed-loop-impact` (branched from `3640bbeb`)
Governance: `AGENTS.md` + `docs/plans/codelattice-orchestration-rules.md`

## 1. Delivered Capabilities

1. **Bounded Cangjie Confirmed-Rate & Soundness Hardening (`crates/cangjie/`)**:
   - Concrete `class` / `struct` types implementing interfaces (`class W <: I` without `open`/`abstract`/`sealed`/`redef`) can now confirm static method calls when inherited-overload, member-competition, visibility, fixed-arity, and incomplete-analysis checks all pass.
   - Bounded immutable `let` (or provably non-reassigned `var`) local constructor (`local_constructor_initializer`, confidence `0.85`) and 1-hop explicit return-type helper (`explicit_return_type`, confidence `0.80`) receiver propagation, guarded against `hasExplicitType` (`Option<W>`), pattern/lambda/destructuring shadowing, generic type parameters (including `extend<W>`), comment-split modifiers, `inout` mutations, cross-package re-exports (memoized to eliminate diamond blowup), and failed/unreadable wildcard packages.
   - Note: `callee_shadowed` regression caught during audit was fixed, restoring 3,658 candidate call sites across 1,336 methods on CJGUI.
2. **Project Path Dependency Closure & Consumer Scopes (`crates/cangjie/`, `crates/cli/src/cangjie_bridge.rs`, `crates/cli/src/lib.rs`, `crates/cli/src/mcp_server.rs`)**:
   - Wired recursive local `path` dependency resolution (`shared_operation_core`) with canonical cycle guards and `CangjiePackageOrigin`, unified canonical/relative paths across external `../addon` dependencies, defaulted directory exclusions (`evidence`/`artifacts`/`snapshot`/`target`/`node_modules`/`.git`), reported `unindexedConsumers` (`examples`, `templates`, `probe`), supported opt-in `CODELATTICE_CJ_CONSUMER_SCOPES`, and excluded active Cangjie path dependencies from generic `excludedSourcePrefixes` via `retain_cangjie_unindexed_exclusions`.
   - Bumped Cangjie file-facts cache (`cj-files-8`) and MCP whole-graph semantics version (`10`) + `source_schedule` tracking of external/consumer manifests.
3. **CJGUI High-Frequency FFI & Unbound Pagination Speedup (`crates/cli/src/native_bindings.rs`, `crates/cli/src/mcp_server/ffi_index.rs`, `crates/cli/src/mcp_server/unbound.rs`)**:
   - Expanded `scalar()` to fixed-width C99/Cangjie types (`Int8`..`UInt64`, `Float32`/`Float64`, `Bool`/`Unit`), added single-level `CPointer<Unit>` (`void*`) and scalar out-pointer `CPointer<T>` with strict `const` preservation (`cptr(T)` vs `ptr(T)`), and matched `@C` native callers with arity, shadowing, indirect-call, macro, preprocessor-guard, and linkage guards.
   - Added fast fresh-memory path and `McpCache.unbound_matches` sorted cache + `boundaryScope` cursor verification, cutting `unboundOnly=true` pagination latency by **~77%** in release mode while preserving `staleCursor` rejection.
4. **Before/After Closed-Loop Comparison (`crates/cli/src/mcp_server/change_compare.rs`, `impact_report.rs`, `review_pages.rs`, `daily.rs`, `mcp_server.rs`)**:
   - Reused `codelattice_change_review` (zero new top-level MCP tools; `mcp_server.rs` net diff `+240/-86` against `3640bbeb`) with `mode="compare_impact"` and `compareToBaseline` / `baselineFingerprint` / `baselineRef` on `impact` & `changed_symbols`.
   - Supports bounded `BaselineStore` cache and stateless `git archive` `baselineRef` evaluation in ephemeral cache, cross-signature symbol identity matching (`exact_id` / `canonical_signature_changed`), pre-truncation evidence comparison, `reviewChecklistOnly: true` unchanged-site checklists, UTF-8 NUL-delimited Git `scopeDrift`, `gapDelta`, and `testDelta`.

## 2. Stage 0 vs Stage 3 Release Benchmark (Read-Only CJGUI `/Users/jiangxuanyang/Desktop/cangjie/runtime/cjgui`)

| Metric | Stage 0 Release | Stage 3 Release | Notes |
|---|---:|---:|---|
| CLI `analyze` wall time | `1.321s` | `11.120s` | Includes `shared_operation_core` (+42 `.cj`), re-export/inheritance checks |
| CLI `analyze` peak RSS | `1213.6 MiB` | `1799.7 MiB` | Larger graph (`20,129` nodes / `35,354` edges) |
| Indexed `.cj` files / packages | `958` / `1` | `1,000` / `2` | `shared_operation_core` (`42` files) now indexed by default |
| `unindexedConsumers` | `null` | `examples (140), templates (110), probe (56)` | Explicitly disclosed |
| MCP cold search (`bindRangeTextSession`) | `7.455s` (`1078.1 MiB`) | `11.708s` (`1261.5 MiB`) | Full 1,000-file closure + `BaselineStore` prep |
| MCP `impact` hot (`bindRangeTextSession`) | `0.221–0.239s` | `1.655–1.739s` | Recomputes pre-budget evidence & boundary on impact |
| MCP `unboundOnly` pagination (page 0..3) | `1.229–1.282s/page` | `0.287–0.301s/page` | **~77% faster (~4.4x)** |
| `bindRangeTextSession` CALLS soundness | `0` confirmed / `4` cand / `92` unattr | `0` confirmed / `4` cand / `92` unattr / `0` FP | Oracle verified (`104` sites, `0` dangling CALLS) |
| `CjguiAsyncMultilineMeasurePoll` FFI | `unverified` | `unverified` | Native header uses `typedef`s (`CjguiAsyncMultilineMeasureHandle` etc.); honestly unverified |

## 3. Five-Task Real Dogfood Scorecard (Isolated APFS CoW Copy `/tmp/codelattice-dogfood-cjgui`, Deleted After)

| Task | Target | Grep Needed? | Missed Callers/Tests Caught? | Candidate Sufficient? | Tests Usable? | FP / FN / Undecidable | MCP Queries | Wall Time |
|---|---|---|---|---|---|---|---|---|
| 1. Public signature change | `bindRangeTextSession` (`#6 -> #7`) | Partial (`hasNamedParameters` + failed files) | Yes (`17` predicted files, `14` test files) | Yes | Yes | `0` FP; `canonical_signature_changed` matched across `baselineFingerprint` & `HEAD`; `7` calls in parse-failed file syntax-only | `6` | `76.659s` |
| 2. Public body change | `beginCandidateRefresh` | No for confirmed (`5` confirmed, `5` cand) | Yes | Yes | Yes | `0` FP; `reviewChecklistOnly=true` | `3` | `10.952s` |
| 3. `@When` platform branch | `cjguiFinishWindowSelectionGesture` (`Windows`) | No | Yes | Yes | Yes | `0` FP; Windows matched, Linux rejected as incomparable | `4` | `12.257s` |
| 4. Cangjie ↔ native FFI | `cjgui_macos_reduce_motion_enabled` | No | Yes | Yes | Yes | `0` FP; native header edit flagged `FFI stale` | `3` | `7.594s` |
| 5. Consumer tests & `examples` | `examples/tree_outline_consumer` | No after opt-in | Yes (`unindexedConsumers` disclosed) | Yes | Yes | `0` FP; default `1,000` files -> opt-in `1,137` files (`+137`) | `2` | `48.678s` |

## 4. Verification & Multi-Model Audit Closure

- **Multi-model pipeline**: Implemented across `deepseek-v4.1-flash-1214` (`max`) Waves 1–2 + `gpt-6.3-astra` (`medium`) escalations (`escalate_a4`, `escalate_a5`, `escalate_b4`, `escalate_b5`, `escalate_b6`), audited by `gpt-6.3-astra` (`max`, non-read-only) across `review_a1..a4`, `review_b1..b5`, and `review_final`.
- **Holistic audit (`review_final`)**: `review_a4` 5/5 CLOSED, `review_b5` 8/8 CLOSED, 1,324 Rust tests passed (335 `gitnexus-cangjie` + 989 `gitnexus-rust-core-cli`), Track A verification scripts (`audit.py` 29/29, `verify_a2.py` 52/52, `verify_a3.py` 32/32, `verify_a4.py` 20/20, `oracle.py` PASS), Track B probe suites (B1–B3 353/353 + B4 64/64 + B5 99/99 = 516/516). Final 1-line `cargo fmt` wrap in `crates/cli/src/cangjie_bridge.rs:552` fixed and re-verified.
- **Live CJGUI repo integrity**: `/Users/jiangxuanyang/Desktop/cangjie/runtime/cjgui` remained strictly read-only (`HEAD` `db250867...`, working tree unchanged).

## 5. Honest Remaining Limitations

1. **Two real CJGUI parse failures remain** (trailing comma in `composable_ui_ui_document_test.cj:91:57` and `//` inside URL string literal in `composable_ui_modal_return_test.cj:173:54`), because no offline `tree-sitter` generator was available to regenerate `parser.c`; `syntax_fallback.rs` keeps them explicitly disclosed.
2. **`bindRangeTextSession` remains conservative (`confirmed=0`)** because its signature uses named optional parameters (`hasNamedParameters`) and CJGUI `src/` has failed parses; no soundness rule was relaxed.
3. **Performance & index-budget follow-ups**: `callSiteIndexLimited` triggers at `65,536` / `65,736` sites once `shared_operation_core` is included, and hot `impact` latency (`1.66s`) plus CLI cold analyze (`11.12s`) are candidates for subsequent caching optimization.
