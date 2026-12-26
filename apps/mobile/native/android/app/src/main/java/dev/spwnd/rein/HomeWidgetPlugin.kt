package dev.spwnd.rein

import android.app.Activity
import android.content.pm.PackageManager
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin

@InvokeArg
internal class HomeWidgetsSyncArgs {
  /** The widgets as JSON text, checked for shape and size by the Rust shell. */
  var snapshot: String = ""
}

/** Stores the widgets agents keep and redraws the placed ones (ADR-276). */
@TauriPlugin
class HomeWidgetPlugin(private val activity: Activity) : Plugin(activity) {
  @Command
  fun homeWidgetsStatus(invoke: Invoke) {
    val status = JSObject()
    status.put(
      "available",
      activity.packageManager.hasSystemFeature(PackageManager.FEATURE_APP_WIDGETS),
    )
    invoke.resolve(status)
  }

  @Command
  fun homeWidgetsSync(invoke: Invoke) {
    val args = invoke.parseArgs(HomeWidgetsSyncArgs::class.java)
    try {
      HomeWidgets.write(activity, args.snapshot)
      HomeWidgetProvider.drawAll(activity)
      invoke.resolve()
    } catch (error: Exception) {
      invoke.reject(error.message ?: "the phone widgets could not be stored")
    }
  }
}
