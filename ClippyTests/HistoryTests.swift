import AppKit
import Testing
import Defaults
import SwiftData
@testable import Clippy

extension SharedStateTests {
  @MainActor
  final class HistoryTests { // swiftlint:disable:this type_body_length
    let savedSize = Defaults[.size]
    let savedSortBy = Defaults[.sortBy]
    let savedPinOrder = Defaults[.pinOrder]
    let savedPinTo = Defaults[.pinTo]
    let history = History.shared

    init() {
      History.shared.clearAll()
      Defaults[.size] = 10
      Defaults[.sortBy] = .firstCopiedAt
      Defaults[.pinOrder] = PinOrder()
      Defaults[.pinTo] = .bottom
    }

    deinit {
      Defaults[.size] = savedSize
      Defaults[.sortBy] = savedSortBy
      Defaults[.pinOrder] = savedPinOrder
      Defaults[.pinTo] = savedPinTo
    }

    @Test("Default is empty")
    func defaultIsEmpty() {
      #expect(history.items.toArray() == [])
    }

    @Test("Menu text follows the preference and uses the newest copy, not its edited title")
    func recentCopyMenuText() {
      let state = AppState.shared
      let saved = state.showRecentCopyInMenuBar
      defer { state.showRecentCopyInMenuBar = saved }

      state.showRecentCopyInMenuBar = false
      let item = historyItem("  hello\nworld  ")
      item.title = "alias"
      history.add(item)
      #expect(state.menuIconText.isEmpty)

      state.showRecentCopyInMenuBar = true
      #expect(state.menuIconText == "helloworld")
      state.showRecentCopyInMenuBar = false
      history.add(historyItem("a new clipboard entry with more text"))
      #expect(state.menuIconText.isEmpty)
      state.showRecentCopyInMenuBar = true
      #expect(state.menuIconText == "a new clipboard entr")
    }

    @Test("Adding")
    func adding() {
      let first = history.add(historyItem("foo"))
      let second = history.add(historyItem("bar"))
      #expect(history.items.toArray() == [second, first])
    }

    @Test("Clearing an unmatched search immediately restores selection and numeric shortcuts")
    func clearSearchSelection() async {
      let savedMode = Defaults[.searchMode]
      Defaults[.searchMode] = .exact
      defer {
        history.searchQuery = ""
        Defaults[.searchMode] = savedMode
      }

      let row = history.add(historyItem("original"))
      let navigator = AppState.shared.navigator
      navigator.select(item: row)
      history.searchQuery = "no match"
      await withCheckedContinuation { continuation in
        DispatchQueue.main.async { continuation.resume() }
      }
      #expect(history.unpinnedItems.isEmpty)
      #expect(navigator.selection.isEmpty)

      history.searchQuery = "pending"
      history.searchQuery = ""
      #expect(navigator.selection.first == row)
      #expect(!row.shortcuts.isEmpty)
      #expect(row.shortcuts.first?.key == KeyShortcut.create(character: "1").first?.key)
    }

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

    @Test("Clearing unpinned")
    func clearingUnpinned() throws {
      let pinned = history.add(historyItem("foo"))
      history.togglePin(pinned)
      history.add(historyItem("bar"))
      let orphan = HistoryItemContent(
        type: NSPasteboard.PasteboardType.string.rawValue,
        value: "orphan".data(using: .utf8)
      )
      Storage.shared.context.insert(orphan)
      try Storage.shared.context.save()

      history.clear()

      #expect(history.items.toArray() == [pinned])
      try assertStorageCounts(items: 1, contents: 1)
    }

    @Test("Clearing all")
    func clearingAll() throws {
      history.add(historyItem("foo"))
      let pinned = history.add(historyItem("bar"))
      history.togglePin(pinned)
      Storage.shared.context.insert(HistoryItemContent(
        type: NSPasteboard.PasteboardType.string.rawValue,
        value: "orphan".data(using: .utf8)
      ))
      try Storage.shared.context.save()

      history.clearAll()

      #expect(history.items.toArray() == [])
      try assertStorageCounts(items: 0, contents: 0)
    }

    @Test("Max size")
    func maxSize() throws {
      var items: [HistoryItemDecorator] = []
      for index in 0...10 {
        items.append(history.add(historyItem(String(index))))
      }

      #expect(history.items.count == 10)
      #expect(history.items.contains(items[10]))
      #expect(!history.items.contains(items[0]))
      try assertStorageCounts(items: 10, contents: 10)
    }

    @Test("Max size ignores pinned")
    func maxSizeIgnoresPinned() {
      var items: [HistoryItemDecorator] = []

      let item = history.add(historyItem("0"))
      items.append(item)
      history.togglePin(item)

      for index in 1...11 {
        items.append(history.add(historyItem(String(index))))
      }

      #expect(history.items.count == 11)
      #expect(history.items.contains(items[10]))
      #expect(history.items.contains(items[0]))
      #expect(!history.items.contains(items[1]))
    }

    @Test("Pinning updates pin order")
    func pinningUpdatesPinOrder() {
      let item = history.add(historyItem("foo"))
      history.togglePin(item)

      #expect(history.pinnedItems == [item])
      #expect(Defaults[.pinOrder].pins == [item.item.pin].compactMap { $0 })
    }

    @Test("Pins without a free key get no shortcuts")
    func noShortcutsForPinWithoutKey() {
      #expect(KeyShortcut.create(character: "").isEmpty)
      #expect(KeyShortcut.create(character: "b").count == 3)
    }

    @Test("Pinning after all shortcuts are assigned")
    func pinningAfterAllShortcutsAreAssigned() async throws {
      let supportedPins = HistoryItem.supportedPins
      for index in 0..<supportedPins.count {
        let item = history.add(historyItem("keyed \(index)"))
        history.togglePin(item)
      }

      #expect(history.availablePins.isEmpty)
      #expect(Set(history.pinnedItems.compactMap(\.item.pin)) == supportedPins)

      let first = history.add(historyItem("first without shortcut"))
      history.togglePin(first)
      let second = history.add(historyItem("second without shortcut"))
      history.togglePin(second)

      #expect(first.item.pin == "")
      #expect(second.item.pin == "")
      #expect(history.pinnedItems.suffix(2) == [first, second])
      #expect(history.unpinnedItems.isEmpty)

      for index in 0...Defaults[.size] {
        history.add(historyItem("unpinned \(index)"))
      }

      let expectedCount = supportedPins.count + 2
      #expect(history.pinnedItems.count == expectedCount)
      try assertStorageCounts(
        items: expectedCount + Defaults[.size],
        contents: expectedCount + Defaults[.size]
      )

      try await history.load()
      #expect(history.pinnedItems.count == expectedCount)
      #expect(
        Set(history.pinnedItems.filter { $0.item.pin == "" }.map(\.title)) ==
        ["first without shortcut", "second without shortcut"]
      )
    }

    @Test("Unpinning updates pin order")
    func unpinningUpdatesPinOrder() {
      let item = history.add(historyItem("foo"))
      history.togglePin(item)
      history.togglePin(item)

      #expect(history.pinnedItems == [])
      #expect(Defaults[.pinOrder].pins == [])
    }

    @Test("Moving pins updates pin order")
    func movingPinsUpdatesPinOrder() {
      let first = history.add(historyItem("foo"))
      let second = history.add(historyItem("bar"))
      history.togglePin(first)
      history.togglePin(second)

      history.movePin(from: IndexSet(integer: 0), to: 2)

      #expect(history.pinnedItems == [second, first])
      #expect(Defaults[.pinOrder].pins == [second.item.pin, first.item.pin].compactMap { $0 })
    }

    @Test("Max size is changed")
    func maxSizeIsChanged() throws {
      var items: [HistoryItemDecorator] = []
      for index in 0...10 {
        items.append(history.add(historyItem(String(index))))
      }
      Defaults[.size] = 5
      history.add(historyItem("11"))

      #expect(history.items.count == 5)
      #expect(history.items.contains(items[10]))
      #expect(!history.items.contains(items[5]))
      let reader = ModelContext(Storage.shared.container)
      let stored = try reader.fetch(FetchDescriptor<HistoryItem>())
      #expect(stored.map(\.title).sorted() == ["10", "11", "7", "8", "9"])
      #expect(try reader.fetchCount(FetchDescriptor<HistoryItemContent>()) == 5)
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

    @Test("Re-adding bottom-most pinned item at full capacity")
    func readdingBottomMostPinnedItemAtFullCapacity() {
      // Regression test for a crash when re-copying (invoking) the bottom-most
      // pinned item while history is at full capacity and pins are sorted to the
      // bottom. The stale insert index used to trap with an out-of-bounds insert.
      // Upstream issue #1466
      // `pinTo` is restored to its default value(.top) in `deinit`.
      Defaults[.pinTo] = .bottom

      // Pin an item; `history.togglePin` re-sorts `all`, so with `.bottom` the
      // pinned item ends up as the last element.
      let pinned = history.add(historyItem("pinned"))
      history.togglePin(pinned)

      // Fill unpinned history to full capacity.
      for index in 0..<Defaults[.size] {
        history.add(historyItem(String(index)))
      }

      #expect(history.items.last == pinned)

      // Re-copy the pinned item. It is detected as a duplicate, removed and
      // re-inserted while `limitHistorySize` trims an exceeding unpinned item.
      // Before the fix this inserted at a stale, out-of-bounds index and crashed.
      let readded = history.add(historyItem("pinned"))

      #expect(history.items.contains(readded))
      #expect(history.items.filter(\.isPinned).count == 1)
    }

    @Test("Removing")
    func removing() throws {
      let foo = history.add(historyItem("foo"))
      let bar = history.add(historyItem("bar"))
      history.delete(foo)
      #expect(history.items.toArray() == [bar])
      try assertStorageCounts(items: 1, contents: 1)
    }

    @Test("Cleaning up orphaned contents")
    func cleaningUpOrphanedContents() throws {
      let live = history.add(historyItem("live"))
      let liveContent = live.item.contents[0]
      for value in ["orphan-1", "orphan-2"] {
        Storage.shared.context.insert(HistoryItemContent(
          type: NSPasteboard.PasteboardType.string.rawValue,
          value: value.data(using: .utf8)
        ))
      }
      try Storage.shared.context.save()

      #expect(try Storage.shared.cleanupOrphanedContents() == 2)
      #expect(try Storage.shared.cleanupOrphanedContents() == 0)
      #expect(live.item.contents == [liveContent])
      try assertStorageCounts(items: 1, contents: 1)
    }

    @Test("Removing unpersistable contents")
    func removingUnpersistableContents() throws {
      let live = history.add(historyItem("live"))
      live.item.contents.append(HistoryItemContent(
        type: NSPasteboard.PasteboardType.safariWebArchve.rawValue,
        value: Data(repeating: 0x61, count: 1024)
      ))
      try Storage.shared.context.save()

      #expect(try Storage.shared.removeUnpersistableContents() == 1)
      #expect(try Storage.shared.removeUnpersistableContents() == 0)
      #expect(live.item.contents.map(\.type) == [NSPasteboard.PasteboardType.string.rawValue])
      try assertStorageCounts(items: 1, contents: 1)
    }

    private func assertStorageCounts(
      items: Int,
      contents: Int,
      orphaned: Int = 0,
      fileID: String = #fileID,
      filePath: String = #filePath,
      line: Int = #line,
      column: Int = #column
    ) throws {
      let sourceLocation = SourceLocation(fileID: fileID, filePath: filePath, line: line, column: column)
      let context = Storage.shared.context
      context.processPendingChanges()
      try context.save()
      #expect(
        try context.fetchCount(FetchDescriptor<HistoryItem>()) == items,
        sourceLocation: sourceLocation
      )
      #expect(
        try context.fetchCount(FetchDescriptor<HistoryItemContent>()) == contents,
        sourceLocation: sourceLocation
      )
      #expect(
        try context.fetchCount(FetchDescriptor<HistoryItemContent>(
          predicate: #Predicate { $0.item == nil }
        )) == orphaned,
        sourceLocation: sourceLocation
      )
    }

    private func historyItem(_ value: String, persisted: Bool = true) -> HistoryItem {
      let contents = [
        HistoryItemContent(
          type: NSPasteboard.PasteboardType.string.rawValue,
          value: value.data(using: .utf8)
        )
      ]
      let item = HistoryItem()
      if persisted {
        Storage.shared.context.insert(item)
      }
      item.contents = contents
      item.numberOfCopies = 1
      item.title = item.generateTitle()

      return item
    }
  }
}
