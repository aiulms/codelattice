"""隔离默认 MCP 跨语言回归。只运行本地工具，不执行样例代码。"""
import json, os, subprocess as sp, tempfile
from pathlib import Path
from contextlib import contextmanager

BIN = Path(os.environ["CODELATTICE_MCP_BIN"]).resolve()

@contextmanager
def client(home):
    env = dict(os.environ, HOME=str(home), CODELATTICE_CACHE_DIR=str(home / "cache"), CODELATTICE_MCP_DAILY="1")
    env.pop("CODELATTICE_MCP_TOOLSET", None)
    with sp.Popen([BIN, "mcp"], stdin=sp.PIPE, stdout=sp.PIPE, text=True, env=env, stderr=sp.DEVNULL) as proc:
        def rpc(method, params, notify=False):
            msg = dict(jsonrpc="2.0", method=method, params=params)
            if not notify:
                msg["id"] = 1
            print(json.dumps(msg), file=proc.stdin, flush=True)
            if not notify:
                return json.loads(proc.stdout.readline())["result"]
        rpc("initialize", dict(protocolVersion="2024-11-05", capabilities={}, clientInfo=dict(name="multi",version="1")))
        rpc("notifications/initialized", {}, True)
        assert len(rpc("tools/list", {})["tools"]) == 6
        def call(tool="symbol", **args):
            s = rpc("tools/call", dict(name="codelattice_"+tool, arguments=args))["content"][0]["text"]
            return json.loads(s), len(s.encode())
        yield call

def sample(home, lang):
    root = home / lang
    (root / "src").mkdir(parents=True)
    manifest, body, path, fn = {
        "cangjie": ("cjpm.toml", '[package]\nname="demo"\nversion="0.1.0"', "main.cj", "public func slot%d(): Unit {}"),
        "rust": ("Cargo.toml", '[package]\nname="demo"\nversion="0.1.0"', "lib.rs", "pub fn slot%d() {}"),
        "python": ("pyproject.toml", '[project]\nname="demo"', "main.py", "def slot%d(): pass"),
        "javascript": ("package.json", '{"name":"demo"}', "main.js", "export function slot%d() {}"),
        "typescript": ("package.json", '{"name":"demo"}', "main.ts", "export function slot%d() {}"),
    }[lang]
    (root / manifest).write_text(body+"\n")
    prefix = "package demo\n" if lang == "cangjie" else ""
    (root / "src" / path).write_text(prefix+"\n".join(fn%i for i in range(12))+"\n")
    return dict(root=str(root), language=lang)

def cases(home, call, p):
    root = Path(p['root'])
    src = root/'src/main.cj'
    src.write_text("""package demo
public class Rack {
 public func checkValue(x: Int64): Int64 { return x }
 public func viaThis(): Int64 { return this.checkValue(1) }
 public func viaBare(): Int64 { return checkValue(1) }
 public func hidden(checkValue: () -> Unit): Unit { checkValue() }
}
public func isolated(): Unit {}
public func forward(): Unit { isolated() }
public func chain(): Int64 {
 return Rack()
     .checkValue(7)
}
public func after(): Unit {}
""")
    def lookup(name,mode="callers",**args):
        return call(**p,mode=mode,name=name,**args)[0]
    clean=lookup("after")
    if clean.get("coverageStatus")=="stale":
        # 同一会话内刚改写源文件后的首个重建响应会带 staleReason 标记；
        # 再次读取同一快照确认完整覆盖快照的稳定结论。
        clean=lookup("after")
    assert clean["symbol"]["line"]==14 and clean["risk"]=="LOW",clean
    assert lookup("forward","callees")["callees"][0]["name"]=="isolated"
    def verify():
        target=lookup("Rack.checkValue")
        coverage=target["coverage"]
        # this.checkValue(1) 是安全静态方法调用 => confirmed；bare 调用仍是候选。
        assert any(c["name"]=="Rack.viaThis" for c in target["callers"]),target
        assert target["fanIn"]==coverage["incomingEdges"]==coverage["confirmedCallerCount"]==1
        assert target["risk"]!="LOW",target
        assert coverage["pendingCallerSites"]==1
        assert 5 in {s["line"] for s in coverage["pendingCallers"]}
        assert 6 not in [s["line"] for s in coverage["pendingCallers"]]
        via_this=lookup("Rack.viaThis","callees")
        assert [c["name"] for c in via_this["callees"]]==["Rack.checkValue"]
        assert via_this["coverage"]["resolvedCount"]==1 and via_this["coverage"]["outgoingUnresolved"]==0
        via_bare=lookup("Rack.viaBare","callees")
        assert not via_bare["callees"]
        assert via_bare["coverage"]["resolvedCount"]==0 and via_bare["coverage"]["outgoingUnresolved"]==1
        bare_site=via_bare["coverage"]["sites"][0]
        assert bare_site["reason"] in ("implicit_this_candidate","ambiguous_definition")
        assert target["symbol"]["id"] in [v["id"] for v in bare_site["candidates"]]
        hidden=lookup("Rack.hidden","callees")
        assert not hidden["callees"]
        hsite=hidden["coverage"]["sites"][0]
        assert hsite["line"]==6 and hsite["reason"]=="local_binding_unknown" and hsite["candidates"]==[]
        expanded=call("change_review",**p,mode="impact",symbol=target["symbol"]["id"],compact=False)[0]
        assert "Small blast radius" not in str(expanded)
        assert expanded["summary"]["riskLevel"]==expanded["result"]["risk"].lower()
    verify()
    broken=root/"src/bad.cj"
    broken.write_text("package demo\nfunc broken( { @@@\n")
    x=lookup("forward","callees")
    assert x["coverage"]["analysisComplete"] is False and x["callees"][0]["name"]=="isolated",x
    assert lookup("after")["risk"]!="LOW"
    broken.write_text("package demo\npublic func isolated(): Unit { @@@\n")
    x=lookup("forward","callees")
    assert not x["callees"] and x["coverage"]["sites"][0]["incompleteScope"]
    broken.unlink()
    src.write_text(src.read_text()+"public func checkValue(x: Int64): Int64 { return x }\n")
    verify()
    for suffix in ['m','inc','h']:
        (root/f"file.{suffix}").write_text("int probe(void);\n")
    sp.check_call(["git","init","-q",root])
    sp.check_call(["git","-C",root,"add","--","cjpm.toml","src/main.cj","file.m","file.inc","file.h"])
    env=dict(os.environ,HOME=str(home),CODELATTICE_CACHE_DIR=str(home/"cache"))
    cli=json.loads(sp.check_output([BIN,"detect-changes","--root",root,"--language","cangjie","--scope","staged","--compact"],env=env))
    for r in [cli]+[call("change_review",**p,mode="changed_symbols",diffMode="staged",compact=b)[0] for b in [True,False]]:
        r=r.get('result',r)
        item=next(x for x in r["changedSymbols"] if x["name"]=="Rack.checkValue")
        item_cov=item["callCoverage"]
        assert item["risk"]=="UNKNOWN" and item["callerCount"]==1
        assert item_cov["confirmedCallerCount"]==1 and item_cov["pendingCallerSites"]==1
        for f,lang in [("file.m","objc"),("file.h","ambiguous"),("file.inc","ambiguous")]:
            owner=next(x for x in r["fileOwners"] if x["file"]==f)
            assert owner["ownerLanguage"]=="cangjie" and owner["fileLanguage"]==lang
            assert any(x["file"]==f for x in r["unknownHunks"])
    src.write_text(src.read_text()+''.join(f'public func use{i}(): Unit {{ isolated() }}\n' for i in range(20)))
    broken.write_text("package demo\nfunc other( { @@@\n")
    assert lookup("isolated")["risk"]=="HIGH"
    for i in range(32):
        (root/f"src/f{i}.cj").write_text(f"package demo\nfunc action{i}(): Unit {{}}\n")
    sp.check_call(["git","-C",root,"add","--","src"])
    for compact,options in [(True,{}),(True,{"limit":1500}),(False,{"limit":1500})]:
        a,n=call("change_review",**p,mode="changed_symbols",diffMode="staged",compact=compact,**options)
        row=a.get('result',a)
        print('review',compact,n,row['summary'])
        if compact:
            assert row["possiblyTruncated"] and row["expandWith"]["compact"] is False and n<20000
        else:
            assert len(row["changedSymbols"])>32
        assert row["summary"]["riskLevel"]=="HIGH"

def questions(call,p):
    for q in ("Who calls slot0?", "Where is slot0 called?", "哪些代码调用 slot0？"):
        a,n=call('workflow',**p,mode='ask',question=q,compact=True,execute=True)
        assert a['intent']=='callers' and a['targetQuery']=='slot0' and a['evidence'],a
        assert a['recommendedNextCalls'][0]['arguments']['name']=='slot0'
    assert call('workflow',**p,mode='ask',question='Who calls alpha or beta?')[0]['intent']!='callers'
    plan=call('workflow',**p,mode='explain_symbol',symbol='slot0')[0]
    assert plan['nextActions'][0]['arguments']['name']=='slot0'
    assert call('symbol',**plan['nextActions'][0]['arguments'])[0].get("symbol")
    print(p['language'],"ask x3, ambiguous, explain OK")


def overloads(home, call):
    p = sample(home, "cangjie")
    root = Path(p["root"])
    src = root/"src/main.cj"
    src.write_text("""package demo
public class Base {
 public func work(x: Int64): Unit {}
}
public class Rack <: Base {
 public func work(x: Int64): Unit {}
 public func work(x: String): Unit {}
 public func work(x: String, y: Int64): Unit {}
 public func other(x!: Int64 = 1): Unit {}
 public func caller(): Unit {
    this.work(1)
    work(1)
    other()
    inherited()
 }
}
public func inherited(): Unit {}
public func work(x: Int64): Unit {}
""")
    x = call(**p, mode="callees", name="Rack.caller")[0]
    assert not x["callees"]
    a, b, c, d = x["coverage"]["sites"]
    assert [v["name"] for v in a["candidates"]] == ["Rack.work"] * 2
    assert {v["id"] for v in a["candidates"]} < {v["id"] for v in b["candidates"]}
    assert c["candidates"][0]["name"] == "Rack.other"
    assert d["inheritedDispatchUnknown"]
    src.write_text(src.read_text().replace(" public func other", ' @When[os == "Linux"]\n public func other'))
    x = call(**p, mode="callers", name="Rack.other")[0]
    assert not x["callers"] and x["coverage"]["pendingCallerSites"] == 1
    assert "Linux" in x["symbol"]["condition"]
    for name in ["server", "runtime", "examples"] + [f"sub{i}" for i in range(10)]:
        child = root/name
        (child/"src").mkdir(parents=True)
        (child/"cjpm.toml").write_text(f'[package]\nname="{name}"\nversion="0.1.0"\n')
        (child/"src/item.cj").write_text(f'package {name}\npublic func item(): Unit {{}}\n')
    quick, n = call("project", root=str(root), language="auto", mode="quick", compact=True)
    assert quick["primaryProjectRoots"][0]["relativePath"] == "."
    assert quick["projectsTruncated"] and len(quick["supportedProjects"]) <= 8
    print("overloads, inheritance, conditions, quick", n)

def compatibility(home):
    env = dict(os.environ, HOME=str(home), CODELATTICE_CACHE_DIR=str(home/"cache"))
    for lang in ("arkts","typescript","javascript","python","shell","c","cpp","objc"):
        root = Path("fixtures") / lang / ("calls" if lang=="objc" else "portable-smoke")
        result = json.loads(sp.check_output([BIN,"analyze","--root",root,"--language",lang],env=env))
        graph = result["graph"]
        ids = {v["id"] for v in graph["nodes"]}
        calls = [e for e in graph["edges"] if e.get("type")=="CALLS"]
        assert ids and all(e["source"] in ids and e["target"] in ids for e in calls)
        print(lang, len(ids), len(calls))

def many_candidates(home):
    p = sample(home, "cangjie")
    root = Path(p["root"])
    src = root/"src/main.cj"
    names = ["Bool","String","Int64","UInt32","Float32","Int16","UInt64","UInt8","Int8","Int32","UInt16","Float16","Float64"]
    def decls(name):
        return "".join(f"public func {name}(x: {t}): Unit {{}}\n" for t in names)
    (root/"src/functions.cj").write_text("package demo\n"+decls("sendOut"))
    src.write_bytes(("package demo\npublic class Layer {\n"+decls("draw")+"""
public func draw(): Unit {}
public func show(): Unit {
    this
        .draw(true)
    draw(false)
    sendOut(true)
}
public func shadow(draw: () -> Unit): Unit { draw() }
}
public class Other {
 public func draw(x: Bool): Unit {}
}
""").replace("\n","\r\n").encode())
    sp.check_call(["git","init","-q",root])
    sp.check_call(["git","-C",root,"add","--","src","cjpm.toml"])
    for iteration in range(2):
        with client(home) as call:
            def check():
                result=call("change_review",**p,mode="changed_symbols",diffMode="staged",limit=100,compact=False)[0]["result"]
                rows=result["changedSymbols"]
                for name,count in [("Layer.draw",2),("sendOut",1)]:
                    seen=[r for r in rows if r["name"]==name and r["callCoverage"]["pendingCallerSites"]]
                    assert len(seen)==13 and all(r["risk"]!="LOW" and r["callCoverage"]["pendingCallerSites"]==count for r in seen),seen
                assert not call(**p,mode="callers",name="Other.draw")[0]["coverage"]["pendingCallerSites"]
                sites=call(**p,mode="callees",name="Layer.show")[0]["coverage"]["sites"]
                assert len(sites)==3 and all(s["candidateCount"]==13 for s in sites),sites
            check()
            if iteration:
                src.write_bytes(src.read_bytes().replace(b"this\r\n        .",b"this."))
                check()

def python_file(call,p):
    root=Path(p["root"])
    (root/"src/main.py").write_text("def seen():\n    pass\ndef source():\n    seen()\n")
    (root/"src/bad.py").write_text("def broken(:\n")
    a=call(**p,mode="callers",name="seen")[0]
    assert a["risk"]!="LOW" and a["coverage"]["uncertain"],a
    caller=a["callers"][0]
    assert (caller["file"],caller["line"],caller["granularity"])==("src/main.py",4,"file")
    detail=call("change_review",**p,mode="impact",symbol="seen",compact=False)[0]
    assert "Small blast radius" not in str(detail)
    sp.check_call(["git","init","-q",root])
    sp.check_call(["git","-C",root,"add","--","src","pyproject.toml"])
    cli=json.loads(sp.check_output([BIN,"detect-changes","--root",root,"--language","python","--scope","staged","--compact"],
        env=dict(os.environ,HOME=str(root.parent),CODELATTICE_CACHE_DIR=str(root.parent/"cache"))))
    row=next(r for r in cli["changedSymbols"] if r["name"]=="seen")
    assert row["file"]=="src/main.py" and row["risk"]!="LOW" and row["callCoverage"]["uncertain"],row
    staged=call("change_review",**p,mode="changed_symbols",diffMode="staged",compact=False)[0]["result"]
    item=next(r for r in staged["changedSymbols"] if r["name"]=="seen")
    assert item["file"]==row["file"] and item["risk"]==row["risk"]
    assert a["symbol"]["file"]==row["file"]
    # 文件级边按来源文件计数，多个调用点不能冒充多个已解析函数。
    for count,risk in [(4,"MEDIUM"),(13,"HIGH")]:
        for i in range(count):
            (root/f"src/m{i}.py").write_text(f"from main import seen\ndef run{i}():\n    seen()\n")
        call("project",**p,mode="job",wait=True)
        short=call(**p,mode="callers",name="seen")[0]
        full=call("change_review",**p,mode="impact",symbol="seen",compact=False)[0]["result"]
        assert short["fanIn"]==count+1 and short["risk"]==full["risk"]==risk

def bounded_index(home,call):
    p=sample(home,"cangjie")
    name="draw"+"X"*100
    src=Path(p["root"])/"src/main.cj"
    src.write_text("package demo\npublic class Grid {\n"
        +"".join(f"public func {name}(x: T{i}): Unit {{}}\n" for i in range(64))
        +"public func trigger(): Unit {\n"+f"this.{name}(1)\n"*1000
        +"}\n}\npublic func isolated(): Unit {}\n")
    a=call(**p,mode="callers",name="isolated")[0]
    assert a["risk"]!="LOW" and a["coverage"]["candidateIndexIncomplete"]


def main(home):
    with client(home) as call:
        for lang in ("rust","typescript","javascript","python","cangjie"):
            p = sample(home,lang)
            ids = []
            for page in range(4):
                out,n=call(**p,mode="search",query="slot",page=page,pageSize=3,compact=True)
                row=out.get("result",out)
                print(lang,page,n,len(row.get("matches",[])))
                assert row["total"]==12 and row["nextPage"]==(page+1 if page<3 else None)
                assert row["truncated"]==(page<3)
                ids.extend(m["id"] for m in row["matches"])
                assert len(row["matches"])==3 and n<8000
            assert len(set(ids))==12
            end=call(**p,mode="search",query="slot",page=4,pageSize=3,compact=True)[0]["result"]
            assert not end["matches"] and not end["truncated"] and end["nextPage"] is None
            first=call(**p,mode="search",query="slot")[0]
            assert set(first["nextCall"])=={"mode","root","language","query","compact","page","pageSize"}
            second=call(**first["nextCall"])[0]
            second=second.get("result",second)
            assert [m["id"] for m in first["matches"]+second["matches"]]==ids[:10]
            questions(call,p)
            if lang=="python":
                python_file(call,p)
        cases(home,call,p)
        overloads(home/"overloads",call)
        bounded_index(home/"bounded",call)
    many_candidates(home/"many")
    compatibility(home)
if __name__=="__main__":
    with tempfile.TemporaryDirectory() as d:
        main(Path(d))
