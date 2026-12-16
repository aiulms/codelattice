"""默认六入口。未归属语法位置独立分页，不能充当已确认或候选调用者。"""
from pathlib import Path
import runpy
import tempfile

client = runpy.run_path(str(Path(__file__).with_name("dev-query-multilang.py")))["client"]


def check(home):
    root = home / "sample"
    src = root / "src"
    src.mkdir(parents=True)
    (root / "cjpm.toml").write_text('[package]\nname="demo"\nversion="0.1.0"\n')
    (src / "base.cj").write_text("""package demo
public class Pane {
    public func pulse(): Unit {}
    public func untouched(): Unit {}
}
public class Tint {
    public func pulse(): Unit {}
}
public func makePane(): Pane { Pane() }
public func makeTint(): Tint { Tint() }
public func known(a: Pane, b: Tint): Unit { a.pulse(); b.pulse() }
""")
    use = src / "use.cj"
    body = """package demo
public func draw(t: ?Pane): Unit {
    let pigment = makeTint()
    pigment.pulse()
    let part = makePane()
    part.pulse(); part.pulse()
    match (t) {
        case Some(x) => x.pulse()
        case None => return
    }
    part.pulse(1)
    // part.pulse()
    let text = "part.pulse()"
}
"""
    use.write_text(body)
    args = dict(root=str(root), language="cangjie", mode="callers", name="Pane.pulse")

    def read(call, count):
        response, size = call(**args)
        c = response["coverage"]
        # 安全方法调用 known(a: Pane, ...) => a.pulse() 已确认为 CALLS；
        # 未归属的 pigment/part/match 语法位置仍单独计数，不冒充 confirmed。
        assert c["incomingEdges"] == c["confirmedCallerCount"] == response["fanIn"] == 1
        assert c["pendingCallerSites"] == 0 and c["pendingCallers"] == []
        assert c["resolvedCount"] == 0
        assert c["uncertain"] and c["unattributed"]["total"] == count
        po = call(**args, pendingOnly=True)[0]["coverage"]
        assert po["incomingEdges"] == po["confirmedCallerCount"] == 1
        assert po["pendingCallerSites"] == 0
        # 未归属分页仍必须可续查：hint nextCall 原样回传不应 stale。
        hint_nc = dict(c["unattributed"]["nextCall"])
        hint_page = call(**hint_nc)[0]
        assert hint_page.get("total") == count and len(hint_page.get("sites", [])) == count
        # 用 page0 + pageSize=2 开启独立分页流验证 cursor 与截断。
        req = dict(
            root=str(root), language="cangjie", mode="callers",
            name=response["symbol"]["id"], unboundOnly=True, page=0, pageSize=2,
        )
        out = []
        while True:
            page, n = call(**req)
            assert page["total"] == count and n < 3000
            assert len(page["sites"]) <= 2
            if not out:
                assert page["sameNameInitializerDeclarations"][0]["writtenReturn"] == "Pane"
                assert page["sourceCall"]["line"] == 5
                assert call(**page["sourceCall"])[0]["sites"]
            out.extend(page["sites"])
            if not page["truncated"]:
                assert "nextCall" not in page
                break
            req = page["nextCall"]
        assert call(**dict(req, page=200))[0]["sites"] == []
        assert len({(s["file"], s["line"], s["column"]) for s in out}) == count
        assert [s["line"] for s in out] == [6] * (count-2) + [8, 4]
        assert out[-2]["bindingLine"] == 8
        assert "unattributed" not in call(**dict(args, name="Pane.untouched"))[0]["coverage"]
        return out, size

    with client(home) as call:
        cold, n = read(call, 4)
        assert read(call, 4)[0] == cold
    with client(home) as call:
        assert read(call, 4)[0] == cold
        use.write_text(body.replace("part.pulse(); ", ""))
        read(call, 3)
    with client(home) as call:
        read(call, 3)
    print("unassigned pages + same-line positions + negatives + edits + restart OK", n)


with tempfile.TemporaryDirectory() as tmp:
    check(Path(tmp))
