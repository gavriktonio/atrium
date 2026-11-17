// Between the Today widget and the app's Rust side (apps/edge/app/src/
// widget.rs), both in this process:
//
// - wake(): the widget wrote a tap or a filter; Rust takes it at once.
//   Rust's app starts only with the activity in this process. Without it
//   there is no one to wake, and the widget asks for a background refresh
//   (RefreshWorker), which takes the files.
// - refresh(): the background refresh (ADR 0038). It loads Rust's library
//   when the activity has not, and blocks until the snapshot is written.
// - watch(): Rust writes `widget/reload` when what the widget shows has
//   changed; every Today widget is drawn again.

package dev.atrium.edge.widget

import android.content.Context
import android.os.FileObserver
import android.util.Log

object WidgetBridge {
  private const val TAG = "AtriumWidget"

  /** `Java_dev_atrium_edge_widget_WidgetBridge_wake` in Rust: false when
   *  the app has not started in this process. */
  @JvmStatic
  private external fun wake(): Boolean

  /** `Java_dev_atrium_edge_widget_WidgetBridge_refresh` in Rust. */
  @JvmStatic
  private external fun refresh(dataDir: String): Boolean

  /** Wakes the app; false when its Rust side is not running. */
  fun tell(): Boolean = try {
    wake()
  } catch (e: UnsatisfiedLinkError) {
    false
  }

  /** Brings the widget's snapshot up to date from the hub. Blocks, for up
   *  to 45 seconds: call it from a worker thread. */
  fun fetch(ctx: Context): Boolean = try {
    System.loadLibrary("atrium_edge_lib")
    refresh(ctx.dataDir.path).also { Log.i(TAG, "background refresh: " + if (it) "written" else "not written") }
  } catch (e: UnsatisfiedLinkError) {
    Log.w(TAG, "no Rust library for the widget's refresh", e)
    false
  }

  private var observer: FileObserver? = null

  /** Draws the widgets whenever Rust asks; from the activity's start, for
   *  as long as the process lives. */
  @Synchronized
  fun watch(ctx: Context) {
    if (observer != null) return
    val app = ctx.applicationContext
    val dir = Files.dir(app)
    dir.mkdirs()
    @Suppress("DEPRECATION") // FileObserver(File, Int) needs API 29
    observer = object : FileObserver(dir.path, MOVED_TO) {
      override fun onEvent(event: Int, path: String?) {
        if (path == "reload") TodayWidget.drawAll(app)
      }
    }.also { it.startWatching() }
  }
}
