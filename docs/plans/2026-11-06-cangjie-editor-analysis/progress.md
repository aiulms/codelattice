# 2026-11-06

- 读取关联聊天并定位 artifacts/performance-20261106/codelattice-core-job.json。
- 按 systematic-debugging 先调查，按 planning-with-files 留存过程；无生产源码修改。
- 已检查两个仓库工作区状态与 planning session catchup，保留并发改动。

- 复现最小调用遗漏和统计字段误判；保存 CLI 图、MCP callee 响应和运行二进制 hash。
- 用现有 Cangjie rlib 编译临时 parser probe，提取 9 个失败文件的 ERROR/MISSING 位置信息，未运行目标代码。
- SDK 外部诊断可能执行 cjc/cjlint；只在本次 CLI 子进程剥离相关环境，不更改全局配置。

- 以仓颉 1.1.3 编译 6 个最小语法例，全部成功；解析器误报 5 例，对照 1 例正常。
- function_call_reference 10 + parse_recovery 2 测试通过；格式、diff 和诊断 probe 格式检查通过。
- 取消本轮自动提交的排队刷新任务，其他 MCP 实例与缓存未清理。
- 已完成 closure-review.md；本轮只新增本目录记录和复现，未修改生产源码或安装产物。

- 用户授权修复；读取 TDD skill，建立修复执行卡与既有修改快照。原生 impact 为 HIGH，已在 commentary 告知。

- 已留存 adapter 7 项 RED（2 图边 + 5 语法）、CLI/MCP 3 项 RED、snapshot RED，以及单个 byteLiteral AST RED。
- 显式区分 Calls/Uses 并保留 confidence/reason；修正 MCP 与 CLI/bridge/snapshot 统计路径，3 个 CLI/MCP 场景已 GREEN。
- 新 RED 发现 job sourceFileCount 粗扫超出 manifest 范围，已改用实际 trace 统计。继续验证旧缓存不会使修复回退。

- 已恢复上游 grammar 并用官方 tree-sitter 0.22.6 / ABI14 生成修正版；未手工修改生成表。
- 检查发现 return b'x' 旧树也有错误含义（b 与字符串分裂但无 ERROR），补 AST 单 token RED，避免只盯错误数量。
- 第一次 cache 模拟没有覆盖 normalized type 字段，测试意外通过；补明确改写计数与 type/kind 双字段后重跑。第一次复跑遇到本次 job trace Option 索引编译错误，已修正，保留日志。
- 新语法未触发 Cargo 重编译；新增 vendor/src 输入监视后重新验证。

- 第一轮全量 adapter 测试的 8 个失败来自旧契约把真实调用写作 Uses；按源码语义迁移为 Calls，扩展 endpoint gate 仍覆盖全部引用种类，最终全量 adapter GREEN。
- 冻结 61 文件第一次复核 60/61，persistence.cj 的换行返回类型仍失败；新增 cjc 通过、parser RED 的独立回归，修复 returnType 延续与必要 operator self-conflict 后 9 项语法全部 GREEN。
- 旧缓存模拟最初因 JSON 键排序把固定 header 挤到大图之后，实际命中了“损坏文件”路径。保留原 header 顺序后正确 RED（0 vs 1 调用），添加 Cangjie 独立语义版本后 GREEN，其他语言缓存不失效。
- 完整 adapter 与 5 项 CLI/MCP 回归已通过，准备真实项目复核、格式与原生治理检查。

- 冻结样本 61/61、当前源码 63/63 解析成功，全部边 dangling=0；完整原始图以 gzip 保留。
- 完整 Cangjie adapter 259 passed / 1 ignored；CLI broader 70 lib + 8 projection + 5 本次回归 + 10 review regressions 全部通过。
- parser/header/json 在独立临时目录重新生成，与仓库 6 个生成物 SHA256 全部一致。
- 标准 precommit：fmt、diff、productization 22 均过；MCP 346 pass / 1 fail，失败为 mcp_smoke_rust_only 内的 alpha-trial-smoke，正单独定位。保持原 RED 日志，不把总体称为通过。

- 原生并发 smoke、detect-changes smoke 17/17 通过；原生 detect-changes 已落盘，shared worktree risk=critical（54 tracked changed / 178 untracked），不将其冒称为本次独立 diff。
- 全语言构建通过；全语言 MCP 为 520 pass / 3 fail，本次 5 项回归均通过。
- 三项失败均有基线/外部证据：旧 Tool 只读 help 因缺 commander 失败；旧安装版与当前 Rust bridge 除时间戳外完全一致；C++ duplicate_edges=1 在旧安装版复现；TS OldClient unknownCount=0 在旧安装版复现。未修改 GitNexus-RC 或扩展到无关 C++/TS 修复。
- 已对两项新增广度失败做单项隔离复现并保留 RED；不通过降低并发或删测试来宣称全量通过。

- 最后真实 MCP job 的 engineDigest.callEdgeCount=0，facade/trace=728；新增端到端断言与共享 graph_counts 格式测试，均先 RED。小型 helper 补 kind=calls 格式后，全语言配置下 73 lib + 8 projection + 5 本次回归 + 10 review = 96 项 GREEN；Uses 反例仍为非调用。
- 新增 engine_bridge.rs 影响分析为 HIGH（29 callers/4 files，带 stale baseline），先保存现存源码快照；只增加两行语义识别，不重构任务调度。取消本轮 impact 自动提交的 job_engine_00000004，未触碰其他实例。
- 最终全语言 dev 二进制构建成功，SHA256=8edf0475161268bc0b79cfea46101a5dd03dc7759c3e1bec001ae5793efa60b3；复制到本仓 target/cangjie-editor-fix/，未替换安装目录。
- 用最终二进制只读复核真实 MCP：65/65 文件成功，4 类错误数均为 0；engine/facade/trace 一致为 735 条调用，facadeCacheReady=true。动态源码增加已在 closure 中按不同快照区分。
- 最终 cargo fmt --check 与 git diff --check 通过；安装二进制 hash 与首次诊断一致。修复 closure 已完成，不提交或推送共享未提交工作区。

- 用户进一步授权更新安装版和重启 MCP。全语言 release 构建与 native promotion 完成；旧二进制/元数据已备份，manifest 补 dirty/localPatch 身份，避免把未提交修复当作干净 HEAD。
- 原生 MCP 设置已定位；CLI control socket 未开放。UI 切页使旧 ref 失效时未投递，没有重试旧 ref 或修改其他服务。随后用户主动重启，改为只读验证。
- 新 Codex 后台 38549 与两个 CodeLattice MCP 实例 38730/39609 已替代旧 Codex 实例，lsof inode 均匹配安装版。当前连接 fixture=2 calls 且 caller→target 可查询；真实编辑器核心=67/67 解析成功、740 calls、三层统计一致、缓存就绪。安装与重启 closure 已完成。
