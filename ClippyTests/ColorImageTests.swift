import AppKit
import Testing
@testable import Clippy

@MainActor
struct ColorImageTests {
  @Test("Color image from hex", arguments: ["fff", "#ff8942"])
  func colorImageFromHex(hex: String) {
    #expect(ColorImage.from(hex) != nil)
  }

  @Test("Color image from non-hex string")
  func colorImageFromNonHexString() {
    #expect(ColorImage.from("foo") == nil)
  }
}

@MainActor
struct MenuIconRiffleTests {
  private let button = NSButton()

  @Test("Folio riffle shows every frame once and ends on the catalog image")
  func playsThrough() async {
    var shown: [NSImage?] = []
    await MenuIcon.clippy.riffle(on: button, reduceMotion: false) { _ in shown.append(button.image) }?.value

    #expect(shown == MenuIcon.riffleFrames + [MenuIcon.clippy.image])
    #expect(button.image?.name() == .clippyStatusBar)
  }

  @Test("Frames match the status bar image size and keep native tinting")
  func framesAreMenuBarTemplates() {
    #expect(MenuIcon.riffleFrames.allSatisfy { $0.isTemplate && $0.size == MenuIcon.clippy.image.size })
    let duration = MenuIcon.riffleFrameInterval * MenuIcon.riffleFrames.count
    #expect(duration >= .milliseconds(300) && duration <= .milliseconds(350))
  }

  @Test("The back sheets tuck fully behind the front page before fanning out")
  func closesAndReopens() throws {
    let frames = MenuIcon.riffleFrames
    for index in [0, 5, 6, 7, 8, frames.count - 1] {
      let data = try #require(frames[index].tiffRepresentation)
      let bitmap = try #require(NSBitmapImageRep(data: data))
      let scale = bitmap.pixelsWide / 16
      // Only the back sheets extend into the leftmost three points.
      let backVisible = (0..<(3 * scale)).contains { column in
        (0..<bitmap.pixelsHigh).contains { row in
          (bitmap.colorAt(x: column, y: row)?.alphaComponent ?? 0) > 0.1
        }
      }
      #expect(backVisible == (index == 0 || index == frames.count - 1))
      #expect((bitmap.colorAt(x: 8 * scale, y: 8 * scale)?.alphaComponent ?? 0) > 0.9)
    }
  }

  @Test("Reduce Motion replaces a leftover frame with the still icon")
  func reduceMotion() {
    button.image = MenuIcon.riffleFrames[4]
    #expect(MenuIcon.clippy.riffle(on: button, reduceMotion: true) == nil)
    #expect(button.image?.name() == .clippyStatusBar)
  }

  @Test("Other icons stay still", arguments: [MenuIcon.clipboard, .scissors, .paperclip])
  func otherIcons(icon: MenuIcon) {
    #expect(icon.riffle(on: button, reduceMotion: false) == nil)
    #expect(button.image?.name() == icon.image.name())
  }

  @Test("Choosing another icon before, during or at the end of a riffle sticks", arguments: [0, 3, 18])
  func cancelledByNewIcon(afterFrames: Int) async {
    var task: Task<Void, Never>?
    var pauses = 0
    func chooseAnotherIcon() {
      task?.cancel()
      button.image = MenuIcon.paperclip.image
    }
    task = MenuIcon.clippy.riffle(on: button, reduceMotion: false) { _ in
      pauses += 1
      if pauses == afterFrames { chooseAnotherIcon() }
    }
    if afterFrames == 0 { chooseAnotherIcon() }
    await task?.value

    #expect(pauses == afterFrames)
    #expect(button.image?.name() == .paperclip)
  }

  @Test("Clicking again mid-riffle restarts from the first frame")
  func restartedByClick() async {
    var first: Task<Void, Never>?
    var second: Task<Void, Never>?
    var firstPauses = 0
    var shown: [NSImage?] = []
    first = MenuIcon.clippy.riffle(on: button, reduceMotion: false) { _ in
      firstPauses += 1
      guard firstPauses == 3 else { return }
      first?.cancel()
      second = MenuIcon.clippy.riffle(on: button, reduceMotion: false) { _ in shown.append(button.image) }
    }
    await first?.value
    await second?.value

    #expect(firstPauses == 3)
    #expect(shown == MenuIcon.riffleFrames + [MenuIcon.clippy.image])
    #expect(button.image?.name() == .clippyStatusBar)
  }
}
