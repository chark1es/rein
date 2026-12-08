import Foundation

/// Why a thread is listed: it waits for an approval, needs the person some
/// other way (a failure, a limit, a guest's request), or is working.
public enum GlanceState: String, Codable, Hashable, Sendable {
  case approval
  case attention
  case working

  /// Whether the thread waits on the person rather than on its agent.
  public var needsYou: Bool { self != .working }
}

/// One thread, worded by the app (`apps/ui/src/features/notifications/glance.ts`).
public struct GlanceRow: Codable, Hashable, Sendable, Identifiable {
  public var id: String
  public var title: String
  /// "project · state word", ready to draw.
  public var detail: String
  public var state: GlanceState
  /// `rein://thread/<id>`, the link a phone alert opens.
  public var url: String

  public init(id: String, title: String, detail: String, state: GlanceState, url: String) {
    self.id = id
    self.title = title
    self.detail = detail
    self.state = state
    self.url = url
  }

  /// The thread's link, only if it is one of rein's own.
  public var link: URL? {
    guard let link = URL(string: url), link.scheme == "rein", link.host == "thread" else {
      return nil
    }
    return link
  }
}

/// The few words the extension draws that are not in a row.
public struct GlanceWords: Codable, Hashable, Sendable {
  public var empty: String
  public var stale: String
  public var title: String

  public init(empty: String, stale: String, title: String) {
    self.empty = empty
    self.stale = stale
    self.title = title
  }
}

/// What the app last knew about one machine's agents, in the app's language.
///
/// It holds what a phone alert already shows (ADR-051): titles, project names
/// and state words, never a prompt, reply or output.
public struct GlanceSnapshot: Codable, Hashable, Sendable {
  /// The version this extension reads; the app writes `v: 1`.
  public static let version = 1
  /// The app refreshes the snapshot every few minutes while it is open, so
  /// one older than this was written by an app that is no longer running.
  public static let staleAfter: TimeInterval = 30 * 60

  public var v: Int
  /// When the app wrote it, in milliseconds since 1970.
  public var at: Double
  public var needsYou: Int
  public var working: Int
  public var headline: String
  public var rows: [GlanceRow]
  public var words: GlanceWords

  public init(
    at: Date, needsYou: Int, working: Int, headline: String, rows: [GlanceRow],
    words: GlanceWords
  ) {
    self.v = Self.version
    self.at = at.timeIntervalSince1970 * 1000
    self.needsYou = needsYou
    self.working = working
    self.headline = headline
    self.rows = rows
    self.words = words
  }

  public var updatedAt: Date { Date(timeIntervalSince1970: at / 1000) }

  /// When the extension stops trusting it.
  public var staleDate: Date { updatedAt.addingTimeInterval(Self.staleAfter) }

  public func isStale(at now: Date) -> Bool { now >= staleDate }

  /// Nothing needs the person and nothing is working.
  public var isEmpty: Bool { needsYou == 0 && working == 0 }

  /// The thread a tap on the whole surface opens: the first that needs the
  /// person, else the first working one.
  public var lead: GlanceRow? { rows.first }

  /// Reads the app's JSON. A snapshot of another version, or one that does
  /// not decode, is no snapshot: the extension shows its empty state rather
  /// than guessing.
  public static func decode(_ text: String) -> GlanceSnapshot? {
    guard let data = text.data(using: .utf8),
      let snapshot = try? JSONDecoder().decode(GlanceSnapshot.self, from: data),
      snapshot.v == version
    else { return nil }
    return snapshot
  }
}

/// Where the snapshot lives: the App Group the app and its widget share.
///
/// The group is `group.<app bundle id>`, the one
/// `scripts/mobile-ios-notifications.sh` puts in both targets' entitlements;
/// the widget's bundle id is the app's plus `.widgets`, so both sides derive
/// the same name. A `ReinAppGroup` Info.plist key overrides it. Without the
/// App Group entitlement iOS gives no shared container, and the store reports
/// itself unavailable instead of writing where the widget cannot read.
public enum GlanceStore {
  public static let groupKey = "ReinAppGroup"
  static let snapshotKey = "rein.glance.snapshot"
  static let widgetSuffix = ".widgets"

  public static func groupID(in bundle: Bundle = .main) -> String? {
    if let id = bundle.object(forInfoDictionaryKey: groupKey) as? String {
      let trimmed = id.trimmingCharacters(in: .whitespacesAndNewlines)
      if !trimmed.isEmpty { return trimmed }
    }
    guard let bundleID = bundle.bundleIdentifier else { return nil }
    return groupID(forBundleID: bundleID)
  }

  /// `group.<app id>` for the app's id or the widget's (`<app id>.widgets`).
  public static func groupID(forBundleID bundleID: String) -> String? {
    var app = bundleID
    if app.hasSuffix(widgetSuffix) { app.removeLast(widgetSuffix.count) }
    return app.isEmpty ? nil : "group.\(app)"
  }

  /// The shared defaults, or nil when this build has no usable App Group.
  public static func sharedDefaults(in bundle: Bundle = .main) -> UserDefaults? {
    guard let id = groupID(in: bundle),
      FileManager.default.containerURL(forSecurityApplicationGroupIdentifier: id) != nil
    else { return nil }
    return UserDefaults(suiteName: id)
  }

  public static func write(_ text: String, to defaults: UserDefaults) {
    defaults.set(text, forKey: snapshotKey)
  }

  public static func read(from defaults: UserDefaults) -> GlanceSnapshot? {
    guard let text = defaults.string(forKey: snapshotKey) else { return nil }
    return GlanceSnapshot.decode(text)
  }

  public static func clear(_ defaults: UserDefaults) {
    defaults.removeObject(forKey: snapshotKey)
  }
}

/// What the Live Activity shows: the snapshot's counts, its headline and the
/// first thread. ActivityKit caps an update at 4 KB, so the rows stay behind.
public struct GlanceActivityState: Codable, Hashable, Sendable {
  public var needsYou: Int
  public var working: Int
  public var headline: String
  public var lead: GlanceRow?
  public var stale: String
  public var title: String

  public init(snapshot: GlanceSnapshot) {
    needsYou = snapshot.needsYou
    working = snapshot.working
    headline = snapshot.headline
    lead = snapshot.lead
    stale = snapshot.words.stale
    title = snapshot.words.title
  }
}
