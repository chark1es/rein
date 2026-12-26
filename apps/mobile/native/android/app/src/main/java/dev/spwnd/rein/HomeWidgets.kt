package dev.spwnd.rein

import android.content.Context
import android.util.AtomicFile
import java.io.File
import org.json.JSONObject

/** One widget an agent keeps: text of a fixed shape (ADR-276). */
internal data class HomeWidgetCard(
  val id: String,
  val title: String,
  val value: String?,
  val detail: String?,
  val progress: Int?,
  val rows: List<Pair<String, String>>,
  /** The thread that keeps it, or null when the text was not such a link. */
  val link: String?,
  val updatedAt: Long,
)

/**
 * The phone's copy of the widgets, as the shared UI wrote it
 * (`apps/ui/src/features/homeWidgets/native.ts`), and which one each placed
 * widget shows. Both stay in the app's private storage; the copy is left out
 * of backups.
 */
internal object HomeWidgets {
  private const val VERSION = 1
  private const val PREFERENCES = "rein_home_widgets"

  private fun file(context: Context) =
    AtomicFile(File(context.noBackupFilesDir, "home-widgets.json"))

  /** A text that may be left out. Android's `optString` reads a JSON null as "null". */
  private fun JSONObject.textOrNull(name: String): String? =
    if (isNull(name)) null else optString(name).ifEmpty { null }

  /** Reads the app's JSON. Throws on another version or broken text. */
  fun parse(text: String): List<HomeWidgetCard> {
    val root = JSONObject(text)
    require(root.getInt("v") == VERSION) { "unknown version" }
    val widgets = root.getJSONArray("widgets")
    return (0 until widgets.length()).map { index ->
      val widget = widgets.getJSONObject(index)
      val rows = widget.getJSONArray("rows")
      HomeWidgetCard(
        id = widget.getString("id"),
        title = widget.getString("title"),
        value = widget.textOrNull("value"),
        detail = widget.textOrNull("detail"),
        progress = if (widget.isNull("progress")) null else widget.getInt("progress").coerceIn(0, 100),
        rows = (0 until rows.length()).map { row ->
          rows.getJSONObject(row).let { it.getString("label") to it.getString("value") }
        },
        link = HomeWidgetRules.threadLink(widget.getString("url")),
        updatedAt = widget.getLong("at"),
      )
    }
  }

  /** Keeps [text] after checking that it can be read back. */
  fun write(context: Context, text: String) {
    parse(text)
    val file = file(context)
    val stream = file.startWrite()
    try {
      stream.write(text.toByteArray())
      file.finishWrite(stream)
    } catch (error: Exception) {
      file.failWrite(stream)
      throw error
    }
  }

  /** The widgets, or null before the app wrote any. */
  fun read(context: Context): List<HomeWidgetCard>? =
    runCatching { parse(String(file(context).readFully())) }.getOrNull()

  private fun choices(context: Context) =
    context.getSharedPreferences(PREFERENCES, Context.MODE_PRIVATE)

  fun chosen(context: Context, appWidgetId: Int): String? =
    choices(context).getString("widget_$appWidgetId", null)

  fun choose(context: Context, appWidgetId: Int, id: String) =
    choices(context).edit().putString("widget_$appWidgetId", id).apply()

  fun forget(context: Context, appWidgetIds: IntArray) {
    val edit = choices(context).edit()
    for (id in appWidgetIds) edit.remove("widget_$id")
    edit.apply()
  }
}
