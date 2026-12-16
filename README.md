# CodeLattice

**给 AI 编程助手的本地代码图谱。改一个函数之前，先查清谁在调用它。**

CodeLattice 用 Rust 静态分析源码，把定义、引用、调用和依赖连成图。通过 MCP，AI 可以从一个函数名追到调用它的文件，再结合 Git 差异列出需要复查的代码。你也可以直接用命令行查询，或在浏览器里查看图谱。

**10 种语言** · [接入 AI 助手](#接入-ai-助手) · [快速开始](#快速开始) · [支持语言](#支持语言) · [可视化工作台](#可视化工作台) · [English](docs/README.en.md)

[![zread](https://img.shields.io/badge/Ask_Zread-_.svg?style=flat&color=00b0aa&labelColor=000000&logo=data%3Aimage%2Fsvg%2Bxml%3Bbase64%2CPHN2ZyB3aWR0aD0iMTYiIGhlaWdodD0iMTYiIHZpZXdCb3g9IjAgMCAxNiAxNiIgZmlsbD0ibm9uZSIgeG1sbnM9Imh0dHA6Ly93d3cudzMub3JnLzIwMDAvc3ZnIj4KPHBhdGggZD0iTTQuOTYxNTYgMS42MDAxSDIuMjQxNTZDMS44ODgxIDEuNjAwMSAxLjYwMTU2IDEuODg2NjQgMS42MDE1NiAyLjI0MDFWNC45NjAxQzEuNjAxNTYgNS4zMTM1NiAxLjg4ODEgNS42MDAxIDIuMjQxNTYgNS42MDAxSDQuOTYxNTZDNS4zMTUwMiA1LjYwMDEgNS42MDE1NiA1LjMxMzU2IDUuNjAxNTYgNC45NjAxVjIuMjQwMUM1LjYwMTU2IDEuODg2NjQgNS4zMTUwMiAxLjYwMDEgNC45NjE1NiAxLjYwMDFaIiBmaWxsPSIjZmZmIi8%2BCjxwYXRoIGQ9Ik00Ljk2MTU2IDEwLjM5OTlIMi4yNDE1NkMxLjg4ODEgMTAuMzk5OSAxLjYwMTU2IDEwLjY4NjQgMS42MDE1NiAxMS4wMzk5VjEzLjc1OTlDMS42MDE1NiAxNC4xMTM0IDEuODg4MSAxNC4zOTk5IDIuMjQxNTYgMTQuMzk5OUg0Ljk2MTU2QzUuMzE1MDIgMTQuMzk5OSA1LjYwMTU2IDE0LjExMzQgNS42MDE1NiAxMy43NTk5VjExLjAzOTlDNS42MDE1NiAxMC42ODY0IDUuMzE1MDIgMTAuMzk5OSA0Ljk2MTU2IDEwLjM5OTlaIiBmaWxsPSIjZmZmIi8%2BCjxwYXRoIGQ9Ik0xMy43NTg0IDEuNjAwMUgxMS4wMzg0QzEwLjY4NSAxLjYwMDEgMTAuMzk4NCAxLjg4NjY0IDEwLjM5ODQgMi4yNDAxVjQuOTYwMUMxMC4zOTg0IDUuMzEzNTYgMTAuNjg1IDUuNjAwMSAxMS4wMzg0IDUuNjAwMUgxMy43NTg0QzE0LjExMTkgNS42MDAxIDE0LjM5ODQgNS4zMTM1NiAxNC4zOTg0IDQuOTYwMVYyLjI0MDFDMTQuMzk4NCAxLjg4NjY0IDE0LjExMTkgMS42MDAxIDEzLjc1ODQgMS42MDAxWiIgZmlsbD0iI2ZmZiIvPgo8cGF0aCBkPSJNNCAxMkwxMiA0TDQgMTJaIiBmaWxsPSIjZmZmIi8%2BCjxwYXRoIGQ9Ik00IDEyTDEyIDQiIHN0cm9rZT0iI2ZmZiIgc3Ryb2tlLXdpZHRoPSIxLjUiIHN0cm9rZS1saW5lY2FwPSJyb3VuZCIvPgo8L3N2Zz4K&logoColor=ffffff)](https://zread.ai/aiulms/codelattice) [![AtomGit](https://atomgit.com/aiulms/codelattice/star/new_badge.svg)](https://atomgit.com/aiulms/codelattice)

## 从一个改动开始

> 我要改编辑器的保存逻辑。哪些入口会走到这里？哪些调用还不能确定？请给出文件位置和建议回归的场景。

| 想弄清的问题 | CodeLattice 可以提供的依据 |
| --- | --- |
| 三个模块都定义了 `save`，我要改哪个？ | 按项目、文件和符号定位声明，查看周围源码，区分同名实现。 |
| 改了签名，谁会受影响？ | 沿调用关系向上查找调用方，向下查看依赖，结合置信度和解析依据复核。 |
| 这次提交漏改了什么？ | 把 Git 差异对应到符号，检查受影响的代码、相关测试和文档。 |
| 仓库里有多个项目，应该从哪看起？ | 识别工作区和项目根目录，先看各项目摘要，再进入具体模块。 |

**没有查到调用方，不能直接判定函数可以删除。** 动态派发、宏和解析失败都可能让静态图漏掉真实调用。让 AI 同时列出证据和缺口，再决定要读哪些源码、跑哪些测试。

## 支持语言

当前源码版本为 `0.17.0-beta.3`。下表对应 `scripts/install-mcp.sh --build` 构建的全语言版本。预编译包的版本与能力请查看 [GitCode Releases](https://gitcode.com/aiulms/codelattice/releases)。

| 语言 | 可以查什么 | 需要另行核实 |
| --- | --- | --- |
| 仓颉 Cangjie | cjpm 项目、跨文件引用、成员调用和同名候选 | 重载、接口派发与完整类型绑定 |
| Rust | Cargo 模块、导入、函数调用和依赖 | trait 求解、宏展开和条件编译 |
| ArkTS | HarmonyOS 组件、`build` 方法和 UI 调用 | 复杂装饰器和 ArkUI DSL 语义 |
| TypeScript | `tsconfig` 路径别名、工作区包导入和调用 | 依赖类型推断的调用 |
| JavaScript | JS、JSX、MJS、CJS 中的 ESM 与 CommonJS 依赖 | 运行时拼出的模块路径 |
| Python | 包导入、相对导入、再导出和函数调用 | 动态导入和运行时替换 |
| C | 头文件、直接调用和编译数据库中的包含路径 | 宏展开与函数指针 |
| C++ | 符号、头文件依赖和调用线索 | 模板实例化、重载与虚调用 |
| Objective-C | `.m` 与关联 `.h` 中的声明、消息选择器和 C 函数调用 | 动态派发、Xcode 构建配置和 `.mm` 文件 |
| Shell | 脚本函数、`source` 依赖、命令调用和环境变量 | 复杂参数展开与条件分支 |

### 一个跨语言例子

仓颉里的 `width()` 调用了 `measure(12)`，实现却在 C 文件里。可以沿着仓库中的示例逐步核对：

[仓颉调用点和 foreign 声明](fixtures/dev-queries/cj/src/main.cj) → [显式绑定表](fixtures/dev-queries/bindings.json) → [C 头文件](fixtures/dev-queries/native/display.h) → [C 实现](fixtures/dev-queries/native/display.c)

跨语言核对目前是开发工具中的实验能力，需要显式映射和匹配的签名。它能帮你找到对应源码，实际链接和运行结果仍需构建验证。

## 快速开始

### 从源码体验一次分析

需要 Git、Rust/Cargo、Bash；自检脚本还需要 Python 3。macOS / Linux 的环境准备见 [入门指南](docs/getting-started.md) 和 [Linux / openEuler 构建指南](docs/platforms/linux-openeuler.md)。

```bash
git clone https://gitcode.com/aiulms/codelattice.git
cd codelattice
bash scripts/install-mcp.sh --build

target/release/codelattice analyze \
  --root fixtures/rust/portable-smoke \
  --language rust \
  --format json
```

国内也可从 AtomGit 托管克隆：`git clone https://atomgit.com/aiulms/codelattice.git`。

在 JSON 里搜索 `multiply`，可以看到一条从 `main` 指向 `multiply` 的 `CALLS` 关系。对照 [调用位置](fixtures/rust/portable-smoke/src/main.rs) 和 [函数定义](fixtures/rust/portable-smoke/src/lib.rs)，就能读懂这条结果。换成自己的项目时，修改 `--root`，不确定语言可用 `--language auto`。

### 使用已发布的二进制

以下命令以 `v0.17.0-beta.2` 为例。macOS Apple Silicon 用户可在 [Releases](https://gitcode.com/aiulms/codelattice/releases) 选择带 `darwin-arm64` 附件的版本。克隆仓库后，在仓库根目录运行：

```bash
export CODELATTICE_TOOL_DIR="$HOME/.local/share/codelattice-tool"
bash scripts/install-release.sh \
  --version v0.17.0-beta.2 \
  --install-dir "$CODELATTICE_TOOL_DIR"
"$CODELATTICE_TOOL_DIR/codelattice-mcp.sh" --self-test
```

安装器校验下载文件的 SHA-256，并安装稳定的 MCP 启动脚本。其他平台优先使用源码构建；完整安装、升级与回滚方法见 [安装指南](docs/release-install.md) 和 [升级指南](docs/release/upgrade.md)。

## 接入 AI 助手

通过 MCP 为 Codex、Claude Desktop、OpenCode 等客户端提供项目理解与变更审查上下文。

如果使用上面的源码构建路径，先将工具复制到稳定目录：

```bash
export CODELATTICE_TOOL_DIR="$HOME/.local/share/codelattice-tool"
bash scripts/promote-to-local-tool.sh --install-dir "$CODELATTICE_TOOL_DIR"
"$CODELATTICE_TOOL_DIR/codelattice-mcp.sh" --self-test
```

如果已用 release 安装器安装，可跳过这一步。随后打印客户端配置片段：

```bash
bash scripts/install-mcp.sh --print-config --install-dir "$CODELATTICE_TOOL_DIR"
```

脚本只打印配置，不自动修改客户端设置。按对应客户端格式填入稳定目录中的 `codelattice-mcp.sh` 绝对路径。

接入后，可以用刚才的 Rust 示例试问：

> 用 CodeLattice 分析 `fixtures/rust/portable-smoke`。谁调用了 `multiply`？请列出调用方、定义位置和源码依据。再检查 `add` 有几个同名定义。

配置示例、工具选择和大项目异步查询见 [MCP 使用指南](docs/guides/ai-mcp-tool-guide.md)；更多提问方式见 [提示词示例](docs/guides/ai-prompt-cookbook.md)。

## 可视化工作台

| 入口 | 适合的用法 | 当前范围 |
|---|---|---|
| WebUI / Snapshot Viewer | 在浏览器中查看快照、搜索符号、浏览图谱与审查摘要 | 本地 Web 入口，支持 Runner 分析与工作区选择 |
| Desktop Workbench | 联动结构树、图谱、上下游证据和项目对话 | Tauri 桌面 P0 开发构建；签名安装器与自动更新需独立发布验证 |

在仓库根目录启动 WebUI：

```bash
bash scripts/webui-runner.sh --open
```

桌面工作台将静态分析结果与模型解释分开展示：选择节点或关系可以查看证据，模型解释需要显式触发，模型输出不会写回事实图谱。

[WebUI 使用指南](docs/webui/beta-user-guide.md) · [桌面 Workbench 使用指南](docs/webui/workbench-user-guide.md) · [桌面构建说明](apps/desktop/README.md)

## 本地运行与能力边界

- **分析引擎在本地运行**：不依赖云端索引，不上传源码，不执行目标项目代码、构建脚本或测试脚本。
- **模型解释是独立可选能力**：工作台连接远程模型时会发送结构化图证据；默认不发送源码正文。使用本地 Ollama 可让项目证据留在本机。通过外部 MCP 客户端使用时，数据处理还取决于该客户端和模型配置，详见 [工作台隐私边界](docs/webui/workbench-user-guide.md#4-模型池)。
- **结果有明确限制**：不做完整类型推断、Rust trait solving、宏展开或完整 C/C++ 预处理；动态行为可能无法解析，关系结果需结合置信度与诊断复核。
- **审查辅助不能替代验证**：影响范围、死代码候选和根因假设都需要结合源码、编译、测试与运行证据判断。

## 文档

| 想了解什么 | 入口 |
|---|---|
| 安装、首次分析与平台准备 | [入门](docs/getting-started.md) · [安装](docs/release-install.md) · [Linux / openEuler](docs/platforms/linux-openeuler.md) |
| 仓颉项目使用 | [仓颉支持指南](docs/cangjie-support.md) |
| AI 工具接入与场景示例 | [MCP 指南](docs/guides/ai-mcp-tool-guide.md) · [提示词示例](docs/guides/ai-prompt-cookbook.md) |
| 完整命令、语言细节和开发验证 | [CLI 与工程参考](docs/guides/cli-reference.md) |
| 图谱与接口契约 | [统一输出](docs/architecture/unified-output-contract.md) · [MCP 契约](docs/architecture/mcp-v0-contract.md) |
| 版本变化与验证范围 | [CHANGELOG](CHANGELOG.md) · [验证矩阵](docs/release/smoke-matrix.md) · [升级](docs/release/upgrade.md) |
| 构建发行包与贡献代码 | [打包说明](docs/release-packaging.md) · [开发治理](AGENTS.md) |
| 使用问题与改进建议 | [Issues](https://gitcode.com/aiulms/codelattice/issues) · [项目讨论](https://gitcode.com/aiulms/codelattice/discussions) |

中文 README 为维护基准，[英文说明](docs/README.en.md) 为参考入口。历史 Cargo package / 兼容二进制名 `gitnexus-rust-core-cli` 仅用于迁移，外部命令推荐使用 `codelattice`。

## License

[MIT License](LICENSE)
