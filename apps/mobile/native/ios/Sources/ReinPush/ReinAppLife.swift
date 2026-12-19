import Foundation
import UIKit
import WebKit

/// The app's life cycle as the shared UI needs it on iOS.
///
/// - A memory warning reaches the page as `rein-memory-pressure`
///   (`apps/ui/src/lib/platform/memoryPressure.ts`), which lets go of what it
///   can read again.
/// - Leaving the app starts a short background task, ended when the app is
///   active again or when iOS says time is up. iOS otherwise suspends the app
///   almost at once, so copying a code from another app or answering a message
///   would cost every connection. The shell reports how long the app was away
///   (`pausedMs` in `rein-app-resumed`), and a short trip only checks the
///   connections instead of replacing them. Whether WebKit keeps the page's
///   sockets running for the task's length needs a device check.
final class ReinAppLife {
  static let shared = ReinAppLife()

  /// `MEMORY_PRESSURE_EVENT` in `apps/ui/src/lib/platform/memoryPressure.ts`.
  private static let memoryPressureScript =
    "window.dispatchEvent(new Event('rein-memory-pressure'));"

  private weak var webView: WKWebView?
  private var observers: [NSObjectProtocol] = []
  private var shortTrip: UIBackgroundTaskIdentifier = .invalid

  private init() {}

  /// Starts watching, once; later calls only change the WebView.
  func attach(webView: WKWebView) {
    DispatchQueue.main.async {
      self.webView = webView
      guard self.observers.isEmpty else { return }
      let center = NotificationCenter.default
      self.observers = [
        center.addObserver(
          forName: UIApplication.didReceiveMemoryWarningNotification, object: nil, queue: .main
        ) { [weak self] _ in
          self?.memoryWarning()
        },
        center.addObserver(
          forName: UIApplication.willResignActiveNotification, object: nil, queue: .main
        ) { [weak self] _ in
          self?.beginShortTrip()
        },
        center.addObserver(
          forName: UIApplication.didBecomeActiveNotification, object: nil, queue: .main
        ) { [weak self] _ in
          self?.endShortTrip()
        },
      ]
    }
  }

  private func memoryWarning() {
    webView?.evaluateJavaScript(Self.memoryPressureScript)
  }

  private func beginShortTrip() {
    guard shortTrip == .invalid else { return }
    shortTrip = UIApplication.shared.beginBackgroundTask(withName: "rein-short-trip") {
      [weak self] in
      // Time is up: iOS suspends the app now, as it would have without this.
      self?.endShortTrip()
    }
  }

  private func endShortTrip() {
    guard shortTrip != .invalid else { return }
    UIApplication.shared.endBackgroundTask(shortTrip)
    shortTrip = .invalid
  }
}
