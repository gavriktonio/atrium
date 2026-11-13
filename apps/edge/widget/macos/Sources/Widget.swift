// The widget extension's entry point: one widget, Today, in medium, large
// and extra large. Its timeline is read from the app's snapshot
// (Model.swift) and drawn once a minute, so the countdown and the entries
// still to come stay right; it is read again after 15 minutes, after a
// tap, or when the app asks WidgetKit to (it does when what the widget
// shows changed).

import SwiftUI
import WidgetKit

struct TodayEntry: TimelineEntry {
    var date: Date
    var loaded: Loaded?
}

struct TodayProvider: TimelineProvider {
    func placeholder(in context: Context) -> TodayEntry {
        TodayEntry(date: .now, loaded: Sample.loaded)
    }

    func getSnapshot(in context: Context, completion: @escaping (TodayEntry) -> Void) {
        // The gallery shows invented data until the app has written a snapshot.
        completion(TodayEntry(date: .now, loaded: Files.load() ?? (context.isPreview ? Sample.loaded : nil)))
    }

    func getTimeline(in context: Context, completion: @escaping (Timeline<TodayEntry>) -> Void) {
        let loaded = Files.load()
        let now = Date()
        let minute = Calendar.current.dateInterval(of: .minute, for: now)?.start ?? now
        // One entry a minute until the timeline is read again: each one is
        // drawn when the timeline arrives, so more would slow every reload
        // (a filter tap is one).
        var entries = [TodayEntry(date: now, loaded: loaded)]
        for i in 1...15 {
            entries.append(TodayEntry(date: minute.addingTimeInterval(Double(i) * 60), loaded: loaded))
        }
        completion(Timeline(entries: entries, policy: .after(now.addingTimeInterval(15 * 60))))
    }
}

/// Hands the widget's size to the view, which the preview renderer sets itself.
struct SizedTodayView: View {
    var entry: TodayEntry
    @Environment(\.widgetFamily) private var family

    var body: some View {
        TodayView(loaded: entry.loaded, now: entry.date, family: family)
    }
}

@main
struct TodayWidget: Widget {
    var body: some WidgetConfiguration {
        StaticConfiguration(kind: Kind.today, provider: TodayProvider()) { entry in
            SizedTodayView(entry: entry)
        }
        .configurationDisplayName("Today")
        .description("What is overdue, due and in progress, beside what is left on your calendar.")
        .supportedFamilies([.systemMedium, .systemLarge, .systemExtraLarge])
        .contentMarginsDisabled()
    }
}
