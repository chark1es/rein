package dev.spwnd.rein

import android.app.Activity
import android.app.AlertDialog
import android.appwidget.AppWidgetManager
import android.content.Intent
import android.os.Bundle

/**
 * Asks which of the agents' widgets a placed widget shows (ADR-260). The
 * launcher opens it when the person adds or reconfigures the widget. It is
 * exported for that, so it acts only on a widget of this app and hands
 * nothing back but its id.
 */
class HomeWidgetChooser : Activity() {
  private var dialog: AlertDialog? = null

  override fun onCreate(savedInstanceState: Bundle?) {
    super.onCreate(savedInstanceState)
    setResult(RESULT_CANCELED)
    val id = intent?.getIntExtra(
      AppWidgetManager.EXTRA_APPWIDGET_ID,
      AppWidgetManager.INVALID_APPWIDGET_ID,
    ) ?: AppWidgetManager.INVALID_APPWIDGET_ID
    val manager = AppWidgetManager.getInstance(this)
    if (manager?.getAppWidgetInfo(id)?.provider != HomeWidgetProvider.component(this)) {
      finish()
      return
    }
    val cards = HomeWidgets.read(this).orEmpty()
    val builder = AlertDialog.Builder(this, R.style.HomeWidgetDialog)
      .setTitle(R.string.home_widget_pick)
      .setOnCancelListener { finish() }
    if (cards.isEmpty()) {
      builder.setMessage(R.string.home_widget_none)
        .setPositiveButton(android.R.string.ok) { _, _ -> finish() }
    } else {
      builder.setItems(cards.map { it.title }.toTypedArray()) { _, index ->
        HomeWidgets.choose(this, id, cards[index].id)
        HomeWidgetProvider.draw(this, manager, id)
        setResult(RESULT_OK, Intent().putExtra(AppWidgetManager.EXTRA_APPWIDGET_ID, id))
        finish()
      }
    }
    dialog = builder.show()
  }

  override fun onDestroy() {
    dialog?.dismiss()
    super.onDestroy()
  }
}
