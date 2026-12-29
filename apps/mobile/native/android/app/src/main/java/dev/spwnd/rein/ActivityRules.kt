package dev.spwnd.rein

/**
 * The activity's decisions, kept free of Android calls so the JVM unit tests
 * can check them (ADR-221).
 */
object ActivityRules {
  /** A stalled page must never hold the starting window indefinitely. */
  fun keepSplash(drawn: Boolean, elapsedMs: Long): Boolean = !drawn && elapsedMs < 1_500L

  /** Distance back from the final layout. The last frame always rests at zero. */
  fun keyboardTranslation(start: Int, end: Int, progress: Float): Float =
    (end - start) * (1f - progress.coerceIn(0f, 1f))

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

  /**
   * Whether a share in the launch intent is a new one (ADR-270).
   *
   * An activity made again, after Android killed the app or for a changed font
   * size, gets the intent that first opened it: that share was taken then. A
   * new share to such an app comes through `onNewIntent`. A launch from
   * Recents has lost its old intent already ([replaysOldIntent]).
   */
  fun takesLaunchShare(restored: Boolean): Boolean = !restored

  /** `ComponentCallbacks2.TRIM_MEMORY_*` levels. */
  const val TRIM_MEMORY_RUNNING_MODERATE = 5
  const val TRIM_MEMORY_RUNNING_LOW = 10
  const val TRIM_MEMORY_RUNNING_CRITICAL = 15
  const val TRIM_MEMORY_UI_HIDDEN = 20
  const val TRIM_MEMORY_BACKGROUND = 40
  const val TRIM_MEMORY_MODERATE = 60
  const val TRIM_MEMORY_COMPLETE = 80

  /** What an `onTrimMemory` level asks of the interface. */
  enum class MemoryAction {
    /** Nothing: a plain trip to the background, or a mild warning. */
    NONE,
    /**
     * Drop logs that were only read ahead, and whatever is over the byte
     * budget; keep the logs the person opened.
     */
    TRIM,
    /** Drop every kept log that can be read again. */
    RELEASE,
  }

  /**
   * The interface's answer to an `onTrimMemory` level.
   *
   * `RUNNING_LOW` and `RUNNING_CRITICAL` (sent before Android 14 and again
   * from API 38) mean the system is short of memory while the app is in front;
   * `MODERATE` and `COMPLETE` (sent only before Android 14) mean the app is
   * well down the kill list. Those release everything that can be read again.
   *
   * `BACKGROUND` only means the process joined the list of cached processes.
   * On Android 14 to 17 it is the one level the system still sends, and it
   * comes after an ordinary trip away from the app, so it only trims: logs the
   * person opened stay, and switching threads after coming back is still
   * instant. `UI_HIDDEN` and `RUNNING_MODERATE` change nothing.
   */
  fun memoryAction(level: Int): MemoryAction =
    when {
      level == TRIM_MEMORY_RUNNING_LOW || level == TRIM_MEMORY_RUNNING_CRITICAL -> MemoryAction.RELEASE
      level >= TRIM_MEMORY_MODERATE -> MemoryAction.RELEASE
      level >= TRIM_MEMORY_BACKGROUND -> MemoryAction.TRIM
      else -> MemoryAction.NONE
    }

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
