# 第五轮 · 变更审查中的项目身份与稳定性

## 预检与执行卡

本地开发版。CodeGraph 定位 build_workspace_graph、map_files_to_owners、compute_workspace_impact、bfs_traverse。原生 impact_preview 评估建图 HIGH（10 个公开符号）、归属 HIGH（跨 3 文件）、CLI 汇合 HIGH（跨 2 文件）、cross_project_impact HIGH（2 个直接调用者）、bfs_traverse MEDIUM。第四轮二进制复现两个明确 owner 仅一个 direct，beta 变为 0.35 间接项，50 文件严格模式前三次原始计数 138、132、108。

采用现有 inventory 与图身份，最近真实清单优先。无清单时仅保留源码区域。稳定弱边方向，保持单边、低置信度和不传播。项目结果按直接、可信度、距离合并再降噪，同一目标只遍历一次。避免仅排序最终 JSON 掩盖前面已丢的项目。保持图协议、遍历深度和日常筛选。
写集限 workspace-model 的 lib/impact、CLI lib、开发版隔离回归和本报告。先红后绿，测试两种策略、多次独立进程、脚本配置、嵌套/纯源码、非仓颉、临时索引和原生治理。禁止修改真实索引、预览、生产安装、其他仓、全局配置、用户缓存及服务，不提交、不推送、不扩展语言分析。

## 第六轮勘误

下方第五轮的 158 个变更符号来自过期缓存，撤回该符号数及相应位置结论。用保留的第五轮二进制和相同 54 文件索引复跑，旧隔离缓存为 158，空缓存为 157。按文件、ID、起止行对比，旧侧独有 23 项、干净侧独有 22 项。旧结果的 map_files_to_owners 终点为 2148，正确为 2137。旧的跨项目哈希只验证归属、项目和边的稳定性，不能证明符号新鲜。最终源码与原索引的对照及本轮完整索引数据见 [第六轮报告](2026-12-15-mixed-cache-review.md)。

## 实测与结论

开发构建为 `target/dev-queries/codelattice`，保留前四轮功能。未修改安装版、现有服务、桌面预览或用户索引，未提交发布。

- 两个 CJPM 成员同时变更。第四轮二进制 daily 和 strict 各 12 次，各有 5 次漏报一个直接项目。第五轮两种模式分别 12/12 返回 alpha、beta 两个 direct，距离 0，置信度 1。反转文件列表和同项目多文件得到相同汇合结果。额外 Rust 单测直接传入正反两种列表，避免 git add 顺序被 Git 归一化掩盖。
- beta/src/subdir 两个源文件只暂存 foo.cj，原来两种模式均为 0 个直接项目，修复后归到 project:beta。嵌套 Cargo 清单取最近的 child/inner。没有任何清单的 code 目录仅标 source_area:code，projectId 为 unknown，直接项目数 0。工作流和脚本仍按资产处理，禁止模糊命中同名项目。
- 图中每对清单仍只有一条 adjacent_to，按相对路径排序固定方向，置信度 0.35。该方向用于存储，不证明项目依赖。严格模式可见弱边，日常继续降噪。跨图遍历借用邻接边，同一 owner 只算一次。记录候选与继续传播分开，弱边不会扩展。更高置信度优先，同分取较短路径，直接修改总优先。单测覆盖弱边先到、边顺序反转、真实两跳依赖及禁止弱边传播。仍沿用深度 2 和已有清单解析能力，未扩展依赖推断。全对邻接图的边数仍随项目数量平方增长。
- 同一原始 50 文件临时索引，136 个变更符号、33 个未映射块。旧二进制严格模式原始计数依次 138、132、108、143、142、128，六次均仅根项目为 direct。日常原始计数 140、144、143、141、144、143，展示 18 或 19 个，直接 1 或 2 个。新二进制在原始索引及本轮扩大后的索引上均以 --limit 1500 复跑，两种策略各 6 个独立进程。每行 6 次下列字段按 JSON 键排序后完全一致，数组保留原序。对照字段包括 fileOwners、workspaceImpactSummary、affectedProjects、affectedWorkspaceEdges、unsupportedBoundaryHits、crossProjectRisk。

| 临时索引 | 策略 | 直接 | 原始 | 展示 | 折叠 | 展示边 | 本机 SHA256 前 10 位 |
|---|---|---:|---:|---:|---:|---:|---|
| 原 50 | daily | 10 | 144 | 24 | 120 | 16 | 33d13ef402 |
| 原 50 | strict | 10 | 144 | 144 | 0 | 1421 | f9610dc238 |
| 本轮 54 | daily | 11 | 144 | 24 | 120 | 16 | 2fe24e2b16 |
| 本轮 54 | strict | 11 | 144 | 144 | 0 | 1556 | 18c362d15f |

54 文件旧缓存报告含 158 个变更符号（已勘误）、35 个未映射块，新增直接项目为 workspace-model。原生风险仍为 critical，有两个不支持的 C# 边界。严格列表包含邻接及测试样本，144 项不能视为 144 个确定依赖。摘要含本机路径，跨机器不要求哈希相同。原生 precommit 默认全工作区也通过，含已有 desktop 预览对应项目，直接 12 个、展示 25 个。两份临时索引均明确排除预览。

workspace-model 37 项、五特性 CLI 80 + 387 + 30 及专项 4 + 2 + 8 项通过。仓颉 261 项通过、1 项忽略。开发脚本 7 + 15 + 13 组及 MCP、ABI、workspace smoke 通过。内存三个入口分别保留 16、淘汰 4，超预算样本活跃堆约 304.1 MiB，缩短空闲时间后无请求时 107 KiB，footprint 峰值 423.4 MiB、空闲时 58.6 MiB，重启可恢复。格式、差异、临时索引检查和原生 precommit 默认 22 + 347、并发及 17 项检测 smoke 通过。没有运行真实仓库、全特性全工作区或生产服务测试。

## 复跑

在仓库根用 bash 子 shell 运行。原 50 文件对照直接使用第四轮留下的临时索引。下方命令为当前批次创建新临时索引，不使用用户的暂存区。

```bash
(
  set -e
  tmp=$(mktemp -d)
  export CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}" RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}"
  export HOME="$tmp" CODELATTICE_CACHE_DIR="$tmp/cache" CODELATTICE_MCP_BIN="$PWD/target/debug/codelattice"
  export CODELATTICE_MCP_WRAPPER="$tmp/no-wrapper" CODELATTICE_PRECOMMIT_REPORT="$tmp/native.json"
  export GIT_AUTHOR_NAME=Fixture GIT_COMMITTER_NAME=Fixture GIT_AUTHOR_EMAIL=fixture@example.invalid GIT_COMMITTER_EMAIL=fixture@example.invalid
  bash scripts/dev-query-build.sh
  for name in workspace-tests project-tests regression smoke; do python3 "scripts/dev-query-$name.py"; done
  python3 scripts/codelattice-mcp-memory-smoke.py target/dev-queries/codelattice
  cargo test -p gitnexus-workspace-model
  cargo test -p gitnexus-cangjie --features tree-sitter-cangjie
  cargo test -p gitnexus-rust-core-cli --features tree-sitter-cangjie,tree-sitter-c,tree-sitter-cpp,tree-sitter-objc,tree-sitter-arkts --lib --test mcp_server --test productization_commands --test detect_changes_regressions --test workspace_inspect --test analyze_workspace
  cargo fmt --check
  git diff --check
  bash scripts/codelattice-precommit-check.sh
  export GIT_INDEX_FILE="$tmp/review.index"
  git read-tree HEAD
  git add -- crates/workspace-model/src/{impact,lib}.rs docs/plans/2026-12-15-workspace-review.md crates/cangjie/src/{graph.rs,extractors/references.rs,extractors/references/evidence.rs,extractors/references/function_imports.rs} crates/cangjie/src/graph/package_calls.rs crates/cangjie/tests/platform_identity.rs crates/cli/src/{graph_projection.rs,lib.rs,mcp_job.rs,mcp_server.rs,mcp_server,webui_snapshot.rs,workspace_analyze.rs} crates/cli/examples/dev_bindings crates/cpp/src/{graph.rs,extractors/call.rs} fixtures/cangjie/platform-save fixtures/dev-queries docs/guides/dev-queries.md docs/plans/2026-12-15-{mcp-memory,dev-queries}.md scripts/codelattice-mcp-memory-smoke.py scripts/dev-query*.py scripts/dev-query-build.sh scripts/dev_review.py
  git diff --cached --check
  python3 - <<'PY'
import hashlib, json, subprocess
for strict in (False, True):
    results = set()
    for i in range(6):
        cmd = ["target/dev-queries/codelattice", "detect-changes", "--root", ".", "--language", "rust",
               "--scope", "staged", "--limit", "1500"]
        if strict:
            cmd.append("--strict-workspace")
        d = json.loads(subprocess.check_output(cmd))
        keys = ["fileOwners", "workspaceImpactSummary", "affectedProjects",
                "affectedWorkspaceEdges", "unsupportedBoundaryHits", "crossProjectRisk"]
        results.add(hashlib.sha256(json.dumps({k:d[k] for k in keys}, sort_keys=True).encode()).hexdigest())
    print(strict, results, d["summary"], d["workspaceImpactSummary"])
    assert len(results) == 1
PY
)
```
