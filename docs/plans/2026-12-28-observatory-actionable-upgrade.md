## 1. 反过度防御裁剪清单

**建议分两个 Phase 顺序施工，每段均实现完整功能并独立验收。** `kimi3.2flashmax` 每段使用干净上下文，避免两个施工段同时修改 `app.js` 和 `torus-canvas.js`。

| 刻意不做 | 最小替代方案 |
|---|---|
| Web IDE、Monaco、语法解析器 | 原生 `<pre>` + 行号 + 目标行高亮 |
| AI 聊天、模型 API、Prompt 管理 | 浏览器复制 Markdown 证据包 |
| 图数据库、新索引服务、后台计算任务 | Python 字典、集合、`deque` |
| 通用图算法框架、复杂环检测 | 双向模块调用计数、有界 BFS |
| 新缓存系统、持久化体检报告 | 复用现有邻接缓存，体检按需计算 |
| 多层安全策略、权限配置、文件代理 | 快照根目录校验、体积限制、二进制拦截 |
| 新增顶栏按钮组、第三个主视图 | 复用现有下拉菜单、抽屉、调用流向 |
| 重写 Canvas、重构现有焦点系统 | 增加一个独立的高亮绘制入口 |
| Rust 改动、新依赖、构建步骤 | Python 3 标准库 + 原生 ES Module |

每个新增接口的输入与安全检查控制在 **10～15 行**。离线 JSON 保留当前浏览能力，不伪造全仓分析结果。

## 2. 分阶段执行方案

统一沿用 `codelattice-ui-server.py:117–122` 的响应格式。

```json
{"success":true,"data":{},"error":null}
{"success":false,"data":null,"error":"错误说明","hint":"操作建议"}
```

以下契约使用 `N`、`E` 表示内联的节点与边对象，所有 `nodes`、`edges` 数组统一使用这两种结构。

```json
N = {"id":"s1","label":"parse","kind":"symbol","file":"src/a.rs","line":42,"language":"rust","ffi":false}
E = {"source":"s1","target":"s2","kind":"calls","confidence":0.85,"reason":"same-module"}
```

未知行号用 `0`，未知置信度用 `null`，不补造数据。

### Phase 1 · 源码透视 + 架构体检

**目标**　开发者打开项目后，可以立即发现架构问题，点击光束即可查看真实源码。

**精确文件写集**

```text
scripts/codelattice-ui-server.py
scripts/test_codelattice_ui_server.py
webui/observatory/{index.html,styles.css,api.js,app.js,torus-canvas.js}
webui/contract-tests/tests/observatory.test.mjs    # 新增，复用已有 playwright-core
```

#### A1. 补齐全量调用边（必须先做）

当前 `.adj.json` 虽然覆盖全量节点，但每个方向仅保留前 40 个邻居。直接用于体检或最短路径会产生错误结论。

- 保持现有 `in/out` 和 40 条限制不动。
- 在 `distill_full_graph` 生成 sidecar 时，每个符号补充 `callsTail`，仅保存 `out` 未收录的真实 CALLS 边，沿用 `[targetId,"calls",confidence,reason]` 格式。空数组也保留，兼作完整性标记。
- 将已有的 `lang`、`ffi` 信息保留到 sidecar 和精简图节点。
- 用一个小函数读取完整调用图。未截断快照直接读取 `graph`，截断快照读取 `out + callsTail`，反向邻接由完整出边生成。
- 旧截断快照缺少完整索引时返回 `409`，明确提示重新分析。保留原有搜索和邻居功能。

#### A2. 源码透视

`GET /api/snapshot/<id>/source?file=src/a.rs&line=42&context=7`

`data` 契约如下，`lines` 为不带行号的原始文本数组。

```json
{"file":"src/a.rs","line":42,"startLine":35,"lines":["..."],"editorUrl":"vscode://file/Users/me/demo/src/a.rs:42"}
```

- 根目录只取 `find_snapshot()` 返回的 `info.root`，拒绝缺失或不可用根目录、绝对文件路径。
- `realpath` 解析根目录和目标文件，使用 `commonpath` 判断归属，拒绝软链接越界。
- 普通文件限定 2 MiB，拒绝 NUL 字节及无法解码的 UTF-8 文件。
- `line ≥ 1`，`context=0…7`。默认展示 15 行，首尾不足时向另一侧补齐。
- 非法参数 `400`，越界 `403`，文件不存在 `404`，过大 `413`，二进制 `415`。

**交互落点**

- 调用清单 `.crow-detail` 原因说明下方增加源码区，展开时才请求。
- 当前焦点文件在抽屉摘要区提供同样的「查看源码」文字入口。
- 行号暗灰，目标行淡蓝底色，右上角两个无框文字操作「复制位置」「在 VS Code 打开」。
- `textContent` 渲染源码，复制相对路径 `src/a.rs:42`，编辑器链接使用编码后的绝对路径。

#### A3. 一键架构体检

`GET /api/snapshot/<id>/audit`

```text
{
  "nodes": [N],
  "cycles": [{"a":"A","b":"B","ab":12,"ba":5,"edges":[E]}],
  "hubs": [{"id":"s1","fanIn":23,"callerModules":6,"edges":[E]}],
  "risks": [{"module":"A","ffi":8,"crossLang":3,"review":12,"edges":[E]}],
  "islands": [{"module":"C","symbolCount":15,"nodeId":"s3"}]
}
```

| 病灶 | 计算规则 | 星环表现 |
|---|---|---|
| 模块互调 | `A→B > 0 && B→A > 0`，按两方向总边数降序 | 双向琥珀光束 |
| 高扇入枢纽 | 去重外部调用模块数 ≥4，按 fan-in 降序 | 中心亮星 + 多方向汇入 |
| 边界聚集 | 按调用方模块统计 FFI、已知跨语言、低置信及启发式调用 | 青色边界、琥珀待核对 |
| 疑似孤岛 | 含本地符号且外部模块 CALLS 入边为零 | 模块亮起，不画虚构边 |

计算使用全量真实调用边。响应仅附代表性证据边，每项最多 8 条，互调保证两个方向都有证据，`nodes` 包含所有证据端点。统计值始终来自完整数据。

**HUD 摆放**　现有「热点 / 变更 ▾」下拉菜单首行增加「架构体检」。点击后打开右抽屉，四组问题按数量展开，选择问题即切回星环聚光。孤岛固定显示「静态线索，非死代码证明」。

### Phase 2 · 真链路追踪 + 提交前冲击波 + 证据包

**目标**　沿真实调用链追查问题，并在提交前看清改动影响，直接把证据交给外部 AI。

**精确文件写集**

```text
scripts/codelattice-ui-server.py
scripts/test_codelattice_ui_server.py
webui/observatory/{index.html,styles.css,api.js,app.js,flow-view.js,torus-canvas.js,snapshot-adapter.js}
webui/contract-tests/tests/observatory.test.mjs
```

#### B1. 最短调用路径

`GET /api/snapshot/<id>/path?from=s1&to=s4&maxDepth=6`

```text
{"mode":"target","nodes":[N,N,N,N],"edges":[E,E,E]}
```

- `from + to` 沿 CALLS 出边 BFS，使用 `deque + visited + parent`，首次命中即回溯。
- 仅传 `from` 时，反向寻找最近入口，正向寻找最近 FFI 边界。两者取跳数较少者，同深度优先入口。
- `mode` 取 `target | entry | ffi | null`，入口路径按真实调用方向返回。
- 深度默认及上限均为 6。相同端点返回单节点，未知节点 `404`。
- 有界搜索未命中返回 `200` 和 `{"mode":null,"nodes":[],"edges":[]}`。

**HUD 摆放**　调用流向中间焦点卡下方增加两个无框文字操作「选择终点 →」「追到入口 / FFI」。

选择终点时复用顶栏搜索框，临时显示「选择调用终点…」。结果选中后保留起点，在流向视图呈现可横向滚动的完整链路 `A → M1 → M2 → B`。切回星环后保留同一组逐段连续光轨。

#### B2. 提交前冲击波

扩展现有 `POST /api/detect-changes`，只增加可选 `snapshotId`，不新增接口。

```json
{"root":"/Users/me/demo","language":"rust","scope":"all","snapshotId":"snap-001"}
```

原 CLI 返回字段全部保留。有 `snapshotId` 时，验证快照与 Git 根目录一致，在 `data` 中追加：

```text
"impact": {
  "matchedIds":["s1",null],
  "hop1":["s2","s3"],
  "hop2":["s4"],
  "nodes":[N],
  "edges":[E]
}
```

- `matchedIds` 与 `changedSymbols` 顺序对应。优先精确 ID，其次唯一文件与符号名匹配，歧义保留 `null`。
- 多个改动符号一起作为起点，沿 CALLS 入边走两层，按最短层级去重。边始终保留真实调用方向。
- `impact:null` 表示缺少完整索引，仍展示真实 CLI 审查结果。
- 前端使用已有 `isTestPath()` 识别测试线索，复用 `classifyRelation()` 判断待核对边。

**HUD 摆放**　继续使用「查本地改动」。命中后自动打开抽屉并切回星环，原有 `#gitStrip` 增加「复制证据包」文字操作。

改动符号亮橙，直接调用方白色，二跳测试或消费方青色，其余星点透明度乘 `0.15`。抽屉列出变更符号、未核对调用和推荐测试。

#### B3. 一键复制证据包

纯前端函数 `buildEvidenceMarkdown()`，调用 `navigator.clipboard.writeText()`。

```markdown
## CodeLattice 提交前审查
- 项目 / 快照时间 / scope / Git 风险
### 变更符号
- symbol · path:line · 变更类型
### 未核对调用
- caller → callee · path:line · confidence · reason
### 推荐测试
- testSymbol · path:line
### CLI 复核建议
- reviewChecklist / recommendedFollowups
```

每组最多 10 条，超出注明总数。附静态分析限制，不复制完整源码、绝对根路径或原始 JSON。

#### B4. 传递反向依赖亮度权重（被越多项目/模块直接或间接依赖，星区与核心星越亮）

解决多项目大工作区（几十个库）下「核心底座库」与「叶子项目」亮度拉不开差距的问题：

- **后端（`scripts/codelattice-ui-server.py`）**：
  - 在 `distill_full_graph` 中基于全量真实跨模块 `calls`/`imports` 边建有向依赖图 `A → B`（`A` 依赖 `B`）；工作区模式下补充轻量只读 manifest 同名/路径依赖匹配（仅扫描同工作区已发现子项目的 `cjpm.toml` / `Cargo.toml` / `package.json` 中的依赖名，匹配同工作区内兄弟项目名，约 25 行纯标准库解析，不执行任何命令）。
  - 对每个模块跑反向 BFS，算出 `directDependents`（直接依赖它的项目/模块数）与 `transitiveDependents`（直接 + 间接依赖它的总项目/模块数），写入 `moduleGraph.modules[i]`；同时把工作区跨项目 manifest 依赖边写入 `moduleGraph.edges`（`kind: "depends"`）。
  - 每个模块按 `log1p(transitiveDependents)` 归一化出 `depWeight`（`0.0 ~ 1.0`），同步影响该模块高扇入符号的 `importance` 权重。
- **前端（`snapshot-adapter.js` + `torus-canvas.js`）**：
  - 扇区外晕、核心星光晕与尺寸按 `depWeight` 拉开明显视觉梯度（被多项目直接/间接依赖的底座库如 `CJson` 明显更亮、浮雕更高；0 反向依赖的叶子项目柔和退后，即使 30+ 个库也能一眼看出谁是核心底座）。
  - 模块路牌 `title` 悬停提示展示 `被 N 个模块/项目依赖（直接 X · 间接 Y）`，无任何额外弹窗或按钮噪声。

## 3. 关键设计取舍与避坑点

以下行号均按当前仓库源码定位。

| 精确对接点 | 施工要求 |
|---|---|
| `server.py:1176–1224` | `top_neighbors()` 会截断。先补 `callsTail`，保留已有 `in/out` 契约 |
| `server.py:1954–2001` | `_load_adj_sidecar()` 已有 mtime + 最近 4 份缓存，直接复用 |
| `server.py:1434–1528` | `_neighbors_from_adj()` 混有 imports、related，且二跳有限额，不能直接用作 BFS |
| `server.py:457–503, 970–996` | 复用 `_build_module_resolver()`；`moduleGraph` 混合边类型且截断至 600 条，不直接统计互调 |
| `server.py:1009–1029` | 入口优先使用 `insights.entryPoints` 和真实 `main`，零入边不能直接认定为入口 |
| `server.py:3209–3238` | 三个 GET 分支放在通用 `/api/snapshot/` 匹配之前 |
| `server.py:2815–2877` | 在 CLI JSON 成功解析后追加 impact。工作区语言 `workspace` 发送前转为 `auto` |
| `api.js:29–91, 250–256, 299–312` | 复用 `request()`、现有 envelope 和 AbortSignal，不复制 neighbors Worker |
| `app.js:672–709, 790–822` | 源码挂在现有行展开事件中，复制与跳转阻止冒泡，避免触发折叠或双击换焦点 |
| `app.js:893–945, 986–1034` | 修改 `renderQuickMenu()` 和 `runDetectChanges()` 即可接通两个入口 |
| `app.js:1544–1607` | 在 `chooseSearchResult()` 内原有 `setView(0)` 之前拦截终点选择，否则起点会被覆盖 |
| `flow-view.js:111–217, 234–277` | 保留三列正常模式，增加链路展示分支，勿把多跳链强塞进现有焦点辐射 SVG |
| `snapshot-adapter.js:1316–1336, 1508–1539` | `item.line` 是关联符号定义行，UI 标注「定义位置」。远端节点通过 `ensureRemoteNodeRegistered()` 登记 |
| `torus-canvas.js:370–416, 430–520` | 单独增加 `setSpotlight()`，复用 `_ensureNodeStar()`，保护高亮端点，禁止改写普通 `rays` 的单焦点语义 |
| `torus-canvas.js:1083–1105, 1206–1248` | 在现有星点透明度计算及任意起终点曲线绘制处融合聚光和连续光轨 |
| `styles.css:571–578, 647–665, 856–879` | 保留 348px 抽屉。修正窄屏 `.flow-cols` 的 `padding:14px` 覆盖顶部安全间距问题 |

**只增加三项主要前端状态**：`auditResult`、`spotlight`、`pathFromId`。源码沿用 `expandedRow`，冲击波数据放入 `detectChanges.impact`。

- 切换快照清空全部新状态，普通重新聚焦清除聚光，Tab 切视图保留路径。
- 防止异步 `/neighbors` 返回后覆盖聚光，复用 `app.js:432–469` 的请求序号及焦点校验方式。
- 核对持久化增加稳定的 `[source,target,kind]` 键，避免远端边重新排序后证据包重复列出已核对边。
- 窄屏保持现有顶栏控件数量，必要时把「查本地改动」收进已有下拉。抽屉打开后流向区域可改单列滚动，禁止压叠。

## 4. 机械验收标准

### Python 单测与接口回归

- [ ] `source` 正常返回 15 行，首尾、短文件、中文路径、空格路径正确。
- [ ] 绝对路径、编码后的目录穿越、软链接越界、二进制、超限文件全部拒绝。
- [ ] 第 41 条 CALLS 边能够参加体检及 BFS，原 `in/out ≤ 40` 断言保持通过。
- [ ] 未截断小图无 sidecar 仍可分析，旧截断快照明确提示重新分析。
- [ ] 双向模块调用正确计数和排序，单向调用、imports、related 不产生假环。
- [ ] 3 个外部模块调用不入榜，4 个入榜，同一模块重复调用不重复计数。
- [ ] FFI、待核对聚集和零外部入边统计均可由真实边复算。
- [ ] BFS 覆盖竞争路径、环路、同节点、方向相反、深度超限、入口反查、FFI 正向追踪。
- [ ] 冲击波覆盖多起点、两跳去重、未映射符号、干净工作区、无 `snapshotId` 旧契约。

### 真实浏览器 E2E

使用已有 `playwright-core` 启动真实 Chromium，连接临时目录中的真实 Python 服务与 Git 测试项目，不 mock API。

- [ ] 展开前没有 `/source` 请求，展开后目标行唯一高亮，复制内容和 VS Code URI 正确。
- [ ] 体检问题点击后抽屉内容、真实光束端点与 API 一致，孤岛没有虚构光束。
- [ ] 选择终点后焦点 A 不变，四节点路径显示三段连续光轨，Tab 往返仍保留。
- [ ] 查本地改动后仅三层目标聚光，非目标星压暗，干净工作区恢复正常。
- [ ] 勾选核对后再次复制，Markdown 已移除对应待核对项。
- [ ] 快速切换焦点、快照后，迟到响应不会覆盖当前画面。
- [ ] `1440 / 1119 / 1024 / 768 / 390px` 下检查搜索聚焦、抽屉开关、链路展开，DOM 矩形无意外重叠、页面无横向溢出。
- [ ] 复用 `window.__observatory` 和 `getTorusDebug()`，补充聚光端点调试字段，持续断言 `allStarToStar === true`、`hop2Valid === true`。
- [ ] 正常流程零未捕获异常，原搜索、热点切换、双击飞入、Esc、离线 JSON 全部回归通过。

```bash
python3 -B -m unittest -k test_obs_ -k test_09 -k test_11 -k test_12 scripts.test_codelattice_ui_server
node --test webui/contract-tests/tests/observatory.test.mjs
cargo fmt --check
git diff --check
git diff --exit-code -- crates/
```

新增 Python 测试统一使用 `test_obs_` 前缀。Phase 1 验收通过后再执行 Phase 2。

**本次仅完成只读源码核对与实施规划，未修改仓库文件，未执行上述验收。**