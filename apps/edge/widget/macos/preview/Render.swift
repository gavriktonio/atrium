// Renders the Today widget to PNG files without WidgetKit, for checking its
// look: light, dark and the dimmed (vibrant) rendering, at each size.
// Built by `build.sh preview`; reads a snapshot (the app's today.json, or
// invented data when none is given):
//
//   apps/edge/widget/macos/build.sh preview [today.json] [out-dir]

import SwiftUI
import WidgetKit

@main
struct Render {
    @MainActor
    static func main() {
        let args = CommandLine.arguments
        let out = URL(fileURLWithPath: args.count > 2 ? args[2] : FileManager.default.currentDirectoryPath)
        var loaded = Sample.loaded
        if args.count > 1, args[1] != "-" {
            guard let l = Files.load(from: URL(fileURLWithPath: args[1])) else {
                print("cannot read \(args[1])")
                exit(1)
            }
            loaded = l
        }
        // Each layout: as is, with the filter and scope switched, without
        // calendar entries, nothing pressing, stale and not paired.
        var variants: [(String, Loaded?)] = [("today", loaded)]
        var nocal = loaded
        nocal.snapshot.calendar = false
        variants.append(("nocal", nocal))
        var clear = loaded
        clear.board.rows = []
        clear.board.total = 0
        variants.append(("clear", clear))
        var stale = loaded
        stale.snapshot.offline = true
        variants.append(("stale", stale))
        if let f = loaded.snapshot.filters.dropFirst().first {
            let other = Files.resolve(loaded.snapshot, state: WidgetState(filter: f.id, scope: .everyone), taps: [])
            variants.append(("filtered", other))
        }
        if let r = loaded.board.rows.first(where: { $0.steps }) {
            variants.append(("tapped", Files.resolve(loaded.snapshot, state: loaded.state, taps: [r.ref, r.ref])))
        }
        variants.append(("unpaired", nil))
        let families: [(WidgetFamily, String, CGFloat, CGFloat)] = [
            (.systemMedium, "medium", 344, 160), (.systemLarge, "large", 344, 344),
            (.systemExtraLarge, "xl", 715, 344),
        ]
        let looks: [(ColorScheme, WidgetRenderingMode, String)] = [
            (.light, .fullColor, "light"), (.dark, .fullColor, "dark"), (.dark, .vibrant, "dimmed"),
        ]
        for (name, l) in variants {
            for (family, size, width, height) in families {
                for (scheme, mode, tag) in looks {
                    render(TodayView(loaded: l, now: Date(), family: family), scheme, mode, width, height,
                           to: out.appendingPathComponent("widget-\(size)-\(name)-\(tag).png"))
                }
            }
        }
    }

    @MainActor
    static func render(_ widget: TodayView, _ scheme: ColorScheme, _ mode: WidgetRenderingMode,
                       _ width: CGFloat, _ height: CGFloat, to file: URL) {
        let view = widget
            .background(Theme.current(scheme, .fullColor).bg)
            .frame(width: width, height: height)
            .clipShape(RoundedRectangle(cornerRadius: 22))
            .environment(\.colorScheme, scheme)
            .environment(\.widgetRenderingMode, mode)
        let r = ImageRenderer(content: view)
        r.scale = 2
        guard let img = r.nsImage, let tiff = img.tiffRepresentation,
              let rep = NSBitmapImageRep(data: tiff),
              let png = rep.representation(using: .png, properties: [:])
        else { return }
        try? png.write(to: file)
        print(file.path)
    }
}
