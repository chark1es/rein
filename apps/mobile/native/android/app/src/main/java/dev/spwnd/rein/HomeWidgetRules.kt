package dev.spwnd.rein

import java.net.URI

/** The widget decisions that need no Android, so the JVM tests cover them (ADR-260). */
internal object HomeWidgetRules {
  /** `rein://thread/…`, the only link a widget opens, or null for any other text. */
  fun threadLink(text: String): String? {
    val uri = runCatching { URI(text) }.getOrNull() ?: return null
    val thread = uri.scheme == "rein" && uri.rawAuthority == "thread" &&
      (uri.rawPath?.length ?: 0) > 1 && uri.rawQuery == null && uri.rawFragment == null
    return text.takeIf { thread }
  }

  /**
   * How many of [rows] fit under the lines above them in [heightDp]; a height
   * the launcher did not say (0) hides none.
   */
  fun fittingRows(
    heightDp: Int,
    rows: Int,
    value: Boolean,
    detail: Boolean,
    progress: Boolean,
  ): Int {
    if (heightDp <= 0) return rows
    // Padding, title and time, then each optional line, as home_widget.xml
    // draws them.
    var used = 66
    if (value) used += 32
    if (detail) used += 36
    if (progress) used += 14
    return ((heightDp - used) / ROW_DP).coerceIn(0, rows)
  }

  private const val ROW_DP = 20
}
