// Run from the checkout with swift -swift-version 6 -O Benchmarks/Storage.swift on macOS.
// Synthetic storage only. No app, clipboard, preferences or existing databases.
import Foundation
import SQLite3
import SwiftData

struct Payload: Codable, Equatable {
  let type: String
  let value: Data?
}

struct Copy: Codable, Equatable {
  let title: String
  let application: String?
  let firstCopiedAt: Date
  let lastCopiedAt: Date
  let numberOfCopies: Int
  let pin: String?
  var contents: [Payload]

  static func sample(_ index: Int, large: Bool = false) -> Copy {
    let title = "https://example.org/article/\(index)"
    let date = Date(timeIntervalSince1970: Double(index))
    var contents = [
      Payload(type: "public.utf8-plain-text", value: Data(title.utf8)),
      Payload(type: "org.nspasteboard.source", value: Data("app".utf8))
    ]
    if large {
      let bytes = Data(repeating: UInt8(truncatingIfNeeded: index), count: 1 << 20)
      contents.append(Payload(type: "public.data", value: bytes))
    }
    return Copy(title: title, application: "app", firstCopiedAt: date, lastCopiedAt: date,
                numberOfCopies: 1, pin: nil, contents: contents)
  }
}

// Mirror the app's SwiftData relationship, including its inverse and cascade.
@Model
final class Entry {
  var title: String
  var application: String?
  var firstCopiedAt: Date
  var lastCopiedAt: Date
  var numberOfCopies: Int
  var pin: String?
  @Relationship(deleteRule: .cascade, inverse: \Part.entry) var contents: [Part] = []

  init(_ copy: Copy) {
    title = copy.title
    application = copy.application
    firstCopiedAt = copy.firstCopiedAt
    lastCopiedAt = copy.lastCopiedAt
    numberOfCopies = copy.numberOfCopies
    pin = copy.pin
    contents = copy.contents.map(Part.init)
  }

  var copy: Copy {
    Copy(title: title, application: application, firstCopiedAt: firstCopiedAt, lastCopiedAt: lastCopiedAt,
         numberOfCopies: numberOfCopies, pin: pin, contents: contents.map { Payload(type: $0.type, value: $0.value) })
  }
}

@Model
final class Part {
  var type: String
  var value: Data?
  @Relationship var entry: Entry?

  init(_ payload: Payload) {
    type = payload.type
    value = payload.value
  }
}

@MainActor
final class ModelStore {
  let container: ModelContainer
  var context: ModelContext { container.mainContext }
  var slots: [Entry] = []

  init(_ url: URL) throws {
    container = try ModelContainer(for: Entry.self, configurations: ModelConfiguration(url: url))
  }

  func seed(_ copies: [Copy]) throws {
    slots = copies.map(Entry.init)
    slots.forEach { context.insert($0) }
    try context.save()
  }

  func replace(_ slot: Int, with copy: Copy, separateSaves: Bool) throws {
    let old = slots[slot]
    let new = Entry(copy)
    context.insert(new)
    if separateSaves {
      context.processPendingChanges()
      try context.save()
    }
    old.contents.forEach(context.delete)
    context.delete(old)
    context.processPendingChanges()
    try context.save()
    slots[slot] = new
  }

  func read() throws -> [Copy] {
    let copies = try context.fetch(FetchDescriptor<Entry>()).map(\.copy)
    let count = try context.fetchCount(FetchDescriptor<Part>())
    precondition(count == copies.reduce(0) { $0 + $1.contents.count })
    return copies
  }
}

private func check(_ status: Int32) {
  guard status == SQLITE_OK else { fatalError(String(cString: sqlite3_errstr(status))) }
}

// Each bounded slot holds a complete binary property list. The caller chooses the eviction victim.
final class SQLiteStore {
  let database: OpaquePointer
  let write: OpaquePointer
  let encoder = PropertyListEncoder()

  init(_ url: URL) {
    var handle: OpaquePointer?
    check(sqlite3_open(url.path, &handle))
    database = handle!
    encoder.outputFormat = .binary
    let setup = """
      PRAGMA journal_mode = WAL;
      PRAGMA synchronous = FULL;
      PRAGMA fullfsync = ON;
      CREATE TABLE IF NOT EXISTS history (slot INTEGER PRIMARY KEY, payload BLOB NOT NULL);
      """
    check(sqlite3_exec(database, setup, nil, nil, nil))
    var statement: OpaquePointer?
    let insert = "INSERT OR REPLACE INTO history(slot, payload) VALUES (?, ?)"
    check(sqlite3_prepare_v2(database, insert, -1, &statement, nil))
    write = statement!
  }

  deinit {
    sqlite3_finalize(write)
    sqlite3_close(database)
  }

  func execute(_ sql: String) {
    check(sqlite3_exec(database, sql, nil, nil, nil))
  }

  func replace(_ slot: Int, with copy: Copy) throws {
    let data = try encoder.encode(copy)
    try data.withUnsafeBytes { bytes in
      defer {
        sqlite3_reset(write)
        sqlite3_clear_bindings(write)
      }
      check(sqlite3_bind_int64(write, 1, Int64(slot)))
      check(sqlite3_bind_blob(write, 2, bytes.baseAddress, Int32(bytes.count), nil))
      guard sqlite3_step(write) == SQLITE_DONE else { throw CocoaError(.fileWriteUnknown) }
    }
  }

  func read() throws -> [Copy] {
    var statement: OpaquePointer?
    check(sqlite3_prepare_v2(database, "SELECT payload FROM history", -1, &statement, nil))
    defer { sqlite3_finalize(statement) }
    let decoder = PropertyListDecoder()
    var copies: [Copy] = []
    while true {
      let result = sqlite3_step(statement)
      if result == SQLITE_DONE { return copies }
      precondition(result == SQLITE_ROW)
      let data = Data(bytes: sqlite3_column_blob(statement, 0), count: Int(sqlite3_column_bytes(statement, 0)))
      copies.append(try decoder.decode(Copy.self, from: data))
    }
  }
}

struct Samples {
  var elapsed: [Double] = []
  var cpu: [Double] = []

  mutating func time(_ operation: () throws -> Void) rethrows {
    let start = DispatchTime.now().uptimeNanoseconds
    let ticks = clock()
    try operation()
    cpu.append(Double(clock() - ticks) * 1000 / Double(CLOCKS_PER_SEC))
    elapsed.append(Double(DispatchTime.now().uptimeNanoseconds - start) / 1e6)
  }

  func report(_ name: String) {
    let sorted = elapsed.sorted()
    let middle = sorted.count / 2
    print(name, "median ms", sorted[middle], "p95 ms", sorted[Int(0.95 * Double(sorted.count))],
          "median CPU ms", cpu.sorted()[middle])
  }
}

@MainActor
func compare(capacity: Int, large: Bool) throws {
  let files = FileManager.default
  let root = files.temporaryDirectory.appending(path: "clippy-bench-\(UUID())", directoryHint: .isDirectory)
  try files.createDirectory(at: root, withIntermediateDirectories: false, attributes: [.posixPermissions: 0o700])
  defer {
    do { try files.removeItem(at: root) } catch { print("Cleanup failed", root.path, error) }
  }

  print("Capacity", capacity, large ? "1 MiB payload" : "short URL", root.path)
  let paths = ["split", "single", "sqlite"].map { root.appending(path: "\($0).sqlite") }
  var expected = (0..<capacity).map { Copy.sample($0) }
  try autoreleasepool {
    let split = try ModelStore(paths[0])
    let single = try ModelStore(paths[1])
    let direct = SQLiteStore(paths[2])
    try split.seed(expected)
    try single.seed(expected)
    direct.execute("BEGIN")
    for (slot, copy) in expected.enumerated() { try direct.replace(slot, with: copy) }
    direct.execute("COMMIT")

    var samples = Array(repeating: Samples(), count: 3)
    for index in 0..<36 {
      let copy = Copy.sample(capacity + index, large: large)
      let slot = index % capacity
      for offset in 0..<3 {
        let mode = (offset + index) % 3
        try samples[mode].time {
          switch mode {
          case 0: try split.replace(slot, with: copy, separateSaves: true)
          case 1: try single.replace(slot, with: copy, separateSaves: false)
          default: try direct.replace(slot, with: copy)
          }
        }
      }
      expected[slot] = copy
      if index == 2 { samples = Array(repeating: Samples(), count: 3) }
    }
    samples[0].report("SwiftData split")
    samples[1].report("SwiftData single")
    samples[2].report("SQLite")
    // After a canceled replacement, the previous version must survive a reopen.
    direct.execute("BEGIN")
    try direct.replace(0, with: Copy.sample(-1))
    direct.execute("ROLLBACK")
  }

  try verify(paths, expected)
}

@MainActor
func verify(_ paths: [URL], _ expected: [Copy]) throws {
  for (index, path) in paths.enumerated() {
    let actual = try index == 2 ? SQLiteStore(path).read() : ModelStore(path).read()
    precondition(actual.count == expected.count)
    let byTitle = Dictionary(uniqueKeysWithValues: actual.map { ($0.title, $0) })
    for var copy in expected {
      var stored = byTitle[copy.title]!
      // The SwiftData relationship is unordered. All generated types here are distinct.
      if index != 2 {
        copy.contents.sort { $0.type < $1.type }
        stored.contents.sort { $0.type < $1.type }
      }
      precondition(stored == copy)
    }
  }
  print("Verified all three stores after reopening")
}

try compare(capacity: 200, large: false)
try compare(capacity: 999, large: false)
try compare(capacity: 200, large: true)
