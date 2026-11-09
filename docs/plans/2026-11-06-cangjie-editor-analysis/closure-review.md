# 仓颉编辑器核心分析异常：排查结论

> 本文保留首次诊断时的结果。用户随后授权修复；最终修复、进一步 AST 证据和验证状态见 [fix-closure-review.md](fix-closure-review.md)。

2026-11-06。本轮完成定位与复现，未修改生产代码，未更新安装器、MCP 配置或运行中的其他实例。

## 结论

存在可复现的 CodeLattice 缺陷。解析器误判、调用关系契约不一致与 facade 统计错误叠加，不能仅概括为正常的静态分析边界，也不能据此判断编辑器源码有错。

| 问题 | 实际证据 | 影响 |
| --- | --- | --- |
| 合法语法被解析器拒绝 | 5 个独立最小触发例通过 cjc 编译，但 tree-sitter 产生实质 ERROR；1 个直接返回字节字符的对照例正常 | 当前 document_core 的 62 个文件有 9 个被整文件跳过；包括 session、transaction、persistence |
| 底层调用不能由调用查询取回 | 干净的 `caller() -> target()` 产生 `uses` 边；MCP 能找到 caller，却返回 `callees.edges=[]` | callers/callees/call_chains 不能准确表示仓颉已有直接调用关系；能力声明仍为 supportsCallEdges=true |
| facade 统计错误 | engine=856 symbols；facade=0 symbols、0 files、facadeCacheReady=false | 摘要和暖缓存状态错误；这不等于所有符号搜索失效 |

## 解析失败归因

`syntax-repro-results.json` 保存了每个最小例的编译退出码与解析错误。所有 6 个例均编译成功。

| 最小例 | cjc | 解析器 |
| --- | --- | --- |
| `return b'x'`（对照） | 成功 | 无实质错误 |
| `consume(b'x')` | 成功 | callSuffix 中把 `b` 标成 ERROR |
| `[b'x']` | 成功 | arrayLiteral 中把 `b` 标成 ERROR |
| `let sealed = "value"` | 成功 | 把局部声明/使用标成 ERROR |
| `unsafe { open(0) }`（有 foreign 声明） | 成功 | 把函数名 `open` 标成 ERROR |
| `case Mode.First => ...` 等限定名枚举分支 | 成功 | match 块产生 ERROR，可能引起后续级联恢复错误 |

当前 9 个失败文件及首个错误：

| 文件 | 首个错误位置 | 首个触发点 |
| --- | --- | --- |
| src/retained_history_generation_test.cj | 54:17 | `let sealed =` |
| src/composition.cj | 224:5 | 限定名枚举 match |
| src/owned_private_open_test.cj | 37:30 | `open(...)` |
| src/snapshot_staging.cj | 70:39 | `open(...)` |
| src/snapshot_retention_test.cj | 27:45 | 数组中的字节字符 |
| src/transaction.cj | 22:43 | 返回类型之后的限定名枚举 match，随后出现级联恢复错误 |
| src/store_compaction_reclamation_test.cj | 33:46 | 调用参数中的字节字符 |
| src/session.cj | 2885:13 | 限定名枚举 match 分支 |
| src/persistence.cj | 740:5 | 限定名枚举 match，随后出现级联恢复错误 |

源码位置可能随另一聊天的并发优化移动；以上对应当次复核。被冻结的优化前 baseline-source 是 61 文件、8 个解析失败；第 9 个为后来新增的回收测试。原聊天留存的 baseline-tests.log 确认 758/758 通过，本轮没有重新运行编辑器测试。

当前 `tree_has_material_error_nodes` 已忽略空白 ERROR；这次 9 个失败均有实质错误，不能通过进一步忽略 ERROR 来宣称解决。整文件拒收会放大语法覆盖缺陷，但放开恢复树也可能引入虚假声明，需针对语法修正与恢复范围分别设计回归。

## 调用关系与统计的源码定位

- `crates/cangjie/src/graph.rs:53` 的 EdgeKind 没有 Calls。函数调用与类型使用共享 Uses；图边未保留引用提取阶段的细分类别和 reason。
- `crates/cli/src/mcp_server.rs:6680` 的 normalize_edge_kind 把 uses/accesses/modifies 归 REFERENCES。这是在保护类型引用语义，不能把所有 uses 直接改成 CALLS。
- `crates/cli/src/mcp_server.rs:8267` 的调用查询只取 CALLS，因此最简单的已解析自由函数调用也返回空。
- `crates/cli/src/mcp_facade.rs:27` 却声明仓颉 supportsCallEdges=true。
- `crates/cli/src/lib.rs:5640` 的 CLI summary.callEdgeCount 把 uses/accesses/modifies 全计为调用；本次 653 是引用类边的数量，不能当作 653 条准确调用关系。
- `crates/cli/src/mcp_server.rs:7528` 的 GraphView::stats，以及 `:1895` 的 build_facade_digest 仍用 `label == "symbol"` 识别符号；仓颉 label 是实际名称，kind 才是 symbol。已有共享 graph_projection::is_symbol_node，但这两处尚未统一。

符号搜索与计数应区分：最小例中 MCP 已能定位 caller，证据不支持“所有符号都丢了”的说法。

## 其他观察与边界

- 856 个原始 symbol 节点只有 837 个唯一 ID（19 组重复）。已抽查的重复源于 `@When` 双分支同名函数；这解释了 engine 920 nodes / facade 901 nodes 的差异。不能直接把它称为 19 个当前有效函数丢失，也不扩展为完整 cfg 求值。
- 动态方法分派、任意外部库解析、类型推断、宏展开仍属于明确边界；本次最小自由函数调用遗漏不依赖这些能力。
- 安装分析器版本为 0.17.0-beta.2，SHA256 为 d8e1c26823e3e60298ba95373446acfa878bba240cf83584d026f377260d8d91；和仓库现存 debug/release 二进制均不同。本轮未替换安装版本。

## 验证与后续修复边界

- 最小调用原始图与 MCP 响应：minimal-analyze.json、minimal-mcp-callees.json。
- 原项目失败清单及图：current-core-analyze.json；冻结基线对照：baseline-core-analyze.json。
- 解析错误定位：parse-errors.log；最小语法例：repro/syntax/；编译与解析对照：syntax-repro-results.json。
- 现有 function_call_reference 10 项、parse_recovery 2 项全部通过。这表明现有测试没有覆盖这次 MCP 端到端调用遗漏和合法语法误判，不能用通过结果宣称 bug 已修复。
- cargo fmt --check、git diff --check、rustfmt --check parse_probe.rs 均通过。

建议分开修复：先统一符号统计与摘要口径；再保留引用类别并区分调用边，补 MCP 端到端回归；最后围绕上述合法语法逐项修复 parser。单纯增加统计数、把全部引用改称调用、或隐藏解析失败，都不构成修复。本轮只交付诊断与复现，生产修复尚未实施。
