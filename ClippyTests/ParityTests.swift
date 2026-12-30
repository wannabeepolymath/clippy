import AppKit
import Defaults
import KeyboardShortcuts
import SwiftData
import Testing
import XCTest
@testable import Clippy

// Each file is one scenario. Row references are 1-based copy numbers, moves are
// zero-based final indices, and search ranges are half-open Unicode scalar offsets.
final class ParityTests: XCTestCase {
  private struct Fixture: Decodable {
    let config: Config
    let operations: [Step]
    let expected: Expected
    let difference: String?
  }

  private struct Config: Decodable {
    var size: Int?
    var sortBy: String?
    var showSpecialSymbols: Bool?
    var reservedKeys: [String]?
    var enabledKinds: [String]?
    var ignoredKinds: [String]?
    var ignoredApps: [String]?
    var ignoreAllAppsExceptListed: Bool?
    var ignoreRegexp: [String]?
    var ignoreEvents: Bool?
    var ignoreOnlyNextEvent: Bool?
  }

  private struct Representation: Decodable {
    let kind: String
    let value: String?
    let bytes: [UInt8]?
  }

  private struct Step: Decodable {
    var copy: [Representation]?
    var at: Int?
    var app: String?
    var pin: Int?
    var key: String?
    var unpin: Int?
    var move: [Int]?
    var delete: Int?
    var clear: Bool?
    var clearAll: Bool?
    var sort: String?
    var size: Int?
    var search: String?
    var mode: String?
  }

  private struct Expected: Decodable {
    var both: State?
    var mac: State?
    var core: State?
  }

  private struct State: Decodable {
    let pinned: [Row]
    let unpinned: [Row]
    let searches: [[Hit]]?
    let available: [String]?
  }

  private struct Row: Decodable, Equatable {
    let title: String
    let count: Int
    let first: Int
    let last: Int
    let kinds: [String]
    var key: String?
  }

  private struct Hit: Decodable, Equatable {
    let title: String
    let ranges: [[Int]]
  }

  private let types: [String: NSPasteboard.PasteboardType] = [
    "text": .string, "html": .html, "rtf": .rtf, "files": .fileURL, "png": .png, "tiff": .tiff
  ]

  private func type(_ name: String) -> NSPasteboard.PasteboardType {
    types[name] ?? NSPasteboard.PasteboardType(name)
  }

  @MainActor
  func testParity() async throws {
    guard AppDelegate.isRunningUnitTests, Clipboard.shared.pasteboard.name != .general,
          Storage.shared.container.configurations.allSatisfy(\.isStoredInMemoryOnly)
    else { return XCTFail("Parity requires an isolated XCTest host") }

    let root = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent()
    let files = try FileManager.default.contentsOfDirectory(
      at: root.appendingPathComponent("core/tests/fixtures/parity"), includingPropertiesForKeys: nil
    ).filter { $0.pathExtension == "json" }.sorted { $0.path < $1.path }
    XCTAssertFalse(files.isEmpty)
    let decoder = JSONDecoder()
    decoder.keyDecodingStrategy = .convertFromSnakeCase

    let suite = Defaults.Keys.testingSuiteName
    let defaults = UserDefaults.standard
    let saved = defaults.persistentDomain(forName: suite)
    let arguments = defaults.volatileDomain(forName: UserDefaults.argumentDomain)
    defer {
      History.shared.clearAll()
      defaults.setPersistentDomain(saved ?? [:], forName: suite)
      defaults.setVolatileDomain(arguments, forName: UserDefaults.argumentDomain)
    }
    for file in files {
      do {
        let fixture = try decoder.decode(Fixture.self, from: Data(contentsOf: file))
        defaults.removePersistentDomain(forName: suite)
        try configure(fixture.config, arguments: arguments)
        History.shared.clearAll()
        try await run(fixture, name: file.lastPathComponent)
      } catch {
        XCTFail("\(file.lastPathComponent) — \(error)")
      }
    }
  }

  @MainActor
  private func configure(_ config: Config, arguments: [String: Any]) throws {
    // KeyboardShortcuts reads standard defaults. Override only in this process,
    // without registering shortcuts or changing the user's bindings.
    var overrides = arguments
    for name in ["pin", "togglePreview", "delete"] { overrides["KeyboardShortcuts_" + name] = false }
    if let keys = config.reservedKeys {
      XCTAssertEqual(keys, ["p"])
      let shortcut = KeyboardShortcuts.Shortcut(.p, modifiers: [.option])
      overrides["KeyboardShortcuts_pin"] = String(decoding: try JSONEncoder().encode(shortcut), as: UTF8.self)
    }
    UserDefaults.standard.setVolatileDomain(overrides, forName: UserDefaults.argumentDomain)
    Defaults[.size] = config.size ?? 200
    Defaults[.sortBy] = try order(config.sortBy ?? "last_copied_at")
    Defaults[.showSpecialSymbols] = config.showSpecialSymbols ?? true
    if let enabled = config.enabledKinds { Defaults[.enabledPasteboardTypes] = Set(enabled.map(type)) }
    if let ignored = config.ignoredKinds {
      Defaults[.ignoredPasteboardTypes].formUnion(ignored.map { type($0).rawValue })
    }
    Defaults[.ignoreAllAppsExceptListed] = config.ignoreAllAppsExceptListed ?? false
    Defaults[.ignoreRegexp] = config.ignoreRegexp ?? []
    Defaults[.ignoreEvents] = config.ignoreEvents ?? false
    Defaults[.ignoreOnlyNextEvent] = config.ignoreOnlyNextEvent ?? false
  }

  @MainActor
  private func order(_ name: String) throws -> Sorter.By {
    try XCTUnwrap(["last_copied_at": Sorter.By.lastCopiedAt, "first_copied_at": .firstCopiedAt,
                   "number_of_copies": .numberOfCopies][name])
  }

  @MainActor
  private func run(_ fixture: Fixture, name: String) async throws {
    let history = History.shared
    let expected = try XCTUnwrap(fixture.expected.both ?? fixture.expected.mac)
    var copies = [HistoryItemDecorator?]()
    var searches = [[Hit]]()
    var automaticKey: String?
    for step in fixture.operations {
      if let representations = step.copy {
        let incoming = try capture(representations, app: step.app, listed: fixture.config.ignoredApps ?? [])
        let date = Date(timeIntervalSince1970: TimeInterval(try XCTUnwrap(step.at)) / 1000)
        incoming?.firstCopiedAt = date
        incoming?.lastCopiedAt = date
        incoming?.application = step.app
        copies.append(incoming.map { history.add($0) })
      } else if let index = step.pin {
        let row = try XCTUnwrap(copies[index - 1])
        if let key = step.key {
          history.updatePin(row.item, to: key)
        } else {
          let available = history.availablePins
          history.togglePin(row)
          if !available.isEmpty {
            let selected = try XCTUnwrap(row.item.pin)
            XCTAssertTrue(available.contains(selected), name)
            automaticKey = selected
          }
        }
      } else if let index = step.unpin {
        let row = try XCTUnwrap(copies[index - 1])
        XCTAssertTrue(row.isPinned, name)
        history.togglePin(row)
      } else if let move = step.move {
        // SwiftUI takes a gap in the original collection, before removal.
        history.movePin(from: IndexSet(integer: move[0]), to: move[1] + (move[0] < move[1] ? 1 : 0))
      } else if let index = step.delete {
        history.delete(try XCTUnwrap(copies[index - 1]))
      } else if step.clear == true {
        history.clear()
      } else if step.clearAll == true {
        history.clearAll()
      } else if let sort = step.sort {
        // History.init skips the sort preference observer under XCTest.
        Defaults[.sortBy] = try order(sort)
        try await history.load()
      } else if let size = step.size {
        // There is no size observer. The app trims on the next add or load.
        Defaults[.size] = size
      } else if let query = step.search {
        Defaults[.searchMode] = try XCTUnwrap(Search.Mode(rawValue: try XCTUnwrap(step.mode)))
        let search = Search()
        searches.append([history.pinnedItems, history.unpinnedItems].flatMap { group in
          search.search(string: query, within: group).map { result in
            let title = result.object.title
            let ranges = result.ranges.map {
              [title[..<$0.lowerBound].unicodeScalars.count, title[..<$0.upperBound].unicodeScalars.count]
            }
            return Hit(title: title, ranges: ranges)
          }
        })
      } else {
        XCTFail("Unknown operation in \(name)")
      }
    }

    func snapshot(_ row: HistoryItemDecorator) -> Row {
      let item = row.item
      let kinds = item.contents.map { content in
        types.first { $0.value.rawValue == content.type }?.key ?? content.type
      }.sorted()
      return Row(title: row.title, count: item.numberOfCopies,
                 first: Int((item.firstCopiedAt.timeIntervalSince1970 * 1000).rounded()),
                 last: Int((item.lastCopiedAt.timeIntervalSince1970 * 1000).rounded()),
                 kinds: kinds, key: item.pin != nil && item.pin == automaticKey ? "any available" : item.pin)
    }
    XCTAssertEqual(history.pinnedItems.map(snapshot), expected.pinned, name)
    XCTAssertEqual(history.unpinnedItems.map(snapshot), expected.unpinned, name)
    XCTAssertEqual(searches, expected.searches ?? [], name)
    if let available = expected.available { XCTAssertEqual(history.availablePins, available, name) }
  }

  @MainActor
  private func capture(_ representations: [Representation], app: String?, listed: [String]) throws -> HistoryItem? {
    let clipboard = Clipboard.shared
    let board = clipboard.pasteboard
    board.declareTypes(representations.map { type($0.kind) }, owner: nil)
    for part in representations {
      let data = try part.value.map { Data($0.utf8) } ?? Data(XCTUnwrap(part.bytes))
      XCTAssertTrue(board.setData(data, forType: type(part.kind)))
    }
    var result: HistoryItem?
    clipboard.onNewCopy { result = $0 }
    defer { clipboard.clearHooks() }

    // Clipboard reads the frontmost app directly. For this synchronous call only,
    // use the test host as the known app and nil for an unidentified source.
    let host = NSRunningApplication.current
    let hostID = try XCTUnwrap(host.bundleIdentifier)
    Defaults[.ignoredApps] = listed.map { $0 == app ? hostID : $0 }
    let selector = #selector(getter: NSWorkspace.frontmostApplication)
    let getter = try XCTUnwrap(class_getInstanceMethod(NSWorkspace.self, selector))
    let source: @convention(block) (NSWorkspace) -> NSRunningApplication? = { _ in app == nil ? nil : host }
    let replacement = imp_implementationWithBlock(source)
    let original = method_setImplementation(getter, replacement)
    defer {
      method_setImplementation(getter, original)
      imp_removeBlock(replacement)
    }
    clipboard.checkForChangesInPasteboard()
    return result
  }
}

// Parity snapshots compare kinds and round dates to milliseconds. Check the native values on disk too.
extension HistoryStorageRoundTripTests {
  @Test("Opaque representations retain missing, zero-length and binary payloads on reopen")
  func opaquePayloads() throws {
    let type = "org.example.selection"
    let samples: [(String, Data?)] = [
      ("missing", nil), ("empty", Data()), ("binary", Data([0x00, 0xff, 0x80, 0x00]))
    ]
    try openStore { context in
      for (text, bytes) in samples {
        let item = insertText(text, into: context)
        item.contents.append(HistoryItemContent(type: type, value: bytes))
      }
      try context.save()
    }

    try openStore { context in
      let items = try context.fetch(FetchDescriptor<HistoryItem>())
      #expect(items.count == samples.count)
      for (text, bytes) in samples {
        let item = try #require(items.first { $0.text == text })
        #expect(item.contents.count == 2)
        let part = try #require(item.contents.first { $0.type == type })
        #expect(part.value == bytes)
        #expect(part.item === item)
      }
    }
  }

  @Test("Multiple file URLs and identical representations remain separate rows on reopen")
  func repeatedRepresentations() throws {
    let type = NSPasteboard.PasteboardType.fileURL.rawValue
    let urls = ["file:///example/a%20b.txt", "file:///example/%E2%98%83.txt", "file:///example/a%20b.txt"]
    try openStore { context in
      let contents = urls.map { HistoryItemContent(type: type, value: Data($0.utf8)) }
      context.insert(HistoryItem(contents: contents))
      try context.save()
    }

    try openStore { context in
      let items = try context.fetch(FetchDescriptor<HistoryItem>())
      #expect(items.count == 1)
      let item = try #require(items.first)
      // SwiftData doesn't promise relationship order. Check each URL and its number of occurrences.
      #expect(item.fileURLs.map(\.absoluteString).sorted() == urls.sorted())
      #expect(Set(item.contents.map(\.persistentModelID)).count == urls.count)
      for url in Set(urls) {
        let copies = item.contents.filter { $0.type == type && $0.value == Data(url.utf8) }
        #expect(copies.count == urls.filter { $0 == url }.count)
      }
    }
  }

  @Test("Aliases, copy metadata and all three pin states survive reopening", arguments: [17, Int(UInt32.max) + 1])
  func itemMetadata(copies: Int) throws {
    // Binary fractions keep the expected dates exact while exposing millisecond truncation.
    let first = Date(timeIntervalSinceReferenceDate: 750_000_000 + 1.0 / 4096)
    let last = first.addingTimeInterval(3600 + 1.0 / 8192)
    let alias = "Release notes — draft"
    try openStore { context in
      let edited = insertText("original text", into: context)
      edited.title = alias
      edited.application = "org.example.editor"
      edited.firstCopiedAt = first
      edited.lastCopiedAt = last
      edited.numberOfCopies = copies
      edited.pin = ""
      let keyed = insertText("keyed", into: context)
      keyed.pin = "f"
      _ = insertText("ordinary", into: context)
      try context.save()
    }

    try openStore { context in
      let items = try context.fetch(FetchDescriptor<HistoryItem>())
      #expect(items.count == 3)
      let edited = try #require(items.first { $0.text == "original text" })
      #expect(edited.title == alias)
      #expect(edited.application == "org.example.editor")
      #expect(edited.firstCopiedAt == first)
      #expect(edited.lastCopiedAt == last)
      #expect(edited.numberOfCopies == copies)
      #expect(edited.pin == "")
      let keyed = try #require(items.first { $0.text == "keyed" })
      #expect(keyed.pin == "f")
      let ordinary = try #require(items.first { $0.text == "ordinary" })
      #expect(ordinary.pin == nil)
      #expect(ordinary.application == nil)
      #expect(ordinary.numberOfCopies == 1)
      #expect(ordinary.title == "ordinary")
    }
  }

  @Test("Image bytes survive with and without recognized text", arguments: ["", "Invoice 7\nTotal €42"])
  func imageTitle(recognizedText: String) throws {
    // A single synthetic pixel. Seed the stored result without running Vision.
    let png = try #require(Data(base64Encoded:
      "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="
    ))
    let type = NSPasteboard.PasteboardType.png.rawValue
    try openStore { context in
      let item = HistoryItem(contents: [HistoryItemContent(type: type, value: png)])
      context.insert(item)
      try context.save()
      item.title = recognizedText
      try context.save()
    }

    try openStore { context in
      let items = try context.fetch(FetchDescriptor<HistoryItem>())
      #expect(items.count == 1)
      let item = try #require(items.first)
      #expect(item.title == recognizedText)
      #expect(item.contents.map(\.type) == [type])
      #expect(item.imageData == png)
      #expect(item.text == nil)
    }
  }
}
