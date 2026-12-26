import Foundation
import Tauri
import UIKit

class ShareTextArgs: Decodable {
  let text: String
  /// Android's chooser shows it; iOS's sheet shares the text alone.
  let title: String?
}

class ShareFileArgs: Decodable {
  /// A copy in the app's cache folder, written by `share_file.rs`.
  let path: String
  /// Android's intent needs it; iOS reads the type from the file.
  let mime: String
}

/// Hands text (ADR-118) or a file (ADR-260) to the system share sheet.
///
/// The command surface matches Android's `SharePlugin`: `shareText` takes
/// `{ text, title? }`, `shareFile` takes `{ path, mime }`, and both resolve
/// once the sheet has been shown, or reject when there is nothing to share or
/// no screen to show it on.
class ReinSharePlugin: Plugin {
  @objc public func shareText(_ invoke: Invoke) throws {
    let args = try invoke.parseArgs(ShareTextArgs.self)
    guard !args.text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
      invoke.reject("there is nothing to share")
      return
    }
    present([args.text], for: invoke)
  }

  @objc public func shareFile(_ invoke: Invoke) throws {
    let args = try invoke.parseArgs(ShareFileArgs.self)
    guard FileManager.default.fileExists(atPath: args.path) else {
      invoke.reject("there is nothing to share")
      return
    }
    present([URL(fileURLWithPath: args.path)], for: invoke)
  }

  private func present(_ items: [Any], for invoke: Invoke) {
    DispatchQueue.main.async {
      guard let presenter = Self.topViewController(from: self.manager.viewController) else {
        invoke.reject("the share sheet has no screen to open on")
        return
      }
      let sheet = UIActivityViewController(activityItems: items, applicationActivities: nil)
      // On iPad the sheet is a popover and needs an anchor: the screen's centre.
      if let popover = sheet.popoverPresentationController {
        popover.sourceView = presenter.view
        popover.sourceRect = CGRect(
          x: presenter.view.bounds.midX, y: presenter.view.bounds.midY, width: 0, height: 0)
        popover.permittedArrowDirections = []
      }
      presenter.present(sheet, animated: true) {
        invoke.resolve()
      }
    }
  }

  /// The controller on top, so the sheet opens over anything already presented.
  private static func topViewController(from root: UIViewController?) -> UIViewController? {
    var top = root
    while let presented = top?.presentedViewController {
      top = presented
    }
    return top
  }
}

@_cdecl("init_plugin_rein_share")
public func initPluginShare() -> Plugin {
  return ReinSharePlugin()
}
