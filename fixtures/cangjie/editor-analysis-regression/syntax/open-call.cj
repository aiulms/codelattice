package syntax_probe
foreign {
    func open(value: Int32): Int32
}
func invokeOpen(): Int32 {
    return unsafe { open(0) }
}
