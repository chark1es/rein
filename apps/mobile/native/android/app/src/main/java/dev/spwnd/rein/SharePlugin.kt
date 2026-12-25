package dev.spwnd.rein

import android.app.Activity
import android.content.ClipData
import android.content.ComponentName
import android.content.Intent
import androidx.core.content.FileProvider
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSArray
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin
import java.io.File
import java.util.Base64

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

@InvokeArg
internal class SharedPartArgs {
  var id: String = ""
  /** Which file, or null for the words. */
  var file: Int? = null
  var offset: Long = 0
}

/**
 * Hands text (ADR-118) or a file (ADR-260) to the system share sheet, and the
 * interface what other apps shared into rein (ADR-270).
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
        val chooser = Intent.createChooser(send, title)
        // rein is a share target itself now, and never reads its own files back.
        val self = ComponentName(activity, MainActivity::class.java)
        chooser.putExtra(Intent.EXTRA_EXCLUDE_COMPONENTS, arrayOf(self))
        activity.startActivity(chooser)
        invoke.resolve()
      } catch (error: Exception) {
        invoke.reject(error.message ?: "the share sheet could not open")
      }
    }
  }

  /** The shares waiting in the inbox, and how many were turned away. */
  @Command
  fun sharedPending(invoke: Invoke) = inbox(invoke) { inbox ->
    val shares = JSArray()
    for (share in inbox.pending()) {
      val files = JSArray()
      for (file in share.files) {
        files.put(
          JSObject()
            .put("key", file.key)
            .put("name", file.name)
            .put("mime", file.type)
            .put("size", file.size)
        )
      }
      val entry = JSObject()
      entry.put("id", share.id)
      share.text?.let { entry.put("text", it) }
      entry.put("files", files)
      entry.put("leftOut", share.leftOut)
      shares.put(entry)
    }
    val result = JSObject()
    result.put("shares", shares)
    result.put("refused", inbox.takeRefused())
    result
  }

  @Command
  fun sharedRead(invoke: Invoke) = inbox(invoke) { inbox ->
    val args = invoke.parseArgs(SharedPartArgs::class.java)
    val bytes = inbox.readFile(args.id, args.file ?: -1, args.offset)
    val result = JSObject()
    result.put("data", Base64.getEncoder().encodeToString(bytes))
    result
  }

  @Command
  fun sharedDone(invoke: Invoke) = inbox(invoke) { inbox ->
    val args = invoke.parseArgs(SharedPartArgs::class.java)
    val file = args.file
    if (file == null) inbox.wordsDone(args.id) else inbox.fileDone(args.id, file)
    null
  }

  @Command
  fun sharedDiscard(invoke: Invoke) = inbox(invoke) { inbox ->
    inbox.discard(invoke.parseArgs(SharedPartArgs::class.java).id)
    null
  }

  /** Runs [work] off the main thread and answers with what it returns, or with nothing. */
  private fun inbox(invoke: Invoke, work: (ShareInbox) -> JSObject?) {
    ShareIntake.reads.execute {
      try {
        val result = work(ShareIntake.inbox(activity))
        if (result == null) invoke.resolve() else invoke.resolve(result)
      } catch (error: Exception) {
        invoke.reject(error.message ?: "the share could not be read")
      }
    }
  }
}
