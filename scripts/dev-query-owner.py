"""隔离 stdio 反例。只用自造文件，不运行目标项目。"""
from pathlib import Path
import runpy
import subprocess
import tempfile

helpers = runpy.run_path(str(Path(__file__).with_name("dev-query-multilang.py")))
client, sample = helpers["client"], helpers["sample"]


def review(home, lang):
    p = sample(home, lang)
    root = Path(p["root"])
    for ext in ("m", "h", "inc"):
        (root / f"part.{ext}").write_text("int count(void);\n")

    def git(*args):
        subprocess.check_call(["git", "-C", root, *args])

    git("init", "-q")
    git("add", "--", "src", "part.m", "part.h", "part.inc",
        next(f.name for f in root.iterdir() if f.name.endswith((".toml", ".json"))))
    with client(home) as call:
        for execute in [False,True]:
            q = dict(p, mode="ask", question="Who calls slot0?", execute=execute)
            short, n = call("workflow", **q, compact=True)
            full, m = call("workflow", **q, compact=False)
            assert n < m and short["targetQuery"] == full["targetQuery"] == "slot0"
            assert bool(short["evidence"]) == execute
            assert call(**short["recommendedNextCalls"][0]["arguments"])[0]["symbol"]
        for diff in ("staged", "unstaged"):
            if diff == "unstaged":
                path = next((root/"src").iterdir())
                path.write_text(path.read_text().replace("slot", "nextSlot"))
            args = dict(p, mode="changed_symbols", diffMode=diff)
            complete = call("change_review", **args, compact=False, limit=1500)[0]["result"]
            assert len(complete["changedSymbols"]) == 12
            page_args = dict(args, compact=True, pageSize=5, limit=2)
            ids = []
            while True:
                page, size = call("change_review", **page_args)
                # 新契约的 callCoverage 增加统一门禁/平台字段，compact 页仍保持有界。
                assert page["summary"] == complete["summary"] and size < 7000
                assert page["total"] == 12 and len(page["changedSymbols"]) <= 5
                ids.extend(s["id"] for s in page["changedSymbols"])
                if not page["truncated"]:
                    assert page["nextPage"] is None and not page.get("nextCall")
                    break
                page_args = page["nextCall"]
            assert ids == [s["id"] for s in complete["changedSymbols"]]
            end = call("change_review", **args, pageSize=5, page=3)[0]
            assert not end["changedSymbols"] and not end["truncated"]
            if diff == "staged":
                files = call("change_review", **args, section="fileOwners", pageSize=30)[0]
                mapping = {f["file"]: f["fileLanguage"] for f in files["fileOwners"]}
                assert mapping["part.m"] == "objc" and mapping["part.inc"] == mapping["part.h"] == "ambiguous"
                hunks = call("change_review", **args, section="unknownHunks", pageSize=30)[0]
                assert hunks["total"] == len(complete["unknownHunks"])
                assert all(f["fileLanguage"] == mapping[f["file"]] for f in hunks["unknownHunks"])
    print(lang, "staged + unstaged + mixed files OK")


def owners(home):
    p = sample(home, "cangjie")
    src = Path(p["root"]) / "src"
    decl = src / "main.cj"
    decl.write_text("""package demo
public class View {
 private let port: Sender = Sender()
 public func push(v: Int64): Unit { port.push(v) }
 public func read(): Unit { this.port.push(0) }
 public func via(port: Backup): Unit { port.push(1) }
 public func temp(): Unit { let value: Backup = Backup()
 value.push(1) }
 public func repeated(port: Sender): Unit { port.push(1); port.push(2) }
 public func unknown(): Unit { let port = factory()
 port.push(1) }
 public func begin(): Unit {}
}
""")
    (src / "types.cj").write_text("""package demo
public class Sender {
 public func push(v: Int64): Unit {}
 public func push(): Unit {}
}
public class Backup {
 public func push(v: Int64): Unit {}
}
""")
    (src / "more.cj").write_text("""package demo
extend View {
 public func restart(): Unit { this.begin() }
 public func retry(): Unit { port.push(0) }
}
public func run(view: View): Unit { view.begin() }
""" + "".join(f"func send{i}(s: Sender): Unit {{ s.push(1) }}\n" for i in range(7)))

    def verify(call, changed):
        search = call(**p, mode="search", query="push", pageSize=20, compact=True)[0]["result"]
        assert len(search["matches"]) == 4
        for row in search["matches"]:
            a = call(**p, mode="callers", name=row["id"])[0]
            cov = a["coverage"]
            expect = {"View.push": 0, "Backup.push": 5 if changed else 2,
                      "Sender.push": (8 if changed else 11) if row["line"] == 3 else 0}[row["name"]]
            # 安全方法调用（显式字段/参数/构造/局部类型）必须形成 confirmed CALLS。
            assert a["fanIn"] == cov["incomingEdges"] == cov["confirmedCallerCount"] == expect, (row, cov)
            assert cov["pendingCallerSites"] == 0 and cov["pendingCallers"] == []
            # View.unknown 的无类型 receiver 不进入 confirmed；仍以 unbound/未归属保留。
            expect_unattr = 0 if (row["name"] == "Sender.push" and row["line"] == 4) else 1
            assert cov["unattributedSiteCount"] == expect_unattr, (row, cov)
            assert not any(s["line"] == 11 and s["file"] == "src/main.cj" for s in cov["pendingCallers"])
            if expect:
                for mode in ("context", "callees"):
                    other = call(**p, mode=mode, name=row["id"])[0]["coverage"]
                    assert other["confirmedCallerCount"] == other["incomingEdges"] == expect, (row, mode, other)
                    assert other["pendingCallerSites"] == 0
                imp = call("change_review", **p, mode="impact", symbol=row["id"], compact=False)[0]
                ce = imp["result"]["callEvidence"]
                assert ce["confirmedCallerCount"] == expect and ce["pendingCallerSites"] == 0
        begin = call(**p, mode="callers", name="View.begin")[0]
        bcov = begin["coverage"]
        assert begin["fanIn"] == bcov["incomingEdges"] == bcov["confirmedCallerCount"] == 2
        assert bcov["pendingCallerSites"] == 0
        # 动态/unknown 负例：无类型局部变量的 port.push 仍 unresolved，不能冒充 confirmed。
        unknown = call(**p, mode="callees", name="View.unknown")[0]
        assert not unknown["callees"]
        ucov = unknown["coverage"]
        assert ucov["resolvedCount"] == 0 and ucov["outgoingUnresolved"] == 2
        assert any(s["expression"] == "port.push" and s["reason"] == "receiver_unknown"
                   and s["candidateCount"] == 0 for s in ucov["sites"])

    root = Path(p["root"])
    subprocess.check_call(["git","init","-q",root])
    subprocess.check_call(["git","-C",root,"add","--","src","cjpm.toml"])
    with client(home) as call:
        verify(call, False)
        decl.write_text(decl.read_text().replace("port: Sender =", "port: Backup ="))
        verify(call, True)
        # 暂存仍是旧字段声明；不能重新查询工作树去补旧图的证据。
        rows = call("change_review", **p, mode="changed_symbols", diffMode="staged",
                    compact=False, pageSize=100)[0]["changedSymbols"]
        sender = next(r for r in rows if r["name"]=="Sender.push" and r["line"]==3)
        # 暂存仍是旧字段声明：Sender.push 有 11 个 confirmed caller（不是工作树备份后的 8）。
        assert sender["callerCount"]==11 and sender["risk"]=="HIGH"
        staged_cov = sender["callCoverage"]
        assert staged_cov["confirmedCallerCount"]==11 and staged_cov["pendingCallerSites"]==0
        assert "nextCall" not in staged_cov
    with client(home) as call:
        verify(call, True)
    print("receivers + extend + pending pages + edits + restart OK")


def tail_risk(home):
    p = sample(home, "cangjie")
    root = Path(p["root"])
    (root/"src/main.cj").write_text("package demo\n" + "".join(
        f"public func a{i}(): Unit {{ lastTarget() }}\n" for i in range(116)
    ) + "public func lastTarget(): Unit {}\n")
    subprocess.check_call(["git","init","-q",root])
    subprocess.check_call(["git","-C",root,"add","--","src","cjpm.toml"])
    with client(home) as call:
        preview = call("change_review", **p, mode="changed_symbols", diffMode="staged")[0]
        assert preview["summary"]["riskLevel"] == "HIGH"
        assert preview["preview"]["changedSymbols"] == {"available":117, "shown":16}
        first = call("change_review", **preview["startCall"])[0]
        assert first["total"] == 117 and first["summary"] == preview["summary"]


def imports(home):
    p = sample(home, "cangjie")
    src = Path(p["root"])/"src"
    (src/"lib").mkdir()
    (src/"lib/helpers.cj").write_text("""package demo.lib
public class Sink {
 public func ping(): Unit {}
 private func secret(): Unit {}
}
""")
    with client(home) as call:
        for directive, count in [("demo.lib.Sink",1), ("demo.lib.Sink as Alias",1),
                                 ("demo.lib.*",1), ("external.Sink",0), ("",0)]:
            name = "Alias" if " as " in directive else "Sink"
            header = "import " + directive if directive else ""
            (src/"main.cj").write_text(f"""package demo
{header}
public func start(ch: {name}): Unit {{ ch.ping(); ch.secret() }}
""")
            answer = call(**p,mode="callees",name="start")[0]
            if count:
                # 公共方法 ping 在已解析 import 下必须 confirmed。
                assert [c["name"] for c in answer["callees"]] == ["Sink.ping"]
                assert answer["coverage"]["resolvedCount"] == 1
                # 负例：private secret 仍 unresolved，不能冒充 confirmed 或候选。
                sites = answer["coverage"]["sites"]
                assert [(s["expression"], s["candidateCount"]) for s in sites] == [("ch.secret",0)]
            else:
                assert not answer["callees"]
                assert [s["candidateCount"] for s in answer["coverage"]["sites"]] == [0,0]


if __name__=="__main__":
    with tempfile.TemporaryDirectory() as tmp:
        home = Path(tmp)
        owners(home / "targets")
        tail_risk(home / "tail")
        imports(home / "imports")
        for lang in ("rust","typescript","python","cangjie"):
            review(home, lang)
