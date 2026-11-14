// The Today widget's data (ADR 0027), as the macOS widget's Model.swift
// reads it: the snapshot the app writes (`atrium_edge_client::widget::
// Snapshot`, `widget/today.json` in the app's data folder), a filter chosen
// on the widget that the app has not taken yet (`state.json`), and the
// status-icon taps it hands back to the app (`actions/*.json`). What to
// show, in which order and under which filter is decided in Rust; this
// only reads it, picks the board for the chosen filter and lays taps not
// yet taken by the app over it, so a tap shows at once.

package dev.atrium.edge.widget

import android.content.Context
import android.net.Uri
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.util.Locale
import java.util.UUID

enum class Status(val wire: String, val label: String) {
  TO_DO("todo", "To do"),
  IN_PROGRESS("in_progress", "In progress"),
  BLOCKED("blocked", "Blocked"),
  DONE("done", "Done"),
  CANCELLED("cancelled", "Cancelled");

  val isOpen: Boolean get() = this != DONE && this != CANCELLED

  companion object {
    fun of(s: String?): Status? = values().firstOrNull { it.wire == s }
  }
}

enum class Size(val wire: String) {
  QUICK("quick"), SESSION("session"), FEATURE("feature");

  companion object {
    fun of(s: String?): Size? = values().firstOrNull { it.wire == s }
  }
}

enum class Scope(val wire: String, val label: String) {
  MINE("mine", "Mine"), OTHERS("others", "Others"), EVERYONE("everyone", "Everyone");

  companion object {
    fun of(s: String?): Scope = values().firstOrNull { it.wire == s } ?: MINE
  }
}

data class Progress(val done: Int, val total: Int)

data class Row(
  val ref: String,
  val title: String,
  val project: String,
  val color: Int,
  val group: String,
  val label: String?,
  val size: Size?,
  var status: Status,
  val progress: Progress?,
  val parent: Boolean,
  val steps: Boolean,
  var doneHere: Boolean,
  var was: Status?,
) {
  /** One tap on the status icon, as the app will make it: back to what it
   *  was when it was just finished here, else To do → In progress → Done
   *  (`step_of` in Rust). */
  fun tap() {
    if (!steps) return
    val w = was
    if (doneHere && w != null) {
      status = w
      doneHere = false
      was = null
    } else if (status == Status.IN_PROGRESS) {
      was = status
      status = Status.DONE
      doneHere = true
    } else {
      status = Status.IN_PROGRESS
    }
  }
}

/** A calendar entry; times in Unix seconds. */
data class Entry(val title: String, val start: Long, val end: Long, val color: Int?)

data class Board(val rows: List<Row>, val total: Int, val entries: List<Entry>)

data class Filter(val id: String, val label: String)

data class Snapshot(
  val paired: Boolean,
  val weekday: String,
  val day: String,
  val syncedAt: Long?,
  val staleAfter: Long?,
  val offline: Boolean,
  val calendar: Boolean,
  val filters: List<Filter>,
  /** The filter chosen in the app or on a widget. */
  val filter: String,
  val scope: Scope,
  val boards: Map<String, Board>,
)

/** A filter chosen on the widget (`state.json`), until the app has taken it
 *  into its own and the snapshot names it. */
data class WidgetState(val filter: String = "all", val scope: Scope = Scope.MINE)

/** What one drawing is made from. */
class Loaded(val snapshot: Snapshot, val state: WidgetState, val filter: Filter, val board: Board) {
  val filtered: Boolean get() = filter.id != "all"

  /** The hub has not answered for a while, or could not be reached. */
  fun isStale(nowSec: Long): Boolean {
    if (snapshot.offline) return true
    val after = snapshot.staleAfter ?: return false
    return nowSec > after
  }

  /** Today's entries still to come or running at `nowSec`. */
  fun entries(nowSec: Long): List<Entry> = board.entries.filter { it.end > nowSec }
}

private fun JSONObject.str(key: String): String? = if (isNull(key)) null else optString(key)
private fun JSONObject.long(key: String): Long? = if (isNull(key)) null else optDouble(key).toLong()
private fun JSONObject.int(key: String): Int? = if (isNull(key)) null else optInt(key)
private fun JSONArray.objects(): List<JSONObject> = (0 until length()).map { getJSONObject(it) }

object Files {
  /** The snapshot's format the widget knows (`VERSION` in Rust). */
  private const val VERSION = 2

  /** `widget/` in the app's data folder, where the app keeps its cache,
   *  queue and preferences (Tauri's `app_data_dir`). */
  fun dir(ctx: Context): File = File(ctx.dataDir, "widget")

  private fun stateFile(ctx: Context) = File(dir(ctx), "state.json")
  private fun actionsDir(ctx: Context) = File(dir(ctx), "actions")

  fun snapshot(ctx: Context): Snapshot? = try {
    val o = JSONObject(File(dir(ctx), "today.json").readText())
    if (o.optInt("version") != VERSION) null else parse(o)
  } catch (e: Exception) {
    null
  }

  private fun parse(o: JSONObject): Snapshot {
    val boards = mutableMapOf<String, Board>()
    val b = o.getJSONObject("boards")
    for (key in b.keys()) {
      val board = b.getJSONObject(key)
      boards[key] = Board(
        rows = board.getJSONArray("rows").objects().map { r ->
          Row(
            ref = r.getString("ref"),
            title = r.optString("title"),
            project = r.optString("project"),
            color = r.optInt("color"),
            group = r.optString("group"),
            label = r.str("label"),
            size = Size.of(r.str("size")),
            status = Status.of(r.str("status")) ?: Status.TO_DO,
            progress = r.optJSONObject("progress")?.let { Progress(it.optInt("done"), it.optInt("total")) },
            parent = r.optBoolean("parent"),
            steps = r.optBoolean("steps"),
            doneHere = r.optBoolean("done_here"),
            was = Status.of(r.str("was")),
          )
        },
        total = board.optInt("total"),
        entries = board.getJSONArray("entries").objects().map { e ->
          Entry(e.optString("title"), e.long("start") ?: 0, e.long("end") ?: 0, e.int("color"))
        },
      )
    }
    return Snapshot(
      paired = o.optBoolean("paired"),
      weekday = o.optString("weekday"),
      day = o.optString("day"),
      syncedAt = o.long("synced_at"),
      staleAfter = o.long("stale_after"),
      offline = o.optBoolean("offline"),
      calendar = o.optBoolean("calendar"),
      filters = o.getJSONArray("filters").objects().map { Filter(it.getString("id"), it.optString("label")) },
      filter = o.optString("filter", "all"),
      scope = Scope.of(o.str("scope")),
      boards = boards,
    )
  }

  /** A choice the app has not taken yet. */
  private fun pendingState(ctx: Context): WidgetState? = try {
    val o = JSONObject(stateFile(ctx).readText())
    WidgetState(o.optString("filter", "all"), Scope.of(o.str("scope")))
  } catch (e: Exception) {
    null
  }

  /** The filter shown: the widget's choice not yet taken, else the app's. */
  fun state(ctx: Context, s: Snapshot?): WidgetState =
    pendingState(ctx) ?: s?.let { WidgetState(it.filter, it.scope) } ?: WidgetState()

  /** Writes a file whole: beside it first, then moved into place, so the
   *  app never reads half of one. */
  private fun writeWhole(file: File, text: String) {
    file.parentFile?.mkdirs()
    val tmp = File(file.parentFile, file.name + ".tmp")
    tmp.writeText(text)
    if (!tmp.renameTo(file)) {
      tmp.delete()
      throw java.io.IOException("cannot write ${file.name}")
    }
  }

  /** Writes a choice; the app makes it its own filter. */
  fun save(ctx: Context, state: WidgetState) {
    val o = JSONObject().put("filter", state.filter).put("scope", state.scope.wire)
    writeWhole(stateFile(ctx), o.toString())
  }

  /** Taps the app has not taken yet, oldest first. */
  private fun pendingTaps(ctx: Context): List<String> {
    val names = actionsDir(ctx).list()?.filter { it.endsWith(".json") }?.sorted() ?: return emptyList()
    return names.mapNotNull { name ->
      try {
        JSONObject(File(actionsDir(ctx), name).readText()).str("ref")
      } catch (e: Exception) {
        null
      }
    }
  }

  /** Hands a status-icon tap to the app: a file it takes. */
  fun tap(ctx: Context, ref: String) {
    val name = String.format(Locale.ROOT, "%015d-%s.json", System.currentTimeMillis(), UUID.randomUUID())
    writeWhole(File(actionsDir(ctx), name), JSONObject().put("ref", ref).toString())
  }

  /** The snapshot, the widget's filter and the taps not taken yet. */
  fun load(ctx: Context): Loaded? {
    val s = snapshot(ctx) ?: return null
    return resolve(s, state(ctx, s), pendingTaps(ctx))
  }

  private fun resolve(s: Snapshot, state: WidgetState, taps: List<String>): Loaded {
    val filter = s.filters.firstOrNull { it.id == state.filter } ?: s.filters.firstOrNull() ?: Filter("all", "Everything")
    val found = s.boards["${filter.id}|${state.scope.wire}"] ?: s.boards["all|${state.scope.wire}"]
    // Copies, so a tap laid over one drawing does not stay for the next.
    val board = found?.copy(rows = found.rows.map { it.copy() }) ?: Board(emptyList(), 0, emptyList())
    for (ref in taps) board.rows.firstOrNull { it.ref == ref }?.tap()
    return Loaded(s, state, filter, board)
  }
}

object Links {
  val today: Uri = Uri.parse("atrium://open?screen=today")

  fun task(ref: String): Uri =
    Uri.Builder().scheme("atrium").authority("open").appendQueryParameter("task", ref).build()
}
