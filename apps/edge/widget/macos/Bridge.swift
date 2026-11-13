// libAtriumWidget.dylib: the two things the Atrium app (Rust) needs from
// Apple's Swift-only APIs for the Today widget (ADR 0027). The app loads it
// from Contents/Frameworks at run time (apps/edge/app/src/widget.rs).
// WidgetKit takes a reload only from the containing app's own process, so
// this cannot be a separate helper tool.

import Foundation
import WidgetKit
import notify

/// Asks WidgetKit to read the Today widget's timeline again.
@_cdecl("atrium_widget_reload")
public func atriumWidgetReload() {
    WidgetCenter.shared.reloadTimelines(ofKind: "today")
}

/// Calls `f` on a background queue whenever the widget has written a tap
/// (the Darwin notification `dev.atrium.edge.widget.action`).
@_cdecl("atrium_widget_observe")
public func atriumWidgetObserve(_ f: @convention(c) () -> Void) {
    var token: Int32 = 0
    notify_register_dispatch("dev.atrium.edge.widget.action", &token, DispatchQueue.global(qos: .utility)) { _ in
        f()
    }
}
