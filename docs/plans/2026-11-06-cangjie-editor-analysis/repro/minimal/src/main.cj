package call_repro

func target(): Int64 {
    return 1
}

func caller(): Int64 {
    return target()
}
