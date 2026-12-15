"""纯删除只允许命中跨过删除缝隙的幸存声明。"""
import json
import os
from pathlib import Path
import runpy
import subprocess as sp
import tempfile

ROOT = Path(__file__).resolve().parents[1]
BIN = ROOT / "target/dev-queries/codelattice"
session = runpy.run_path(str(ROOT/"scripts/codelattice-mcp-memory-smoke.py"))["session"]


def run(lang, home):
    repo = home / lang
    (repo / "src").mkdir(parents=True)
    env = dict(os.environ, HOME=str(home), CODELATTICE_CACHE_DIR=str(home/"cache"))
    def git(*args):
        sp.check_call(["git", "-C", repo, *args], env=env)
    git("init", "-q")
    cj = lang == "cangjie"
    (repo / ("cjpm.toml" if cj else "Cargo.toml")).write_text('[package]\nname="demo"\nversion="0.1.0"\n')
    path = repo / ("src/main.cj" if cj else "src/lib.rs")
    lines = (["package demo", "// before", "public func stay(): Int64 {", "    quiet()",
              "    let x = 1", "    quiet()", "    return x", "}", "// after",
              "func quiet(): Unit {}", "func tail(): Unit {}"] if cj else
             ["// rust", "// before", "pub fn stay()->i32 {", "    quiet();",
              "    let x = 1;", "    quiet();", "    x", "}", "// after",
              "fn quiet() {}", "fn tail() {}"])
    def write(skip):
        path.write_text("".join(line+"\n" for i,line in enumerate(lines) if i not in skip))
    write(set())
    git("add",".")
    git("-c","user.name=Fixture","-c","user.email=test@example.invalid","commit","-qm","base")
    with session(BIN,home) as (call,_,_):
        for skip in [{3},{10},{3,10},{1,8},{3,5},{1,3,5,8,10}]:
            write(set())
            git("add",".")
            write(skip)
            for mode in ["unstaged","staged"]:
                if mode=="staged":
                    git("add",".")
                cli = json.loads(sp.check_output([BIN,"detect-changes","--root",repo,
                                  "--language",lang,"--scope",mode],env=env))
                mcp = call("changed_symbols",root=str(repo),language=lang,diffMode=mode)
                inside = len(skip & {3,5})
                for result in [cli,mcp]:
                    actual = [(s["name"],s["hunkCount"]) for s in result["changedSymbols"]]
                    assert actual == ([("stay",inside)] if inside else []), (lang,mode,skip,actual)
                    assert len(result["unknownHunks"]) == len(skip)-inside, (skip,result["unknownHunks"])
    print(lang,"6 cases x 2 modes x 2 paths OK")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp:
        for lang in ("rust","cangjie"):
            run(lang,Path(tmp).resolve())
