package syntax_probe
enum Mode {
    | First
    | Second
}
func label(mode: Mode): String {
    match (mode) {
        case Mode.First => "first"
        case Mode.Second => "second"
    }
}
