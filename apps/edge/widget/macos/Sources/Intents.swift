// The widget's buttons (App Intents, macOS 14+). They run in the widget
// extension, write a file the app or the widget reads, and WidgetKit then
// reloads the widget. Their metadata is in
// Resources/Metadata.appintents/extract.actionsdata (written by hand: these
// tools have no Xcode to extract it); keep the two in step.

import AppIntents
import Foundation
import WidgetKit

/// The status icon: steps the task forward, or takes back a task just
/// finished from the widget. The app makes the change (a queued write).
struct StepTaskIntent: AppIntent {
    static var title: LocalizedStringResource = "Step a task"
    static var isDiscoverable: Bool = false

    @Parameter(title: "Task")
    var task: String

    init() {}

    init(task: String) {
        self.task = task
    }

    func perform() async throws -> some IntentResult {
        Files.tap(task)
        return .result()
    }
}

/// The project-filter chip: Everything → each account and group → back.
struct CycleFilterIntent: AppIntent {
    static var title: LocalizedStringResource = "Next project filter"
    static var isDiscoverable: Bool = false

    init() {}

    func perform() async throws -> some IntentResult {
        let snapshot = Files.snapshot()
        var state = Files.state(snapshot)
        let ids = snapshot?.filters.map(\.id) ?? ["all"]
        let i = ids.firstIndex(of: state.filter) ?? -1
        state.filter = ids.isEmpty ? "all" : ids[(i + 1) % ids.count]
        Files.save(state)
        return .result()
    }
}

/// The Mine / Everyone chip (from Others, chosen in the app, to Everyone).
struct ToggleScopeIntent: AppIntent {
    static var title: LocalizedStringResource = "Mine or everyone"
    static var isDiscoverable: Bool = false

    init() {}

    func perform() async throws -> some IntentResult {
        var state = Files.state()
        state.scope = state.scope == .everyone ? .mine : .everyone
        Files.save(state)
        return .result()
    }
}
