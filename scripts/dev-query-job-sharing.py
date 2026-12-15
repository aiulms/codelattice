"""两个独立开发 MCP 的自动任务。仅在临时目录模拟写者中断、改源与超时。"""
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
import fcntl
import json
import os
from pathlib import Path
import runpy
import subprocess
import tempfile
import time

helpers = runpy.run_path(str(Path(__file__).with_name("dev-query-processes.py")))
binary = os.environ.get("CODELATTICE_MCP_BIN", helpers["BIN"])


def project(home, size, tag="alpha"):
    root = helpers["project"](home, tag, 120)
    for i in range(6, size):
        (root / f"src/f{i}.cj").write_text(f"package demo\nfunc extraf{i}(): Unit {{}}\n")
    return root


def ms(start):
    return round(1000 * (time.monotonic() - start), 1)


class Client:
    def __init__(self, stack, home, root, i, **options):
        self.root = root
        env = dict(os.environ, HOME=str(home), CODELATTICE_CACHE_DIR=str(home / "cache"),
                   CODELATTICE_CJ_REUSE_TRACE="1", CODELATTICE_MCP_DAILY="1", RAYON_NUM_THREADS="1")
        for key in ("MCP_TOOLSET", "CACHE", "CJ_COORDINATE", "ROOT", "MCP_TEST_JOB_DELAY_MS"):
            env.pop("CODELATTICE_" + key, None)
        env.update(options)
        self.log = home / f"client{i}.log"
        self.proc = stack.enter_context(subprocess.Popen(
            [binary, "mcp"], env=env, text=True, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=stack.enter_context(self.log.open("w"))))
        self.rpc("initialize", dict(protocolVersion="2024-11-05", capabilities={},
                                    clientInfo=dict(name="jobs", version="1")))
        print('{"jsonrpc":"2.0","method":"notifications/initialized","params":{}}',
              file=self.proc.stdin, flush=True)
        assert len(self.rpc("tools/list", {})["tools"]) == 6

    def rpc(self, method, params):
        print(json.dumps(dict(jsonrpc="2.0", id=1, method=method, params=params)),
              file=self.proc.stdin, flush=True)
        return json.loads(self.proc.stdout.readline())["result"]

    def call(self, mode="callees", **kw):
        args = dict(root=str(self.root), language="cangjie", compact=True, mode=mode, **kw)
        if mode == "callees":
            args["name"] = "entry"
        response = self.rpc("tools/call", dict(name="codelattice_symbol", arguments=args))
        return json.loads(response["content"][0]["text"])

    def start(self):
        self.t = time.monotonic()
        r = self.call()
        self.first = ms(self.t)
        assert r["status"] == "analyzing" and r["resumeCall"], str(r)[:300]
        self.job = r["jobId"]
        self.resume = r["resumeCall"]

    def wait(self, stage=None):
        start = time.monotonic()
        while ms(start) < 20000:
            r = self.call("job_status", jobId=self.job)
            if stage and (r.get("progress") or {}).get("stage") == stage:
                return r
            if r["status"] not in ("running", "queued", "analyzing"):
                assert not stage, str(r)[:400]
                return r
            time.sleep(.02)
        raise TimeoutError(self.job)

    def check(self, tag):
        r = self.call()
        assert [c["name"] for c in r["callees"]] == [tag], str(r)[:300]

    def finish(self, tag="alpha"):
        r = self.wait()
        assert r["status"] == "succeeded" and r["summary"]["facadeCacheReady"], str(r)[:450]
        summary = r["summary"]
        shared = summary["snapshotSource"] == "persistent"
        detail = self.call("job_detail", jobId=self.job)
        for item in (r, detail):
            assert item["analysisSemantics"]["staticAnalysisExecuted"] == (not shared), str(item)[:400]
            assert item["summary"]["snapshotSource"] == summary["snapshotSource"]
        assert r["progress"]["cacheHits"] == int(shared)
        assert detail["items"][0]["executorMode"] == ("persistent-restore" if shared else "project-once")
        parsed = summary["analysisTrace"]["stages"]["fileReuse"]["parsedFiles"]
        if shared:
            assert parsed == 0
        resume = self.resume
        answer = self.rpc("tools/call", dict(name=resume["tool"], arguments=resume["arguments"]))
        assert [c["name"] for c in json.loads(answer["content"][0]["text"])["callees"]] == [tag]
        return self.first, ms(self.t), parsed, summary["snapshotSource"]

    def query(self, size):
        if size == 10:
            t = time.monotonic()
            self.check(self.root.name)
            return ms(t)
        self.start()
        return self.finish(self.root.name)


def pair(size, different=False, **options):
    with tempfile.TemporaryDirectory() as tmp, ExitStack() as stack, ThreadPoolExecutor(2) as pool:
        home = Path(tmp).resolve()
        root = project(home, size)
        other = project(home, size, "bravo") if different else root
        clients = [Client(stack, home, p, i, **options) for i, p in enumerate((root, other))]
        results = list(pool.map(lambda c: c.query(size), clients))
        builds = sum(c.log.read_text().count("cj-reuse ") for c in clients)
        print(size, different, options, results, builds,
              [helpers["sample"](c.proc.pid) for c in clients] if size == 502 else [], flush=True)
        assert builds == (2 if different or options else 1)
        if size > 10 and builds == 1:
            assert sorted(r[2] for r in results) == [0, size]
            assert sorted(r[3] for r in results) == ["local_analysis", "persistent"]
            explicit = clients[0].call("job", wait=True)
            assert explicit["summary"]["executor_mode"] == "project-once"


def held(action):
    with tempfile.TemporaryDirectory() as tmp, ExitStack() as stack:
        home = Path(tmp).resolve()
        root = project(home, 11)
        Client(stack, home, root, 0).query(11)
        slot = next((home / "cache").glob("cl-cache-*.json"))
        old = slot.read_bytes()
        slot.unlink()
        with slot.with_suffix(".lock").open("a") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            c = Client(stack, home, root, 1, CODELATTICE_MCP_MAX_ANALYSIS_JOBS="1")
            c.start()
            assert c.first < 2000
            assert not c.wait("checking_shared_snapshot")["analysisSemantics"]["staticAnalysisExecuted"]
            if action == "cancel":
                assert c.call()["jobId"] == c.job
                pending = c.job
                c.root = project(home, 11, "bravo")
                c.start()
                queued = c.job
                assert c.call("job_status", jobId=queued)["status"] == "queued"
                c.job = pending
                assert c.call("job_cancel", jobId=c.job)["cancelled"]
                assert c.wait()["status"] == "cancelled"
                assert c.call("job_detail", jobId=c.job)["status"] == "cancelled"
                assert not slot.exists()
                elapsed = ms(c.t)
                c.job = queued
                print(action, elapsed, "queued", c.finish("bravo"))
                return
            if action == "timeout":
                result = c.finish()
                assert 4900 < result[1] < 12000 and result[3] == "local_analysis"
                print(action, result)
                return
            if action == "drift":
                change(root)
            if action == "manifest":
                (root / "src").rename(root / ".sources")
                manifest = root / "cjpm.toml"
                manifest.write_text(manifest.read_text() + 'src-dir=".sources"\n')
            slot.write_bytes(b"{" if action == "corrupt" else old)
        result = c.finish("delta" if action == "drift" else "alpha")
        assert result[3] == "local_analysis"
        print(action, result)


def change(root):
    file = root / "src/f0.cj"
    st = file.stat()
    file.write_text(file.read_text().replace("alpha", "delta"))
    os.utime(file, ns=(st.st_atime_ns, st.st_mtime_ns))


def interrupted(action):
    with tempfile.TemporaryDirectory() as tmp, ExitStack() as stack:
        home = Path(tmp).resolve()
        root = project(home, 502)
        a, b = [Client(stack, home, root, i) for i in range(2)]
        a.start()
        while not any((home / "cache/cj-files").glob("*/*.json")):
            assert ms(a.t) < 7000
            time.sleep(.005)
        b.start()
        b.wait("checking_shared_snapshot")
        if action == "exit":
            # 仅终止本次临时创建的测试写者。
            a.proc.terminate()
            a.proc.wait(timeout=5)
        else:
            change(root)
            r = a.wait()
            assert r["status"] == "failed" and not r["summary"]["facadeCacheReady"], str(r)[:400]
        result = b.finish("alpha" if action == "exit" else "delta")
        assert result[3] == "local_analysis"
        print(action, result)


if __name__ == "__main__":
    for n in (10, 11, 502):
        pair(n)
    pair(11, different=True)
    pair(11, CODELATTICE_CACHE="off")
    pair(502, CODELATTICE_CJ_COORDINATE="off")
    for case in ("cancel", "corrupt", "drift", "manifest", "timeout"):
        held(case)
    for case in ("exit", "edit"):
        interrupted(case)
