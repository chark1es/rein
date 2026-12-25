package dev.spwnd.rein

import java.io.File
import java.io.IOException
import java.io.InputStream
import java.io.RandomAccessFile
import java.util.Locale
import java.util.Properties
import java.util.UUID
import java.util.concurrent.ScheduledThreadPoolExecutor
import java.util.concurrent.TimeUnit
import kotlin.concurrent.thread

/**
 * What rein accepts from another app's share (ADR-270), kept free of Android
 * calls so the JVM unit tests can check it. Everything in a share is the other
 * app's word: names, types, sizes and addresses alike.
 */
object ShareRules {
  /** One message's attachment limit (`MAX_ATTACHMENTS` in the interface). */
  const val MAX_FILES = 10
  /** The daemon's own limit for one attachment. */
  const val MAX_FILE_BYTES = 50L * 1024 * 1024
  /** Everything waiting in the inbox together. */
  const val MAX_INBOX_BYTES = 100L * 1024 * 1024
  /** Shares waiting at once. */
  const val MAX_SHARES = 5
  const val MAX_TEXT = 256 * 1024
  const val MAX_SUBJECT = 512
  const val MAX_NAME = 120
  private const val MAX_EXTENSION = 10
  private const val BYTES = "application/octet-stream"

  private val TYPE = Regex("[a-z0-9!#\$&^_.+-]{1,64}/[a-z0-9!#\$&^_.+-]{1,64}")

  /** The manifest's share filters name the same types (`shareInbox.test.ts`). */
  private val APPLICATION_TYPES =
    setOf(
      "application/pdf",
      "application/json",
      "application/xml",
      "application/yaml",
      "application/x-yaml",
      "application/zip",
      "application/gzip",
      "application/x-gzip",
      "application/x-tar",
      BYTES,
    )

  /**
   * The media type to keep a file as, or null when rein takes no such file.
   * The app that holds the file knows best; the share's own type is used when
   * that says nothing, unless it is only a pattern (any image).
   */
  fun mediaType(provider: String?, share: String?): String? {
    val named = listOf(provider, share).map { it?.substringBefore(';')?.trim()?.lowercase(Locale.ROOT) }
    val type = named.firstOrNull { it != null && it != BYTES && TYPE.matches(it) } ?: BYTES
    val taken = type.startsWith("image/") || type.startsWith("text/") || type in APPLICATION_TYPES
    return if (taken) type else null
  }

  /**
   * Whether an address may be read: another app's content provider only.
   * `file:` would name rein's own private files, and so would rein's own
   * providers, which hand this process anything it asks for.
   */
  fun mayRead(scheme: String?, authority: String?, packageName: String): Boolean {
    if (scheme != "content") return false
    // The system drops a user id in front ("0@authority") before it looks.
    val host = authority?.substringAfterLast('@')?.lowercase(Locale.ROOT) ?: return false
    val own = packageName.lowercase(Locale.ROOT)
    return host.isNotEmpty() && host != own && !host.startsWith("$own.")
  }

  /** A bare name to show: never a path, and nothing invisible in it. */
  fun fileName(raw: String?, index: Int): String {
    val leaf = raw.orEmpty().take(4096).substringAfterLast('/').substringAfterLast('\\')
    val clean =
      leaf
        .filterNot { it.isISOControl() || Character.getType(it) == Character.FORMAT.toInt() }
        .map { if (it in ":*?\"<>|") '_' else it }
        .joinToString("")
        .trim { it == '.' || it.isWhitespace() }
    if (clean.isEmpty()) return "shared-${index + 1}"
    val extension =
      clean.substringAfterLast('.', "").takeIf { it.length in 1..MAX_EXTENSION }
    val stem = if (extension == null) clean else clean.dropLast(extension.length + 1)
    val short = cut(stem, MAX_NAME - (extension?.length?.plus(1) ?: 0))
    return if (extension == null) short else "$short.$extension"
  }

  /** The shared words, or null for none. [ShareInbox.begin] bounds their length. */
  fun words(subject: String?, body: String?): String? {
    val text = clean(body.orEmpty())
    if (text.isEmpty()) return null
    // A browser shares a page's address as the text and its title as the subject.
    val title = cut(clean(subject.orEmpty().take(MAX_SUBJECT * 2)).replace('\n', ' '), MAX_SUBJECT)
    return if (title.isEmpty() || text.contains(title)) text else "$title\n$text"
  }

  private fun clean(raw: String): String =
    raw
      .replace("\r\n", "\n")
      .replace('\r', '\n')
      .filterNot { it.isISOControl() && it != '\n' && it != '\t' }
      .trim()

  /** At most [max] characters, never half of a surrogate pair. */
  private fun cut(text: String, max: Int): String {
    if (text.length <= max) return text
    val end = if (Character.isHighSurrogate(text[max - 1])) max - 1 else max
    return text.substring(0, end)
  }
}

/**
 * Shares waiting for the person to pick a project (ADR-270).
 *
 * Each share is a folder of its own under [root]: its words, a list of its
 * files, and the files under the names `0`, `1`, … that are chosen here. It is
 * written as `<id>.part` and renamed once whole, so a share that is listed is
 * complete. The interface removes what it has put in a draft piece by piece,
 * and only then is it gone, so a killed app offers the rest again.
 *
 * Make one per process, off the main thread: it first settles what an earlier
 * process left. No Android calls, for the JVM unit tests.
 */
class ShareInbox(
  private val root: File,
  private val maxFileBytes: Long = ShareRules.MAX_FILE_BYTES,
  private val maxInboxBytes: Long = ShareRules.MAX_INBOX_BYTES,
  private val now: () -> Long = System::currentTimeMillis,
) {
  data class SharedFile(val key: Int, val name: String, val type: String, val size: Long)

  /** [leftOut] counts what the other app offered and rein did not take. */
  data class Share(val id: String, val text: String?, val files: List<SharedFile>, val leftOut: Int)

  private var refused = 0

  init {
    settle()
  }

  /**
   * Starts a share of [text] and [offered] files. Null, and counted for
   * [takeRefused], when too many wait already.
   */
  @Synchronized
  fun begin(text: String?, offered: Int): Writing? {
    if (folders().size >= ShareRules.MAX_SHARES) {
      refused += 1
      return null
    }
    val id = String.format(Locale.ROOT, "%013d-%s", now(), UUID.randomUUID().toString().take(8))
    val folder = File(root, id + PART)
    val tooLong = text != null && text.length > ShareRules.MAX_TEXT
    val kept = if (tooLong) null else text
    val total = offered + if (tooLong) 1 else 0
    return try {
      if (!folder.mkdirs()) throw IOException("the share folder could not be made")
      // Written first with every file still missing: if the app is killed
      // during the copy, the words survive and the files are said to be lost.
      write(folder, Share(id, kept, emptyList(), total))
      Writing(id, folder, kept, total)
    } catch (error: IOException) {
      folder.deleteRecursively()
      refused += 1
      null
    }
  }

  /**
   * One share being copied in, by the thread that began it. Another one may
   * [finish] it meanwhile; what the copy still brings is then dropped.
   */
  inner class Writing internal constructor(
    private val id: String,
    private val folder: File,
    private val text: String?,
    private val offered: Int,
  ) {
    private val files = mutableListOf<SharedFile>()
    private val deadline = now() + COPY_MS
    @Volatile private var finished = false

    /** Copies one file, or leaves it out: too large, too slow, empty or unreadable. */
    fun add(name: String?, type: String, open: () -> InputStream?): Boolean {
      if (files.size >= ShareRules.MAX_FILES) return false
      val key = files.size
      val target = File(folder, key.toString())
      val size =
        try {
          open()?.use { copy(it, target) } ?: 0L
        } catch (error: IOException) {
          0L
        } catch (error: RuntimeException) {
          // The other app's provider can throw anything, a refused grant included.
          0L
        }
      synchronized(this@ShareInbox) {
        if (size == 0L || finished) {
          target.delete()
          return false
        }
        files += SharedFile(key, ShareRules.fileName(name, key), type, size)
        return true
      }
    }

    private fun copy(from: InputStream, target: File): Long {
      val buffer = ByteArray(COPY_BUFFER)
      var size = 0L
      target.outputStream().use { out ->
        var count = from.read(buffer)
        while (count >= 0) {
          size += count
          // Counted here: a size the other app states is only its word.
          if (size > maxFileBytes || used() + count > maxInboxBytes) throw IOException("too large")
          if (finished || now() > deadline) throw IOException("too slow")
          out.write(buffer, 0, count)
          count = from.read(buffer)
        }
      }
      return size
    }

    /** Makes the share visible to [pending], with the files that are whole. Once. */
    fun finish() {
      synchronized(this@ShareInbox) {
        if (finished) return
        finished = true
        val share = Share(id, text, files.toList(), offered - files.size)
        // A file that is still being copied is not one of them.
        val whole = files.map { it.key.toString() } + LIST
        for (file in folder.listFiles().orEmpty()) if (file.name !in whole) file.delete()
        val saved =
          try {
            write(folder, share)
            folder.renameTo(File(root, id))
          } catch (error: IOException) {
            false
          }
        if (!saved) {
          folder.deleteRecursively()
          refused += 1
        }
      }
    }
  }

  /** The complete shares, oldest first, without what is already in a draft. */
  @Synchronized
  fun pending(): List<Share> =
    folders().filterNot { it.name.endsWith(PART) }.sortedBy { it.name }.mapNotNull { read(it) }

  /** How many shares were turned away since this was last asked. */
  @Synchronized
  fun takeRefused(): Int = refused.also { refused = 0 }

  /** A share that could not even be read. */
  @Synchronized
  fun refuse() {
    refused += 1
  }

  /** Up to [CHUNK] bytes of one file from [offset]; empty at its end. */
  @Synchronized
  fun readFile(id: String, key: Int, offset: Long): ByteArray {
    val file = blob(id, key)
    if (offset < 0) throw IOException("a file has no part before its start")
    return RandomAccessFile(file, "r").use { source ->
      val count = (source.length() - offset).coerceIn(0L, CHUNK.toLong()).toInt()
      val bytes = ByteArray(count)
      source.seek(offset)
      source.readFully(bytes)
      bytes
    }
  }

  /** The words are in a draft and the person was told what was left out. */
  @Synchronized
  fun wordsDone(id: String) {
    val folder = folder(id)
    val share = read(folder) ?: return
    val left = share.copy(text = null, leftOut = 0)
    if (left.files.isEmpty()) folder.deleteRecursively() else write(folder, left)
  }

  /** One file is stored with its draft, or the person took it out. */
  @Synchronized
  fun fileDone(id: String, key: Int) {
    blob(id, key).delete()
    val folder = folder(id)
    val left = read(folder) ?: return
    if (left.files.isEmpty() && left.text == null && left.leftOut == 0) folder.deleteRecursively()
  }

  /** The person does not want this share. */
  @Synchronized
  fun discard(id: String) {
    folder(id).deleteRecursively()
  }

  /** The folder of [id], which comes back from the page: only a name made in [begin]. */
  private fun folder(id: String): File {
    if (!ID.matches(id)) throw IOException("there is no such share")
    return File(root, id)
  }

  private fun blob(id: String, key: Int): File {
    if (key !in 0 until ShareRules.MAX_FILES) throw IOException("there is no such file")
    return File(folder(id), key.toString())
  }

  private fun folders(): List<File> = root.listFiles().orEmpty().filter { it.isDirectory }

  private fun used(): Long = folders().sumOf { folder ->
    folder.listFiles().orEmpty().sumOf { it.length() }
  }

  /** Finishes shares a killed process left half copied, and drops old and foreign entries. */
  private fun settle() {
    val oldest = now() - KEEP_MS
    for (entry in root.listFiles().orEmpty()) {
      val id = entry.name.removeSuffix(PART)
      if (!ID.matches(id) || id.substringBefore('-').toLong() < oldest) {
        entry.deleteRecursively()
      } else if (entry.name.endsWith(PART)) {
        // Its list still says no file arrived (see `begin`), so none is kept.
        for (file in entry.listFiles().orEmpty()) if (file.name != LIST) file.delete()
        if (read(entry) == null || !entry.renameTo(File(root, id))) entry.deleteRecursively()
      }
    }
  }

  private fun write(folder: File, share: Share) {
    val list = Properties()
    share.text?.let { list.setProperty("text", it) }
    list.setProperty("leftOut", share.leftOut.toString())
    for (file in share.files) {
      list.setProperty("${file.key}.name", file.name)
      list.setProperty("${file.key}.type", file.type)
      list.setProperty("${file.key}.size", file.size.toString())
    }
    val next = File(folder, "$LIST.new")
    next.outputStream().use { list.store(it, null) }
    if (!next.renameTo(File(folder, LIST))) throw IOException("the share could not be saved")
  }

  private fun read(folder: File): Share? {
    val list = Properties()
    try {
      File(folder, LIST).inputStream().use { list.load(it) }
    } catch (error: IOException) {
      return null
    } catch (error: IllegalArgumentException) {
      return null
    }
    val files =
      (0 until ShareRules.MAX_FILES).mapNotNull { key ->
        val name = list.getProperty("$key.name")
        val type = list.getProperty("$key.type")
        val size = list.getProperty("$key.size")?.toLongOrNull()
        if (name == null || type == null || size == null || !File(folder, "$key").isFile) null
        else SharedFile(key, name, type, size)
      }
    val leftOut = list.getProperty("leftOut")?.toIntOrNull() ?: 0
    return Share(folder.name.removeSuffix(PART), list.getProperty("text"), files, leftOut)
  }

  companion object {
    /** One answer over the app's text-only bridge, before base64. */
    const val CHUNK = 1024 * 1024
    private const val COPY_BUFFER = 256 * 1024
    /** How long another app may take to hand over one share. */
    internal const val COPY_MS = 2 * 60 * 1000L
    /** A share nobody placed is dropped at the first start after this. */
    private const val KEEP_MS = 7 * 24 * 60 * 60 * 1000L
    private const val PART = ".part"
    private const val LIST = "share.properties"
    private val ID = Regex("[0-9]{13}-[0-9a-f]{8}")
  }
}

/**
 * Copies shares, [places] at a time and each for at most [limitMs] (ADR-270).
 *
 * Another app can leave any call to it unanswered: the type, the name, the
 * open or a read. Nothing here can be sure to wake such a call, so at the
 * limit the share ends without it and its place is free; the thread is left
 * to the call. The inbox bounds how many there can be: a share that ended
 * this way waits for the person like any other.
 */
class ShareCopies(
  private val limitMs: Long = ShareInbox.COPY_MS,
  private val places: Int = 2,
  private val waiting: Int = ShareRules.MAX_SHARES,
) {
  private val clock =
    ScheduledThreadPoolExecutor(1) { task -> Thread(task, "share-limit").apply { isDaemon = true } }
      .apply { removeOnCancelPolicy = true }
  private val queue = ArrayDeque<Copy>()
  private var busy = 0

  /** Runs [work] on a thread of its own, now or once a place is free. False when too many wait. */
  fun start(work: (Copy) -> Unit): Boolean {
    synchronized(this) {
      if (busy >= places && queue.size >= waiting) return false
      queue.addLast(Copy(work))
    }
    next()
    return true
  }

  private fun next() {
    val copy =
      synchronized(this) {
        if (busy >= places) return
        val first = queue.removeFirstOrNull() ?: return
        busy += 1
        first
      }
    copy.run()
  }

  inner class Copy internal constructor(private val work: (Copy) -> Unit) {
    private val ends = mutableListOf<() -> Unit>()
    private val cuts = mutableListOf<() -> Unit>()
    private var over = false

    /** Runs [action] once when the copy ends, whether it was done or cut off. */
    fun atEnd(action: () -> Unit) {
      if (!keep(ends, action)) action()
    }

    /** Runs [action] when the copy is cut off, to wake a call that hangs. */
    fun onCut(action: () -> Unit) {
      if (!keep(cuts, action)) attempt(action)
    }

    private fun keep(list: MutableList<() -> Unit>, action: () -> Unit): Boolean =
      synchronized(this) { !over && list.add(action) }

    internal fun run() {
      val limit = clock.schedule({ end(cut = true) }, limitMs, TimeUnit.MILLISECONDS)
      thread(isDaemon = true, name = "share-copy") {
        attempt { work(this) }
        limit.cancel(false)
        end(cut = false)
      }
    }

    private fun end(cut: Boolean) {
      synchronized(this) {
        if (over) return
        over = true
      }
      ends.forEach(::attempt)
      synchronized(this@ShareCopies) { busy -= 1 }
      next()
      // On a thread of its own: closing can hang like the call it is to end.
      if (cut) thread(isDaemon = true, name = "share-cut") { cuts.forEach(::attempt) }
    }

    /** The other app's provider can throw anything, also when it is cancelled. */
    private fun attempt(action: () -> Unit) {
      try {
        action()
      } catch (error: IOException) {
        return
      } catch (error: RuntimeException) {
        return
      }
    }
  }
}
