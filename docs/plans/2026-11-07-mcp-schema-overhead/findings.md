# 结论

CodeLattice 在该 DSH 配置中的声明开销确实显著大于 CodeGraph，原因是 full 模式暴露 50 个工具，而 CodeGraph 的当前 MCP 只暴露 1 个 codegraph_explore。另有统计口径问题：累计输入包含缓存读取，摊销到每次工具调用的数值不是调用本身的消耗。

## 已确认的链路

1. /Users/jiangxuanyang/.dsh/profiles/desktop/cordis.patch.yml:360 显式设置 CODELATTICE_MCP_TOOLSET: full。该 profile 的 wrapper 路径是已更新的 CodeLattice-Tool；安装 wrapper 的常规启动分支继承 env，不会把 full 自动收缩成 ai。
2. crates/cli/src/mcp_server.rs:15013 的环境解析默认 ai；AI_TOOLSET_TOOLS 为 workflow/project/symbol/change_review/workspace/cache 六个门面。full 把低层工具和门面一起公开，core 为 25 个工具。
3. 当前 installed runtime 的临时 MCP 握手实测：full=50、core=25、ai=6；CodeGraph=1。详见 codelattice-{full,core,ai}.json、codegraph.json。
4. 真实 DSH request/header 同时保存了 50 个 CodeLattice 声明与 1 个 CodeGraph 声明。对应 JSON 分别为 60,430 和 1,622 UTF-8 bytes，约 37.3 倍。已脱离会话原文，仅保存这两组公开工具定义；见 request-header-schema-comparison.json。

## 大小比较

统一成相同 OpenAI function declaration JSON 后（仅 name/description/parameters + 相同外层，compact JSON、UTF-8）：

| 模式 | 工具数 | JSON bytes |
| --- | --- | --- |
| CodeLattice full | 50 | 61,080 |
| CodeLattice core | 25 | 30,723 |
| CodeLattice ai | 6 | 11,198 |
| CodeGraph | 1 | 1,623 |

full/CodeGraph 约 37.6 倍，ai/CodeGraph 约 6.9 倍；full→ai 声明体积减少约 81.7%。这是声明 JSON 大小，不是假称为精确模型 token。

在真实 DSH header 的同一格式中仅保留已实测 ai 模式的六个工具，结果为 11,120 bytes，预计相对 full 减少 81.6%。这一步是可复核的筛选预测，不冒充已经修改并重启 DSH 后的模型请求；配置保持原样。见 actual-header-ai-subset-metrics.json。

约四分之三的 full 声明体积是参数 Schema。真实 header 内 root 重复 47 次、language 45 次、compact 36 次、responseProfile 25 次。仅缩短顶层说明文字不能消除主要开销。compact=true 是调用参数，缩结果时不会删掉 tools/list 中注册的其他 49 个工具。

CodeGraph 把问题、源码、关系与影响范围聚合到一个 explore 入口；CodeLattice 的 full 同时暴露多层 API，造成常驻声明重复。两者分析能力并非逐项等价，但当前体积差异能由接口暴露方式直接解释，不能说是代码图谱分析本身必然需要如此多输入。

## 用户给出的 30 天账如何解读

- 按用户数字，CodeLattice 1.72 亿 / 9,826 请求约为每请求 17,505 个工具表 token；CodeGraph 0.05 亿 / 9,608 约为 520，约 33.6 倍。当前声明实测的 37 倍差异与其量级一致。
- “摊到每次调用 5,733 万”把未调用时的所有请求开销分摊到 3 次调用，不是某次 CodeLattice 分析返回了 5,733 万 token。
- 本轮未复算 105 会话 / 23,001 请求，也没有原统计脚本和其 tokenizer，因此不把用户的 30.40 亿或精确比例冒充独立核验结果。不同历史 schema/请求适配器的体积可能不同。
- 抽查四次 DSH usage：inputTokens 合计 17,522，cacheReadTokens 合计 735,360，缓存读取约占两者之和的 97.67%。这是四请求样本，不外推到整个 30 天，也不把缓存比例直接归因到某一个 MCP。
- 总输入 token、上下文占用和费用需要分别看。不能把缓存命中的输入统一按未缓存单价计算。DeepSeek 官方 Context Caching 文档定义了 prompt_cache_hit_tokens 与 prompt_cache_miss_tokens，见 https://api-docs.deepseek.com/guides/kv_cache 及 deepseek-cache-reference.json。此处不套用某个 API 单价到 deepseek-account 客户端账单。

## 处理顺序

先将 DSH 的 CodeLattice 常用模式由 full 改为已有的 ai；这样仍保留六个常用门面，调用解析修复也保留。full 留给专项诊断。此更改尚未执行，避免将用户的原因询问当作全部重 MCP 开关授权。

随后再评估日常接口收敛、详细工具/参数按需发现，处理 ai 仍比 CodeGraph 大约 6.9 倍的设计债。仅调整开关、缩结果或删除说明都不能代替这一层优化。

## 核验中的限制与修正

- CodeGraph 初次未定位到巨大 mcp_server.rs 的目标实现，按仓库规则先尝试图谱后用精确 rg 和窄范围源码确认；没有读回其已提供的无关 assistant.rs。
- 常用 Python 环境无 tiktoken；未安装依赖，也未用字符数除固定值冒充精确 tokenizer。
- 首个抽查 workspace 的 request/header 不包含这两个 MCP，初次前缀匹配得到零；没有将零当作结论。保留 first-unmatched 与 selection 记录，改取另一个真实请求 header 后确认 50/1。
- 官方文档搜索连接失败，Python HTTPS 证书链不被其 trust store 接受；未关闭 TLS 校验。改用系统 curl 正常校验抓取，识别 kv_cache_hit 实际返回 First API Call 后，换到真正的 /guides/kv_cache，验证两个缓存字段均存在。
- 没有改生产代码、部署文件、DSH 配置或 MCP 开关；没有复制会话原文，只有公开工具 Schema、usage 数字与结构元数据。
