import SwiftUI
import WidgetKit

struct GlanceEntry: TimelineEntry {
  let date: Date
  /// Nil until the app has written one, or when this build has no App Group.
  let snapshot: GlanceSnapshot?

  var stale: Bool { snapshot?.isStale(at: date) ?? false }
}

/// Reads the snapshot the app wrote. The app asks WidgetKit to reload
/// whenever it writes a new one; the timeline only adds the moment the
/// snapshot turns stale, so an old one is never shown as current.
struct GlanceProvider: TimelineProvider {
  func placeholder(in context: Context) -> GlanceEntry {
    GlanceEntry(date: Date(), snapshot: nil)
  }

  func getSnapshot(in context: Context, completion: @escaping (GlanceEntry) -> Void) {
    completion(GlanceEntry(date: Date(), snapshot: read()))
  }

  func getTimeline(in context: Context, completion: @escaping (Timeline<GlanceEntry>) -> Void) {
    let now = Date()
    let snapshot = read()
    var entries = [GlanceEntry(date: now, snapshot: snapshot)]
    if let snapshot, snapshot.staleDate > now {
      entries.append(GlanceEntry(date: snapshot.staleDate, snapshot: snapshot))
    }
    completion(Timeline(entries: entries, policy: .never))
  }

  private func read() -> GlanceSnapshot? {
    GlanceStore.sharedDefaults().flatMap(GlanceStore.read(from:))
  }
}

/// The home-screen and Lock Screen widget: which agents need you, and which
/// are working, on the machine the app last talked to.
struct AgentsWidget: Widget {
  var body: some WidgetConfiguration {
    StaticConfiguration(kind: "dev.spwnd.rein.agents", provider: GlanceProvider()) { entry in
      AgentsWidgetView(entry: entry)
    }
    .configurationDisplayName(Text(verbatim: "rein"))
    .supportedFamilies([.systemSmall, .systemMedium, .systemLarge, .accessoryRectangular])
  }
}

struct AgentsWidgetView: View {
  @Environment(\.widgetFamily) private var family
  let entry: GlanceEntry

  var body: some View {
    content
      // The first thread that needs you; with none, a tap just opens rein.
      .widgetURL(entry.snapshot?.lead?.link)
      .glanceBackground()
  }

  @ViewBuilder
  private var content: some View {
    if let snapshot = entry.snapshot {
      switch family {
      case .accessoryRectangular:
        lockScreen(snapshot)
      case .systemSmall:
        small(snapshot)
      default:
        list(snapshot, rows: family == .systemLarge ? 4 : 2)
      }
    } else {
      // Nothing written yet: the app has not run, or this build cannot share.
      VStack(spacing: 6) {
        GlanceWordmark()
        Image(systemName: "arrow.up.forward.app")
          .font(.system(size: 18))
          .foregroundStyle(.secondary)
      }
    }
  }

  private func footer(_ snapshot: GlanceSnapshot) -> some View {
    Group {
      if entry.stale {
        Text(snapshot.words.stale)
      } else {
        Text(snapshot.updatedAt, style: .time)
      }
    }
    .font(.caption2.monospacedDigit())
    .foregroundStyle(.secondary)
    .lineLimit(1)
  }

  private func small(_ snapshot: GlanceSnapshot) -> some View {
    VStack(alignment: .leading, spacing: 4) {
      HStack {
        Text(snapshot.words.title)
          .font(.system(size: 13, weight: .semibold))
        Spacer(minLength: 0)
        if snapshot.needsYou > 0 {
          Circle().fill(GlanceStyle.accent).frame(width: 8, height: 8)
        }
      }
      Text(snapshot.isEmpty ? snapshot.words.empty : snapshot.headline)
        .monospacedDigit()
        .font(.system(size: 15, weight: .semibold))
        .lineLimit(3)
        .foregroundStyle(snapshot.isEmpty ? .secondary : .primary)
      Spacer(minLength: 0)
      if let lead = snapshot.lead {
        Text(lead.title)
          .font(.system(size: 12))
          .foregroundStyle(.secondary)
          .lineLimit(2)
      }
      footer(snapshot)
    }
    .opacity(entry.stale ? 0.8 : 1)
    .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
  }

  private func list(_ snapshot: GlanceSnapshot, rows: Int) -> some View {
    VStack(alignment: .leading, spacing: 8) {
      HStack(alignment: .firstTextBaseline, spacing: 8) {
        Text(snapshot.words.title)
          .font(.system(size: 13, weight: .semibold))
        Text(snapshot.isEmpty ? snapshot.words.empty : snapshot.headline)
          .font(.system(size: 12).monospacedDigit())
          .foregroundStyle(.secondary)
          .lineLimit(1)
        Spacer(minLength: 0)
        footer(snapshot)
          .layoutPriority(1)
      }
      ForEach(snapshot.rows.prefix(rows)) { row in
        if let link = row.link {
          Link(destination: link) { GlanceRowView(row: row) }
        } else {
          GlanceRowView(row: row)
        }
      }
      Spacer(minLength: 0)
    }
    .opacity(entry.stale ? 0.8 : 1)
    .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
  }

  private func lockScreen(_ snapshot: GlanceSnapshot) -> some View {
    VStack(alignment: .leading, spacing: 2) {
      Text(entry.stale ? snapshot.words.stale : snapshot.isEmpty ? snapshot.words.empty : snapshot.headline)
        .font(.system(size: 14, weight: .semibold).monospacedDigit())
        .lineLimit(1)
      if let lead = snapshot.lead, !entry.stale {
        Text(lead.title).lineLimit(1)
        Text(lead.detail).lineLimit(1).foregroundStyle(.secondary)
      }
    }
    .frame(maxWidth: .infinity, alignment: .leading)
  }
}
