import Foundation
import Tauri
import UIKit
import UserNotifications
import WebKit

private struct HapticArgs: Decodable {
  let kind: String
}

class PushForegroundArgs: Decodable {
  let threadId: String?
}

class PushEnabledArgs: Decodable {
  let enabled: Bool
}

/// iOS push bridge (ADR-052).
///
/// The command surface and response shapes match the Android `PushPlugin`:
/// `push_status` resolves the same fields, `push_token` resolves
/// `{ "token": string }`, and the other three commands resolve with no payload.
/// The shared UI therefore needs no iOS-specific branch beyond detecting the
/// platform.
class ReinPushPlugin: Plugin {
  override public func load(webview: WKWebView) {
    ReinPushCenter.shared.attach(webView: webview)
    ReinPushCenter.shared.install()
    // Memory warnings and the short-trip grace (`ReinAppLife.swift`).
    ReinAppLife.shared.attach(webView: webview)
  }

  @objc public func uiDrawn(_ invoke: Invoke) {
    DispatchQueue.main.async {
      ReinAppLife.shared.uiDrawn()
      invoke.resolve()
    }
  }

  @objc public func haptic(_ invoke: Invoke) throws {
    let args = try invoke.parseArgs(HapticArgs.self)
    DispatchQueue.main.async {
      defer { invoke.resolve() }
      guard UIApplication.shared.applicationState == .active else { return }
      switch args.kind {
      case "selection": UISelectionFeedbackGenerator().selectionChanged()
      case "impact": UIImpactFeedbackGenerator(style: .light).impactOccurred()
      case "success": UINotificationFeedbackGenerator().notificationOccurred(.success)
      case "error": UINotificationFeedbackGenerator().notificationOccurred(.error)
      default: break
      }
    }
  }

  @objc public func pushStatus(_ invoke: Invoke) {
    ReinPushCenter.shared.status { payload in
      invoke.resolve(payload)
    }
  }

  @objc public func pushRequestPermission(_ invoke: Invoke) {
    ReinPushCenter.shared.requestPermission { error in
      if let error {
        invoke.reject(error.localizedDescription)
      } else {
        invoke.resolve()
      }
    }
  }

  @objc public func pushToken(_ invoke: Invoke) {
    ReinPushCenter.shared.token { result in
      switch result {
      case .success(let token):
        var payload: JsonObject = [:]
        payload["token"] = token
        invoke.resolve(payload)
      case .failure(let error):
        invoke.reject(error.localizedDescription)
      }
    }
  }

  @objc public func pushSetForegroundThread(_ invoke: Invoke) throws {
    let args = try invoke.parseArgs(PushForegroundArgs.self)
    let trimmed = args.threadId?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
    DispatchQueue.main.async {
      ReinPushCenter.shared.openThread = trimmed.isEmpty ? nil : trimmed
      invoke.resolve()
    }
  }

  /// Returns the link a tap buffered before the page was ready, once.
  ///
  /// iOS has no page to dispatch an event to while the app is cold-starting,
  /// so the delegate keeps the tap until the shared UI reads it here after
  /// installing its deep-link listener.
  @objc public func pushTakePendingLink(_ invoke: Invoke) {
    ReinPushCenter.shared.takePendingLink { link in
      var payload: JsonObject = [:]
      payload["url"] = link.map { $0 as Any } ?? NSNull()
      invoke.resolve(payload)
    }
  }

  /// Mirrors the shared UI's switch so the delegate can drop alerts while off.
  @objc public func pushSetEnabled(_ invoke: Invoke) throws {
    let args = try invoke.parseArgs(PushEnabledArgs.self)
    DispatchQueue.main.async {
      ReinPushCenter.shared.enabled = args.enabled
      invoke.resolve()
    }
  }
}

@_cdecl("init_plugin_rein_push")
public func initPluginPush() -> Plugin {
  // Runs during launch: the delegate must be in place before a cold-start
  // tap is delivered, so it is not left for `load(webview:)`.
  ReinPushCenter.shared.installDelegate()
  return ReinPushPlugin()
}
