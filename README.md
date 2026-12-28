# CodeLattice

**给 AI 编程助手的本地代码图谱与变更审查引擎——改代码之前，先查清谁在调用它、哪些位置还没确认、改完还剩什么没核查。**

CodeLattice 用 Rust 对本地源码做只读静态分析，把包、文件、符号、调用、依赖与跨语言绑定连成可复现的证据图。通过精简的 **6 工具 MCP 门面**，AI 助手（Codex、Claude Code / Desktop、OpenCode、Antigravity 等）可以用极少上下文完成影响分析、改前/改后对比和回归测试定位；你也可以直接用 CLI 跑质量门禁，或在浏览器 / 桌面工作台里可视化浏览图谱。

**10 种语言** · [核心优势](#核心优势) · [典型场景](#从一个改动开始) · [支持语言](#支持语言) · [快速开始](#快速开始) · [接入 AI 助手](#接入-ai-助手) · [可视化工作台](#可视化工作台) · [English](docs/README.en.md)

[![zread](https://img.shields.io/badge/Ask_Zread-_.svg?style=flat&color=00b0aa&labelColor=000000&logo=data%3Aimage%2Fsvg%2Bxml%3Bbase64%2CPHN2ZyB3aWR0aD0iMTYiIGhlaWdodD0iMTYiIHZpZXdCb3g9IjAgMCAxNiAxNiIgZmlsbD0ibm9uZSIgeG1sbnM9Imh0dHA6Ly93d3cudzMub3JnLzIwMDAvc3ZnIj4KPHBhdGggZD0iTTQuOTYxNTYgMS42MDAxSDIuMjQxNTZDMS44ODgxIDEuNjAwMSAxLjYwMTU2IDEuODg2NjQgMS42MDE1NiAyLjI0MDFWNC45NjAxQzEuNjAxNTYgNS4zMTM1NiAxLjg4ODEgNS42MDAxIDIuMjQxNTYgNS42MDAxSDQuOTYxNTZDNS4zMTUwMiA1LjYwMDEgNS42MDE1NiA1LjMxMzU2IDUuNjAxNTYgNC45NjAxVjIuMjQwMUM1LjYwMTU2IDEuODg2NjQgNS4zMTUwMiAxLjYwMDEgNC45NjE1NiAxLjYwMDFaIiBmaWxsPSIjZmZmIi8%2BCjxwYXRoIGQ9Ik00Ljk2MTU2IDEwLjM5OTlIMi4yNDE1NkMxLjg4ODEgMTAuMzk5OSAxLjYwMTU2IDEwLjY4NjQgMS42MDE1NiAxMS4wMzk5VjEzLjc1OTlDMS42MDE1NiAxNC4xMTM0IDEuODg4MSAxNC4zOTk5IDIuMjQxNTYgMTQuMzk5OUg0Ljk2MTU2QzUuMzE1MDIgMTQuMzk5OSA1LjYwMTU2IDE0LjExMzQgNS42MDE1NiAxMy43NTk5VjExLjAzOTlDNS42MDE1NiAxMC42ODY0IDUuMzE1MDIgMTAuMzk5OSA0Ljk2MTU2IDEwLjM5OTlaIiBmaWxsPSIjZmZmIi8%2BCjxwYXRoIGQ9Ik0xMy43NTg0IDEuNjAwMUgxMS4wMzg0QzEwLjY4NSAxLjYwMDEgMTAuMzk4NCAxLjg4NjY0IDEwLjM5ODQgMi4yNDAxVjQuOTYwMUMxMC4zOTg0IDUuMzEzNTYgMTAuNjg1IDUuNjAwMSAxMS4wMzg0IDUuNjAwMUgxMy43NTg0QzE0LjExMTkgNS42MDAxIDE0LjM5ODQgNS4zMTM1NiAxNC4zOTg0IDQuOTYwMVYyLjI0MDFDMTQuMzk4NCAxLjg4NjY0IDE0LjExMTkgMS42MDAxIDEzLjc1ODQgMS42MDAxWiIgZmlsbPSIjZmZmIi8%2BCjxwYXRoIGQ9Ik00IDEyTDEyIDRMNCAxMloiIGZpbGw9IiNmZmYiLz4KPHBhdGggZD0iTTQgMTJMMTIgNCIgc3Ryb2tlPSIjZmZmIiBzdHJva2Utd2lkdGg9IjEuNSIgc3Ryb2tlLWxpbmVjYXA9InJvdW5kIi8%2BCjwvc3ZnPg%3D%3D&logoColor=ffffff)](https://zread.ai/aiulms/codelattice) [![AtomGit](https://atomgit.com/aiulms/codelattice/star/new_badge.svg)](https://atomgit.com/aiulms/codelattice)

![CodeLattice 代码图谱观测舱：以三维模块星环实时展示高置信调用、低置信待核对与跨模块 2 跳波及](docs/assets/observatory-hero-5s.gif)

---

## 核心优势

| 优势维度 | CodeLattice 怎么做 | 解决什么痛点 |
| --- | --- | --- |
| **诚实分桶的调用证据** | 把调用关系拆为 **已确认（`confirmed`）/ 候选（`candidate`）/ 未归属（`unattributed`）/ 有据排除（`excluded`）/ 覆盖缺口（`gaps`）** 五类，并同步给出推荐回归测试 | 拒绝「搜不到调用就误判死代码」，不伪造调用边，让 AI 清楚知道哪里必须人工或源码复核 |
| **改前 / 改后闭环对比** | `codelattice_change_review` 支持 `compare_impact` 与基线对比（缓存指纹或任意 Git ref），即使改了函数签名/参数个数也能跨签名追踪，自动产出 `scopeDrift`、`gapDelta`、`testDelta` 与剩余核查清单 | 改完代码不再凭感觉复查，直接核对哪些调用点已经跟着改好、哪些还漏在外面 |
| **专为 AI 省 Token、快响应、稳内存** | 默认仅暴露 **6 个精简门面工具**（`full` 保留 50 个调试工具），内置分页、紧凑摘要、按需 `source` 条件片段取证、多核并行解析与热查结果缓存；256 MiB 有界缓存预算 + 空闲自动回收 | 不撑爆 AI 上下文窗口，不因大仓库卡死会话，长驻 MCP 进程不发生内存泄漏 |
| **深度仓颉与跨语言 FFI 静态核对** | 原生支持仓颉 `cjpm.toml` 本地路径依赖闭包、`examples`/`templates`/`probe` 消费范围披露与按需纳入、`@When` 平台条件分区、封闭类型/局部构造有界绑定、同源语法恢复；支持 **仓颉 ↔ C / ObjC 双向 FFI ABI 核对**（含定宽标量、单层指针 `const` 保持、本地 `#include` 有界 `typedef` 展开、`@C` 原生回调与头文件变更 `ffiSnapshotStale` 告警） | 弥补仓颉与原生混合工程缺少跨语言静态影响分析的空白，同时严守 ABI 安全边界（绝不误确认 `struct`/多级指针/无固定底层类型 `enum`） |
| **10 种语言统一图谱与确定性门禁** | 统一图契约与 7 项质量门（0 悬空边、0 重复三元组、确定性输出、外部符号标注等），支持 `--strict` CI 门禁；100% 本地只读，不上传源码、不执行目标代码 | 一套工具覆盖多语言 monorepo / 工作区，输出可重复、可审计、适合接入提交前检查 |

> **真实大仓实测参考（只读 1,143 文件 / 88,320 调用点仓颉项目，全语言 `release` 构建）**：多核冷分析约 **7.4s**、峰值 RSS 约 **1.22 GiB**、MCP 热查 `impact` 约 **0.25s**、解析失败 **0**；MCP 空闲回收后缓存归零（活跃堆 ~112 KiB）。实际耗时与内存随项目规模和硬件变化。

---

## 从一个改动开始

> 我要改编辑器的保存或文本会话逻辑。哪些入口会走到这里？哪些调用还不能确定？改完签名后有没有漏改调用方或测试？

| 想弄清的问题 | CodeLattice 提供的结构化依据 |
| --- | --- |
| 三个模块都定义了 `save`，我要改哪个？ | 按工作区、项目、文件和限定名定位声明，支持重载区分与按需条件源码片段取证。 |
| 改了函数签名，谁会受影响？ | 给出五桶调用证据（已确认/候选/未归属/有据排除/缺口）、`@When` 平台分区、上下游调用链和建议回归测试。 |
| 这次改动漏改了什么？ | 用 `detect-changes` 或 `compare_impact` 把 Git 差异映射到符号，对比改前基线列出范围漂移、缺口变化和剩余待复核项。 |
| 仓颉调了 C/ObjC 原生函数，改头文件会不会炸 ABI？ | 核对 `foreign` / `@C` 绑定签名、定宽标量、单层指针 `const` 与本地 `#include` `typedef`，头文件一改即报 `ffiSnapshotStale`。 |
| 仓库里有十几个子项目，应该从哪看起？ | 自动识别工作区与项目根边界，输出跨项目依赖图与 `readFirst` 阅读顺序。 |

**没有查到调用方，不能直接判定函数可以删除。** 动态派发、宏、反射或未覆盖消费目录都可能存在真实调用；CodeLattice 会主动把证据与缺口一并列出，辅助你决定读哪些源码、跑哪些测试。

---

## 支持语言

当前 `Cargo.toml` 版本为 `0.17.0-beta.3`（`master` 源码已包含最新的改前/改后闭环对比、仓颉解析恢复、FFI 有界 `typedef` 与并行/缓存加速）。下表对应 `scripts/install-mcp.sh --build` 构建的全语言版本；预编译包请查看 [GitCode Releases](https://gitcode.com/aiulms/codelattice/releases)。

| 语言 | 可以查什么 | 需要另行核实（明确边界） |
| --- | --- | --- |
| **仓颉 Cangjie** | `cjpm.toml` 本地路径依赖闭包、跨文件引用、封闭类型/局部构造有界绑定、`@When` 平台分区、同源语法恢复与同名候选 | 开放继承动态派发、宏展开与完整类型推断 |
| **Rust** | Cargo workspace/模块、bin→lib 跨目标调用、`use`/re-export 绑定、标准库常用类型/trait 启发式与依赖 | trait solving、宏展开和完整 `cfg` 求值 |
| **ArkTS** | HarmonyOS 组件、`.ets` 模块解析、`build` 方法和 UI 调用 | 复杂装饰器和完整 ArkUI DSL 语义 |
| **TypeScript** | `tsconfig` 路径别名、工作区包导入、类型引用和调用关系 | 依赖完整类型推断的动态调用 |
| **JavaScript** | JS / JSX / MJS / CJS 中的 ESM 与 CommonJS 依赖和调用 | 运行时动态拼接的模块路径 |
| **Python** | 包导入、相对导入、再导出和函数调用 | 动态导入、`eval`/`getattr` 与运行时替换 |
| **C** | 头文件、直接调用、编译数据库包含路径及 FFI 标量/指针/有界 `typedef` 签名 | 复杂宏展开与函数指针 |
| **C++** | 符号、头文件依赖和调用线索 | 模板实例化、完整重载决议与虚调用 |
| **Objective-C** | `.m` 与关联 `.h` 声明、消息选择器、C 函数调用及 FFI 绑定 | 动态派发、Xcode 构建配置和 `.mm` 文件 |
| **Shell** | 脚本函数、`source` 依赖、命令调用和环境变量 | 复杂参数展开与运行时条件分支 |

### 跨语言 FFI 核对示例

仓颉里的 `width()` 调用了 `measure(12)`，实现在 C 文件里。可以沿着仓库内置样例逐步核对：

[仓颉调用点和 foreign 声明](fixtures/dev-queries/cj/src/main.cj) → [显式绑定表](fixtures/dev-queries/bindings.json) → [C 头文件](fixtures/dev-queries/native/display.h) → [C 实现](fixtures/dev-queries/native/display.c)

FFI 核对提供本地静态 ABI 证据（支持定宽标量、单层指针 `const` 保持、本地 `#include` 有界 `typedef` 展开与 `@C` 原生调用方），对无固定底层类型的普通 C `enum`、结构体、多级指针和宏保持保守不误报；实际链接与运行仍需构建测试验证。

---

## 快速开始

### 从源码构建（推荐，获取最新全部增强）

需要 Git、Rust/Cargo、Bash；自检脚本还需要 Python 3。环境准备见 [入门指南](docs/getting-started.md) 和 [Linux / openEuler 构建指南](docs/platforms/linux-openeuler.md)。

```bash
git clone https://gitcode.com/aiulms/codelattice.git
cd codelattice
bash scripts/install-mcp.sh --build

target/release/codelattice analyze \
  --root fixtures/rust/portable-smoke \
  --language rust \
  --format json
```

国内也可从 AtomGit 克隆：`git clone https://atomgit.com/aiulms/codelattice.git`；GitHub 镜像：`git clone https://github.com/aiulms/codelattice.git`。

在 JSON 里搜索 `multiply`，可以看到从 `main` 指向 `multiply` 的 `CALLS` 关系（对照 [调用位置](fixtures/rust/portable-smoke/src/main.rs) 与 [函数定义](fixtures/rust/portable-smoke/src/lib.rs)）。分析自己的项目时替换 `--root`，不确定语言可用 `--language auto`，接入 CI 质量门禁可追加 `--strict`。

### 使用预编译 Release 二进制

macOS Apple Silicon 用户可在 [Releases](https://gitcode.com/aiulms/codelattice/releases) 查看最新带 `darwin-arm64` 附件的版本，并用校验脚本安装（下例以 `v0.17.0-beta.2` 为例，请替换为目标 Release tag）：

```bash
export CODELATTICE_TOOL_DIR="$HOME/.local/share/codelattice-tool"
bash scripts/install-release.sh \
  --version v0.17.0-beta.2 \
  --install-dir "$CODELATTICE_TOOL_DIR"
"$CODELATTICE_TOOL_DIR/codelattice-mcp.sh" --self-test
```

安装器会校验下载文件的 SHA-256 并安装稳定的 MCP 启动脚本。完整安装、升级与回滚见 [安装指南](docs/release-install.md) 和 [升级指南](docs/release/upgrade.md)。

---

## 接入 AI 助手

通过标准 stdio MCP 为 Codex、Claude Code / Desktop、OpenCode、Antigravity 等客户端提供本地代码图谱与变更审查上下文。默认 `ai` 模式只暴露 **6 个门面工具**（`codelattice_workflow`、`codelattice_project`、`codelattice_symbol`、`codelattice_change_review`、`codelattice_workspace`、`codelattice_cache`），避免把 50 个底层调试工具灌进模型上下文。

源码构建后，先晋级到稳定目录（开发仓改代码不会影响正在运行的客户端）：

```bash
export CODELATTICE_TOOL_DIR="$HOME/.local/share/codelattice-tool"
bash scripts/promote-to-local-tool.sh --install-dir "$CODELATTICE_TOOL_DIR"
"$CODELATTICE_TOOL_DIR/codelattice-mcp.sh" --self-test
```

若已用 release 安装器安装可跳过上一步，随后打印客户端配置片段：

```bash
bash scripts/install-mcp.sh --print-config --install-dir "$CODELATTICE_TOOL_DIR"
```

脚本只打印配置，不自动修改你的客户端设置。接入后可以直接试问：

> 用 CodeLattice 分析 `fixtures/rust/portable-smoke`。谁调用了 `multiply`？请给出调用方、未确认缺口和源码依据，并检查 `add` 有几个同名定义。

完整配置、工具选择和大项目异步流见 [MCP 使用指南](docs/guides/ai-mcp-tool-guide.md)；更多实战提问模板见 [提示词示例](docs/guides/ai-prompt-cookbook.md)。

---

## 可视化工作台

| 入口 | 适合的用法 | 当前范围 |
| --- | --- | --- |
| **Web Observatory（代码图谱观测舱）** | 沉浸式 3D 模块星环、1 跳 / 2 跳调用光束、调用流向视图与本地 Git 改动高亮 | 独立轻量 Web 服务，与 MCP 完全解耦，关闭即零内存占用 |
| **WebUI / Snapshot Viewer** | 在浏览器中查看快照、搜索符号、浏览调用图谱与审查摘要 | 经典本地 Web 入口，支持 Runner 分析与工作区选择 |
| **Desktop Workbench** | 联动结构树、G6 力导向图谱、上下游证据与带证据引用的项目对话 | Tauri 2 桌面 P0 开发构建；签名安装器与自动更新需独立发布门禁 |

在仓库根目录启动代码图谱观测舱（按需随开随关，不干扰后台 Agent 的 MCP）：

```bash
bash scripts/codelattice-ui.sh
```

如需启动经典 Snapshot Viewer：`bash scripts/webui-runner.sh --open`。

桌面工作台将静态事实图谱与模型解释严格分离：无模型时仪表盘与关系检查完全可用，模型解释需要显式触发且不会写回事实图谱，API Key 仅存于系统钥匙串。

[WebUI 使用指南](docs/webui/beta-user-guide.md) · [桌面 Workbench 使用指南](docs/webui/workbench-user-guide.md) · [桌面构建说明](apps/desktop/README.md)

---

## 本地安全与能力边界

- **本地只读运行**：不依赖云端索引，不上传源码，不执行目标项目代码、构建脚本或测试脚本。
- **可选模型隐私隔离**：桌面工作台连接远程模型时仅发送结构化图证据（默认不发送源码正文），接入本地 Ollama 可全部留在本机；通过外部 MCP 客户端使用时，数据处理取决于该客户端与模型配置，详见 [工作台隐私边界](docs/webui/workbench-user-guide.md#4-模型池)。
- **明确静态边界**：不做完整类型推断、Rust trait solving、宏展开或完整 C/C++ 预处理；所有不确定位置都带 `confidence` / `reason` / `gaps` 披露，绝不伪造确定性调用边。
- **辅助审查而非运行证明**：影响范围、死代码候选与 FFI 静态校验均需结合源码阅读、编译和测试验证。

---

## 文档导航

| 想了解什么 | 入口 |
| --- | --- |
| 安装、首次分析与平台准备 | [入门](docs/getting-started.md) · [安装](docs/release-install.md) · [Linux / openEuler](docs/platforms/linux-openeuler.md) |
| 仓颉项目专项指南 | [仓颉支持指南](docs/cangjie-support.md) |
| AI 工具接入与实战提示词 | [MCP 指南](docs/guides/ai-mcp-tool-guide.md) · [提示词示例](docs/guides/ai-prompt-cookbook.md) |
| 完整 CLI 命令、语言细节与验证 | [CLI 与工程参考](docs/guides/cli-reference.md) · [已知局限](docs/decisions/known-limitations.md) |
| 图谱、输出与 MCP 契约 | [统一输出契约](docs/architecture/unified-output-contract.md) · [MCP 契约](docs/architecture/mcp-v0-contract.md) |
| 版本变化与验证矩阵 | [CHANGELOG](CHANGELOG.md) · [验证矩阵](docs/release/smoke-matrix.md) · [升级](docs/release/upgrade.md) |
| 构建发行包与贡献治理 | [打包说明](docs/release-packaging.md) · [开发治理](AGENTS.md) |
| 反馈与讨论 | [Issues](https://gitcode.com/aiulms/codelattice/issues) · [项目讨论](https://gitcode.com/aiulms/codelattice/discussions) |

中文 README 为维护基准，[英文说明](docs/README.en.md) 为参考入口。历史 Cargo package / 兼容二进制名 `gitnexus-rust-core-cli` 仅用于迁移，外部命令推荐使用 `codelattice`。

## License

[MIT License](LICENSE)
