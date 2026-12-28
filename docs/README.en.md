# CodeLattice

**Local code graph and change-review engine for AI coding assistants — see who calls a symbol, what remains unproven, and what to verify before and after you edit.**

[![zread](https://img.shields.io/badge/Ask_Zread-_.svg?style=flat&color=00b0aa&labelColor=000000&logo=data%3Aimage%2Fsvg%2Bxml%3Bbase64%2CPHN2ZyB3aWR0aD0iMTYiIGhlaWdodD0iMTYiIHZpZXdCb3g9IjAgMCAxNiAxNiIgZmlsbD0ibm9uZSIgeG1sbnM9Imh0dHA6Ly93d3cudzMub3JnLzIwMDAvc3ZnIj4KPHBhdGggZD0iTTQuOTYxNTYgMS42MDAxSDIuMjQxNTZDMS44ODgxIDEuNjAwMSAxLjYwMTU2IDEuODg2NjQgMS42MDE1NiAyLjI0MDFWNC45NjAxQzEuNjAxNTYgNS4zMTM1NiAxLjg4ODEgNS42MDAxIDIuMjQxNTYgNS42MDAxSDQuOTYxNTZDNS4zMTUwMiA1LjYwMDEgNS42MDE1NiA1LjMxMzU2IDUuNjAxNTYgNC45NjAxVjIuMjQwMUM1LjYwMTU2IDEuODg2NjQgNS4zMTUwMiAxLjYwMDEgNC45NjE1NiAxLjYwMDFaIiBmaWxsPSIjZmZmIi8%2BCjxwYXRoIGQ9Ik00Ljk2MTU2IDEwLjM5OTlIMi4yNDE1NkMxLjg4ODEgMTAuMzk5OSAxLjYwMTU2IDEwLjY4NjQgMS42MDE1NiAxMS4wMzk5VjEzLjc1OTlDMS42MDE1NiAxNC4xMTM0IDEuODg4MSAxNC4zOTk5IDIuMjQxNTYgMTQuMzk5OUg0Ljk2MTU2QzUuMzE1MDIgMTQuMzk5OSA1LjYwMTU2IDE0LjExMzQgNS42MDE1NiAxMy43NTk5VjExLjAzOTlDNS42MDE1NiAxMC42ODY0IDUuMzE1MDIgMTAuMzk5OSA0Ljk2MTU2IDEwLjM5OTlaIiBmaWxsPSIjZmZmIi8%2BCjxwYXRoIGQ9Ik0xMy43NTg0IDEuNjAwMUgxMS4wMzg0QzEwLjY4NSAxLjYwMDEgMTAuMzk4NCAxLjg4NjY0IDEwLjM5ODQgMi4yNDAxVjQuOTYwMUMxMC4zOTg0IDUuMzEzNTYgMTAuNjg1IDUuNjAwMSAxMS4wMzg0IDUuNjAwMUgxMy43NTg0QzE0LjExMTkgNS42MDAxIDE0LjM5ODQgNS4zMTM1NiAxNC4zOTg0IDQuOTYwMVYyLjI0MDFDMTQuMzk4NCAxLjg4NjY0IDE0LjExMTkgMS42MDAxIDEzLjc1ODQgMS42MDAxWiIgZmlsbD0iI2ZmZiIvPgo8cGF0aCBkPSJNNCAxMkwxMiA0TDQgMTJaIiBmaWxsPSIjZmZmIi8%2BCjxwYXRoIGQ9Ik00IDEyTDEyIDQiIHN0cm9rZT0iI2ZmZiIgc3Ryb2tlLXdpZHRoPSIxLjUiIHN0cm9rZS1saW5lY2FwPSJyb3VuZCIvPgo8L3N2Zz4K&logoColor=ffffff)](https://zread.ai/aiulms/codelattice) [![AtomGit](https://atomgit.com/aiulms/codelattice/star/new_badge.svg)](https://atomgit.com/aiulms/codelattice)

> The Chinese [README](../README.md) is the authoritative project introduction. This English guide mirrors the current capabilities for external users and integrators.

![CodeLattice Web Observatory — 3D module star-ring visualizing confirmed calls, candidates to review, and 2-hop cross-module impact](assets/observatory-hero-5s.gif)

CodeLattice is a Rust-based, read-only local static analysis engine that turns multi-language repositories into deterministic, auditable code graphs. Through a compact **6-tool MCP facade**, local AI assistants (Codex, Claude Code / Desktop, OpenCode, Antigravity, etc.) can inspect symbol impact, compare before/after edits, and locate regression tests without flooding context windows. You can also run CLI quality gates (`--strict`) or explore graphs in the browser WebUI and Tauri desktop workbench.

Current `Cargo.toml` version: **`0.17.0-beta.3`** (`master` source builds include closed-loop before/after impact comparison, Cangjie parse recovery, bounded FFI `typedef` verification, parallel parsing/extraction, and hot-query caching).

---

## Why CodeLattice

| Strength | What CodeLattice Does | Why It Matters |
| --- | --- | --- |
| **Five-Bucket Honest Call Evidence** | Separates impact into **`confirmed` / `candidate` / `unattributed` / `excluded` / `gaps`** alongside ranked regression test suggestions | Never treats "no callers found" as proof of dead code; surfaces every gap explicitly |
| **Before / After Closed-Loop Comparison** | `codelattice_change_review(mode="compare_impact")` compares live edits against a cached baseline fingerprint or any Git ref, tracking renamed/signature-changed symbols and reporting `scopeDrift`, `gapDelta`, `testDelta`, and remaining checklists | Verifies whether every affected caller and test was actually updated after an edit |
| **Built for AI Context, Speed & Long-Lived Memory** | Exposes **6 facade tools** by default (`full` retains 50 debug tools) with paging, compact summaries, bounded `source` condition snippets, multi-core parallel parsing/extraction, hot `impact` result caching, and a 256 MiB cache budget with idle reclamation | Fast repeated queries without bloating prompts or leaking memory in long-running MCP servers |
| **Deep Cangjie & Cross-Language FFI Verification** | Supports `cjpm.toml` local path-dependency closure, explicit unindexed consumer disclosure (`examples`/`templates`/`probe`), `@When` platform partitions, bounded closed-type/local-constructor binding, source-preserving parse recovery, and **Cangjie ↔ C / Objective-C bidirectional FFI ABI checks** (fixed-width scalars, `const`-preserving single pointers, local `#include` bounded `typedef` expansion, `@C` native callers, and `ffiSnapshotStale` alerts) | Brings auditable cross-language impact analysis to Cangjie + native codebases while conservatively rejecting `struct`, multi-level pointers, macros, and unscoped C `enum`s |
| **10 Languages, Quality Gates & Local-Only Safety** | Unified graph contract across 10 languages with 7 quality gates (zero dangling edges, zero duplicate triples, deterministic JSON, `--strict` CLI mode); 100% local read-only with zero code upload or target execution | Safe, repeatable static context across polyglot workspaces and pre-commit workflows |

> **Reference benchmark (read-only 1,143-file / 88,320-site Cangjie repo, full-language `release` build)**: cold CLI `analyze` ~**7.4s** (~**1.22 GiB** peak RSS, **0** parse failures), warm MCP `impact` ~**0.25s**, idle MCP cache reclaimed to ~112 KiB live heap. Real numbers vary by repository size and hardware.

---

## Supported Languages

| Language | What CodeLattice Analyzes | Explicit Boundaries |
| --- | --- | --- |
| **Cangjie** | `cjpm.toml` path-dep closure, cross-file references, bounded closed-type/local-init calls, `@When` platform partitions, source-preserving parse recovery | Open inheritance dynamic dispatch, macro expansion, full type inference |
| **Rust** | Cargo workspaces/modules, bin→lib calls, `use`/re-export bindings, bounded stdlib method/trait heuristics | Trait solving, macro expansion, full `cfg` evaluation |
| **ArkTS** | HarmonyOS components, `.ets` module resolution, `build` methods, UI calls | Complex decorators and full ArkUI DSL semantics |
| **TypeScript** | `tsconfig` path aliases, workspace package imports, type uses, call graphs | Calls requiring full type inference |
| **JavaScript** | ESM and CommonJS imports/calls across JS / JSX / MJS / CJS | Runtime-constructed module paths |
| **Python** | Package/relative imports, re-exports, function calls | Dynamic imports, `eval`/`getattr`, runtime monkey-patching |
| **C** | Headers, direct calls, `compile_commands.json` include paths, FFI scalar/pointer/bounded `typedef` signatures | Full preprocessor/macro expansion, function pointers |
| **C++** | Symbols, header dependencies, call leads | Template instantiation, full overload resolution, virtual dispatch |
| **Objective-C** | `.m` & `.h` declarations, message selectors, C calls, FFI bindings | Dynamic dispatch, Xcode build settings, `.mm` files |
| **Shell** | Shell functions, `source` dependencies, command calls, environment variables | Complex parameter expansion and dynamic branches |

---

## Quick Start

### Build from Source (Recommended for Latest Features)

```bash
git clone https://gitcode.com/aiulms/codelattice.git
# Mirrors: https://github.com/aiulms/codelattice.git | https://atomgit.com/aiulms/codelattice.git
cd codelattice
bash scripts/install-mcp.sh --build

target/release/codelattice analyze \
  --root fixtures/rust/portable-smoke \
  --language rust \
  --format json
```

### Promote Stable Local MCP Runtime

```bash
export CODELATTICE_TOOL_DIR="$HOME/.local/share/codelattice-tool"
bash scripts/promote-to-local-tool.sh --install-dir "$CODELATTICE_TOOL_DIR"
"$CODELATTICE_TOOL_DIR/codelattice-mcp.sh" --self-test
bash scripts/install-mcp.sh --print-config --install-dir "$CODELATTICE_TOOL_DIR"
```

### Install from macOS Apple Silicon Release Package

Check [GitCode Releases](https://gitcode.com/aiulms/codelattice/releases) for the latest `darwin-arm64` tag (example uses `v0.17.0-beta.2`):

```bash
export CODELATTICE_TOOL_DIR="$HOME/.local/share/codelattice-tool"
bash scripts/install-release.sh \
  --version v0.17.0-beta.2 \
  --install-dir "$CODELATTICE_TOOL_DIR"
"$CODELATTICE_TOOL_DIR/codelattice-mcp.sh" --self-test
```

Linux and openEuler users should follow the source-build path in [docs/platforms/linux-openeuler.md](platforms/linux-openeuler.md).

---

## Visual Workbenches

- **Web Observatory (3D Star-Ring)**: Launch on demand with `bash scripts/codelattice-ui.sh` to explore modules, 1-hop / 2-hop call arcs, call-flow views, and local Git changes in the browser. Completely decoupled from `codelattice mcp` (zero idle memory when closed).
- **WebUI / Snapshot Viewer**: Launch locally with `bash scripts/webui-runner.sh --open` to inspect snapshots, search symbols, and review call graphs in the browser. See [WebUI Guide](webui/beta-user-guide.md).
- **Desktop Workbench (Tauri 2 P0)**: Combines structure tree, G6 graph view, upstream/downstream evidence inspector, and opt-in evidence-grounded chat (static facts work with zero LLM configured; API keys stay in OS keychain). See [Workbench Guide](webui/workbench-user-guide.md) and [Desktop Build Notes](../apps/desktop/README.md).

---

## Safety & Honest Boundaries

- **Local & read-only by default**: No cloud index, no source upload, no execution of target code, build scripts, or tests.
- **No fabricated edges**: Dynamic dispatch, macros, full type inference, and unverified FFI types are explicitly reported via `confidence`, `reason`, and `gaps`.
- **Static evidence complements tests**: Impact lists, dead-code candidates, and FFI checks guide review and testing rather than replacing compilation or runtime verification.

---

## More Documentation

- [Getting Started](getting-started.md) · [Release Install](release-install.md) · [Upgrade Guide](release/upgrade.md)
- [MCP Tool Guide](guides/ai-mcp-tool-guide.md) · [AI Prompt Cookbook](guides/ai-prompt-cookbook.md) · [CLI Reference](guides/cli-reference.md)
- [Cangjie Support](cangjie-support.md) · [Known Limitations](decisions/known-limitations.md)
- [Unified Output Contract](architecture/unified-output-contract.md) · [MCP v0 Contract](architecture/mcp-v0-contract.md)
- [CHANGELOG](../CHANGELOG.md) · [Smoke Matrix](release/smoke-matrix.md) · [Release Packaging](release-packaging.md)

## License

[MIT License](../LICENSE)
