package dev.spwnd.rein

import android.content.Context
import android.content.Intent
import android.net.ConnectivityManager
import android.net.Network
import android.os.Build
import android.os.Bundle
import android.os.Process
import android.os.SystemClock
import android.view.View
import android.view.ViewGroup
import android.view.ViewTreeObserver
import android.webkit.WebView
import android.webkit.WebViewClient
import androidx.activity.OnBackPressedCallback
import androidx.activity.enableEdgeToEdge
import androidx.core.graphics.Insets
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat

/**
 * rein's Android entry point.
 *
 * Tauri ships `handleBackNavigation = false`, so the hardware back button would
 * close the app straight from a thread. We own the callback instead and ask the
 * page: it closes an open sheet, dialog, menu, terminal or draft, or goes to
 * the screen before or above (ADR-288). The app is left only when the page says
 * there is nowhere to go. The WebView's own history is walked only while the
 * page has not started and cannot answer.
 */
class MainActivity : TauriActivity() {
  private var drawn = false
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
    val started = SystemClock.elapsedRealtime()
    enableEdgeToEdge()
    super.onCreate(savedInstanceState)
    keepLaunchScreen(started)
    fitAboveKeyboard()
    watchNetwork()
    if (ActivityRules.takesLaunchShare(restored = savedInstanceState != null)) takeShare(intent)
  }

  // The system keeps the splash (the starting window before Android 12)
  // until the first draw. Let layout and the page run in the meantime.
  private fun keepLaunchScreen(started: Long) {
    val root = window.decorView
    root.viewTreeObserver.addOnPreDrawListener(object : ViewTreeObserver.OnPreDrawListener {
      override fun onPreDraw(): Boolean {
        if (ActivityRules.keepSplash(drawn, SystemClock.elapsedRealtime() - started)) return false
        root.viewTreeObserver.removeOnPreDrawListener(this)
        return true
      }
    })
  }

  fun uiDrawn() {
    drawn = true
    window.decorView.invalidate()
  }

  /**
   * Ends the app's content above the on-screen keyboard. Edge to edge,
   * `adjustResize` no longer shrinks the window itself, and what a WebView
   * does about the keyboard depends on its version: some shrink only the
   * visible part of the page, older ones do nothing and the composer is
   * covered. The page is then told of neither the keyboard nor the navigation
   * bar under it, so it takes nothing off twice
   * (`apps/ui/src/lib/platform/keyboardInset.ts`).
   */
  private fun fitAboveKeyboard() {
    val content = findViewById<View>(android.R.id.content)
    // Exercise real IME frames on devices before enabling this in store
    // builds. Older releases simulate them from the same padding change.
    if (BuildConfig.DEBUG && Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
      ViewCompat.setWindowInsetsAnimationCallback(content, KeyboardMotion(content))
    }
    ViewCompat.setOnApplyWindowInsetsListener(content) { view, insets ->
      val keyboard = insets.getInsets(WindowInsetsCompat.Type.ime()).bottom
      view.setPadding(0, 0, 0, keyboard)
      if (keyboard == 0) {
        insets
      } else {
        val bars = insets.getInsets(WindowInsetsCompat.Type.navigationBars())
        WindowInsetsCompat.Builder(insets)
          .setInsets(WindowInsetsCompat.Type.ime(), Insets.NONE)
          .setInsets(
            WindowInsetsCompat.Type.navigationBars(),
            Insets.of(bars.left, bars.top, bars.right, 0),
          )
          .build()
      }
    }
  }

  override fun onNewIntent(intent: Intent) {
    super.onNewIntent(intent)
    if (!ActivityRules.replaysOldIntent(intent.flags)) takeShare(intent)
  }

  /**
   * Copies what another app shared, then tells the page (ADR-270). A page that
   * is not listening yet finds it when it starts.
   */
  private fun takeShare(intent: Intent?) {
    ShareIntake.take(this, intent) {
      runOnUiThread { reinWebView?.evaluateJavascript(SHARE_RECEIVED_SCRIPT, null) }
    }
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
    webView.setBackgroundColor(getColor(R.color.rein_ground))
    reinWebView = webView
    guardRenderer(webView, attempts = 3)
    onBackPressedDispatcher.addCallback(
      this,
      object : OnBackPressedCallback(true) {
        override fun handleOnBackPressed() {
          val view = reinWebView
          if (view == null) {
            leave()
            return
          }
          view.evaluateJavascript(BACK_SCRIPT) { closed ->
            // The renderer may have died, or the activity ended, meanwhile.
            if (closed == "true" || reinWebView !== view) return@evaluateJavascript
            if (closed != "false" && view.canGoBack()) view.goBack() else leave()
          }
        }

        private fun leave() {
          // Before Android 12 the default Back ends the launcher activity.
          if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S && moveTaskToBack(true)) return
          isEnabled = false
          onBackPressedDispatcher.onBackPressed()
          isEnabled = true
        }
      },
    )
  }

  /**
   * Wraps wry's WebView client so a renderer killed for memory, or crashed,
   * restarts the app instead of crashing it. wry sets its client right after
   * this activity's `onWebViewCreate`, in the same main-thread step, so the
   * wrap is posted to run after it.
   */
  private fun guardRenderer(webView: WebView, attempts: Int) {
    webView.post {
      val current = webView.webViewClient
      if (current is RendererGuardClient) return@post
      // Still the WebView's own default: wry has not set its client yet.
      if (current.javaClass == WebViewClient::class.java) {
        if (attempts > 0) guardRenderer(webView, attempts - 1)
        return@post
      }
      webView.webViewClient = RendererGuardClient(current) { view, _ -> rendererGone(view) }
    }
  }

  /**
   * The WebView's renderer is gone and the view can never draw again. In
   * front, the app starts afresh in a new process, as a cold start would;
   * in the background it just ends, and the next open is a cold start.
   * Drafts are already saved: the page writes them when it is hidden.
   */
  private fun rendererGone(view: WebView) {
    if (reinWebView === view) reinWebView = null
    (view.parent as? ViewGroup)?.removeView(view)
    view.destroy()
    val uptime = SystemClock.elapsedRealtime() - Process.getStartElapsedRealtime()
    when (ActivityRules.afterRendererGone(ReinPushState.foreground, uptime)) {
      ActivityRules.RendererGone.RELAUNCH -> {
        val launch = packageManager.getLaunchIntentForPackage(packageName)
        val component = launch?.component
        if (component != null) startActivity(Intent.makeRestartActivityTask(component))
      }
      ActivityRules.RendererGone.EXIT -> Unit
    }
    finishAffinity()
    Runtime.getRuntime().exit(0)
  }

  /**
   * The system is short of memory: the interface lets go of what it can read
   * again (`lib/platform/memoryPressure.ts`) before the renderer is killed.
   * A trip to the background only trims read-ahead logs (`ActivityRules`).
   */
  override fun onTrimMemory(level: Int) {
    super.onTrimMemory(level)
    when (ActivityRules.memoryAction(level)) {
      ActivityRules.MemoryAction.RELEASE -> dispatchMemoryPressure()
      ActivityRules.MemoryAction.TRIM -> dispatchMemoryScript(MEMORY_TRIM_SCRIPT)
      ActivityRules.MemoryAction.NONE -> Unit
    }
  }

  @Suppress("OVERRIDE_DEPRECATION")
  override fun onLowMemory() {
    @Suppress("DEPRECATION")
    super.onLowMemory()
    dispatchMemoryPressure()
  }

  private fun dispatchMemoryPressure() = dispatchMemoryScript(MEMORY_PRESSURE_SCRIPT)

  private fun dispatchMemoryScript(script: String) {
    val view = reinWebView ?: return
    view.post { view.evaluateJavascript(script, null) }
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

/**
 * Goes back in the page (`apps/ui/src/lib/platform/goBack.ts`): true when it did, false when there
 * is nowhere to go, null before the page can answer.
 */
private const val BACK_SCRIPT = "window.__reinBack ? !!window.__reinBack() : null"

/** `MEMORY_PRESSURE_EVENT` in `apps/ui/src/lib/platform/memoryPressure.ts`. */
private const val MEMORY_PRESSURE_SCRIPT = "window.dispatchEvent(new Event('rein-memory-pressure'));"

/** `MEMORY_TRIM_EVENT` in `apps/ui/src/lib/platform/memoryPressure.ts`. */
private const val MEMORY_TRIM_SCRIPT = "window.dispatchEvent(new Event('rein-memory-trim'));"

/** `NETWORK_CHANGED_EVENT` in `apps/ui/src/lib/client/client.ts`. */
private const val NETWORK_CHANGED_SCRIPT = "window.dispatchEvent(new Event('rein-network-changed'));"

/** `SHARE_RECEIVED_EVENT` in `apps/ui/src/lib/platform/shareInbox.ts`. */
private const val SHARE_RECEIVED_SCRIPT = "window.dispatchEvent(new Event('rein-share-received'));"
