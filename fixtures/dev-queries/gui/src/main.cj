package reader

public interface Writer {
    func flush(): Unit
}

@When[os == "Linux"]
public class DesktopWriter <: Writer {
    public func flush(): Unit {}
}

@When[os == "Windows"]
public class WinWriter <: Writer {
    public func flush(x: Int32): Unit {}
}

foreign {
    func measure(value: Int32): Int32
    func cursor(value: Int32): Int32
}

public func registerClick(callback: () -> Unit): Unit {}
public func onSave(): Unit {}
public func mount(): Unit { registerClick(onSave) }
public func shadow(onSave: () -> Unit): Unit { registerClick(onSave) }
public func render(): Int32 { return unsafe { measure(12) } }
