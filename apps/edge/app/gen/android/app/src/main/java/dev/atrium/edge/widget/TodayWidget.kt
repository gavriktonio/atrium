// The Today widget on Android (ADR 0027): the day beside the tasks that
// matter now, from the snapshot the app's Rust side writes (Model.kt). It
// is drawn again when Rust writes `widget/reload` (WidgetBridge.watch),
// after a tap here, when it is resized, at the next entry's start or end
// (an inexact alarm), and after each background refresh (RefreshWorker,
// every 15 minutes: ADR 0038), so it stays current while the app is not
// running.
//
// Taps: a status icon writes the tap for the app and draws it at once; the
// chips write the filter the same way; a row opens its task in the app;
// anywhere else opens Today. Rust takes the files: at once when the app
// runs in this process (WidgetBridge.tell), else in a background refresh
// asked for right away.

package dev.atrium.edge.widget

import android.app.AlarmManager
import android.app.PendingIntent
import android.appwidget.AppWidgetManager
import android.appwidget.AppWidgetProvider
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.graphics.Bitmap
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.util.Log

class TodayWidget : AppWidgetProvider() {
  override fun onUpdate(ctx: Context, mgr: AppWidgetManager, ids: IntArray) {
    draw(ctx, mgr, ids)
    RefreshWorker.schedule(ctx)
  }

  override fun onAppWidgetOptionsChanged(ctx: Context, mgr: AppWidgetManager, id: Int, options: Bundle) {
    draw(ctx, mgr, intArrayOf(id))
  }

  override fun onDisabled(ctx: Context) {
    ctx.getSystemService(AlarmManager::class.java)?.cancel(tick(ctx))
    RefreshWorker.cancel(ctx)
  }

  override fun onReceive(ctx: Context, intent: Intent) {
    when (intent.action) {
      STEP -> intent.data?.getQueryParameter("ref")?.let { ref -> changed(ctx) { Files.tap(ctx, ref) } }
      FILTER -> changed(ctx) {
        // Everything → each account → each group → Everything.
        val s = Files.snapshot(ctx)
        val state = Files.state(ctx, s)
        val ids = s?.filters?.map { it.id }.orEmpty().ifEmpty { listOf("all") }
        Files.save(ctx, state.copy(filter = ids[(ids.indexOf(state.filter) + 1) % ids.size]))
      }
      SCOPE -> changed(ctx) {
        // From Others (chosen in the app) to Everyone, as on macOS.
        val state = Files.state(ctx, Files.snapshot(ctx))
        Files.save(ctx, state.copy(scope = if (state.scope == Scope.EVERYONE) Scope.MINE else Scope.EVERYONE))
      }
      TICK -> drawAll(ctx)
      else -> super.onReceive(ctx, intent)
    }
  }

  /** Writes a tap or a filter, draws it at once and wakes the app, or
   *  asks for a background refresh to take it. */
  private fun changed(ctx: Context, write: () -> Unit) {
    try {
      write()
    } catch (e: Exception) {
      Log.w(TAG, "cannot hand the widget's tap to the app", e)
      return
    }
    drawAll(ctx)
    if (WidgetBridge.tell()) {
      // A cached process may be frozen as soon as this returns: keep it
      // running while the app makes the change and sends it to the hub.
      val pending = goAsync()
      Handler(Looper.getMainLooper()).postDelayed({ pending.finish() }, SEND_MS)
    } else {
      RefreshWorker.now(ctx)
    }
  }

  companion object {
    private const val TAG = "AtriumWidget"
    internal const val STEP = "dev.atrium.edge.widget.STEP"
    internal const val FILTER = "dev.atrium.edge.widget.FILTER"
    internal const val SCOPE = "dev.atrium.edge.widget.SCOPE"
    private const val TICK = "dev.atrium.edge.widget.TICK"

    /** How long a tap keeps the process awake for the app to send it. */
    private const val SEND_MS = 6_000L

    /** At least this often while entries are left: "as of" and the
     *  background refresh cover the rest. */
    private const val MAX_WAIT_S = 30 * 60L

    /** Draws every Today widget again. Any thread. */
    fun drawAll(ctx: Context) {
      val mgr = AppWidgetManager.getInstance(ctx)
      val ids = mgr.getAppWidgetIds(ComponentName(ctx, TodayWidget::class.java))
      if (ids.isNotEmpty()) draw(ctx, mgr, ids)
    }

    private fun draw(ctx: Context, mgr: AppWidgetManager, ids: IntArray) {
      val loaded = Files.load(ctx)
      val now = System.currentTimeMillis() / 1000
      // Shared by every size and widget in this drawing: one bitmap per look.
      val icons = HashMap<String, Bitmap>()
      for (id in ids) {
        try {
          mgr.updateAppWidget(id, TodayViews(ctx, loaded, now, icons).build(mgr.getAppWidgetOptions(id)))
        } catch (e: Exception) {
          Log.w(TAG, "cannot draw the Today widget", e)
        }
      }
      schedule(ctx, loaded, now)
    }

    private fun tick(ctx: Context): PendingIntent = PendingIntent.getBroadcast(
      ctx, 0, Intent(ctx, TodayWidget::class.java).setAction(TICK),
      PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
    )

    /** The next time what the widget shows changes by itself: an entry
     *  starts or ends, or the snapshot gets old. Inexact, and only while
     *  the phone is awake: that is when the widget is seen. */
    private fun schedule(ctx: Context, l: Loaded?, now: Long) {
      val am = ctx.getSystemService(AlarmManager::class.java) ?: return
      if (l == null || !l.snapshot.paired) {
        am.cancel(tick(ctx))
        return
      }
      var next = now + MAX_WAIT_S
      for (e in l.entries(now)) {
        if (e.start > now) next = minOf(next, e.start)
        next = minOf(next, e.end)
      }
      l.snapshot.staleAfter?.let { if (it > now) next = minOf(next, it) }
      am.set(AlarmManager.RTC, (next + 1) * 1000, tick(ctx))
    }
  }
}
