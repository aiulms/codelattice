#!/usr/bin/env python3
"""CodeLattice Web Observatory 本地服务自动化测试（仅 Python 标准库）。

启动独立的 `codelattice-ui-server.py` 子进程（127.0.0.1 随机空闲端口 + 临时快照目录），
覆盖冻结 API 契约、安全校验、真实 analyze / detect-changes、并发 409 与取消清理、启动器脚本。
"""

import http.client
import importlib.util
import json
import os
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import unittest
import urllib.parse
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
SERVER_PY = REPO_ROOT / "scripts" / "codelattice-ui-server.py"
LAUNCHER_SH = REPO_ROOT / "scripts" / "codelattice-ui.sh"
SCHEDULER_ROOT = REPO_ROOT / "crates" / "analysis-scheduler"
PROJECT_MODEL_ROOT = REPO_ROOT / "crates" / "project-model"
CJGUI_ROOT = Path("/Users/jiangxuanyang/Desktop/cangjie/runtime/cjgui")
URL_RE = re.compile(r"http://127\.0\.0\.1:(\d+)")
SAFE_ID_RE = re.compile(r"^[a-zA-Z0-9._-]+$")


def raw_http(port, method, raw_path, body_obj=None, timeout=120):
    """直接发送未经客户端规范化的原始路径（用于精确验证路径穿越拒绝）。"""
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=timeout)
    body_bytes = None
    headers = {}
    if body_obj is not None:
        body_bytes = json.dumps(body_obj).encode("utf-8")
        headers["Content-Type"] = "application/json"
    try:
        conn.request(method, raw_path, body=body_bytes, headers=headers)
        resp = conn.getresponse()
        raw = resp.read()
        hdrs = {k.lower(): v for k, v in resp.getheaders()}
        content_type = hdrs.get("content-type", "")
        if "application/json" in content_type:
            parsed = json.loads(raw.decode("utf-8")) if raw else None
        else:
            parsed = raw.decode("utf-8", errors="replace")
        return resp.status, hdrs, parsed
    finally:
        conn.close()


class ProcHandle:
    """子进程包装：后台持续排空 stdout/stderr，防止管道写满阻塞服务。"""

    def __init__(self, cmd, env=None):
        self.proc = subprocess.Popen(
            cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            stdin=subprocess.DEVNULL, text=True, bufsize=1, env=env,
        )
        self.lock = threading.Lock()
        self.stdout_chunks = []
        self.stderr_chunks = []
        self._threads = [
            threading.Thread(target=self._pump, args=(self.proc.stdout, self.stdout_chunks), daemon=True),
            threading.Thread(target=self._pump, args=(self.proc.stderr, self.stderr_chunks), daemon=True),
        ]
        for t in self._threads:
            t.start()

    def _pump(self, stream, sink):
        try:
            for line in stream:
                with self.lock:
                    sink.append(line)
        except Exception:
            pass

    def stdout_text(self):
        with self.lock:
            return "".join(self.stdout_chunks)

    def stderr_text(self):
        with self.lock:
            return "".join(self.stderr_chunks)

    def wait_for_port(self, timeout=15.0):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            m = URL_RE.search(self.stdout_text())
            if m:
                return int(m.group(1))
            if self.proc.poll() is not None:
                raise AssertionError(
                    f"服务子进程提前退出 rc={self.proc.returncode}\n"
                    f"stdout:\n{self.stdout_text()}\nstderr:\n{self.stderr_text()}"
                )
            time.sleep(0.05)
        raise AssertionError(f"等待服务端口超时:\nstdout:\n{self.stdout_text()}\nstderr:\n{self.stderr_text()}")

    def wait_for_text(self, needle, timeout=10.0):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            text = self.stdout_text()
            if needle in text:
                return text
            time.sleep(0.05)
        raise AssertionError(f"未等到预期输出 {needle!r}:\n{self.stdout_text()}")

    def stop(self):
        if self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait(timeout=5)
        return self.proc.returncode


def find_free_port():
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def dir_manifest(root):
    """只读目录完整清单：relpath -> (size, mtime_ns)，用于严格证明目标仓零写入。"""
    manifest = {}
    for dirpath, dirnames, filenames in os.walk(str(root)):
        dirnames.sort()
        for fn in filenames:
            fp = os.path.join(dirpath, fn)
            try:
                st = os.lstat(fp)
            except OSError:
                continue
            manifest[os.path.relpath(fp, str(root))] = (st.st_size, st.st_mtime_ns)
    return manifest


def load_server_module():
    spec = importlib.util.spec_from_file_location("codelattice_ui_server_under_test", str(SERVER_PY))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


class ObservatoryServerTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        assert SERVER_PY.is_file(), f"缺少服务端脚本: {SERVER_PY}"
        assert LAUNCHER_SH.is_file(), f"缺少启动脚本: {LAUNCHER_SH}"
        assert SCHEDULER_ROOT.is_dir(), f"缺少测试目标 crate: {SCHEDULER_ROOT}"

        cls._tmp = tempfile.TemporaryDirectory(prefix="codelattice-obs-test-")
        cls.tmp_root = Path(cls._tmp.name)
        cls.snapshot_dir = cls.tmp_root / "observatory-snapshots"
        cls.legacy_dir = cls.tmp_root / "snapshots"
        cls.static_dir = cls.tmp_root / "static"
        cls.snapshot_dir.mkdir(parents=True)
        cls.legacy_dir.mkdir(parents=True)
        cls.static_dir.mkdir(parents=True)

        # 最小测试前端，验证 MIME 与 no-store（不依赖 webui/ 下尚未生成的文件）
        (cls.static_dir / "index.html").write_text(
            "<!doctype html><html><body>Observatory Test Shell</body></html>", encoding="utf-8"
        )
        (cls.static_dir / "app.js").write_text("console.log('observatory');\n", encoding="utf-8")
        (cls.static_dir / "styles.css").write_text("body { margin: 0; }\n", encoding="utf-8")
        (cls.static_dir / "logo.svg").write_text('<svg xmlns="http://www.w3.org/2000/svg"></svg>\n', encoding="utf-8")
        (cls.static_dir / "data.json").write_text('{"hello":"world"}\n', encoding="utf-8")

        cls.server = ProcHandle([
            sys.executable, str(SERVER_PY),
            "--port", "0",
            "--snapshot-dir", str(cls.snapshot_dir),
            "--static-dir", str(cls.static_dir),
        ])
        cls.port = cls.server.wait_for_port(timeout=15)

    @classmethod
    def tearDownClass(cls):
        try:
            rc = cls.server.stop()
            print(f"\n[test] 主测试服务已退出 rc={rc}")
        finally:
            cls._tmp.cleanup()

    # ── 工具 ──────────────────────────────────────────────────────

    def api(self, method, path, body=None, timeout=120):
        status, hdrs, data = raw_http(self.port, method, path, body, timeout=timeout)
        self.assertIsInstance(data, dict, f"非 JSON 响应: {status} {data!r}")
        self.assertIn("success", data, f"响应缺少 success 信封字段: {data}")
        return status, hdrs, data

    def poll_job(self, job_id, timeout=180.0, until=None):
        deadline = time.monotonic() + timeout
        last = None
        while time.monotonic() < deadline:
            st, _, payload = self.api("GET", f"/api/jobs/{job_id}")
            self.assertEqual(st, 200, f"轮询任务失败: {payload}")
            self.assertTrue(payload["success"], payload)
            last = payload["data"]
            self.assertEqual(last["jobId"], job_id)
            self.assertIn(last["status"], ("running", "completed", "failed", "cancelled"))
            self.assertIsInstance(last["progress"], str)
            self.assertIsInstance(last["elapsedMs"], int)
            self.assertGreaterEqual(last["elapsedMs"], 0)
            if until is not None:
                if until(last):
                    return last
            elif last["status"] != "running":
                return last
            time.sleep(0.25)
        self.fail(f"轮询任务超时 ({timeout}s): {last}")

    def assert_no_tmp_files(self, directory=None):
        d = Path(directory or self.snapshot_dir)
        leftovers = [p.name for p in d.iterdir() if p.name.startswith(".tmp")] if d.exists() else []
        self.assertEqual(leftovers, [], f"发现未清理的 .tmp.* 文件: {leftovers}")

    # ── 1. health & static ────────────────────────────────────────

    def test_01_health_and_static_mime(self):
        st, hdrs, payload = self.api("GET", "/api/health")
        self.assertEqual(st, 200)
        self.assertTrue(payload["success"], payload)
        self.assertIsNone(payload["error"])
        data = payload["data"]
        self.assertTrue(data["binaryAvailable"], f"binaryAvailable 应为 true: {data}")
        self.assertEqual(data["status"], "ok")
        self.assertEqual(data["version"], "observatory-v1")
        self.assertEqual(Path(data["snapshotDir"]), self.snapshot_dir.resolve())
        self.assertTrue(os.path.isfile(data["binaryPath"]), data["binaryPath"])
        self.assertIs(data["staticOnly"], True)
        self.assertIsInstance(data["nativePicker"], bool)
        for lang in ("auto", "rust", "cangjie", "typescript"):
            self.assertIn(lang, data["supportedLanguages"])

        # 静态文件 MIME + Cache-Control: no-store
        for path, mime_part, marker in [
            ("/", "text/html", "Observatory Test Shell"),
            ("/app.js", "javascript", "console.log"),
            ("/styles.css", "text/css", "margin"),
            ("/logo.svg", "image/svg+xml", "<svg"),
            ("/data.json", "application/json", '"world"'),
        ]:
            code, h, body = raw_http(self.port, "GET", path)
            self.assertEqual(code, 200, f"{path} 返回 {code}")
            self.assertIn(mime_part, h.get("content-type", ""), f"{path} MIME 错误: {h}")
            self.assertEqual(h.get("cache-control"), "no-store")
            self.assertIn(marker, body if isinstance(body, str) else json.dumps(body))

    # ── 2. snapshots listing filtering & merge ────────────────────

    def test_02_snapshots_filter_corrupt_merge_legacy(self):
        # observatory 目录：正常 + 0 字节 + 损坏 JSON + 非 dict JSON
        (self.snapshot_dir / "empty-file.json").write_bytes(b"")
        (self.snapshot_dir / "corrupt-file.json").write_text('{"summary": ', encoding="utf-8")
        (self.snapshot_dir / "array-file.json").write_text("[1, 2, 3]", encoding="utf-8")
        obs_snap = {
            "schemaVersion": "webui.snapshot.v1",
            "generatedAt": "2026-12-27T10:00:00Z",
            "language": "rust",
            "root": "/tmp/demo-alpha",
            "summary": {"sourceFileCount": 3, "symbolCount": 20, "nodeCount": 25, "edgeCount": 40, "language": "rust"},
            "graph": {"summary": {"callEdgeCount": 7, "nodeCount": 25, "edgeCount": 40}, "nodes": [], "edges": []},
        }
        (self.snapshot_dir / "obs-alpha.json").write_text(json.dumps(obs_snap), encoding="utf-8")

        # legacy 目录：正常 legacy 快照（含 snapshot-<id>.json 命名与 index.json）、0 字节、损坏、obs 重复 id
        legacy_snap = {
            "schemaVersion": "webui.snapshot.v1",
            "generatedAt": "2026-12-27T09:00:00Z",
            "summary": {"sourceFileCount": 5, "symbolCount": 30, "nodeCount": 40, "edgeCount": 60, "language": "cangjie"},
            "graph": {"nodes": [], "edges": []},
        }
        (self.legacy_dir / "snapshot-legacy01.json").write_text(json.dumps(legacy_snap), encoding="utf-8")
        (self.legacy_dir / "snapshot-zerofile.json").write_bytes(b"")
        (self.legacy_dir / "snapshot-corrupt1.json").write_text("not json{{{", encoding="utf-8")
        legacy_dup = dict(obs_snap, rootLabel="legacy-dup-should-not-win")
        (self.legacy_dir / "obs-alpha.json").write_text(json.dumps(legacy_dup), encoding="utf-8")
        # index.json 故意包含已损坏/0 字节文件的条目，验证列表绝不盲信 index.json
        (self.legacy_dir / "index.json").write_text(json.dumps([
            {"id": "legacy01", "filename": "snapshot-legacy01.json", "rootLabel": "legacy-label", "language": "cangjie"},
            {"id": "zerofile", "filename": "snapshot-zerofile.json", "rootLabel": "should-skip"},
            {"id": "corrupt1", "filename": "snapshot-corrupt1.json", "rootLabel": "should-skip"},
        ]), encoding="utf-8")

        st, _, payload = self.api("GET", "/api/snapshots")
        self.assertEqual(st, 200)
        self.assertTrue(payload["success"], payload)
        items = payload["data"]
        self.assertIsInstance(items, list)

        ids = [it["id"] for it in items]
        self.assertEqual(len(ids), len(set(ids)), f"id 未去重: {ids}")
        filenames = [it["filename"] for it in items]
        for bad_fn in ("empty-file.json", "corrupt-file.json", "array-file.json", "snapshot-zerofile.json", "snapshot-corrupt1.json"):
            self.assertNotIn(bad_fn, filenames, f"不应列出 0 字节或损坏文件 {bad_fn}")
        for bad_id in ("empty-file", "corrupt-file", "array-file", "zerofile", "corrupt1"):
            self.assertNotIn(bad_id, ids)

        by_id = {it["id"]: it for it in items}
        self.assertIn("obs-alpha", by_id)
        self.assertIn("legacy01", by_id)
        self.assertEqual(by_id["obs-alpha"]["source"], "observatory")
        self.assertEqual(by_id["obs-alpha"]["rootLabel"], "demo-alpha")
        self.assertEqual(by_id["obs-alpha"]["language"], "rust")
        self.assertEqual(by_id["obs-alpha"]["summary"]["symbolCount"], 20)
        self.assertEqual(by_id["obs-alpha"]["summary"]["callEdgeCount"], 7)
        self.assertEqual(by_id["legacy01"]["source"], "legacy")
        self.assertEqual(by_id["legacy01"]["rootLabel"], "legacy-label")
        self.assertEqual(by_id["legacy01"]["language"], "cangjie")

        # 最新在前排序校验
        sort_keys = [it["createdAt"] for it in items]
        self.assertEqual(sort_keys, sorted(sort_keys, reverse=True), f"未按时间倒序: {sort_keys}")

        # 详情读取：observatory + legacy，且注入 _meta
        st, _, p1 = self.api("GET", "/api/snapshot/obs-alpha")
        self.assertEqual(st, 200)
        self.assertTrue(p1["success"])
        self.assertEqual(p1["data"]["schemaVersion"], "webui.snapshot.v1")
        meta1 = p1["data"]["_meta"]
        for k in ("id", "root", "rootLabel", "language", "createdAt"):
            self.assertIn(k, meta1)
        self.assertEqual(meta1["id"], "obs-alpha")
        self.assertEqual(meta1["language"], "rust")

        st, _, p2 = self.api("GET", "/api/snapshot/legacy01")
        self.assertEqual(st, 200)
        self.assertTrue(p2["success"])
        self.assertEqual(p2["data"]["_meta"]["id"], "legacy01")
        self.assertEqual(p2["data"]["_meta"]["language"], "cangjie")

    # ── 3. path traversal ─────────────────────────────────────────

    def test_03_path_traversal_rejected(self):
        bad_paths = [
            "/api/snapshot/../../etc/passwd",
            "/api/snapshot/../etc/passwd",
            "/api/snapshot/..%2F..%2Fetc%2Fpasswd",
            "/api/snapshot/%2e%2e%2f%2e%2e%2fetc%2fpasswd",
            "/api/snapshot/%2e%2e",
            "/api/snapshot/..",
            "/api/snapshot/.",
            "/api/snapshot/",
            "/api/snapshot/..\\..\\etc\\passwd",
            "/api/snapshot/bad%2Fid",
            "/api/snapshot/bad%5Cid",
            "/api/snapshot/a%00b",
        ]
        for p in bad_paths:
            st, _, data = raw_http(self.port, "GET", p)
            self.assertEqual(st, 400, f"路径 {p} 应返回 400，实际 {st}: {data}")
            self.assertIsInstance(data, dict)
            self.assertIs(data["success"], False)
            self.assertIsNone(data["data"])
            self.assertIsInstance(data["error"], str)
            self.assertTrue(data["error"])

        # 静态资源路径穿越同样拒绝
        st, _, _ = raw_http(self.port, "GET", "/../../etc/passwd")
        self.assertEqual(st, 400)

        # 合法字符但不存在的快照 -> 404
        st, _, data = self.api("GET", "/api/snapshot/nonexistent-snapshot-987654")
        self.assertEqual(st, 404)
        self.assertIs(data["success"], False)

    # ── 4. real analyze on analysis-scheduler ─────────────────────

    def test_04_real_analyze_single_rust(self):
        before_listing = sorted(os.listdir(str(SCHEDULER_ROOT)))
        before_git = subprocess.run(
            ["git", "-C", str(REPO_ROOT), "status", "--short", "--", str(SCHEDULER_ROOT)],
            capture_output=True, text=True, check=False,
        ).stdout

        st, _, payload = self.api("POST", "/api/analyze", {
            "root": str(SCHEDULER_ROOT),
            "language": "rust",
            "workspace": False,
            "redactRoot": False,
        })
        self.assertIn(st, (200, 202), payload)
        self.assertTrue(payload["success"], payload)
        job_data = payload["data"]
        job_id = job_data["jobId"]
        self.assertTrue(job_id.startswith("job-"))
        self.assertEqual(job_data["status"], "running")
        self.assertEqual(job_data["root"], str(SCHEDULER_ROOT))

        final = self.poll_job(job_id, timeout=180.0)
        self.assertEqual(final["status"], "completed", f"分析失败: {final}")
        self.assertIsNone(final["error"])
        self.assertTrue(final.get("done"))
        sid = final["snapshotId"]
        self.assertTrue(sid and SAFE_ID_RE.match(sid), f"snapshotId 不合法: {sid}")

        # 磁盘发布与 index.json
        final_file = self.snapshot_dir / f"{sid}.json"
        self.assertTrue(final_file.is_file() and final_file.stat().st_size > 0)
        index_data = json.loads((self.snapshot_dir / "index.json").read_text(encoding="utf-8"))
        self.assertIsInstance(index_data, list)
        self.assertTrue(any(e.get("id") == sid for e in index_data))
        self.assert_no_tmp_files()

        # 快照内容包含真实 nodes 与 edges
        st, _, snap_resp = self.api("GET", f"/api/snapshot/{sid}")
        self.assertEqual(st, 200)
        self.assertTrue(snap_resp["success"], snap_resp)
        snap = snap_resp["data"]
        self.assertEqual(snap.get("schemaVersion"), "webui.snapshot.v1")
        self.assertIn("graph", snap)
        nodes = snap["graph"].get("nodes") or []
        edges = snap["graph"].get("edges") or []
        self.assertGreater(len(nodes), 0, "快照 graph.nodes 为空")
        self.assertGreater(len(edges), 0, "快照 graph.edges 为空")
        self.assertEqual(snap["_meta"]["id"], sid)
        self.assertEqual(snap["_meta"]["language"], "rust")

        # 列表可见
        st, _, list_resp = self.api("GET", "/api/snapshots")
        self.assertTrue(list_resp["success"])
        self.assertIn(sid, [it["id"] for it in list_resp["data"]])

        # 被分析目录零写入
        self.assertEqual(sorted(os.listdir(str(SCHEDULER_ROOT))), before_listing)
        after_git = subprocess.run(
            ["git", "-C", str(REPO_ROOT), "status", "--short", "--", str(SCHEDULER_ROOT)],
            capture_output=True, text=True, check=False,
        ).stdout
        self.assertEqual(after_git, before_git)

    # ── 5. real detect-changes with language=auto ─────────────────

    def test_05_real_detect_changes_auto_and_non_git(self):
        st, _, payload = self.api("POST", "/api/detect-changes", {
            "root": str(REPO_ROOT),
            "language": "auto",
            "scope": "all",
        }, timeout=120)
        self.assertEqual(st, 200, payload)
        self.assertTrue(payload["success"], payload)
        dc = payload["data"]
        self.assertIsInstance(dc, dict)
        self.assertIn("risk", dc)
        self.assertIn("changedFiles", dc)
        self.assertIsInstance(dc["changedFiles"], list)

        # 非 Git 目录（带 Cargo.toml 触发 git 检查而非仅语言失败）
        ng = self.tmp_root / "non-git-proj"
        (ng / "src").mkdir(parents=True, exist_ok=True)
        (ng / "Cargo.toml").write_text('[package]\nname = "ng"\nversion = "0.1.0"\n', encoding="utf-8")
        (ng / "src" / "lib.rs").write_text("pub fn f() {}\n", encoding="utf-8")
        st2, _, p2 = self.api("POST", "/api/detect-changes", {
            "root": str(ng), "language": "auto", "scope": "all",
        }, timeout=120)
        self.assertEqual(st2, 400, p2)
        self.assertIs(p2["success"], False)
        self.assertIsNone(p2["data"])
        self.assertIsInstance(p2["error"], str)
        self.assertTrue(p2["error"])
        self.assertIn("hint", p2)
        self.assertNotIn("Traceback", p2["error"])

    # ── 6. fs/list & pick-directory (dryRun) ──────────────────────

    def test_06_fs_list_and_pick_directory_dry_run(self):
        q = urllib.parse.quote(str(REPO_ROOT))
        st, _, p = self.api("GET", f"/api/fs/list?path={q}")
        self.assertEqual(st, 200)
        self.assertTrue(p["success"], p)
        data = p["data"]
        self.assertEqual(Path(data["path"]), REPO_ROOT.resolve())
        self.assertEqual(data["language"], "rust")  # 根目录含 Cargo.toml
        names = [e["name"] for e in data["entries"]]
        self.assertIn("crates", names)
        self.assertIn("scripts", names)
        self.assertTrue(all(e["isDir"] for e in data["entries"]))

        q2 = urllib.parse.quote(str(REPO_ROOT / "crates"))
        st, _, p2 = self.api("GET", f"/api/fs/list?path={q2}")
        self.assertEqual(st, 200)
        by_name = {e["name"]: e for e in p2["data"]["entries"]}
        self.assertIn("analysis-scheduler", by_name)
        self.assertIn("rust", by_name["analysis-scheduler"]["languages"])

        # 默认 path 回退 ~/Desktop 或 ~
        st, _, p3 = self.api("GET", "/api/fs/list")
        self.assertEqual(st, 200)
        self.assertTrue(p3["success"])
        self.assertIsInstance(p3["data"]["entries"], list)

        st, _, p4 = self.api("POST", "/api/pick-directory", {"dryRun": True})
        self.assertEqual(st, 200)
        self.assertTrue(p4["success"], p4)
        self.assertIs(p4["data"]["dryRun"], True)
        self.assertIsInstance(p4["data"]["nativePicker"], bool)
        self.assertEqual(p4["data"]["nativePicker"], p4["data"]["supported"])

    # ── 7. job cancellation, 409 conflict & tmp cleanup ───────────

    def test_07_job_cancellation_and_409_cleanup(self):
        # workspace 分析 crates 下 17 个子项目，运行时间足够稳定触发取消与 409
        snap_files_before = {p.name for p in self.snapshot_dir.glob("*.json") if p.name != "index.json"}
        st, _, p = self.api("POST", "/api/analyze", {
            "root": str(REPO_ROOT / "crates"),
            "language": "auto",
            "workspace": True,
        })
        self.assertIn(st, (200, 202), p)
        self.assertTrue(p["success"], p)
        job_id = p["data"]["jobId"]

        # 确认已进入 running 并产生子进程执行
        self.poll_job(job_id, timeout=20.0, until=lambda j: j["status"] == "running" and j["elapsedMs"] >= 300)
        # 运行中的 .tmp.* 是未完成的 stdout 暂存，绝不应出现在快照列表里
        running_tmp = [p.name for p in self.snapshot_dir.iterdir() if p.name.startswith(".tmp")]
        st_list, _, p_list = self.api("GET", "/api/snapshots")
        self.assertTrue(p_list["success"])
        listed_filenames = {it["filename"] for it in p_list["data"]}
        for tmp_name in running_tmp:
            self.assertNotIn(tmp_name, listed_filenames)

        # 并发保护：另一个 analyze 请求必须返回 409
        st409, _, p409 = self.api("POST", "/api/analyze", {
            "root": str(SCHEDULER_ROOT), "language": "rust", "workspace": False,
        })
        self.assertEqual(st409, 409, f"并发任务应返回 409，实际 {st409}: {p409}")
        self.assertIs(p409["success"], False)

        # 取消
        stc, _, pc = self.api("POST", f"/api/jobs/{job_id}/cancel", {})
        self.assertEqual(stc, 200, pc)
        self.assertTrue(pc["success"], pc)
        self.assertEqual(pc["data"]["jobId"], job_id)
        self.assertEqual(pc["data"]["status"], "cancelled")

        # cancel 返回即刻检查一次，待 worker 完全退出后再检查一次
        self.assert_no_tmp_files()
        final = self.poll_job(job_id, timeout=20.0, until=lambda j: j.get("done"))
        self.assertEqual(final["status"], "cancelled", final)
        self.assertIsNone(final["snapshotId"])
        self.assert_no_tmp_files()

        snap_files_after = {p.name for p in self.snapshot_dir.glob("*.json") if p.name != "index.json"}
        self.assertEqual(snap_files_after, snap_files_before, "取消的任务不应发布任何新快照文件")

        # 确认被取消的 analyze-workspace 子进程已彻底终止（无后台孤儿进程残留）
        if os.name == "posix":
            ps_out = subprocess.run(["ps", "-ax", "-o", "command="], capture_output=True, text=True).stdout
            survivors = [
                ln for ln in ps_out.splitlines()
                if "analyze-workspace" in ln and str(REPO_ROOT / "crates") in ln
            ]
            self.assertEqual(survivors, [], f"取消后仍有子进程存活: {survivors}")

        # 取消后单任务锁已释放：立刻能成功跑一个小任务
        st_new, _, p_new = self.api("POST", "/api/analyze", {
            "root": str(SCHEDULER_ROOT), "language": "rust", "workspace": False,
        })
        self.assertIn(st_new, (200, 202), p_new)
        final_new = self.poll_job(p_new["data"]["jobId"], timeout=120.0)
        self.assertEqual(final_new["status"], "completed", final_new)
        self.assert_no_tmp_files()

    # ── 8. port fallback, strict-port & bash launcher ─────────────

    def test_08_port_fallback_strict_and_launcher_script(self):
        # 占用一个本地端口
        busy_sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        busy_sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        busy_sock.bind(("127.0.0.1", 0))
        busy_sock.listen(1)
        busy_port = busy_sock.getsockname()[1]

        try:
            # 非 strict：自动切换端口
            h = ProcHandle([
                sys.executable, str(SERVER_PY),
                "--port", str(busy_port),
                "--snapshot-dir", str(self.tmp_root / "fallback-snap"),
            ])
            try:
                actual_port = h.wait_for_port(timeout=10)
                self.assertNotEqual(actual_port, busy_port)
                st, _, health = raw_http(actual_port, "GET", "/api/health")
                self.assertEqual(st, 200)
                self.assertTrue(health["success"])
            finally:
                h.stop()

            # --strict-port：直接非零退出
            r = subprocess.run(
                [sys.executable, str(SERVER_PY), "--port", str(busy_port), "--strict-port",
                 "--snapshot-dir", str(self.tmp_root / "strict-snap")],
                capture_output=True, text=True, timeout=10,
            )
            self.assertNotEqual(r.returncode, 0)
        finally:
            busy_sock.close()

        # 启动器 --help
        rh = subprocess.run(["bash", str(LAUNCHER_SH), "--help"], capture_output=True, text=True, timeout=10)
        self.assertEqual(rh.returncode, 0, rh.stderr)
        for flag in ("--port", "--open", "--bin", "--snapshot-dir"):
            self.assertIn(flag, rh.stdout)

        # 启动器真实拉起：验证精确 banner、端口可用、Ctrl+C/SIGTERM 干净退出
        free_port = find_free_port()
        sh_snap = self.tmp_root / "sh-snapshots"
        h_sh = ProcHandle([
            "bash", str(LAUNCHER_SH),
            "--port", str(free_port),
            "--snapshot-dir", str(sh_snap),
        ])
        try:
            banner = f"CodeLattice Observatory UI -> http://127.0.0.1:{free_port} (按 Ctrl+C 退出即释放全部内存，不影响后台 MCP)"
            text = h_sh.wait_for_text(banner, timeout=10)
            self.assertIn(banner, text)
            # 验证就绪
            deadline = time.monotonic() + 8
            ready = False
            while time.monotonic() < deadline:
                try:
                    st, _, health = raw_http(free_port, "GET", "/api/health", timeout=2)
                    if st == 200 and health["success"]:
                        ready = True
                        break
                except Exception:
                    time.sleep(0.1)
            self.assertTrue(ready, f"启动器拉起的服务未就绪:\n{h_sh.stdout_text()}\n{h_sh.stderr_text()}")
            self.assertEqual(Path(health["data"]["snapshotDir"]), sh_snap.resolve())
        finally:
            rc = h_sh.stop()
        self.assertIn(rc, (0, -15), f"启动器退出码异常: {rc}")

    # ── 9. full-graph distill on crates/project-model (untruncated) ──

    def analyze_and_fetch(self, root, language, timeout=180.0):
        st, _, payload = self.api("POST", "/api/analyze", {
            "root": str(root), "language": language, "workspace": False, "redactRoot": False,
        }, timeout=30)
        self.assertIn(st, (200, 202), payload)
        self.assertTrue(payload["success"], payload)
        final = self.poll_job(payload["data"]["jobId"], timeout=timeout)
        self.assertEqual(final["status"], "completed", f"分析失败: {final}")
        sid = final["snapshotId"]
        st, _, snap_resp = self.api("GET", f"/api/snapshot/{sid}", timeout=60)
        self.assertEqual(st, 200, snap_resp)
        self.assertTrue(snap_resp["success"], snap_resp)
        return sid, snap_resp["data"]

    def test_09_full_graph_project_model_untruncated(self):
        self.assertTrue(PROJECT_MODEL_ROOT.is_dir(), f"缺少 project-model: {PROJECT_MODEL_ROOT}")
        before_listing = sorted(os.listdir(str(PROJECT_MODEL_ROOT)))
        before_git = subprocess.run(
            ["git", "-C", str(REPO_ROOT), "status", "--short", "--", str(PROJECT_MODEL_ROOT)],
            capture_output=True, text=True, check=False,
        ).stdout

        sid, snap = self.analyze_and_fetch(PROJECT_MODEL_ROOT, "rust")
        self.assertEqual(snap.get("schemaVersion"), "webui.snapshot.v1")
        graph = snap.get("graph") or {}
        self.assertIs(graph.get("truncated"), False, "project-model 小于 3,200 节点，不应截断")

        nodes = graph.get("nodes") or []
        edges = graph.get("edges") or []
        symbols = [n for n in nodes if n.get("kind") == "symbol"]
        file_nodes = [n for n in nodes if n.get("kind") == "file"]
        calls = [e for e in edges if e.get("kind") == "calls"]

        self.assertGreaterEqual(len(symbols), 400, f"真实符号节点应 >= 400，实际 {len(symbols)}")
        self.assertGreaterEqual(len(calls), 650, f"真实 calls 边应 >= 650，实际 {len(calls)}")
        self.assertTrue(all(n.get("kind") != "diagnostic" for n in nodes), "主图不应混入 diagnostic 节点")

        # file / line 有效性：本地源码符号必须全部带正数行号与真实文件路径（外部 std 符号允许无本地文件）
        local_syms = [n for n in symbols if n.get("file")]
        self.assertGreaterEqual(len(local_syms), 400, f"带本地文件的符号应 >= 400，实际 {len(local_syms)}")
        for n in local_syms:
            self.assertIsInstance(n.get("line"), int, f"符号缺少整数 line: {n}")
            self.assertGreater(n["line"], 0)
            self.assertTrue(Path(PROJECT_MODEL_ROOT, n["file"]).is_file(), f"file 非真实文件: {n['file']}")
        for n in file_nodes:
            self.assertTrue(n.get("file") and Path(PROJECT_MODEL_ROOT, n["file"]).is_file())

        # 边绝不悬空
        node_ids = {n["id"] for n in nodes}
        self.assertTrue(all(e["source"] in node_ids and e["target"] in node_ids for e in edges))

        # 全仓真实总量写入 summary
        self.assertGreaterEqual(snap["summary"]["symbolCount"], 400)
        self.assertEqual(snap["summary"]["symbolCount"], len(symbols))

        # 小仓库不产 sidecar，neighbors 接口回退扫描快照 graph
        self.assertFalse((self.snapshot_dir / f"{sid}.adj.json").exists(), "未截断仓库不应生成 .adj.json")
        call_deg = {}
        for e in calls:
            call_deg[e["source"]] = call_deg.get(e["source"], 0) + 1
            call_deg[e["target"]] = call_deg.get(e["target"], 0) + 1
        focal = max(call_deg, key=call_deg.get)
        q_focal = urllib.parse.quote(focal, safe="")
        st, _, nb_resp = self.api("GET", f"/api/snapshot/{sid}/neighbors?nodeId={q_focal}")
        self.assertEqual(st, 200, nb_resp)
        self.assertTrue(nb_resp["success"], nb_resp)
        nb = nb_resp["data"]
        self.assertEqual(nb["nodeId"], focal)
        self.assertGreaterEqual(len(nb["hop1"]["nodes"]), 1)
        self.assertGreaterEqual(len(nb["hop1"]["edges"]), 1)
        self.assertGreaterEqual(len(nb["hop2"]["nodes"]), 1)
        h1_ids = {n["id"] for n in nb["hop1"]["nodes"]}
        for e in nb["hop1"]["edges"]:
            self.assertTrue({e["source"], e["target"]} <= ({focal} | h1_ids), f"hop1 边端点越界: {e}")

        # neighbors 参数与路径安全校验
        st, _, _ = self.api("GET", f"/api/snapshot/{sid}/neighbors")
        self.assertEqual(st, 400)
        st, _, _ = raw_http(self.port, "GET", "/api/snapshot/..%2F..%2Fetc/neighbors?nodeId=x")
        self.assertEqual(st, 400)
        st, _, _ = raw_http(self.port, "GET", f"/api/snapshot/{sid}/extra/neighbors?nodeId=x")
        self.assertEqual(st, 400)
        st, _, _ = self.api("GET", f"/api/snapshot/nonexistent-sid-99999/neighbors?nodeId={q_focal}")
        self.assertEqual(st, 404)

        self.assert_no_tmp_files()
        self.assertEqual(sorted(os.listdir(str(PROJECT_MODEL_ROOT))), before_listing)
        after_git = subprocess.run(
            ["git", "-C", str(REPO_ROOT), "status", "--short", "--", str(PROJECT_MODEL_ROOT)],
            capture_output=True, text=True, check=False,
        ).stdout
        self.assertEqual(after_git, before_git)

    # ── 10. full-graph distill on read-only cjgui (large Cangjie repo) ──

    def test_10_full_graph_cjgui_distilled_and_neighbors(self):
        if not CJGUI_ROOT.is_dir():
            self.skipTest(f"cjgui 目录不存在，跳过只读验证: {CJGUI_ROOT}")

        manifest_before = dir_manifest(CJGUI_ROOT)
        git_before = subprocess.run(
            ["git", "-C", str(CJGUI_ROOT), "status", "--porcelain", "--", "."],
            capture_output=True, text=True, check=False,
        ).stdout

        sid, snap = self.analyze_and_fetch(CJGUI_ROOT, "cangjie", timeout=240.0)
        snap_file = self.snapshot_dir / f"{sid}.json"
        adj_file = self.snapshot_dir / f"{sid}.adj.json"
        self.assertTrue(snap_file.is_file() and snap_file.stat().st_size > 0)
        self.assertLess(snap_file.stat().st_size, 8 * 1024 * 1024,
                        f"蒸馏快照体积应 < 8 MB，实际 {snap_file.stat().st_size / 1e6:.2f} MB")
        self.assertTrue(adj_file.is_file() and adj_file.stat().st_size > 0,
                        "大型截断仓库应原子生成 <snapshotId>.adj.json 邻接索引")
        self.assert_no_tmp_files()

        # 快照列表不应把 .adj.json sidecar 当成独立快照列出
        st, _, list_resp = self.api("GET", "/api/snapshots")
        self.assertEqual(st, 200)
        items = list_resp["data"]
        self.assertIn(sid, [it["id"] for it in items])
        self.assertFalse(any(it["filename"].endswith(".adj.json") for it in items),
                         f"快照列表混入了 .adj.json: {[it['filename'] for it in items]}")

        graph = snap["graph"]
        self.assertIs(graph.get("truncated"), True, "23k 符号大仓应诚实标记 graph.truncated=True")

        # 真实多架构模块覆盖（绝不只是 shared_operation_*）
        modules = (snap.get("moduleGraph") or {}).get("modules") or []
        mod_ids = {m["id"] for m in modules}
        non_shared_mods = {m for m in mod_ids if not m.startswith("shared_operation")}
        self.assertGreaterEqual(len(mod_ids), 6, f"moduleGraph 模块数过少: {mod_ids}")
        self.assertGreaterEqual(len(non_shared_mods), 6,
                                f"非 shared_operation_* 的真实架构模块应 >= 6，实际: {sorted(mod_ids)}")
        self.assertTrue(isinstance(snap["moduleGraph"].get("edges"), list))
        self.assertGreater(len(snap["moduleGraph"]["edges"]), 0, "全仓跨模块 moduleGraph.edges 不应为空")

        nodes = graph.get("nodes") or []
        edges = graph.get("edges") or []
        symbols = [n for n in nodes if n.get("kind") == "symbol"]
        calls = [e for e in edges if e.get("kind") == "calls"]
        self.assertGreaterEqual(len(symbols), 1500, f"星环真实符号节点应 >= 1,500，实际 {len(symbols)}")
        self.assertLessEqual(len(nodes), 3200, f"主图节点应 <= 3,200，实际 {len(nodes)}")
        self.assertGreaterEqual(len(calls), 2500, f"主图真实 calls 边应 >= 2,500，实际 {len(calls)}")

        # summary 保留全仓真实总量，而非 3,200 抽样值
        summary = snap["summary"]
        self.assertGreater(summary["symbolCount"], 20000, f"summary.symbolCount 应为全仓总量: {summary}")
        self.assertGreater(summary["symbolCount"], len(symbols))
        self.assertGreater(summary["edgeCount"], 40000, f"summary.edgeCount 应为全仓总量: {summary}")
        self.assertGreater(summary["callEdgeCount"], len(calls))

        for n in symbols:
            self.assertTrue(isinstance(n.get("file"), str) and n["file"], f"符号缺 file: {n}")
            self.assertIsInstance(n.get("line"), int)
            self.assertGreater(n["line"], 0)
        node_ids = {n["id"] for n in nodes}
        self.assertTrue(all(e["source"] in node_ids and e["target"] in node_ids for e in edges),
                        "graph.edges 存在悬空端点")

        # insights.hotspots 与 explore.symbols
        hotspots = (snap.get("insights") or {}).get("hotspots") or []
        self.assertTrue(hotspots, "insights.hotspots 不应为空")
        self.assertTrue(all(h.get("id") for h in hotspots))
        explore_symbols = (snap.get("explore") or {}).get("symbols") or []
        self.assertGreaterEqual(len(explore_symbols), 3200)
        self.assertLessEqual(len(explore_symbols), 5000)

        # 校验邻接 sidecar 内容为真实全图节点映射
        with open(adj_file, "r", encoding="utf-8") as f:
            adj = json.load(f)
        self.assertGreater(len(adj), 20000, f"邻接 sidecar 应覆盖全仓节点，实际 {len(adj)}")
        for sample in adj.values():
            self.assertIn("in", sample)
            self.assertIn("out", sample)
            self.assertLessEqual(len(sample["in"]), 40)
            self.assertLessEqual(len(sample["out"]), 40)

        # 焦点 1：全仓第一热点（在图内 + sidecar）
        focal = hotspots[0]["id"]
        # 焦点 2：在 explore 搜索目录但不在 3,200 主图内的真实符号，证明按需跨抽样查询能力
        outside_focal = next((s["id"] for s in explore_symbols if s["id"] not in node_ids), None)

        for target_id in [focal] + ([outside_focal] if outside_focal else []):
            qid = urllib.parse.quote(target_id, safe="")
            st, _, nb_resp = self.api("GET", f"/api/snapshot/{sid}/neighbors?nodeId={qid}", timeout=60)
            self.assertEqual(st, 200, nb_resp)
            self.assertTrue(nb_resp["success"], nb_resp)
            nb = nb_resp["data"]
            self.assertEqual(nb["nodeId"], target_id)
            for hop_key in ("hop1", "hop2"):
                self.assertIsInstance(nb[hop_key]["nodes"], list)
                self.assertIsInstance(nb[hop_key]["edges"], list)
            if target_id == focal:
                self.assertGreaterEqual(len(nb["hop1"]["nodes"]), 1, f"{target_id} 应有 1-hop 邻居")
                self.assertGreaterEqual(len(nb["hop1"]["edges"]), 1)
                self.assertGreaterEqual(len(nb["hop2"]["nodes"]), 1, f"{target_id} 应有 2-hop 邻居")
                self.assertGreaterEqual(len(nb["hop2"]["edges"]), 1)

            h1_ids = {n["id"] for n in nb["hop1"]["nodes"]}
            h2_ids = {n["id"] for n in nb["hop2"]["nodes"]}
            for n in nb["hop1"]["nodes"] + nb["hop2"]["nodes"]:
                self.assertIn(n["id"], adj, "邻居节点必须来自全量真实 sidecar")
                self.assertEqual(n["label"], adj[n["id"]]["label"])
            for e in nb["hop1"]["edges"]:
                self.assertTrue({e["source"], e["target"]} <= ({target_id} | h1_ids), f"hop1 边悬空/越界: {e}")
            for e in nb["hop2"]["edges"]:
                self.assertTrue({e["source"], e["target"]} <= (h1_ids | h2_ids), f"hop2 边悬空/越界: {e}")

        # 严格只读证明：全目录 20k+ 文件 (size, mtime_ns) 清单逐项一致，且 git 状态无变化
        manifest_after = dir_manifest(CJGUI_ROOT)
        self.assertEqual(manifest_after, manifest_before, "cjgui 仓库文件清单/mtime/大小发生变化，违反只读约束！")
        git_after = subprocess.run(
            ["git", "-C", str(CJGUI_ROOT), "status", "--porcelain", "--", "."],
            capture_output=True, text=True, check=False,
        ).stdout
        self.assertEqual(git_after, git_before, "cjgui git status 发生变化")
        print(
            f"\n[cjgui 验证] 节点={len(nodes)}(符号 {len(symbols)}) 边={len(edges)}(calls {len(calls)}) "
            f"模块={len(mod_ids)} 快照={snap_file.stat().st_size / 1e6:.2f}MB "
            f"sidecar={adj_file.stat().st_size / 1e6:.2f}MB 全仓符号={summary['symbolCount']}"
        )

    # ── 11. module grouping & normalizer pure-function checks ─────────

    def test_11_module_grouping_and_distiller_shapes(self):
        srv = load_server_module()
        files = (
            [f"src/composable_ui_part{i}.cj" for i in range(6)]
            + ["src/render_a.cj", "src/render_b.cj"]  # 只有 2 个 render_*，不足 5 个应回落 src
            + [f"src/queue_model/q{i}.cj" for i in range(3)]
            + ["shared_operation_core/src/contract.cj"]
            + ["crates/project-model/src/calls.rs"]
        )
        resolve = srv._build_module_resolver(files)
        self.assertEqual(resolve("src/composable_ui_part0.cj"), "composable_ui")
        self.assertEqual(resolve("src/render_a.cj"), "src")
        self.assertEqual(resolve("src/queue_model/q0.cj"), "queue_model")
        self.assertEqual(resolve("shared_operation_core/src/contract.cj"), "shared_operation_core")
        self.assertEqual(resolve("crates/project-model/src/calls.rs"), "project-model")

        # Rust shape 与 Cangjie shape 都能被统一蒸馏，且跳过 diagnostic
        rust_raw = {
            "language": "rust",
            "summary": {"symbolCount": 2, "sourceFileCount": 1, "nodeCount": 3, "edgeCount": 1, "callEdgeCount": 1},
            "graph": {
                "nodes": [
                    {"id": "s1", "label": "symbol", "properties": {"name": "f", "sourcePath": "src/lib.rs", "lineStart": 1, "symbolKind": "function"}},
                    {"id": "s2", "label": "symbol", "properties": {"name": "g", "sourcePath": "src/lib.rs", "lineStart": 5, "symbolKind": "function"}},
                    {"id": "d1", "label": "diagnostic", "properties": {"severity": "warning", "path": "src/lib.rs"}},
                ],
                "edges": [{"source": "s1", "target": "s2", "type": "CALLS", "properties": {"confidence": 0.9, "reason": "r"}}],
            },
        }
        self.assertTrue(srv.is_raw_full_graph(rust_raw))
        snap, adj = srv.distill_full_graph(rust_raw, root="/tmp/x", language="rust")
        self.assertIsNone(adj)
        self.assertFalse(snap["graph"]["truncated"])
        self.assertEqual({n["id"] for n in snap["graph"]["nodes"]}, {"s1", "s2"})
        self.assertEqual(snap["graph"]["edges"][0]["kind"], "calls")
        self.assertTrue(srv.is_raw_full_graph(rust_raw))
        self.assertFalse(srv.is_raw_full_graph(snap))

    # ── 12. multi-project workspace full distill + fair quotas + /search ──

    def test_12_workspace_full_distill_and_full_search(self):
        srv = load_server_module()
        # A) 35 个不同大小的子项目（含 2 个超大库 + 33 个小库）水位配额绝不能饿死小库
        items = {f"big_{i}": [f"b{i}_{j}" for j in range(5000)] for i in range(2)}
        for i in range(33):
            items[f"small_{i:02d}"] = [f"s{i}_{j}" for j in range(12)]
        quotas = srv._waterfill_quotas(
            items, 3000,
            floor_fn=lambda m, lst: min(len(lst), min(40, max(2, 3000 // len(items)))),
            weight_fn=lambda m, lst: len(lst) ** 0.5,
        )
        self.assertLessEqual(sum(quotas.values()), 3000)
        for i in range(33):
            self.assertEqual(quotas[f"small_{i:02d}"], 12, f"小库 small_{i:02d} 不应被大库挤掉")

        # B) 真实多项目工作区 fixtures/dev-queries（含多个仓颉子项目 + native C）走工作区全图蒸馏 + /search
        ws_root = REPO_ROOT / "fixtures" / "dev-queries"
        st, _, body = self.api("POST", "/api/analyze", {
            "root": str(ws_root), "language": "auto", "workspace": True,
        })
        self.assertEqual(st, 202, body)
        job_id = body["data"]["jobId"]
        deadline = time.monotonic() + 60.0
        final_job = None
        while time.monotonic() < deadline:
            _, _, jbody = self.api("GET", f"/api/jobs/{job_id}")
            jd = jbody["data"]
            if jd["status"] in ("completed", "failed", "cancelled"):
                final_job = jd
                break
            time.sleep(0.25)
        self.assertIsNotNone(final_job)
        self.assertEqual(final_job["status"], "completed", final_job)
        sid = final_job["snapshotId"]

        st, _, sbody = self.api("GET", f"/api/snapshot/{sid}")
        self.assertEqual(st, 200)
        snap = sbody["data"]
        self.assertTrue(snap.get("workspaceMode"))
        self.assertEqual(snap["generatedFrom"]["generationMethod"], "cli-workspace-json-full-distilled")
        mod_ids = {m["id"] for m in snap["moduleGraph"]["modules"]}
        # 必须覆盖多个子项目（不能只剩 1-2 个）
        self.assertGreaterEqual(len(mod_ids), 3, f"工作区模块覆盖不足: {mod_ids}")
        adj_file = self.snapshot_dir / f"{sid}.adj.json"
        self.assertTrue(adj_file.is_file(), "工作区快照必须产出全量 .adj.json 搜索/邻居 sidecar")

        # C) 全仓 /search 端点能跨子项目精准搜到符号与文件
        st, _, qbody = self.api("GET", f"/api/snapshot/{sid}/search?q=measure&limit=10")
        self.assertEqual(st, 200, qbody)
        qdata = qbody["data"]
        self.assertEqual(qdata["source"], "sidecar")
        self.assertGreater(qdata["totalIndexed"], 0)
        names = [it["name"] for it in qdata["items"]]
        self.assertTrue(any("measure" in n.lower() for n in names), f"未在全仓索引中搜到 measure: {names}")


def main():
    loader = unittest.TestLoader()
    suite = loader.loadTestsFromTestCase(ObservatoryServerTests)
    runner = unittest.TextTestRunner(verbosity=2)
    result = runner.run(suite)
    total = result.testsRun
    passed = total - len(result.failures) - len(result.errors) - len(result.skipped)
    print(f"\n=== Observatory UI Server Tests: {passed}/{total} passed ===")
    if result.wasSuccessful():
        print("100% PASS")
        return 0
    return 1


if __name__ == "__main__":
    sys.exit(main())
