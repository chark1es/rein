import ActivityKit
import SwiftUI
import WidgetKit

/// The Live Activity on the Lock Screen and in the Dynamic Island: how many
/// agents need the person, how many are working, and the first of them.
///
/// The app updates it while it runs (ADR-118); iOS greys it once the content
/// passes its stale date, and the view then says to open rein.
struct AgentsLiveActivity: Widget {
  var body: some WidgetConfiguration {
    ActivityConfiguration(for: AgentsActivityAttributes.self) { context in
      AgentsActivityBanner(state: context.state, stale: context.isStale)
        .padding(.horizontal, 16)
        .padding(.vertical, 14)
        .widgetURL(context.state.lead?.link)
    } dynamicIsland: { context in
      DynamicIsland {
        DynamicIslandExpandedRegion(.leading) {
          HStack(spacing: 6) {
            GlanceWordmark()
            if context.state.needsYou > 0 {
              Circle().fill(GlanceStyle.accent).frame(width: 7, height: 7)
            }
          }
          .padding(.leading, 4)
        }
        DynamicIslandExpandedRegion(.trailing) {
          Text(context.isStale ? context.state.stale : context.state.headline)
            .font(.system(size: 12).monospacedDigit())
            .foregroundStyle(.secondary)
            .lineLimit(1)
            .minimumScaleFactor(0.9)
            .padding(.trailing, 4)
        }
        DynamicIslandExpandedRegion(.bottom) {
          if let lead = context.state.lead {
            GlanceRowView(row: lead, compact: true)
              .padding(.horizontal, 6)
          }
        }
      } compactLeading: {
        if context.state.needsYou > 0 {
          Circle().fill(GlanceStyle.accent).frame(width: 8, height: 8)
        } else {
          Image(systemName: "circle.dotted").foregroundStyle(.secondary)
        }
      } compactTrailing: {
        Text(verbatim: "\(context.state.needsYou > 0 ? context.state.needsYou : context.state.working)")
          .font(.system(size: 13, weight: .semibold).monospacedDigit())
      } minimal: {
        Text(verbatim: "\(context.state.needsYou > 0 ? context.state.needsYou : context.state.working)")
          .font(.system(size: 12, weight: .semibold).monospacedDigit())
          .foregroundStyle(context.state.needsYou > 0 ? GlanceStyle.accent : .primary)
      }
      .widgetURL(context.state.lead?.link)
    }
  }
}

struct AgentsActivityBanner: View {
  let state: GlanceActivityState
  let stale: Bool

  var body: some View {
    VStack(alignment: .leading, spacing: 8) {
      HStack(alignment: .firstTextBaseline, spacing: 8) {
        GlanceWordmark()
        Text(stale ? state.stale : state.headline)
          .font(.system(size: 15, weight: .semibold).monospacedDigit())
          .lineLimit(1)
        Spacer(minLength: 0)
      }
      if let lead = state.lead {
        GlanceRowView(row: lead)
      }
    }
    .opacity(stale ? 0.8 : 1)
  }
}
