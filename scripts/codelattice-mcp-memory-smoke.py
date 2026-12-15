"""隔离 MCP 内存回归。传入带 tree-sitter-cangjie 的本地二进制，旧版对照加 --baseline。"""
import argparse
from contextlib import contextmanager
import json
import os
from pathlib import Path
import select
import shutil
import subprocess
import tempfile
import time


@contextmanager
def session(binary, home):
    env = dict(os.environ, HOME=str(home), CODELATTICE_CACHE_DIR=str(home / "cache"),
               CODELATTICE_MCP_TOOLSET="full", CODELATTICE_MCP_IDLE_SECONDS="4")
    env.pop("CODELATTICE_CACHE", None)
    with subprocess.Popen([binary, "mcp"], env=env, stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True) as proc:
        def call(tool, **arguments):
            params = dict(name="codelattice_" + tool, arguments=arguments)
            message = dict(jsonrpc="2.0", id=1, method="tools/call", params=params)
            print(json.dumps(message), file=proc.stdin, flush=True)
            assert select.select([proc.stdout], [], [], 120)[0], tool
            result = json.loads(proc.stdout.readline())["result"]
            value = json.loads(result["content"][0]["text"])
            assert not result.get("isError"), str(value)[:500]
            return value

        def sample(label):
            if shutil.which("vmmap"):
                output = subprocess.check_output(["vmmap", "-summary", str(proc.pid)], text=True)
                for line in output.splitlines():
                    if "footprint" in line or "DefaultMallocZone" in line:
                        print(label, line.strip(), flush=True)

        def status(label):
            stats = call("cache_status")["memory"]
            stats.pop("entries")
            print(label, stats, flush=True)
            sample(label)
            return stats

        try:
            yield call, sample, status
        finally:
            proc.stdin.close()
            try:
                proc.wait(timeout=30)
            except subprocess.TimeoutExpired:
                proc.kill()
                raise
            assert proc.returncode == 0


def job(call, root):
    result = call("project", mode="job", wait=True, timeoutMs=30000, **root)
    for _ in range(90):
        if result["status"] not in ("queued", "running"):
            break
        time.sleep(1)
        result = call("project", mode="job_status", jobId=result["jobId"])
    assert result["status"] == "succeeded", str(result)[:400]
    return result["jobId"]


def search(call, root, name, layer):
    result = call("symbol_search", query=name, **root)
    assert any(m["name"] == name for m in result["matches"]), name
    assert result["cacheLayer"] == layer, result["cacheLayer"]
    print(name, layer, result["matchCount"], flush=True)


def run(binary, home, baseline):
    fixture = Path(__file__).resolve().parents[1] / "fixtures/cangjie/portable-smoke"
    roots = [dict(root=str(shutil.copytree(fixture, home / str(i))), language="cangjie")
             for i in range(20)]
    for mode in ("fresh", "disk", "warm"):
        with session(binary, home) as (call, sample, status):
            for i, root in enumerate(roots):
                if mode == "warm":
                    job(call, root)
                    continue
                result = call("project_overview", **root)
                assert result["symbolCount"] > 0
                assert result["cacheLayer"] == ("persistent" if mode == "disk" else "none")
                if mode == "fresh" and i == 0:
                    for _ in range(30):
                        hit = call("project_overview", **root)
                        assert hit["symbolCount"] == result["symbolCount"]
                        assert hit["cacheLayer"] == "memory"
                    assert status("same")["totalHits"] == 30
            stats = status(mode)
            if not baseline or mode == "fresh":
                assert (stats["entryCount"], stats["totalEvictions"]) == (16, 4)
            search(call, roots[-1], "App", "memory")

    with session(binary, home) as (call, sample, status):
        ids = []
        for i in range(1, 51):
            ids.append(job(call, roots[-1]))
            if i in (1, 32, 50):
                call("cache_clear", layer="memory")
                sample(f"jobs{i}")
        assert len(set(ids)) == 50
        for mode in ("job_status", "job_detail"):
            if not baseline:
                assert call("project", mode=mode, jobId=ids[-33])["error"] == "job_not_found"
            for key in (ids[-32], ids[-1]):
                response = call("project", mode=mode, jobId=key)
                assert response["status"] == "succeeded"
                if mode == "job_detail":
                    assert response["items"]

    big = shutil.copytree(fixture, home / "big")
    for i in range(0, 36000, 300):
        (big / f"src/gen{i}.cj").write_text("".join(
            f"func demo{k}(): Int64 {{ return {k} }}\n" for k in range(i, i + 300)))
    root = dict(root=str(big), language="cangjie")
    with session(binary, home) as (call, sample, status):
        call("project_overview", **roots[0])
        job(call, root)
        stats = status("big")
        if not baseline:
            assert stats["processEstimatedBytes"] > stats["budgetBytes"]
            assert (stats["entryCount"], stats["totalEvictions"]) == (1, 1)
        for _ in range(2):
            search(call, root, "demo35999", "memory")
        status("hit")
        time.sleep(6)
        sample("idle-before-request")
        if not baseline:
            assert status("idle")["entryCount"] == 0
        search(call, root, "demo35999", "memory" if baseline else "persistent")
        status("resumed")
    with session(binary, home) as (call, sample, status):
        search(call, root, "demo35999", "persistent")
        status("restart")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--baseline", action="store_true")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as directory:
        run(args.binary.resolve(strict=True), Path(directory), args.baseline)
