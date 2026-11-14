// Between the Today widget and the app's Rust side (apps/edge/app/src/
// widget.rs), both in this process:
//
// - wake(): the widget wrote a tap or a filter; Rust takes it at once.
//   Rust's library is loaded only once the activity has started in this
//   process. Without it there is no one to wake, and Rust takes the files
//   when the app next starts.
// - watch(): Rust writes `widget/reload` when what the widget shows has
//   changed; every Today widget is drawn again.

package dev.atrium.edge.widget

import android.content.Context
import android.os.FileObserver

object WidgetBridge {
  /** `Java_dev_atrium_edge_widget_WidgetBridge_wake` in Rust. */
  @JvmStatic
  private external fun wake()

  /** Wakes the app; false when its Rust side is not running. */
  fun tell(): Boolean = try {
    wake()
    true
  } catch (e: UnsatisfiedLinkError) {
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
