import Foundation
import XCTest

@testable import ReinGlance

final class GlanceSnapshotTests: XCTestCase {
  /// What `buildGlance` in apps/ui writes for one approval and one working thread.
  private let appJSON = """
    {"v":1,"at":1765195200000,"needsYou":1,"working":1,
     "headline":"1 needs you · 1 working",
     "rows":[
       {"id":"a1","title":"Fix the login test","detail":"api · Needs approval",
        "state":"approval","url":"rein://thread/a1"},
       {"id":"w1","title":"Bump deps","detail":"rein · Working",
        "state":"working","url":"rein://thread/w1"}],
     "words":{"empty":"No agents running","stale":"Open rein to refresh","title":"Agents"}}
    """

  func testReadsWhatTheAppWrites() throws {
    let snapshot = try XCTUnwrap(GlanceSnapshot.decode(appJSON))
    XCTAssertEqual(snapshot.headline, "1 needs you · 1 working")
    XCTAssertEqual(snapshot.rows.map(\.id), ["a1", "w1"])
    XCTAssertEqual(snapshot.rows.first?.state, .approval)
    XCTAssertTrue(snapshot.rows.first?.state.needsYou ?? false)
    XCTAssertEqual(snapshot.lead?.link?.absoluteString, "rein://thread/a1")
    XCTAssertEqual(snapshot.updatedAt, Date(timeIntervalSince1970: 1_765_195_200))
    XCTAssertFalse(snapshot.isEmpty)
  }

  func testRefusesAnotherVersionOrBrokenText() {
    XCTAssertNil(GlanceSnapshot.decode(appJSON.replacingOccurrences(of: "\"v\":1", with: "\"v\":2")))
    XCTAssertNil(GlanceSnapshot.decode("{"))
    XCTAssertNil(
      GlanceSnapshot.decode(appJSON.replacingOccurrences(of: "\"approval\"", with: "\"later\"")))
  }

  func testGoesStaleHalfAnHourAfterTheAppWroteIt() throws {
    let snapshot = try XCTUnwrap(GlanceSnapshot.decode(appJSON))
    XCTAssertFalse(snapshot.isStale(at: snapshot.updatedAt.addingTimeInterval(29 * 60)))
    XCTAssertTrue(snapshot.isStale(at: snapshot.updatedAt.addingTimeInterval(30 * 60)))
  }

  func testOpensOnlyReinThreadLinks() {
    let row = GlanceRow(id: "x", title: "x", detail: "x", state: .working, url: "https://example.com")
    XCTAssertNil(row.link)
    let pairing = GlanceRow(
      id: "x", title: "x", detail: "x", state: .working, url: "rein://connect?daemon=x")
    XCTAssertNil(pairing.link)
  }

  func testTheLiveActivityCarriesTheCountsAndTheFirstThread() throws {
    let snapshot = try XCTUnwrap(GlanceSnapshot.decode(appJSON))
    let state = GlanceActivityState(snapshot: snapshot)
    XCTAssertEqual(state.needsYou, 1)
    XCTAssertEqual(state.working, 1)
    XCTAssertEqual(state.lead?.id, "a1")
    XCTAssertEqual(state.stale, "Open rein to refresh")
    // ActivityKit refuses an update over 4 KB.
    XCTAssertLessThan(try JSONEncoder().encode(state).count, 4096)
  }

  func testTheStoreRoundTripsAndClears() throws {
    let suite = "rein.glance.tests.\(UUID().uuidString)"
    let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
    defer { defaults.removePersistentDomain(forName: suite) }
    XCTAssertNil(GlanceStore.read(from: defaults))
    GlanceStore.write(appJSON, to: defaults)
    XCTAssertEqual(GlanceStore.read(from: defaults)?.rows.count, 2)
    GlanceStore.clear(defaults)
    XCTAssertNil(GlanceStore.read(from: defaults))
  }

  func testTheAppAndItsWidgetNameTheSameGroup() {
    XCTAssertEqual(GlanceStore.groupID(forBundleID: "dev.spwnd.rein"), "group.dev.spwnd.rein")
    XCTAssertEqual(
      GlanceStore.groupID(forBundleID: "dev.spwnd.rein.widgets"), "group.dev.spwnd.rein")
    XCTAssertNil(GlanceStore.groupID(forBundleID: ".widgets"))
  }
}
