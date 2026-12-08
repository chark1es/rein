#if canImport(ActivityKit) && os(iOS)
  import ActivityKit

  /// The one Live Activity rein shows: every agent of the connected machine
  /// that needs the person or is working (ADR-118). It has no fixed
  /// attributes; everything it shows changes, so it is all content state.
  ///
  /// The app (through `rein-glance`) and the widget extension both compile
  /// this type. ActivityKit matches the two by the type's name, so it must
  /// not be renamed on one side only.
  @available(iOS 16.1, *)
  public struct AgentsActivityAttributes: ActivityAttributes {
    public typealias ContentState = GlanceActivityState

    public init() {}
  }
#endif
