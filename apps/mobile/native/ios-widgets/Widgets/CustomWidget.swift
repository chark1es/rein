import AppIntents
import SwiftUI
import WidgetKit

/// A widget from the app's list, as the "Edit Widget" picker shows it.
@available(iOS 17.0, *)
struct HomeWidgetEntity: AppEntity {
  static var typeDisplayRepresentation: TypeDisplayRepresentation = "Widget"
  static var defaultQuery = HomeWidgetQuery()

  let id: String
  let title: String

  var displayRepresentation: DisplayRepresentation {
    DisplayRepresentation(title: "\(title)")
  }
}

/// Reads the list the app wrote. It runs nothing and changes nothing.
@available(iOS 17.0, *)
struct HomeWidgetQuery: EntityQuery {
  /// A widget that was removed is still answered, so the home screen says it
  /// is gone instead of iOS quietly showing another one in its place.
  func entities(for identifiers: [String]) async throws -> [HomeWidgetEntity] {
    let list = HomeWidgetProvider.read()
    return identifiers.map { id in
      HomeWidgetEntity(id: id, title: list?.card(id)?.title ?? "rein")
    }
  }

  func suggestedEntities() async throws -> [HomeWidgetEntity] {
    (HomeWidgetProvider.read()?.widgets ?? []).map { HomeWidgetEntity(id: $0.id, title: $0.title) }
  }

  func defaultResult() async -> HomeWidgetEntity? {
    try? await suggestedEntities().first
  }
}

@available(iOS 17.0, *)
struct ChooseHomeWidget: WidgetConfigurationIntent {
  static var title: LocalizedStringResource = "Widget"

  @Parameter(title: "Widget")
  var widget: HomeWidgetEntity?
}

struct HomeWidgetEntry: TimelineEntry {
  let date: Date
  let card: HomeWidgetCard?
  /// Why there is no card, in the app's language; nil before the app ran.
  let note: String?
}

/// The app asks WidgetKit to reload whenever it writes a new list, so the
/// timeline is the one entry that is true now.
@available(iOS 17.0, *)
struct HomeWidgetProvider: AppIntentTimelineProvider {
  static func read() -> HomeWidgets? {
    GlanceStore.sharedDefaults().flatMap(GlanceStore.readHomeWidgets(from:))
  }

  func placeholder(in context: Context) -> HomeWidgetEntry {
    HomeWidgetEntry(date: Date(), card: nil, note: nil)
  }

  func snapshot(for configuration: ChooseHomeWidget, in context: Context) async -> HomeWidgetEntry {
    entry(for: configuration)
  }

  func timeline(for configuration: ChooseHomeWidget, in context: Context) async -> Timeline<
    HomeWidgetEntry
  > {
    Timeline(entries: [entry(for: configuration)], policy: .never)
  }

  private func entry(for configuration: ChooseHomeWidget) -> HomeWidgetEntry {
    let list = Self.read()
    guard let chosen = configuration.widget else {
      return HomeWidgetEntry(date: Date(), card: nil, note: list?.words.choose)
    }
    let card = list?.card(chosen.id)
    return HomeWidgetEntry(date: Date(), card: card, note: card == nil ? list?.words.gone : nil)
  }
}

/// A widget an agent keeps, on the home screen only (ADR-276). It has no
/// Lock Screen family, and its content is hidden wherever iOS shows
/// home-screen widgets on a locked phone.
@available(iOS 17.0, *)
struct CustomWidget: Widget {
  static let kind = "dev.spwnd.rein.custom"

  var body: some WidgetConfiguration {
    AppIntentConfiguration(
      kind: Self.kind, intent: ChooseHomeWidget.self, provider: HomeWidgetProvider()
    ) { entry in
      CustomWidgetView(entry: entry)
    }
    .configurationDisplayName(Text(verbatim: "rein custom"))
    .supportedFamilies([.systemSmall, .systemMedium, .systemLarge])
    .disfavoredLocations([.lockScreen, .standBy], for: [.systemSmall])
  }
}

@available(iOS 17.0, *)
struct CustomWidgetView: View {
  @Environment(\.widgetFamily) private var family
  @Environment(\.redactionReasons) private var redactions
  @Environment(\.widgetRenderingMode) private var rendering
  @Environment(\.showsWidgetContainerBackground) private var showsGround
  let entry: HomeWidgetEntry

  /// iOS redacts for privacy while the phone is locked. StandBy and the
  /// iPad's Lock Screen also draw a home-screen widget, without its ground;
  /// a tinted home screen drops the ground too, but renders it accented.
  private var hidden: Bool {
    redactions.contains(.privacy) || rendering == .vibrant
      || (!showsGround && rendering == .fullColor)
  }

  var body: some View {
    Group {
      if let card = entry.card, !hidden {
        content(card)
          .privacySensitive()
          .widgetURL(card.link)
      } else {
        VStack(spacing: 6) {
          GlanceWordmark()
          if let note = entry.note, !hidden {
            Text(note)
              .font(.system(size: 12))
              .foregroundStyle(.secondary)
              .multilineTextAlignment(.center)
          }
        }
      }
    }
    .glanceBackground()
  }

  private var shownRows: Int {
    switch family {
    case .systemLarge: return 5
    case .systemMedium: return 2
    default: return 1
    }
  }

  private func content(_ card: HomeWidgetCard) -> some View {
    VStack(alignment: .leading, spacing: 4) {
      Text(card.title)
        .font(.system(size: 13, weight: .semibold))
        .lineLimit(1)
      if let value = card.value {
        Text(value)
          .font(.system(size: 20, weight: .semibold).monospacedDigit())
          .lineLimit(1)
          .minimumScaleFactor(0.6)
      }
      if let detail = card.detail {
        Text(detail)
          .font(.system(size: 12))
          .foregroundStyle(.secondary)
          .lineLimit(family == .systemLarge ? 3 : 2)
      }
      if let progress = card.progress {
        ProgressView(value: Double(min(max(progress, 0), 100)), total: 100)
          .tint(.primary)
      }
      ForEach(Array(card.rows.prefix(shownRows).enumerated()), id: \.offset) { _, row in
        HStack(alignment: .firstTextBaseline, spacing: 8) {
          Text(row.label).foregroundStyle(.secondary)
          Spacer(minLength: 0)
          Text(row.value).monospacedDigit()
        }
        .font(.system(size: 12))
        .lineLimit(1)
        .accessibilityElement(children: .combine)
      }
      Spacer(minLength: 0)
      Text(card.updatedAt, format: .dateTime.month().day().hour().minute())
        .font(.caption2.monospacedDigit())
        .foregroundStyle(.secondary)
        .lineLimit(1)
    }
    .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
  }
}
