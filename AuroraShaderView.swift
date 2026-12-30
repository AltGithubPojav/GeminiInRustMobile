import SwiftUI

/// Iridescent halo. A paused TimelineView schedules no frames.
struct AuroraShaderView: View {
    let animating: Bool
    var cornerRadius: CGFloat = 26
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    private static let bleed: CGFloat = 12
    private static let colors: [Color] = [
        Color(red: 0.31, green: 0.56, blue: 1.00),
        Color(red: 0.55, green: 0.45, blue: 0.95),
        Color(red: 0.86, green: 0.43, blue: 0.70),
        Color(red: 0.95, green: 0.70, blue: 0.40),
        Color(red: 0.30, green: 0.78, blue: 0.70),
        Color(red: 0.31, green: 0.56, blue: 1.00)
    ]

    var body: some View {
        TimelineView(.animation(minimumInterval: 1.0 / 30, paused: !animating || reduceMotion)) { timeline in
            let turn = timeline.date.timeIntervalSinceReferenceDate.truncatingRemainder(dividingBy: 8) / 8
            Canvas { context, size in
                let rect = CGRect(origin: .zero, size: size).insetBy(dx: Self.bleed, dy: Self.bleed)
                let path = Path(roundedRect: rect, cornerRadius: cornerRadius, style: .continuous)
                let shading = GraphicsContext.Shading.conicGradient(
                    Gradient(colors: Self.colors),
                    center: CGPoint(x: rect.midX, y: rect.midY),
                    angle: .degrees(turn * 360))
                var glow = context
                glow.addFilter(.blur(radius: 6))
                glow.stroke(path, with: shading, lineWidth: 6)
                context.stroke(path, with: shading, lineWidth: 1.5)
            }
        }
        .padding(-Self.bleed)
        .allowsHitTesting(false)
    }
}
