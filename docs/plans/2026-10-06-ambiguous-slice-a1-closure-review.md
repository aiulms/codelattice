# Ambiguous 消歧第一刀 closure review（Slice A1）

日期：2026-10-06
类型：closure-review（语义增强）
状态：完成

## 1. 变更摘要

- `calls_resolve.rs` `resolve_free_function` step-1 multiples 分支：同 `(module_path, name)`
  多候选中，`kind == "function"` 且与调用点同文件的候选恰好 1 个时 resolve，
  confidence 0.85，新 reason `call-same-file-preferred-resolved`；否则原 ambiguous 不动。
- `model.rs`：新增 `CallSameFilePreferredResolved` + 映射 + 中文 doc（0.85 选值理由）。
- 新 fixture `c19-same-module-same-file`（lib+bin 双 target 根同名 `helper`，
  实测两根 `module_path` 同为 `crate`），CALL_FIXTURES +1，全 26 fixture PASS。
- confidence 矩阵加第 20 行，版本 1.0.0 → 1.1.0。

## 2. 自测对照（含一次停工复查结论）

验证中曾出现 total +10 与 enum/stdlib/unresolved 微增，触发 stop-line 停工；
逐键对账后确认全部可解释，**无非预期语义漂移**：

| 变化 | 数值 | 定因 |
|------|------|------|
| ambiguous → preferred 翻转 | 97（原地同键，行号不变） | 本 slice 预期效果，遍布 c/cpp/cangjie/js/python/ts 等 crate，全为 free-function 同模块多候选 |
| 新增 call sites | +10 | **新规则自身代码被自测索引**：iter/filter/collect/as_slice/Some×2/clone×2/as_str/to_string，逐个认领完毕（+2 unresolved、+5 stdlib、+2 enum、+1 ambiguous） |
| 其余所有 reason 计数 | 零漂移 | 多重集全键比对确认 |

- Lenient rate：62.0%（19940/32167 → 19948/32177，基本持平；ambiguous 本就计入分子）。
- Strict rate（剔除 ambiguous）：52.8% → **53.1%**（+97 翻转 -1 新增 ambiguous +7 新增 resolved）。
- c1 smoke：nodes=7、edges=6、CALLS=1、dangling=0，不变。

## 3. 诚实记录

- 同 `(package, module, name)` 符号 ID 本来就不含 target/file 区分（c19 两 `helper`
  同 ID）；本 slice 把“无边”变为“有边”，ID 碰撞是既有属性，未引入新问题，
  但解读 c19 类边时需知此背景。
- 97 翻转全部可回放：自测 JSON diff 以 `(sourcePath, line, callee, kind)` 键全量对账，
  方法见本轮工作记录；下次 slice 建议把该对账脚本化。
- 委派曾因额度失败（21:19 恢复前），本轮为亲手实现；设计文档（preflight +
  execution card）先行冻结，流程未省。

## 4. 验证门结果

- `cargo fmt --check` / `git diff --check`：clean。
- 三套件：11 + 10 + 58 全过（含 c19）。
- 全量 `cargo test`：876 通过、0 失败。
- 自测对照、c1 smoke：见 §2。
