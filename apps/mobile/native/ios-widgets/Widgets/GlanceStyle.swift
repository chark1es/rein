import SwiftUI
import UIKit
import WidgetKit

/// rein's look on the glance surfaces: system type and ground, one accent
/// that means "you're needed" (DESIGN.md's `--accent`, oklch 0.54 0.18 258
/// in light and 0.56 0.17 258 in dark), and secondary text for the rest.
enum GlanceStyle {
  static let accent = Color(
    UIColor { traits in
      traits.userInterfaceStyle == .dark
        ? UIColor(red: 42.0 / 255.0, green: 113.0 / 255.0, blue: 214.0 / 255.0, alpha: 1)
        : UIColor(red: 27.0 / 255.0, green: 106.0 / 255.0, blue: 212.0 / 255.0, alpha: 1)
    })
}

/// The mark for one thread: the blue dot for "needs you", a quiet dotted
/// circle for working, the same grammar as the thread list.
struct GlanceMark: View {
  let state: GlanceState
  var size: CGFloat = 8

  var body: some View {
    if state.needsYou {
      Circle()
        .fill(GlanceStyle.accent)
        .frame(width: size, height: size)
        .frame(width: size + 6, height: size + 6)
    } else {
      Image(systemName: "circle.dotted")
        .font(.system(size: size + 3, weight: .semibold))
        .foregroundStyle(.secondary)
        .frame(width: size + 6, height: size + 6)
    }
  }
}

/// The lowercase wordmark: rein has no logo block.
struct GlanceWordmark: View {
  var body: some View {
    Text(verbatim: "rein")
      .font(.system(size: 13, weight: .semibold))
      .foregroundStyle(.secondary)
  }
}

/// One thread: its mark, title and "project · state" line.
struct GlanceRowView: View {
  let row: GlanceRow
  var compact = false

  var body: some View {
    HStack(alignment: .firstTextBaseline, spacing: 8) {
      GlanceMark(state: row.state)
        .alignmentGuide(.firstTextBaseline) { dimensions in dimensions[VerticalAlignment.center] + 4 }
      VStack(alignment: .leading, spacing: 2) {
        Text(row.title)
          .font(.system(size: compact ? 13 : 14, weight: .medium))
          .lineLimit(1)
        Text(row.detail)
          .monospacedDigit()
          .font(.system(size: compact ? 11 : 12))
          .foregroundStyle(.secondary)
          .lineLimit(1)
      }
      Spacer(minLength: 0)
    }
    .accessibilityElement(children: .combine)
  }
}

extension View {
  /// iOS 17 draws a widget's background itself; earlier releases use the view's.
  @ViewBuilder
  func glanceBackground() -> some View {
    if #available(iOSApplicationExtension 17.0, *) {
      containerBackground(for: .widget) { Color(UIColor.systemBackground) }
    } else {
      background(Color(UIColor.systemBackground))
    }
  }
}
