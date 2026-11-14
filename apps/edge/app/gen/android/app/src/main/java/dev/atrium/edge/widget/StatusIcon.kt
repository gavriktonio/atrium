// A task's status icon, drawn as apps/edge/ui/app/sizes.js and the macOS
// widget's StatusIcon.swift draw it (ADR 0022): the shape is the task's
// size (a bolt for Quick, a block for Session, a mountain for Feature, a
// dashed circle without one), it fills from the bottom as the task gets
// done (half when in progress; a parent by its subtasks), a tick when
// done, a dash when blocked, and a parent's open subtasks counted at its
// corner. Same 18×18 geometry, drawn into a bitmap: a widget cannot draw.

package dev.atrium.edge.widget

import android.content.Context
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.DashPathEffect
import android.graphics.Paint
import android.graphics.Path
import android.graphics.PorterDuff
import android.graphics.PorterDuffXfermode
import android.graphics.RectF
import android.graphics.Typeface
import dev.atrium.edge.R

object StatusIcon {
  /** The bitmap's side in units of the 18×18 shape: room for the count past
   *  the corner, with the shape in the middle. */
  private const val BOX = 26f
  private const val OFFSET = 4f

  private fun shape(size: Size?): Path = Path().apply {
    when (size) {
      Size.QUICK -> {
        moveTo(10.6f, 1.2f); lineTo(3.2f, 10.1f); lineTo(8.3f, 10.1f)
        lineTo(7.2f, 16.8f); lineTo(14.8f, 7.4f); lineTo(9.5f, 7.4f); close()
      }
      Size.SESSION -> addRoundRect(RectF(2.4f, 2.4f, 15.6f, 15.6f), 3.2f, 3.2f, Path.Direction.CW)
      Size.FEATURE -> {
        moveTo(1.2f, 16f); lineTo(6.4f, 6.6f); lineTo(8.9f, 10.5f)
        lineTo(11.8f, 4.9f); lineTo(16.8f, 16f); close()
      }
      null -> addOval(RectF(2.6f, 2.6f, 15.4f, 15.4f), Path.Direction.CW)
    }
  }

  /** How high each shape reaches, so the fill level matches what you see. */
  private fun span(size: Size?): Pair<Float, Float> = when (size) {
    Size.QUICK -> 1.2f to 16.8f
    Size.SESSION -> 2.4f to 15.6f
    Size.FEATURE -> 4.9f to 16f
    null -> 2.6f to 15.4f
  }

  private fun level(r: Row): Float {
    if (!r.status.isOpen) return 1f
    if (r.parent) {
      val p = r.progress ?: return 0f
      return if (p.total > 0) p.done.toFloat() / p.total else 0f
    }
    return if (r.status == Status.IN_PROGRESS) 0.5f else 0f
  }

  /** What makes two icons look the same, so a drawing shares their bitmap. */
  fun key(r: Row): String = "${r.size}|${r.status}|${r.parent}|${r.progress}"

  /** `px` square; the 18×18 shape takes 18/26 of it. */
  fun draw(ctx: Context, r: Row, px: Int): Bitmap {
    val bmp = Bitmap.createBitmap(px, px, Bitmap.Config.ARGB_8888)
    val c = Canvas(bmp)
    val k = px / BOX
    c.scale(k, k)
    c.translate(OFFSET, OFFSET)

    val accent = ctx.getColor(R.color.widget_accent)
    val faint = ctx.getColor(R.color.widget_faint)
    val bad = ctx.getColor(R.color.widget_bad)
    val open = r.status.isOpen
    val p = level(r)
    val blocked = r.status == Status.BLOCKED && open
    val fill = if (r.status == Status.CANCELLED) faint else accent
    val stroke = if (blocked) bad else if (p > 0) fill else faint
    val left = if (r.parent && open) maxOf(0, (r.progress?.total ?: 0) - (r.progress?.done ?: 0)) else 0
    val tick = !open && r.status != Status.CANCELLED && (r.size == null || r.size == Size.SESSION)
    val shape = shape(r.size)
    val (y0, y1) = span(r.size)

    // Inside the shape: the surface, then the fill up to its level.
    c.drawPath(shape, Paint(Paint.ANTI_ALIAS_FLAG).apply { color = ctx.getColor(R.color.widget_surface) })
    c.save()
    c.clipRect(-4f, y0 + (y1 - y0) * (1 - p), 26f, 26f)
    c.drawPath(shape, Paint(Paint.ANTI_ALIAS_FLAG).apply { color = fill })
    c.restore()
    c.drawPath(shape, Paint(Paint.ANTI_ALIAS_FLAG).apply {
      style = Paint.Style.STROKE
      strokeWidth = 1.5f
      strokeJoin = Paint.Join.ROUND
      color = stroke
      if (r.size == null) pathEffect = DashPathEffect(floatArrayOf(2.2f, 2f), 0f)
    })
    if (tick) {
      // Cut out of the fill, so it reads without colour too.
      val t = Path().apply { moveTo(6f, 9.4f); lineTo(8.1f, 11.5f); lineTo(12.2f, 7f) }
      c.drawPath(t, Paint(Paint.ANTI_ALIAS_FLAG).apply {
        style = Paint.Style.STROKE
        strokeWidth = 1.8f
        strokeCap = Paint.Cap.ROUND
        strokeJoin = Paint.Join.ROUND
        xfermode = PorterDuffXfermode(PorterDuff.Mode.CLEAR)
      })
    }
    if (blocked) {
      c.drawLine(6f, 9f, 12f, 9f, Paint(Paint.ANTI_ALIAS_FLAG).apply {
        style = Paint.Style.STROKE
        strokeWidth = 1.8f
        strokeCap = Paint.Cap.ROUND
        color = bad
      })
    }
    if (left > 0) {
      c.drawCircle(17.6f, 16.9f, 4.3f, Paint(Paint.ANTI_ALIAS_FLAG).apply {
        xfermode = PorterDuffXfermode(PorterDuff.Mode.CLEAR)
      })
      val text = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        color = ctx.getColor(R.color.widget_fg)
        textSize = 8f
        typeface = Typeface.DEFAULT_BOLD
        textAlign = Paint.Align.CENTER
      }
      val fm = text.fontMetrics
      c.drawText("$left", 17.6f, 16.9f - (fm.ascent + fm.descent) / 2, text)
    }
    return bmp
  }
}
