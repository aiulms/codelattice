package platform_save

func saveLinux(): Unit {}
func saveWindows(): Unit {}
@When[os == "Linux"]
func saveFile(): Unit { saveLinux() }
@When[os == "Windows"]
func saveFile(): Unit { saveWindows() }
func runSave(): Unit { saveFile() }
