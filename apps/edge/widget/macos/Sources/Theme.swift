// The Atrium look for the widget: the colours of apps/edge/ui/tokens.css,
// light and dark, and a monochrome set for WidgetKit's vibrant and accented
// rendering (the desktop's dimmed widgets), where only lightness carries
// and nothing may depend on colour alone.

import SwiftUI
import WidgetKit

extension Color {
    init(hex: UInt32, alpha: Double = 1) {
        self.init(
            .sRGB,
            red: Double((hex >> 16) & 0xFF) / 255,
            green: Double((hex >> 8) & 0xFF) / 255,
            blue: Double(hex & 0xFF) / 255,
            opacity: alpha
        )
    }
}

struct Theme {
    var bg: Color
    var surface: Color
    var fg: Color
    var muted: Color
    var faint: Color
    var line: Color
    var line2: Color
    var accent: Color
    var sel: Color
    var bad: Color
    var badSoft: Color
    var chip: Color
    var projects: [Color]
    var calendar: Color
    /// Drawn without colour: labels get outlines instead of fills.
    var mono: Bool

    /// A project's colour slot (1–8); none is the calendar's colour.
    func project(_ slot: Int?) -> Color {
        guard let s = slot, (1...projects.count).contains(s) else { return calendar }
        return projects[s - 1]
    }

    static let light = Theme(
        bg: Color(hex: 0xF4F0E8), surface: Color(hex: 0xFFFDF8), fg: Color(hex: 0x25221D),
        muted: Color(hex: 0x594F44), faint: Color(hex: 0x6E6558), line: Color(hex: 0xDCD3C3),
        line2: Color(hex: 0xE9E2D5), accent: Color(hex: 0x2C6652), sel: Color(hex: 0x2C6652, alpha: 0.11),
        bad: Color(hex: 0xB3452C), badSoft: Color(hex: 0xB3452C, alpha: 0.13), chip: Color(hex: 0x25221D, alpha: 0.06),
        projects: [0x3F6F8F, 0xB3791F, 0x2C6652, 0x8A4F6D, 0xB3542F, 0x6B7A2A, 0x4B5A9E, 0x8C7F6A].map { Color(hex: $0) },
        calendar: Color(hex: 0x8C7F6A), mono: false
    )

    static let dark = Theme(
        bg: Color(hex: 0x181715), surface: Color(hex: 0x211F1B), fg: Color(hex: 0xECE6DA),
        muted: Color(hex: 0xA59C8C), faint: Color(hex: 0x978E7D), line: Color(hex: 0x37322B),
        line2: Color(hex: 0x2B2823), accent: Color(hex: 0x7FBFA5), sel: Color(hex: 0x7FBFA5, alpha: 0.15),
        bad: Color(hex: 0xE58D73), badSoft: Color(hex: 0xE58D73, alpha: 0.13), chip: Color(hex: 0xECE6DA, alpha: 0.07),
        projects: [0x7FA9C9, 0xD9A650, 0x7FBFA5, 0xC58AAA, 0xE08A66, 0xA9B866, 0x929EE2, 0xA59C8C].map { Color(hex: $0) },
        calendar: Color(hex: 0xA59C8C), mono: false
    )

    /// Vibrant (the dimmed desktop) and accented rendering: shades of the
    /// system's one colour.
    static let monochrome = Theme(
        bg: .clear, surface: Color.primary.opacity(0.07), fg: .primary,
        muted: Color.primary.opacity(0.72), faint: Color.primary.opacity(0.5), line: Color.primary.opacity(0.16),
        line2: Color.primary.opacity(0.1), accent: .primary, sel: .clear,
        bad: .primary, badSoft: .clear, chip: Color.primary.opacity(0.1),
        projects: Array(repeating: Color.primary.opacity(0.45), count: 8),
        calendar: Color.primary.opacity(0.45), mono: true
    )

    static func current(_ scheme: ColorScheme, _ mode: WidgetRenderingMode) -> Theme {
        if mode != .fullColor { return .monochrome }
        return scheme == .dark ? .dark : .light
    }
}

enum Fonts {
    static func serif(_ size: CGFloat) -> Font { .system(size: size, weight: .semibold, design: .serif) }
    static func sans(_ size: CGFloat, _ weight: Font.Weight = .regular) -> Font { .system(size: size, weight: weight) }
}
