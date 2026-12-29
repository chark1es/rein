package dev.spwnd.rein

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class ActivityRulesTest {
  @Test
  fun keyboardMotionStartsAtTheOldEdgeAndEndsAtTheNewOne() {
    assertEquals(360f, ActivityRules.keyboardTranslation(0, 360, 0f), 0f)
    assertEquals(-180f, ActivityRules.keyboardTranslation(360, 0, 0.5f), 0f)
    assertEquals(0f, ActivityRules.keyboardTranslation(0, 360, 1f), 0f)
    assertEquals(0f, ActivityRules.keyboardTranslation(0, 0, 0.5f), 0f)
  }

  @Test
  fun theSplashLeavesAtFirstDrawOrAfterOneAndAHalfSecondsWithoutThePage() {
    assertTrue(ActivityRules.keepSplash(drawn = false, elapsedMs = 1_499L))
    assertFalse(ActivityRules.keepSplash(drawn = false, elapsedMs = 1_500L))
    assertFalse(ActivityRules.keepSplash(drawn = true, elapsedMs = 12L))
  }

  @Test
  fun aLaunchFromRecentsIsAnOldIntentReplayed() {
    assertTrue(ActivityRules.replaysOldIntent(ActivityRules.FLAG_LAUNCHED_FROM_HISTORY))
    assertTrue(ActivityRules.replaysOldIntent(ActivityRules.FLAG_LAUNCHED_FROM_HISTORY or 0x10000000))
    // A fresh alert tap or launcher start is acted on.
    assertFalse(ActivityRules.replaysOldIntent(0x10000000))
    assertFalse(ActivityRules.replaysOldIntent(0))
  }

  @Test
  fun aShareIsTakenOnceAndNotAgainWhenTheActivityIsMadeAgain() {
    assertTrue(ActivityRules.takesLaunchShare(restored = false))
    // Android made the activity again, with the intent that first opened it.
    assertFalse(ActivityRules.takesLaunchShare(restored = true))
  }

  @Test
  fun theCurrentNetworkAtRegistrationWakesNothing() {
    val wake = NetworkWake()
    assertFalse(wake.available("wifi"))
    assertFalse(wake.blockedChanged(false))
    assertFalse(wake.available("wifi"))
  }

  @Test
  fun aNewDefaultNetworkWakesTheApp() {
    val wake = NetworkWake()
    wake.available("wifi")
    assertTrue(wake.available("cellular"))
    wake.lost()
    assertTrue(wake.available("cellular"))
  }

  @Test
  fun aLiftedBackgroundBlockWakesTheApp() {
    val wake = NetworkWake()
    wake.available("wifi")
    assertFalse(wake.blockedChanged(true))
    assertTrue(wake.blockedChanged(false))
    assertFalse(wake.blockedChanged(false))
  }

  @Test
  fun memoryIsReleasedWhenTheSystemRunsLowAndOnlyTrimmedOnATripAway() {
    val release = ActivityRules.MemoryAction.RELEASE
    val trim = ActivityRules.MemoryAction.TRIM
    val none = ActivityRules.MemoryAction.NONE
    assertEquals(release, ActivityRules.memoryAction(ActivityRules.TRIM_MEMORY_RUNNING_LOW))
    assertEquals(release, ActivityRules.memoryAction(ActivityRules.TRIM_MEMORY_RUNNING_CRITICAL))
    // Before Android 14 only: well down the kill list.
    assertEquals(release, ActivityRules.memoryAction(ActivityRules.TRIM_MEMORY_MODERATE))
    assertEquals(release, ActivityRules.memoryAction(ActivityRules.TRIM_MEMORY_COMPLETE))
    // Android 14+ sends this after an ordinary trip away: keep opened logs.
    assertEquals(trim, ActivityRules.memoryAction(ActivityRules.TRIM_MEMORY_BACKGROUND))
    assertEquals(none, ActivityRules.memoryAction(ActivityRules.TRIM_MEMORY_UI_HIDDEN))
    assertEquals(none, ActivityRules.memoryAction(ActivityRules.TRIM_MEMORY_RUNNING_MODERATE))
  }

  @Test
  fun aGoneRendererRelaunchesOnlyAnAppInFrontThatRanAWhile() {
    val up = ActivityRules.RELAUNCH_AFTER_UPTIME_MS
    assertEquals(ActivityRules.RendererGone.RELAUNCH, ActivityRules.afterRendererGone(true, up))
    assertEquals(ActivityRules.RendererGone.EXIT, ActivityRules.afterRendererGone(false, up * 10))
    // Gone right after start: a relaunch would only loop.
    assertEquals(ActivityRules.RendererGone.EXIT, ActivityRules.afterRendererGone(true, up - 1))
  }
}
