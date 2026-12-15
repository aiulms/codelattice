"""独立进程验证 detect-changes。只在临时副本建立 Git 基线。"""
from collections import Counter
import json
import os
from pathlib import Path
import shutil
import subprocess as sp
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
BIN = ROOT / "target/dev-queries/codelattice"


class Workspace(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        home = Path(temp.name).resolve()
        self.env = dict(os.environ, HOME=str(home), CODELATTICE_CACHE_DIR=str(home / "cache"))
        for key in ("GIT_INDEX_FILE", "GIT_DIR", "GIT_WORK_TREE", "CODELATTICE_CACHE"):
            self.env.pop(key, None)
        self.root = home / "testrepo"
        self.root.mkdir()
        self.git("init", "-q")

    def git(self, *args):
        sp.run(["git", *args], cwd=self.root, env=self.env, check=True)

    def packages(self):
        shutil.copytree(ROOT / "fixtures/dev-queries/packages", self.root, dirs_exist_ok=True)

    def write(self, file, body):
        path = self.root / file
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(body + "\n")

    def check(self, files, direct, language="cangjie", repeats=4):
        # 未修改的清单和同级文件属于样本基线，不能从未跟踪的工作目录借用。
        baseline = [str(p.relative_to(self.root)) for p in self.root.rglob("*")
                    if p.is_file() and ".git" not in p.parts and str(p.relative_to(self.root)) not in files]
        if baseline:
            self.git("add", "--", *baseline)
            self.git("-c","user.name=Fixture","-c","user.email=test@example.invalid","commit","-qm","baseline")
        self.git("add", "--", *files)
        checked = []
        for strict in (False, True):
            with self.subTest(strict=strict):
                cmd = [BIN, "detect-changes", "--root", self.root, "--language", language,
                       "--scope", "staged", "--compact"]
                if strict:
                    cmd.append("--strict-workspace")
                runs = [json.loads(sp.check_output(cmd, env=self.env, stderr=sp.PIPE, timeout=30))
                        for _ in range(repeats)]
                counts = Counter(d["workspaceImpactSummary"]["directProjectCount"] for d in runs)
                if repeats == 12:
                    print("strict" if strict else "daily", files, dict(counts))
                self.assertEqual(counts, {len(direct): repeats})
                first = runs[0]
                for d in runs[1:]:
                    for key in ("fileOwners", "affectedProjects", "affectedWorkspaceEdges",
                                "workspaceImpactSummary", "unsupportedBoundaryHits", "crossProjectRisk"):
                        self.assertEqual(d[key], first[key], key)
                projects = first["affectedProjects"]
                summary = first["workspaceImpactSummary"]
                self.assertEqual(summary["reportedProjectCount"], len(projects))
                self.assertEqual(summary["rawAffectedProjectCount"], len(projects)+summary["suppressedProjectCount"])
                self.assertEqual(len({p["nodeId"] for p in projects}), len(projects))
                self.assertEqual({p["nodeId"] for p in projects if p["impactGroup"] == "direct"}, direct)
                for p in projects:
                    if p["nodeId"] in direct:
                        self.assertEqual((p["distance"], p["confidence"], p["changeType"]), (0, 1, "direct"))
                weak = [e for e in first["affectedWorkspaceEdges"] if e["kind"] == "adjacent_to"]
                if not strict:
                    self.assertFalse(weak)
                for e in weak:
                    self.assertLess(e["source"], e["target"])
                    self.assertEqual(e["confidence"], .35)
                checked.append(first)
        return checked

    def test_two_members(self):
        self.packages()
        files = ["alpha/src/main.cj", "beta/src/main.cj"]
        for d in self.check(files, {"project:alpha", "project:beta"}, repeats=12):
            self.assertEqual({o["projectId"] for o in d["fileOwners"]}, {"project:alpha", "project:beta"})

    def test_reverse_and_duplicate(self):
        self.packages()
        self.write("beta/src/another.cj", "package beta\npublic func two(): Unit {}")
        for d in self.check(["beta/src/main.cj", "beta/src/another.cj", "alpha/src/main.cj"],
                            {"project:alpha", "project:beta"}):
            self.assertEqual(len(d["fileOwners"]), 3)

    def test_one_member(self):
        self.packages()
        for d in self.check(["alpha/src/main.cj"], {"project:alpha"}):
            for p in d["affectedProjects"]:
                if p["nodeId"] == "project:beta":
                    self.assertEqual(p["impactGroup"], "lowConfidence")

    def test_area(self):
        self.packages()
        for name in ["foo", "bar"]:
            self.write(f"beta/src/subdir/{name}.cj", f"package beta.subdir\npublic func {name}(): Unit {{}}")
        for d in self.check(["beta/src/subdir/foo.cj"], {"project:beta"}):
            self.assertEqual(d["fileOwners"][0]["ownerNodeId"], "project:beta")

    def test_no_manifest(self):
        for name in ["foo", "bar"]:
            self.write(f"code/{name}.rs", f"pub fn {name}() {{}}")
        for d in self.check(["code/foo.rs"], set(), "rust"):
            self.assertEqual(d["fileOwners"][0]["ownerNodeId"], "source_area:code")
            self.assertEqual(d["fileOwners"][0]["ownerKind"], "source_area")

    def test_nested_manifest(self):
        for prefix in ["", "child/", "child/inner/"]:
            self.write(prefix+"Cargo.toml", '[package]\nname="demo"\nversion="0.1.0"')
        for name in ["foo", "bar"]:
            self.write(f"child/inner/src/{name}.rs", f"pub fn {name}() {{}}")
        for d in self.check(["child/inner/src/foo.rs"], {"project:child:inner"}, "rust"):
            self.assertEqual(d["fileOwners"][0]["projectId"], "project:child:inner")

    def test_script_config(self):
        self.packages()
        self.write("scripts/build.sh", "#!/bin/sh\ncd alpha")
        self.write(".github/workflows/build.yml", "name: build")
        for d in self.check(["scripts/build.sh", ".github/workflows/build.yml"], set()):
            self.assertEqual({o["ownerKind"] for o in d["fileOwners"]}, {"script", "config"})


if __name__ == "__main__":
    unittest.main()
