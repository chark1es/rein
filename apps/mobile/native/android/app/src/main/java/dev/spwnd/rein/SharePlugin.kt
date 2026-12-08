package dev.spwnd.rein

import android.app.Activity
import android.content.Intent
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.Plugin

@InvokeArg
internal class ShareTextArgs {
  var text: String = ""
  var title: String? = null
}

/**
 * Hands text to the system share sheet (ADR-118).
 *
 * Android's WebView has no `navigator.share`, so the shared UI asks the shell.
 * The chooser cannot report what the person picked, so the command resolves
 * once the sheet is shown.
 */
@TauriPlugin
class SharePlugin(private val activity: Activity) : Plugin(activity) {
  @Command
  fun shareText(invoke: Invoke) {
    val args = invoke.parseArgs(ShareTextArgs::class.java)
    if (args.text.isBlank()) {
      invoke.reject("there is nothing to share")
      return
    }
    val title = args.title?.trim()?.takeIf { it.isNotEmpty() }
    val send =
      Intent(Intent.ACTION_SEND).apply {
        type = "text/plain"
        putExtra(Intent.EXTRA_TEXT, args.text)
        if (title != null) {
          putExtra(Intent.EXTRA_SUBJECT, title)
          putExtra(Intent.EXTRA_TITLE, title)
        }
      }
    activity.runOnUiThread {
      try {
        activity.startActivity(Intent.createChooser(send, title))
        invoke.resolve()
      } catch (error: Exception) {
        invoke.reject(error.message ?: "the share sheet could not open")
      }
    }
  }
}
