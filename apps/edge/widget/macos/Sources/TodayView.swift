// The Today widget (ADR 0027; the design in atrium-widgets.html):
//
// - Medium, with calendar entries left today: the day on the left
//   (weekday, date, the next entries with a countdown), the first three
//   tasks on the right, and a footer with "+N more", "as of" when stale,
//   and the filter chips.
// - Large, with entries: the date and the chips in a header line, the next
//   three entries side by side, then seven tasks with their project.
// - Extra large, with entries: as medium, with five entries and eight
//   tasks with their project.
// - With none left, or without calendar access: the date in a header line
//   with the chips, and the tasks across the width with their project
//   (four on medium, eight on the larger sizes).
//
// Taps: a status icon steps its task (an App Intent; a parent opens
// instead), a row opens its task in the app, the chips cycle the filter,
// anywhere else opens Today.

import AppIntents
import SwiftUI
import WidgetKit

struct TodayView: View {
    var loaded: Loaded?
    var now: Date
    var family: WidgetFamily = .systemMedium

    @Environment(\.colorScheme) private var scheme
    @Environment(\.widgetRenderingMode) private var mode

    var body: some View {
        let theme = Theme.current(scheme, mode)
        Group {
            if let l = loaded, l.snapshot.paired {
                // Laid out for the space macOS really gives, which differs
                // by display and is smaller than the nominal sizes.
                GeometryReader { geo in
                    Content(l: l, now: now, family: family, theme: theme, space: geo.size.height)
                }
            } else {
                Unpaired(theme: theme)
            }
        }
        // Clear of the widget's rounded corners.
        .padding(family == .systemMedium ? 16 : 18)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .foregroundStyle(theme.fg)
        .widgetURL(Links.today)
        .containerBackground(for: .widget) { theme.bg }
    }
}

private struct Content: View {
    var l: Loaded
    var now: Date
    var family: WidgetFamily
    var theme: Theme
    /// The height inside the margins.
    var space: CGFloat

    var body: some View {
        let entries = l.snapshot.calendar ? l.entries(at: now) : []
        let large = family == .systemLarge || family == .systemExtraLarge
        if entries.isEmpty {
            // The full width: no day column without entries to show.
            Wide(l: l, now: now, theme: theme,
                 fit: large ? Fit(space - 28, want: 8, min: 34, max: 40) : Fit(space - 28, want: 4, min: 25, max: 30),
                 projectWidth: family == .systemExtraLarge ? 140 : 76)
        } else if family == .systemLarge {
            Stacked(l: l, entries: Array(entries.prefix(3)), now: now, theme: theme,
                    fit: Fit(space - 22 - 8 - Stacked.strip - 10, want: 7, min: 34, max: 40))
        } else if family == .systemExtraLarge {
            Beside(l: l, entries: Array(entries.prefix(5)), now: now, theme: theme, dayWidth: 170,
                   fit: Fit(space - 20, want: 8, min: 34, max: 42), project: true, projectWidth: 140)
        } else {
            Beside(l: l, entries: Array(entries.prefix(3)), now: now, theme: theme, dayWidth: 104,
                   fit: Fit(space - 20, want: 3, min: 30, max: 38), project: false)
        }
    }
}

/// How many task rows fit in `space`, and how tall: as many as wanted
/// while each keeps `min`, at most `max` tall. Rows keep that height when
/// there are fewer tasks, rather than stretch.
struct Fit {
    var count: Int
    var height: CGFloat

    init(_ space: CGFloat, want: Int, min: CGFloat, max: CGFloat) {
        count = Swift.max(1, Swift.min(want, Int(space / min)))
        height = Swift.min(max, (space / CGFloat(count)).rounded(.down))
    }
}

/// The date in a header line with "+N more" or "as of", and the chips.
private struct Header: View {
    var l: Loaded
    var now: Date
    var theme: Theme
    var shown: Int

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 6) {
            // The date gives way first: the count and the chips stay.
            ViewThatFits(in: .horizontal) {
                Text("\(l.snapshot.weekday) \(l.snapshot.day)")
                Text("\(String(l.snapshot.weekday.prefix(3))) \(l.snapshot.day)")
                Text("\(String(l.snapshot.weekday.prefix(3))) \(shortDay(l.snapshot.day))")
            }
            .font(Fonts.serif(16))
            .lineLimit(1)
            Spacer(minLength: 0)
            let more = l.board.total - shown
            if l.isStale(at: now) {
                Stale(l: l, theme: theme)
            } else if more > 0 {
                More(n: more, theme: theme)
            }
            Chips(l: l, theme: theme)
        }
        .frame(height: 22)
    }
}

/// The header, then `count` tasks across the width with their project.
private struct Wide: View {
    var l: Loaded
    var now: Date
    var theme: Theme
    var fit: Fit
    var projectWidth: CGFloat

    var body: some View {
        let rows = Array(l.board.rows.prefix(fit.count))
        VStack(alignment: .leading, spacing: 0) {
            Header(l: l, now: now, theme: theme, shown: rows.count)
            if rows.isEmpty {
                Calm(theme: theme, border: false).padding(.top, 10)
            } else {
                Sheet(rows: rows, theme: theme, height: fit.height, project: true, projectWidth: projectWidth)
                    .padding(.top, 6)
            }
            Spacer(minLength: 0)
        }
    }
}

/// Large: the header, the next entries side by side, then the tasks.
private struct Stacked: View {
    var l: Loaded
    var entries: [Entry]
    var now: Date
    var theme: Theme
    var fit: Fit

    /// The height of the entries' strip.
    static let strip: CGFloat = 32

    var body: some View {
        let rows = Array(l.board.rows.prefix(fit.count))
        VStack(alignment: .leading, spacing: 0) {
            Header(l: l, now: now, theme: theme, shown: rows.count)
            // The entries share the width: one alone has all of it.
            HStack(alignment: .top, spacing: 10) {
                ForEach(Array(entries.enumerated()), id: \.offset) { i, e in
                    AgendaItem(e: e, now: now, first: i == 0, theme: theme)
                        .frame(maxWidth: .infinity, alignment: .leading)
                }
            }
            .frame(height: Self.strip, alignment: .top)
            .padding(.top, 8)
            if rows.isEmpty {
                Calm(theme: theme, border: false).padding(.top, 14)
            } else {
                Sheet(rows: rows, theme: theme, height: fit.height, project: true)
                    .padding(.top, 10)
            }
            Spacer(minLength: 0)
        }
    }
}

/// Medium and extra large: the day on the left, the tasks on the right,
/// and a footer with the count and the chips.
private struct Beside: View {
    var l: Loaded
    var entries: [Entry]
    var now: Date
    var theme: Theme
    var dayWidth: CGFloat
    var fit: Fit
    var project: Bool
    var projectWidth: CGFloat = 76

    var body: some View {
        let rows = Array(l.board.rows.prefix(fit.count))
        HStack(alignment: .top, spacing: 12) {
            DayColumn(l: l, entries: entries, now: now, theme: theme)
                .frame(width: dayWidth, alignment: .leading)
            VStack(alignment: .leading, spacing: 0) {
                if rows.isEmpty {
                    Calm(theme: theme, border: true)
                } else {
                    Sheet(rows: rows, theme: theme, height: fit.height, project: project, projectWidth: projectWidth)
                }
                Spacer(minLength: 4)
                HStack(spacing: 6) {
                    Footer(l: l, now: now, theme: theme, shown: rows.count)
                }
                .frame(height: 16)
            }
            .frame(maxHeight: .infinity)
        }
    }
}

/// `13 Nov` from `13 November`.
private func shortDay(_ day: String) -> String {
    let parts = day.split(separator: " ")
    guard parts.count == 2 else { return day }
    return "\(parts[0]) \(parts[1].prefix(3))"
}

/// "+N more", "as of HH:MM" when the data is old, and the filter chips.
private struct Footer: View {
    var l: Loaded
    var now: Date
    var theme: Theme
    var shown: Int

    var body: some View {
        let more = l.board.total - shown
        let stale = l.isStale(at: now)
        ViewThatFits(in: .horizontal) {
            HStack(spacing: 6) {
                if more > 0 { More(n: more, theme: theme) }
                if stale { Stale(l: l, theme: theme) }
                Spacer(minLength: 0)
                Chips(l: l, theme: theme)
            }
            HStack(spacing: 6) {
                if stale { Stale(l: l, theme: theme) } else if more > 0 { More(n: more, theme: theme) }
                Spacer(minLength: 0)
                Chips(l: l, theme: theme)
            }
            HStack(spacing: 6) {
                Spacer(minLength: 0)
                Chips(l: l, theme: theme)
            }
        }
    }
}

private struct More: View {
    var n: Int
    var theme: Theme

    var body: some View {
        Text("+\(n) more")
            .font(Fonts.sans(11, .semibold))
            .foregroundStyle(theme.fg)
            .lineLimit(1)
            .fixedSize()
    }
}

private struct Stale: View {
    var l: Loaded
    var theme: Theme

    var body: some View {
        let label: String = {
            guard let t = l.snapshot.synced_at else { return "offline" }
            return "as of \(clock(Date(timeIntervalSince1970: t)))"
        }()
        HStack(spacing: 3) {
            Image(systemName: "arrow.clockwise").font(.system(size: 8.5, weight: .semibold))
            Text(label).lineLimit(1)
        }
        .font(Fonts.sans(11))
        .foregroundStyle(theme.faint)
        .fixedSize()
        .accessibilityLabel(l.snapshot.offline ? "Atrium cannot reach the hub; \(label)" : "Last updated \(label)")
    }
}

/// The app's filter, shared with every widget: a tap moves the project
/// filter to the next account or group, the other switches between Mine
/// and Everyone.
private struct Chips: View {
    var l: Loaded
    var theme: Theme

    var body: some View {
        HStack(spacing: 4) {
            Button(intent: CycleFilterIntent()) {
                HStack(spacing: 3) {
                    Image(systemName: "line.3.horizontal.decrease")
                        .font(.system(size: 8.5, weight: .bold))
                    Text(l.filter.label).lineLimit(1)
                }
                .chip(theme, on: l.filtered)
            }
            .buttonStyle(.plain)
            .accessibilityLabel("Projects: \(l.filter.label). Tap for the next.")
            Button(intent: ToggleScopeIntent()) {
                Text(l.state.scope.label)
                    .lineLimit(1)
                    .chip(theme, on: l.state.scope != .mine)
            }
            .buttonStyle(.plain)
            .accessibilityLabel(l.state.scope == .everyone ? "Everyone's tasks. Tap for yours."
                : l.state.scope == .others ? "Others' tasks. Tap for everyone's." : "Your tasks. Tap for everyone's.")
        }
        .fixedSize()
    }
}

private extension View {
    func chip(_ theme: Theme, on: Bool) -> some View {
        self.font(Fonts.sans(11, .semibold))
            .foregroundStyle(on ? theme.accent : theme.muted)
            .padding(.horizontal, 5)
            .frame(height: 16)
            .background(RoundedRectangle(cornerRadius: 4).fill(on && !theme.mono ? theme.sel : theme.chip))
            .overlay {
                if on && theme.mono {
                    RoundedRectangle(cornerRadius: 4).strokeBorder(theme.fg, lineWidth: 1)
                }
            }
    }
}

private struct DayColumn: View {
    var l: Loaded
    var entries: [Entry]
    var now: Date
    var theme: Theme

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            Text(l.snapshot.weekday)
                .font(Fonts.serif(17))
                .lineLimit(1)
            Text(l.snapshot.day)
                .font(Fonts.sans(12))
                .foregroundStyle(theme.muted)
                .lineLimit(1)
            VStack(alignment: .leading, spacing: 5) {
                ForEach(Array(entries.enumerated()), id: \.offset) { i, e in
                    // Fewer entries take the room: their titles may wrap.
                    AgendaItem(e: e, now: now, first: i == 0, theme: theme, lines: entries.count == 1 ? 3 : entries.count == 2 ? 2 : 1)
                }
            }
            .padding(.top, 8)
            Spacer(minLength: 0)
        }
    }
}

private struct AgendaItem: View {
    var e: Entry
    var now: Date
    var first: Bool
    var theme: Theme
    var lines: Int = 1

    var body: some View {
        let running = e.startDate <= now && now < e.endDate
        let at: Text = running
            ? Text("now").bold().foregroundColor(theme.accent) + Text(" · until \(clock(e.endDate))")
            : first
                ? Text("\(clock(e.startDate)) · ") + Text(countdown(from: now, to: e.startDate)).bold().foregroundColor(theme.accent)
                : Text(clock(e.startDate))
        HStack(spacing: 0) {
            RoundedRectangle(cornerRadius: 1).fill(theme.project(e.color)).frame(width: 2.5)
            VStack(alignment: .leading, spacing: 0) {
                at.font(Fonts.sans(11)).foregroundColor(theme.muted).lineLimit(1).minimumScaleFactor(0.8)
                Text(e.title).font(Fonts.sans(12.5, .medium)).lineLimit(lines)
            }
            .padding(.leading, 8)
        }
        .fixedSize(horizontal: false, vertical: true)
    }
}

/// Task rows on a sheet.
private struct Sheet: View {
    var rows: [Row]
    var theme: Theme
    var height: CGFloat
    var project: Bool
    var projectWidth: CGFloat = 76

    var body: some View {
        VStack(spacing: 0) {
            ForEach(Array(rows.enumerated()), id: \.element.id) { i, r in
                if i > 0 { theme.line2.frame(height: 1) }
                TaskRow(r: r, theme: theme, project: project, projectWidth: projectWidth)
                    .frame(height: height - (i > 0 ? 1 : 0))
            }
        }
        .background(theme.surface)
        .clipShape(RoundedRectangle(cornerRadius: 9))
        .overlay(RoundedRectangle(cornerRadius: 9).strokeBorder(theme.line, lineWidth: 1))
    }
}

private struct TaskRow: View {
    var r: Row
    var theme: Theme
    var project: Bool
    var projectWidth: CGFloat

    var body: some View {
        let done = !r.status.isOpen
        HStack(spacing: 8) {
            icon
                .padding(.leading, -5)
                .padding(.trailing, -2)
            Open(url: Links.task(r.ref)) {
                HStack(spacing: 8) {
                    Text(r.title)
                        .font(Fonts.sans(13))
                        .strikethrough(done, color: theme.faint)
                        .foregroundStyle(done ? theme.muted : theme.fg)
                        .lineLimit(1)
                        .frame(maxWidth: .infinity, alignment: .leading)
                    labels
                }
                .frame(maxHeight: .infinity)
                .contentShape(Rectangle())
            }
            .accessibilityLabel("\(r.title), \(r.status.name)\(r.label.map { ", \($0)" } ?? ""). Opens it in Atrium.")
        }
        .padding(.leading, 12)
        .padding(.trailing, 10)
        .frame(maxHeight: .infinity)
        .overlay(alignment: .leading) {
            Rectangle().fill(theme.project(r.color)).frame(width: 3)
        }
        .opacity(done ? 0.58 : 1)
    }

    private var glyph: some View {
        StatusIcon(size: r.size, status: r.status, parent: r.parent, progress: r.progress, theme: theme)
            .frame(width: 28, height: 28)
            .contentShape(Rectangle())
    }

    @ViewBuilder private var icon: some View {
        if r.steps {
            Button(intent: StepTaskIntent(task: r.ref)) { glyph }
                .buttonStyle(.plain)
                .accessibilityLabel(stepLabel)
        } else {
            Open(url: Links.task(r.ref)) { glyph }
                .accessibilityLabel("\(r.title), \(r.status.name). Opens it in Atrium.")
        }
    }

    private var stepLabel: String {
        if r.done_here, let w = r.was { return "\(r.title), done. Back to \(w.name.lowercased())." }
        return "\(r.title), \(r.status.name). Mark \(r.status == .in_progress ? "done" : "in progress")."
    }

    @ViewBuilder private var labels: some View {
        if let label = r.label, !r.done_here {
            let over = r.group == "overdue"
            Text(label)
                .font(Fonts.sans(11, .semibold))
                .foregroundStyle(over ? theme.bad : theme.accent)
                .padding(.horizontal, 5)
                .background(RoundedRectangle(cornerRadius: 4).fill(over ? theme.badSoft : theme.sel))
                .overlay {
                    if theme.mono && over {
                        RoundedRectangle(cornerRadius: 4).strokeBorder(theme.fg, lineWidth: 1)
                    }
                }
                .fixedSize()
        }
        if r.parent, let p = r.progress {
            Text("\(p.done)/\(p.total)")
                .font(Fonts.sans(11, .semibold).monospacedDigit())
                .foregroundStyle(theme.muted)
                .fixedSize()
                .accessibilityLabel("\(p.done) of \(p.total) subtasks done")
        }
        if project {
            Text(r.project.uppercased())
                .font(Fonts.sans(11, .semibold))
                .tracking(0.66)
                .foregroundStyle(theme.faint)
                .lineLimit(1)
                .frame(maxWidth: projectWidth, alignment: .trailing)
                .fixedSize(horizontal: false, vertical: true)
        }
    }
}

/// Nothing overdue, due, in progress or urgent.
private struct Calm: View {
    var theme: Theme
    var border: Bool

    var body: some View {
        VStack(alignment: .leading, spacing: 5) {
            Text("Nothing pressing").font(Fonts.serif(19))
            Text("Nothing overdue, due or in progress, and nothing urgent waiting.")
                .font(Fonts.sans(12.5))
                .foregroundStyle(theme.muted)
                .fixedSize(horizontal: false, vertical: true)
        }
        .padding(.leading, border ? 14 : 0)
        .padding(.trailing, 4)
        .frame(maxWidth: .infinity, maxHeight: border ? .infinity : nil, alignment: .leading)
        .overlay(alignment: .leading) {
            if border { theme.line.frame(width: 1) }
        }
    }
}

private struct Unpaired: View {
    var theme: Theme

    var body: some View {
        HStack(spacing: 14) {
            Logo().frame(width: 34, height: 34)
            VStack(alignment: .leading, spacing: 3) {
                Text("Open Atrium to connect").font(Fonts.serif(17))
                Text("Pair this device with your hub and your day shows up here.")
                    .font(Fonts.sans(12))
                    .foregroundStyle(theme.muted)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
        .frame(maxHeight: .infinity)
    }
}

/// The Atrium logo (apps/edge/app/icons/icon.svg).
struct Logo: View {
    var body: some View {
        Canvas { ctx, box in
            let k = box.width / 1024
            ctx.scaleBy(x: k, y: k)
            ctx.fill(Path(roundedRect: CGRect(x: 0, y: 0, width: 1024, height: 1024), cornerRadius: 228), with: .color(Color(hex: 0x124F4E)))
            let polys: [([CGPoint], UInt32)] = [
                ([.init(x: 272, y: 182), .init(x: 752, y: 182), .init(x: 636.8, y: 354.4), .init(x: 387.2, y: 354.4)], 0x053A3C),
                ([.init(x: 272, y: 182), .init(x: 387.2, y: 354.4), .init(x: 335.2, y: 697.6), .init(x: 172, y: 842)], 0x1D6865),
                ([.init(x: 752, y: 182), .init(x: 852, y: 842), .init(x: 688.8, y: 697.6), .init(x: 636.8, y: 354.4)], 0x1D6865),
                ([.init(x: 172, y: 842), .init(x: 335.2, y: 697.6), .init(x: 688.8, y: 697.6), .init(x: 852, y: 842)], 0x08413F),
                ([.init(x: 387.2, y: 354.4), .init(x: 636.8, y: 354.4), .init(x: 688.8, y: 697.6), .init(x: 335.2, y: 697.6)], 0xF4E8D6),
            ]
            for (pts, c) in polys {
                var p = Path()
                p.addLines(pts)
                p.closeSubpath()
                ctx.fill(p, with: .color(Color(hex: c)))
            }
        }
        .accessibilityHidden(true)
    }
}

/// Opens `url` in the app when tapped. The preview renderer (built with
/// PREVIEW) draws the content alone: ImageRenderer cannot draw a Link.
private struct Open<Label: View>: View {
    var url: URL
    @ViewBuilder var label: Label

    var body: some View {
        #if PREVIEW
        label
        #else
        Link(destination: url) { label }
        #endif
    }
}
