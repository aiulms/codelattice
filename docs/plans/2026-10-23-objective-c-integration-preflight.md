# Objective-C 接入 — Preflight

日期：2026-10-23
状态：设计已冻结，待实施
上游：`2026-10-23-project-boundary-query-correctness-preflight.md`（含 Review4 附节）
语言 ID：`objc`

## 1. 目标与非目标

目标：为 CodeLattice 增加 Objective-C 静态分析适配（`.m` + 项目相关 `.h`），
产出与 C/C++ 适配同构的 graph（repository/file/symbol 节点、OWNS_SOURCE/DEFINES/
INCLUDES/CALLS 边），并通过 CLI `analyze --language objc`、`symbols`、MCP 现有
facade 暴露；接入 workspace/语言识别、增量失效、feature 开关与能力声明。

非目标（明确 stop-line）：
- 不实现 `.mm` / Objective-C++（检测到 `.mm` 记为 unsupported/skipped，给原因）。
- 不解释完整 Xcode 工程（`.xcodeproj`、`project.pbxproj`、build settings、
  target membership）；不执行 `xcodebuild`。
- 不做宏展开、预处理、`#ifdef` 求值；来自宏的语法错误照实计入 ERROR/MISSING。
- 不做完整动态分派 / 消息转发 / method swizzling / 运行时派发建模；
  消息调用只在有静态依据时产边。
- 不做类型推断（变量类型只认显式声明文本），不做 trait/协议一致性求解。
- 不声称 C++ 风格的 public/protected/private 语义。

## 2. 依赖与 ABI 兼容性

- grammar：`tree-sitter-objc`，**固定精确版本** `=3.0.2`（本地 crates.io 可获取，
  依赖 `tree-sitter-language`）。禁止使用 `^` 漂移；Cargo.lock 记录可复核版本。
- runtime：沿用 workspace `tree-sitter = 0.26.8`（C/C++ 适配同版本）。
- ABI 验证：测试断言 `tree_sitter_objc::LANGUAGE.abi_version()` 落在
  `tree-sitter` 支持的 `LANGUAGE_VERSION..=MIN_COMPATIBLE_LANGUAGE_VERSION`
  区间内，并断言 `Parser::set_language` 成功；失败时 crate 内部
  `is_objc_parser_available()==false`，分析返回 `unsupported` 而不是 panic。
- 新增 crate `crates/objc`（package `gitnexus-objc`），feature `tree-sitter-objc`；
  CLI 通过 `gitnexus-objc/tree-sitter-objc` 传播（与 C/C++ 一致）。

## 3. 文件范围与头文件归属

- 源码：`.m` 为分析入口。
- 头文件：只纳入“项目相关” `.h`：
  - 与某个 `.m` 同目录且被该 `.m` 通过 `#import "X.h"` / `#include "X.h"`
    解析命中；或
  - 位于项目 include 根（`.m` 所在目录及其向上到项目根的目录）内、且被
    至少一个 `.m` 引用。
- 去重依据：`(canonical absolute path)` + 规范化相对路径；同一头文件被多个
  `.m` 引用只出现一次。每个头文件记录 `ownerSources`（引用它的 `.m` 列表，
  排序去重）与 `ownershipEvidence`（import 语句位置 + 解析结果）。
- 未被任何 `.m` 引用的头文件不进入图（不进 discovered）；如需全量头文件扫描
  由后续包定义。`.mm`、`.m` 以外的 C 源（`.c`）不纳入本适配（C 适配器负责）。

## 4. 提取契约

每符号必须带：`file`、`lineStart/lineEnd`、`owner`（class/protocol/category 名，
顶层 C 函数为 null）、`declarationKind`（declaration|definition）、
`language=objc`、稳定 ID。

### 4.1 C 声明

- `function_definition` / `function_declaration`：函数名、参数个数、是否 static、
  返回类型文本（不解释类型系统）。
- 后续包才做：struct/enum/typedef 等（本包只记录其名字若与调用解析无关，不产节点）。

### 4.2 Objective-C 声明

| 语法 | 节点 kind | owner | 备注 |
|------|-----------|-------|------|
| `@interface Foo` | `class` | `Foo` | declaration；可带 superclass 文本 |
| `@implementation Foo` | `class` | `Foo` | definition；与 @interface 配对 |
| `@interface Foo (Cat)` | `category` | `Foo` | category 名 `Cat`；方法 owner 仍 `Foo` |
| `@implementation Foo (Cat)` | `category` | `Foo` | definition |
| `@protocol P` | `protocol` | `P` | declaration（`@protocol P;` 前向声明记 declaration/forward） |
| `- (T)sel:(A)a other:(B)b` | `method` | 所属类/protocol | `isClassMethod=false`；selector=`sel:other:` |
| `+ (T)sel` | `method` | 所属类/protocol | `isClassMethod=true`；selector=`sel` |
| `@property (...) T name;` | `property` | 所属类/protocol | getter=`name`，setter=`setName:`（自定义 getter/setter 优先） |
| ivar 声明 | 不产节点（本包） | — | — |

- 方法 selector 重建：按参数标签拼接，标签缺省时用 `:`；无参数时 selector=方法名；
  保留完整 selector 原文与 `selectorParts`。
- 声明/定义关系：以 `(owner, selector, isClassMethod, kind)` 为键配对
  `@interface/@protocol`（declaration）与 `@implementation`（definition）方法；
  两条都建节点，各自带 `declarationKind` 与 `pairedSymbolId`（对方存在时）。
  同一 owner 多个同名同 selector 方法（重复声明）→ 不合并，`ambiguous=true`。
- 同名不同 owner 是两个符号，不得按名称合并。

## 5. 解析健康度（ERROR / MISSING）

- 每次解析同时统计 `ERROR` 与 `MISSING` 节点：数量、位置区间、所属文件。
- 文件级 `parseStatus`：
  - `clean`：0 ERROR 且 0 MISSING；
  - `recovered`：有 ERROR/MISSING 但 AST 仍产出至少一个可识别声明；
  - `failed`：解析失败或无任何可识别声明且存在 ERROR/MISSING。
- **不得**把“无 ERROR”等同于干净解析；**不得**因错误来自 C 宏而忽略。
  宏导致的 ERROR/MISSING 照实计数，并在 `diagnostics[].reason` 标注
  `macro-related`（仅当错误区间与 `#define` 使用/声明文本重合时；不做宏展开）。
- 分析报告：`discoveredFiles`、`parsedFiles`、`analyzedFiles`、`failedFiles
  [{file,stage,reason}]`、`skippedFiles`、`parseHealth {clean, recovered, failed,
  errorCount, missingCount}`；任一文件 non-clean → `complete=false`，
  空结果结论只能是 `no_matches_incomplete_analysis`（受覆盖范围限制）。
- 恢复范围：recovered 文件只提取其可识别声明，并在报告列出 `recoveredFiles`
  与每个文件的 `errorRanges`；不隐藏部分失败。

## 6. 调用建模

### 6.1 C 直接调用

`call_expression`（含函数指针调用？——不解析函数指针，记 unresolved reason
`function-pointer`）：按 callee 文本匹配项目内函数符号；同文件优先；
声明在项目头文件次之；仅按名称唯一匹配才产 CALLS；
多候选 → 不产边，记 `ambiguous`。

### 6.2 Objective-C 消息

- 识别 `message_expression`（`[recv sel:arg]`），递归处理嵌套消息
  （`[[Foo alloc] init]`：`alloc` 与 `init` 各一条消息；内层是外层 receiver 的一部分）。
- 消息记录：`selector`、`selectorParts`、`receiverText`、`receiverKind`
  （self|super|class|variable|expression|unknown）、`containerOwner`、
  `argumentCount`、`line/column`、`reason`。
- 解析依据（只有具备依据且目标节点存在时才产 CALLS）：
  1. `self` / `super` → containerOwner（category 的方法归属被扩展类）上的
     实例方法（`super` 允许父类链，仅当父类在项目内且唯一）；
  2. `[ClassName ...]` → `ClassName` 的类方法；
  3. 局部/参数/ivar 变量：仅当同一文件内有显式类型声明
     （`Foo *x` / `@property Foo *p` / ivar `Foo *_f`）且类型唯一时，
     解析实例方法；
  4. 以上不成立 → 不产 CALLS，保留 selector/receiver/reason
     （`unresolved-receiver` / `unknown-class` / `ambiguous-selector`）。
- 不得产生悬空边：target 必须是已建节点；一个 selector 在目标 owner 中
  对应多个方法 → 不产边（`ambiguous`）。
- 边属性：`callKind=objc-message`、`selector`、`confidence`、`resolution`；
  C 调用为 `callKind=c-function`。置信度沿用 C 适配分层，不设“无依据的确定”。

## 7. 可见性 / public-only

- Objective-C 无可靠 private 语义（头文件声明 ≠ 稳定 API）。本包：
  - 所有符号 `visibility=unknown`、`visibilitySource=unknown`；
  - `--public-only` / MCP public-only 对 objc 返回
    `capability.status=unsupported`、`reason=objc-visibility-not-modeled`、
    `match.status=unsupported`，**不返回空集冒充“没有公开声明”**；
  - 头文件声明作为独立证据 `apiSurfaceEvidence=declared-in-project-header`
    （不影响 visibility），并可列出 `headerDeclaredSymbols` 供后续包使用。
- 不把 C++ 规则套到 ObjC；不默认全部 public。

## 8. 集成面

| 集成点 | 变更 | 说明 |
|--------|------|------|
| CLI `--language` | 新增 `objc`；`auto` 检测 `.m`（`.mm` 检测为 objc 但返 unsupported，reason=objective-cpp-unsupported） | 错误信息列出 objc |
| `analyze` 分发 | 新增 `"objc" => run_objc_analysis(root)` | 与 C/C++ 同构输出 |
| `codelattice symbols` | 复用 shared projection；objc 符号 kind 归一化 | `class/category/protocol/method/property/function` |
| MCP facade | symbol search/context/graph 通过 language dispatch 支持 objc；`check_language_feature` 更新 | 不新增 handler |
| workspace-model | `.m`→objc、`.mm`→objc(unsupported)；`SUPPORTED` 语言集合与检测 | 不改既有语言映射 |
| 增量/缓存 | `DELTA_SOURCE_EXTENSIONS` 与 `is_delta_source_path` 含 `.m`/`.h`；stale 后 delta 提取走 objc 符号提取；删除/替换按 Review4 W 契约 | 缓存键含 language |
| feature | `tree-sitter-objc`（objc crate 与 CLI）；未启用时 `capability.status=unsupported`、`reason=feature-disabled`，不 panic、不静默空集 | 与 C/C++ feature 模式一致 |

## 9. Stop-lines

1. 不以“无 ERROR”冒充干净解析；MISSING 与宏相关 ERROR 必须计数并报告。
2. 不产无依据 CALLS：unresolved 消息不造边，不猜 receiver 类型，不产生悬空边。
3. 不把 objc 可见性当 public；public-only 必须 unsupported，不返回“空公开集”。
4. 不做宏展开、Xcode 工程解释、`.mm`、动态分派建模、类型推断。
5. 不新增 MCP 顶层 handler；`mcp_server.rs` 冻结内小改。
6. 不改 live repo / GitNexus-RC；不执行被分析项目构建脚本；不 stage/commit/push。

## 10. 验收门

1. grammar：精确版本 + ABI 区间测试；feature 关闭时 unsupported。
2. selector：`-`/`+`、无参/多段、`foo:bar:`、自定义 getter/setter、
   嵌套消息（`[[Foo alloc] init]`）、同名 selector 不同 owner 各自解析。
3. 头文件：`.m` import 的 `.h` 纳入且只出现一次；`ownerSources` 正确；
   未被引用头文件不纳入；`.mm` 报 unsupported。
4. C 函数：定义/声明配对；直接调用产 CALLS；函数指针调用 unresolved 无悬空边。
5. ERROR/MISSING：宏错误文件 `parseStatus=recovered|failed`、
   `errorCount>0`/`missingCount>0`、`complete=false`；
   空查询为 `no_matches_incomplete_analysis`。
6. 未解析 receiver：保留 selector/receiver/reason，无 CALLS 边；
   graph 无 dangling endpoint。
7. 增量：编辑 `.m` 后（同 MCP 会话或 CLI）结果替换而非追加；删除方法后
   不再返回；缓存失效生效。
8. 项目边界：嵌套独立包中的 `.m` 不进入单项目 objc 查询（Review4 T 契约）。
9. `cargo fmt --all --check`、`git diff --check`、受影响测试全绿；
   记录二进制 SHA-256、features、grammar 版本。

## 11. Review8 修复 preflight（2026-10-23）

- 依据：`codelattice-review8-20261023-vbg3oyiz/REVIEW.md`，冻结
  `cc614f54…` 的三个正确契约均 RED；保留原始证据，不覆盖。
- 声明按 grammar 的多值 `declarator` 字段遍历，避免以两个节点 kind
  代替合法声明全集；for-in 按实际 `body` 字段限定循环变量范围。
  不扩展类型推断，只恢复显式绑定事实和词法范围。
- ObjC 源码准入返回 canonical 相对身份，快照、增量提取和 purge
  使用同一身份。内部文件/目录别名去重并防环，删除别名不删除真实源；
  根外链接仍在读取之前拒绝。其它语言保留原快照路径语义。
- 原生 impact：`walk_type_hints` 与 `scan_file_mtimes` 均为 medium，
  分别报告 4 / 6 个直接调用方；图标记 `fresh_delta_plus_stale_baseline`，
  仅作静态定位。共享缓存路径风险通过语言限定和 Rust 回归控制。
- 验证：先固化裸声明/多声明/指针及单语句循环体的正反矩阵，
  再以 MCP 内存/持久缓存验证 alias 新增、删除、重指向、目标编辑与
  全量 `(id,file,name)` 集合一致。运行新增和受影响套件，保留已有绿线。
- 兼容：仅 ObjC 持久缓存新增 adapter 语义版本；缺失或不匹配时重建，
  防止源码未变却复用修复前的绑定事实或词法路径快照。其它语言缓存保留。
- grammar 原件核对：3.0.2 的 `for_statement` 是两种规则的合集，普通 for
  有 `body` 字段，for-in 分支是右括号后的 `_non_case_statement`，未命名
  字段。实现必须同时读取字段与该分支的实际节点，不能仅看 node-types 合集。
