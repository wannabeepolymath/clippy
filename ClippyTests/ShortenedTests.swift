import Testing
@testable import Clippy

@MainActor
struct ShortenedTests {
  @Test("Short lines keep the whole text, including a partial final block")
  func shortParagraphs() {
    let input = String(repeating: "log\n", count: 6_000) + "tail"
    let preview = SizedString(input, maxParagraphBytes: 10_000)
    #expect(preview.string == input)
    #expect(preview.byteCount == input.utf8.count)
    #expect(!preview.isTruncated)
  }

  @Test("An oversized paragraph after short lines stops at a Unicode scalar boundary")
  func oversizedParagraph() {
    let prefix = String(repeating: "log\n", count: 5_000) + String(repeating: "a", count: 9_999)
    let preview = SizedString(prefix + "🌍\nmore", maxParagraphBytes: 10_000)
    #expect(preview.string == prefix)
    #expect(preview.byteCount == prefix.utf8.count)
    #expect(preview.isTruncated)
  }

  @Test("Line breaks at the byte limit reset the paragraph",
        arguments: ["\n", "\r", "\r\n", "\u{B}", "\u{C}", "\u{85}", "\u{2028}", "\u{2029}"])
  func paragraphSeparators(separator: String) {
    let input = "abc" + separator + "字"
    #expect(!SizedString(input, maxParagraphBytes: 3).isTruncated)
    #expect(SizedString(input + "x", maxParagraphBytes: 3).string == input)
  }

  @Test("Zero and one byte limits still allow line breaks")
  func smallLimits() {
    #expect(SizedString("\nabc", maxParagraphBytes: 0).string == "\n")
    #expect(SizedString("a\nbc", maxParagraphBytes: 1).string == "a\nb")
  }

  @Test("Shortened returns at most max length")
  func shortenedReturnsAtMostMaxLength() {
    #expect("abcdef".shortened(to: 3) == "abc")
  }

  @Test("Shortened is a no-op within the limit", arguments: ["abc", ""])
  func shortenedNoOpWhenWithinLimit(input: String) {
    #expect(input.shortened(to: 3) == input)
  }

  @Test("Shortened with a large cap is a no-op")
  func shortenedLargeCapIsNoOp() {
    #expect("abcdefghij".shortened(to: 1_000) == "abcdefghij")
  }

  @Test("Shortened result never exceeds max length", arguments: 0...8)
  func shortenedResultNeverExceedsMaxLength(length: Int) {
    let input = "abcdef"
    let result = input.shortened(to: length)
    #expect(result.count <= length)
    #expect(result.count == min(length, input.count))
  }
}
