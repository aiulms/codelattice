package syntax_probe
func consume(value: UInt8): UInt8 { return value }
func byteValue(): UInt8 { return consume(b'x') }
