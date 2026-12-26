import Foundation
import XCTest

@testable import ReinGlance

final class HomeWidgetsTests: XCTestCase {
  /// What `buildNativeWidgets` in apps/ui writes: one full and one small widget.
  private let appJSON = """
    {"v":1,"widgets":[
       {"id":"hw_1","title":"Release","value":"7 of 9","detail":"Two checks left","progress":78,
        "rows":[{"label":"Blocked","value":"1"}],
        "url":"rein://thread/m_1/th_1","at":1765195200000},
       {"id":"hw_2","title":"Nightly","value":"Green","rows":[],
        "url":"https://example.com","at":1765195200000}],
     "words":{"choose":"Choose a widget","gone":"This widget was removed"}}
    """

  func testReadsWhatTheAppWrites() throws {
    let list = try XCTUnwrap(HomeWidgets.decode(appJSON))
    let card = try XCTUnwrap(list.card("hw_1"))
    XCTAssertEqual(card.progress, 78)
    XCTAssertEqual(card.rows, [HomeWidgetLine(label: "Blocked", value: "1")])
    XCTAssertEqual(card.updatedAt, Date(timeIntervalSince1970: 1_765_195_200))
    XCTAssertNil(list.card("hw_2")?.detail)
    XCTAssertNil(list.card("hw_3"))
  }

  func testOpensOnlyReinThreadLinks() throws {
    let list = try XCTUnwrap(HomeWidgets.decode(appJSON))
    XCTAssertEqual(list.card("hw_1")?.link?.absoluteString, "rein://thread/m_1/th_1")
    XCTAssertNil(list.card("hw_2")?.link)
    XCTAssertNil(ThreadLink.url("rein://connect?daemon=x"))
  }

  func testRefusesAnotherVersionOrBrokenText() {
    XCTAssertNil(HomeWidgets.decode(appJSON.replacingOccurrences(of: "\"v\":1", with: "\"v\":2")))
    XCTAssertNil(HomeWidgets.decode("{"))
  }

  func testIsStoredBesideTheAgentsSnapshot() throws {
    let suite = "rein.homeWidgets.tests.\(UUID().uuidString)"
    let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
    defer { defaults.removePersistentDomain(forName: suite) }
    XCTAssertNil(GlanceStore.readHomeWidgets(from: defaults))
    GlanceStore.writeHomeWidgets(appJSON, to: defaults)
    XCTAssertEqual(GlanceStore.readHomeWidgets(from: defaults)?.widgets.count, 2)
    XCTAssertNil(GlanceStore.read(from: defaults))
  }
}
