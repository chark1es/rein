import XCTest

@testable import ReinPush

final class NetworkPathWakeTests: XCTestCase {
  func testTheNetworkAtTheStartIsNoChange() {
    var wake = NetworkPathWake()
    XCTAssertFalse(wake.report(route: "en0"))
    XCTAssertFalse(wake.report(route: "en0"))
    XCTAssertFalse(wake.settle())
  }

  func testAnotherNetworkWakesOnce() {
    var wake = NetworkPathWake()
    _ = wake.report(route: "en0")
    XCTAssertTrue(wake.report(route: "pdp_ip0"))
    XCTAssertTrue(wake.settle())
    XCTAssertFalse(wake.settle())
    XCTAssertFalse(wake.report(route: "pdp_ip0"))
  }

  func testLosingTheNetworkWaitsForAUsableOne() {
    var wake = NetworkPathWake()
    _ = wake.report(route: "en0")
    XCTAssertFalse(wake.report(route: nil))
    XCTAssertFalse(wake.settle())
    // The same Wi-Fi again: the sockets it had are gone.
    XCTAssertTrue(wake.report(route: "en0"))
    XCTAssertTrue(wake.settle())
  }

  func testAStartWithoutANetworkWakesOnTheFirstOne() {
    var wake = NetworkPathWake()
    XCTAssertFalse(wake.report(route: nil))
    XCTAssertTrue(wake.report(route: "en0"))
    XCTAssertTrue(wake.settle())
  }

  func testABurstWakesOnceEvenWhenItEndsWhereItBegan() {
    var wake = NetworkPathWake()
    _ = wake.report(route: "en0")
    _ = wake.report(route: "pdp_ip0")
    XCTAssertTrue(wake.report(route: "en0"))
    XCTAssertTrue(wake.settle())
    XCTAssertFalse(wake.settle())
  }

  func testARouteIsTheVpnAndTheFirstPhysicalInterface() {
    XCTAssertEqual(
      NetworkPathWake.route(interfaces: [("en0", true), ("pdp_ip0", true)]), "en0")
    XCTAssertEqual(
      NetworkPathWake.route(interfaces: [("utun4", false), ("pdp_ip0", true)]), "utun4,pdp_ip0")
    XCTAssertEqual(NetworkPathWake.route(interfaces: []), "")
  }
}
