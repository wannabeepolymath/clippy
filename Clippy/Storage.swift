import AppKit.NSPasteboard
import Foundation
import SwiftData

@MainActor
class Storage {
  static let shared = Storage()

  var container: ModelContainer
  var context: ModelContext { container.mainContext }
  var size: String {
    guard let size = try? url.resourceValues(forKeys: [.fileSizeKey]).allValues.first?.value as? Int64, size > 1 else {
      return ""
    }

    return ByteCountFormatter().string(fromByteCount: size)
  }

  private let url = URL.applicationSupportDirectory.appending(path: "Clippy/Storage.sqlite")

  init() {
    var config = ModelConfiguration(url: url)

    #if DEBUG
    if AppDelegate.isTesting {
      config = ModelConfiguration(isStoredInMemoryOnly: true)
    }
    #endif

    do {
      container = try ModelContainer(for: HistoryItem.self, configurations: config)
    } catch let error {
      fatalError("Cannot load database: \(error.localizedDescription).")
    }
  }

  func fetchHistory() throws -> [HistoryItem] {
    var descriptor = FetchDescriptor<HistoryItem>()
    // Every decorator inspects the content types. Avoid a separate fault per row
    // when fetching the relationships together has a small, known cost.
    if !context.hasChanges && shouldPrefetchContents {
      descriptor.relationshipKeyPathsForPrefetching = [\.contents]
    }
    return try context.fetch(descriptor)
  }

  private var shouldPrefetchContents: Bool {
    #if DEBUG
    if AppDelegate.isTesting { return true }
    #endif
    let log = URL(fileURLWithPath: url.path + "-wal")
    return Self.canPrefetch(
      databaseBytes: try? url.resourceValues(forKeys: [.fileSizeKey]).fileSize,
      logBytes: try? log.resourceValues(forKeys: [.fileSizeKey]).fileSize
    )
  }

  static func canPrefetch(databaseBytes: Int?, logBytes: Int?) -> Bool {
    // Bound the on-disk input, including bytes still in SQLite's write-ahead log.
    guard let databaseBytes, let logBytes else { return false }
    return databaseBytes <= 8 * 1_024 * 1_024 - logBytes
  }

  func cleanupOrphanedContents() throws -> Int {
    let descriptor = FetchDescriptor<HistoryItemContent>(
      predicate: #Predicate { $0.item == nil }
    )
    let count = try context.fetchCount(descriptor)
    guard count > 0 else {
      return 0
    }

    try context.delete(
      model: HistoryItemContent.self,
      where: #Predicate { $0.item == nil }
    )
    context.processPendingChanges()
    try context.save()

    return count
  }

  func removeUnpersistableContents() throws -> Int {
    let contents = try context.fetch(FetchDescriptor<HistoryItemContent>())
    let unwanted = contents.filter {
      !Clipboard.shared.isPersistable(NSPasteboard.PasteboardType($0.type))
    }

    guard !unwanted.isEmpty else {
      return 0
    }

    unwanted.forEach(context.delete)
    context.processPendingChanges()
    try context.save()

    return unwanted.count
  }

  // Titles stored before the sanitization in `HistoryItem.generateTitle()` may
  // contain scalars that hang CoreText on macOS 26. Such an item makes Clippy
  // spin at 100% CPU on every launch without ever drawing its window, so the
  // store has to be healed before the history is first rendered.
  // See upstream issue #1520.
  func sanitizeTitles() throws -> Int {
    let items = try context.fetch(FetchDescriptor<HistoryItem>())
    var count = 0

    for item in items where item.title.containsScalarsUnsafeForTitleLayout {
      item.title = item.title.removingScalarsUnsafeForTitleLayout()
      count += 1
    }

    guard count > 0 else {
      return 0
    }

    context.processPendingChanges()
    try context.save()

    return count
  }
}
