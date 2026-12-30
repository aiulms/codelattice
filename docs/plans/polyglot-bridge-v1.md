# 跨语言调用桥（Polyglot Bridge）静态连接引擎 v1

- **Risk Tier:** L3（跨语言图谱边契约、`webui.snapshot.v1` 扩展、`mcp_server.rs` 轻量挂载）
- **Date:** 2026-12-30
- **Status:** Completed

## 1. 目标与范围

新建独立、无状态的跨语言静态桥接模块 `crates/cli/src/polyglot_bridge.rs`，在 `codelattice analyze-workspace`（`webui.snapshot.v1`）与 `codelattice_cross_project_impact`（非受保护工作区）中打通三类高置信度、显式写明 ABI 的跨语言边界：

1. **仓颉 FFI（`cangjie-ffi`）**：`foreign func` ↔ 同工作区 C / ObjC 非 `static` 定义、C++ 显式 `extern "C"` 定义。
2. **Go CGO（`go-cgo`）**：`import "C"` 且显式调用 `C.<fn>()` ↔ 同工作区 C / C++（`extern "C"`）非 `static` 定义。
3. **ArkTS / TS / JS NAPI（`napi`）**：C++ `DECLARE_NAPI_*` / `napi_property_descriptor` / `napi_create_function` 注册表 ↔ ArkTS / TS / JS 显式模块导入调用或 `.d.ts` / `declare` 声明。

## 2. 边界、链接语义与 Stop-lines

- **宁缺毋滥（唯一匹配原则）**：仅当显式 ABI 绑定唯一命中单一原生定义时才产出硬 `BRIDGES` 边（`webui.snapshot.v1` 归一化为 `kind: "bridges"`）；出现多个候选定义一律写入 `polyglotBridges.ambiguous`，禁止产出硬边。
- **链接性区分**：
  - `cangjie-ffi` 与 `go-cgo` 目标集合 `c_abi_defs` 严禁纳入头文件声明、`static` 内部链接函数以及非 `extern "C"` 的 C++ 修饰符号。
  - `napi` 的 C++ 处理函数（如 OpenHarmony / Node-API 惯例的 `static napi_value Foo(...)`）允许为 `static`，仅在注册所在 `.cpp` 文件内（或同命名空间项目唯一定义）解析。
- **零悬空边**：每条 `BRIDGES` 边落盘前必须校验 `source` 与 `target` 同时存在于合并图节点 ID 集合；`webui_snapshot.rs` 优先保留桥接端点节点与桥接边，防止被 `MAX_NODES` / `MAX_EDGES` 截断丢失。
- **泛型/停用词防误连**：NAPI 无匹配模块名导入时，拒绝 `get`/`set`/`on`/`off`/`push` 等高频短词；CGO 跳过 `CString`/`malloc`/`free`/`sizeof` 等内置伪函数。
- **诚实说明**：`limitations.notes` 继续保留 `"Cross-language calls are NOT resolved"` 兼容子串；有桥接边时明确写明仅解析显式静态 FFI/CGO/NAPI 桥，动态反射 / HTTP / RPC 仍未解析。
- **受保护活仓边界**：`handle_cross_project_impact` 仅在 `!protected` 时调用 `attach_cross_project_bridge_hints`，保持受保护工作区 `projectContentRead: false` 不变。
- **零新增顶层 MCP 工具**；默认特性（无可选 `tree-sitter-*`）下必须 0 error、0 warning 编译通过。
- **不触碰红线文件**：不修改 `AGENTS.md`、`docs/cangjie-support.md`、`docs/plans/codelattice-orchestration-rules.md` 及任何桌面真实仓库。

## 3. 文件级设计

| 文件 | 变更 |
|---|---|
| `crates/cli/src/polyglot_bridge.rs` | 新增三族静态跨语言桥发现引擎与有界按需 `attach_cross_project_bridge_hints` |
| `crates/cli/src/lib.rs` | 注册 `pub(crate) mod polyglot_bridge;` |
| `crates/cli/src/workspace_analyze.rs` | 接入 `objc` 子图与 `discover_polyglot_bridges`，写入 `polyglotBridges` 摘要与更新后 `limitations.notes` |
| `crates/cli/src/webui_snapshot.rs` | `BRIDGES`/`CALLS_FFI` 归一化为 `bridges`；截断窗口优先保桥端点与桥边；补 `bridgeEdgeCount` 与可选桥属性 |
| `crates/cli/src/mcp_server.rs` | `handle_cross_project_impact` 增加 3 行 `!protected` 钩子挂载 `polyglotBridgeHints` |
| `crates/workspace-model/src/lib.rs` | `SUPPORTED_MANIFESTS` 补入 `("oh-package.json5", "arkts")`，让 ArkTS 项目可被 `inspect`/`analyze-workspace` 发现 |
| `crates/cli/tests/polyglot_bridge_contract.rs` | 端到端契约测试（Cangjie FFI、Go CGO、ArkTS/TS NAPI、歧义拦截、MCP 提示） |

## 4. Verification & Closure

### 联调中顺手修复的真实世界问题
1. **C / C++ 节点 `symbolKind` 大小写对齐**：`crates/c` 与 `crates/cpp` 输出驼峰 `functionDefinition`（小写化后为 `functiondefinition`），而非 `function`/`function-definition`；已统一匹配。
2. **重叠目录假性歧义防护**：`c_abi_defs` 按物理 `(source_path, name)` 去重（优先短相对路径），防止父子重叠项目把同一 `.c` 扫入两个命名空间后误报歧义。
3. **`CMakeLists.txt` 纯 C++ 项目误判为 C**：在 `workspace_analyze.rs` 新增 `area_prefers_cpp`，目录下含 `.cpp/.cc/.cxx/.hpp/.hh/.hxx` 且无 `.c` 时自动改走 C++ 分析器。
4. **`oh-package.json5` ArkTS 清单缺失**：在 `crates/workspace-model/src/lib.rs` 的 `SUPPORTED_MANIFESTS` 补入 `("oh-package.json5", "arkts")`，打通 ArkTS NAPI 工作区发现。

### 测试结果
- `cargo fmt --check` & `git diff --check`：PASS
- `cargo check -p gitnexus-rust-core-cli`（默认特性）：`polyglot_bridge.rs` **0 warning**
- `gitnexus-workspace-model`：**19 + 4 + 12 + 2 pass**
- `polyglot_bridge` unit：**2/2 pass**
- `workspace_analyze` unit：**5/5 pass**
- `polyglot_bridge_contract`（9 特性）：**4/4 pass**（Cangjie FFI ↔ C/C++ `extern "C"`/ObjC + static/header/mangled 拒绝 + 重复定义入 `ambiguous`；Go CGO ↔ C + 内置伪函数与非 CGO 拒绝；ArkTS `router.pushRoute` & TS `declare function` ↔ C++ `static` NAPI handler + 泛型 `push` 拒绝；MCP `codelattice_cross_project_impact` 返回 `polyglotBridgeHints`）
- `analyze_workspace`：**4/4 pass**
- `multilang_delta_overlay`（9 特性）：**9/9 pass**
- `project_scope_contract`（9 特性）：**8/8 pass**
- `scripts/webui-snapshot-smoke.sh --full`：**8/8 pass, 0 fail**

### 真实仓库只读烟测（Debug 二进制，未修改桌面原仓）
| 仓库 | 耗时 | 识别语言 | nodes / edges | dangling | bridges / amb |
|---|---|---|---|---|---|
| `cjgui-linux-sync-20261207` | 115 ms | `["cangjie"]` | 55 / 57 | **0** | 0 / 0（无混合原生侧） |
| `bgfx4cj` | 1678 ms | `["cangjie"]` | 145 / 143 | **0** | 0 / 0（无混合原生侧） |
| `ag-ui` | 15392 ms | `["cpp","go","python","rust","shell","typescript"]` | 150 / 257 | **0** | 0 / 0（**6 语言零误报**） |
| `CangHui` / `cangjiegui` | >45 s 超时 | — | — | — | 超大仓 debug 模式下超出 45s 烟测窗（Release 下待后续单独评估） |
