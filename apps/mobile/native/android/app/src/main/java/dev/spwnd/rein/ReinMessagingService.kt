package dev.spwnd.rein

import android.app.Notification
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import com.google.firebase.messaging.FirebaseMessagingService
import com.google.firebase.messaging.RemoteMessage

/**
 * Receives Connect's FCM data messages and shows one alert (ADR-051, ADR-053).
 *
 * A data message is used rather than a notification payload so the app can
 * decide about the foreground: the thread already on screen stays quiet, and
 * every other thread still alerts. The local switch is checked here too, from
 * a flag the plugin persists, so a phone whose removal from Connect failed
 * stays silent while its switch reads Off. Tapping opens
 * `rein://thread/<id>` through the deep-link plugin, which the shared React app
 * already follows.
 *
 * A turn that is still running (working, waiting for approval, asking a
 * question) becomes an ongoing Live Update when the separate switch is on.
 * Its notification id is the thread's own, so the turn's finish, failure or
 * limit replaces it with the normal dismissible alert instead of stacking a
 * second notification. Only the working state is silent; a raised hand still
 * gets the person's attention.
 *
 * A phone that muted finished turns gets a clear instead of the finish: it
 * removes the thread's stale entry and shows nothing (ADR-269).
 */
class ReinMessagingService : FirebaseMessagingService() {
  override fun onNewToken(token: String) {
    getSharedPreferences(PushPlugin.PREFERENCES, Context.MODE_PRIVATE)
      .edit()
      .putString(PushPlugin.TOKEN_KEY, token)
      .apply()
  }

  override fun onMessageReceived(message: RemoteMessage) {
    val data = message.data
    if (PushContent.isClear(data)) {
      // Before the switches: removing a stale entry is right whatever they say.
      ReinLiveNotifications.clear(this, PushContent.from(data).target())
      return
    }
    // A process started by a message has no UI to ask, so no explicit Off is
    // an on switch: only a stored Off silences delivery here.
    val preferences = getSharedPreferences(PushPlugin.PREFERENCES, Context.MODE_PRIVATE)
    val enabled = preferences.getBoolean(PushPlugin.ENABLED_KEY, true)
    val content = PushContent.from(data)
    if (PushContent.shouldDrop(data, enabled, ReinPushState.foreground, ReinPushState.threadId)) {
      // Opening the thread already on screen removes its ongoing entry; a
      // data message for it must not bring the entry back.
      if (ReinPushState.foreground && content.threadId != null &&
        content.threadId == ReinPushState.threadId
      ) {
        ReinLiveNotifications.cancel(this, content.threadId)
      }
      return
    }
    AlertChannel.ensure(this)
    val manager = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
    val live = content.isLiveUpdate() &&
      preferences.getBoolean(PushPlugin.LIVE_UPDATES_KEY, false)
    // A turn that started is never an alert by itself: with the Live Updates
    // switch off it says nothing. A tracked Live Update left from an earlier
    // turn goes away; anything else under the thread's id is its last finish,
    // failure or limit alert, which a new turn must not erase.
    if (content.isLiveOnly() && !live) {
      ReinLiveNotifications.cancelIfTracked(this, content.threadId)
      return
    }
    if (live) {
      val threadId = content.threadId ?: return
      ReinLiveNotifications.track(this, threadId)
      manager.notify(
        PushContent.notificationId(threadId, 0),
        buildNotification(content, live = true),
      )
      return
    }
    // The final alert reuses the thread's id, so it replaces a Live Update
    // that is still showing. Forget it either way: the turn is over.
    content.threadId?.let { ReinLiveNotifications.forget(this, it) }
    val groupSequence = if (content.threadId == null) {
      val next = preferences.getInt(PushPlugin.GROUP_SEQUENCE_KEY, 0) + 1
      preferences.edit().putInt(PushPlugin.GROUP_SEQUENCE_KEY, next).apply()
      next
    } else {
      0
    }
    manager.notify(
      PushContent.notificationId(content.threadId, groupSequence),
      buildNotification(content, live = false),
    )
  }

  private fun buildNotification(content: PushContent, live: Boolean): Notification {
    // Worded in the phone's language from Connect's fields, or Connect's own
    // English words when it sent none (an older relay).
    val words = ResourceAlertWords(this)
    val text = if (live) content.liveBody(words) else content.displayBody(words)
    val builder = NotificationCompat.Builder(this, PushContent.CHANNEL_ID)
      .setSmallIcon(R.drawable.ic_stat_rein)
      .setContentTitle(content.displayTitle(words))
      .setContentText(text)
      .setPriority(NotificationCompat.PRIORITY_HIGH)
      .setContentIntent(intentFor(content.threadId, content.machineId))
    content.clearable()?.let { builder.addExtras(ReinLiveNotifications.clearExtras(it)) }
    if (!live) {
      return builder
        .setStyle(NotificationCompat.BigTextStyle().bigText(text))
        .setAutoCancel(true)
        .build()
    }
    // A turn starting is news on the lock screen, not a reason to buzz; an
    // approval or a question still alerts.
    val silent = content.state == PushContent.STATE_WORKING
    builder
      .setStyle(NotificationCompat.BigTextStyle().bigText(text))
      .setOngoing(true)
      .setAutoCancel(false)
      .setOnlyAlertOnce(silent)
      .setSilent(silent)
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.BAKLAVA &&
      NotificationManagerCompat.from(this).canPostPromotedNotifications()
    ) {
      // Android 16's Live Update surface: a promoted ongoing notification
      // with an indeterminate progress style. It needs the
      // POST_PROMOTED_NOTIFICATIONS permission, and the person can turn
      // promotion off for rein in system settings; either way the same
      // ongoing notification still shows, only without promotion, as it does
      // on older releases.
      builder
        .setRequestPromotedOngoing(true)
        .setStyle(
          NotificationCompat.ProgressStyle()
            .setStyledByProgress(false)
            .setProgressIndeterminate(true),
        )
    }
    return builder.build()
  }

  private fun intentFor(threadId: String?, machineId: String?): PendingIntent {
    val intent = if (threadId == null) {
      Intent(this, MainActivity::class.java)
    } else {
      Intent(
        Intent.ACTION_VIEW,
        Uri.parse(PushContent.deepLink(threadId, machineId)),
        this,
        MainActivity::class.java,
      )
    }
    intent.addFlags(
      Intent.FLAG_ACTIVITY_NEW_TASK or
        Intent.FLAG_ACTIVITY_CLEAR_TOP or
        Intent.FLAG_ACTIVITY_SINGLE_TOP,
    )
    return PendingIntent.getActivity(
      this,
      threadId?.hashCode() ?: 0,
      intent,
      PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
    )
  }
}
