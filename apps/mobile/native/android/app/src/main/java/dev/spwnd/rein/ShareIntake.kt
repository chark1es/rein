package dev.spwnd.rein

import android.content.ContentResolver
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.CancellationSignal
import android.provider.OpenableColumns
import androidx.core.content.IntentCompat
import java.io.File
import java.util.concurrent.ExecutorService
import java.util.concurrent.Executors

/**
 * Takes what another app shares into rein (ADR-270): text, links and files
 * from `ACTION_SEND` and `ACTION_SEND_MULTIPLE`.
 *
 * Any app can send these, with anything in them, and can skip the manifest's
 * type filters by naming the activity. So the streams are only copied into
 * [ShareInbox], within [ShareRules], while the read grant lasts; the
 * interface then asks the person which draft they are for.
 */
object ShareIntake {
  private var inbox: ShareInbox? = null

  /** The interface's reads. A copy never holds them up. */
  val reads: ExecutorService = Executors.newSingleThreadExecutor()

  /** An app that never answers holds a place for two minutes, and never the next share. */
  private val copies = ShareCopies()

  /** The one inbox of this process. Reads the disk: never on the main thread. */
  @Synchronized
  fun inbox(context: Context): ShareInbox =
    inbox
      ?: ShareInbox(File(context.applicationContext.noBackupFilesDir, "share-inbox"))
        .also { inbox = it }

  private class Offer(
    val subject: String?,
    val body: String?,
    val type: String?,
    val streams: List<Uri>,
    val offered: Int,
  )

  /**
   * Copies [intent]'s share off the main thread, then calls [received] from
   * there. Does nothing for any other intent.
   */
  fun take(context: Context, intent: Intent?, received: () -> Unit) {
    val several = intent?.action == Intent.ACTION_SEND_MULTIPLE
    if (intent == null || (!several && intent.action != Intent.ACTION_SEND)) return
    val app = context.applicationContext
    val offer =
      try {
        read(intent, several)
      } catch (error: RuntimeException) {
        // Extras that do not unpack, or are not what they say.
        null
      }
    val started = offer != null && copies.start { copy -> store(app, offer, copy, received) }
    if (!started) {
      reads.execute {
        inbox(app).refuse()
        received()
      }
    }
  }

  private fun read(intent: Intent, several: Boolean): Offer {
    val streams: List<Uri> =
      if (several) {
        IntentCompat.getParcelableArrayListExtra(intent, Intent.EXTRA_STREAM, Uri::class.java)
          .orEmpty()
          .filterNotNull()
      } else {
        listOfNotNull(
          IntentCompat.getParcelableExtra(intent, Intent.EXTRA_STREAM, Uri::class.java)
        )
      }
    val body =
      intent.getCharSequenceExtra(Intent.EXTRA_TEXT)?.toString()
        ?: intent.getCharSequenceArrayListExtra(Intent.EXTRA_TEXT)?.joinToString("\n")
    return Offer(
      subject = intent.getCharSequenceExtra(Intent.EXTRA_SUBJECT)?.toString(),
      body = body,
      type = intent.type,
      streams = streams.take(ShareRules.MAX_FILES),
      offered = streams.size,
    )
  }

  private fun store(app: Context, offer: Offer, copy: ShareCopies.Copy, received: () -> Unit) {
    val text = ShareRules.words(offer.subject, offer.body)
    // Nothing at all in it: said as a share that could not be added.
    if (text == null && offer.offered == 0) {
      inbox(app).refuse()
      copy.atEnd(received)
      return
    }
    val writing = inbox(app).begin(text, offer.offered)
    if (writing == null) {
      copy.atEnd(received)
      return
    }
    copy.atEnd {
      writing.finish()
      received()
    }
    val resolver = app.contentResolver
    val cancel = CancellationSignal()
    copy.onCut(cancel::cancel)
    for (uri in offer.streams) {
      if (!mayRead(app, uri)) continue
      val type = ShareRules.mediaType(typeOf(resolver, uri), offer.type) ?: continue
      writing.add(nameOf(resolver, uri, cancel), type) {
        // `openInputStream`, with a way to call it off.
        val stream = resolver.openAssetFileDescriptor(uri, "r", cancel)?.createInputStream()
        stream?.also { copy.onCut(it::close) }
      }
    }
  }

  private fun mayRead(app: Context, uri: Uri): Boolean {
    if (!ShareRules.mayRead(uri.scheme, uri.authority, app.packageName)) return false
    // Whatever its name, a provider of rein's own is never read.
    val authority = uri.authority?.substringAfterLast('@') ?: return false
    return try {
      app.packageManager.resolveContentProvider(authority, 0)?.packageName != app.packageName
    } catch (error: RuntimeException) {
      false
    }
  }

  private fun typeOf(resolver: ContentResolver, uri: Uri): String? =
    try {
      resolver.getType(uri)
    } catch (error: RuntimeException) {
      null
    }

  private fun nameOf(resolver: ContentResolver, uri: Uri, cancel: CancellationSignal): String? =
    try {
      val name = arrayOf(OpenableColumns.DISPLAY_NAME)
      resolver.query(uri, name, null, null, null, cancel)?.use {
        if (it.moveToFirst() && it.columnCount > 0) it.getString(0) else null
      }
    } catch (error: RuntimeException) {
      null
    } ?: uri.lastPathSegment
}
