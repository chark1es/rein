package dev.spwnd.rein

import android.app.PendingIntent
import android.appwidget.AppWidgetManager
import android.appwidget.AppWidgetProvider
import android.appwidget.AppWidgetProviderInfo
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Bundle
import android.text.format.DateUtils
import android.view.View
import android.widget.RemoteViews

/**
 * Draws a widget an agent keeps on the home screen (ADR-260).
 *
 * It only shows the copy the app stored and opens that widget's thread. A
 * host on the lock screen gets the wordmark and nothing else, whatever its
 * Android version lets it place there.
 */
class HomeWidgetProvider : AppWidgetProvider() {
  override fun onUpdate(context: Context, manager: AppWidgetManager, appWidgetIds: IntArray) {
    for (id in appWidgetIds) draw(context, manager, id)
  }

  override fun onAppWidgetOptionsChanged(
    context: Context,
    manager: AppWidgetManager,
    appWidgetId: Int,
    newOptions: Bundle?,
  ) = draw(context, manager, appWidgetId)

  override fun onDeleted(context: Context, appWidgetIds: IntArray) =
    HomeWidgets.forget(context, appWidgetIds)

  companion object {
    fun component(context: Context) = ComponentName(context, HomeWidgetProvider::class.java)

    /** Redraws every placed widget, after the app wrote a new copy. */
    fun drawAll(context: Context) {
      val manager = AppWidgetManager.getInstance(context) ?: return
      for (id in manager.getAppWidgetIds(component(context))) draw(context, manager, id)
    }

    fun draw(context: Context, manager: AppWidgetManager, appWidgetId: Int) {
      val options = manager.getAppWidgetOptions(appWidgetId) ?: Bundle.EMPTY
      val views = RemoteViews(context.packageName, R.layout.home_widget)
      val onLockScreen =
        options.getInt(AppWidgetManager.OPTION_APPWIDGET_HOST_CATEGORY) and
          AppWidgetProviderInfo.WIDGET_CATEGORY_KEYGUARD != 0
      if (onLockScreen) {
        note(views, "")
        manager.updateAppWidget(appWidgetId, views)
        return
      }
      val chosen = HomeWidgets.chosen(context, appWidgetId)
      val cards = HomeWidgets.read(context)
      val card = cards?.firstOrNull { it.id == chosen }
      when {
        card != null -> fill(context, views, card, options)
        // The copy is missing only before the app ran; that says nothing
        // about the widget.
        chosen != null && cards != null ->
          note(views, context.getString(R.string.home_widget_gone))
        else -> note(views, context.getString(R.string.home_widget_choose))
      }
      views.setOnClickPendingIntent(R.id.home_widget, opens(context, appWidgetId, card?.link))
      manager.updateAppWidget(appWidgetId, views)
    }

    /** The wordmark with one line of text, or alone. */
    private fun note(views: RemoteViews, text: String) {
      views.setTextViewText(R.id.home_widget_title, "rein")
      show(views, R.id.home_widget_value, null)
      show(views, R.id.home_widget_detail, text.ifEmpty { null })
      views.setViewVisibility(R.id.home_widget_progress, View.GONE)
      views.removeAllViews(R.id.home_widget_rows)
      show(views, R.id.home_widget_time, null)
    }

    private fun fill(context: Context, views: RemoteViews, card: HomeWidgetCard, options: Bundle) {
      views.setTextViewText(R.id.home_widget_title, card.title)
      show(views, R.id.home_widget_value, card.value)
      show(views, R.id.home_widget_detail, card.detail)
      if (card.progress == null) {
        views.setViewVisibility(R.id.home_widget_progress, View.GONE)
      } else {
        views.setViewVisibility(R.id.home_widget_progress, View.VISIBLE)
        views.setProgressBar(R.id.home_widget_progress, 100, card.progress, false)
      }
      views.removeAllViews(R.id.home_widget_rows)
      val fitting = HomeWidgetRules.fittingRows(
        options.getInt(AppWidgetManager.OPTION_APPWIDGET_MIN_HEIGHT),
        card.rows.size,
        value = card.value != null,
        detail = card.detail != null,
        progress = card.progress != null,
      )
      for ((label, value) in card.rows.take(fitting)) {
        val row = RemoteViews(context.packageName, R.layout.home_widget_row)
        row.setTextViewText(R.id.home_widget_row_label, label)
        row.setTextViewText(R.id.home_widget_row_value, value)
        views.addView(R.id.home_widget_rows, row)
      }
      // With its date: the widget is not redrawn as the day changes.
      show(
        views,
        R.id.home_widget_time,
        DateUtils.formatDateTime(
          context,
          card.updatedAt,
          DateUtils.FORMAT_SHOW_DATE or DateUtils.FORMAT_SHOW_TIME or
            DateUtils.FORMAT_ABBREV_ALL,
        ),
      )
    }

    private fun show(views: RemoteViews, id: Int, text: String?) {
      views.setViewVisibility(id, if (text == null) View.GONE else View.VISIBLE)
      views.setTextViewText(id, text ?: "")
    }

    /** Opens the widget's thread, or just rein when there is none. */
    private fun opens(context: Context, appWidgetId: Int, link: String?): PendingIntent {
      val intent = if (link == null) {
        Intent(context, MainActivity::class.java)
      } else {
        Intent(Intent.ACTION_VIEW, Uri.parse(link), context, MainActivity::class.java)
      }
      intent.addFlags(
        Intent.FLAG_ACTIVITY_NEW_TASK or
          Intent.FLAG_ACTIVITY_CLEAR_TOP or
          Intent.FLAG_ACTIVITY_SINGLE_TOP,
      )
      return PendingIntent.getActivity(
        context,
        appWidgetId,
        intent,
        PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
      )
    }
  }
}
