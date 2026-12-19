package dev.spwnd.rein

/**
 * The activity's decisions, kept free of Android calls so the JVM unit tests
 * can check them (ADR-221).
 */
object ActivityRules {
  /** `Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY`. */
  const val FLAG_LAUNCHED_FROM_HISTORY = 0x00100000

  /**
   * Whether this launch is Android handing a killed app its old intent back,
   * because the person reopened it from Recents.
   *
   * The intent then still carries the alert link that first opened the app,
   * so acting on it would open that old thread again instead of home.
   */
  fun replaysOldIntent(flags: Int): Boolean = flags and FLAG_LAUNCHED_FROM_HISTORY != 0

  /** `ComponentCallbacks2.TRIM_MEMORY_*` levels. */
  const val TRIM_MEMORY_RUNNING_LOW = 10
  const val TRIM_MEMORY_RUNNING_CRITICAL = 15
  const val TRIM_MEMORY_UI_HIDDEN = 20
  const val TRIM_MEMORY_BACKGROUND = 40

  /**
   * Whether an `onTrimMemory` level should make the interface let go of what
   * it can read again. The system is running low while the app is in front,
   * or the app is now on the list of processes it kills first. A plain trip
   * to the background (`UI_HIDDEN`) and a moderate warning are not enough.
   */
  fun releasesMemory(level: Int): Boolean =
    level == TRIM_MEMORY_RUNNING_LOW ||
      level == TRIM_MEMORY_RUNNING_CRITICAL ||
      level >= TRIM_MEMORY_BACKGROUND

  /**
   * How long the process must have run before a gone renderer relaunches the
   * app. A renderer that dies sooner would only die again, and a relaunch
   * would loop; it then ends like any crash, without the relaunch.
   */
  const val RELAUNCH_AFTER_UPTIME_MS = 30_000L

  /** What to do once the WebView's renderer is gone. */
  enum class RendererGone {
    /** In front and up a while: start the app afresh, in a new process. */
    RELAUNCH,
    /** In the background, or gone at once: end quietly; the next open is a cold start. */
    EXIT,
  }

  fun afterRendererGone(foreground: Boolean, uptimeMs: Long): RendererGone =
    if (foreground && uptimeMs >= RELAUNCH_AFTER_UPTIME_MS) RendererGone.RELAUNCH else RendererGone.EXIT
}

/**
 * When a change in the device's network should wake the app's connections.
 *
 * Android tells a backgrounded app that Doze, app standby or Data Saver lifted
 * its network block only through `onBlockedStatusChanged`; no ordinary
 * connectivity event fires, so without this the app waits out its reconnect
 * backoff. The callbacks Android sends right after registering describe the
 * current network and wake nothing; a new default network, or a block that
 * lifted, does.
 */
class NetworkWake {
  private var network: Any? = null
  private var blocked: Boolean? = null

  /** A default network became available; true when the app should wake. */
  fun available(id: Any): Boolean {
    val known = network
    network = id
    return known != null && known != id
  }

  /** The default network was lost; the next one available is a change. */
  fun lost() {
    // Keep a placeholder so the next network counts as new.
    network = LOST
  }

  /** The block on the default network changed; true when it lifted. */
  fun blockedChanged(now: Boolean): Boolean {
    val before = blocked
    blocked = now
    return before == true && !now
  }

  private companion object {
    val LOST = Any()
  }
}
