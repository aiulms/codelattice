package syntax_probe

class Holder {
    public func value()
        : (String, Int64) {
        return ("ok", 1)
    }

    public func finish()
        : Int64 {
        return 2
    }
}

func after(): Int64 { return 3 }
