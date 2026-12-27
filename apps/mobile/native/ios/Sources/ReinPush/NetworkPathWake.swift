import Foundation

/// When a change of network should wake the app's connections, without touching
/// the Network framework. The counterpart of Android's `NetworkWake`
/// (ADR-221): the network there was at the start is no change, nor is losing
/// it, and the next usable one after a loss is.
struct NetworkPathWake {
  /// What the traffic goes over, or nil when no network is usable.
  private var route: String?
  private var known = false
  private var changed = false

  /// Takes one report of the path; true when it is worth settling on.
  mutating func report(route next: String?) -> Bool {
    guard known else {
      known = true
      route = next
      return false
    }
    if next != route {
      route = next
      changed = true
    }
    return due
  }

  /// A usable network the app has not been told about.
  var due: Bool { changed && route != nil }

  /// Once the reports have settled: true when the app should wake, once. A
  /// network that went and came back counts, since its sockets are gone.
  mutating func settle() -> Bool {
    guard due else { return false }
    changed = false
    return true
  }

  /// Names a route by its interfaces, in the system's order of preference: a
  /// VPN's own and the first physical one below it. Those further down are
  /// only fallbacks, and one coming or going moves no traffic.
  static func route(interfaces: [(name: String, physical: Bool)]) -> String {
    var names: [String] = []
    for interface in interfaces {
      names.append(interface.name)
      if interface.physical { break }
    }
    return names.joined(separator: ",")
  }
}
