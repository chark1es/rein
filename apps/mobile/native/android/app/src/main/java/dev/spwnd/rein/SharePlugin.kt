package dev.spwnd.rein

import android.app.Activity
import android.content.ClipData
import android.content.Intent
import androidx.core.content.FileProvider
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.Plugin
import java.io.File

@InvokeArg
internal class ShareTextArgs {
  var text: String = ""
  var title: String? = null
}

@InvokeArg
internal class ShareFileArgs {
  /** A copy in the app's cache folder, written by `share_file.rs`. */
  var path: String = ""
  var mime: String = "application/octet-stream"
}

/**
 * Hands text (ADR-118) or a file (ADR-260) to the system share sheet.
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
    show(invoke, send, title)
  }

  @Command
  fun shareFile(invoke: Invoke) {
    val args = invoke.parseArgs(ShareFileArgs::class.java)
    val uri =
      try {
        // The provider the manifest declares; its paths include the cache folder.
        FileProvider.getUriForFile(
          activity,
          "${activity.packageName}.fileprovider",
          File(args.path),
        )
      } catch (error: IllegalArgumentException) {
        invoke.reject(error.message ?: "the file cannot be shared")
        return
      }
    val send =
      Intent(Intent.ACTION_SEND).apply {
        type = args.mime
        putExtra(Intent.EXTRA_STREAM, uri)
        // The chooser's preview reads the file through the clip's grant.
        clipData = ClipData.newRawUri(null, uri)
        addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
      }
    show(invoke, send, null)
  }

  private fun show(invoke: Invoke, send: Intent, title: String?) {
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
