# CALLS stop-line 方向决策 preflight

日期：2026-10-06
类型：preflight（方向决策，docs-only，不改代码）
状态：待评审

## 1. 现状（2026-10-06 自测口径，可复现）

- `project-model inspect --root . --include calls`：total 32,167；
  resolved（含 ambiguous）19,940（62.0%）；严格口径（剔除 ambiguous）16,994（52.8%）。
- unresolved 12,227 中 11,909 为 method-call（97.4%）；ambiguous 2,946（9.2%）。
- STDLIB 扩表（859c62ee）带来 +393 resolved（+1.2pp），增量全部来自
  receiver-type-method-resolved；同类补表残余空间已小。
- 2026-07-27 preflight 结论仍然成立：stop-line 内现实天花板约 66-68%。

## 2. 选项

### A. 维持 stop-line（推荐）

- 接受 62%（严格 53%）为常态基线，后续 CALLS 只做 stop-line 内小修补
  （self 方法残余、stdlib 补表残余、误分类修复），每个 slice 独立 preflight。
- 成本：零风险；收益：不再追逐天花板，把精力转向 MCP 冻结区治理与文档/测试。
- 代价：对外口径必须同时给出严格 rate（52.8%），否则 62% 会误导。

### B. 放开 receiver type inference

- 做跨语句/跨函数返回值/链式调用的类型传播，吞掉部分 method-call unresolved。
- 成本：本质是类型系统工作，与“No type inference / trait solving”stop-line 直接冲突；
  需要先修订 stop-line，并补大量 fixture；回归面覆盖全 calls 子系统。
- 结论：不推荐现在做；除非产品层面把“高解析率”提到 P0 并接受 stop-line 修订。

### C. 外部 crate API 索引

- 为 serde_json::Value、tree-sitter Node 等高频外部类型建有限符号索引，
  把“外部 crate 方法”从 unresolved 转为 external-resolved。
- 成本：与“External crate support remains bounded”stop-line 冲突；索引体积、
  版本漂移、sysroot 依赖都是新负担。
- 结论：不推荐；bounded 支持的当前形态（direct path + prelude/imported type）已够用。

## 3. stop-line 内最后一块：ambiguous 消歧（候选，需单独 preflight）

- 2,946 条 `call-target-ambiguous` 是多同名候选无法唯一确定；其中 same-module /
  same-crate / import-binding 优先级可判定的子集，有机会转正为 resolved，
  主要抬升的是严格口径（52.8% → 上限约 62%），不改变含 ambiguous 口径。
- 风险：消歧即判断，误判比 no-edge 更伤；必须按“宁可 no-edge”原则逐类放行，
  每类带 fixture + confidence/reason 说明。
- 本 preflight 不冻结该方向；要做需另写 execution card。

## 4. 推荐

**选 A**：维持 stop-line，CALLS 进入维护态；对外统一用“62.0% / 严格 52.8%”
双口径（QUALITY.md 已落地）；ambiguous 消歧作为可选后续，按 slice 独立决策。
B/C 除非产品优先级变化，否则不启动。
