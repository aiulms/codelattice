package demo

import demo.util.Remote
import demo.util.Remote as AliasRemote
import demo.util.*

public func callRemote(r: Remote): Unit { r.send(1) }
public func callAlias(r: AliasRemote): Unit { r.send(1) }
public func callWildcard(r: Remote): Unit { r.send(1) }
