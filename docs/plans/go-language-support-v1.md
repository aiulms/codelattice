# Go Language Support v1（L3 合并任务单）

## 范围与目标
为 CodeLattice 新增原生 Go 语言支持（`crates/go` = `gitnexus-go`，feature `tree-sitter-go`，`tree-sitter-go = "0.25"`），接入 workspace 自动探测、CLI（`analyze`/`quality`/`summary`/`inspect`/`analyze-workspace`）、`go_bridge`、`engine_bridge`、`ai_runtime`、`mcp_facade` 及 `mcp_server.rs` 现有工具枚举。

## Stop-lines 与约束
- 纯静态分析：不执行 `go` 工具链（禁止 `go list`/`go mod`）。
- 图完整性：0 重复节点、0 重复边、0 悬空边；`CALLS` 按 `(source, target)` 聚合保留 `callCount` 与 `lines`。
- `mcp_server.rs` 冻结约束：不新增顶层 MCP 工具，不重构现有 handler，仅补充 `"go"` 语言分支与 schema enum。
- 不修改外部/桌面仓库与历史无关文档。

## 核心能力
- **项目与清单**：`go.mod`/`go.work` 解析（含 `module`、`go`、`require`、本地相对 `replace`）、无 manifest `.go` 目录兜底；跳过隐藏目录及 `vendor`/`testdata`/`node_modules`/`target`/`dist`/`build`。
- **AST 提取（单文件一次解析，rayon 并行复用 parser）**：package、函数、方法（值/指针/泛型接收者）、结构体（具名字段类型 + 匿名嵌入）、接口（方法集 + 嵌入接口）、顶层 const/var、import（单行/块导入/别名/`_`/`.`/`/v2` 主版本后缀）、`go`/`defer` 与泛型调用解包。
- **调用解析与证据**：
  - 选择器调用：导入包导出函数、局部/参数/字面量/`new(T)`/类型断言及链式字段类型提示、有界结构体匿名嵌入 BFS（防环，`MAX_EMBED_DEPTH = 6`）、接口方法鸭子类型保守匹配、标准库与通用方法降噪、唯一方法兜底。
  - 裸调用：内建函数降噪、跨同包多文件函数匹配、dot-import 匹配、唯一顶层函数兜底。
  - 统一输出 `callEvidence.v1`（`unresolvedCalls`、`possibleCallerIds`、`additionalCallerOffsets`）。

## 验证结果
- **编译与单测**：
  - `cargo fmt --check`、`git diff --check`：**PASS**
  - `gitnexus-go`（默认特性 & `--features tree-sitter-go`）：**0 警告 PASS**（`parse_go_mod` + `go_module_embedding_interface_generics_and_denoise` + `go_ambiguous_calls_emit_call_evidence_reverse_index_and_handle_embed_cycles`）
  - `gitnexus-workspace-model`：**19 + 4 + 12 + 2 PASS**（`go.mod` 已迁入 `SUPPORTED_MANIFESTS`）
- **9 特性 CLI / MCP / Smoke 回归**：
  - `mcp_multilang_call_evidence`（**8/8**，含 `go_mcp_call_evidence_and_parallel_determinism` 与 Go `--strict` 并行确定性校验）、`project_scope_contract`、`arkts_typescript`、`objc_contract`、`analyze_projection_contract`、`bridge_roundtrip`：**PASS**
  - `mcp_server` 子集（`mcp_python`/`mcp_c`/`mcp_cpp`/`mcp_arkts`/`mcp_typescript`）：**PASS**
  - `scripts/webui-snapshot-smoke.sh --full`：**8/8 PASS**
  - `scripts/codelattice-precommit-check.sh --scope staged`：**PASS**（`productization_commands` + `mcp_server` 347 测试；`detect-changes` 为新增 workspace crate 接入带来的结构性 `risk: critical`，0 unsupported boundary hits）
- **只读真实 Go 仓基准（9 特性 Release 二进制）**：
  - `fixtures/go/portable-smoke`（`--language auto --strict`）：**PASS**，`nodes=16, owns=3, IMP=1, CALLS=5, dupN=0, dupE=0, dang=0, amb=0, unres0=0`
  - `ag-ui/sdks/community/go`（`--language auto` & `--language go`，`--strict`）：**PASS**，**55ms**，`owns=107, nodes=1,372, IMP=129, CALLS=1,173, dupN=0, dupE=0, dang=0`（`same-package=632`, `typed-receiver=195`, `imported-package=184`, `unique-method=146`, `interface-impl=12`）
  - `ag-ui/integrations/community/genkit/go/genkit`（`--language go --strict`）：**PASS**，**12ms**，`owns=2, nodes=23, CALLS=12, dupN=0, dupE=0, dang=0`
- **Bridge 格式验证**：`--format gitnexus-rc` 已验证正常产出（见最终回复）。
