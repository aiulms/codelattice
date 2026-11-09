# 安装更新与重启复核

2026-11-06（Asia/Shanghai）。用户授权安装更新后，已用全语言 release 构建更新 CodeLattice-Tool。用户随后重启 Codex；本轮确认重启已生效，不再重复重启。

## 已安装

- cargo build --release --locked，包含全部 8 个 tree-sitter feature；构建通过，见 install-release-build.log。
- 使用现有 scripts/promote-to-local-tool.sh --skip-build 安装；profile、50 个工具的 tools/list 和 wrapper self-test 均通过，见 install-promotion.log。
- 实际安装文件为 bin/gitnexus-rust-core-cli，codelattice/codelattice-cli 保留原 alias 布局。SHA256：7e0d57da7088215440a705ac67122fe83433544bbfb6ce9d7a4ce2b6f53b5efc。
- 初次身份检查错将安装的兼容 binary 与另一个 bin target 比较；已改为与 promoter 实际复制的 release/gitnexus-rust-core-cli 比较，hash 与 manifest 一致。失败与修正见 install-identity-first-check.json。
- manifest 记录 sourceDirty=true、sourceHeadFull、buildProfile=release 和本次 localPatch/keySourceHashes，明确是本地未提交修复，不能把 sourceCommit 单独理解为干净发布。见 installed-release-identity.json。
- 旧二进制保留于 /Users/jiangxuanyang/Desktop/CodeLattice-Tool/bin/gitnexus-rust-core-cli.replaced-20261106042243；hash 与首次诊断旧版一致。wrapper/manifest 也已备份，见 install-promotion-preflight.json、install-backup-identity.json。

## 重启已生效

更新安装版发生于 12:22:45。用户重启后，Codex 后台父进程由 55687 换为 38549；旧父进程已退出。两个新的 CodeLattice MCP 实例（38730、39609）分别于 12:25:04 和 12:25:13 启动。

lsof 确认两者映射的 executable inode 都为 434408166，与当前安装的 release 二进制相同。这比单看进程名或仍为 0.17.0-beta.2 的版本字符串更直接。见 install-post-user-restart-processes.json、install-post-restart-mapped-binaries.json。

当前真实 MCP 连接验证：

| 场景 | 结果 |
| --- | --- |
| 最小 fixture job | 2 个实际源文件、8 个符号、2 条调用；engine/facade/trace 一致 |
| caller 的 callees 查询 | 返回 target，type=CALLS、confidence=0.8、reason=cangjie-function-call |
| 编辑器核心真实 job | 当次源码已有 67 文件，67/67 解析成功；parse/read/symbol/reference errors 全为 0；740 条已解析调用，engine/facade/trace 一致，facadeCacheReady=true |

响应保存在 install-restarted-fixture-job.json、install-restarted-fixture-callees.json、install-restarted-current-core-mcp-job.json；摘要见 install-verification-summary.json。

其他 Codex 聊天可以通过同一安装路径使用修复后的服务；没有逐个向其他聊天发消息或替其运行开发任务。其他 IDE、Hermes、WorkBuddy 等客户端的旧实例保持原样，需要它们自身重连时才会加载新安装文件。

## 操作边界与过程

安装之外没有修改编辑器核心、SDK、GitNexus-RC 或其他客户端配置，没有全局清缓存，没有提交/push。之前完整 MCP 广度检查的三个既有失败仍按 fix-closure-review.md 记录；本次发布到本机前后没有新源码语义修改，因此没有重复整个广度套件。

Codex 配置文件 hash 在界面操作/用户重启前后有变化，未归因其来源，也未覆盖或回滚。单独核对 codelattice 仍启用，启动命令仍为已更新的安装 wrapper，见 install-post-restart-config-check.json。

官方文档确认 config/mcpServer/reload 可为 loaded threads 排队刷新，但当前应用没有开放 CLI control socket；没有启动另一个 app-server 冒充现有连接。通过 agent-desktop 找到了原生设置中的 MCP 页面，期间 UI 切页使旧 ref 失效，工具拒绝且未投递；没有盲目重试旧 ref、修改其他服务或请求物理输入。用户主动重启后改为只读核验，确认真实连接已使用新版。
