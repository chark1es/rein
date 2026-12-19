package dev.spwnd.rein

import android.content.Context
import android.content.Intent
import android.net.ConnectivityManager
import android.net.Network
import android.os.Bundle
import android.webkit.WebView
import androidx.activity.OnBackPressedCallback
import androidx.activity.enableEdgeToEdge

/**
 * rein's Android entry point.
 *
 * Tauri ships `handleBackNavigation = false`, so the hardware back button would
 * close the app straight from a thread. We own the callback instead and map it
 * onto the WebView's own history, which is the same history the React router
 * writes through `history.pushState`. The React app already listens for
 * `popstate`, so back walks thread -> inbox exactly like the system gesture
 * users expect, and only exits once there is nothing left to pop.
 */
class MainActivity : TauriActivity() {
  private var reinWebView: WebView? = null
  private var networkCallback: ConnectivityManager.NetworkCallback? = null

  override fun onCreate(savedInstanceState: Bundle?) {
    // Reopened from Recents after Android killed the app: the intent is the
    // one that first opened it, often an alert's thread link. Replace it with
    // a plain launch before Tauri and its deep-link plugin read it, so the app
    // opens home instead of that old thread (ADR-221).
    if (ActivityRules.replaysOldIntent(intent?.flags ?: 0)) {
      intent = Intent(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_LAUNCHER)
    }
    enableEdgeToEdge()
    super.onCreate(savedInstanceState)
    watchNetwork()
  }

  /**
   * Wakes the app's connections when the default network changes or a
   * background block on it lifts (ADR-221). Android WebView's own `online`
   * event misses a lifted Doze, standby or Data Saver block.
   */
  private fun watchNetwork() {
    val manager = getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager ?: return
    val wake = NetworkWake()
    val callback = object : ConnectivityManager.NetworkCallback() {
      override fun onAvailable(network: Network) {
        if (wake.available(network)) dispatchNetworkChanged()
      }

      override fun onLost(network: Network) {
        wake.lost()
      }

      override fun onBlockedStatusChanged(network: Network, blocked: Boolean) {
        if (wake.blockedChanged(blocked)) dispatchNetworkChanged()
      }
    }
    try {
      manager.registerDefaultNetworkCallback(callback)
      networkCallback = callback
    } catch (ignored: RuntimeException) {
      // Too many callbacks or a missing permission: the WebView's own events remain.
    }
  }

  /** Tells the shared UI's client, which treats it like the browser's `online`. */
  private fun dispatchNetworkChanged() {
    val view = reinWebView ?: return
    view.post { view.evaluateJavascript(NETWORK_CHANGED_SCRIPT, null) }
  }

  override fun onWebViewCreate(webView: WebView) {
    reinWebView = webView
    onBackPressedDispatcher.addCallback(
      this,
      object : OnBackPressedCallback(true) {
        override fun handleOnBackPressed() {
          val view = reinWebView
          if (view != null && view.canGoBack()) {
            view.goBack()
          } else {
            isEnabled = false
            onBackPressedDispatcher.onBackPressed()
            isEnabled = true
          }
        }
      },
    )
  }

  override fun onStart() {
    super.onStart()
    // A foreground alert is quiet only for the thread on screen. The shared UI
    // updates the thread with `push_set_foreground_thread`; this flag says
    // whether the window is really in front.
    ReinPushState.foreground = true
    // A Live Update for the thread on screen may have been posted while the
    // app was in the background; the route did not change, so nothing else
    // would remove it now that the person is looking at the thread.
    ReinPushState.threadId?.let { ReinLiveNotifications.cancel(this, it) }
  }

  override fun onStop() {
    ReinPushState.foreground = false
    super.onStop()
  }

  override fun onRequestPermissionsResult(
    requestCode: Int,
    permissions: Array<out String>,
    grantResults: IntArray,
  ) {
    super.onRequestPermissionsResult(requestCode, permissions, grantResults)
    if (requestCode == ReinPushPermission.REQUEST_CODE) {
      ReinPushPermission.resolved()
    }
  }

  override fun onDestroy() {
    networkCallback?.let { callback ->
      try {
        (getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager)
          ?.unregisterNetworkCallback(callback)
      } catch (ignored: RuntimeException) {
        // Already gone.
      }
    }
    networkCallback = null
    reinWebView = null
    ReinPushState.foreground = false
    super.onDestroy()
  }
}

/** `NETWORK_CHANGED_EVENT` in `apps/ui/src/lib/client/client.ts`. */
private const val NETWORK_CHANGED_SCRIPT = "window.dispatchEvent(new Event('rein-network-changed'));"
