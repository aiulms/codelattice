"""隔离 Git、HOME、持久缓存。比较完整身份、行号和调用边。"""
import json
import os
from pathlib import Path
import runpy
import shutil
import subprocess as sp
import tempfile
import time
import unittest

ROOT = Path(__file__).resolve().parents[1]
BIN = ROOT / "target/dev-queries/codelattice"
HARNESS = runpy.run_path(str(ROOT / "scripts/codelattice-mcp-memory-smoke.py"))
BEFORE = "pub fn before() -> u64 { 1 }\n"
AFTER = "pub fn after_update() -> u64 { 2 }\npub fn add_new() -> u64 { after_update() }\n"
EXTRA = "pub fn extra_fn()->i32 { 42 }\n"


def symbols(data):
    return sorted((x["file"], x["id"], x["line"], x["lineEnd"], x["callerCount"])
                  for x in data["changedSymbols"])


class MixedCache(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.home = Path(tmp.name).resolve()
        self.env = dict(os.environ, HOME=str(self.home), CODELATTICE_CACHE_DIR=str(self.home / "cache"))
        for key in ("CODELATTICE_CACHE", "GIT_INDEX_FILE", "GIT_DIR", "GIT_WORK_TREE"):
            self.env.pop(key, None)
        self.root = self.home / "sample"
        self.src = self.root / "src"
        self.src.mkdir(parents=True)
        self.args = dict(root=str(self.root), language="rust")
        (self.root / "Cargo.toml").write_text('[package]\nname="sample_check"\nversion="0.1.0"\nedition="2021"\n')
        self.git("init", "-q")
        # Rust 模块解析必须能从暂存区本身读到清单。
        self.git("add", "Cargo.toml")

    def git(self, *args):
        sp.run(["git", *args], cwd=self.root, env=self.env, check=True)

    def write(self, text, module=None):
        for file in self.src.glob("*.rs"):
            if file.stem not in ("lib", module):
                file.unlink()
        if module:
            (self.src / (module + ".rs")).write_text(EXTRA.replace("extra_fn", module + "_fn"))
            text = f"pub mod {module};\n" + text
        (self.src / "lib.rs").write_text(text)
        self.git("add", "-A", "--", "src")

    def review(self, compact=False, clean=False):
        cmd = [BIN, "detect-changes", "--root", self.root, "--language", "rust", "--scope", "staged", "--limit", "500"]
        env = dict(self.env)
        if clean:
            env["CODELATTICE_CACHE"] = "off"
        return symbols(json.loads(sp.check_output(cmd + (["--compact"] if compact else []),
                                                  env=env, stderr=sp.PIPE, timeout=60)))

    def compare(self, old, new):
        self.write(BEFORE, old)
        self.assertTrue(any(x[1].endswith("::before") for x in self.review()))
        self.write(AFTER, new)
        expected = self.review(clean=True)
        names = {x[1].split("::")[-1] for x in expected}
        self.assertEqual(names, {"after_update", "add_new"} | ({new, new+"_fn"} if new else set()))
        for compact in (False, True):
            with self.subTest(compact=compact):
                self.assertEqual(self.review(compact), expected)

    def test_added_modified(self):
        self.compare(None, "extra")

    def test_removed_modified(self):
        self.compare("extra", None)

    def test_all_three(self):
        self.compare("extra", "other")

    def test_memory_restore(self):
        self.write(BEFORE+"pub fn add_new() -> u64 { before() }\n")
        with HARNESS["session"](BIN, self.home) as (call, _, _):
            self.assertEqual(call("calls_from", symbol="add_new", **self.args)["edges"][0]["targetName"], "before")
            for module in ("extra", "other", None, "extra"):
                self.write(AFTER, module)
                hit = call("calls_from", symbol="add_new", **self.args)
                self.assertEqual([e["targetName"] for e in hit["edges"]], ["after_update"])
                self.assertEqual(hit["freshness"], "fresh_snapshot")
                self.assertFalse(call("symbol_search", query="before", **self.args)["matches"])
                result = call("changed_symbols", diffMode="staged", **self.args)
                self.assertEqual(symbols(result), self.review(clean=True))
        with HARNESS["session"](BIN, self.home) as (call, _, _):
            result = call("changed_symbols", diffMode="staged", **self.args)
            self.assertEqual(result["cacheLayer"], "persistent")
            self.assertEqual(symbols(result), self.review(clean=True))

    def test_restart_rename(self):
        self.write(BEFORE, "extra")
        self.review()
        (self.src / "extra.rs").rename(self.src / "renamed.rs")
        # lib.rs 未跟随移动，不能继续声称旧 extra_fn 可见。
        self.git("add", "-A", "--", "src")
        with HARNESS["session"](BIN, self.home) as (call, _, _):
            hit = call("symbol_search", query="extra_fn", **self.args)
            self.assertEqual(hit["freshness"], "fresh_snapshot")
            self.assertNotIn("src/extra.rs", str(hit["matches"]))
            self.assertEqual(symbols(call("changed_symbols", diffMode="staged", **self.args)), self.review(clean=True))

    def test_review_after_single_delta(self):
        self.write(BEFORE)
        with HARNESS["session"](BIN, self.home) as (call, _, _):
            call("project_overview", **self.args)
            self.write(AFTER)
            delta = call("symbol_search", query="after_update", **self.args)
            self.assertIn("delta", delta["freshness"])
            hit = call("changed_symbols", diffMode="staged", **self.args)
            self.assertEqual(hit["freshness"], "fresh_snapshot")
            self.assertEqual(symbols(hit), self.review(clean=True))

    def test_restart_modified_and_added(self):
        self.write(BEFORE + "pub fn add_new() -> u64 { before() }\n")
        # 工作树旧缓存必须由工作树查询预热，暂存视图有单独的缓存身份。
        with HARNESS["session"](BIN, self.home) as (call, _, _):
            call("project_overview", **self.args)
        self.write(AFTER, "extra")
        with HARNESS["session"](BIN, self.home) as (call, _, _):
            hit = call("calls_from", symbol="add_new", **self.args)
            self.assertEqual([edge["targetName"] for edge in hit["edges"]], ["after_update"])
            self.assertEqual(hit["freshness"], "fresh_snapshot")
            self.assertEqual(hit["staleReason"], "mixed_file_changes")
            self.assertFalse(call("symbol_search", query="before", **self.args)["matches"])

    def test_large_mixed_job(self):
        self.write(BEFORE)
        for i in range(501):
            (self.src / f"sub{i}.rs").write_text(f"pub fn helper{i}() {{}}\n")
        with HARNESS["session"](BIN, self.home) as (call, _, _):
            HARNESS["job"](call, self.args)
            (self.src / "extra.rs").write_text(EXTRA)
            (self.src / "lib.rs").write_text("pub mod extra;\n" + AFTER)
            before = call("cache_status")["memory"]["totalMisses"]
            reply = call("symbol", mode="search", query="after_update", compact=True, **self.args)
            self.assertEqual(reply.get("status"), "analyzing", str(reply)[:400])
            self.assertEqual(reply["cacheProbe"]["staleReason"], "mixed_file_changes")
            self.assertEqual(call("cache_status")["memory"]["totalMisses"], before)
            for _ in range(60):
                job = call("project", mode="job_status", jobId=reply["jobId"])
                if job["status"] not in ("queued", "running"):
                    break
                time.sleep(.25)
            self.assertEqual(job["status"], "succeeded")
            hit = call("calls_from", symbol="add_new", **self.args)
            self.assertEqual(hit["cacheLayer"], "memory")
            self.assertEqual([edge["targetName"] for edge in hit["edges"]], ["after_update"])

    def test_cangjie(self):
        root = shutil.copytree(ROOT / "fixtures/cangjie/platform-save", self.home / "cj")
        args = dict(root=str(root), language="cangjie")
        with HARNESS["session"](BIN, self.home) as (call, _, _):
            call("project_overview", **args)
            (root / "src/main.cj").write_text("package sample\nfunc newCaller(): Unit { newTarget() }\n")
            (root / "src/new.cj").write_text("package sample\npublic func newTarget(): Unit {}\n")
            hit = call("calls_from", symbol="newCaller", **args)
            self.assertEqual(hit["freshness"], "fresh_snapshot")
            self.assertEqual([e["targetName"] for e in hit["edges"]], ["newTarget"])


if __name__ == "__main__":
    unittest.main()
