# CodeLattice 项目级多模型流水线调度规范

> 适用范围：仅限 `codelattice` 仓库。不作全局生效。

## 1. 角色分工与模型配置

| 角色 | 运行方式 / 模型 | 思考档位 / 沙箱 | 职责边界 |
|---|---|---|---|
| **总调度（Orchestrator）** | 当前主会话 | — | 拆阶段、零 Token 备料、派发任务、跑极简验收检查；不吞大段源码与千行日志 |
| **主力工人（Primary Worker）** | Claude Code `claude -p`，`deepseek-v4.1-flash-1214`（`~/.claude/profiles/deepseek-4.1-flash-1214-1m.json`） | `--effort max`，`--strict-mcp-config`，`--disable-slash-commands`，`--no-session-persistence`，`--dangerously-skip-permissions` | 写代码、补测试、修返工、简单文档/格式修改；模块可解耦时最多开 **2 条并发**（各自独立 `git worktree` + 独立 `CARGO_TARGET_DIR`），强耦合时走单线 |
| **疑难升级工人（Escalation Worker）** | Codex CLI `codex exec`，`gpt-6.3-astra` | `model_reasoning_effort=medium`，`--ignore-user-config`，`--ephemeral`，`-s danger-full-access`（**非只读**） | 仅在遇到**算法/架构硬骨头**，或**同一问题交由 `4.1-flash` 返工 2 轮仍未解决**时触发（简单文档/小改不升级）；产出仍须经 `6.3-astra max` 复核 |
| **审核官（Reviewer）** | Codex CLI `codex exec`，`gpt-6.3-astra` | `model_reasoning_effort=max`，`--ignore-user-config`，`--ephemeral`，`-s danger-full-access`（**禁止只读模式**） | 审 diff、实跑编译/测试/CLI 探针；只输出 `VERDICT: PASS \| REWORK` 与可执行的 `MUST_FIX` 清单，不替工人留存临时改动 |

### 闭环流转规则

1. 每轮工人完成后，总调度先跑极简验收（`git diff --stat` + 短交接单 + `cargo fmt --check` / `git diff --check`），再交给 **`gpt-6.3-astra`（`max`，非只读）** 审核。
2. 审核给出的 `MUST_FIX` 返工清单，与**下一轮新任务打包**交回给**新开的 `deepseek-v4.1-flash-1214` 会话**处理。
3. 若同一问题连续 **2 轮** `4.1-flash` 返工未通过（或属于核心算法/架构卡点），立即升级给 **`gpt-6.3-astra`（`medium`，非只读）** 解决，随后再交回 `gpt-6.3-astra`（`max`）复核，防止死循环烧 Token。

## 2. 省 Token 六项硬约束

1. **按阶段切段清脑子**：每个阶段开全新无历史会话，只携带上一阶段的 `<= 40` 行交接单（`stage_*.md`）和审核单（`review_*.md`）。
2. **摘掉闲置重装备**：Claude 侧强制 `--strict-mcp-config`（空 MCP 配置）+ `--disable-slash-commands`；Codex 侧强制 `--ignore-user-config` 跳过未使用的 MCP 工具说明书。
3. **零 Token 预处理小抄**：派发工人前先用本地 Python 脚本把目标函数签名、行号、片段抽成 `DIGEST_*.md`，避免工人满仓盲搜。
4. **过滤千行编译/测试日志**：构建与测试统一走过滤包装脚本，完整日志落盘，只回传成败、耗时、`test result:` 摘要和最多 40 行报错。
5. **禁空等轮询 + 复用热缓存**：脚本同步阻塞返回结果，禁止会话内 `sleep` 轮询；双线工作树通过 APFS CoW（`cp -c`）克隆现有 `target` 热缓存，互不抢锁。
6. **调度员自身节食**：总调度只看 `verify_stage.sh` 输出、交接单摘要和关键指标，不直接倒灌大段源码或原始日志。

## 3. 仓库安全红线（AGENTS.md）

- 真实业务仓（如 `/Users/jiangxuanyang/Desktop/cangjie/runtime/cjgui`）严格**只读**；可编辑 dogfood 仅允许在 `/tmp` 临时副本中进行并在结束后清理。
- 禁止为提高 `confirmed` 放宽静态安全边界（`open`/`abstract`/`interface`/shadowed/reassigned `var` 保持保守），禁止产生悬空 `CALLS` 边。
- 遵守 `crates/cli/src/mcp_server.rs` 单文件冻结规则，新增能力拆入子模块，不新增顶层 MCP 工具。
- 语义代码注释默认使用中文（保留必要英文术语）。
- 全流程合入后须跑 `scripts/codelattice-precommit-check.sh`；若原生 `detect-changes` 报 `high` 或 `critical`，须暂停提交/推送并先向用户报告。
