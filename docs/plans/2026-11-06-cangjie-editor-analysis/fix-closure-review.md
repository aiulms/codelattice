# 仓颉编辑器核心分析缺陷：修复复核

> 本文记录源码修复阶段。用户随后授权更新安装版并主动重启，最终安装与真实连接验证见 [install-closure-review.md](install-closure-review.md)。

2026-11-06。用户授权后的源码修复已完成；验证二进制已构建。安装目录、全局 MCP 配置和其他聊天的运行实例保持原样。

## 结果

首次诊断中的三类缺陷均已修复：合法仓颉语法误报、直接调用不能查询、符号/文件/调用统计口径错误。调用能力仍限定为当前适配器能够静态解析的直接调用，不代表完整运行时调用图。

| 检查对象 | 结果 | 证据 |
| --- | --- | --- |
| 冻结的优化前 document_core | 61/61 文件解析成功，0 失败，728 条直接调用，0 dangling edges | fixed-baseline-core-summary.json；完整原始图的 gzip |
| 最终构建的真实 MCP job | 当次源码已增至 65 文件，65/65 解析成功，parse/read/symbol/reference errors 均为 0 | fixed-final-current-core-mcp-job.json |
| 最终 MCP 统计一致性 | engine、facade、trace 都为 735 条调用；65 个实际源文件；facadeCacheReady=true | fixed-final-current-core-mcp-summary.json |
| 调用查询正反例 | caller→target、构造调用可查询；类型 Uses 和未知 receiver 方法不冒充 CALLS | crates/cli/tests/cangjie_editor_regressions.rs；crates/cangjie/tests/call_edges.rs |
| 旧持久缓存 | 源码未变但缺少仓颉语义版本时重建；其他语言缓存不受此版本影响 | cangjie_persistent_cache_with_old_edge_semantics_is_rebuilt |

编辑器核心在另一聊天中持续开发，61、63、64、65 文件分别属于不同时间的快照；不能把这些数量直接当作同一输入的性能对比。最后一次 MCP job 的 735 条调用来自同一次分析，三个统计层内部一致。

## 修复内容

- 从固定上游 commit 恢复可再生 grammar，修复 contextual identifier（sealed/open）、无 payload 的限定名枚举 pattern、字节字面量和跨行返回类型。保留原 scanner，不忽略实质 ERROR。独立坏语法回归仍为解析失败。
- 字节字符增加 AST 检查：首次诊断中 `return b'x'` 虽无 ERROR，却被旧树拆成 b 与字符串；现在必须是单个 byteLiteral。不能只以错误节点数量判断语法正确。
- 仓颉引用提取和原始图明确区分 Calls 与 Uses，调用边保留 confidence/reason；MCP 只将显式 calls 归一化为 CALLS。CLI、bridge 和 snapshot 不再把类型引用计为调用。
- facade 以符号身份识别节点，并从实际源文件节点计数，包含无符号文件。job 使用实际分析 trace 的文件范围，避免将 manifest src-dir 之外的 syntax fixture 计入结果。
- engine_bridge::graph_counts 补充仓颉 kind=calls 格式，同时保留已有 CALLS/callKind 路径；共享格式回归保证 Uses 不被计入。
- build.rs 声明 vendor/src 输入变化，防止修改生成 parser 后 Cargo 仍链接旧表。构建时不下载工具、不自动生成 grammar。

grammar 来源和 tree-sitter 0.22.6 / ABI14 的生成命令见 crates/cangjie/vendor/tree-sitter-cangjie/README.codelattice.md。独立临时目录重生成的 6 个 C/header/JSON 产物与仓库逐字节一致，见 parser-regeneration-check.json。

## RED / GREEN 与验证

所有新增语义都保留失败证据后再实现。日志包含最初 fixture/header 模拟不充分、Option 索引编译错误、Cargo 没有重编译 parser、真实样本暴露跨行返回类型、最终 engine 调用数为零等失败；没有删除失败来改变验收口径。

| 检查 | 状态 |
| --- | --- |
| 完整 Cangjie adapter（含 syntax/call endpoint gates） | 259 passed，1 ignored；fix-adapter-full-green.log |
| 最终全语言配置的 CLI 相关测试 | 73 lib + 8 projection + 5 本次端到端回归 + 10 review = 96 passed；fix-engine-count-green.log |
| 全语言构建，两套 CLI bin | 通过；fix-final-build.log |
| cargo fmt --check / git diff --check | 通过；fix-final-format-checks.json |
| native productization smoke | 22 passed；fix-native-precommit.log |
| native concurrency / detect-changes smoke | 通过 / 17 passed；fix-native-concurrency.log、fix-native-detect-smoke.log |
| 全语言 MCP 广度检查 | 520 passed、3 failed；fix-all-languages-mcp-tests.log；总体不算通过 |

标准 precommit 首先在默认配置 MCP 中得到 346 passed、1 failed 后中止；随后单独运行全语言广度检查，暴露下列三项已有失败，没有宣称完整 precommit GREEN：

1. mcp_smoke_rust_only 的 alpha-trial-smoke 依赖外部 GitNexus-RC-Tool；只读 help 已因缺少 commander 报 ERR_MODULE_NOT_FOUND。旧安装版与新构建的 Rust bridge 除时间戳外一致。见 legacy-tool-help.log、legacy-interop-readonly-diagnosis.json、rust-bridge-comparison.json。
2. C++ portable smoke 报 1 条重复边；旧安装版与修复版均复现相同 gate 失败。见 cpp-quality-comparison.json。
3. TypeScript OldClient 一致性测试期待 unknown；旧安装版与修复版均返回 unknownCount=0。见 old-client-comparison.json。

未更改外部 GitNexus-RC 的依赖，也未将本次修复扩展到已有 C++/TypeScript 问题。

## 范围与风险复核

- 原生 impact 对本次重要 helper 报 HIGH，已逐次告知用户；其 stale baseline 和启发式依赖只用于范围提示，不当作完整运行证明。
- native detect-changes 已执行，见 fix-native-detect-changes.json。该次共享工作区快照含 54 个 tracked changed 与 178 个 untracked，整体 risk=critical；它覆盖其他并发工作和生成 parser，不能归因于本次独立补丁。未执行提交或 push。
- mcp_server.rs 仍遵守单文件冻结：相对任务开始快照只增加 27 / 删除 5 行，当前 35393 行；没有新 handler 或大拆分。新增边识别也留在现有小 helper，未向 Rust calls.rs 追加 strategy。
- 生成 parser 的 diff 很大，但来自固定 grammar/生成器；原始 grammar 的语义修改很小。own-source-change-summary.json、pre-fix-source.tar.gz 与 pre-engine-count-fix.rs.txt 保留实际增量及并发源码边界。
- 条件编译分支的同名符号仍可能共享 ID。最终 raw symbols=1328，facade unique symbols=1307；这是现存 @When/ID 边界，未通过完整 cfg 求值扩展范围，也未伪装成两个统计层必须完全相等。
- 不做类型推断、trait solving、宏展开、未知 receiver 方法补边；未改变编辑器核心源码、冻结 SDK 或 GitNexus-RC。最小语法例通过 cjc 1.1.3 编译仅证明这些例子的合法性，本轮没有重新运行编辑器核心自身的全量测试。

## 构建交付与生效范围

验证二进制：/Users/jiangxuanyang/Desktop/codelattice/target/cangjie-editor-fix/codelattice。它是 dev profile，包含当前全部 8 个 tree-sitter feature；不是发布包。最终身份见 fixed-build-identity.json，SHA256 为 8edf0475161268bc0b79cfea46101a5dd03dc7759c3e1bec001ae5793efa60b3。

安装版 /Users/jiangxuanyang/Desktop/CodeLattice-Tool/bin/codelattice 的 SHA256 仍为 d8e1c26823e3e60298ba95373446acfa878bba240cf83584d026f377260d8d91，与诊断时相同，见 fix-installed-binary-check.json。当前安装版和已启动 MCP 实例不会自动获得仓库修复；更新所使用的二进制并重启 MCP 后才能在其他聊天生效。本轮不替换安装目录、不重启其他任务实例、不清空共享缓存。
