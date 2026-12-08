// swift-tools-version:5.9
//
// Local Swift package for rein's iOS native code.
//
// `src-tauri/build.rs` copies Tauri's iOS API package into `.tauri/tauri-api`
// and calls `link_apple_library` once per product, so these packages are
// compiled into the app's Rust static library exactly like a Tauri plugin's
// native code. Every target is a static library with its own `init_plugin_*`
// entry point.

import PackageDescription

let package = Package(
  name: "rein-secret-store",
  platforms: [
    .iOS(.v16)
  ],
  products: [
    .library(
      name: "rein-secret-store",
      type: .static,
      targets: ["ReinSecretStore"]
    ),
    .library(
      name: "rein-push",
      type: .static,
      targets: ["ReinPush"]
    ),
    .library(
      name: "rein-share",
      type: .static,
      targets: ["ReinShare"]
    ),
    .library(
      name: "rein-glance",
      type: .static,
      targets: ["ReinGlancePlugin"]
    ),
  ],
  dependencies: [
    .package(name: "Tauri", path: "../.tauri/tauri-api"),
    // The snapshot model the widget extension shares (ADR-118).
    .package(name: "rein-widgets", path: "../ios-widgets"),
  ],
  targets: [
    .target(
      name: "ReinSecretStore",
      dependencies: [
        .byName(name: "Tauri")
      ],
      path: "Sources/ReinSecretStore"
    ),
    .target(
      name: "ReinPush",
      dependencies: [
        .byName(name: "Tauri")
      ],
      path: "Sources/ReinPush"
    ),
    .target(
      name: "ReinShare",
      dependencies: [
        .byName(name: "Tauri")
      ],
      path: "Sources/ReinShare"
    ),
    .target(
      name: "ReinGlancePlugin",
      dependencies: [
        .byName(name: "Tauri"),
        .product(name: "ReinGlance", package: "rein-widgets"),
      ],
      path: "Sources/ReinGlancePlugin"
    ),
    .testTarget(
      name: "ReinPushTests",
      dependencies: ["ReinPush"],
      path: "Tests/ReinPushTests"
    ),
  ]
)
