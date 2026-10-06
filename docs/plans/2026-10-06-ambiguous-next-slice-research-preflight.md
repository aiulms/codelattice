# Ambiguous 下一刀调研 preflight：import/multiples 方向

日期：2026-10-06
类型：preflight（方向调研，docs-only，不改代码）
状态：已完成，结论为**暂缓（DEFER）**

## 1. 2850 ambiguous 全归因（2026-10-06 自测实测）

| 分支 | 数量 | 占比 | 诊断特征 |
|------|------|------|---------|
| method-call `_multiple`（`calls_resolve.rs:101`，无 diagnostic） | 2,787 | 97.8% | 头部为 `as_str`（1,618）+ `get`（1,053），合计占全部 ambiguous 的 93.7% |
| free-function same-module/path multiples（有 diagnostic） | 43 | 1.5% | A1 未覆盖的剩余：无 function 候选（如 `ParseFailed` enum variant）或同文件候选不唯一 |
| qualified-path multiples | 20 | 0.7% | 同上，多文件同 `(module, name)` |
| **import multiples（step-2 `multiple import bindings`）** | **0** | **0%** | 自测中零实例 |

归因方法：`reason == call-target-ambiguous` 按 `callKind` 分组；
有 diagnostic 的 63 条按 message 前缀二次确认分支；
method 候选结构用 `--include symbols` 全量复算（`symbols: 3308`）。

## 2. 候选规则逐一评估

### B1. import-multiples 消歧（本次调研起点）

- 现状：自测零实例。step-2 已有 resolved-唯一与全同 target 两道内置消歧，
  剩余理论空间在真实代码里测不到。
- 结论：**无标的，不开刀**。若未来某次自测该分支计数 >0，再立项。

### B2. method 同文件优先（A1 的自然延伸）

- 实测：2,787 中恰好一个同文件 method 候选的仅 **73（2.6%）**；
  1,582 个零同文件候选（方法定义全在别的文件），1,132 个同文件多候选。
- 声音性分析：**不建议做**。free-function 的同文件优先成立，是因为模块作用域规则
  （局部定义赢过 import）；method 分派看的是 receiver 类型，同文件与被调类型
  无必然联系，73 个里猜对靠运气，误判即 fake edge——违反“宁可 no-edge”原则。
- 结论：方向证伪，不开刀。

### B3. `as_str` / `get` 走 stdlib trait 表

- Phase 2c 已对 multiples 试过 stdlib-trait fallback，这 2,671 个是 fallback
  失败剩下的（非唯一 stdlib trait 方法，或 crate 内局部定义应优先）。
- 把它们硬指到 std trait 等于用外部定义覆盖局部定义，误判方向明确。
- 结论：不开刀。

### B4. receiver 扫描扩源（struct 字段、跨语句链）

- 本质是向 type inference 方向爬行，与 stop-line 只有一线之隔；
  收益率未知，需单独深挖，且很可能结论仍是 stop-line 墙。
- 结论：本次不展开；若将来修订 stop-line，它是第一候选。

## 3. 结论与建议

- **下一刀暂缓**：可测量的 stop-line 内收益 ≈ 0（B1 零实例，B2 量小且不 sound，
  B3 误判，B4 越线）。
- 剩余 ambiguous 池（2,850）的 97.8% 是 method-call multiples = 类型推断墙；
  与 07-27 “66-68% 天花板”判断一致，A1 的 +97 已是墙内较好的一刀。
- 触发重开的条件（三者任一）：① 某次自测 import-multiples 计数显著 >0；
  ② stop-line 修订放开 receiver 类型传播；③ 新语言/新 call form 带来新的
  ambiguous 结构（届时用本 preflight §1 的归因方法重测）。
- 建议把精力转回：mcp_server 冻结区治理、docs/tests 完整性、或 B4 级别的
  stop-line 修订讨论（产品决策，非工程 slice）。
