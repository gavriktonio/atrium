// The Today widget's views for one size (the design in ADR 0027 and the
// macOS widget's TodayView.swift):
//
// - With calendar entries left today and room for it: the day on the left
//   (weekday, date, the next entries), the tasks on the right, and a
//   footer with "+N more", "as of" when stale, and the filter chips.
// - Otherwise: the date in a header line with the chips, and the tasks
//   across the width, with their project when there is room.
//
// As many task rows show as fit the height, up to the snapshot's eight.
// Android draws the widget at several sizes (portrait, landscape); from
// Android 12 each gets its own views.

package dev.atrium.edge.widget

import android.app.PendingIntent
import android.appwidget.AppWidgetManager
import android.content.Context
import android.content.Intent
import android.graphics.Bitmap
import android.graphics.Typeface
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.text.SpannableString
import android.text.SpannableStringBuilder
import android.text.Spanned
import android.text.style.ForegroundColorSpan
import android.text.style.StrikethroughSpan
import android.text.style.StyleSpan
import android.util.SizeF
import android.view.View
import android.widget.RemoteViews
import androidx.annotation.ColorRes
import dev.atrium.edge.MainActivity
import dev.atrium.edge.R
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale
import kotlin.math.roundToInt

internal class TodayViews(
  private val ctx: Context,
  private val loaded: Loaded?,
  /** Unix seconds. */
  private val now: Long,
  private val icons: MutableMap<String, Bitmap>,
) {
  private val pkg = ctx.packageName

  fun build(options: Bundle): RemoteViews {
    if (Build.VERSION.SDK_INT >= 31) {
      @Suppress("DEPRECATION") // the typed getter needs API 33
      val sizes = options.getParcelableArrayList<SizeF>(AppWidgetManager.OPTION_APPWIDGET_SIZES)
      if (!sizes.isNullOrEmpty()) {
        return RemoteViews(sizes.distinct().take(16).associateWith { sized(it.width, it.height) })
      }
    }
    // Before Android 12: the portrait size (narrowest width, tallest height).
    val w = options.getInt(AppWidgetManager.OPTION_APPWIDGET_MIN_WIDTH).takeIf { it > 0 } ?: 250
    val h = options.getInt(AppWidgetManager.OPTION_APPWIDGET_MAX_HEIGHT).takeIf { it > 0 } ?: 110
    return sized(w.toFloat(), h.toFloat())
  }

  /** The views for `w` × `h` dp. */
  private fun sized(w: Float, h: Float): RemoteViews {
    val l = loaded
    if (l == null || !l.snapshot.paired) {
      return RemoteViews(pkg, R.layout.widget_unpaired).also {
        it.setOnClickPendingIntent(android.R.id.background, open(Links.today))
      }
    }
    val entries = if (l.snapshot.calendar) l.entries(now) else emptyList()
    val beside = entries.isNotEmpty() && w >= 250
    val v = RemoteViews(pkg, if (beside) R.layout.widget_beside else R.layout.widget_wide)
    v.setOnClickPendingIntent(android.R.id.background, open(Links.today))
    chips(v, l)
    val stale = l.isStale(now)
    if (beside) {
      v.setTextViewText(R.id.weekday, l.snapshot.weekday)
      v.setTextViewText(R.id.date, l.snapshot.day)
      // Below the padding, the weekday and the date: about 40 dp an entry.
      val fit = ((h - 24 - 44 - 8) / 40).toInt().coerceIn(1, 5)
      entries(v, entries.take(fit))
      val shown = rows(v, l, fit(h - 24 - 24 - 4), project = w >= 420)
      note(v, l, l.board.total - shown, stale, both = true)
    } else {
      v.setTextViewText(R.id.date, dateLine(l, w))
      val shown = rows(v, l, fit(h - 24 - 26 - 6), project = w >= 260)
      note(v, l, l.board.total - shown, stale, both = false)
    }
    return v
  }

  /** How many rows fit in `space` dp: 36 each, a 1 dp line between, the
   *  sheet's border around. */
  private fun fit(space: Float): Int = ((space - 1) / 37).toInt().coerceIn(1, 8)

  /** `Thursday 13 November`, shorter as the width gives way to the chips. */
  private fun dateLine(l: Loaded, w: Float): String {
    val wd = l.snapshot.weekday
    val day = l.snapshot.day
    return when {
      w >= 330 -> "$wd $day"
      w >= 270 -> "${wd.take(3)} $day"
      else -> {
        val parts = day.split(" ")
        "${wd.take(3)} " + if (parts.size == 2) "${parts[0]} ${parts[1].take(3)}" else day
      }
    }
  }

  private fun rows(v: RemoteViews, l: Loaded, count: Int, project: Boolean): Int {
    v.removeAllViews(R.id.rows)
    val rows = l.board.rows.take(count)
    if (rows.isEmpty()) {
      v.setViewVisibility(R.id.rows, View.GONE)
      v.setViewVisibility(R.id.calm, View.VISIBLE)
      return 0
    }
    rows.forEachIndexed { i, r ->
      if (i > 0) v.addView(R.id.rows, RemoteViews(pkg, R.layout.widget_divider))
      v.addView(R.id.rows, row(r, project))
    }
    return rows.size
  }

  private fun row(r: Row, project: Boolean): RemoteViews {
    val v = RemoteViews(pkg, R.layout.widget_row)
    color(v, R.id.bar, "setBackgroundColor", projectColor(r.color))
    v.setImageViewBitmap(R.id.icon, icon(r))
    val task = open(Links.task(r.ref))
    if (r.steps) {
      v.setOnClickPendingIntent(R.id.icon, step(r.ref))
      val w = r.was
      v.setContentDescription(
        R.id.icon,
        if (r.doneHere && w != null) "${r.title}, done. Back to ${w.label.lowercase()}."
        else "${r.title}, ${r.status.label}. Mark ${if (r.status == Status.IN_PROGRESS) "done" else "in progress"}.",
      )
    } else {
      // A parent task's icon, or one the app cannot change: open it.
      v.setOnClickPendingIntent(R.id.icon, task)
      v.setContentDescription(R.id.icon, "${r.title}, ${r.status.label}. Opens it in Atrium.")
    }
    v.setOnClickPendingIntent(R.id.open, task)
    v.setContentDescription(R.id.open, "${r.title}, ${r.status.label}${r.label?.let { ", $it" } ?: ""}. Opens it in Atrium.")

    val done = !r.status.isOpen
    v.setTextViewText(
      R.id.title,
      if (done) SpannableString(r.title).apply { setSpan(StrikethroughSpan(), 0, length, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE) }
      else r.title,
    )
    color(v, R.id.title, "setTextColor", if (done) R.color.widget_muted else R.color.widget_fg)
    if (r.label != null && !r.doneHere) {
      val over = r.group == "overdue"
      v.setViewVisibility(R.id.label, View.VISIBLE)
      v.setTextViewText(R.id.label, r.label)
      v.setInt(R.id.label, "setBackgroundResource", if (over) R.drawable.widget_label_bad else R.drawable.widget_label_ok)
      color(v, R.id.label, "setTextColor", if (over) R.color.widget_bad else R.color.widget_accent)
    }
    val p = r.progress
    if (r.parent && p != null) {
      v.setViewVisibility(R.id.progress, View.VISIBLE)
      v.setTextViewText(R.id.progress, "${p.done}/${p.total}")
    }
    if (project && r.project.isNotEmpty()) {
      v.setViewVisibility(R.id.project, View.VISIBLE)
      v.setTextViewText(R.id.project, r.project)
    }
    return v
  }

  /** The status icon, 28 dp across (its shape about 19 dp, as on macOS). */
  private fun icon(r: Row): Bitmap {
    val px = (28 * ctx.resources.displayMetrics.density).roundToInt()
    return icons.getOrPut("${StatusIcon.key(r)}|$px") { StatusIcon.draw(ctx, r, px) }
  }

  private fun entries(v: RemoteViews, list: List<Entry>) {
    v.removeAllViews(R.id.entries)
    // Fewer entries take the room: their titles may wrap.
    val lines = when (list.size) {
      1 -> 3
      2 -> 2
      else -> 1
    }
    list.forEachIndexed { i, e ->
      val ev = RemoteViews(pkg, R.layout.widget_entry)
      color(ev, R.id.entry_bar, "setBackgroundColor", e.color?.let { projectColor(it) } ?: R.color.widget_calendar)
      ev.setTextViewText(R.id.entry_at, at(e, i == 0))
      ev.setTextViewText(R.id.entry_title, e.title)
      ev.setInt(R.id.entry_title, "setMaxLines", lines)
      v.addView(R.id.entries, ev)
    }
  }

  /** `now · until 11:00` while it runs, else `10:30 – 11:00`, the next
   *  one's start in the accent. No countdown: a widget here is not drawn
   *  every minute. */
  private fun at(e: Entry, first: Boolean): CharSequence {
    val b = SpannableStringBuilder()
    if (e.start <= now && now < e.end) {
      strong(b, "now")
      b.append(" · until ").append(clock(e.end))
    } else {
      if (first) strong(b, clock(e.start)) else b.append(clock(e.start))
      b.append(" – ").append(clock(e.end))
    }
    return b
  }

  private fun strong(b: SpannableStringBuilder, text: String) {
    val start = b.length
    b.append(text)
    b.setSpan(StyleSpan(Typeface.BOLD), start, b.length, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
    b.setSpan(ForegroundColorSpan(ctx.getColor(R.color.widget_accent)), start, b.length, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
  }

  /** 24-hour, as the app and the macOS widget write times. */
  private fun clock(sec: Long): String = CLOCK.get()!!.format(Date(sec * 1000))

  /** "+N more" and "as of HH:MM"; the header line has room for one. */
  private fun note(v: RemoteViews, l: Loaded, more: Int, stale: Boolean, both: Boolean) {
    val b = SpannableStringBuilder()
    if (more > 0 && (both || !stale)) {
      b.append("+$more more")
      b.setSpan(StyleSpan(Typeface.BOLD), 0, b.length, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
      b.setSpan(ForegroundColorSpan(ctx.getColor(R.color.widget_fg)), 0, b.length, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
    }
    if (stale) {
      if (b.isNotEmpty()) b.append("  ")
      b.append(l.snapshot.syncedAt?.let { "↻ as of ${clock(it)}" } ?: "↻ offline")
    }
    v.setTextViewText(R.id.note, b)
    if (!both) v.setViewVisibility(R.id.note, if (b.isEmpty()) View.GONE else View.VISIBLE)
    if (stale) {
      v.setContentDescription(
        R.id.note,
        if (l.snapshot.offline) "Atrium cannot reach the hub; $b" else "Last updated $b",
      )
    }
  }

  /** The app's filter, shared with the window and every widget: one chip
   *  moves the project filter on, the other switches Mine and Everyone. */
  private fun chips(v: RemoteViews, l: Loaded) {
    v.setTextViewText(R.id.chip_filter, l.filter.label)
    chip(v, R.id.chip_filter, l.filtered)
    v.setOnClickPendingIntent(R.id.chip_filter, broadcast(TodayWidget.FILTER))
    v.setContentDescription(R.id.chip_filter, "Projects: ${l.filter.label}. Tap for the next.")
    val scope = l.state.scope
    v.setTextViewText(R.id.chip_scope, scope.label)
    chip(v, R.id.chip_scope, scope != Scope.MINE)
    v.setOnClickPendingIntent(R.id.chip_scope, broadcast(TodayWidget.SCOPE))
    v.setContentDescription(
      R.id.chip_scope,
      when (scope) {
        Scope.EVERYONE -> "Everyone's tasks. Tap for yours."
        Scope.OTHERS -> "Others' tasks. Tap for everyone's."
        Scope.MINE -> "Your tasks. Tap for everyone's."
      },
    )
  }

  private fun chip(v: RemoteViews, id: Int, on: Boolean) {
    v.setInt(id, "setBackgroundResource", if (on) R.drawable.widget_chip_on else R.drawable.widget_chip)
    color(v, id, "setTextColor", if (on) R.color.widget_accent else R.color.widget_muted)
  }

  /** A project's colour slot (1–8); others take the calendar's colour. */
  @ColorRes
  private fun projectColor(slot: Int): Int = PROJECTS.getOrNull(slot - 1) ?: R.color.widget_calendar

  /** From Android 12 the launcher resolves the colour, so it follows the
   *  dark theme without a new drawing. */
  private fun color(v: RemoteViews, id: Int, method: String, @ColorRes res: Int) {
    if (Build.VERSION.SDK_INT >= 31) v.setColor(id, method, res) else v.setInt(id, method, ctx.getColor(res))
  }

  private fun open(uri: Uri): PendingIntent = PendingIntent.getActivity(
    ctx, 0,
    Intent(Intent.ACTION_VIEW, uri, ctx, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK),
    PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
  )

  private fun step(ref: String): PendingIntent = PendingIntent.getBroadcast(
    ctx, 0,
    // The ref in the data keeps each row's intent apart.
    Intent(TodayWidget.STEP, Uri.Builder().scheme("atrium-widget").authority("step").appendQueryParameter("ref", ref).build(),
      ctx, TodayWidget::class.java),
    PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
  )

  private fun broadcast(action: String): PendingIntent = PendingIntent.getBroadcast(
    ctx, 0, Intent(ctx, TodayWidget::class.java).setAction(action),
    PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
  )

  private companion object {
    // Not ThreadLocal.withInitial: that needs API 26.
    val CLOCK = object : ThreadLocal<SimpleDateFormat>() {
      override fun initialValue() = SimpleDateFormat("HH:mm", Locale.ROOT)
    }

    val PROJECTS = intArrayOf(
      R.color.widget_p1, R.color.widget_p2, R.color.widget_p3, R.color.widget_p4,
      R.color.widget_p5, R.color.widget_p6, R.color.widget_p7, R.color.widget_p8,
    )
  }
}
