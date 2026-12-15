package editor
import storage.files.{persist}

public interface Document {
    func length(): Int32
}
public func size(): Int32 { return 1 }
public func save(): Int32 { return persist() }
