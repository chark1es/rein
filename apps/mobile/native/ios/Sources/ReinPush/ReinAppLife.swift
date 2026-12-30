import Foundation
import Network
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
/// - Another usable network (Wi-Fi to cellular, or one back after none) reaches
///   the page as `rein-network-changed`, as Android's does (ADR-221): the
///   client re-dials at once instead of waiting for the old path to time out.
final class ReinAppLife {
  static let shared = ReinAppLife()

  /// `MEMORY_PRESSURE_EVENT` in `apps/ui/src/lib/platform/memoryPressure.ts`.
  private static let memoryPressureScript =
    "window.dispatchEvent(new Event('rein-memory-pressure'));"
  /// `NETWORK_CHANGED_EVENT` in `apps/ui/src/lib/client/client.ts`.
  private static let networkChangedScript =
    "window.dispatchEvent(new Event('rein-network-changed'));"
  /// A handoff reports several paths in a row; the page hears of the last.
  private static let networkSettles: TimeInterval = 0.5

  private weak var launchCover: UIView?
  private weak var webView: WKWebView?
  private var observers: [NSObjectProtocol] = []
  private var shortTrip: UIBackgroundTaskIdentifier = .invalid
  /// Main queue only, like everything here. Kept for the app's life: a
  /// cancelled monitor cannot start again.
  private let pathMonitor = NWPathMonitor()
  private var networkWake = NetworkPathWake()
  private var networkSettling: DispatchWorkItem?

  private init() {}

  /// Starts watching, once; later calls only change the WebView.
  func attach(webView: WKWebView) {
    DispatchQueue.main.async {
      self.webView = webView
      guard self.observers.isEmpty else { return }
      self.coverLaunch(webView)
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
          // A change held back while the app was away.
          self?.settleNetwork()
        },
      ]
      #if DEBUG
      // Exercise interactive dismissal on devices before enabling in store builds.
      for name in [UIResponder.keyboardWillShowNotification, UIResponder.keyboardWillHideNotification] {
        self.observers.append(
          center.addObserver(forName: name, object: nil, queue: .main) { [weak self] note in
            self?.keyboardWillChange(note)
          })
      }
      #endif
      self.pathMonitor.pathUpdateHandler = { [weak self] path in
        self?.networkPath(path)
      }
      self.pathMonitor.start(queue: .main)
    }
  }

  /// Use the launch screen's dynamic colour until WebKit has its own page.
  /// Never wait on the page to release a failed or stalled start.
  func coverLaunch(_ view: WKWebView) {
    let ground = UIColor(named: "ReinGround") ?? .systemBackground
    view.window?.backgroundColor = ground
    view.superview?.backgroundColor = ground
    view.backgroundColor = ground
    view.underPageBackgroundColor = ground
    view.scrollView.backgroundColor = ground
    let cover = UIView(frame: view.bounds)
    cover.autoresizingMask = [.flexibleWidth, .flexibleHeight]
    cover.backgroundColor = ground
    // A tap during launch must not press a control hidden behind the cover.
    cover.isUserInteractionEnabled = true
    cover.accessibilityViewIsModal = true
    view.addSubview(cover)
    launchCover = cover
    DispatchQueue.main.asyncAfter(deadline: .now() + 1.5) { [weak self] in
      self?.uiDrawn()
    }
  }

  func uiDrawn() {
    launchCover?.removeFromSuperview()
    launchCover = nil
  }

  /// Only a full-width keyboard docked to this window can predict its
  /// covered height. Floating keyboards leave the visual viewport in charge.
  private func keyboardWillChange(_ note: Notification) {
    guard let view = webView, let window = view.window,
      let screen = window.windowScene?.screen,
      let info = note.userInfo,
      let frame = info[UIResponder.keyboardFrameEndUserInfoKey] as? CGRect,
      let duration = info[UIResponder.keyboardAnimationDurationUserInfoKey] as? Double,
      duration.isFinite, duration > 0, !UIAccessibility.isReduceMotionEnabled,
      info[UIResponder.keyboardIsLocalUserInfoKey] as? Bool != false
    else { return }
    let hiding = note.name == UIResponder.keyboardWillHideNotification
    let local = view.convert(frame, from: screen.coordinateSpace)
    let covered = view.bounds.intersection(local)
    guard hiding || (!covered.isNull && covered.width >= view.bounds.width - 1
      && covered.maxY >= view.bounds.maxY - 1) else { return }
    let height = hiding ? 0 : Int(covered.height.rounded())
    let milliseconds = Int((duration * 1_000).rounded())
    let curve = info[UIResponder.keyboardAnimationCurveUserInfoKey] as? Int ?? 0
    view.evaluateJavaScript(
      "window.dispatchEvent(new CustomEvent('rein-keyboard-will-change', " +
        "{ detail: { height: \(height), durationMs: \(milliseconds), curve: \(curve) } }));")
  }

  private func networkPath(_ path: NWPath) {
    let route =
      path.status == .satisfied
      ? NetworkPathWake.route(
        interfaces: path.availableInterfaces.map {
          (name: $0.name, physical: $0.type != .other)
        })
      : nil
    // Every report restarts the wait, so a burst ends in one event. One that
    // ends without a network sends none and is remembered.
    if networkWake.report(route: route) { settleNetwork() } else { networkSettling?.cancel() }
  }

  /// Tells the page about a changed network once the reports stop coming.
  private func settleNetwork() {
    networkSettling?.cancel()
    guard networkWake.due else { return }
    let settled = DispatchWorkItem { [weak self] in
      guard let self, let webView = self.webView else { return }
      // In the background iOS may suspend the page before it can dial; the
      // change stays due until the app is active again.
      guard UIApplication.shared.applicationState == .active else { return }
      guard self.networkWake.settle() else { return }
      webView.evaluateJavaScript(Self.networkChangedScript)
    }
    networkSettling = settled
    DispatchQueue.main.asyncAfter(deadline: .now() + Self.networkSettles, execute: settled)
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
