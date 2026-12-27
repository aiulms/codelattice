# L3 合并任务单：仓颉解析/FFI `typedef` 补齐 + 内存瘦身与热查询冲进毫秒级

- **日期**：2026-12-27
- **风险分档**：L3（触及仓颉解析恢复边界、FFI ABI 类型展开规则、缓存/内存预算模型、`mcp_server.rs` 冻结区最小接线）
- **基线 Commit**：`fedeeffe`
- **角色配置**：
  - 主力工人：Claude Code `k3.2-flash`（`~/.claude/profiles/kimi-k3.2-flash-1m.json`，`--effort max`），每波最多 2 条独立 `git worktree` + APFS CoW `CARGO_TARGET_DIR`
  - 跨模型审核 / 升级：Codex CLI `gpt-6.3-astra`（初审 `max`，返工复审降档 `medium`，硬伤可 `ESCALATE_NOW` 直升，非只读，隔离 worktree 验证）

## 1. 基线数据（只读 CJGUI `/Users/jiangxuanyang/Desktop/cangjie/runtime/cjgui`，`fedeeffe`）

| 指标 | 基线 (`fedeeffe`) | 目标 |
|---|---:|---|
| CJGUI 解析失败文件数 | `4`（尾逗号 1、`//` 字符串 2、`foreign` 变参 `...` 1） | **`0`**（`analysis.complete: true`） |
| FFI 标量/单层指针 `typedef`（如 `typedef uint64_t CjguiAsyncMultilineMeasureHandle;`） | `unverified`（未展开） | 标量/指针 `typedef` **正确展开并核验**；无固定底层类型的普通 C `typedef enum` 诚实报 `c_enum_underlying_type_abi_unknown` |
| CLI `analyze` 峰值 RSS | `2224.8 MiB` | **显著下降**（消除 `run_cangjie_analysis_inner` 4 份全图拷贝 + 流式输出 JSON + 提早释放中间索引） |
| CLI `analyze` 耗时 | `7.646s` | 保持或更快（含 `build_project_model` 去冗余 `canonicalize`） |
| MCP 热查询 `impact`（3 次） | `0.85–0.88s` | **`≤ 0.25s`**（有界热查缓存 + no-op scoped 零拷贝 + 消除重复 `canonicalize`） |

## 2. 分波写集与边界（严格隔离）

### Wave 1：仓颉 4 处解析失败恢复 + FFI 有界 `typedef` 展开
- **Track 1A (`feat/w1a-cangjie-parse-recovery`)**
  - 写集：`crates/cangjie/src/extractors/continuation.rs`、`crates/cangjie/src/extractors/mod.rs`（仅需时）、`crates/cangjie/src/extractors/symbol.rs`、`crates/cangjie/tests/**`
  - 目标：在不手改 `parser.c`、不引入新依赖的前提下，扩展同源 `set_included_ranges` 恢复机制覆盖真实 CJGUI 全部 4 个失败点：
    1. 单行字符串字面量内 `//` 被误判为行注释（跳过字符串内 `//` 字节并验证恢复后该位置严格落在 `stringLiteral` 内且无实质错误；保留原始字节与行/列坐标，不改写 `source`）；
    2. 调用参数列表尾逗号 `,)`（跳过紧邻 `)` 前的孤立 `,` 并验证落入 `callSuffix` 且无实质错误）；
    3. `foreign` 块函数签名变参 `, ...`（仅在 `foreign` 声明参数表内跳过 `, ...` 并验证恢复后仍为 `foreign` 函数声明，同时在 `symbol.rs` 保留变参标记/原始签名，禁止把变参 `foreign` 函数伪装成固定 arity 供 FFI 误确认）。
  - 护栏：真正畸形语法（缺括号、乱码、残缺声明、非字符串内真注释）必须继续解析失败；禁止放宽任何静态安全边界。
- **Track 1B (`feat/w1b-ffi-typedef`)**
  - 写集：`crates/cli/src/native_bindings.rs`、`crates/cli/src/mcp_server/ffi_index.rs`、`crates/cli/tests/**`
  - 目标：在 C/ObjC 头文件提取阶段建立有界 `typedef` 别名表（本文件 + 直接局部 `#include "..."`），支持多跳标量/单层指针 `typedef` 展开（含 `const` 保持与环检测），例如 `typedef uint64_t CjguiAsyncMultilineMeasureHandle;` 与 `CjguiAsyncMultilineMeasureHandle *outHandle` ↔ `CPointer<UInt64>`。
  - 护栏：拒绝 `#if`/宏条件定义、同名冲突重定义、结构体/联合体/函数指针/多级指针 `T**`；普通无固定底层类型的 `typedef enum { ... } E;` 禁止伪造 `i32` 确认，必须诚实保留 `unverified` 并给出明确原因 `c_enum_underlying_type_abi_unknown`（仅允许带显式固定底层类型如 `enum E : int32_t` 的安全展开）。

### Wave 2：峰值 RSS 瘦身 + 热查询 `impact` 冲进毫秒级
- **Track 2A (`feat/w2a-rss-and-scan`)**
  - 写集：`crates/cli/src/lib.rs`、`crates/cli/src/cangjie_bridge.rs`、`crates/cangjie/src/project.rs`、`crates/cangjie/src/graph/pipeline.rs`、`crates/cangjie/tests/**`、`crates/cli/tests/**`
  - 目标：
    1. 消除 `run_cangjie_analysis_inner` 中 `CangjieGraphOutput` → `json_val` → 克隆 `nodes`/`edges` 的多层全图副本，尽早 `drop` 中间结构；
    2. CLI `analyze` 输出改用 `BufWriter` 流式 `serde_json::to_writer_pretty`，消除 108 MiB 整块输出 `String` 峰值；
    3. `crates/cangjie/src/project.rs` 对非 symlink 目录项复用父目录已规范化路径，仅对 symlink 调用 `canonicalize()`，大幅减少热查 `source_schedule` 期间的千次 syscall；
    4. `pipeline.rs` 在阶段交接后及时释放 `symbols_by_file`/`imports_by_file`/`import_bindings`/`all_references`/`facts`。
- **Track 2B (`feat/w2b-hot-impact-cache`)**
  - 写集：`crates/cli/src/mcp_server/scoped_cache.rs`、`crates/cli/src/mcp_server/memory.rs`、`crates/cli/src/mcp_server/memory_tests.rs`、`crates/cli/src/mcp_server.rs`（仅最小接线，严守单文件冻结）、`crates/cli/tests/**`
  - 目标：
    1. 在 `get_scoped_analysis` 的 no-op 快路径（无节点/诊断被排除）避免对 23K 节点重建 HashMap 或因单大图超 256 MiB 预算而反复 miss；
    2. 新增有界 `ImpactResultCache`（存于 `McpCache`，受 256 MiB 预算与 idle/eviction 同步清理约束），在 `lookup_analysis` 新鲜度检查 + `ffi.is_current()` 通过后按完整请求键（含 `source_fingerprint`、边界、targetId、参数、平台、change、captureFlag）命中返回，把重复热查 `impact` 压进 `≤ 0.25s`；
    3. 严禁跳过文件新鲜度检查或在源码/native 头文件修改后命中旧结果。

## 3. Forbidden Set & Stop-Lines
- 禁止修改外部真实业务仓（`/Users/jiangxuanyang/Desktop/cangjie/runtime/cjgui` 严格只读）。
- 禁止新增 Cargo 依赖（`Cargo.toml` / `Cargo.lock` 不动）。
- 禁止手改 `crates/cangjie/vendor/tree-sitter-cangjie/src/parser.c`。
- 禁止新增顶层 MCP 工具或大改 `crates/cli/src/mcp_server.rs`。
- 禁止产生悬空 `CALLS` 边、禁止放松静态安全边界、禁止触碰未跟踪的 `apps/desktop/__preview.*` 与用户本地未提交治理文档。
- 合入后须通过 `scripts/codelattice-precommit-check.sh`；若原生 `detect-changes` 报 `high`/`critical`，须先向用户汇报再提交。

---

## 4. 验收结果（完工回填，2026-12-27）

### 4.1 端到端实测对比（只读 CJGUI `/Users/jiangxuanyang/Desktop/cangjie/runtime/cjgui`，全语言 `release`）

| 指标 | 初版 (`17a028f9`) | 上轮 (`fedeeffe`) | 本轮合龙后 | 累计提升 |
|---|---:|---:|---:|---|
| CJGUI 解析失败文件数 | `4` | `4` | **`0` (`complete: true`, 1,143 文件全通)** | 4 → 0（+2,129 条真实图边） |
| CLI `analyze` 峰值 RSS | `2259.6 MiB` | `2224.8 MiB` | **`1224.4 MiB`** | **-1.03 GiB (-45.8%)** |
| CLI `analyze` 耗时（冷） | `14.590s` | `7.646s` | **`7.411s`** | **1.97× 提速** |
| MCP 冷启动 `search` | `16.956s` | `9.323s` | **`8.967s`** | **1.89× 提速** |
| MCP 热查 `impact`（完整） | `1.73–1.86s` | `0.85–0.88s` | **`0.246–0.261s`（热命中）** | **~7× 提速** |
| MCP 热查 `impact`（精简） | `1.73s` | `0.85–0.86s` | **`0.256–0.258s`（热命中）** | **~6.8× 提速** |
| MCP `unboundOnly` 分页 | `0.315–0.327s` | `0.300–0.321s` | **`0.203–0.223s`** | **~1.6× 提速** |
| `callSiteIndexLimited` | 触发 (`65,536/88,027`) | `null` (`excluded: 1`) | **`null` (`excluded: 1`, 88,320 sites)** | 零截断 |
| `bindRangeTextSession` 调用归属 | `0` conf / `4` cand / `92` unattr | `0 / 4 / 92` | **`0` conf / `4` cand / `99` unattr** | +7 处原解析失败调用点恢复 |
| FFI `CjguiAsyncMultilineMeasurePoll` | `unverified` | `unverified` | 诚实保持 `unverified`；标量/单层指针 `typedef` 展开验证通过 | 零假阳性确认 |

### 4.2 多模型审核与测试闭环

- **Wave 1A (`crates/cangjie/`)**：`k3.2-flash (max)` 实现 + 1 轮返工 → `gpt-6.3-astra (max)` 初审 + `(medium)` 复审 **`VERDICT: PASS`**。
- **Wave 1B (`native_bindings.rs` + `ffi_index.rs`)**：`k3.2-flash (max)` 实现 + 1 轮返工 + `gpt-6.3-astra (medium)` 3 处 C++ 边角收口 → `gpt-6.3-astra (max)` 初审 + `(medium)` 复审 **`VERDICT: PASS`**。
- **Wave 2A (`lib.rs` + `cangjie_bridge.rs` + `project.rs` + `pipeline.rs`)**：`k3.2-flash (max)` 实现 + 1 轮返工 → `gpt-6.3-astra (max)` 初审 + `(medium)` 复审 **`VERDICT: PASS`**。
- **Wave 2B (`scoped_cache.rs` + `memory.rs` + `mcp_server.rs` 最小接线)**：`k3.2-flash (max)` 实现 + 1 轮返工 + `gpt-6.3-astra (medium)` 2 处文件头/生成清单边角收口 → `gpt-6.3-astra (max)` 初审 + `(medium)` 复审 **`VERDICT: PASS`**。
- **四线合龙全量验证**：
  - `cargo fmt --check` & `git diff --check`：**PASS**
  - `gitnexus-cangjie --features tree-sitter-cangjie`：**382 passed, 0 failed, 2 ignored**；无 feature：**114 passed, 0 failed**
  - `gitnexus-rust-core-cli`（全 8 语言，`--lib` + 7 组集成回归）：**246 passed, 0 failed**（含新增 `ffi_typedef_evidence` 5、`cangjie_analyze_streaming_contract` 4、`impact_hot_cache` 11）
  - `scripts/codelattice-mcp-memory-smoke.py target/release/codelattice`：**PASS**（idle 活跃堆 `112 KiB`，峰值 footprint `508.3M → 443.0M`）
  - `scripts/codelattice-precommit-check.sh`：**PASS (exit 0)**；原生 `detect-changes` 报 **`risk: critical`**（15 跟踪文件、100 变更符号、17 受影响项目，源于 `mcp_server.rs` / `lib.rs` / `crates/cangjie/` 结构性扇出），按 `AGENTS.md` 在提交前向用户报备。
