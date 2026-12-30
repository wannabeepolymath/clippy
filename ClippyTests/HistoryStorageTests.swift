import AppKit
import Testing
import Defaults
import SwiftData
@testable import Clippy

extension SharedStateTests.HistoryTests {
  @Test("Adding persisted duplicate")
  func addingPersistedDuplicate() throws {
    let first = historyItem("foo")
    first.title = "xyz"
    first.application = "iTerm.app"
    history.add(first)
    first.pin = "f"

    let third = historyItem("foo")
    third.application = "Xcode.app"
    let transferredContents = first.contents
    let merged = history.add(third)

    #expect(history.items.toArray() == [merged])
    #expect(Set(merged.item.contents) == Set(transferredContents))
    #expect(merged.item.lastCopiedAt > merged.item.firstCopiedAt)
    #expect(merged.item.numberOfCopies == 2)
    #expect(merged.item.pin == "f")
    #expect(merged.item.title == "xyz")
    #expect(merged.item.application == "iTerm.app")

    // Read without saving the writer first. A completed copy must include the merge.
    let reader = ModelContext(Storage.shared.container)
    let rows = try reader.fetch(FetchDescriptor<HistoryItem>())
    #expect(rows.count == 1)
    #expect(rows.first?.numberOfCopies == 2)
    #expect(rows.first?.pin == "f")
    #expect(rows.first?.title == "xyz")
    #expect(rows.first?.application == "iTerm.app")
    #expect(rows.first?.contents.first?.value == Data("foo".utf8))
    try assertStorageCounts(items: 1, contents: 1)
  }

  @Test("Adding unsaved duplicate")
  @available(macOS 15.0, *)
  func addingUnsavedDuplicate() throws {
    let first = historyItem("foo")
    first.title = "xyz"
    first.application = "iTerm.app"
    history.add(first)
    first.pin = "f"

    let second = historyItem("foo", persisted: false)
    second.application = "Xcode.app"
    let transferredContents = first.contents
    let rowID = first.persistentModelID
    let merged = history.add(second)

    #expect(history.items.toArray() == [merged])
    #expect(merged.item.persistentModelID == rowID)
    #expect(merged.item.lastCopiedAt == second.lastCopiedAt)
    #expect(second.modelContext == nil)
    #expect(Set(merged.item.contents) == Set(transferredContents))
    #expect(merged.item.lastCopiedAt > merged.item.firstCopiedAt)
    #expect(merged.item.numberOfCopies == 2)
    #expect(merged.item.pin == "f")
    #expect(merged.item.title == "xyz")
    #expect(merged.item.application == "iTerm.app")
    try assertStorageCounts(items: 1, contents: 1)
  }

  @Test("Pinning a selected entry after a repeat copy moves exactly one row")
  @available(macOS 15.0, *)
  func pinAfterRepeatCopy() {
    let state = AppState.shared
    defer { state.navigator.select() }
    let row = history.add(historyItem("selected"))
    state.navigator.select(item: row)
    let repeated = history.add(historyItem("selected", persisted: false))
    #expect(state.navigator.selection.first === repeated)

    state.togglePin()
    #expect(history.unpinnedItems.isEmpty)
    #expect(history.pinnedItems == [repeated])
    let again = history.add(historyItem("selected", persisted: false))
    #expect(state.navigator.selection.first === again)
    state.togglePin()
    #expect(history.pinnedItems.isEmpty)
    #expect(history.unpinnedItems == [again])
  }

  @Test("Deleting a selected entry after a repeat copy removes it from the list and store")
  @available(macOS 15.0, *)
  func deleteAfterRepeatCopy() throws {
    let state = AppState.shared
    defer { state.navigator.select() }
    let other = history.add(historyItem("other"))
    let row = history.add(historyItem("selected"))
    state.navigator.select(item: row)
    history.add(historyItem("selected", persisted: false))
    state.deleteSelection()

    #expect(history.unpinnedItems == [other])
    let reader = ModelContext(Storage.shared.container)
    let stored = try reader.fetch(FetchDescriptor<HistoryItem>())
    #expect(stored.map(\.title) == ["other"])
  }

  @Test("Adding item that is superseded by existing")
  func addingItemThatIsSupersededByExisting() throws {
    let firstContents = [
      HistoryItemContent(
        type: NSPasteboard.PasteboardType.string.rawValue,
        value: "one".data(using: .utf8)!
      ),
      HistoryItemContent(
        type: NSPasteboard.PasteboardType.rtf.rawValue,
        value: "two".data(using: .utf8)!
      )
    ]
    let firstItem = HistoryItem()
    Storage.shared.context.insert(firstItem)
    firstItem.application = "Clippy.app"
    firstItem.contents = firstContents
    firstItem.title = firstItem.generateTitle()
    history.add(firstItem)

    let secondContents = [
      HistoryItemContent(
        type: NSPasteboard.PasteboardType.string.rawValue,
        value: "one".data(using: .utf8)!
      )
    ]
    let secondItem = HistoryItem()
    Storage.shared.context.insert(secondItem)
    secondItem.application = "Clippy.app"
    secondItem.contents = secondContents
    secondItem.title = secondItem.generateTitle()
    let second = history.add(secondItem)

    #expect(history.items.toArray() == [second])
    #expect(Set(history.items[0].item.contents) == Set(firstContents))
    let reader = ModelContext(Storage.shared.container)
    let contents = try reader.fetch(FetchDescriptor<HistoryItemContent>())
    #expect(contents.count == 2)
    #expect(contents.allSatisfy { $0.item?.numberOfCopies == 2 })
    #expect(Set(contents.compactMap(\.value)) == [Data("one".utf8), Data("two".utf8)])
    try assertStorageCounts(items: 1, contents: firstContents.count)
  }

  @Test("An unregistered modified copy keeps the incoming bytes")
  @available(macOS 15.0, *)
  func unsavedModifiedCopy() throws {
    let original = history.add(historyItem("original"))
    let originalID = original.item.persistentModelID
    let incoming = historyItem("edited", persisted: false)
    incoming.contents.append(HistoryItemContent(
      type: NSPasteboard.PasteboardType.modified.rawValue,
      value: Data(String(Clipboard.shared.changeCount).utf8)
    ))
    let result = history.add(incoming)

    #expect(result.item.persistentModelID != originalID)
    #expect(result.item.text == "edited")
    #expect(result.item.numberOfCopies == 2)
    let reader = ModelContext(Storage.shared.container)
    let stored = try reader.fetch(FetchDescriptor<HistoryItem>())
    #expect(stored.count == 1)
    #expect(stored.first?.text == "edited")
  }

  @Test("Adding item with different modified type")
  func addingItemWithDifferentModifiedType() {
    let firstContents = [
      HistoryItemContent(
        type: NSPasteboard.PasteboardType.string.rawValue,
        value: "one".data(using: .utf8)!
      ),
      HistoryItemContent(
        type: NSPasteboard.PasteboardType.modified.rawValue,
        value: "1".data(using: .utf8)!
      )
    ]
    let firstItem = HistoryItem()
    Storage.shared.context.insert(firstItem)
    firstItem.contents = firstContents
    history.add(firstItem)

    let secondContents = [
      HistoryItemContent(
        type: NSPasteboard.PasteboardType.string.rawValue,
        value: "one".data(using: .utf8)!
      ),
      HistoryItemContent(
        type: NSPasteboard.PasteboardType.modified.rawValue,
        value: "2".data(using: .utf8)!
      )
    ]
    let secondItem = HistoryItem()
    Storage.shared.context.insert(secondItem)
    secondItem.contents = secondContents
    let second = history.add(secondItem)

    #expect(history.items.toArray() == [second])
    #expect(Set(history.items[0].item.contents) == Set(firstContents))
  }

  @Test("Adding item from Clippy")
  func addingItemFromClippy() {
    let firstContents = [
      HistoryItemContent(
        type: NSPasteboard.PasteboardType.string.rawValue,
        value: "one".data(using: .utf8)
      )
    ]
    let first = HistoryItem()
    Storage.shared.context.insert(first)
    first.application = "Xcode.app"
    first.contents = firstContents
    history.add(first)

    let secondContents = [
      HistoryItemContent(
        type: NSPasteboard.PasteboardType.string.rawValue,
        value: "one".data(using: .utf8)
      ),
      HistoryItemContent(
        type: NSPasteboard.PasteboardType.fromClippy.rawValue,
        value: "".data(using: .utf8)
      )
    ]
    let second = HistoryItem()
    Storage.shared.context.insert(second)
    second.application = "Clippy.app"
    second.contents = secondContents
    let secondDecorator = history.add(second)

    #expect(history.items.toArray() == [secondDecorator])
    #expect(history.items[0].item.application == "Xcode.app")
    #expect(Set(history.items[0].item.contents) == Set(firstContents))
  }

  @Test("Modified after copying")
  func modifiedAfterCopying() {
    history.add(historyItem("foo"))

    let modifiedItem = historyItem("bar")
    modifiedItem.contents.append(HistoryItemContent(
      type: NSPasteboard.PasteboardType.modified.rawValue,
      value: String(Clipboard.shared.changeCount).data(using: .utf8)
    ))
    let modifiedItemDecorator = history.add(modifiedItem)

    #expect(history.items.toArray() == [modifiedItemDecorator])
    #expect(history.items[0].text == "bar")
  }

  @Test("History prefetch accounts for the database and uncheckpointed writes")
  func prefetchBudget() {
    let mib = 1_048_576
    #expect(Storage.canPrefetch(databaseBytes: mib, logBytes: 4 * mib))
    #expect(!Storage.canPrefetch(databaseBytes: mib, logBytes: 8 * mib))
    #expect(!Storage.canPrefetch(databaseBytes: 9 * mib, logBytes: 0))
    #expect(!Storage.canPrefetch(databaseBytes: nil, logBytes: 0))
    #expect(!Storage.canPrefetch(databaseBytes: mib, logBytes: nil))
  }

  @Test("Saved repeat copies, pins and evictions survive a new on-disk container")
  @available(macOS 15.0, *)
  func reopenHistory() throws {
    let files = FileManager.default
    let directory = files.temporaryDirectory.appending(path: "clippy-test-\(UUID())")
    try files.createDirectory(at: directory, withIntermediateDirectories: false)
    defer { try? files.removeItem(at: directory) }
    let url = directory.appending(path: "history.sqlite")
    let storage = Storage.shared
    let original = storage.container
    defer { storage.container = original }
    Defaults[.size] = 1
    let payload = Data(repeating: 0x41, count: 1_048_576)

    try autoreleasepool {
      storage.container = try ModelContainer(for: HistoryItem.self, configurations: ModelConfiguration(url: url))
      let isolated = History()
      let rich = historyItem("keep", persisted: false)
      rich.pin = "f"
      rich.title = "alias"
      rich.contents.append(HistoryItemContent(type: "public.data", value: payload))
      isolated.add(rich)
      isolated.add(historyItem("evict", persisted: false))
      isolated.add(historyItem("keep", persisted: false))
      isolated.add(historyItem("latest", persisted: false))
      #expect(!storage.context.hasChanges)
      storage.container = original
    }

    let reopened = try ModelContainer(for: HistoryItem.self, configurations: ModelConfiguration(url: url))
    let reader = reopened.mainContext
    let items = try reader.fetch(FetchDescriptor<HistoryItem>())
    #expect(items.map(\.title).sorted() == ["alias", "latest"])
    let pinned = try #require(items.first { $0.pin == "f" })
    #expect(pinned.numberOfCopies == 2)
    #expect(pinned.text == "keep")
    let bytes = try #require(pinned.contents.first { $0.type == "public.data" }?.value)
    #expect(bytes == payload)
    #expect(try reader.fetchCount(FetchDescriptor<HistoryItemContent>()) == 3)
  }

  @Test("Loading history includes pending edits and unsaved items")
  func reloadPendingChanges() async throws {
    let first = history.add(historyItem("original"))
    first.item.contents[0].value = Data("edited".utf8)
    _ = historyItem("pending")
    try await history.load()
    #expect(history.unpinnedItems.map(\.text).sorted() == ["edited", "pending"])
    // Commit only after checking the pending state so the next test's bulk delete sees both rows.
    try assertStorageCounts(items: 2, contents: 2)
  }

  @Test("Reloading after a size reduction keeps pins and removes only the excess contents")
  func trimOnLoad() async throws {
    let pinned = history.add(historyItem("keep"))
    history.togglePin(pinned)
    for index in 0..<10 {
      history.add(historyItem(String(index)))
    }
    Defaults[.size] = 2
    try await history.load()

    #expect(history.unpinnedItems.map(\.item.title) == ["9", "8"])
    #expect(history.pinnedItems.map(\.item.title) == ["keep"])
    let reader = ModelContext(Storage.shared.container)
    let stored = try reader.fetch(FetchDescriptor<HistoryItem>())
    #expect(stored.map(\.title).sorted() == ["8", "9", "keep"])
    #expect(try reader.fetchCount(FetchDescriptor<HistoryItemContent>()) == 3)
  }
}

// Keep the on-disk tests independent of HistoryTests' shared history and preferences.
@MainActor
final class HistoryStorageRoundTripTests {
  private let directory: URL

  init() throws {
    let files = FileManager.default
    let directory = files.temporaryDirectory.appending(path: "clippy-history-\(UUID())")
    try files.createDirectory(at: directory, withIntermediateDirectories: false, attributes: [.posixPermissions: 0o700])
    self.directory = directory
  }

  deinit {
    try? FileManager.default.removeItem(at: directory)
  }

  func openStore(_ body: (ModelContext) throws -> Void) throws {
    try autoreleasepool {
      let config = ModelConfiguration(url: directory.appending(path: "history.sqlite"), cloudKitDatabase: .none)
      let container = try ModelContainer(for: HistoryItem.self, configurations: config)
      try body(ModelContext(container))
    }
  }

  func insertText(_ text: String, into context: ModelContext) -> HistoryItem {
    let content = HistoryItemContent(type: NSPasteboard.PasteboardType.string.rawValue, value: Data(text.utf8))
    let item = HistoryItem(contents: [content])
    context.insert(item)
    item.title = text
    return item
  }

  @Test("Deleting an item removes only its own representations across a second reopen")
  func deleteAfterReopen() throws {
    try openStore { context in
      let removed = insertText("remove", into: context)
      removed.contents.append(HistoryItemContent(
        type: NSPasteboard.PasteboardType.html.rawValue,
        value: Data("<b>remove</b>".utf8)
      ))
      _ = insertText("keep", into: context)
      try context.save()
    }

    try openStore { context in
      let items = try context.fetch(FetchDescriptor<HistoryItem>())
      #expect(items.map(\.title).sorted() == ["keep", "remove"])
      let removed = try #require(items.first { $0.title == "remove" })
      #expect(removed.contents.count == 2)
      context.delete(removed)
      try context.save()
    }

    try openStore { context in
      let items = try context.fetch(FetchDescriptor<HistoryItem>())
      #expect(items.map(\.title) == ["keep"])
      let kept = try #require(items.first)
      #expect(kept.text == "keep")
      let contents = try context.fetch(FetchDescriptor<HistoryItemContent>())
      #expect(contents.map(\.value) == [Data("keep".utf8)])
      #expect(contents.first?.item === kept)
    }
  }
}
