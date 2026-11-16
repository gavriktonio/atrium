// The Today widget's background refresh (ADR 0038): every 15 minutes while
// a widget is on the home screen, and once after a tap made while the
// app's Rust side is not running. It runs Rust's refresh
// (WidgetBridge.fetch): the taps and the filter chosen on the widget go to
// the hub, what the widget shows is fetched, and every Today widget is
// drawn again. WorkManager runs it only with a network, without the app's
// window, and keeps the schedule across reboots.

package dev.atrium.edge.widget

import android.content.Context
import androidx.work.Constraints
import androidx.work.ExistingPeriodicWorkPolicy
import androidx.work.ExistingWorkPolicy
import androidx.work.NetworkType
import androidx.work.OneTimeWorkRequestBuilder
import androidx.work.PeriodicWorkRequestBuilder
import androidx.work.WorkManager
import androidx.work.Worker
import androidx.work.WorkerParameters
import java.util.concurrent.TimeUnit

class RefreshWorker(ctx: Context, params: WorkerParameters) : Worker(ctx, params) {
  override fun doWork(): Result {
    WidgetBridge.fetch(applicationContext)
    TodayWidget.drawAll(applicationContext)
    // A refresh that could not reach the hub tries again with the next one;
    // the taps it took wait in the app's write queue.
    return Result.success()
  }

  companion object {
    private const val PERIODIC = "widget-refresh"
    private const val NOW = "widget-refresh-now"

    /** Android's shortest period for background work. */
    private const val EVERY_MIN = 15L

    private val online = Constraints.Builder().setRequiredNetworkType(NetworkType.CONNECTED).build()

    /** Every 15 minutes from now on; a schedule already there is kept. */
    fun schedule(ctx: Context) {
      val work = PeriodicWorkRequestBuilder<RefreshWorker>(EVERY_MIN, TimeUnit.MINUTES)
        .setConstraints(online)
        .build()
      WorkManager.getInstance(ctx).enqueueUniquePeriodicWork(PERIODIC, ExistingPeriodicWorkPolicy.KEEP, work)
    }

    /** The last widget is gone. */
    fun cancel(ctx: Context) {
      WorkManager.getInstance(ctx).cancelUniqueWork(PERIODIC)
    }

    /** Once, as soon as there is a network: a tap the app is not running to
     *  take. A tap during a run gets a run of its own after it. */
    fun now(ctx: Context) {
      val work = OneTimeWorkRequestBuilder<RefreshWorker>().setConstraints(online).build()
      WorkManager.getInstance(ctx).enqueueUniqueWork(NOW, ExistingWorkPolicy.APPEND_OR_REPLACE, work)
    }
  }
}
