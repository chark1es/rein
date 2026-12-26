import SwiftUI
import WidgetKit

/// The widget extension's entry point (ADR-118, ADR-276). It is compiled together with
/// `Sources/ReinGlance` into the `ReinWidgets` target that
/// `scripts/mobile-ios-notifications.sh` adds, so those types need no import.
@main
struct ReinWidgetsBundle: WidgetBundle {
  var body: some Widget {
    AgentsWidget()
    AgentsLiveActivity()
    // Choosing which widget to show needs iOS 17's app intents.
    if #available(iOS 17.0, *) {
      CustomWidget()
    }
  }
}
