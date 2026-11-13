// Invented data for the widget gallery's preview (before the app has
// written a snapshot) and for the preview renderer. Not anyone's tasks.

import Foundation

enum Sample {
    static func row(_ ref: String, _ title: String, _ project: String, _ color: Int, _ group: String,
                    _ size: TaskSize?, _ status: TaskStatus, label: String? = nil,
                    progress: Progress? = nil) -> Row {
        Row(ref: ref, title: title, project: project, color: color, group: group, label: label, size: size,
            status: status, progress: progress, parent: progress != nil, steps: progress == nil,
            done_here: false, was: nil)
    }

    static var snapshot: Snapshot {
        let now = Date().timeIntervalSince1970
        let rows = [
            row("sample:a", "Renew the parking permit", "Home", 2, "overdue", .quick, .todo, label: "Overdue"),
            row("sample:b", "Draft the grant budget", "Studio", 3, "in_progress", .session, .in_progress),
            row("sample:c", "Write chapter 3: methods", "Thesis", 7, "in_progress", .feature, .in_progress,
                progress: Progress(done: 2, total: 5)),
            row("sample:d", "Reply to the ethics board", "Thesis", 7, "up_next", .quick, .todo),
            row("sample:e", "Homepage copy for Harbor", "Harbor", 1, "up_next", .session, .todo),
            row("sample:f", "Book the venue for the spring show", "Studio", 3, "up_next", .quick, .todo),
            row("sample:g", "Clean up the survey data", "Thesis", 7, "up_next", .session, .todo),
            row("sample:h", "Fix the bike's back brake", "Home", 2, "up_next", .quick, .todo),
        ]
        let entries = [
            Entry(title: "Studio sync", start: now + 25 * 60, end: now + 55 * 60, color: 3),
            Entry(title: "Advisor call", start: now + 3 * 3600, end: now + 3.75 * 3600, color: 7),
            Entry(title: "Dentist", start: now + 5 * 3600, end: now + 5.5 * 3600, color: nil),
        ]
        let board = Board(rows: rows, total: 11, entries: entries)
        return Snapshot(
            version: 2, paired: true, date: "2026-11-13", weekday: "Friday", day: "13 November",
            synced_at: now, stale_after: now + 1800, offline: false, calendar: true,
            filters: [Filter(id: "all", label: "Everything")], filter: "all", scope: .mine,
            boards: ["all|mine": board, "all|everyone": board]
        )
    }

    static var loaded: Loaded {
        Files.resolve(snapshot, state: WidgetState(), taps: [])
    }
}
