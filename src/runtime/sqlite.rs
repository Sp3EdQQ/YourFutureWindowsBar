//! Port of `src/runtime/sqlite.ts`: read-only SQLite queries, through the SQLite that ships with
//! Windows (winsqlite3.dll), so the dock needs no database library of its own.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::sync::OnceLock;

use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::core::{PCSTR, w};

type Open = unsafe extern "system" fn(*const c_char, *mut *mut c_void, c_int, *const c_char) -> c_int;
type Prepare =
    unsafe extern "system" fn(*mut c_void, *const c_char, c_int, *mut *mut c_void, *mut *const c_char) -> c_int;
type Step = unsafe extern "system" fn(*mut c_void) -> c_int;
type ColumnCount = unsafe extern "system" fn(*mut c_void) -> c_int;
type ColumnText = unsafe extern "system" fn(*mut c_void, c_int) -> *const u8;
type ColumnBytes = unsafe extern "system" fn(*mut c_void, c_int) -> c_int;
type Finalize = unsafe extern "system" fn(*mut c_void) -> c_int;
type Close = unsafe extern "system" fn(*mut c_void) -> c_int;
type ErrMsg = unsafe extern "system" fn(*mut c_void) -> *const c_char;
type BusyTimeout = unsafe extern "system" fn(*mut c_void, c_int) -> c_int;

struct Api {
    open: Open,
    prepare: Prepare,
    step: Step,
    column_count: ColumnCount,
    column_text: ColumnText,
    column_bytes: ColumnBytes,
    finalize: Finalize,
    close: Close,
    errmsg: ErrMsg,
    busy_timeout: BusyTimeout,
}

fn api() -> Option<&'static Api> {
    static API: OnceLock<Option<Api>> = OnceLock::new();
    API.get_or_init(|| unsafe {
        let lib = LoadLibraryW(w!("winsqlite3.dll")).ok()?;
        macro_rules! f {
            ($name:literal, $ty:ty) => {
                std::mem::transmute::<unsafe extern "system" fn() -> isize, $ty>(GetProcAddress(
                    lib,
                    PCSTR(concat!($name, "\0").as_ptr()),
                )?)
            };
        }
        Some(Api {
            open: f!("sqlite3_open_v2", Open),
            prepare: f!("sqlite3_prepare_v2", Prepare),
            step: f!("sqlite3_step", Step),
            column_count: f!("sqlite3_column_count", ColumnCount),
            column_text: f!("sqlite3_column_text", ColumnText),
            column_bytes: f!("sqlite3_column_bytes", ColumnBytes),
            finalize: f!("sqlite3_finalize", Finalize),
            close: f!("sqlite3_close", Close),
            errmsg: f!("sqlite3_errmsg", ErrMsg),
            busy_timeout: f!("sqlite3_busy_timeout", BusyTimeout),
        })
    })
    .as_ref()
}

const SQLITE_OPEN_READONLY: c_int = 0x1;
const SQLITE_ROW: c_int = 100;
const SQLITE_DONE: c_int = 101;

/// A database opened read-only.
pub struct ReadonlyDatabase {
    db: *mut c_void,
}

impl ReadonlyDatabase {
    pub fn open(path: &str) -> Result<ReadonlyDatabase, String> {
        let api = api().ok_or("winsqlite3.dll is not available")?;
        let c = CString::new(path).map_err(|e| e.to_string())?;
        let mut db = std::ptr::null_mut();
        let rc = unsafe { (api.open)(c.as_ptr(), &mut db, SQLITE_OPEN_READONLY, std::ptr::null()) };
        let this = ReadonlyDatabase { db };
        if rc != 0 {
            return Err(this.error());
        }
        unsafe { (api.busy_timeout)(db, 200) };
        Ok(this)
    }

    fn error(&self) -> String {
        let Some(api) = api() else { return String::new() };
        if self.db.is_null() {
            return "out of memory".into();
        }
        unsafe { CStr::from_ptr((api.errmsg)(self.db)) }
            .to_string_lossy()
            .into_owned()
    }

    /// Every row of `sql`, each column as text ("" for NULL).
    pub fn all(&self, sql: &str) -> Result<Vec<Vec<String>>, String> {
        let api = api().ok_or("winsqlite3.dll is not available")?;
        let c = CString::new(sql).map_err(|e| e.to_string())?;
        let mut stmt = std::ptr::null_mut();
        if unsafe { (api.prepare)(self.db, c.as_ptr(), -1, &mut stmt, std::ptr::null_mut()) } != 0 {
            return Err(self.error());
        }
        let mut rows = Vec::new();
        let result = loop {
            match unsafe { (api.step)(stmt) } {
                SQLITE_ROW => {
                    let n = unsafe { (api.column_count)(stmt) };
                    let row = (0..n)
                        .map(|i| unsafe {
                            let p = (api.column_text)(stmt, i);
                            let len = (api.column_bytes)(stmt, i).max(0) as usize;
                            if p.is_null() {
                                String::new()
                            } else {
                                String::from_utf8_lossy(std::slice::from_raw_parts(p, len)).into_owned()
                            }
                        })
                        .collect();
                    rows.push(row);
                }
                SQLITE_DONE => break Ok(rows),
                _ => break Err(self.error()),
            }
        };
        unsafe { (api.finalize)(stmt) };
        result
    }
}

impl Drop for ReadonlyDatabase {
    fn drop(&mut self) {
        if let Some(api) = api()
            && !self.db.is_null()
        {
            unsafe { (api.close)(self.db) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_database() {
        let dir = std::env::temp_dir().join(format!("wbrs-sqlite-{}", std::process::id()));
        // An empty file is a valid, empty database.
        std::fs::write(&dir, b"").unwrap();
        let db = ReadonlyDatabase::open(dir.to_str().unwrap()).unwrap();
        let rows = db.all("select 1 + 1, 'a' || 'b', null").unwrap();
        assert_eq!(rows, vec![vec!["2".to_string(), "ab".into(), String::new()]]);
        assert!(db.all("select * from missing").is_err());
        drop(db);
        let _ = std::fs::remove_file(dir);
    }
}
