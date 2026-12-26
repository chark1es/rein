package dev.spwnd.rein

import java.io.ByteArrayInputStream
import java.io.File
import java.io.IOException
import java.io.InputStream
import java.util.concurrent.CountDownLatch
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

class ShareInboxTest {
  @get:Rule val folder = TemporaryFolder()

  private lateinit var root: File
  private var clock = 1_800_000_000_000L

  @Before
  fun setUp() {
    root = File(folder.root, "share-inbox")
  }

  /** What the next process makes over the same folder. */
  private fun inbox(maxFile: Long = 1000, maxInbox: Long = 5000) =
    ShareInbox(root, maxFile, maxInbox) { clock }

  private fun bytes(count: Int): () -> InputStream = { ByteArrayInputStream(ByteArray(count) { 7 }) }

  private fun ShareInbox.put(text: String?, vararg sizes: Int): String {
    clock += 1
    val writing = begin(text, sizes.size)!!
    sizes.forEachIndexed { index, size -> writing.add("f$index.png", "image/png", bytes(size)) }
    writing.finish()
    return pending().last().id
  }

  @Test
  fun aShareSurvivesTheAppUntilEachPartIsPlaced() {
    val id = inbox().put("look — 見て", 3, 4)
    // Killed and started again: all of it is still there.
    val next = inbox()
    val share = next.pending().single()
    assertEquals("look — 見て", share.text)
    assertEquals(listOf("f0.png", "f1.png"), share.files.map { it.name })
    assertArrayEquals(ByteArray(3) { 7 }, next.readFile(id, 0, 0))
    assertEquals(0, next.readFile(id, 0, 3).size)

    next.wordsDone(id)
    next.fileDone(id, 0)
    val left = inbox().pending().single()
    assertNull(left.text)
    assertEquals(listOf(1), left.files.map { it.key })

    next.fileDone(id, 1)
    assertTrue(inbox().pending().isEmpty())
    assertEquals(0, root.listFiles()!!.size)
  }

  @Test
  fun aCopyCutShortKeepsTheWordsAndSaysTheFilesAreMissing() {
    val writing = inbox().begin("https://example.com", 2)!!
    writing.add("a.png", "image/png", bytes(3))
    // The app was killed here: the next process settles it.
    val share = inbox().pending().single()
    assertEquals("https://example.com", share.text)
    assertTrue(share.files.isEmpty())
    assertEquals(2, share.leftOut)
  }

  @Test
  fun anUnfinishedShareIsNotListed() {
    val inbox = inbox()
    inbox.begin("words", 0)
    assertTrue(inbox.pending().isEmpty())
  }

  @Test
  fun aFileIsMeasuredAsItArrivesAndABadOneIsLeftOut() {
    val inbox = inbox()
    val writing = inbox.begin(null, 5)!!
    assertFalse(writing.add("big", "image/png", bytes(1001)))
    assertFalse(writing.add("empty", "image/png", bytes(0)))
    assertFalse(writing.add("none", "image/png") { null })
    assertFalse(writing.add("denied", "image/png") { throw SecurityException("no grant") })
    assertTrue(writing.add("ok.png", "image/png", bytes(1000)))
    writing.finish()
    val share = inbox.pending().single()
    assertEquals(listOf("ok.png"), share.files.map { it.name })
    assertEquals(4, share.leftOut)
  }

  @Test
  fun anAppThatNeverStopsSendingIsCutOff() {
    val inbox = inbox(maxFile = Long.MAX_VALUE, maxInbox = Long.MAX_VALUE)
    val drip = object : InputStream() {
      override fun read(): Int = 1

      override fun read(into: ByteArray, from: Int, count: Int): Int {
        clock += 60_000
        return 1
      }
    }
    assertFalse(inbox.begin(null, 1)!!.add("drip", "image/png") { drip })
  }

  /** A provider that never answers: only [answer] ends its read, not a close. */
  private class Hangs(private val answer: CountDownLatch) : InputStream() {
    val closed = CountDownLatch(1)

    override fun read(): Int {
      answer.await()
      return -1
    }

    override fun read(into: ByteArray, from: Int, count: Int): Int {
      if (answer.count == 0L) return -1
      into[from] = 1
      answer.await()
      return 1
    }

    override fun close() = closed.countDown()
  }

  @Test
  fun aSourceThatNeverAnswersHoldsUpNoLaterShare() {
    val inbox = inbox()
    val answer = CountDownLatch(1)
    val streams = listOf(Hangs(answer), Hangs(answer))
    val late = CountDownLatch(streams.size)
    val told = LinkedBlockingQueue<String>()
    val copies = ShareCopies(limitMs = 200, places = 2, waiting = 1)
    streams.forEachIndexed { index, stream ->
      assertTrue(
        copies.start { copy ->
          val writing = inbox.begin("stuck $index", 2)!!
          copy.atEnd {
            writing.finish()
            told.add("stuck")
          }
          writing.add("a.png", "image/png", bytes(3))
          copy.onCut(stream::close)
          assertFalse(writing.add("b.png", "image/png") { stream })
          late.countDown()
        }
      )
    }
    val next = { copies.start { copy -> copy.atEnd { told.add("next") } } }
    assertTrue(next())
    assertFalse("one waits already", next())

    // Both end at the limit, and the one behind them gets its turn.
    val order = List(3) { told.poll(10, TimeUnit.SECONDS) }
    assertEquals(listOf("next", "stuck", "stuck"), order.map { it!! }.sorted())
    for (stream in streams) assertTrue(stream.closed.await(10, TimeUnit.SECONDS))
    val shares = inbox.pending()
    assertEquals(listOf("a.png", "a.png"), shares.flatMap { it.files }.map { it.name })
    assertEquals(listOf(1, 1), shares.map { it.leftOut })

    // An answer that comes after all changes nothing, and nobody is told twice.
    answer.countDown()
    assertTrue(late.await(10, TimeUnit.SECONDS))
    assertEquals(shares, inbox.pending())
    val left = shares.flatMap { File(root, it.id).list()!!.toList() }
    assertEquals(listOf("0", "0", "share.properties", "share.properties"), left.sorted())
    assertNull(told.poll(50, TimeUnit.MILLISECONDS))
  }

  @Test
  fun aCopyThatThrowsEndsAndFreesItsPlace() {
    val told = LinkedBlockingQueue<Int>()
    val copies = ShareCopies(limitMs = 60_000, places = 1)
    repeat(3) { index ->
      copies.start { copy ->
        copy.atEnd { told.add(index) }
        throw SecurityException("no grant")
      }
    }
    assertEquals(listOf(0, 1, 2), List(3) { told.poll(10, TimeUnit.SECONDS) })
  }

  @Test
  fun theInboxIsBoundedAcrossShares() {
    val inbox = inbox(maxFile = 1000, maxInbox = 2500)
    inbox.put(null, 1000, 1000)
    val writing = inbox.begin(null, 1)!!
    assertFalse(writing.add("c", "image/png", bytes(1000)))
    writing.finish()
    repeat(ShareRules.MAX_SHARES - 2) { inbox.put("words $it") }
    assertNull(inbox.begin("one more", 0))
    assertEquals(1, inbox.takeRefused())
    assertEquals(0, inbox.takeRefused())
  }

  @Test
  fun noMoreFilesThanAMessageCarries() {
    val inbox = inbox()
    val writing = inbox.begin(null, 12)!!
    repeat(12) { writing.add("f", "image/png", bytes(1)) }
    writing.finish()
    val share = inbox.pending().single()
    assertEquals(ShareRules.MAX_FILES, share.files.size)
    assertEquals(2, share.leftOut)
  }

  @Test
  fun endlessTextIsLeftOutNotCut() {
    val inbox = inbox()
    inbox.begin("a".repeat(ShareRules.MAX_TEXT + 1), 0)!!.finish()
    val share = inbox.pending().single()
    assertNull(share.text)
    assertEquals(1, share.leftOut)
    inbox.wordsDone(share.id)
    assertTrue(inbox.pending().isEmpty())
  }

  @Test
  fun thePageCannotNameAnotherPath() {
    val inbox = inbox()
    val id = inbox.put("words", 3)
    File(folder.root, "secret").writeText("secret")
    for (bad in listOf("..", "../secret", "", "$id/..", "$id.part")) {
      assertThrows(IOException::class.java) { inbox.readFile(bad, 0, 0) }
      assertThrows(IOException::class.java) { inbox.discard(bad) }
    }
    for (key in listOf(-1, 10)) {
      assertThrows(IOException::class.java) { inbox.readFile(id, key, 0) }
      assertThrows(IOException::class.java) { inbox.fileDone(id, key) }
    }
    assertThrows(IOException::class.java) { inbox.readFile(id, 0, -1) }
    assertEquals(1, inbox.pending().size)
    inbox.discard(id)
    assertTrue(inbox.pending().isEmpty())
  }

  @Test
  fun aForgottenShareAndForeignEntriesGo() {
    inbox().put("words")
    File(root, "stray").mkdirs()
    clock += 6L * 24 * 60 * 60 * 1000
    assertEquals(1, inbox().pending().size)
    assertFalse(File(root, "stray").exists())
    clock += 2L * 24 * 60 * 60 * 1000
    assertTrue(inbox().pending().isEmpty())
  }

  @Test
  fun onlyAnotherAppsContentIsRead() {
    val own = "dev.spwnd.rein"
    assertTrue(ShareRules.mayRead("content", "com.android.providers.media.documents", own))
    assertTrue(ShareRules.mayRead("content", "0@media", own))
    assertFalse(ShareRules.mayRead("file", "", own))
    assertFalse(ShareRules.mayRead("android.resource", own, own))
    assertFalse(ShareRules.mayRead("content", "dev.spwnd.rein.fileprovider", own))
    assertFalse(ShareRules.mayRead("content", "0@dev.spwnd.rein.fileprovider", own))
    assertFalse(ShareRules.mayRead("content", "DEV.spwnd.rein.fileprovider", own))
    assertFalse(ShareRules.mayRead("content", null, own))
    assertFalse(ShareRules.mayRead(null, "media", own))
  }

  @Test
  fun aTypeIsTheProvidersThenTheSharesAndOnlyWhatReinTakes() {
    assertEquals("image/png", ShareRules.mediaType("image/PNG", "image/*"))
    assertEquals("text/plain", ShareRules.mediaType(null, "text/plain; charset=utf-8"))
    assertEquals("application/pdf", ShareRules.mediaType("application/octet-stream", "application/pdf"))
    assertEquals("application/octet-stream", ShareRules.mediaType(null, "*/*"))
    assertEquals("application/octet-stream", ShareRules.mediaType("not a type", null))
    assertNull(ShareRules.mediaType("video/mp4", "image/*"))
    assertNull(ShareRules.mediaType("application/vnd.android.package-archive", null))
  }

  @Test
  fun aNameIsNeverAPathAndHidesNothing() {
    assertEquals("passwd", ShareRules.fileName("../../etc/passwd", 0))
    assertEquals("a b.jpg", ShareRules.fileName("C:\\temp\\a b.jpg", 0))
    assertEquals("shared-3", ShareRules.fileName("..", 2))
    assertEquals("shared-1", ShareRules.fileName(null, 0))
    // A direction override would show this as "ccod.exe".
    assertEquals("cexe.doc", ShareRules.fileName("c\u202Eexe.doc", 0))
    val long = ShareRules.fileName("x".repeat(500) + ".png", 0)
    assertEquals(ShareRules.MAX_NAME, long.length)
    assertTrue(long.endsWith(".png"))
  }

  @Test
  fun aLinkKeepsItsPagesTitle() {
    assertEquals("Rein\nhttps://x.dev", ShareRules.words("Rein", "https://x.dev"))
    assertEquals("Rein https://x.dev", ShareRules.words("Rein", "Rein https://x.dev"))
    assertEquals("a\nb", ShareRules.words(null, " a\r\nb\u0000 "))
    assertNull(ShareRules.words("only a title", "  "))
    assertEquals(ShareRules.MAX_SUBJECT + 5, ShareRules.words("t".repeat(5000), "body")!!.length)
  }
}
