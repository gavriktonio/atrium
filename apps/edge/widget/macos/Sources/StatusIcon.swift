// A task's status icon, drawn as apps/edge/ui/app/sizes.js draws it (ADR
// 0022): the shape is the task's size (a bolt for Quick, a block for
// Session, a mountain for Feature, a dashed circle without one), it fills
// from the bottom as the task gets done (half when in progress; a parent
// by its subtasks), a tick when done, a dash when blocked, and a parent's
// open subtasks counted at its corner. Same 18×18 geometry.

import SwiftUI

struct StatusIcon: View {
    var size: TaskSize?
    var status: TaskStatus
    var parent: Bool
    var progress: Progress?
    var theme: Theme
    var side: CGFloat = 19

    private static func shape(_ size: TaskSize?) -> Path {
        var p = Path()
        switch size {
        case .quick:
            p.move(to: CGPoint(x: 10.6, y: 1.2))
            p.addLine(to: CGPoint(x: 3.2, y: 10.1))
            p.addLine(to: CGPoint(x: 8.3, y: 10.1))
            p.addLine(to: CGPoint(x: 7.2, y: 16.8))
            p.addLine(to: CGPoint(x: 14.8, y: 7.4))
            p.addLine(to: CGPoint(x: 9.5, y: 7.4))
            p.closeSubpath()
        case .session:
            p.addRoundedRect(in: CGRect(x: 2.4, y: 2.4, width: 13.2, height: 13.2), cornerSize: CGSize(width: 3.2, height: 3.2))
        case .feature:
            p.move(to: CGPoint(x: 1.2, y: 16))
            p.addLine(to: CGPoint(x: 6.4, y: 6.6))
            p.addLine(to: CGPoint(x: 8.9, y: 10.5))
            p.addLine(to: CGPoint(x: 11.8, y: 4.9))
            p.addLine(to: CGPoint(x: 16.8, y: 16))
            p.closeSubpath()
        case nil:
            p.addEllipse(in: CGRect(x: 2.6, y: 2.6, width: 12.8, height: 12.8))
        }
        return p
    }

    /// How high each shape reaches, so the fill level matches what you see.
    private static func span(_ size: TaskSize?) -> (CGFloat, CGFloat) {
        switch size {
        case .quick: (1.2, 16.8)
        case .session: (2.4, 15.6)
        case .feature: (4.9, 16)
        case nil: (2.6, 15.4)
        }
    }

    var level: CGFloat {
        if !status.isOpen { return 1 }
        if parent {
            guard let p = progress, p.total > 0 else { return 0 }
            return CGFloat(p.done) / CGFloat(p.total)
        }
        return status == .in_progress ? 0.5 : 0
    }

    var body: some View {
        let open = status.isOpen
        let p = level
        let blocked = status == .blocked && open
        let fill = status == .cancelled ? theme.faint : theme.accent
        let stroke = blocked ? theme.bad : (p > 0 ? fill : theme.faint)
        let left = parent && open ? max(0, (progress?.total ?? 0) - (progress?.done ?? 0)) : 0
        let tick = !open && status != .cancelled && (size == nil || size == .session)
        let shape = Self.shape(size)
        let (y0, y1) = Self.span(size)
        Canvas { ctx, box in
            let k = box.width / 22
            ctx.scaleBy(x: k, y: k)
            // Inside the shape: the surface, then the fill up to its level.
            ctx.fill(shape, with: .color(theme.mono ? .clear : theme.surface))
            var filled = ctx
            filled.clip(to: Path(CGRect(x: -4, y: y0 + (y1 - y0) * (1 - p), width: 26, height: 26)))
            filled.fill(shape, with: .color(fill))
            let style = size == nil
                ? StrokeStyle(lineWidth: 1.5, lineJoin: .round, dash: [2.2, 2])
                : StrokeStyle(lineWidth: 1.5, lineJoin: .round)
            ctx.stroke(shape, with: .color(stroke), style: style)
            if tick {
                // Cut out of the fill, so it reads without colour too.
                var t = Path()
                t.move(to: CGPoint(x: 6, y: 9.4))
                t.addLine(to: CGPoint(x: 8.1, y: 11.5))
                t.addLine(to: CGPoint(x: 12.2, y: 7))
                var cut = ctx
                cut.blendMode = .destinationOut
                cut.stroke(t, with: .color(.black), style: StrokeStyle(lineWidth: 1.8, lineCap: .round, lineJoin: .round))
            }
            if blocked {
                var d = Path()
                d.move(to: CGPoint(x: 6, y: 9))
                d.addLine(to: CGPoint(x: 12, y: 9))
                ctx.stroke(d, with: .color(theme.bad), style: StrokeStyle(lineWidth: 1.8, lineCap: .round))
            }
            if left > 0 {
                var halo = ctx
                halo.blendMode = .destinationOut
                halo.fill(Path(ellipseIn: CGRect(x: 13.3, y: 12.6, width: 8.6, height: 8.6)), with: .color(.black))
                ctx.draw(
                    Text("\(left)").font(.system(size: 8, weight: .bold)).foregroundColor(theme.fg),
                    at: CGPoint(x: 17.6, y: 16.9)
                )
            }
        }
        .compositingGroup()
        // Room for the count past the corner, as the SVG's overflow.
        .frame(width: side * 22 / 18, height: side * 22 / 18)
        .frame(width: side, height: side, alignment: .topLeading)
    }
}
