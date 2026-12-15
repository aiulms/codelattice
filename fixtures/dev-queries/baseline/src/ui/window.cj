package ui
import editor.text.{save, size}

@When[os == "Linux"]
public func saveFile(): Int32 { return save() }
@When[os == "Windows"]
public func saveFile(): Int32 { return save() }
public func draw(): Int32 { return size() }
func testDraw(): Int32 { return draw() }
func testSave(): Int32 { return save() }
