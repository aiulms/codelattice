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

    # ── Observability Phase 1: callsTail / source / audit ───────────

    def _write_obs_snapshot(self, sid, snap, adj=None):
        (self.snapshot_dir / f"{sid}.json").write_text(
            json.dumps(snap, ensure_ascii=False), encoding="utf-8"
        )
        if adj is not None:
            (self.snapshot_dir / f"{sid}.adj.json").write_text(
                json.dumps(adj, ensure_ascii=False), encoding="utf-8"
            )

    @staticmethod
    def _raw_sym(nid, name, fp, line=1, lang=None, ffi=False, extra_props=None):
        props = {"name": name, "sourcePath": fp, "lineStart": line, "symbolKind": "function"}
        if lang:
            props["language"] = lang
        if ffi:
            props["abiMarker"] = True
        if extra_props:
            props.update(extra_props)
        return {"id": nid, "label": "symbol", "properties": props}

    @staticmethod
    def _raw_edge(s, t, kind="CALLS", conf=0.95, reason="call-same-module-resolved"):
        props = {}
        if conf is not None:
            props["confidence"] = conf
        if reason is not None:
            props["reason"] = reason
        return {"source": s, "target": t, "type": kind, "properties": props}

    def test_obs_source_ok_window_padding_and_unicode_paths(self):
        proj = self.tmp_root / "obs-src-proj"
        (proj / "src" / "中文 目录").mkdir(parents=True, exist_ok=True)
        # 50 行普通文件
        f50 = proj / "src" / "main.rs"
        f50.write_text("\n".join(f"fn line_{i}() {{}}" for i in range(1, 51)) + "\n", encoding="utf-8")
        # 5 行短文件
        fshort = proj / "src" / "short.rs"
        fshort.write_text("\n".join(f"s{i}" for i in range(1, 6)) + "\n", encoding="utf-8")
        # 中文 + 空格路径文件
        funi = proj / "src" / "中文 目录" / "模块 文件.rs"
        uni_lines = [f"// 中文注释 line {i}" for i in range(1, 31)]
        funi.write_text("\n".join(uni_lines) + "\n", encoding="utf-8")

        sid = "obs-src-ok-01"
        self._write_obs_snapshot(sid, {
            "schemaVersion": "webui.snapshot.v1", "root": str(proj),
            "graph": {"nodes": [], "edges": [], "truncated": False},
        })

        def get_src(rel, line, context=None):
            qs = f"file={urllib.parse.quote(rel)}&line={line}"
            if context is not None:
                qs += f"&context={context}"
            st, _, body = self.api("GET", f"/api/snapshot/{sid}/source?{qs}")
            self.assertEqual(st, 200, body)
            self.assertTrue(body["success"])
            return body["data"]

        # 正常 15 行，前后各 7 行
        d = get_src("src/main.rs", 25)
        self.assertEqual(d["file"], "src/main.rs")
        self.assertEqual(d["line"], 25)
        self.assertEqual(d["startLine"], 18)
        self.assertEqual(len(d["lines"]), 15)
        self.assertEqual(d["lines"][7], "fn line_25() {}")
        self.assertTrue(d["editorUrl"].startswith("vscode://file"))
        self.assertTrue(d["editorUrl"].endswith(":25"))
        self.assertIn("src/main.rs", urllib.parse.unquote(d["editorUrl"]))

        # 首行附近向尾部补齐 15 行
        d_head = get_src("src/main.rs", 2)
        self.assertEqual(d_head["startLine"], 1)
        self.assertEqual(len(d_head["lines"]), 15)
        self.assertEqual(d_head["lines"][1], "fn line_2() {}")

        # 尾行附近向首部补齐 15 行
        d_tail = get_src("src/main.rs", 49)
        self.assertEqual(d_tail["startLine"], 36)
        self.assertEqual(len(d_tail["lines"]), 15)
        self.assertEqual(d_tail["lines"][-2], "fn line_49() {}")

        # 短文件全量返回不越界
        d_s = get_src("src/short.rs", 3)
        self.assertEqual(d_s["startLine"], 1)
        self.assertEqual(d_s["lines"], ["s1", "s2", "s3", "s4", "s5"])

        # context=0 只返回目标行；context=2 返回 5 行
        d_c0 = get_src("src/main.rs", 10, context=0)
        self.assertEqual(d_c0["lines"], ["fn line_10() {}"])
        self.assertEqual(d_c0["startLine"], 10)
        d_c2 = get_src("src/main.rs", 10, context=2)
        self.assertEqual(len(d_c2["lines"]), 5)

        # 中文 + 空格路径，带 ./ 前缀归一化
        d_u = get_src("./src/中文 目录/模块 文件.rs", 15)
        self.assertEqual(d_u["file"], "src/中文 目录/模块 文件.rs")
        self.assertEqual(d_u["line"], 15)
        self.assertEqual(d_u["startLine"], 8)
        self.assertEqual(len(d_u["lines"]), 15)
        self.assertEqual(d_u["lines"][7], "// 中文注释 line 15")
        self.assertNotIn(" ", d_u["editorUrl"])
        self.assertNotIn("中文", d_u["editorUrl"])
        self.assertIn("%20", d_u["editorUrl"])

    def test_obs_source_security_and_limits_rejected(self):
        proj = self.tmp_root / "obs-src-sec-proj"
        (proj / "src").mkdir(parents=True, exist_ok=True)
        outside_dir = self.tmp_root / "obs-src-outside"
        outside_dir.mkdir(parents=True, exist_ok=True)
        secret = outside_dir / "secret.txt"
        secret.write_text("TOP_SECRET_OUTSIDE_ROOT\n" * 5, encoding="utf-8")

        (proj / "src" / "ok.rs").write_text("pub fn ok() {}\n" * 20, encoding="utf-8")
        (proj / "src" / "bin.dat").write_bytes(b"\x7fELF\x00\x01\x02\x03binary")
        (proj / "src" / "badutf8.rs").write_bytes(b"\xff\xfe\x80invalid utf8 without nul\n")
        big = proj / "src" / "big.rs"
        big.write_bytes(b"a" * (2 * 1024 * 1024 + 10))

        # 软链接：根目录内部指向根外 secret 文件，以及指向根外目录
        link_file = proj / "src" / "escape_link.rs"
        if link_file.exists() or link_file.is_symlink():
            link_file.unlink()
        os.symlink(str(secret), str(link_file))
        link_dir = proj / "linked_dir"
        if link_dir.exists() or link_dir.is_symlink():
            link_dir.unlink()
        os.symlink(str(outside_dir), str(link_dir))

        sid = "obs-src-sec-01"
        self._write_obs_snapshot(sid, {
            "schemaVersion": "webui.snapshot.v1", "root": str(proj),
            "graph": {"nodes": [], "edges": [], "truncated": False},
        })
        red_sid = "obs-src-red-01"
        self._write_obs_snapshot(red_sid, {
            "schemaVersion": "webui.snapshot.v1", "root": "<redacted-root>",
            "graph": {"nodes": [], "edges": [], "truncated": False},
        })

        def code_of(query_str, use_sid=sid):
            st, _, body = self.api("GET", f"/api/snapshot/{use_sid}/source?{query_str}")
            self.assertIs(body["success"], False, body)
            return st

        # 绝对路径 -> 400
        self.assertEqual(code_of("file=" + urllib.parse.quote(str(proj / "src/ok.rs"))), 400)
        self.assertEqual(code_of("file=" + urllib.parse.quote(str(secret))), 400)
        # 目录穿越（未编码 + 百分号编码）-> 403
        self.assertEqual(code_of("file=" + urllib.parse.quote(f"../obs-src-outside/secret.txt")), 403)
        self.assertEqual(code_of("file=..%2Fobs-src-outside%2Fsecret.txt&line=1"), 403)
        self.assertEqual(code_of("file=src%2F..%2F..%2F..%2Fetc%2Fhosts"), 403)
        # 软链接文件 / 软链接目录越界 -> 403
        self.assertEqual(code_of("file=" + urllib.parse.quote("src/escape_link.rs")), 403)
        self.assertEqual(code_of("file=" + urllib.parse.quote("linked_dir/secret.txt")), 403)
        # 二进制 / 非 UTF-8 -> 415
        self.assertEqual(code_of("file=src%2Fbin.dat"), 415)
        self.assertEqual(code_of("file=src%2Fbadutf8.rs"), 415)
        # 超大文件（>2MiB）-> 413
        self.assertEqual(code_of("file=src%2Fbig.rs"), 413)
        # 不存在文件 -> 404
        self.assertEqual(code_of("file=src%2Fnope.rs"), 404)
        # 非法参数 -> 400
        self.assertEqual(code_of("line=10"), 400)
        self.assertEqual(code_of("file=src%2Fok.rs&line=0"), 400)
        self.assertEqual(code_of("file=src%2Fok.rs&line=-3"), 400)
        self.assertEqual(code_of("file=src%2Fok.rs&line=abc"), 400)
        self.assertEqual(code_of("file=src%2Fok.rs&context=8"), 400)
        self.assertEqual(code_of("file=src%2Fok.rs&context=-1"), 400)
        # 脱敏 / 不可用根目录拒绝
        self.assertEqual(code_of("file=src%2Fok.rs", use_sid=red_sid), 400)
        # 快照 id 穿越拒绝（原始路径含 ..%2F）
        st, _, _ = raw_http(self.port, "GET", f"/api/snapshot/..%2F..%2Fetc/source?file=passwd")
        self.assertEqual(st, 400)
        st, _, body = self.api("GET", "/api/snapshot/nonexistent-obs-sid/source?file=src%2Fok.rs")
        self.assertEqual(st, 404)

    def test_obs_calls_tail_completeness_and_audit_uses_tail_edges(self):
        srv = load_server_module()
        proj = self.tmp_root / "obs-tail-proj"
        (proj / "src" / "alpha").mkdir(parents=True, exist_ok=True)
        proj.mkdir(parents=True, exist_ok=True)

        nodes = []
        edges = []
        # alpha 模块一个调用源：向 beta 发 45 条高置信 CALLS（占满 out 前 40），向 gamma 发 10 条低一档 CALLS（落入 callsTail）
        src_id = "sym:alpha_src"
        nodes.append(self._raw_sym(src_id, "alpha_entry", "src/alpha/entry.rs", line=3))
        for i in range(45):
            tid = f"sym:beta_{i:02d}"
            nodes.append(self._raw_sym(tid, f"beta_fn_{i}", f"src/beta/b_{i:02d}.rs", line=10 + i))
            edges.append(self._raw_edge(src_id, tid, "CALLS", conf=0.99, reason="call-cross-module-resolved"))
        for i in range(10):
            tid = f"sym:gamma_{i:02d}"
            nodes.append(self._raw_sym(tid, f"gamma_fn_{i}", f"src/gamma/g_{i:02d}.rs", line=20 + i))
            edges.append(self._raw_edge(src_id, tid, "CALLS", conf=0.85, reason="call-cross-module-resolved"))
        # 加入 imports 邻居确保 callsTail 不含非 CALLS，且 out 仍 <= 40
        nodes.append(self._raw_sym("sym:imp_target", "imp_mod", "src/other/imp.rs", line=1))
        edges.append(self._raw_edge(src_id, "sym:imp_target", "IMPORTS", conf=0.99, reason="import"))
        # gamma 反向调用 alpha 2 条：gamma -> alpha 与 alpha -> gamma(callsTail) 构成只有靠 callsTail 才成立的互调环
        for i in range(2):
            edges.append(self._raw_edge(f"sym:gamma_0{i}", src_id, "CALLS", conf=0.92, reason="call-cross-module-resolved"))
        # 入边也造 45 条验证 in <= 40
        for i in range(45):
            cid = f"sym:caller_{i:02d}"
            nodes.append(self._raw_sym(cid, f"caller_{i}", f"src/callers/c_{i:02d}.rs", line=5))
            edges.append(self._raw_edge(cid, src_id, "CALLS", conf=0.7, reason="heuristic"))

        raw = {
            "language": "rust",
            "summary": {"symbolCount": len(nodes), "sourceFileCount": 60, "nodeCount": len(nodes), "edgeCount": len(edges), "callEdgeCount": 102},
            "graph": {"nodes": nodes, "edges": edges},
        }
        snap, adj = srv.distill_full_graph(raw, root=str(proj), language="rust", workspace_mode=True)
        self.assertIsNotNone(adj)
        rec = adj[src_id]
        self.assertIn("callsTail", rec)
        self.assertLessEqual(len(rec["out"]), 40)
        self.assertLessEqual(len(rec["in"]), 40)
        self.assertEqual(len(rec["out"]), 40)
        self.assertEqual(len(rec["callsTail"]), 15, f"45 条 beta 超出 5 条 + 10 条 gamma 共 15 条应入 callsTail，实际 {rec['callsTail']}")
        self.assertTrue(all(item[1] == "calls" for item in rec["callsTail"]))
        self.assertIn("lang", rec)
        self.assertIn("ffi", rec)

        # sidecar 所有节点均保留 in/out <= 40 契约，且携带 callsTail / lang / ffi
        for v in adj.values():
            self.assertIn("in", v)
            self.assertIn("out", v)
            self.assertLessEqual(len(v["in"]), 40)
            self.assertLessEqual(len(v["out"]), 40)
            self.assertIsInstance(v.get("callsTail"), list)

        # out 前 40 全是 beta 高置信边；第 41+ 条（5 条剩余 beta + 10 条 gamma）全部落在 callsTail
        out_targets = {e[0] for e in rec["out"]}
        tail_targets = {e[0] for e in rec["callsTail"]}
        self.assertTrue(all(t.startswith("sym:beta_") for t in out_targets))
        self.assertTrue(all(t.startswith(("sym:beta_", "sym:gamma_")) for t in tail_targets))
        self.assertTrue(all(t.startswith("sym:gamma_") for t in tail_targets if "gamma" in t))
        gamma_tail = {t for t in tail_targets if t.startswith("sym:gamma_")}
        self.assertEqual(len(gamma_tail), 10)
        self.assertEqual(len(out_targets & tail_targets), 0)
        self.assertEqual(len(out_targets | tail_targets), 55)

        # 把 graph.truncated 标为 True 模拟大仓截断快照，验证 /audit 依然靠 sidecar 全量分析
        snap["graph"]["truncated"] = True
        sid = "obs-tail-full-01"
        self._write_obs_snapshot(sid, snap, adj)

        st, _, p = self.api("GET", f"/api/snapshot/{sid}/audit")
        self.assertEqual(st, 200, p)
        d = p["data"]
        self.assertIn("nodes", d)
        by_pair = {(c["a"], c["b"]): c for c in d["cycles"]}
        self.assertIn(("alpha", "gamma"), by_pair, "缺少靠 callsTail 第 41+ 条边才构成的 alpha<->gamma 互调")
        cyc = by_pair[("alpha", "gamma")]
        self.assertEqual(cyc["ab"], 10, "alpha->gamma 10 条 CALLS 应全部来自 callsTail 并完整计数")
        self.assertEqual(cyc["ba"], 2)
        self.assertLessEqual(len(cyc["edges"]), 8)
        ab_ev = [e for e in cyc["edges"] if e["source"] == src_id]
        ba_ev = [e for e in cyc["edges"] if e["target"] == src_id]
        self.assertTrue(ab_ev and ba_ev, f"互调证据必须同时包含两个方向: {cyc['edges']}")
        # alpha <-> beta 45 > 0 但反向为 0，绝不能出现在 cycles
        self.assertNotIn(("alpha", "beta"), by_pair)
        self.assertNotIn(("beta", "alpha"), by_pair)
        # nodes 覆盖全部证据端点
        node_ids = {n["id"] for n in d["nodes"]}
        for group in ("cycles", "hubs", "risks"):
            for item in d[group]:
                self.assertLessEqual(len(item["edges"]), 8)
                for e in item["edges"]:
                    self.assertIn(e["source"], node_ids)
                    self.assertIn(e["target"], node_ids)

    def test_obs_audit_legacy_409_and_small_inline_ok(self):
        # 1) 旧截断快照带无 callsTail 的 sidecar -> 409 提示重新分析，但 /neighbors /search 保持可用
        old_sid = "obs-old-trunc-01"
        old_snap = {
            "schemaVersion": "webui.snapshot.v1", "root": str(self.tmp_root),
            "graph": {
                "truncated": True,
                "nodes": [{"id": "s1", "label": "old_fn", "kind": "symbol", "file": "src/a.rs", "line": 1}],
                "edges": [],
            },
            "explore": {"symbols": [{"id": "s1", "name": "old_fn", "file": "src/a.rs", "line": 1}]},
        }
        old_adj = {
            "s1": {"label": "old_fn", "file": "src/a.rs", "line": 1, "kind": "symbol",
                   "in": [], "out": [[f"t{i}", "calls", 0.9, "r"] for i in range(40)]},
        }
        for i in range(40):
            old_adj[f"t{i}"] = {"label": f"t{i}", "file": "src/b.rs", "line": 1, "kind": "symbol", "in": [], "out": []}
        self._write_obs_snapshot(old_sid, old_snap, old_adj)

        st, _, body = self.api("GET", f"/api/snapshot/{old_sid}/audit")
        self.assertEqual(st, 409, body)
        self.assertIs(body["success"], False)
        self.assertIn("重新分析", (body.get("error", "") + body.get("hint", "")))

        st, _, nb = self.api("GET", f"/api/snapshot/{old_sid}/neighbors?nodeId=s1")
        self.assertEqual(st, 200, nb)
        self.assertTrue(nb["success"])
        st, _, sr = self.api("GET", f"/api/snapshot/{old_sid}/search?q=old_fn")
        self.assertEqual(st, 200, sr)
        self.assertTrue(sr["success"])

        # 1b) 截断快照连 sidecar 都缺失 -> 409
        noside_sid = "obs-noside-trunc-01"
        self._write_obs_snapshot(noside_sid, old_snap)
        st, _, body = self.api("GET", f"/api/snapshot/{noside_sid}/audit")
        self.assertEqual(st, 409, body)

        # 2) 未截断小图无 sidecar -> 照常产出 /audit
        small_sid = "obs-small-inline-01"
        small_nodes = [
            {"id": "m1", "label": "fa", "kind": "symbol", "file": "src/alpha/a.rs", "line": 1, "language": "rust"},
            {"id": "m2", "label": "fb", "kind": "symbol", "file": "src/beta/b.rs", "line": 2, "language": "rust"},
        ]
        small_edges = [
            {"source": "m1", "target": "m2", "kind": "calls", "confidence": 0.95, "reason": "r"},
            {"source": "m2", "target": "m1", "kind": "calls", "confidence": 0.95, "reason": "r"},
        ]
        self._write_obs_snapshot(small_sid, {
            "schemaVersion": "webui.snapshot.v1", "root": str(self.tmp_root),
            "graph": {"nodes": small_nodes, "edges": small_edges, "truncated": False},
        })
        self.assertFalse((self.snapshot_dir / f"{small_sid}.adj.json").exists())
        st, _, body = self.api("GET", f"/api/snapshot/{small_sid}/audit")
        self.assertEqual(st, 200, body)
        self.assertTrue(body["success"])
        self.assertEqual(len(body["data"]["cycles"]), 1)
        self.assertEqual(body["data"]["cycles"][0]["ab"], 1)
        self.assertEqual(body["data"]["cycles"][0]["ba"], 1)

    def test_obs_audit_cycles_hubs_risks_islands_rules(self):
        srv = load_server_module()
        proj = self.tmp_root / "obs-audit-proj"
        proj.mkdir(parents=True, exist_ok=True)
        nodes = []
        edges = []

        def add(nid, mod, fname=None, line=1, lang_ext="rs", ffi=False):
            fp = f"src/{mod}/{fname or (nid.replace(':', '_') + '.' + lang_ext)}"
            nodes.append(self._raw_sym(nid, nid.split(":")[-1], fp, line=line, ffi=ffi))

        # --- 模块互调：alpha <-> beta 真互调；one -> two 单向；假环 import_only <-> rel_only；混合环 mix_a -> mix_b CALLS、反向仅 imports/related ---
        for i in range(6):
            add(f"a:{i}", "alpha", line=i + 1)
            add(f"b:{i}", "beta", line=i + 1)
        # alpha -> beta 5 条（含同文件/跨文件），beta -> alpha 3 条
        for i in range(5):
            edges.append(self._raw_edge(f"a:{i}", f"b:{i}", "CALLS", 0.95, "call-cross-module-resolved"))
        for i in range(3):
            edges.append(self._raw_edge(f"b:{i}", f"a:{(i + 5) % 6}", "CALLS", 0.95, "call-cross-module-resolved"))

        # 单向 C -> D（D 绝不回调 C）
        add("c:0", "oneway_c")
        add("d:0", "oneway_d")
        add("d:1", "oneway_d")
        edges.append(self._raw_edge("c:0", "d:0", "CALLS"))
        edges.append(self._raw_edge("c:0", "d:1", "CALLS"))

        # 纯 imports / related 互相指向 -> 不得形成假环
        add("imp:0", "import_only")
        add("rel:0", "rel_only")
        edges.append(self._raw_edge("imp:0", "rel:0", "IMPORTS", 0.99, "import"))
        edges.append(self._raw_edge("rel:0", "imp:0", "ACCESSES", 0.99, "access"))

        # 单向 CALLS + 反向 IMPORTS / related -> 同样不得形成互调假环
        add("mix:a", "mix_a")
        add("mix:b", "mix_b")
        edges.append(self._raw_edge("mix:a", "mix:b", "CALLS", 0.99, "call-cross-module-resolved"))
        edges.append(self._raw_edge("mix:b", "mix:a", "IMPORTS", 0.99, "import"))
        edges.append(self._raw_edge("mix:b", "mix:a", "ACCESSES", 0.99, "type-ref"))

        # --- 高扇入枢纽：h3 来自 3 个外部模块（同模块重复调用 + 本模块调用）不入榜；h4 来自 4 个外部模块入榜，callerModules 去重 ---
        add("hub:t3", "hubt3")
        add("hub:t4", "hubt4")
        add("hub:self1", "hubt4")
        add("hub:self2", "hubt4")
        add("hub:self3", "hubt3")
        # t3：hubext1/2/3 各 2 个符号调用 -> 3 个外部模块；另有本模块 self3 调用 1 次（仍只 3 个外部模块）
        for m_idx in range(1, 4):
            for k in range(2):
                cid = f"hubcaller:{m_idx}_{k}"
                add(cid, f"hubext{m_idx}")
                edges.append(self._raw_edge(cid, "hub:t3", "CALLS", 0.92, "call-cross-module-resolved"))
        # t4：4 个外部模块各贡献不同数量调用（2/2/2/4 条外部边，其中 hubext1 有同模块多符号重复） -> 恰好 4 个外部模块
        extra_4th = [("hubcaller:4_2", "hubext4"), ("hubcaller:4_3", "hubext4")]
        for cid, mod in [
            ("hubcaller:1_0", "hubext1"), ("hubcaller:1_1", "hubext1"),
            ("hubcaller:2_0", "hubext2"), ("hubcaller:2_1", "hubext2"),
            ("hubcaller:3_0", "hubext3"), ("hubcaller:3_1", "hubext3"),
            ("hubcaller:4_0", "hubext4"), ("hubcaller:4_1", "hubext4"),
            ("hubcaller:1_extra0", "hubext1"), ("hubcaller:1_extra1", "hubext1"), ("hubcaller:1_extra2", "hubext1"),
        ] + extra_4th:
            if not any(n["id"] == cid for n in nodes):
                add(cid, mod)
            edges.append(self._raw_edge(cid, "hub:t4", "CALLS", 0.92, "call-cross-module-resolved"))
        edges.append(self._raw_edge("hub:self1", "hub:t4", "CALLS", 0.99, "call-same-module-resolved"))
        edges.append(self._raw_edge("hub:self2", "hub:t4", "CALLS", 0.99, "call-same-module-resolved"))
        edges.append(self._raw_edge("hub:self3", "hub:t3", "CALLS", 0.99, "call-same-module-resolved"))

        # --- 边界聚集：模块 risk_mod 调用 2 个 FFI（高置信干净 reason）、3 个已知跨语言（.cj 仓颉）、4 条待核对（2 低置信 + 2 heuristic） ---
        for i in range(2):
            add(f"ffi:target{i}", "ffilib", fname=f"bridge{i}.h", line=i + 1, ffi=True)
            edges.append(self._raw_edge(f"risk:{i}", f"ffi:target{i}", "CALLS", 0.95, "call-cross-module-resolved"))
        for i in range(3):
            add(f"cj:target{i}", "cjlib", fname=f"cj_target{i}.cj", line=i + 1)
            edges.append(self._raw_edge(f"risk:x{i}", f"cj:target{i}", "CALLS", 0.96, "call-cross-module-resolved"))
        for i in range(4):
            add(f"rev:target{i}", "revlib", line=i + 1)
        add("risk:0", "risk_mod", line=1)
        add("risk:1", "risk_mod", line=2)
        for i in range(3):
            add(f"risk:x{i}", "risk_mod", line=10 + i)
        edges.append(self._raw_edge("risk:0", "rev:target0", "CALLS", 0.5, "blind-method-name"))
        edges.append(self._raw_edge("risk:1", "rev:target1", "CALLS", 0.6, "ambiguous-candidate"))
        edges.append(self._raw_edge("risk:x0", "rev:target2", "CALLS", 0.95, "method-heuristic-match"))
        edges.append(self._raw_edge("risk:x1", "rev:target3", "CALLS", 0.94, "receiver-heuristic"))

        # --- 疑似孤岛：island_a 有 3 个本地符号且仅内部互调，外部模块入边 0；connected 有来自 alpha 的外部入边 ---
        add("isl:0", "island_a", line=1)
        add("isl:1", "island_a", line=5)
        add("isl:2", "island_a", line=9)
        edges.append(self._raw_edge("isl:0", "isl:1", "CALLS", 0.99, "call-same-module-resolved"))
        edges.append(self._raw_edge("isl:1", "isl:2", "CALLS", 0.99, "call-same-module-resolved"))
        edges.append(self._raw_edge("isl:2", "isl:0", "CALLS", 0.99, "call-same-module-resolved"))

        add("conn:0", "conn_mod", line=1)
        edges.append(self._raw_edge("a:0", "conn:0", "CALLS", 0.99, "call-cross-module-resolved"))

        raw = {
            "language": "rust",
            "summary": {"symbolCount": len(nodes), "sourceFileCount": 30, "nodeCount": len(nodes), "edgeCount": len(edges), "callEdgeCount": 60},
            "graph": {"nodes": nodes, "edges": edges},
        }
        # 同时走内联小图（无 sidecar）与 sidecar 两条路径，结果核心结论必须一致
        snap_inline, _ = srv.distill_full_graph(raw, root=str(proj), language="rust", workspace_mode=False)
        snap_ws, adj_ws = srv.distill_full_graph(raw, root=str(proj), language="rust", workspace_mode=True)

        for idx, (snap, adj, mark_trunc) in enumerate([(snap_inline, None, False), (snap_ws, adj_ws, True)]):
            sid = f"obs-rules-{idx:02d}"
            s_copy = json.loads(json.dumps(snap))
            if mark_trunc:
                s_copy["graph"]["truncated"] = True
            self._write_obs_snapshot(sid, s_copy, adj)
            st, _, p = self.api("GET", f"/api/snapshot/{sid}/audit")
            self.assertEqual(st, 200, p)
            d = p["data"]
            for key in ("nodes", "cycles", "hubs", "risks", "islands"):
                self.assertIsInstance(d[key], list, key)

            # cycles：只有 alpha <-> beta，且 ab/ba 精确，双向证据齐
            pair_set = {(c["a"], c["b"]) for c in d["cycles"]}
            self.assertEqual(pair_set, {("alpha", "beta")}, f"出现假环或漏环: {pair_set}")
            cyc = d["cycles"][0]
            self.assertEqual((cyc["ab"], cyc["ba"]), (5, 3))
            self.assertTrue(any(e["source"].startswith("a:") and e["target"].startswith("b:") for e in cyc["edges"]))
            self.assertTrue(any(e["source"].startswith("b:") and e["target"].startswith("a:") for e in cyc["edges"]))

            # hubs：h3 不入榜，h4 入榜且 callerModules=4（同模块去重、排除本模块内部调用）
            hub_ids = [h["id"] for h in d["hubs"]]
            self.assertNotIn("hub:t3", hub_ids, "3 个外部模块调用不应入榜")
            self.assertIn("hub:t4", hub_ids, "4 个外部模块调用必须入榜")
            h4 = next(h for h in d["hubs"] if h["id"] == "hub:t4")
            self.assertEqual(h4["callerModules"], 4)
            self.assertEqual(h4["fanIn"], 15)  # 2+2+2+2(hubext1..4) + 3(hubext1 extra) + 2(hubext4 追加) = 13 外部边 + 2 本模块边 = 15

            # risks：risk_mod 的 ffi / crossLang / review 可由真实边精确复算
            by_mod_r = {r["module"]: r for r in d["risks"]}
            self.assertIn("risk_mod", by_mod_r)
            r = by_mod_r["risk_mod"]
            self.assertEqual(r["ffi"], 2)
            self.assertEqual(r["crossLang"], 3)
            self.assertEqual(r["review"], 4)
            self.assertLessEqual(len(r["edges"]), 8)

            # islands：island_a 在榜且 symbolCount=3，conn_mod 有外部入边不在榜
            isl_mods = {it["module"]: it for it in d["islands"]}
            self.assertIn("island_a", isl_mods)
            self.assertEqual(isl_mods["island_a"]["symbolCount"], 3)
            self.assertNotIn("conn_mod", isl_mods)
            self.assertIn(isl_mods["island_a"]["nodeId"], {n["id"] for n in d["nodes"]})

    # ── Observability Phase 2: /path + detect-changes impact + module depWeight ──

    @staticmethod
    def _pnode(nid, label=None, fp="src/m.rs", ffi=False):
        return {"id": nid, "label": label or nid, "kind": "symbol", "file": fp, "line": 3, "language": "rust", "ffi": ffi}

    @staticmethod
    def _ped(s, t, conf=0.92):
        return {"source": s, "target": t, "kind": "calls", "confidence": conf, "reason": "call-same-module-resolved"}

    def test_obs_path_target_bfs_cycles_depth_and_errors(self):
        sid = "obs-path-bfs-01"
        nodes = [self._pnode(n) for n in ("A", "M1", "B", "L1", "L2", "X")]
        nodes += [self._pnode(f"D{i}") for i in range(8)]
        edges = [
            self._ped("A", "M1"), self._ped("M1", "B"),
            self._ped("A", "L1"), self._ped("L1", "L2"), self._ped("L2", "B"),
            # 环：A <-> M1 与 L1 <-> L2，B 只向 X 出边，B 不可沿 CALLS 回到 A
            self._ped("M1", "A"), self._ped("L2", "L1"), self._ped("B", "X"),
        ]
        edges += [self._ped(f"D{i}", f"D{i + 1}") for i in range(7)]
        self._write_obs_snapshot(sid, {
            "schemaVersion": "webui.snapshot.v1", "root": str(self.tmp_root), "language": "rust",
            "graph": {"nodes": nodes, "edges": edges, "truncated": False},
        })

        def qp(qs, expect=200):
            st, _, body = self.api("GET", f"/api/snapshot/{sid}/path?{qs}")
            self.assertEqual(st, expect, body)
            return body

        d = qp("from=A&to=B")["data"]
        self.assertEqual(d["mode"], "target")
        self.assertEqual([n["id"] for n in d["nodes"]], ["A", "M1", "B"], "BFS 应选最短 2 跳路径而非 3 跳长路")
        self.assertEqual(len(d["edges"]), 2)
        self.assertEqual((d["edges"][0]["source"], d["edges"][0]["target"]), ("A", "M1"))
        self.assertEqual((d["edges"][1]["source"], d["edges"][1]["target"]), ("M1", "B"))
        for n in d["nodes"]:
            for k in ("id", "label", "kind", "file", "line", "language", "ffi"):
                self.assertIn(k, n)
        for e in d["edges"]:
            for k in ("source", "target", "kind", "confidence", "reason"):
                self.assertIn(k, e)
            self.assertEqual(e["kind"], "calls")

        # 含环不死循环（A -> L1 -> L2 为 2 跳，环边 M1->A / L2->L1 不导致死循环）
        d_cycle = qp("from=A&to=L2")["data"]
        self.assertEqual(d_cycle["mode"], "target")
        self.assertEqual([n["id"] for n in d_cycle["nodes"]], ["A", "L1", "L2"])
        self.assertEqual(len(d_cycle["edges"]), 2)

        # 同端点返回单节点
        d_same = qp("from=A&to=A")["data"]
        self.assertEqual(d_same["mode"], "target")
        self.assertEqual([n["id"] for n in d_same["nodes"]], ["A"])
        self.assertEqual(d_same["edges"], [])

        # 方向相反无解：200 + mode null + 空数组
        d_rev = qp("from=B&to=A")["data"]
        self.assertEqual(d_rev, {"mode": None, "nodes": [], "edges": []})

        # 深度超限（默认 6、maxDepth 上限 6、显式 maxDepth=3 限制）
        self.assertIsNone(qp("from=D0&to=D7")["data"]["mode"])
        self.assertIsNone(qp("from=D0&to=D7&maxDepth=50")["data"]["mode"])
        self.assertIsNone(qp("from=D0&to=D4&maxDepth=3")["data"]["mode"])
        d6 = qp("from=D0&to=D6")["data"]
        self.assertEqual(d6["mode"], "target")
        self.assertEqual(len(d6["nodes"]), 7)
        self.assertEqual(len(d6["edges"]), 6)

        # 未知 from / to 返回 404；缺 from 返回 400；未知快照 404
        qp("from=missing&to=B", expect=404)
        qp("from=A&to=missing", expect=404)
        qp("to=B", expect=400)
        st, _, _ = self.api("GET", "/api/snapshot/obs-path-nope/path?from=A&to=B")
        self.assertEqual(st, 404)

        # 旧截断快照缺完整索引 -> 409 提示重新分析
        old_sid = "obs-path-old409"
        old_adj = {
            "s1": {"label": "s1", "file": "src/a.rs", "line": 1, "kind": "symbol", "in": [], "out": [["s2", "calls", 0.9, "r"]]},
            "s2": {"label": "s2", "file": "src/a.rs", "line": 2, "kind": "symbol", "in": [], "out": []},
        }
        self._write_obs_snapshot(old_sid, {
            "schemaVersion": "webui.snapshot.v1", "root": str(self.tmp_root),
            "graph": {"truncated": True, "nodes": [], "edges": []},
        }, old_adj)
        st, _, body = self.api("GET", f"/api/snapshot/{old_sid}/path?from=s1&to=s2")
        self.assertEqual(st, 409, body)
        self.assertIn("重新分析", body.get("error", "") + body.get("hint", ""))

    def test_obs_path_from_only_entry_tiebreak_and_ffi(self):
        sid = "obs-path-entry-01"
        nodes = [
            self._pnode("s_entry", "app_start", "src/main.rs"),
            self._pnode("mid_e", "mid_e"), self._pnode("from_node", "from_node"),
            self._pnode("zero_in", "zero_in_decoy"),
            self._pnode("ffi_mid", "ffi_mid"), self._pnode("ffi_leaf", "ffi_leaf", fp="include/ffi.h", ffi=True),
            self._pnode("em1", "em1"), self._pnode("em2", "em2"), self._pnode("e1_entry", "e1_entry"),
            self._pnode("from_ffi", "from_ffi"), self._pnode("ffi_near", "ffi_near", fp="include/near.h", ffi=True),
            self._pnode("m_node", "main"), self._pnode("mm", "mm"), self._pnode("mf", "mf"),
            self._pnode("deep_iso", "deep_iso"), self._pnode("ep_deep", "deep_entry_fn"),
        ]
        nodes += [self._pnode(f"q{i}") for i in range(1, 8)]
        edges = [
            self._ped("s_entry", "mid_e"), self._ped("mid_e", "from_node"),
            self._ped("zero_in", "from_node"),
            self._ped("from_node", "ffi_mid"), self._ped("ffi_mid", "ffi_leaf"),
            self._ped("e1_entry", "em1"), self._ped("em1", "em2"), self._ped("em2", "from_ffi"),
            self._ped("from_ffi", "ffi_near"),
            self._ped("m_node", "mm"), self._ped("mm", "mf"), self._ped("ep_deep", "q1"),
        ]
        edges += [self._ped(f"q{i}", f"q{i + 1}") for i in range(1, 7)]
        self._write_obs_snapshot(sid, {
            "schemaVersion": "webui.snapshot.v1", "root": str(self.tmp_root), "language": "rust",
            "insights": {"entryPoints": [{"id": "s_entry", "name": "app_start", "file": "src/main.rs"},
                                        {"id": "e1_entry", "name": "e1_entry", "file": "src/m.rs"},
                                        {"id": "ep_deep", "name": "deep_entry_fn", "file": "src/m.rs"}]},
            "graph": {"nodes": nodes, "edges": edges, "truncated": False},
        })

        def get_from_only(fid, extra=""):
            st, _, body = self.api("GET", f"/api/snapshot/{sid}/path?from={fid}{extra}")
            self.assertEqual(st, 200, body)
            self.assertTrue(body["success"], body)
            return body["data"]

        # 入口 2 跳 vs FFI 2 跳：同深度优先入口；且零入边 zero_in（1 跳）绝不被误判为入口
        d1 = get_from_only("from_node")
        self.assertEqual(d1["mode"], "entry")
        self.assertEqual([n["id"] for n in d1["nodes"]], ["s_entry", "mid_e", "from_node"])
        self.assertEqual([(e["source"], e["target"]) for e in d1["edges"]],
                         [("s_entry", "mid_e"), ("mid_e", "from_node")])

        # 入口 3 跳 vs FFI 1 跳：FFI 更近 -> mode ffi，正向调用方向
        d2 = get_from_only("from_ffi")
        self.assertEqual(d2["mode"], "ffi")
        self.assertEqual([n["id"] for n in d2["nodes"]], ["from_ffi", "ffi_near"])
        self.assertEqual([(e["source"], e["target"]) for e in d2["edges"]], [("from_ffi", "ffi_near")])

        # 真实 main 符号（不在 entryPoints 内）也作为入口候选
        d3 = get_from_only("mf")
        self.assertEqual(d3["mode"], "entry")
        self.assertEqual([n["id"] for n in d3["nodes"]], ["m_node", "mm", "mf"])

        # 最近入口距离 7 跳（> 上限 6）且无 FFI 可达 -> mode null，不返回部分路径
        self.assertEqual(get_from_only("q7", "&maxDepth=50"), {"mode": None, "nodes": [], "edges": []})

    def test_obs_detect_changes_impact_two_hop_null_clean_and_legacy(self):
        proj = self.tmp_root / "obs-dc-impact-proj"
        (proj / "src").mkdir(parents=True, exist_ok=True)
        proj.mkdir(parents=True, exist_ok=True)

        def git(*args):
            r = subprocess.run(["git", *args], cwd=str(proj), capture_output=True, text=True)
            self.assertEqual(r.returncode, 0, f"git {args} failed: {r.stderr}")

        git("init")
        git("config", "user.email", "obs@test.local")
        git("config", "user.name", "Obs Test")
        (proj / "Cargo.toml").write_text('[package]\nname = "obsdcproj"\nversion = "0.1.0"\n', encoding="utf-8")

        def write_src(a, b, c):
            txt = "\n\n\n\n".join([
                f"pub fn base_fn() -> i32 {{ {a} }}",
                f"pub fn other_fn() -> i32 {{ {b} }}",
                f"pub fn unmapped_fn() -> i32 {{ {c} }}",
            ]) + "\n"
            (proj / "src" / "lib.rs").write_text(txt, encoding="utf-8")

        write_src(1, 2, 3)
        git("add", ".")
        git("commit", "-m", "init")
        write_src(11, 22, 33)

        nodes = [
            self._pnode("n_base", "base_fn", "src/lib.rs"),
            self._pnode("n_other", "other_fn", "src/lib.rs"),
            self._pnode("n_c1", "caller_one", "src/c1.rs"),
            self._pnode("n_c2", "caller_two", "src/c2.rs"),
            self._pnode("n_d", "caller_diamond", "src/d.rs"),
            self._pnode("n_shared", "shared_two_hop", "src/sh.rs"),
            self._pnode("n_deep", "three_hop", "src/deep.rs"),
        ]
        edges = [
            self._ped("n_c1", "n_base"),
            self._ped("n_c2", "n_base"), self._ped("n_c2", "n_other"),
            self._ped("n_d", "n_base"), self._ped("n_d", "n_c1"),
            self._ped("n_shared", "n_c1"), self._ped("n_shared", "n_c2"),
            self._ped("n_deep", "n_shared"),
        ]
        sid = "obs-dc-imp-snap01"
        self._write_obs_snapshot(sid, {
            "schemaVersion": "webui.snapshot.v1", "root": str(proj), "language": "rust",
            "graph": {"nodes": nodes, "edges": edges, "truncated": False},
        })

        st, _, body = self.api("POST", "/api/detect-changes", {
            "root": str(proj), "language": "rust", "scope": "all", "snapshotId": sid,
        })
        self.assertEqual(st, 200, body)
        d = body["data"]
        for k in ("risk", "changedFiles", "changedSymbols", "reviewChecklist"):
            self.assertIn(k, d)
        cs = d["changedSymbols"]
        self.assertEqual({c["name"] for c in cs}, {"base_fn", "other_fn", "unmapped_fn"})
        imp = d["impact"]
        self.assertIsInstance(imp, dict)
        self.assertEqual(len(imp["matchedIds"]), len(cs))
        for idx, c in enumerate(cs):
            if c["name"] == "base_fn":
                self.assertEqual(imp["matchedIds"][idx], "n_base")
            elif c["name"] == "other_fn":
                self.assertEqual(imp["matchedIds"][idx], "n_other")
            else:
                self.assertIsNone(imp["matchedIds"][idx], "未映射进快照的符号必须保留 null")

        self.assertEqual(set(imp["hop1"]), {"n_c1", "n_c2", "n_d"})
        self.assertEqual(len(imp["hop1"]), 3, "多起点共享调用方 c2 与两跳可达的 n_d 都只能在 hop1 出现一次")
        self.assertEqual(imp["hop2"], ["n_shared"], "n_deep 距起点 3 跳不应进入 hop2，n_shared 两路径只出现一次")

        real_pairs = {(e["source"], e["target"]) for e in edges}
        got_pairs = {(e["source"], e["target"]) for e in imp["edges"]}
        self.assertTrue(got_pairs, "impact 应包含真实入边")
        self.assertTrue(got_pairs.issubset(real_pairs), f"出现虚构或反向边: {got_pairs - real_pairs}")
        self.assertIn(("n_c1", "n_base"), got_pairs)
        self.assertNotIn(("n_base", "n_c1"), got_pairs)
        node_ids = [n["id"] for n in imp["nodes"]]
        self.assertEqual(len(node_ids), len(set(node_ids)))
        self.assertTrue({"n_base", "n_other", "n_c1", "n_c2", "n_d", "n_shared"}.issubset(set(node_ids)))

        # 工作区语言 workspace 发送 CLI 前转 auto，仍可正常返回 impact
        st_ws, _, b_ws = self.api("POST", "/api/detect-changes", {
            "root": str(proj), "language": "workspace", "scope": "all", "snapshotId": sid,
        })
        self.assertEqual(st_ws, 200, b_ws)
        self.assertIsInstance(b_ws["data"]["impact"], dict)

        # 快照根与 Git 根不一致 -> 400；snapshotId 不存在 -> 404
        other_sid = "obs-dc-imp-otherroot"
        self._write_obs_snapshot(other_sid, {
            "schemaVersion": "webui.snapshot.v1", "root": str(self.tmp_root),
            "graph": {"nodes": [], "edges": [], "truncated": False},
        })
        st_mis, _, b_mis = self.api("POST", "/api/detect-changes", {
            "root": str(proj), "language": "rust", "scope": "all", "snapshotId": other_sid,
        })
        self.assertEqual(st_mis, 400, b_mis)
        st_nf, _, _ = self.api("POST", "/api/detect-changes", {
            "root": str(proj), "language": "rust", "scope": "all", "snapshotId": "obs-dc-no-such-sid",
        })
        self.assertEqual(st_nf, 404)

        # 无完整索引（截断且无 sidecar）-> impact 为 null，仍返回真实 CLI 审查结果
        trunc_sid = "obs-dc-imp-trunc"
        self._write_obs_snapshot(trunc_sid, {
            "schemaVersion": "webui.snapshot.v1", "root": str(proj), "language": "rust",
            "graph": {"nodes": nodes[:2], "edges": edges[:2], "truncated": True},
        })
        st_tr, _, b_tr = self.api("POST", "/api/detect-changes", {
            "root": str(proj), "language": "rust", "scope": "all", "snapshotId": trunc_sid,
        })
        self.assertEqual(st_tr, 200, b_tr)
        self.assertIsNone(b_tr["data"]["impact"])
        self.assertGreater(len(b_tr["data"]["changedSymbols"]), 0)

        # 干净工作区：impact 返回空集合对象，CLI 显示 0 改动
        git("add", ".")
        git("commit", "-m", "apply")
        st_cl, _, b_cl = self.api("POST", "/api/detect-changes", {
            "root": str(proj), "language": "rust", "scope": "all", "snapshotId": sid,
        })
        self.assertEqual(st_cl, 200, b_cl)
        imp_cl = b_cl["data"]["impact"]
        self.assertIsInstance(imp_cl, dict)
        for k in ("matchedIds", "hop1", "hop2", "nodes", "edges"):
            self.assertEqual(imp_cl[k], [])

        # 无 snapshotId：100% 旧契约，不新增 impact 字段
        st_old, _, b_old = self.api("POST", "/api/detect-changes", {
            "root": str(proj), "language": "rust", "scope": "all",
        })
        self.assertEqual(st_old, 200, b_old)
        self.assertNotIn("impact", b_old["data"])

    def test_obs_module_transitive_dependents_manifest_depends(self):
        srv = load_server_module()
        ws = self.tmp_root / "obs-dep-ws"
        for sub in ("App", "Mid", "Core"):
            (ws / sub / "src").mkdir(parents=True, exist_ok=True)
        # App (cjpm.toml) 依赖 Mid；Mid (Cargo.toml) 通过 path + 依赖名依赖 Core；Core 提供 package.json
        (ws / "App" / "cjpm.toml").write_text('name = "App"\nversion = "0.1.0"\n\n[dependencies]\nMid = "0.1.0"\n', encoding="utf-8")
        (ws / "Mid" / "Cargo.toml").write_text(
            '[package]\nname = "Mid"\nversion = "0.1.0"\n\n[dependencies]\nCore = { path = "../Core", version = "0.1.0" }\n',
            encoding="utf-8",
        )
        (ws / "Core" / "package.json").write_text('{"name":"Core","version":"0.1.0"}\n', encoding="utf-8")

        # 跨项目依赖只通过 manifest 建立（graph 内仅有 Core 模块内部互调），验证 manifest depends 参与反向 BFS
        nodes = [
            self._raw_sym("app_fn", "runApp", "App/src/main.cj", line=1),
            self._raw_sym("mid_fn", "runMid", "Mid/src/lib.rs", line=1),
            self._raw_sym("core_a", "coreApi", "Core/src/lib.cj", line=1),
            self._raw_sym("core_b", "coreInternal", "Core/src/lib.cj", line=5),
        ]
        edges = [self._raw_edge("core_a", "core_b", "CALLS", 0.95, "call-same-module-resolved")]
        raw = {
            "language": "cangjie",
            "summary": {"symbolCount": 4, "sourceFileCount": 4, "nodeCount": 4, "edgeCount": 1, "callEdgeCount": 1},
            "graph": {"nodes": nodes, "edges": edges},
        }
        snap, adj = srv.distill_full_graph(raw, root=str(ws), language="workspace", workspace_mode=True)
        self.assertTrue(snap["workspaceMode"])
        self.assertIsNotNone(adj)
        mg = snap["moduleGraph"]
        mods = {m["id"]: m for m in mg["modules"]}
        for m in ("App", "Mid", "Core"):
            self.assertIn(m, mods, f"缺少模块 {m}: {list(mods)}")

        core, mid, app = mods["Core"], mods["Mid"], mods["App"]
        self.assertEqual(core["directDependents"], 1)
        self.assertEqual(core["transitiveDependents"], 2)
        self.assertEqual(mid["directDependents"], 1)
        self.assertEqual(mid["transitiveDependents"], 1)
        self.assertEqual(app["directDependents"], 0)
        self.assertEqual(app["transitiveDependents"], 0)
        self.assertGreater(core["depWeight"], mid["depWeight"])
        self.assertGreater(mid["depWeight"], app["depWeight"])
        self.assertEqual(app["depWeight"], 0.0)
        self.assertLessEqual(core["depWeight"], 1.0)

        dep_edges = [e for e in mg["edges"] if e.get("kind") == "depends"]
        dep_pairs = {(e["source"], e["target"]) for e in dep_edges}
        self.assertTrue({("App", "Mid"), ("Mid", "Core")}.issubset(dep_pairs), f"缺少 depends 边: {dep_edges}")
        for e in dep_edges:
            self.assertIn("depends", e.get("kinds", []))

        g_nodes = {n["id"]: n for n in snap["graph"]["nodes"]}
        self.assertEqual(g_nodes["core_a"]["depWeight"], core["depWeight"])
        self.assertEqual(g_nodes["core_a"]["transitiveDependents"], 2)
        self.assertIn("importance", g_nodes["core_a"])

        # 另验证纯跨模块 calls/imports 边构建的模块依赖图（无 manifest）同样给出传递反向依赖梯度
        raw2 = {
            "language": "rust",
            "graph": {
                "nodes": [
                    self._raw_sym("za", "fa", "src/mod_a/a.rs", line=1),
                    self._raw_sym("yb", "fb", "src/mod_b/b.rs", line=1),
                    self._raw_sym("xc", "fc", "src/mod_c/c.rs", line=1),
                ],
                "edges": [
                    self._raw_edge("yb", "za", "IMPORTS", 0.99, "import"),
                    self._raw_edge("xc", "yb", "CALLS", 0.9, "call-cross-module-resolved"),
                ],
            },
        }
        snap2, _ = srv.distill_full_graph(raw2, root="", language="rust", workspace_mode=False)
        m2 = {m["id"]: m for m in snap2["moduleGraph"]["modules"]}
        self.assertEqual(m2["mod_a"]["directDependents"], 1)
        self.assertEqual(m2["mod_a"]["transitiveDependents"], 2)
        self.assertEqual(m2["mod_b"]["transitiveDependents"], 1)
        self.assertEqual(m2["mod_c"]["transitiveDependents"], 0)
        self.assertGreater(m2["mod_a"]["depWeight"], m2["mod_b"]["depWeight"])
        self.assertGreater(m2["mod_b"]["depWeight"], m2["mod_c"]["depWeight"])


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
