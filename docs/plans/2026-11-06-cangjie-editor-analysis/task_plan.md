# 仓颉编辑器核心分析异常排查

## 目标
解释关联聊天中的 CodeLattice 解析失败、CALLS 缺失及 facade 空结果，区分 bug 与明确能力边界。

## Preflight
- 编辑器核心聊天仍在开发；只读其源码、清单与已有证据，不运行其任务或改写文件。
- CodeLattice 有大量既有未提交修改，包含仓颉恢复解析和图投影；保留原状。
- 先定位实际 MCP/CLI 版本和链路，再将当前源码行为与运行版本对照。
- 风险：缓存/部署版本不同可能造成误诊；恢复树可能产生不可信引用；不能把静态图当编译证明。

## 冻结 execution card
- write set：本目录中的调查记录与最小复现证据。
- forbidden set：编辑器核心、其他活动任务修改、冻结 SDK、全局 MCP 配置、发布/安装路径。
- stop-line：不扩展类型推断/宏展开/trait solving，不运行目标项目代码，不做 Git 提交或 push。
- 若需要代码修复，先凭复现收缩 write set 并评估影响；本轮先完成诊断。

## 阶段
- [complete] 提取关联聊天与落盘证据，确认实际症状。
- [complete] 对照运行分析器和当前源码，建立小型复现。
- [complete] 归因并形成 closure review，记录修复状态与使用边界。

## 调查错误
- 初次整批输出过长被截断：已改为内存存储结果并定向提取，避免再次全量输出。

- 旧 job ID 在当前 MCP 实例中不存在：改用落盘原证据与唯一最小 fixture 复现。
- --engine serial 仅返回摘要：改用 SDK 隔离的默认 CLI analyze 获取原始图。
- vendor 不包含 grammar.json/node-types.json：改用实际 parser probe，而不猜测 grammar 支持。

## Closure
- 排查完成，结论见 closure-review.md；本轮未扩大至生产代码修复。
- 仓颉 1.1.3 编译 6 个最小例均成功；其中 5 个复现解析器实质错误，另 1 个为正常对照。
- 现有相关适配器测试 12/12 通过；它们未覆盖这些失败，不代表已修复。
- cargo fmt --check、git diff --check、probe rustfmt --check 通过。
- 取消本轮 quick 自动提交且仍排队的 background refresh，仅操作本实例的 job_engine_00000001。
- 编译诊断最小例仅产生临时静态库，未运行任何目标程序；没有更改编辑器核心、安装目录或 SDK。

## 修复阶段（用户 2026-11-06 授权）
- [complete] 冻结实现范围，补语法、图边、CLI/MCP 端到端 RED 回归。
- [complete] 修复统计和调用边语义；保留类型引用、方法 dispatch 与完整性 stop-line。
- [complete] 修复 parser 语法，复跑语法与 adapter 测试。
- [complete] 对冻结编辑器源码做静态复核，完成治理检查与 closure。

最终修复与验证记录见 fix-closure-review.md。仓库源码和独立验证构建已修复；安装版/MCP 实例未替换。完整广度 gate 的三个既有失败与 shared worktree critical 风险已明确记录，未冒称全量通过。

## 安装与重启（后续授权）
- [complete] 全语言 release 构建，经 native promotion 备份并更新安装版；manifest 记录本地未提交修复身份。
- [complete] 用户主动重启后确认旧 Codex 后台退出、新 CodeLattice MCP 进程映射当前安装 inode。
- [complete] 当前真实 MCP 的 fixture 调用查询、统计一致性及编辑器核心 67/67 文件、740 条调用复核通过。见 install-closure-review.md。
