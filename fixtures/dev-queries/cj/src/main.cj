package reader

foreign {
    func measure(value: Int32): Int32
    func layout(value: Int32): Int32
    func cursor(value: Int32): Int32
    func tabCount(value: Int32): Int32
}
public func width(): Int32 { return unsafe { measure(12) } }
@C
public func activeTab(value: Int32): Int32 { return value }
public interface Writer {
    func flush(): Unit
}
public class FileWriter <: Writer {
    public func flush(): Unit {}
}
