"""同一组日常查询，每题独立缓存。加 --tokens 时需已有 tiktoken 及 o200k_base 数据。"""
import argparse
import json
import os
from pathlib import Path
from statistics import median
import subprocess
import tempfile
from time import perf_counter

ROOT = Path(__file__).resolve().parents[1]


def measure(binary, daily, encoding):
    def size(body):
        return dict(bytes=len(body.encode()), tokens=len(encoding.encode_ordinary(body)) if encoding else None)

    def rpc(method, **params):
        nonlocal counter
        counter += 1
        message = dict(id=counter, jsonrpc="2.0", method=method, params=params)
        print(json.dumps(message), file=proc.stdin, flush=True)
        result = json.loads(proc.stdout.readline())["result"]
        assert not result.get("isError"), str(result)[:250]
        return result

    names = ["caller", "methodOnly", "saveFile", "runSave", "target", "methodOnly", "saveFile"]
    for index, name in enumerate(names):
        fixture = "platform-save" if "save" in name.lower() else "editor-analysis-regression"
        tool, mode = ("change_review", "impact") if index >= 5 else ("symbol", "callees")
        args = dict(root=str(ROOT / "fixtures/cangjie" / fixture), language="cangjie",
                    symbol=name, mode=mode, compact=True)
        with tempfile.TemporaryDirectory() as home:
            env = dict(os.environ, HOME=home, CODELATTICE_MCP_DAILY=str(int(daily)),
                       CODELATTICE_MCP_TOOLSET="ai", CODELATTICE_CACHE_DIR=home + "/cache")
            env.pop("CODELATTICE_CACHE", None)
            with subprocess.Popen([binary, "mcp"], env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                  stderr=subprocess.DEVNULL, text=True) as proc:
                counter = 0
                tools = rpc("tools/list")["tools"]
                if not index:
                    print(json.dumps(dict(tools=len(tools), **size(json.dumps(
                        tools, separators=(",", ":"), ensure_ascii=False)))))
                samples = []
                for _ in range(7):
                    start = perf_counter()
                    result = rpc("tools/call", name="codelattice_" + tool, arguments=args)
                    samples.append(1000 * (perf_counter() - start))
                    body = result["content"][0]["text"]
                value = json.loads(body)
                print(json.dumps(dict(symbol=name, mode=mode, **size(body),
                                      coldMs=round(samples[0], 2), warmMs=round(median(samples[1:]), 2),
                                      evidence=value.get("coverage", {}).get("status"), risk=value.get("risk"))))
                proc.stdin.close()


def isolated_pair(binary):
    """两个常驻进程同时分析同源副本，只能看到各自额外加入的符号。"""
    from concurrent.futures import ThreadPoolExecutor
    from contextlib import ExitStack
    import runpy
    import shutil
    harness = runpy.run_path(str(ROOT / "scripts/codelattice-mcp-memory-smoke.py"))
    with tempfile.TemporaryDirectory() as tmp, ExitStack() as stack:
        sessions = []
        for side in ("leftOnly", "rightOnly"):
            root = shutil.copytree(ROOT / "fixtures/cangjie/portable-smoke", Path(tmp) / side)
            for start in range(0, 3000, 300):
                (root / f"src/gen{start}.cj").write_text("".join(
                    f"func demo{i}(): Int64 {{ return {i} }}\n" for i in range(start, start + 300)))
            (root / "src/side.cj").write_text(f"func {side}(): Unit {{}}\n")
            home = Path(tmp) / (side + "-home")
            home.mkdir()
            call, sample, _ = stack.enter_context(harness["session"](binary, home))
            sessions.append((call, sample, side, dict(root=str(root), language="cangjie")))

        def verify(session):
            call, _, name, args = session
            harness["job"](call, args)
            for query in ("leftOnly", "rightOnly"):
                answer = call("symbol_search", query=query, **args)
                assert answer["cacheLayer"] == "memory"
                assert [item["name"] for item in answer["matches"]] == ([name] if query == name else [])

        with ThreadPoolExecutor(2) as pool:
            list(pool.map(verify, sessions))
        for _, sample, side, _ in sessions:
            sample(side)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", nargs="?", type=Path, default=ROOT / "target/dev-queries/codelattice")
    parser.add_argument("--daily", action="store_true")
    parser.add_argument("--tokens", action="store_true")
    parser.add_argument("--pair", action="store_true")
    options = parser.parse_args()
    if options.pair:
        isolated_pair(options.binary.resolve(strict=True))
        raise SystemExit
    codec = None
    if options.tokens:
        import tiktoken
        codec = tiktoken.get_encoding("o200k_base")
    measure(options.binary.resolve(strict=True), options.daily, codec)
