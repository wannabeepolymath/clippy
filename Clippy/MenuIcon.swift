import Defaults
import SwiftUI

enum MenuIcon: String, CaseIterable, Identifiable, Defaults.Serializable {
  case clippy
  case clipboard
  case scissors
  case paperclip

  var id: Self { self }

  var image: NSImage {
    switch self {
    case .clippy:
      return NSImage(named: .clippyStatusBar)!
    case .clipboard:
      return NSImage(named: .clipboard)!
    case .scissors:
      return NSImage(named: .scissors)!
    case .paperclip:
      return NSImage(named: .paperclip)!
    }
  }
}

// Shared by accepted clipboard changes and clicks on the Folio status item.
// Nonisolated because AppKit may call an image's drawing handler off the main thread.
nonisolated extension MenuIcon {
  nonisolated private struct Leaf {
    let path: Path
    let pivot: CGPoint
    var restAngle: CGFloat = 0
    let turn: CGFloat // Degrees added when the folio is closed.
    let slide: CGFloat // Points moved horizontally when the folio is closed.
    let delay: CGFloat // Share of the playback this leaf lags behind.
  }

  static let riffleFrameInterval = Duration.milliseconds(18)

  // Poses strictly between two rests; playback itself ends on the catalog image.
  static let riffleFrames: [NSImage] = (1...18).map { step in
    let progress = CGFloat(step) / 19
    let frame = NSImage(size: NSSize(width: 16, height: 16), flipped: true) { _ in
      guard let context = NSGraphicsContext.current?.cgContext else { return false }
      drawFolio(at: progress, in: context)
      return true
    }
    frame.isTemplate = true
    return frame
  }

  // Cancelling the returned task leaves the button's image alone, so the canceller decides what to show.
  @MainActor
  func riffle(
    on button: NSButton,
    reduceMotion: Bool = NSWorkspace.shared.accessibilityDisplayShouldReduceMotion,
    pause: @escaping @MainActor (ContinuousClock.Instant) async -> Void = {
      try? await Task.sleep(until: $0, tolerance: .zero)
    }
  ) -> Task<Void, Never>? {
    guard self == .clippy, !reduceMotion else {
      // Restore a cancelled frame without redrawing a static icon on every copy.
      if button.image !== image { button.image = image }
      return nil
    }

    return Task {
      guard !Task.isCancelled else { return }
      var deadline = ContinuousClock.now
      for frame in Self.riffleFrames + [image] {
        guard !Task.isCancelled else { return }
        button.image = frame
        // Absorbs late wakeups, yet resumes at normal pace after a stall instead of rushing through frames.
        deadline = max(deadline + Self.riffleFrameInterval, .now)
        await pause(deadline)
      }
    }
  }

  // 0 is the resting fan, 1 the closed stack; dips just below 0 to settle.
  private static func closeness(at progress: CGFloat) -> CGFloat {
    let keys: [(time: CGFloat, value: CGFloat)] = [(0, 0), (0.38, 1), (0.74, -0.03), (0.9, 0)]
    guard progress > 0, let next = keys.firstIndex(where: { $0.time > progress }) else { return 0 }
    let (from, target) = (keys[next - 1], keys[next])
    let fraction = (progress - from.time) / (target.time - from.time)
    return from.value + (target.value - from.value) * (1 - cos(fraction * .pi)) / 2
  }

  private static func drawFolio(at progress: CGFloat, in context: CGContext) {
    // Back to front, each leaf first erases a thin margin around itself so overlaps never merge into a blob.
    // The layer keeps that erasing away from whatever is behind the icon.
    context.beginTransparencyLayer(auxiliaryInfo: nil)
    context.setLineWidth(1.2)
    for leaf in leaves {
      let amount = closeness(at: progress - leaf.delay)
      let transform = CGAffineTransform(translationX: leaf.pivot.x + leaf.slide * amount, y: leaf.pivot.y)
        .rotated(by: (leaf.restAngle + leaf.turn * amount) * .pi / 180)
        .translatedBy(x: -leaf.pivot.x, y: -leaf.pivot.y)
      let path = leaf.path.applying(transform).cgPath
      context.setBlendMode(.clear)
      context.addPath(path)
      context.drawPath(using: .fillStroke)
      context.setBlendMode(.normal)
      context.addPath(path)
      context.fillPath()
    }
    context.endTransparencyLayer()
  }

  // Same outlines as the catalog glyph, in its 16pt top-left coordinates.
  private static let leaves: [Leaf] = [
    Leaf(
      path: Path("2.05 4.23 m 0.91 5.12 l -0.26 6.04 0.52 7.3 q 2.66 10.86 l h")!,
      pivot: CGPoint(x: 2.66, y: 10.86), turn: 8, slide: 4.4, delay: 0.06
    ),
    Leaf(
      path: Path("3.81 10.12 m 3.35 3.95 l 3.21 2.3 4.58 2.02 q 6.55 1.61 l h")!,
      pivot: CGPoint(x: 3.81, y: 10.12), turn: 4, slide: 1.0, delay: 0.05
    ),
    Leaf(
      path: Path("""
        7 1.5 m 10.7 1.5 l 10.7 4.37 l 10.7 5.65 11.95 5.65 q 14.16 5.65 l 14.16 12.98 l
        14.16 14.55 12.66 14.55 q 7 14.55 l 5.5 14.55 5.5 13.05 q 5.5 3 l 5.5 1.5 7 1.5 q h
        11.74 1.83 m 14 4.59 l 11.74 4.59 l h
        """)!,
      pivot: CGPoint(x: 9.8, y: 8), restAngle: 17, turn: -22, slide: -1.5, delay: 0
    )
  ]
}
