package dev.spwnd.rein

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class ActivityRulesTest {
  @Test
  fun aLaunchFromRecentsIsAnOldIntentReplayed() {
    assertTrue(ActivityRules.replaysOldIntent(ActivityRules.FLAG_LAUNCHED_FROM_HISTORY))
    assertTrue(ActivityRules.replaysOldIntent(ActivityRules.FLAG_LAUNCHED_FROM_HISTORY or 0x10000000))
    // A fresh alert tap or launcher start is acted on.
    assertFalse(ActivityRules.replaysOldIntent(0x10000000))
    assertFalse(ActivityRules.replaysOldIntent(0))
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
  fun memoryIsReleasedWhenTheSystemRunsLowNotOnEveryTripAway() {
    assertTrue(ActivityRules.releasesMemory(ActivityRules.TRIM_MEMORY_RUNNING_LOW))
    assertTrue(ActivityRules.releasesMemory(ActivityRules.TRIM_MEMORY_RUNNING_CRITICAL))
    assertTrue(ActivityRules.releasesMemory(ActivityRules.TRIM_MEMORY_BACKGROUND))
    // MODERATE and COMPLETE.
    assertTrue(ActivityRules.releasesMemory(60))
    assertTrue(ActivityRules.releasesMemory(80))
    assertFalse(ActivityRules.releasesMemory(ActivityRules.TRIM_MEMORY_UI_HIDDEN))
    // RUNNING_MODERATE.
    assertFalse(ActivityRules.releasesMemory(5))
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
