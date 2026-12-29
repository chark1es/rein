import UIKit
import WebKit
import XCTest

@testable import ReinPush

final class LaunchCoverTests: XCTestCase {
  @MainActor
  func testTapsReachThePageOnlyWhenTheCoverIsGone() {
    let view = WKWebView(frame: CGRect(x: 0, y: 0, width: 300, height: 600))
    let button = UIButton(frame: view.bounds)
    view.addSubview(button)
    let tap = CGPoint(x: 100, y: 100)
    XCTAssertTrue(view.hitTest(tap, with: nil) === button)
    let life = ReinAppLife.shared
    life.coverLaunch(view)
    XCTAssertFalse(view.hitTest(tap, with: nil) === button)
    life.uiDrawn()
    XCTAssertTrue(view.hitTest(tap, with: nil) === button)
  }
}
