package demo

public class Sender {
    public func push(v: Int64): Unit {}
    public func push(): Unit {}
    public func ping(): Unit {}
    private func secret(): Unit {}
}

public class Backup {
    public func push(v: Int64): Unit {}
}

public class Dup {
    public func choose(x: Int64): Unit {}
    public func choose(x: String): Unit {}
}

open class Base {
    public open func openMethod(): Unit {}
}

public class Derived <: Base {
    public override func openMethod(): Unit {}
}

public interface Notifier {
    func notify(): Unit
}

public class NotifierImpl <: Notifier {
    public func notify(): Unit {}
}

public class PlatformBox {
    @When[os == "Linux"]
    public func go(): Unit {}
    @When[os == "Windows"]
    public func go(): Unit {}
}

public class Holder {
    let field: Sender = Sender()
    public func ownPing(): Unit {}
    public func viaField(): Unit { field.push(1) }
    public func viaThisField(): Unit { this.field.push(1) }
    public func directThis(): Unit { this.ownPing() }
    private func hidden(): Unit {}
    public func callHidden(): Unit { this.hidden() }
}

public class PlatformOnly {
    @When[os == "Windows"]
    public func winOnly(): Unit {}
}

extend Sender {
    public func reset(): Unit {}
}

public class Formatter {
    public func label(prefix!: String): Unit {}
    public func padded(value: Int64, suffix!: String = "x"): Unit {}
    public func optional(name!: String = "n"): Unit {}
}

public struct Point {
    public var x: Int64 = 0
    public func shift(dx: Int64): Unit { x = x + dx }
    public mut func bump(): Unit { x = x + 1 }
}

public interface Drawable {
    func draw(): Unit
}

public struct Shape <: Drawable {
    public func draw(): Unit {}
}

public class Pair {
    public init(a: Int64, b: Int64) {}
}
