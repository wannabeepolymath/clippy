// Compile alongside Storage.swift with run-storage.py. Times stop at save/commit,
// before close, cleanup and verification. A trial process owns one synthetic store.
import Darwin
import Foundation
import SQLite3
import SwiftData

#if BRIDGE
private func borrowed<T>(_ data: Data, _ body: (Bytes) -> T) -> T {
  data.withUnsafeBytes { body(Bytes(ptr: $0.bindMemory(to: UInt8.self).baseAddress, len: $0.count)) }
}

private func string<T>(_ field: T) -> String? {
  withUnsafeBytes(of: field) { bytes in
    bytes.first == 255 ? nil : String(decoding: bytes.prefix { $0 != 0 }, as: UTF8.self)
  }
}

private final class Core {
  let handle: OpaquePointer
  var copied = 0
  var parts = 0

  init(_ path: URL, capacity: Int, matched: Bool, probe: Bool) {
    var h: OpaquePointer?
    precondition(bench_open(path.path, capacity, matched ? 1 : 0, probe ? 1 : 0, &h) == 0)
    handle = h!
  }

  deinit { precondition(bench_close(handle) == 0) }

  func add(_ copy: Copy) {
    var flavors = [Flavor]()
    // Nest borrows so even inline Data remains valid through the call.
    func send(_ index: Int) {
      if index == copy.contents.count {
        var bytes = 0
        borrowed(Data((copy.application ?? "").utf8)) { app in
          let ms = Int64(copy.lastCopiedAt.timeIntervalSince1970 * 1000)
          precondition(bench_add(handle, flavors, flavors.count, app, ms, &bytes) == 0)
        }
        copied += bytes
        parts += flavors.count
        return
      }
      let payload = copy.contents[index]
      let type = payload.type == "public.utf8-plain-text" ? "text/plain" : payload.type
      borrowed(Data(type.utf8)) { kind in
        borrowed(payload.value!) { data in
          flavors.append(Flavor(kind: kind, data: data))
          send(index + 1)
        }
      }
    }
    send(0)
  }

  func rows() -> [(Int64, Header)] {
    var rows = Rows()
    precondition(bench_list(handle, &rows) == 0)
    defer { precondition(bench_free_rows(rows) == 0) }
    return UnsafeBufferPointer(start: rows.ptr, count: rows.len).map { row in
      (row.id, Header(title: string(row.title)!, application: string(row.app), pin: string(row.pin),
                      first: Date(timeIntervalSince1970: Double(row.first) / 1000),
                      last: Date(timeIntervalSince1970: Double(row.last) / 1000),
                      count: Int(row.copies), remote: row.remote != 0, rich: row.rich != 0))
    }
  }

  func fetch(_ id: Int64) -> [Payload] {
    var result = Flavors()
    precondition(bench_fetch(handle, id, &result) == 0)
    defer { precondition(bench_free_contents(result) == 0) }
    return UnsafeBufferPointer(start: result.ptr, count: result.len).map { part in
      let type = String(decoding: UnsafeBufferPointer(start: part.kind.ptr, count: part.kind.len), as: UTF8.self)
      let value = Data(bytes: part.data.ptr!, count: part.data.len)
      copied += value.count
      parts += 1
      return Payload(type: type == "text/plain" ? "public.utf8-plain-text" : type, value: value)
    }
  }
}
#endif

private func image(_ index: Int, _ mib: Int) -> Copy {
  let date = Date(timeIntervalSince1970: Double(index))
  let data = Data(repeating: UInt8(truncatingIfNeeded: index), count: mib << 20)
  return Copy(title: "", application: "app", firstCopiedAt: date, lastCopiedAt: date,
              numberOfCopies: 1, pin: nil, contents: [Payload(type: "image/png", value: data)])
}

private func again(_ copy: Copy, at time: Int) -> Copy {
  Copy(title: copy.title, application: copy.application, firstCopiedAt: copy.firstCopiedAt,
       lastCopiedAt: Date(timeIntervalSince1970: Double(time)), numberOfCopies: copy.numberOfCopies + 1,
       pin: copy.pin, contents: copy.contents)
}

private func pragma(_ db: OpaquePointer, _ name: String) -> String {
  var stmt: OpaquePointer?
  precondition(sqlite3_prepare_v2(db, "PRAGMA " + name, -1, &stmt, nil) == SQLITE_OK)
  defer { sqlite3_finalize(stmt) }
  precondition(sqlite3_step(stmt) == SQLITE_ROW)
  return String(cString: sqlite3_column_text(stmt, 0))
}

@MainActor
private enum Store {
  case model(ModelStore, split: Bool)
  case sql(SQLiteStore)
  #if BRIDGE
  case rust(Core)
  #endif

  init(_ path: URL, _ mode: String, _ capacity: Int, probe: Bool = false) throws {
    switch mode {
    case "split", "single": self = .model(try ModelStore(path), split: mode == "split")
    case "sqlite": self = .sql(SQLiteStore(path))
    #if BRIDGE
    case "core", "matched": self = .rust(Core(path, capacity: capacity, matched: mode == "matched", probe: probe))
    #endif
    default: fatalError(mode)
    }
  }

  func seed(_ copies: [Copy]) throws {
    switch self {
    case .model(let m, _): try m.seed(copies)
    case .sql(let s):
      s.execute("BEGIN")
      for (i, copy) in copies.enumerated() { try s.replace(i, with: copy) }
      s.execute("COMMIT")
    #if BRIDGE
    case .rust(let r): copies.forEach(r.add)
    #endif
    }
  }

  func add(_ copy: Copy, slot: Int) throws {
    switch self {
    case .model(let m, let split):
      if copy.numberOfCopies == 1 {
        try m.replace(slot, with: copy, separateSaves: split)
        return
      }
      let old = m.slots[slot]
      if copy.contents.first?.type == "image/png" {
        // History.store transfers the existing image relationship on a repeat.
        let new = Entry(copy)
        m.context.insert(new)
        new.contents.forEach(m.context.delete)
        new.contents = old.contents
        old.contents = []
        m.context.delete(old)
        m.slots[slot] = new
      } else {
        old.lastCopiedAt = copy.lastCopiedAt
        old.numberOfCopies += 1
      }
      m.context.processPendingChanges()
      try m.context.save()
    case .sql(let s): try s.replace(slot, with: copy)
    #if BRIDGE
    case .rust(let r): r.add(copy)
    #endif
    }
  }

  func read(prefetch: Bool = false) throws -> [Copy] {
    switch self {
    case .model(let m, _): return try m.read(prefetch: prefetch)
    case .sql(let s): return try s.read()
    #if BRIDGE
    case .rust(let r):
      return r.rows().map { id, h in
        Copy(title: h.title, application: h.application, firstCopiedAt: h.first, lastCopiedAt: h.last,
             numberOfCopies: h.count, pin: h.pin, contents: r.fetch(id))
      }
    #endif
    }
  }

  func list() throws -> [Header] {
    switch self {
    case .model(let m, _): return try m.headers(prefetch: false).sorted { $0.last > $1.last }
    case .sql(let s): return s.headers().sorted { $0.last > $1.last }
    #if BRIDGE
    case .rust(let r): return r.rows().map(\.1)
    #endif
    }
  }

  func prepare() throws -> () throws -> [Payload] {
    switch self {
    case .model(let m, _):
      m.slots = try m.context.fetch(FetchDescriptor<Entry>(sortBy: [SortDescriptor(\.firstCopiedAt)]))
      return { m.slots.last!.copy.contents }
    case .sql(let s):
      return {
        var stmt: OpaquePointer?
        precondition(sqlite3_prepare_v2(s.database, "SELECT payload FROM history ORDER BY slot DESC LIMIT 1",
                                        -1, &stmt, nil) == SQLITE_OK)
        defer { sqlite3_finalize(stmt) }
        precondition(sqlite3_step(stmt) == SQLITE_ROW)
        let bytes = Data(bytes: sqlite3_column_blob(stmt, 0), count: Int(sqlite3_column_bytes(stmt, 0)))
        return try PropertyListDecoder().decode(Copy.self, from: bytes).contents
      }
    #if BRIDGE
    case .rust(let r):
      let id = r.rows().first!.0
      return { r.fetch(id) }
    #endif
    }
  }

  func reportCopies() {
    #if BRIDGE
    if case .rust(let r) = self {
      print("copies", r.parts, r.copied)
      r.copied = 0
      r.parts = 0
    }
    #endif
  }
}

private func checkCopies(_ actual: [Copy], _ expected: [Copy], unordered: Bool) {
  precondition(actual.count == expected.count)
  let byFirst = Dictionary(uniqueKeysWithValues: actual.map { ($0.firstCopiedAt, $0) })
  for var copy in expected {
    var stored = byFirst[copy.firstCopiedAt]!
    if unordered {
      copy.contents.sort { $0.type < $1.type }
      stored.contents.sort { $0.type < $1.type }
    }
    precondition(stored == copy)
  }
}

@MainActor
func runStorageTrial() throws {
  let args = CommandLine.arguments
  let mode = args[1], task = args[2], action = args[3]
  let path = URL(filePath: args[4]).appending(path: "store.sqlite")
  let capacity = task == "999" || task == "list" ? 999 : 200
  let model = mode == "split" || mode == "single"
  func open() throws -> Store { try Store(path, mode, capacity, probe: action == "probe") }
  func seed(_ i: Int) -> Copy {
    if task == "list", i < 100 { return image(i, 4) }
    if ["repeat16", "paste"].contains(task), i == capacity - 1 { return image(i, 16) }
    return Copy.sample(i)
  }
  if action == "probe" || action == "seed" {
    let store = try open()
    try store.seed((0..<(action == "probe" ? 1 : capacity)).map(seed))
    if action == "probe" {
      if case .sql(let s) = store {
        print(String(cString: sqlite3_libversion()), pragma(s.database, "journal_mode"),
              pragma(s.database, "synchronous"), pragma(s.database, "fullfsync"))
      } else if model {
        var db: OpaquePointer?
        precondition(sqlite3_open_v2(path.path, &db, SQLITE_OPEN_READONLY, nil) == SQLITE_OK)
        print("journal only (independent connection)", pragma(db!, "journal_mode"))
        sqlite3_close(db)
      }
    }
    return
  }

  func measure(_ name: String, _ operation: () throws -> Void) throws {
    var sample = Samples()
    try sample.time(operation)
    var usage = rusage()
    precondition(getrusage(RUSAGE_SELF, &usage) == 0)
    print("time", name, sample.elapsed[0], sample.cpu[0], usage.ru_maxrss)
  }
  if task == "list" {
    if action == "verify" {
      let actual = try open().read().sorted { $0.firstCopiedAt < $1.firstCopiedAt }
      precondition(actual.count == capacity)
      for (i, copy) in actual.enumerated() { checkCopies([copy], [seed(i)], unordered: model) }
    } else {
      var rows = [Header]()
      var store: Store?
      try measure(task) {
        store = try open()
        rows = try store!.list()
      }
      store!.reportCopies()
      let expected = (0..<capacity).reversed().map { Header.from($0 < 100 ? image($0, 0) : seed($0)) }
      precondition(rows == expected)
    }
    return
  }

  if ["200", "999", "1MiB"].contains(task) {
    var expected = (0..<capacity).map(seed)
    for op in task == "1MiB" ? ["insert"] : ["insert", "repeat", "read"] {
      if op == "read" {
        for _ in 0..<21 {
          try autoreleasepool {
            var store: Store?
            var actual = [Copy]()
            try measure(op) {
              store = try open()
              actual = try store!.read(prefetch: true)
            }
            store!.reportCopies()
            checkCopies(actual, expected, unordered: model)
          }
        }
        continue
      }
      try autoreleasepool {
        let store = try open()
        _ = try store.prepare()
        if case .model(let m, _) = store {
          // A reopened fetch is ordered by date, while slot IDs survive replacement.
          let slots = Dictionary(uniqueKeysWithValues: m.slots.map { ($0.firstCopiedAt, $0) })
          m.slots = expected.map { slots[$0.firstCopiedAt]! }
        }
        for i in 0..<36 {
          let copy = op == "insert" ? Copy.sample(capacity + i, large: task == "1MiB")
            : again(expected[i], at: capacity + 36 + i)
          if i < 3 {
            try store.add(copy, slot: i)
          } else {
            try measure(op) { try store.add(copy, slot: i) }
          }
          if i == 2 { store.reportCopies() }
          expected[i] = copy
        }
        store.reportCopies()
      }
      try autoreleasepool { try checkCopies(open().read(), expected, unordered: model) }
    }
    return
  }

  var expected = (0..<capacity).map { Copy.sample($0) }
  try autoreleasepool {
    let store = try open()
    let fetch = try store.prepare()
    if task == "paste" {
      var parts = [Payload]()
      try measure(task) { parts = try fetch() }
      expected[capacity - 1] = seed(capacity - 1)
      precondition(parts == expected.last!.contents)
    } else {
      let slot = task == "repeat16" ? capacity - 1 : 0
      let copy = task == "repeat16" ? again(seed(slot), at: capacity) : image(capacity, Int(task)!)
      try measure(task) { try store.add(copy, slot: slot) }
      expected[slot] = copy
    }
    store.reportCopies()
  }
  try checkCopies(open().read(), expected, unordered: model)
}
