"""CodeLattice 开发版试用。所有进程使用独立临时 HOME 与缓存。"""
import argparse
import json
import os
from pathlib import Path
import subprocess as sp
import sys
import tempfile
import time

sys.dont_write_bytecode = True
import dev_review as review

ROOT = Path(__file__).resolve().parents[1]
BIN = ROOT / "target/dev-queries/codelattice"
DEMO = ROOT / "fixtures/dev-queries"


def command(*args):
    return json.loads(sp.check_output(args, text=True))


def emit(value):
    print(json.dumps(value, ensure_ascii=False, indent=2))


def ask(options):
    args = dict(mode="call_chains" if options.chains else "callees", name=options.name,
                root=str(options.root.resolve()), language="cangjie", compact=True)
    if options.page is not None:
        args.update(page=options.page, pageSize=5)
    if options.chains:
        args.update(maxDepth=options.depth, direction=options.direction)
    with sp.Popen([BIN, "mcp"], text=True, stdin=sp.PIPE, stdout=sp.PIPE) as child:
        sequence = 0

        def call(tool, arguments):
            nonlocal sequence
            sequence += 1
            message = dict(jsonrpc="2.0", id=sequence, method="tools/call",
                           params=dict(name="codelattice_" + tool, arguments=arguments))
            print(json.dumps(message), file=child.stdin, flush=True)
            reply = json.loads(child.stdout.readline())
            if "error" in reply:
                raise ValueError(reply["error"].get("message"))
            result = reply["result"]
            body = json.loads(result["content"][0]["text"])
            if result.get("isError"):
                raise ValueError(str(body)[:400])
            return body

        def deferred(body):
            return any(site.get("kind") == "large_project_deferred" for site in body.get("missingEvidence", []))

        body = call("symbol", args)
        if deferred(body) or (body.get("jobId") and body.get("status") == "analyzing"):
            print("正在同一隔离会话中预热，完成后自动续查。", file=sys.stderr)
            job = body if body.get("jobId") else call("project", dict(
                root=args["root"], language="cangjie", mode="job", wait=True, timeoutMs=2000))
            deadline = time.monotonic() + 90
            while job.get("status") in {"analyzing", "queued", "running"} and time.monotonic() < deadline:
                time.sleep(.5)
                job = call("project", dict(mode="job_status", jobId=job["jobId"]))
            if job.get("status") != "succeeded":
                raise ValueError(f"预热未完成 {job.get('status')}，请检查项目或用独立 MCP 会话跟踪任务")
            body = call("symbol", args)
            if deferred(body) or body.get("status") == "analyzing":
                raise ValueError("预热后快照仍不可用，请确认源码未变或缩小项目范围")
        child.stdin.close()
        emit(body)


def main():
    parser = argparse.ArgumentParser(description=__doc__,
        epilog="例：ask runSave --chains  |  abi measure  |  snapshot ROOT base.json  |  "
               "snapshot COPY left.json --base base.json  |  compare base.json left.json [right.json]")
    sub = parser.add_subparsers(required=True, dest="action")
    sub.add_parser("mcp", help="启动隔离的 stdio MCP 服务")
    symbol = sub.add_parser("ask", help="按名字或精确 ID 定位仓颉调用，--chains 展开路径")
    symbol.add_argument("name", nargs="?", default="runSave")
    symbol.add_argument("root", type=Path, nargs="?", default=ROOT / "fixtures/cangjie/platform-save")
    symbol.add_argument("--page", type=int, help="重载候选页，从 0 开始，每页 5 条")
    symbol.add_argument("--chains", action="store_true", help="查询静态调用链")
    symbol.add_argument("--direction", choices=["upstream","downstream","both"], default="both")
    symbol.add_argument("--depth", type=int, choices=range(7), default=4)
    abi = sub.add_parser("abi", help="按绑定清单核对跨语言声明和定义")
    abi.add_argument("name", nargs="?", default="measure")
    abi.add_argument("manifest", type=Path, nargs="?", default=DEMO / "bindings.json")
    snap = sub.add_parser("snapshot", help="完整 CJPM 快照，--base 生成差量，需 Python 3.11+")
    snap.add_argument("root", type=Path)
    snap.add_argument("output", type=Path)
    snap.add_argument("--base", type=Path)
    snap.add_argument("--scope", choices=["strict","cjpm"], default="strict",
                      help="默认严格；cjpm 只比对活动包 src-dir 内 .cj 并披露排除项")
    compare = sub.add_parser("compare", help="对照基线与一个或两个差量")
    compare.add_argument("base", type=Path)
    compare.add_argument("left", type=Path)
    compare.add_argument("right", type=Path, nargs="?")
    args = parser.parse_args()
    if args.action == "mcp":
        return sp.call([BIN, "mcp"])
    if args.action == "ask":
        return ask(args)
    if args.action == "abi":
        emit(command(BIN.with_name("dev_bindings"), args.manifest, args.name))
        return
    if args.action == "snapshot":
        root = args.root.resolve()
        scope = review.inventory(root, args.scope)
        if args.base:
            digest, base, _, _ = review.read_index(args.base, scope)
        index = review.index(command(BIN, "analyze", "--language", "cangjie", "--root", root), root, scope)
        data = dict(format="cj-review.4", project=scope[2], records=index)
        if args.base:
            index, uncertain = review.align(base, index)
            changes = review.overlay(base, index)
            # 仅挪行保留新定位，避免将后续每个声明计作结构变化。
            lines = {k: v["line"] for k, v in changes.items()
                     if v and k in base and dict(base[k], line=v["line"]) == v}
            for key in lines:
                del changes[key]
            data = dict(format="cj-delta.4", base=digest, delta=changes, lines=lines, ambiguousGroups=uncertain)
        data.update(project=scope[2], excluded=scope[3])
        if not args.base:
            data["sourceFiles"] = sorted(scope[0])
        if args.scope == "strict" and (root / ".git").exists():
            report = command(BIN, "detect-changes", "--root", root, "--language", "cangjie",
                             "--scope", "all", "--compact")
            data["native"] = report.get("summary", report.get("error"))
        with args.output.open("x") as out:
            json.dump(data, out, sort_keys=True, ensure_ascii=False, separators=(",", ":"))
        emit(dict(scope=args.scope, excluded=scope[3], sourceDirs=sorted(scope[2]["modules"]), symbols=len(index), records=len(data.get("delta", index)),
                  bytes=args.output.stat().st_size, native=data.get("native")))
        return
    digest, base, project, excluded = review.read_index(args.base)
    def compare(path):
        data = json.loads(path.read_bytes())
        if data.get("project") != project:
            raise ValueError("差量项目或范围不一致")
        records = review.apply(base, data, digest)
        return records, dict(review.diff(base, records), excluded=data["excluded"], ambiguousGroups=data["ambiguousGroups"])
    left, report = compare(args.left)
    result = dict(left=report, scope=project["mode"], sourceDirs=sorted(project["modules"]), baseExcluded=excluded)
    if args.right:
        right, report = compare(args.right)
        result.update(right=report, possibleConflicts=review.cross(base, left, right))
    emit(result)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="cl-trial-") as home:
        os.environ.update(HOME=home, CODELATTICE_CACHE_DIR=home + "/cache",
                          CODELATTICE_MCP_TOOLSET="ai", CODELATTICE_MCP_DAILY="1")
        os.environ.pop("CODELATTICE_CACHE", None)
        try:
            sys.exit(main())
        except FileExistsError as error:
            sys.exit(f"输出文件已存在，请换用新文件名 {error.filename}")
        except (ValueError, KeyError, OSError, TypeError, AttributeError, ImportError, sp.CalledProcessError) as error:
            sys.exit(f"开发查询失败 — {error}。请核对输入并用当前开发版重建快照，命令见 --help。")
