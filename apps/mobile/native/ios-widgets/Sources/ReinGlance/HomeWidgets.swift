import Foundation

/// One label with its value.
public struct HomeWidgetLine: Codable, Hashable, Sendable {
  public var label: String
  public var value: String
}

/// One widget an agent keeps (ADR-260), as the app wrote it
/// (`apps/ui/src/features/homeWidgets/native.ts`). It is text of a fixed
/// shape: nothing in it runs, loads or acts.
public struct HomeWidgetCard: Codable, Hashable, Sendable, Identifiable {
  public var id: String
  public var title: String
  public var value: String?
  public var detail: String?
  /// Percent, 0 to 100.
  public var progress: Int?
  public var rows: [HomeWidgetLine]
  /// The thread that keeps the widget.
  public var url: String
  /// When the content changed, in milliseconds since 1970.
  public var at: Double

  public var updatedAt: Date { Date(timeIntervalSince1970: at / 1000) }

  /// The thread's link, only if it is one of rein's own.
  public var link: URL? { ThreadLink.url(url) }
}

/// The words the extension draws itself, in the app's language.
public struct HomeWidgetWords: Codable, Hashable, Sendable {
  public var choose: String
  public var gone: String
}

/// Every widget the person can put on a home screen.
public struct HomeWidgets: Codable, Hashable, Sendable {
  /// The version this extension reads; the app writes `v: 1`.
  public static let version = 1

  public var v: Int
  public var widgets: [HomeWidgetCard]
  public var words: HomeWidgetWords

  public func card(_ id: String) -> HomeWidgetCard? { widgets.first { $0.id == id } }

  /// Reads the app's JSON; another version or broken text is no list.
  public static func decode(_ text: String) -> HomeWidgets? {
    guard let data = text.data(using: .utf8),
      let list = try? JSONDecoder().decode(HomeWidgets.self, from: data),
      list.v == version
    else { return nil }
    return list
  }
}

/// The only links a widget may open: rein's own, to a thread.
public enum ThreadLink {
  public static func url(_ text: String) -> URL? {
    guard let link = URL(string: text), link.scheme == "rein", link.host == "thread" else {
      return nil
    }
    return link
  }
}

extension GlanceStore {
  static let homeWidgetsKey = "rein.homeWidgets"

  public static func writeHomeWidgets(_ text: String, to defaults: UserDefaults) {
    defaults.set(text, forKey: homeWidgetsKey)
  }

  public static func readHomeWidgets(from defaults: UserDefaults) -> HomeWidgets? {
    defaults.string(forKey: homeWidgetsKey).flatMap(HomeWidgets.decode)
  }
}
