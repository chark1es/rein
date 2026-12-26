import ActivityKit
import Foundation
import ReinGlance
import Tauri
import WidgetKit

class GlanceSyncArgs: Decodable {
  /// The snapshot as JSON text, checked for shape and size by the Rust shell.
  let snapshot: String
  let liveActivity: Bool
}

class HomeWidgetsSyncArgs: Decodable {
  /// The widgets as JSON text, checked for shape and size by the Rust shell.
  let snapshot: String
}

/// The app's side of the iPhone's widget and Live Activity (ADR-118), and of
/// the widgets agents keep (ADR-260).
///
/// `glanceSync` writes the snapshot into the App Group the widget reads and
/// asks WidgetKit to redraw, then starts, updates or ends the one Live
/// Activity. `glanceStatus` reports what this build can do, so the shared UI
/// offers only what works: a build made without the widget extension (no
/// `REIN_IOS_WIDGETS=1` when the project was generated) answers false for all.
class ReinGlancePlugin: Plugin {
  @objc public func glanceStatus(_ invoke: Invoke) {
    var payload: JsonObject = [:]
    payload["widgets"] = GlanceSupport.widgets
    payload["liveActivities"] = GlanceSupport.liveActivities
    payload["liveActivitiesAllowed"] = GlanceSupport.liveActivitiesAllowed
    invoke.resolve(payload)
  }

  @objc public func glanceSync(_ invoke: Invoke) throws {
    let args = try invoke.parseArgs(GlanceSyncArgs.self)
    guard let snapshot = GlanceSnapshot.decode(args.snapshot) else {
      invoke.reject("the glance snapshot could not be read")
      return
    }
    if GlanceSupport.widgets, let defaults = GlanceStore.sharedDefaults() {
      GlanceStore.write(args.snapshot, to: defaults)
      WidgetCenter.shared.reloadAllTimelines()
    }
    if #available(iOS 16.2, *) {
      GlanceLiveActivity.apply(snapshot, enabled: args.liveActivity)
    }
    invoke.resolve()
  }

  @objc public func homeWidgetsStatus(_ invoke: Invoke) {
    var payload: JsonObject = [:]
    payload["available"] = GlanceSupport.homeWidgets
    invoke.resolve(payload)
  }

  @objc public func homeWidgetsSync(_ invoke: Invoke) throws {
    let args = try invoke.parseArgs(HomeWidgetsSyncArgs.self)
    guard HomeWidgets.decode(args.snapshot) != nil else {
      invoke.reject("the phone widgets could not be read")
      return
    }
    if GlanceSupport.homeWidgets, let defaults = GlanceStore.sharedDefaults() {
      GlanceStore.writeHomeWidgets(args.snapshot, to: defaults)
      // The kind `CustomWidget` in the extension registers.
      WidgetCenter.shared.reloadTimelines(ofKind: "dev.spwnd.rein.custom")
    }
    invoke.resolve()
  }
}

enum GlanceSupport {
  /// The widget extension is embedded in this build: only a project
  /// generated with `REIN_IOS_WIDGETS=1` has it.
  static var extensionPresent: Bool {
    guard let plugins = Bundle.main.builtInPlugInsURL else { return false }
    let appex = plugins.appendingPathComponent("ReinWidgets.appex", isDirectory: true)
    return FileManager.default.fileExists(atPath: appex.path)
  }

  /// The extension is here and the App Group container exists (the
  /// entitlement), so the widget can read what the app writes.
  static var widgets: Bool {
    extensionPresent && GlanceStore.sharedDefaults() != nil
  }

  /// Picking which of the agents' widgets to show needs iOS 17 (ADR-260).
  static var homeWidgets: Bool {
    guard #available(iOS 17.0, *) else { return false }
    return widgets
  }

  /// iOS 16.2 or later, with the extension that draws the activity and the
  /// app's `NSSupportsLiveActivities` (apps/mobile/src-tauri/Info.plist).
  static var liveActivities: Bool {
    guard #available(iOS 16.2, *) else { return false }
    return extensionPresent
      && Bundle.main.object(forInfoDictionaryKey: "NSSupportsLiveActivities") as? Bool == true
  }

  /// The person has not turned Live Activities off for rein in iOS Settings.
  static var liveActivitiesAllowed: Bool {
    guard #available(iOS 16.2, *) else { return false }
    return ActivityAuthorizationInfo().areActivitiesEnabled
  }
}

@available(iOS 16.2, *)
enum GlanceLiveActivity {
  /// Guards `tail`: a sync can arrive on any thread.
  private static let lock = NSLock()
  /// The last queued reconcile. Each one waits for the one before it, so only
  /// one at a time reads the running activities and decides; two syncs close
  /// together can no longer both see none and both start one.
  private static var tail: Task<Void, Never>?

  /// Keeps exactly one activity while something needs the person or works,
  /// and the switch is on; none otherwise.
  static func apply(_ snapshot: GlanceSnapshot, enabled: Bool) {
    let content = ActivityContent(
      state: GlanceActivityState(snapshot: snapshot),
      staleDate: snapshot.staleDate
    )
    let wanted =
      enabled && GlanceSupport.liveActivities && GlanceSupport.liveActivitiesAllowed
      && !snapshot.isEmpty
    lock.lock()
    defer { lock.unlock() }
    let previous = tail
    tail = Task {
      await previous?.value
      await reconcile(content, wanted: wanted)
    }
  }

  /// Runs only inside the queue above, so what it reads of the running
  /// activities is still true when it acts on it: a request made by the one
  /// before is already in `activities`, and this one updates it.
  private static func reconcile(
    _ content: ActivityContent<GlanceActivityState>, wanted: Bool
  ) async {
    let running = Activity<AgentsActivityAttributes>.activities
    guard wanted else {
      for activity in running {
        await activity.end(nil, dismissalPolicy: .immediate)
      }
      return
    }
    // A second one can only come from an older build's race; keep the first.
    for extra in running.dropFirst() {
      await extra.end(nil, dismissalPolicy: .immediate)
    }
    if let current = running.first {
      await current.update(content)
    } else {
      // iOS only lets an app in the foreground start one; a refusal here
      // (the app went to the background first) is retried with the next
      // snapshot.
      _ = try? Activity.request(
        attributes: AgentsActivityAttributes(), content: content, pushType: nil)
    }
  }
}

@_cdecl("init_plugin_rein_glance")
public func initPluginGlance() -> Plugin {
  return ReinGlancePlugin()
}
