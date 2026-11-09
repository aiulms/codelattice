package editor_analysis_regression

class Value {
    public init() {}
    public func method(): Int64 { return 1 }
}

func target(): Int64 { return 1 }
func caller(): Int64 { return target() }
func typed(value: Value): Value { return value }
func make(): Value { return Value() }
func methodOnly(value: Value): Int64 { return value.method() }
