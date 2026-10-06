# Cangjie Graph Quality Gates

**Last updated:** 2026-05-09
**Status:** Active
**Source:** [Production Acceptance Preflight](docs/plans/2026-05-08-cangjie-production-acceptance-preflight.md)

This document defines the quality acceptance criteria for the Rust-native Cangjie graph output. It is the single source of truth for what "production-quality" means and how to verify it.

---

## Quality Gates

Every Cangjie graph output must satisfy these invariants:

| Gate | Threshold | Verified by |
|------|-----------|-------------|
| Duplicate node IDs | 0 | `multi_project_smoke`, `graph_contract` |
| Duplicate edge triples | 0 | `multi_project_smoke`, `graph_contract` |
| Dangling source references | 0 | `multi_project_smoke`, `graph_contract` |
| Dangling target references | 0 | `multi_project_smoke`, `graph_contract` |
| Deterministic output | Two runs produce identical JSON | `multi_project_smoke`, `graph_contract` |
| Synthetic nodes (CallableSource) | 0 | `multi_project_smoke`, `graph_contract` |
| Init symbols have `#arity` suffix | All Init symbols match | `graph_contract`, `multi_project_smoke` |
| No-feature build has zero Rust warnings | 0 (excluding vendored scanner.c) | `cargo test` |

## Contract Regression Gates

The `graph_contract` test suite (24 tests on 4 fixtures) additionally verifies:

| Contract element | How verified |
|-----------------|-------------|
| Node kind set present | Repository, Package, SourceFile, Symbol counts per fixture |
| Edge kind set present | ContainsPackage, OwnsSource, Defines, Uses, Imports counts per fixture |
| Known symbol IDs exist | Specific Symbol node IDs present in graph |
| Known edge triples exist | Specific (kind, sourceId, targetId) present in graph |

### Contract Fixtures

| Fixture | Tests | What it exercises |
|---------|-------|-------------------|
| `imports-basic` | 5 | Named/grouped/wildcard/alias imports, Function/Class/Init symbols |
| `constructor-basic` | 6 | Multi-init class, Init `#arity` suffix, Uses edges from real symbols |
| `reference-cross-file-basic` | 5 | Cross-file Uses edge, Imports edge, multi-file project |
| `portable-smoke` | 8 | **All** Symbol kinds (Function, Class, Struct, Enum, Interface, TypeAlias, Init), cross-file + same-file Uses, Imports, multiple Init arities |

## Running Acceptance Tests

### Quick check (fixtures only, always available, < 0.1s)

```sh
# Contract regression — 24 tests on 4 fixtures
cargo test --features tree-sitter-cangjie --test graph_contract -- --nocapture

# Multi-project smoke — 4 fixture tests
cargo test --features tree-sitter-cangjie --test multi_project_smoke -- --nocapture

# Both together
cargo test --features tree-sitter-cangjie --test graph_contract --test multi_project_smoke -- --nocapture
```

### Full acceptance suite (fixtures + machine-local production paths, ~30s)

```sh
cargo test --features tree-sitter-cangjie --test multi_project_smoke -- --ignored --nocapture
```

### Full verification sequence (for commits)

```sh
cargo fmt --check
git diff --check
cargo test                                    # no-feature
cargo test --features tree-sitter-cangjie     # feature-enabled
cargo test --features tree-sitter-cangjie --test multi_project_smoke -- --ignored --nocapture
```

## Interpreting Results

| Signal | Meaning |
|--------|---------|
| `PASS` + `synth=0, dup=0, dang=(0,0), det=true` | Quality gate green — no action needed |
| `SKIP` + reason | Target not available (missing path, no cjpm.toml) — not a failure |
| `FAIL` + reason | Quality gate violation — **must investigate before proceeding** |
| Summary `fail: 0` | All tested targets pass acceptance criteria |

## Adding a New Contract Fixture

1. Create fixture directory under `fixtures/cangjie/<name>/` with `cjpm.toml` and `.cj` sources
2. In `graph_contract.rs`, add test functions following the pattern:
   - `collect_graph(&fixture_path("your-fixture"))` to collect data
   - `assert_quality_gates(&data)` for invariants
   - `assert_node_kind()` / `assert_edge_kind()` for kind coverage
   - `assert_symbol_exists()` / `assert_edge_exists()` for known IDs/edges
3. In `multi_project_smoke.rs`, add a `fixture_smoke_<name>` test
4. Run full verification sequence above

## `--strict` Flag

### Cangjie `inspect` / `graph`

Both `cangjie inspect` and `cangjie graph` accept a `--strict` flag (default: `false`):

```sh
cangjie inspect --root <path> --strict
cangjie graph --root <path> --strict
```

### Unified `analyze` (Rust + Cangjie)

The unified `analyze` command also accepts `--strict` for both Rust and Cangjie:

```sh
# Rust
gitnexus-rust-core-cli analyze --root <path> --language rust --strict

# Cangjie
gitnexus-rust-core-cli analyze --root <path> --language cangjie --strict

# Auto-detect
gitnexus-rust-core-cli analyze --root <path> --language auto --strict
```

**Behavior:**
- After analysis completes and JSON is output, all quality gates are checked
- If any gate fails, the CLI exits non-zero with a summary of failed gates on stderr
- If all gates pass, exit code is 0 (same behavior as without `--strict`)
- Compatible with both `--format json` and `--format gitnexus-rc`

**Cangjie `inspect`/`graph` behavior:**
- With `--strict`, the CLI counts `CallableSource` (synthetic) nodes after graph emission
- If synthetic > 0, the CLI exits non-zero with an error message on stderr
- If synthetic = 0, output is identical to non-strict mode
- Feature-disabled builds accept `--strict` without error (graceful no-op)

**Unified `analyze --strict` behavior:**
- After analysis and JSON output, all quality gates are checked (Rust: 7 gates; Cangjie: 6 gates)
- Any gate failure → exit code 1 with failed gate summary on stderr
- All gates pass → exit code 0
- Compatible with `--format json` and `--format gitnexus-rc`

**Purpose:** Enforce quality gates at the CLI level for CI/CD or scripting, without requiring human inspection of smoke test output.

**Limitations:**
- Cangjie `--strict` only checks synthetic > 0; it does not verify duplicate node IDs, dangling edges, or determinism (those remain covered by test suites)
- Unified `analyze --strict` checks all quality gates (including duplicate/dangling/deterministic)
- The `deterministic` gate is marked as "not verified from single CLI run" in single-run CLI mode; full determinism verification requires test suite
- No fixture currently triggers synthetic > 0 or duplicate/dangling in production builds (all current fixtures and production targets produce clean graphs)

**Tests:** `crates/cli/tests/cangjie_inspect.rs` — 8 dedicated tests covering strict success (valid JSON, graph parity), strict + nonexistent root, and strict + feature-disabled.

## Known Gaps (by design)

| Gap | Reason |
|-----|--------|
| Full compiler semantics | tree-sitter AST only, no type checker |
| LSP diagnostics | SDK-dependent (cjc/cjlint), best-effort |
| Macro expansion | Grammar limitation — stop-line |
| Type inference / trait solving | Explicit stop-line |
| Method dispatch / overload resolution | Stop-line (no type information) |
| Sort-order stability | Contract checks by set membership, not position |

## Stop-lines

These boundaries are non-negotiable for Rust-core Cangjie:

- No MCP server, WebUI, HTTP API, embeddings
- No GitNexus-RC bridge / cross-repo glue
- No default tool replacement (GitNexus-RC remains primary)
- No live repo writes
- No new dependencies without gate document
- No destructive git operations
- No type inference / trait solving / macro expansion / method dispatch / overload resolution
- No `.codeartsdoer/` or temporary directory commits

---

# Rust Graph Quality Gates

**Last updated:** 2026-05-09（Slice 56: production readiness 综合审计 + stats 刷新）
**Status:** Active
**Source:** [Rust Production Readiness Smoke Audit](docs/plans/2026-05-08-rust-production-readiness-preflight.md)

This section defines the quality acceptance criteria for the Rust graph output. It mirrors the Cangjie quality gate structure above.

---

## Quality Gates

Every Rust graph output must satisfy these invariants:

| Gate | Threshold | Verified by |
|------|-----------|-------------|
| Duplicate node IDs | 0 | `project_model_graph_contract` |
| Duplicate edge triples | 0 | `project_model_graph_contract` |
| Dangling source references | 0 | `project_model_graph_contract` |
| Dangling target references | 0 | `project_model_graph_contract` |
| Deterministic output | Two runs produce identical JSON | `project_model_graph_contract` |
| External symbol nodes have `isExternal: true` | All external nodes marked | `graph_contract` (imports-cross-crate) |
| CALLS endpoint integrity | All CALLS source/target exist in nodes | `project_model_graph_contract` |

## Contract Regression Gates

The `project_model_graph_contract` test suite (58 tests on 8 fixtures) verifies:

| Contract element | How verified |
|-----------------|-------------|
| Node kind set present | Repository, Package, Target, SourceFile, Symbol counts per fixture |
| Edge kind set present | CONTAINS_PACKAGE, HAS_TARGET, OWNS_SOURCE, DEFINES, CALLS, DESIGNATION, ACCESSES |
| Known symbol IDs exist | Specific Symbol node IDs present in graph |
| Known edge triples exist | Specific (kind, source, target) present in graph |
| CALLS endpoint integrity | Every CALLS edge source/target exists as node |
| External symbol node marking | stdlib target symbols have isExternal=true |

### Contract Fixtures

| Fixture | Tests | What it exercises |
|---------|-------|-------------------|
| `portable-smoke` | 8 | Repository/Package/Target/SourceFile nodes, DEFINES/CALLS/DESIGNATION/ACCESSES edges, cross-target calls |
| `imports-cross-crate` | 8 | External symbol nodes (4 stdlib types), external crate CALLS, ACCESSES edges for same-crate types, DESIGNATION |
| `multi-module` | 7 | Multi-file project, crate:: path CALLS, cross-file DEFINES, multiple OWNS_SOURCE |
| `module-hierarchy` | 7 | Multi-level module tree, crate:: direct path, super:: path, import-resolved CALLS, cross-file DEFINES |
| `inline-module` | 7 | Inline modules with nested definitions, crate:: path from nested module, HAS_PARENT edges for module hierarchy |
| `self-path` | 7 | self:: path resolution for free functions, self:: path to associated function, module hierarchy HAS_PARENT, DESIGNATION edges |
| `enum-variant` | 7 | Enum variant Symbol nodes (7 variants), HAS_PARENT (variant → enum), DEFINES for all symbols, CALLS for tuple variant invocation |
| `workspace-member` | 7 | Workspace node + CONTAINS_WORKSPACE edge, cross-crate CALLS (lib-b → lib-a), 2 packages/targets/source-files, CONTAINS_PACKAGE, external stdlib symbols, enum variants |

## Running Acceptance Tests

```sh
# Rust graph contract regression — 58 tests on 8 fixtures
cargo test --test project_model_graph_contract -- --nocapture

# Full no-feature test suite
cargo test

# Full feature-enabled test suite
cargo test --features tree-sitter-cangjie
```

## Current Production Stats (workspace self-analysis, 2026-10-06)

口径（可复现）：graph 行 = `codelattice analyze --root . --language rust --format json`
的 `summary` + `graph` 实测（两次运行完全一致）；calls 行 =
`codelattice project-model inspect --root . --include calls --format json`，
resolved 定义为 reason 非 `call-target-unresolved`。范围为 workspace crates +
apps（fixtures 不计入）。

| Metric | Value |
|--------|-------|
| Packages | 14 workspace members (analyze summary packageCount 30，含 targets 计数口径差异，以 graph package 节点 14 为准) |
| Source files | 188 |
| Symbols | 3465 (incl. 543 enum variants) |
| Total calls | 32,177 (115 files, crates 下；mcp_server.rs 独占 13,930) |
| Resolved calls | 19,948 (62.0%；其中 2,850 为 ambiguous，严格口径 17,098 / 53.1%) |
| Graph nodes | 7,549 (1 repo + 1 workspace + 14 packages + 16 targets + 188 source-files + 3465 symbols + 3864 diagnostics) |
| Graph edges | 13,297 |
| CALLS edges | 7,839 |
| Duplicate nodes | 0 |
| Duplicate edges | 0 |
| Dangling sources | 0 |
| Dangling targets | 0 |
| Deterministic | yes (两次 analyze summary 完全一致) |

历史对照：2026-05-08 小代码库时代为 2,370/3,609（65.7%）。分母膨胀主因是
mcp_server.rs 增长到约 2.3 万行；剔除该文件后核心 rate 为 63.0%
（11,496/18,237）。STDLIB 扩表（859c62ee）带来 +393 resolved（+1.2pp），全部来自
receiver-type-method-resolved。

### Resolved Call Distribution

分母为 resolved 19,948（含 ambiguous；括号内为严格口径分母 17,098 下的占比）。

| Reason | Count | % of resolved |
|--------|-------|---------------|
| stdlib-trait-method-resolved | 6,010 | 30.1% (35.2%) |
| target-ambiguous | 2,850 | 14.3%（多候选未消歧，计入 resolved 侧，解读时需注意） |
| same-module-resolved | 2,484 | 12.5% (14.5%) |
| receiver-type-method-resolved | 2,136 | 10.7% (12.5%) |
| method-name-resolved | 2,066 | 10.4% (12.1%) |
| external-crate-path-resolved | 1,712 | 8.6% (10.0%) |
| known-enum-constructor | 1,573 | 7.9% (9.2%) |
| same-crate-resolved | 343 | 1.7% (2.0%) |
| same-file-unique-name | 197 | 1.0% (1.2%) |
| associated-fn-resolved | 154 | 0.8% (0.9%) |
| external-crate-classified | 136 | 0.7% (0.8%) |
| same-file-preferred-resolved | 97 | 0.5% (0.6%，Slice A1 新增） |
| crate-path-resolved | 67 | 0.3% (0.4%) |
| import-resolved | 52 | 0.3% (0.3%) |
| self-method-resolved | 30 | 0.2% (0.2%) |
| module-path-resolved | 26 | 0.1% (0.2%) |
| super-path-resolved | 15 | 0.1% (0.1%) |

## Known Gaps (by design)

| Gap | Reason |
|-----|--------|
| 12,229 unresolved calls (38.0%) | 11,911 method-calls（占 unresolved 的 97.4%；外部 crate 方法 + 需 type inference，stop-line）；138 free-function；125 qualified-path；52 associated-function；3 unknown |
| 2,850 ambiguous (8.9% of total) | 多同名候选无法唯一确定，计入 resolved 侧但置信度另算；解读 rate 时建议同时看严格口径 53.1% |
| Method dispatch limited | No type inference / trait solving (stop-line) |
| Wildcard import not expanded | Stop-line: no macro expansion |
| ACCESSES edges — same crate only | External type nodes only created for CALLS targets |
| No macro expansion | `foo!()` calls not expanded (stop-line) |
| No cfg evaluator | cfg-gated `mod` marked unknown (stop-line) |
| No `cargo metadata` | Manifest-derived project model only (stop-line) |

## Stop-lines

These boundaries are non-negotiable for Rust-core Rust:

- No type inference / trait solving
- No macro expansion
- No full cfg evaluator
- No `cargo metadata` execution
- No proc-macro / build.rs execution
- No arbitrary external crate API symbol resolution (std/core/alloc direct path only)
- No MCP server, WebUI, HTTP API, embeddings
- No production replacement for GitNexus-RC
- No live repo modification
- No GitNexus-RC runtime/schema modification
- No `.codeartsdoer/` or temporary directory commits
- No new dependencies without gate document
- No destructive git operations
