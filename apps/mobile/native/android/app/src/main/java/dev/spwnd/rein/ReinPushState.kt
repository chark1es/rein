package dev.spwnd.rein

import android.app.NotificationManager
import android.content.Context
import android.os.Bundle

/** Whether the exact thread is on screen in the foreground. */
object ReinPushState {
  @Volatile var foreground: Boolean = false
  @Volatile var threadId: String? = null
}

/**
 * The ongoing Live Update notifications currently in the tray (ADR-053).
 *
 * The ids are persisted because the notification service can outlive the
 * WebView: sign-out, the live-updates switch and the shared UI's list of
 * running threads all have to cancel what is already showing, even after a
 * cold start. Only per-thread ids are tracked; a grouped alert never is one.
 */
object ReinLiveNotifications {
  private const val EXTRA_THREAD = "dev.spwnd.rein.clear_thread"
  private const val EXTRA_MACHINE = "dev.spwnd.rein.clear_machine"
  private const val EXTRA_AT = "dev.spwnd.rein.clear_at"

  private fun ids(context: Context): MutableSet<String> =
    context
      .getSharedPreferences(PushPlugin.PREFERENCES, Context.MODE_PRIVATE)
      .getStringSet(PushPlugin.LIVE_THREADS_KEY, emptySet())
      ?.toMutableSet()
      ?: mutableSetOf()

  private fun manager(context: Context): NotificationManager =
    context.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager

  /** Remembers that this thread has a Live Update showing. */
  fun track(context: Context, threadId: String) {
    val ids = ids(context)
    if (!ids.add(threadId)) return
    context
      .getSharedPreferences(PushPlugin.PREFERENCES, Context.MODE_PRIVATE)
      .edit()
      .putStringSet(PushPlugin.LIVE_THREADS_KEY, ids)
      .apply()
  }

  /** Forgets a thread's Live Update, whether or not it was showing. */
  fun forget(context: Context, threadId: String) {
    val ids = ids(context)
    if (!ids.remove(threadId)) return
    context
      .getSharedPreferences(PushPlugin.PREFERENCES, Context.MODE_PRIVATE)
      .edit()
      .putStringSet(PushPlugin.LIVE_THREADS_KEY, ids)
      .apply()
  }

  /**
   * Cancels a thread's Live Update only when one is tracked.
   *
   * A thread with no tracked Live Update may have its finished, failed or
   * limit alert under the same notification id, so it is left alone.
   */
  fun cancelIfTracked(context: Context, threadId: String?) {
    if (!PushContent.turnStartClearsEntry(threadId, ids(context))) return
    threadId?.let { cancel(context, it) }
  }

  /**
   * What a clear is compared with, kept in the notification itself (ADR-269).
   *
   * It goes when the notification does, so nothing is left behind for one the
   * person dismissed.
   */
  fun clearExtras(target: ClearTarget): Bundle = Bundle().apply {
    putString(EXTRA_THREAD, target.threadId)
    putString(EXTRA_MACHINE, target.machineId)
    putLong(EXTRA_AT, target.at)
  }

  /**
   * Removes a finished thread's notification, with no sound and nothing in its
   * place, when what it shows is older than the finish (ADR-269).
   */
  fun clear(context: Context, finish: ClearTarget?) {
    if (finish == null) return
    val id = PushContent.notificationId(finish.threadId, 0)
    val extras = manager(context).activeNotifications
      .firstOrNull { it.id == id }?.notification?.extras ?: return
    val thread = extras.getString(EXTRA_THREAD) ?: return
    val shown = ClearTarget(thread, extras.getString(EXTRA_MACHINE), extras.getLong(EXTRA_AT))
    if (finish.removes(shown)) cancel(context, finish.threadId)
  }

  /** Cancels one thread's Live Update and forgets it. */
  fun cancel(context: Context, threadId: String) {
    manager(context).cancel(PushContent.notificationId(threadId, 0))
    forget(context, threadId)
  }

  /**
   * Cancels every tracked Live Update whose thread is in [stopped].
   *
   * [stopped] is the threads the connected machine lists with no turn in
   * progress. A thread it does not list is left alone: it may be running on
   * another machine.
   */
  fun cancelStopped(context: Context, stopped: Set<String>) {
    for (threadId in PushContent.staleLiveThreads(ids(context), stopped)) {
      cancel(context, threadId)
    }
  }

  /** Cancels every Live Update this app posted. */
  fun cancelAll(context: Context) {
    val manager = manager(context)
    for (threadId in ids(context)) {
      manager.cancel(PushContent.notificationId(threadId, 0))
    }
    context
      .getSharedPreferences(PushPlugin.PREFERENCES, Context.MODE_PRIVATE)
      .edit()
      .remove(PushPlugin.LIVE_THREADS_KEY)
      .apply()
  }
}

/**
 * Pending notification permission request.
 *
 * A Tauri command must answer only after the system dialog is gone, so the
 * shared object hands the result back from the activity's callback instead of
 * reporting a permission the person has not decided yet.
 */
object ReinPushPermission {
  const val REQUEST_CODE = 4821
  private var pending: app.tauri.plugin.Invoke? = null

  fun ask(activity: android.app.Activity, invoke: app.tauri.plugin.Invoke) {
    pending?.reject("a notification permission request is already open")
    pending = invoke
    activity.requestPermissions(
      arrayOf(android.Manifest.permission.POST_NOTIFICATIONS),
      REQUEST_CODE,
    )
  }

  fun resolved() {
    val invoke = pending ?: return
    pending = null
    invoke.resolve()
  }
}
