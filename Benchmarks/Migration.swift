// Synthetic SwiftData end points only. Run via Benchmarks/run-migration.py.
import Foundation
import SwiftData

struct Part: Codable, Equatable {
  let type: String
  let value: [UInt8]?
}

struct Clip: Codable, Equatable {
  var title: String
  var application: String?
  var first: Int64
  var last: Int64
  var copies = 1
  var pin: String?
  var contents: [Part]
}

// Match the persisted fields and relationships in Clippy/Models.
@Model
final class HistoryItem {
  var application: String?
  var firstCopiedAt: Date = Date.now
  var lastCopiedAt: Date = Date.now
  var numberOfCopies: Int = 1
  var pin: String?
  var title = ""
  @Relationship(deleteRule: .cascade, inverse: \HistoryItemContent.item)
  var contents: [HistoryItemContent] = []

  init(_ clip: Clip) {
    application = clip.application
    firstCopiedAt = Date(timeIntervalSinceReferenceDate: Double(bitPattern: UInt64(bitPattern: clip.first)))
    lastCopiedAt = Date(timeIntervalSinceReferenceDate: Double(bitPattern: UInt64(bitPattern: clip.last)))
    numberOfCopies = clip.copies
    pin = clip.pin
    title = clip.title
  }
}

@Model
final class HistoryItemContent {
  var type: String = ""
  var value: Data?
  @Relationship var item: HistoryItem?

  init(_ part: Part) {
    type = part.type
    value = part.value.map { Data($0) }
  }
}

func bits(_ seconds: Double) -> Int64 { Int64(bitPattern: seconds.bitPattern) }
func text(_ string: String) -> Part { Part(type: "public.utf8-plain-text", value: Array(string.utf8)) }

func fixtures() -> [Clip] {
  let first = bits(700000000.1234567)
  let last = bits(700000001.7654321)
  var clips = [
    Clip(title: " image OCR\nlabel ", application: "org.example.capture", first: first, last: last,
         pin: "p", contents: [
           Part(type: "public.png", value: [137, 80, 78, 71, 0, 255]),
           Part(type: "org.example.raw", value: nil), Part(type: "org.example.raw", value: []),
           Part(type: "org.example.raw", value: [0, 255]), Part(type: "org.example.raw", value: [0, 255]),
           Part(type: "org.nspasteboard.source", value: Array("org.example.capture".utf8))
         ]),
    Clip(title: "No shortcut", first: first, last: last, pin: "", contents: []),
    Clip(title: "Another pin", first: first, last: last, pin: "", contents: [text("second")]),
    Clip(title: "Personal alias", application: "Editor", first: first, last: last,
         copies: 4294967296, contents: [text("repeat")]),
    Clip(title: "Edit me", first: first, last: bits(700000001.5),
         contents: [Part(type: "text/plain", value: nil)]),
    Clip(title: "Delete me", first: first, last: bits(700000001.25), contents: [text("remove")])
  ]
  for i in 1...201 {
    clips.append(Clip(title: "Older \(i)", first: bits(0), last: bits(Double(202 - i)), contents: [text("same")]))
  }
  return clips
}

// Pin order normally lives in preferences. The relationship itself is unordered.
// For restore only, retain observed part order separately using the new permanent IDs.
struct Order: Codable {
  let pins: [PersistentIdentifier]
  let parts: [PersistentIdentifier]
}

func save(_ clips: [Clip], to folder: URL, restoring: Bool) throws {
  try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: false)
  let container = try ModelContainer(for: HistoryItem.self,
    configurations: ModelConfiguration(url: folder.appending(path: "Storage.sqlite"), cloudKitDatabase: .none))
  let context = ModelContext(container)
  var pins: [HistoryItem] = []
  var parts: [HistoryItemContent] = []
  for clip in clips {
    let item = HistoryItem(clip)
    let contents = clip.contents.map(HistoryItemContent.init)
    item.contents = contents
    context.insert(item)
    if item.pin != nil { pins.append(item) }
    parts += contents
  }
  try context.save()
  let order = Order(pins: pins.map(\.persistentModelID), parts: restoring ? parts.map(\.persistentModelID) : [])
  try JSONEncoder().encode(order).write(to: folder.appending(path: "order.json"), options: .withoutOverwriting)
}

func reopen(_ folder: URL) throws -> [Clip] {
  let order = try JSONDecoder().decode(Order.self, from: Data(contentsOf: folder.appending(path: "order.json")))
  let container = try ModelContainer(for: HistoryItem.self,
    configurations: ModelConfiguration(url: folder.appending(path: "Storage.sqlite"), cloudKitDatabase: .none))
  let context = ModelContext(container)
  let items = try context.fetch(FetchDescriptor<HistoryItem>())
  let pinned = order.pins.map { id in items.first { $0.persistentModelID == id }! }
  let unpinned = items.filter { $0.pin == nil }.sorted { $0.lastCopiedAt > $1.lastCopiedAt }
  precondition(pinned.count + unpinned.count == items.count)
  let clips = (pinned + unpinned).map { item in
    var parts = item.contents
    if !order.parts.isEmpty {
      // Equal decoded and fetched SwiftData IDs can have different hashes.
      parts.sort {
        order.parts.firstIndex(of: $0.persistentModelID)! < order.parts.firstIndex(of: $1.persistentModelID)!
      }
    }
    return Clip(title: item.title, application: item.application,
                first: bits(item.firstCopiedAt.timeIntervalSinceReferenceDate),
                last: bits(item.lastCopiedAt.timeIntervalSinceReferenceDate),
                copies: item.numberOfCopies, pin: item.pin,
                contents: parts.map { Part(type: $0.type, value: $0.value.map { Array($0) }) })
  }
  let count = try context.fetchCount(FetchDescriptor<HistoryItemContent>())
  precondition(count == clips.reduce(0) { $0 + $1.contents.count })
  return clips
}

let restoring = CommandLine.arguments[1] == "restore"
let folder = URL(filePath: restoring ? "restored" : "source", directoryHint: .isDirectory)
if restoring {
  let snapshots = try JSONDecoder().decode([[Clip]].self, from: FileHandle.standardInput.readDataToEndOfFile())
  var expected = snapshots[0]
  expected.swapAt(0, 1)
  expected[3].copies += 1
  expected[3].last = bits(700000001.765)  // Repeat within the same millisecond.
  expected[4].title = "Edited alias"
  expected[4].contents = [text("new body")]
  expected.remove(at: 5)
  expected.insert(Clip(title: "new copy", application: "Writer", first: bits(700000003.5),
                       last: bits(700000003.5), contents: [text("new copy")]), at: 3)
  expected.insert(Clip(title: "Receipt\nTotal", application: "Viewer", first: bits(700000004.5),
                       last: bits(700000004.5), contents: [
                         Part(type: "public.jpeg", value: [255, 216, 255, 217]),
                         Part(type: "public.html", value: Array("<p>Receipt</p>".utf8))
                       ]), at: 3)
  precondition(snapshots[0] != expected && snapshots[0].contains { $0.title == "Delete me" })
  precondition(snapshots[1] == expected)
  try save(snapshots[1], to: folder, restoring: true)
  let restored = try reopen(folder)
  precondition(restored == expected && !restored.contains { $0.title == "Delete me" })
  print("Verified \(restored.count) restored clips. A stale backup loses changes and restores the deleted clip.")
} else {
  var seed = fixtures()
  try save(seed, to: folder, restoring: false)
  let observed = try reopen(folder)
  for (index, clip) in observed.enumerated() {
    for part in clip.contents {
      seed[index].contents.remove(at: seed[index].contents.firstIndex(of: part)!)
    }
    precondition(seed[index].contents.isEmpty)
    seed[index].contents = clip.contents
  }
  precondition(seed == observed)
  FileHandle.standardOutput.write(try JSONEncoder().encode(observed))
}
