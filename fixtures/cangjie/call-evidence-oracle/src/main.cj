package demo

public func useParam(s: Sender): Unit { s.push(1) }
public func useZero(s: Sender): Unit { s.push() }
public func useLocal(): Unit {
    let s: Sender = Sender()
    s.push(1)
}
public func useBackup(b: Backup): Unit { b.push(1) }
public func useSecret(s: Sender): Unit { s.secret() }
public func useDup(d: Dup): Unit { d.choose(1) }
public func useBase(b: Base): Unit { b.openMethod() }
public func useDerived(d: Derived): Unit { d.openMethod() }
public func useNotifier(n: Notifier): Unit { n.notify() }
public func useImpl(n: NotifierImpl): Unit { n.notify() }
public func drivePlatform(p: PlatformBox): Unit { p.go() }
@When[os == "Linux"]
public func linuxCaller(s: Sender): Unit { s.push(1) }
@When[arch == "arm64"]
public func complexCaller(s: Sender): Unit { s.push(1) }
@When[os == "Linux"]
public func linuxCallsWindowsOnly(p: PlatformOnly): Unit { p.winOnly() }
public func useExtend(s: Sender): Unit { s.reset() }

public func useNamed(f: Formatter): Unit { f.label(prefix: "a") }
public func useDefault(f: Formatter): Unit { f.padded(1) }
public func useDefaultOnly(f: Formatter): Unit { f.optional() }
public func movePoint(p: Point): Unit { p.shift(1) }
public func bumpPoint(p: Point): Unit { p.bump() }
public func paintShape(s: Shape): Unit { s.draw() }
public class LocalWidget {
    public init() {}
}

public func makeLocal(): LocalWidget { return LocalWidget() }

public class LocalPair {
    public init(a: Int64, b: Int64) {}
}

public func makeLocalPair(): LocalPair { return LocalPair(1, 2) }
