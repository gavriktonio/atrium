// The Today widget's data (ADR 0027): the snapshot the Atrium app writes
// (`atrium_edge_client::widget::Snapshot`), a filter chosen on the widget
// that the app has not taken yet, and the status-icon taps it hands back
// to the app. The filter is the app's: one for the window and every widget. What to show, in which
// order and under which filter is decided in Rust; this only reads it,
// picks the board for the chosen filter and lays taps not yet taken by the
// app over it, so a tap shows at once.

import Foundation
import notify

enum Kind {
    /// The widget's kind, as the app's reload names it (Bridge.swift).
    static let today = "today"
    /// Posted after a tap is written, so the app takes it at once.
    static let actionNote = "dev.atrium.edge.widget.action"
    /// The app's data folder (its bundle identifier). The extension's
    /// sandbox lets it reach only `widget/` in there (Widget.entitlements).
    static let appFolder = "dev.atrium.edge"
}

enum TaskStatus: String, Codable {
    case todo, in_progress, blocked, done, cancelled

    var isOpen: Bool { self != .done && self != .cancelled }

    var name: String {
        switch self {
        case .todo: "To do"
        case .in_progress: "In progress"
        case .blocked: "Blocked"
        case .done: "Done"
        case .cancelled: "Cancelled"
        }
    }
}

enum TaskSize: String, Codable {
    case quick, session, feature
}

struct Progress: Codable, Equatable {
    var done: Int
    var total: Int
}

struct Row: Codable, Identifiable, Equatable {
    var ref: String
    var title: String
    var project: String
    var color: Int
    var group: String
    var label: String?
    var size: TaskSize?
    var status: TaskStatus
    var progress: Progress?
    var parent: Bool
    var steps: Bool
    var done_here: Bool
    var was: TaskStatus?

    var id: String { ref }

    /// One tap on the status icon, as the app will make it: back to what
    /// it was when it was just finished here, else To do → In progress →
    /// Done (`step_of` in Rust).
    mutating func tap() {
        guard steps else { return }
        if done_here, let w = was {
            status = w
            done_here = false
            was = nil
        } else if status == .in_progress {
            was = status
            status = .done
            done_here = true
        } else {
            status = .in_progress
        }
    }
}

struct Entry: Codable, Equatable {
    var title: String
    var start: Double
    var end: Double
    var color: Int?

    var startDate: Date { Date(timeIntervalSince1970: start) }
    var endDate: Date { Date(timeIntervalSince1970: end) }
}

struct Board: Codable, Equatable {
    var rows: [Row]
    var total: Int
    var entries: [Entry]
}

struct Filter: Codable, Equatable {
    var id: String
    var label: String
}

struct Snapshot: Codable {
    var version: Int
    var paired: Bool
    var date: String
    var weekday: String
    var day: String
    var synced_at: Double?
    var stale_after: Double?
    var offline: Bool
    var calendar: Bool
    var filters: [Filter]
    /// The filter chosen in the app or on a widget.
    var filter: String
    var scope: Scope
    var boards: [String: Board]
}

enum Scope: String, Codable {
    case mine, others, everyone

    var label: String {
        switch self {
        case .mine: "Mine"
        case .others: "Others"
        case .everyone: "Everyone"
        }
    }
}

/// A filter chosen on the widget (`state.json`), until the app has taken
/// it into its own and the snapshot names it.
struct WidgetState: Codable, Equatable {
    var filter: String = "all"
    var scope: Scope = .mine
}

/// What one timeline is drawn from.
struct Loaded {
    var snapshot: Snapshot
    var state: WidgetState
    var filter: Filter
    var board: Board

    var filtered: Bool { filter.id != "all" }

    /// The hub has not answered for a while, or could not be reached.
    func isStale(at now: Date) -> Bool {
        if snapshot.offline { return true }
        guard let after = snapshot.stale_after else { return false }
        return now.timeIntervalSince1970 > after
    }

    /// Today's entries still to come or running at `now`.
    func entries(at now: Date) -> [Entry] {
        board.entries.filter { $0.endDate > now }
    }
}

enum Files {
    /// The user's real home: inside the sandbox `NSHomeDirectory()` is the
    /// extension's container.
    static var home: String {
        if let pw = getpwuid(getuid()), let dir = pw.pointee.pw_dir {
            return String(cString: dir)
        }
        return NSHomeDirectory()
    }

    static var dir: URL {
        URL(fileURLWithPath: home)
            .appendingPathComponent("Library/Application Support")
            .appendingPathComponent(Kind.appFolder)
            .appendingPathComponent("widget")
    }

    static var snapshotURL: URL { dir.appendingPathComponent("today.json") }
    static var stateURL: URL { dir.appendingPathComponent("state.json") }
    static var actionsDir: URL { dir.appendingPathComponent("actions") }

    static func snapshot(at url: URL = snapshotURL) -> Snapshot? {
        guard let data = try? Data(contentsOf: url),
              let s = try? JSONDecoder().decode(Snapshot.self, from: data),
              s.version == 2
        else { return nil }
        return s
    }

    /// A choice the app has not taken yet.
    static func pendingState() -> WidgetState? {
        guard let data = try? Data(contentsOf: stateURL) else { return nil }
        return try? JSONDecoder().decode(WidgetState.self, from: data)
    }

    /// The filter shown: the widget's choice not yet taken, else the app's.
    static func state(_ s: Snapshot? = snapshot()) -> WidgetState {
        pendingState() ?? s.map { WidgetState(filter: $0.filter, scope: $0.scope) } ?? WidgetState()
    }

    /// Writes a choice and tells the app, which makes it its own filter.
    static func save(_ state: WidgetState) {
        guard let data = try? JSONEncoder().encode(state) else { return }
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        try? data.write(to: stateURL, options: .atomic)
        notify_post(Kind.actionNote)
    }

    /// Taps the app has not taken yet, oldest first.
    static func pendingTaps() -> [String] {
        let names = (try? FileManager.default.contentsOfDirectory(atPath: actionsDir.path)) ?? []
        return names.filter { $0.hasSuffix(".json") }.sorted().compactMap { name in
            guard let data = try? Data(contentsOf: actionsDir.appendingPathComponent(name)),
                  let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any]
            else { return nil }
            return obj["ref"] as? String
        }
    }

    /// Hands a status-icon tap to the app: a file it takes, and a Darwin
    /// notification so that it does so at once.
    static func tap(_ ref: String) {
        try? FileManager.default.createDirectory(at: actionsDir, withIntermediateDirectories: true)
        let ms = Int(Date().timeIntervalSince1970 * 1000)
        let name = String(format: "%015d-%@.json", ms, UUID().uuidString)
        if let data = try? JSONSerialization.data(withJSONObject: ["ref": ref]) {
            try? data.write(to: actionsDir.appendingPathComponent(name), options: .atomic)
        }
        notify_post(Kind.actionNote)
    }

    /// The snapshot, the widget's filter and the taps not taken yet.
    static func load(from url: URL = snapshotURL) -> Loaded? {
        guard let s = snapshot(at: url) else { return nil }
        return resolve(s, state: state(s), taps: pendingTaps())
    }

    static func resolve(_ s: Snapshot, state: WidgetState, taps: [String]) -> Loaded {
        let filter = s.filters.first { $0.id == state.filter } ?? s.filters.first ?? Filter(id: "all", label: "Everything")
        var board = s.boards["\(filter.id)|\(state.scope.rawValue)"]
            ?? s.boards["all|\(state.scope.rawValue)"]
            ?? Board(rows: [], total: 0, entries: [])
        for ref in taps {
            if let i = board.rows.firstIndex(where: { $0.ref == ref }) {
                board.rows[i].tap()
            }
        }
        return Loaded(snapshot: s, state: state, filter: filter, board: board)
    }
}

enum Links {
    static let today = URL(string: "atrium://open?screen=today")!

    static func task(_ ref: String) -> URL {
        var c = URLComponents()
        c.scheme = "atrium"
        c.host = "open"
        c.queryItems = [URLQueryItem(name: "task", value: ref)]
        return c.url ?? today
    }
}

/// "in 25 min", "in 1 h 5 min", as the mockup writes a countdown.
func countdown(from now: Date, to start: Date) -> String {
    let n = max(1, Int(ceil(start.timeIntervalSince(now) / 60)))
    if n < 60 { return "in \(n) min" }
    let h = n / 60, r = n % 60
    return r > 0 ? "in \(h) h \(r) min" : "in \(h) h"
}

func clock(_ d: Date) -> String {
    let f = DateFormatter()
    f.locale = Locale(identifier: "en_GB")
    f.dateFormat = "HH:mm"
    return f.string(from: d)
}
