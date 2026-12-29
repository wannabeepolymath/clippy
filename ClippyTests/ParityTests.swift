import AppKit
import Defaults
import KeyboardShortcuts
import SwiftData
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
