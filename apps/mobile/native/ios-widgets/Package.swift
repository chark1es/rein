// swift-tools-version:5.9
//
// The iPhone's glance surfaces (ADR-118): a home-screen widget and a Live
// Activity for the agents that need you and those working.
//
// `ReinGlance` is the model both sides share: the snapshot the app writes
// and the extension reads, where it lives (an App Group), when it is stale,
// the widgets agents keep (ADR-260), and the Live Activity's attributes. It is
// plain Foundation apart from the
// ActivityKit type, which is compiled for iOS only, so CI runs its tests on
// the macOS host with `swift test`.
//
// The app links it through `native/ios`'s `rein-glance` plugin. The widget
// extension (`Widgets/`) is not part of this package: it needs WidgetKit and
// an app-extension target, so `scripts/mobile-ios-notifications.sh` compiles
// `Sources/ReinGlance` and `Widgets` into the `ReinWidgets` target it adds to
// the generated Xcode project.

import PackageDescription

let package = Package(
  name: "rein-widgets",
  platforms: [
    .iOS(.v16),
    .macOS(.v13),
  ],
  products: [
    .library(name: "ReinGlance", targets: ["ReinGlance"])
  ],
  targets: [
    .target(name: "ReinGlance", path: "Sources/ReinGlance"),
    .testTarget(
      name: "ReinGlanceTests",
      dependencies: ["ReinGlance"],
      path: "Tests/ReinGlanceTests"
    ),
  ]
)
