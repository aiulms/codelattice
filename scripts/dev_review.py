"""仓颉工作区静态对照。基线文件只读，分支仅保存改变的记录。"""
from collections import defaultdict
from hashlib import sha256
import json


def digest(data):
    return sha256(data).hexdigest()


def validate(records):
    if not isinstance(records, dict):
        raise ValueError("快照记录类型异常")
    for item in records.values():
        if not isinstance(item, dict) or not isinstance(item.get("calls"), list) or any(
                k not in records for k in item["calls"]):
            raise ValueError("快照记录或调用端点不完整")


def read_index(path, scope=None):
    raw = path.read_bytes()
    data = json.loads(raw)
    if data.get("format") != "cj-review.4":
        raise ValueError("基线版本不匹配，请用 snapshot 重新生成基线和两侧差量")
    project = data.get("project")
    if not isinstance(project, dict) or not project.get("modules") or (scope and project != scope[2]):
        raise ValueError("快照版本、模块、源码目录或范围不同，请用同一范围重新生成基线")
    if scope and project["mode"] == "cjpm":
        missing = sorted(set(data["sourceFiles"]) - scope[0].keys())
        if missing:
            raise ValueError(f"已选基线文件缺失，不能确认删除 {missing[:5]}")
    validate(data["records"])
    return digest(raw), data["records"], data["project"], data["excluded"]


def inventory(root, mode="strict"):
    """CJPM 清单决定分析范围。严格模式还拒绝未归属的源码和混合工程。"""
    import os
    import tomllib
    from pathlib import Path
    if mode not in {"strict", "cjpm"}:
        raise ValueError("未知快照范围")
    files, manifests, modules, excluded = {}, {}, {}, []

    def inside(path):
        if not path.is_relative_to(root) or ".." in path.parts or path.resolve() != path:
            raise ValueError(f"项目路径越界或含符号链接 {path}")
        return path.relative_to(root).as_posix()

    def load(folder):
        file = folder / "cjpm.toml"
        key = inside(file)
        data = file.read_bytes()
        doc = tomllib.loads(data.decode())
        manifests[key] = digest(data)
        if "package" in doc:
            package = doc["package"]
            name, src = package.get("name"), package.get("src-dir", "src")
            if not name or not src or Path(src).is_absolute():
                raise ValueError(f"请核对包名与 src-dir {key}")
            directory = folder / src
            rel = inside(directory)
            if not directory.is_dir() or rel in modules:
                raise ValueError(f"源码目录缺失或重复 {rel}")
            modules[rel] = [key, name]
        return doc

    doc = load(root)
    ws = doc.get("workspace", {})
    members = ws.get("members", [])
    for member in ws.get("build-members") or members:
        if not member or member not in members or Path(member).is_absolute():
            raise ValueError(f"无效 CJPM 成员 {member}")
        if "package" not in load(root / member):
            raise ValueError(f"成员缺少 package {member}")
    if not modules:
        raise ValueError("没有可分析的 CJPM 包或成员")
    def fail(error):
        raise error
    selected = {root / d: 0 for d in modules}
    for directory, dirs, names in os.walk(root, onerror=fail):
        folder = Path(directory)
        for name in list(dirs):
            path = folder / name
            if path.is_symlink():
                raise ValueError(f"无法验证符号链接范围 {path}")
            if name in {".git", ".codegraph", "target", "build", "node_modules"} and not any(
                    path.is_relative_to(d) or d.is_relative_to(path) for d in selected):
                dirs.remove(name)
                excluded.append(path.relative_to(root).as_posix() + "/")
        for name in names:
            path = folder / name
            if path.is_symlink():
                raise ValueError(f"无法验证符号链接范围 {path}")
            rel = path.relative_to(root).as_posix()
            if rel in manifests:
                continue
            if path.suffix == ".cj":
                parents = [d for d in selected if path.is_relative_to(d)]
                if len(parents) > 1:
                    raise ValueError(f"源码范围重叠 {rel}")
                if parents:
                    selected[parents[0]] += 1
                    files[rel] = digest(path.read_bytes())
                    continue
            if mode == "strict" and (path.suffix.lower() in {
                    ".cj", ".rs", ".py", ".ts", ".tsx", ".ets", ".js", ".cpp", ".cc",
                    ".c", ".h", ".hpp", ".m", ".mm", ".cs", ".java", ".go", ".swift"}
                    or name in {"cjpm.toml", "Cargo.toml", "package.json", "pyproject.toml", "CMakeLists.txt"}):
                raise ValueError(f"发现未纳入的源码或混合工程 {rel}，确认仅对照仓颉时可用 --scope cjpm")
            excluded.append(rel)
    for folder, count in selected.items():
        if not count:
            raise ValueError(f"源码目录没有可核对的 .cj 文件 {folder}")
    project = {"mode": mode, "modules": modules}
    return files, manifests, project, sorted(excluded)


def index(snapshot, root, scope):
    graph, summary = snapshot["graph"], snapshot["summary"]
    info = graph["analysis"]
    files, manifests, project, _ = scope
    if (snapshot["language"] != "cangjie" or graph.get("truncated") or info["complete"] is not True
            or info["failedFiles"] or info.get("skippedFiles") or info.get("reasons")):
        raise ValueError(f"分析不完整，请修复源码或项目清单 {str(info.get('failedFiles'))[:300]}")
    nodes, edges = graph["nodes"], graph["edges"]
    by_id = {node["id"]: node for node in nodes}
    if (len(by_id) != len(nodes) or len(nodes) != summary["nodeCount"] or len(edges) != summary["edgeCount"]
            or any(not n for n in by_id)):
        raise ValueError("图节点重复或数量不匹配")
    owners, modules, paths = {}, {}, set()
    for node in nodes:
        if node["kind"] == "package":
            props = node["properties"]
            modules[node["id"]] = props["moduleDir"]
        if node["kind"] == "sourceFile":
            paths.add(node["properties"]["path"])
    expected = {f"{m}/cjpm.toml" if m else "cjpm.toml" for m in modules.values()} | {"cjpm.toml"}
    if (expected != manifests.keys() or paths != files.keys() or len(paths) != summary["sourceFileCount"]
            or any(sorted(info[k]) != sorted(paths) for k in ("discoveredFiles", "analyzedFiles"))):
        raise ValueError("图与源码或成员范围不一致，请检查 src-dir、成员清单和未纳入文件")
    for edge in edges:
        src, dst = edge["sourceId"], edge["targetId"]
        if src not in by_id or dst not in by_id:
            raise ValueError(f"图端点缺失 {src} → {dst}")
        if edge["kind"] == "ownsSource":
            path = by_id[dst]["properties"]["path"]
            if path in owners or src not in modules:
                raise ValueError(f"文件所属项目不唯一 {path}")
            owner = by_id[src]["properties"]
            if not (root / path).is_relative_to(root / modules[src] / owner["srcDir"]):
                raise ValueError(f"文件超出模块源码目录 {path}")
            owners[path] = modules[src]
    if owners.keys() != paths:
        raise ValueError("存在未确认所属模块的文件")
    records, ids, groups = {}, {}, defaultdict(list)
    for n in nodes:
        if n["kind"] == "symbol":
            p = n["properties"]
            file = p["sourcePath"]
            module = owners[file]
            # 省略 package 的入口文件按模块内目录隔离，不能据此推断跨文件绑定。
            package = p.get("package") or "<implicit:" + str((root/file).parent.relative_to(root)) + ">"
            pkg = f"{module}/{package}" if module else package
            name = pkg + "::" + p["name"]
            group = name + (" " + p["condition"] if p.get("condition") else "")
            groups[group].append((n["id"], pkg, name, p))
    sources = {}
    for group, items in groups.items():
        for symbol, pkg, name, p in items:
            file, start, end = p["sourcePath"], p["lineStart"], p["lineEnd"]
            if file not in sources:
                sources[file] = (root / file).read_bytes().splitlines()
            if not 1 <= start <= end <= len(sources[file]):
                raise ValueError(f"无效源码范围 {file} {start}-{end}")
            sig = p.get("signature")
            kind = p["symbolKind"]
            key = group if len(items) == 1 else f"{group} [{kind} {sig}]"
            if key in records or (len(items) > 1 and not sig):
                raise ValueError(f"无法区分重复声明，请核对签名和平台条件 {group}")
            ids[symbol] = key
            records[key] = dict(package=pkg, file=file, line=start, name=name, group=group,
                                kind=kind, signature=sig, public=p.get("visibility") == "public",
                                bases=p.get("declaredBases", []), condition=p.get("condition"),
                                unresolved=len(p.get("unresolvedCalls", [])),
                                body=digest(b"\n".join(sources[file][start-1:end])), calls=[])
    calls = 0
    for edge in edges:
        if edge["kind"] == "calls":
            src, dst = edge["sourceId"], edge["targetId"]
            if src not in ids or dst not in ids:
                raise ValueError(f"调用端点未绑定到声明 {src} → {dst}")
            records[ids[src]]["calls"].append(ids[dst])
            calls += 1
    if len(records) != summary["symbolCount"] or calls != summary["callEdgeCount"] or inventory(root, project["mode"]) != scope:
        raise ValueError("数量不一致或分析期间源码变化，请重新生成快照")
    for record in records.values():
        record["calls"].sort()
    return records


def align(base, branch):
    """组内先精确匹配。仅一旧一新时允许签名变更，其他情况保留新增和删除。"""
    def groups(records):
        result = defaultdict(dict)
        for key, item in records.items():
            result[(item["group"], item["kind"])][item["signature"]] = key
        return result
    old, current = groups(base), groups(branch)
    rename, uncertain = {}, []
    for group, new in current.items():
        before = old.get(group, {})
        for sig in new.keys() & before.keys():
            rename[new[sig]] = before[sig]
        gone, added = before.keys() - new.keys(), new.keys() - before.keys()
        if len(gone) == len(added) == 1:
            rename[new[next(iter(added))]] = before[next(iter(gone))]
        elif gone and added:
            uncertain.append(group[0])
        for sig in added:
            key = new[sig]
            if key not in rename and (key in base or (gone and added)):
                rename[key] = f"{group[0]} [{group[1]} {sig}]"
    result = {}
    for key, v in branch.items():
        target = rename.get(key, key)
        if target in result:
            raise ValueError(f"重载映射不唯一 {target}")
        v["calls"] = sorted(rename.get(k, k) for k in v["calls"])
        result[target] = v
    return result, sorted(uncertain)


def overlay(base, branch):
    return {k: branch.get(k) for k in sorted(base.keys() | branch.keys())
            if base.get(k) != branch.get(k)}


def apply(base, branch, expected):
    if branch.get("format") != "cj-delta.4" or branch["base"] != expected:
        raise ValueError("差量与基线版本或摘要不一致，请使用生成差量时的基线")
    result = {k: v for k, v in (base | branch["delta"]).items() if v is not None}
    for key, line in branch.get("lines", {}).items():
        result[key] = dict(result[key], line=line)
    validate(result)
    return result


def reach(edges):
    adjacency = defaultdict(set)
    for source, target in edges:
        adjacency[source].add(target)
    result = set()
    for source in list(adjacency):
        remaining = list(adjacency[source])
        while remaining:
            target = remaining.pop()
            if (source, target) in result:
                continue
            result.add((source, target))
            remaining.extend(adjacency.get(target, ()))
    return result


def relations(records):
    calls = {(key, dst) for key, item in records.items() for dst in item["calls"]}
    direct = {(records[a]["package"], records[b]["package"]) for a, b in calls
              if records[a]["package"] != records[b]["package"]}
    paths = reach(direct)
    cycles = {tuple(sorted(t for s, t in paths if s == src and (t, src) in paths))
              for src, dst in paths if src == dst}
    return dict(calls=calls, direct=direct, indirect={(s, t) for s, t in paths-direct if s != t},
                cycles=cycles)


def api(records):
    return {key: (v["kind"], v["signature"], v["bases"]) for key, v in records.items() if v["public"]}


def diff(base, other):
    before, after = relations(base), relations(other)
    changed = {k for k in overlay(base, other)
               if any((base.get(k) or {}).get(field) != (other.get(k) or {}).get(field)
                      for field in ("body", "calls", "signature", "public", "bases", "file"))}
    old_api = api(base)
    interfaces = overlay(old_api, api(other))
    branches = defaultdict(set)
    for key, v in (base | other).items():
        if v["condition"]:
            branches[v["name"]].add(key)
    # 平台分支允许不同实现。仅报告不同步的事实，交由维护者核对意图。
    platforms = [{"symbol": name, "changed": sorted(keys & changed),
                  "unchanged": sorted(keys - changed), "missing": sorted(keys-other.keys())}
                 for name, keys in sorted(branches.items()) if keys & changed]
    tests = set()
    # 从变更点反查测试，避免展开全库符号对的传递闭包。
    for revision, records, edges in [("base", base, before), ("branch", other, after)]:
        upstream = defaultdict(set)
        for caller, callee in edges["calls"]:
            upstream[callee].add(caller)
        for dst in changed & records.keys():
            seen, pending = set(), list(upstream[dst])
            while pending:
                src = pending.pop()
                if src in seen:
                    continue
                seen.add(src)
                pending.extend(upstream.get(src, ()))
                if records[src]["name"].split("::")[-1].lower().startswith("test"):
                    tests.add((src, dst, revision, records[src]["file"], records[src]["line"]))
    return dict(staticOnly=True, scope="resolved calls; indirect excludes direct pairs",
                **{k: dict(added=sorted(after[k]-v), removed=sorted(v-after[k])) for k, v in before.items()},
                publicChanges={k: [old_api.get(k), v] for k, v in interfaces.items()},
                platforms=platforms, missingBindings={k: v["unresolved"] for k, v in other.items() if v["unresolved"]},
                suggestedTests=[dict(test=t, reaches=d, revision=r, file=f, line=n) for t, d, r, f, n in sorted(tests)],
                testsRun=False)


def cross(base, left, right):
    alerts = []
    original, a, b = api(base), api(left), api(right)
    for name in sorted(overlay(original, a).keys() & overlay(original, b).keys()):
        if a.get(name) != b.get(name):
            alerts.append(dict(api=name, reason="divergent public API", base=original.get(name),
                               left=a.get(name), right=b.get(name), staticOnly=True))
    for side, provider, consumer in (("left", left, right), ("right", right, left)):
        provided, expected = api(provider), api(consumer)
        changes = overlay(api(base), provided)
        for key, record in consumer.items():
            if record["body"] == base.get(key, {}).get("body"):
                continue
            for target in sorted(set(record["calls"]) & changes.keys()):
                if expected.get(target) == provided.get(target):
                    continue
                alerts.append(dict(provider=side, api=target, user=key, file=record["file"],
                                   line=record["line"], expected=expected.get(target),
                                   proposed=provided.get(target), reason="changed caller still uses different API"))
    return alerts
