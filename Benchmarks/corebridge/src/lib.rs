//! Only for the synthetic inputs in Storage.swift. See bridge.h for pointer lifetimes.
use clippy_core::{Content, History, Result, Settings};
use rusqlite::{auto_extension as ax, ffi, Connection};
use std::{
    cell::Cell,
    ffi::{c_char, CStr},
    panic::{catch_unwind, AssertUnwindSafe},
    path::Path,
    ptr, slice, str,
};

fn status(f: impl FnOnce() -> Result<()>) -> i32 {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(Ok(())) => 0,
        Ok(Err(e)) => {
            eprintln!("{e}");
            1
        }
        Err(_) => 2,
    }
}

// This executable opens only one History at a time. Capture its actual connection
// during open, never a second connection with different per-connection defaults.
thread_local! {
    static HANDLE: Cell<*mut ffi::sqlite3> = const { Cell::new(ptr::null_mut()) };
}

unsafe extern "C" fn capture(
    db: *mut ffi::sqlite3,
    _: *mut *mut c_char,
    _: *const ffi::sqlite3_api_routines,
) -> i32 {
    status(|| {
        HANDLE.set(db);
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn bench_open(
    path: *const c_char,
    size: usize,
    matched: i32,
    probe: i32,
    out: *mut *mut History,
) -> i32 {
    status(|| {
        let path = Path::new(CStr::from_ptr(path).to_str()?);
        ax::register_auto_extension(capture)?;
        let result = History::open(
            path,
            Settings {
                size,
                ..Settings::default()
            },
        );
        ax::cancel_auto_extension(capture);
        let history = result?;
        let raw = HANDLE.replace(ptr::null_mut());
        if raw.is_null() {
            return Err("missing SQLite connection".into());
        }
        // Non-owning wrapper, dropped before returning History. The initial
        // open/empty schema creation always uses the shipped defaults.
        let db = Connection::from_handle(raw)?;
        if matched != 0 {
            db.execute_batch("PRAGMA synchronous=FULL; PRAGMA fullfsync=ON;")?;
        }
        if probe != 0 {
            let journal: String = db.pragma_query_value(None, "journal_mode", |r| r.get(0))?;
            let number = |name| db.pragma_query_value(None, name, |r| r.get::<_, i32>(0));
            println!(
                "SQLite {} {} synchronous={} fullfsync={}",
                rusqlite::version(),
                journal,
                number("synchronous")?,
                number("fullfsync")?
            );
        }
        drop(db);
        out.write(Box::into_raw(Box::new(history)));
        Ok(())
    })
}

#[repr(C)]
pub struct Bytes {
    ptr: *const u8,
    len: usize,
}

impl Bytes {
    unsafe fn read(&self) -> &[u8] {
        if self.len == 0 {
            &[]
        } else {
            slice::from_raw_parts(self.ptr, self.len)
        }
    }
    fn view(s: &[u8]) -> Self {
        Self {
            ptr: s.as_ptr(),
            len: s.len(),
        }
    }
}

#[repr(C)]
pub struct Flavor {
    kind: Bytes,
    data: Bytes,
}

#[no_mangle]
pub unsafe extern "C" fn bench_add(
    h: *mut History,
    parts: *const Flavor,
    n: usize,
    app: Bytes,
    ms: i64,
    copied: *mut usize,
) -> i32 {
    status(|| {
        if n == 0 {
            return Err("empty clip".into());
        }
        let mut contents = Vec::with_capacity(n);
        let mut total = 0;
        for p in slice::from_raw_parts(parts, n) {
            let data = p.data.read().to_vec();
            total += data.len();
            contents.push(Content {
                kind: str::from_utf8(p.kind.read())?.to_owned(),
                data,
            });
        }
        let app = str::from_utf8(app.read())?;
        (*h).add(contents, (!app.is_empty()).then_some(app), ms)?
            .ok_or("ignored")?;
        copied.write(total);
        Ok(())
    })
}

// Fixed inline UTF-8 fields keep this synthetic projection in one allocation.
// Reject out-of-domain values instead of truncating them.
fn field<const N: usize>(s: Option<&str>) -> Result<[u8; N]> {
    let mut bytes = [0; N];
    if let Some(s) = s {
        if s.len() >= N || s.as_bytes().contains(&0) {
            return Err("invalid fixture string".into());
        }
        bytes[..s.len()].copy_from_slice(s.as_bytes());
    } else {
        bytes[0] = 255;
    }
    Ok(bytes)
}

#[repr(C)]
pub struct Row {
    id: i64,
    first: i64,
    last: i64,
    copies: i64,
    title: [u8; 64],
    app: [u8; 16],
    pin: [u8; 8],
    remote: u8,
    rich: u8,
}

#[repr(C)]
pub struct Rows {
    ptr: *mut Row,
    len: usize,
}

#[no_mangle]
pub unsafe extern "C" fn bench_list(h: *const History, out: *mut Rows) -> i32 {
    status(|| {
        let mut rows = Vec::with_capacity((*h).unpinned().len());
        for item in (*h).pinned().iter().chain((*h).unpinned()) {
            rows.push(Row {
                id: item.id,
                first: item.first_copied_at,
                last: item.last_copied_at,
                copies: item.number_of_copies.into(),
                title: field(Some(&item.title))?,
                app: field(item.application.as_deref())?,
                pin: field(item.pin.as_deref())?,
                remote: item
                    .kinds
                    .iter()
                    .any(|k| k == "com.apple.is-remote-clipboard") as u8,
                rich: item
                    .kinds
                    .iter()
                    .any(|k| matches!(k.as_str(), "text/rtf" | "text/html"))
                    as u8,
            });
        }
        let len = rows.len();
        out.write(Rows {
            ptr: Box::into_raw(rows.into_boxed_slice()).cast(),
            len,
        });
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn bench_free_rows(rows: Rows) -> i32 {
    status(|| {
        drop(Box::from_raw(ptr::slice_from_raw_parts_mut(
            rows.ptr, rows.len,
        )));
        Ok(())
    })
}

pub struct Owner {
    contents: Vec<Content>,
    parts: Vec<Flavor>,
}

#[repr(C)]
pub struct Flavors {
    ptr: *const Flavor,
    len: usize,
    owner: *mut Owner,
}

#[no_mangle]
pub unsafe extern "C" fn bench_fetch(h: *const History, id: i64, out: *mut Flavors) -> i32 {
    status(|| {
        let mut owner = Box::new(Owner {
            contents: (*h).contents(id)?,
            parts: vec![],
        });
        if owner.contents.is_empty() {
            return Err("missing item".into());
        }
        for c in &owner.contents {
            owner.parts.push(Flavor {
                kind: Bytes::view(c.kind.as_bytes()),
                data: Bytes::view(&c.data),
            });
        }
        out.write(Flavors {
            ptr: owner.parts.as_ptr(),
            len: owner.parts.len(),
            owner: Box::into_raw(owner),
        });
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn bench_free_contents(parts: Flavors) -> i32 {
    status(|| {
        drop(Box::from_raw(parts.owner));
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn bench_close(h: *mut History) -> i32 {
    status(|| {
        drop(Box::from_raw(h));
        Ok(())
    })
}
