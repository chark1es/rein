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
