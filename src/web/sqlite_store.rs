use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::path::Path;
use std::ptr;
use std::sync::{Mutex, MutexGuard, OnceLock};
use windows::core::{s, w};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
};

const SQLITE_OK: c_int = 0;
const SQLITE_ROW: c_int = 100;
const SQLITE_DONE: c_int = 101;
const SQLITE_NULL: c_int = 5;

const SQLITE_OPEN_READWRITE: c_int = 0x0000_0002;
const SQLITE_OPEN_CREATE: c_int = 0x0000_0004;
const SQLITE_OPEN_FULLMUTEX: c_int = 0x0001_0000;

const SQLITE_TRANSIENT: isize = -1;

struct SqliteApi {
    open_v2: unsafe extern "C" fn(*const c_char, *mut *mut c_void, c_int, *const c_char) -> c_int,
    close_v2: unsafe extern "C" fn(*mut c_void) -> c_int,
    exec: unsafe extern "C" fn(
        *mut c_void,
        *const c_char,
        *const c_void,
        *mut c_void,
        *mut *mut c_char,
    ) -> c_int,
    free: unsafe extern "C" fn(*mut c_void),
    prepare_v2: unsafe extern "C" fn(
        *mut c_void,
        *const c_char,
        c_int,
        *mut *mut c_void,
        *mut *const c_char,
    ) -> c_int,
    step: unsafe extern "C" fn(*mut c_void) -> c_int,
    reset: unsafe extern "C" fn(*mut c_void) -> c_int,
    finalize: unsafe extern "C" fn(*mut c_void) -> c_int,
    bind_text: unsafe extern "C" fn(*mut c_void, c_int, *const c_char, c_int, isize) -> c_int,
    bind_blob: unsafe extern "C" fn(*mut c_void, c_int, *const c_void, c_int, isize) -> c_int,
    bind_int64: unsafe extern "C" fn(*mut c_void, c_int, i64) -> c_int,
    bind_null: unsafe extern "C" fn(*mut c_void, c_int) -> c_int,
    column_text: unsafe extern "C" fn(*mut c_void, c_int) -> *const u8,
    column_blob: unsafe extern "C" fn(*mut c_void, c_int) -> *const u8,
    column_bytes: unsafe extern "C" fn(*mut c_void, c_int) -> c_int,
    column_int64: unsafe extern "C" fn(*mut c_void, c_int) -> i64,
    column_type: unsafe extern "C" fn(*mut c_void, c_int) -> c_int,
    errmsg: unsafe extern "C" fn(*mut c_void) -> *const c_char,
    changes: unsafe extern "C" fn(*mut c_void) -> c_int,
}

static SQLITE_API: OnceLock<Option<SqliteApi>> = OnceLock::new();

fn load_sqlite_api() -> Option<SqliteApi> {
    unsafe {
        let lib = LoadLibraryExW(w!("winsqlite3.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
        macro_rules! sym {
            ($name:literal, $ty:ty) => {
                std::mem::transmute::<unsafe extern "system" fn() -> isize, $ty>(GetProcAddress(
                    lib,
                    s!($name),
                )?)
            };
        }
        Some(SqliteApi {
            open_v2: sym!(
                "sqlite3_open_v2",
                unsafe extern "C" fn(*const c_char, *mut *mut c_void, c_int, *const c_char) -> c_int
            ),
            close_v2: sym!("sqlite3_close_v2", unsafe extern "C" fn(*mut c_void) -> c_int),
            exec: sym!(
                "sqlite3_exec",
                unsafe extern "C" fn(
                    *mut c_void,
                    *const c_char,
                    *const c_void,
                    *mut c_void,
                    *mut *mut c_char,
                ) -> c_int
            ),
            free: sym!("sqlite3_free", unsafe extern "C" fn(*mut c_void)),
            prepare_v2: sym!(
                "sqlite3_prepare_v2",
                unsafe extern "C" fn(
                    *mut c_void,
                    *const c_char,
                    c_int,
                    *mut *mut c_void,
                    *mut *const c_char,
                ) -> c_int
            ),
            step: sym!("sqlite3_step", unsafe extern "C" fn(*mut c_void) -> c_int),
            reset: sym!("sqlite3_reset", unsafe extern "C" fn(*mut c_void) -> c_int),
            finalize: sym!("sqlite3_finalize", unsafe extern "C" fn(*mut c_void) -> c_int),
            bind_text: sym!(
                "sqlite3_bind_text",
                unsafe extern "C" fn(*mut c_void, c_int, *const c_char, c_int, isize) -> c_int
            ),
            bind_blob: sym!(
                "sqlite3_bind_blob",
                unsafe extern "C" fn(*mut c_void, c_int, *const c_void, c_int, isize) -> c_int
            ),
            bind_int64: sym!(
                "sqlite3_bind_int64",
                unsafe extern "C" fn(*mut c_void, c_int, i64) -> c_int
            ),
            bind_null: sym!(
                "sqlite3_bind_null",
                unsafe extern "C" fn(*mut c_void, c_int) -> c_int
            ),
            column_text: sym!(
                "sqlite3_column_text",
                unsafe extern "C" fn(*mut c_void, c_int) -> *const u8
            ),
            column_blob: sym!(
                "sqlite3_column_blob",
                unsafe extern "C" fn(*mut c_void, c_int) -> *const u8
            ),
            column_bytes: sym!(
                "sqlite3_column_bytes",
                unsafe extern "C" fn(*mut c_void, c_int) -> c_int
            ),
            column_int64: sym!(
                "sqlite3_column_int64",
                unsafe extern "C" fn(*mut c_void, c_int) -> i64
            ),
            column_type: sym!(
                "sqlite3_column_type",
                unsafe extern "C" fn(*mut c_void, c_int) -> c_int
            ),
            errmsg: sym!(
                "sqlite3_errmsg",
                unsafe extern "C" fn(*mut c_void) -> *const c_char
            ),
            changes: sym!("sqlite3_changes", unsafe extern "C" fn(*mut c_void) -> c_int),
        })
    }
}

fn sqlite_api() -> Option<&'static SqliteApi> {
    SQLITE_API.get_or_init(load_sqlite_api).as_ref()
}

fn errmsg_from_raw(api: &SqliteApi, db: *mut c_void, rc: c_int, op: &str) -> String {
    if !db.is_null() {
        let ptr = unsafe { (api.errmsg)(db) };
        if !ptr.is_null() {
            let msg = unsafe { CStr::from_ptr(ptr) }.to_string_lossy();
            return format!("sqlite {op} failed (rc={rc}): {msg}");
        }
    }
    format!("sqlite {op} failed (rc={rc})")
}

fn lock_db(mutex: &Mutex<SqliteDb>) -> Result<MutexGuard<'_, SqliteDb>, String> {
    mutex
        .lock()
        .map_err(|_| "sqlite database mutex poisoned".to_string())
}

#[allow(dead_code)]
pub fn is_available() -> bool {
    sqlite_api().is_some()
}

#[allow(dead_code)]
pub struct SqliteDb {
    api: &'static SqliteApi,
    raw: *mut c_void,
}

// Opened with SQLITE_OPEN_FULLMUTEX (serialized mode), so moving across threads is safe.
unsafe impl Send for SqliteDb {}

struct TxGuard<'a> {
    db: &'a SqliteDb,
    committed: bool,
}

impl Drop for TxGuard<'_> {
    fn drop(&mut self) {
        if !self.committed {
            let _ = self.db.exec("ROLLBACK");
        }
    }
}

#[allow(dead_code)]
impl SqliteDb {
    fn open_raw(target: &str, enable_wal: bool) -> Result<Self, String> {
        let api = sqlite_api().ok_or_else(|| "winsqlite3.dll is not available".to_string())?;
        let c_target = CString::new(target)
            .map_err(|_| "sqlite path contains an interior NUL byte".to_string())?;
        let flags = SQLITE_OPEN_READWRITE | SQLITE_OPEN_CREATE | SQLITE_OPEN_FULLMUTEX;
        let mut raw = ptr::null_mut();
        let rc = unsafe { (api.open_v2)(c_target.as_ptr(), &mut raw, flags, ptr::null()) };
        if rc != SQLITE_OK {
            let err = errmsg_from_raw(api, raw, rc, "open_v2");
            if !raw.is_null() {
                unsafe {
                    (api.close_v2)(raw);
                }
            }
            return Err(err);
        }
        if raw.is_null() {
            return Err("sqlite3_open_v2 returned a null database handle".to_string());
        }
        let db = Self { api, raw };
        let pragmas = if enable_wal {
            "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA busy_timeout=3000;"
        } else {
            "PRAGMA synchronous=NORMAL; PRAGMA busy_timeout=3000;"
        };
        db.exec(pragmas)?;
        Ok(db)
    }

    pub fn open(path: &Path) -> Result<Self, String> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("failed to create sqlite directory {}: {e}", parent.display()))?;
            }
        }
        let utf8 = path
            .to_str()
            .ok_or_else(|| format!("sqlite path is not valid UTF-8: {}", path.display()))?;
        Self::open_raw(utf8, true)
    }

    pub fn open_in_memory() -> Result<Self, String> {
        Self::open_raw(":memory:", false)
    }

    pub fn exec(&self, sql: &str) -> Result<(), String> {
        let c_sql = CString::new(sql)
            .map_err(|_| "sqlite exec SQL contains an interior NUL byte".to_string())?;
        let mut errmsg: *mut c_char = ptr::null_mut();
        let rc = unsafe {
            (self.api.exec)(
                self.raw,
                c_sql.as_ptr(),
                ptr::null(),
                ptr::null_mut(),
                &mut errmsg,
            )
        };
        if rc != SQLITE_OK {
            let msg = if !errmsg.is_null() {
                let text = unsafe { CStr::from_ptr(errmsg) }.to_string_lossy().into_owned();
                unsafe {
                    (self.api.free)(errmsg as *mut c_void);
                }
                format!("sqlite exec failed (rc={rc}): {text}")
            } else {
                errmsg_from_raw(self.api, self.raw, rc, "exec")
            };
            return Err(msg);
        }
        if !errmsg.is_null() {
            unsafe {
                (self.api.free)(errmsg as *mut c_void);
            }
        }
        Ok(())
    }

    pub fn prepare(&self, sql: &str) -> Result<SqliteStmt<'_>, String> {
        let c_sql = CString::new(sql)
            .map_err(|_| "sqlite prepare SQL contains an interior NUL byte".to_string())?;
        let mut stmt = ptr::null_mut();
        let rc = unsafe {
            (self.api.prepare_v2)(self.raw, c_sql.as_ptr(), -1, &mut stmt, ptr::null_mut())
        };
        if rc != SQLITE_OK {
            return Err(errmsg_from_raw(self.api, self.raw, rc, "prepare_v2"));
        }
        if stmt.is_null() {
            return Err("sqlite3_prepare_v2 returned an empty statement".to_string());
        }
        Ok(SqliteStmt { db: self, raw: stmt })
    }

    pub fn with_tx<T>(&self, f: impl FnOnce(&Self) -> Result<T, String>) -> Result<T, String> {
        self.exec("BEGIN IMMEDIATE")?;
        let mut guard = TxGuard {
            db: self,
            committed: false,
        };
        let out = f(self)?;
        self.exec("COMMIT")?;
        guard.committed = true;
        Ok(out)
    }

    pub fn changes(&self) -> usize {
        let n = unsafe { (self.api.changes)(self.raw) };
        n.max(0) as usize
    }

    fn last_error(&self, rc: c_int, op: &str) -> String {
        errmsg_from_raw(self.api, self.raw, rc, op)
    }
}

impl Drop for SqliteDb {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe {
                (self.api.close_v2)(self.raw);
            }
            self.raw = ptr::null_mut();
        }
    }
}

#[allow(dead_code)]
pub struct SqliteStmt<'db> {
    db: &'db SqliteDb,
    raw: *mut c_void,
}

#[allow(dead_code)]
impl SqliteStmt<'_> {
    pub fn bind_text(&mut self, idx: i32, val: &str) -> Result<(), String> {
        if val.len() > c_int::MAX as usize {
            return Err("sqlite bind_text value exceeds maximum C int length".to_string());
        }
        // Pass a valid non-null pointer when length is 0 so SQLite binds "" instead of NULL.
        let ptr = if val.is_empty() {
            b"\0".as_ptr() as *const c_char
        } else {
            val.as_ptr() as *const c_char
        };
        let rc = unsafe {
            (self.db.api.bind_text)(
                self.raw,
                idx as c_int,
                ptr,
                val.len() as c_int,
                SQLITE_TRANSIENT,
            )
        };
        if rc != SQLITE_OK {
            return Err(self.db.last_error(rc, "bind_text"));
        }
        Ok(())
    }

    pub fn bind_opt_text(&mut self, idx: i32, val: Option<&str>) -> Result<(), String> {
        match val {
            Some(s) => self.bind_text(idx, s),
            None => self.bind_null(idx),
        }
    }

    pub fn bind_blob(&mut self, idx: i32, val: &[u8]) -> Result<(), String> {
        if val.len() > c_int::MAX as usize {
            return Err("sqlite bind_blob value exceeds maximum C int length".to_string());
        }
        // Pass a valid non-null pointer when length is 0 so SQLite binds an empty blob instead of NULL.
        let ptr = if val.is_empty() {
            b"\0".as_ptr() as *const c_void
        } else {
            val.as_ptr() as *const c_void
        };
        let rc = unsafe {
            (self.db.api.bind_blob)(
                self.raw,
                idx as c_int,
                ptr,
                val.len() as c_int,
                SQLITE_TRANSIENT,
            )
        };
        if rc != SQLITE_OK {
            return Err(self.db.last_error(rc, "bind_blob"));
        }
        Ok(())
    }

    pub fn bind_i64(&mut self, idx: i32, val: i64) -> Result<(), String> {
        let rc = unsafe { (self.db.api.bind_int64)(self.raw, idx as c_int, val) };
        if rc != SQLITE_OK {
            return Err(self.db.last_error(rc, "bind_int64"));
        }
        Ok(())
    }

    pub fn bind_opt_i64(&mut self, idx: i32, val: Option<i64>) -> Result<(), String> {
        match val {
            Some(v) => self.bind_i64(idx, v),
            None => self.bind_null(idx),
        }
    }

    pub fn bind_null(&mut self, idx: i32) -> Result<(), String> {
        let rc = unsafe { (self.db.api.bind_null)(self.raw, idx as c_int) };
        if rc != SQLITE_OK {
            return Err(self.db.last_error(rc, "bind_null"));
        }
        Ok(())
    }

    pub fn step(&mut self) -> Result<bool, String> {
        let rc = unsafe { (self.db.api.step)(self.raw) };
        match rc {
            SQLITE_ROW => Ok(true),
            SQLITE_DONE => Ok(false),
            _ => Err(self.db.last_error(rc, "step")),
        }
    }

    pub fn reset(&mut self) -> Result<(), String> {
        let rc = unsafe { (self.db.api.reset)(self.raw) };
        if rc != SQLITE_OK {
            return Err(self.db.last_error(rc, "reset"));
        }
        Ok(())
    }

    pub fn col_text(&self, col: i32) -> String {
        let ptr = unsafe { (self.db.api.column_text)(self.raw, col as c_int) };
        let len = unsafe { (self.db.api.column_bytes)(self.raw, col as c_int) };
        if ptr.is_null() || len <= 0 {
            return String::new();
        }
        let bytes = unsafe { std::slice::from_raw_parts(ptr, len as usize) };
        String::from_utf8_lossy(bytes).into_owned()
    }

    pub fn col_opt_text(&self, col: i32) -> Option<String> {
        let ty = unsafe { (self.db.api.column_type)(self.raw, col as c_int) };
        if ty == SQLITE_NULL {
            None
        } else {
            Some(self.col_text(col))
        }
    }

    pub fn col_blob(&self, col: i32) -> Vec<u8> {
        let ptr = unsafe { (self.db.api.column_blob)(self.raw, col as c_int) };
        let len = unsafe { (self.db.api.column_bytes)(self.raw, col as c_int) };
        if ptr.is_null() || len <= 0 {
            return Vec::new();
        }
        unsafe { std::slice::from_raw_parts(ptr, len as usize) }.to_vec()
    }

    pub fn col_i64(&self, col: i32) -> i64 {
        unsafe { (self.db.api.column_int64)(self.raw, col as c_int) }
    }

    pub fn col_opt_i64(&self, col: i32) -> Option<i64> {
        let ty = unsafe { (self.db.api.column_type)(self.raw, col as c_int) };
        if ty == SQLITE_NULL {
            None
        } else {
            Some(self.col_i64(col))
        }
    }
}

impl Drop for SqliteStmt<'_> {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe {
                (self.db.api.finalize)(self.raw);
            }
            self.raw = ptr::null_mut();
        }
    }
}

#[allow(dead_code)]
pub struct OriginKvDb {
    db: Mutex<SqliteDb>,
}

#[allow(dead_code)]
impl OriginKvDb {
    pub fn open(path: &Path) -> Result<Self, String> {
        let db = SqliteDb::open(path)?;
        db.exec(
            "CREATE TABLE IF NOT EXISTS kv (\
                scope TEXT NOT NULL, \
                key TEXT NOT NULL, \
                val TEXT NOT NULL, \
                PRIMARY KEY (scope, key)\
            );",
        )?;
        Ok(Self { db: Mutex::new(db) })
    }

    pub fn load_all(&self) -> Result<HashMap<String, BTreeMap<String, String>>, String> {
        let db = lock_db(&self.db)?;
        let mut stmt = db.prepare("SELECT scope, key, val FROM kv ORDER BY scope ASC, key ASC")?;
        let mut out: HashMap<String, BTreeMap<String, String>> = HashMap::new();
        while stmt.step()? {
            let scope = stmt.col_text(0);
            let key = stmt.col_text(1);
            let val = stmt.col_text(2);
            out.entry(scope).or_default().insert(key, val);
        }
        Ok(out)
    }

    pub fn set(&self, scope: &str, key: &str, val: &str) -> Result<(), String> {
        let db = lock_db(&self.db)?;
        let mut stmt = db.prepare(
            "INSERT INTO kv (scope, key, val) VALUES (?1, ?2, ?3) \
             ON CONFLICT(scope, key) DO UPDATE SET val = excluded.val",
        )?;
        stmt.bind_text(1, scope)?;
        stmt.bind_text(2, key)?;
        stmt.bind_text(3, val)?;
        stmt.step()?;
        Ok(())
    }

    pub fn set_batch(&self, scope: &str, entries: &[(String, String)]) -> Result<(), String> {
        if entries.is_empty() {
            return Ok(());
        }
        let db = lock_db(&self.db)?;
        db.with_tx(|tx| {
            let mut stmt = tx.prepare(
                "INSERT INTO kv (scope, key, val) VALUES (?1, ?2, ?3) \
                 ON CONFLICT(scope, key) DO UPDATE SET val = excluded.val",
            )?;
            for (k, v) in entries {
                stmt.bind_text(1, scope)?;
                stmt.bind_text(2, k)?;
                stmt.bind_text(3, v)?;
                stmt.step()?;
                stmt.reset()?;
            }
            Ok(())
        })
    }

    pub fn remove(&self, scope: &str, key: &str) -> Result<(), String> {
        let db = lock_db(&self.db)?;
        let mut stmt = db.prepare("DELETE FROM kv WHERE scope = ?1 AND key = ?2")?;
        stmt.bind_text(1, scope)?;
        stmt.bind_text(2, key)?;
        stmt.step()?;
        Ok(())
    }

    pub fn clear_scope(&self, scope: &str) -> Result<(), String> {
        let db = lock_db(&self.db)?;
        let mut stmt = db.prepare("DELETE FROM kv WHERE scope = ?1")?;
        stmt.bind_text(1, scope)?;
        stmt.step()?;
        Ok(())
    }
}

#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CookieRow {
    pub partition: String,
    pub domain: String,
    pub path: String,
    pub name: String,
    pub value: String,
    pub host_only: bool,
    pub secure: bool,
    pub http_only: bool,
    pub same_site: String,
    pub expires_unix: Option<i64>,
}

#[allow(dead_code)]
pub struct CookieDb {
    db: Mutex<SqliteDb>,
}

fn bind_cookie_row(stmt: &mut SqliteStmt<'_>, row: &CookieRow) -> Result<(), String> {
    stmt.bind_text(1, &row.partition)?;
    stmt.bind_text(2, &row.domain)?;
    stmt.bind_text(3, &row.path)?;
    stmt.bind_text(4, &row.name)?;
    stmt.bind_text(5, &row.value)?;
    stmt.bind_i64(6, i64::from(row.host_only))?;
    stmt.bind_i64(7, i64::from(row.secure))?;
    stmt.bind_i64(8, i64::from(row.http_only))?;
    stmt.bind_text(9, &row.same_site)?;
    stmt.bind_opt_i64(10, row.expires_unix)?;
    Ok(())
}

#[allow(dead_code)]
impl CookieDb {
    pub fn open(path: &Path) -> Result<Self, String> {
        let db = SqliteDb::open(path)?;
        db.exec(
            "CREATE TABLE IF NOT EXISTS cookies (\
                partition TEXT NOT NULL, \
                domain TEXT NOT NULL, \
                path TEXT NOT NULL, \
                name TEXT NOT NULL, \
                value TEXT NOT NULL, \
                host_only INTEGER NOT NULL, \
                secure INTEGER NOT NULL, \
                http_only INTEGER NOT NULL, \
                same_site TEXT NOT NULL, \
                expires_unix INTEGER, \
                PRIMARY KEY (partition, domain, path, name)\
            );\
            CREATE INDEX IF NOT EXISTS idx_cookies_expires \
                ON cookies(expires_unix) WHERE expires_unix IS NOT NULL;",
        )?;
        Ok(Self { db: Mutex::new(db) })
    }

    pub fn load_all(&self) -> Result<Vec<CookieRow>, String> {
        let db = lock_db(&self.db)?;
        let mut stmt = db.prepare(
            "SELECT partition, domain, path, name, value, host_only, secure, http_only, same_site, expires_unix \
             FROM cookies",
        )?;
        let mut out = Vec::new();
        while stmt.step()? {
            out.push(CookieRow {
                partition: stmt.col_text(0),
                domain: stmt.col_text(1),
                path: stmt.col_text(2),
                name: stmt.col_text(3),
                value: stmt.col_text(4),
                host_only: stmt.col_i64(5) != 0,
                secure: stmt.col_i64(6) != 0,
                http_only: stmt.col_i64(7) != 0,
                same_site: stmt.col_text(8),
                expires_unix: stmt.col_opt_i64(9),
            });
        }
        Ok(out)
    }

    pub fn replace_all(&self, rows: &[CookieRow]) -> Result<(), String> {
        let db = lock_db(&self.db)?;
        db.with_tx(|tx| {
            tx.exec("DELETE FROM cookies")?;
            if rows.is_empty() {
                return Ok(());
            }
            let mut stmt = tx.prepare(
                "INSERT INTO cookies \
                    (partition, domain, path, name, value, host_only, secure, http_only, same_site, expires_unix) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10) \
                 ON CONFLICT(partition, domain, path, name) DO UPDATE SET \
                    value = excluded.value, \
                    host_only = excluded.host_only, \
                    secure = excluded.secure, \
                    http_only = excluded.http_only, \
                    same_site = excluded.same_site, \
                    expires_unix = excluded.expires_unix",
            )?;
            for row in rows {
                bind_cookie_row(&mut stmt, row)?;
                stmt.step()?;
                stmt.reset()?;
            }
            Ok(())
        })
    }

    pub fn upsert(&self, row: &CookieRow) -> Result<(), String> {
        let db = lock_db(&self.db)?;
        let mut stmt = db.prepare(
            "INSERT INTO cookies \
                (partition, domain, path, name, value, host_only, secure, http_only, same_site, expires_unix) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10) \
             ON CONFLICT(partition, domain, path, name) DO UPDATE SET \
                value = excluded.value, \
                host_only = excluded.host_only, \
                secure = excluded.secure, \
                http_only = excluded.http_only, \
                same_site = excluded.same_site, \
                expires_unix = excluded.expires_unix",
        )?;
        bind_cookie_row(&mut stmt, row)?;
        stmt.step()?;
        Ok(())
    }

    pub fn delete(&self, partition: &str, domain: &str, path: &str, name: &str) -> Result<(), String> {
        let db = lock_db(&self.db)?;
        let mut stmt = db.prepare(
            "DELETE FROM cookies WHERE partition = ?1 AND domain = ?2 AND path = ?3 AND name = ?4",
        )?;
        stmt.bind_text(1, partition)?;
        stmt.bind_text(2, domain)?;
        stmt.bind_text(3, path)?;
        stmt.bind_text(4, name)?;
        stmt.step()?;
        Ok(())
    }

    pub fn purge_expired(&self, now_unix: i64) -> Result<usize, String> {
        let db = lock_db(&self.db)?;
        let mut stmt = db.prepare(
            "DELETE FROM cookies WHERE expires_unix IS NOT NULL AND expires_unix <= ?1",
        )?;
        stmt.bind_i64(1, now_unix)?;
        stmt.step()?;
        Ok(db.changes())
    }
}

#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CachedHttpRow {
    pub partition: String,
    pub url: String,
    pub status: u16,
    pub final_url: String,
    pub headers_json: String,
    pub body: Vec<u8>,
    pub stored_at: i64,
    pub expires_at: i64,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub vary_json: String,
    pub last_access: i64,
    pub byte_len: usize,
}

#[allow(dead_code)]
pub struct PartitionedHttpCacheDb {
    db: Mutex<SqliteDb>,
    max_bytes: usize,
}

fn query_http_cache_total_bytes(db: &SqliteDb) -> Result<usize, String> {
    let mut stmt = db.prepare("SELECT COALESCE(SUM(byte_len), 0) FROM http_cache")?;
    if stmt.step()? {
        Ok(stmt.col_i64(0).max(0) as usize)
    } else {
        Ok(0)
    }
}

#[allow(dead_code)]
impl PartitionedHttpCacheDb {
    pub fn open(path: &Path, max_bytes: usize) -> Result<Self, String> {
        let db = SqliteDb::open(path)?;
        db.exec(
            "CREATE TABLE IF NOT EXISTS http_cache (\
                partition TEXT NOT NULL, \
                url TEXT NOT NULL, \
                status INTEGER NOT NULL, \
                final_url TEXT NOT NULL, \
                headers_json TEXT NOT NULL, \
                body BLOB NOT NULL, \
                stored_at INTEGER NOT NULL, \
                expires_at INTEGER NOT NULL, \
                etag TEXT, \
                last_modified TEXT, \
                vary_json TEXT NOT NULL, \
                last_access INTEGER NOT NULL, \
                byte_len INTEGER NOT NULL, \
                PRIMARY KEY (partition, url)\
            );\
            CREATE INDEX IF NOT EXISTS idx_http_cache_lru ON http_cache(last_access ASC);",
        )?;
        Ok(Self {
            db: Mutex::new(db),
            max_bytes,
        })
    }

    pub fn get(
        &self,
        partition: &str,
        url: &str,
        now_unix: i64,
    ) -> Result<Option<CachedHttpRow>, String> {
        let db = lock_db(&self.db)?;
        let row = {
            let mut stmt = db.prepare(
                "SELECT partition, url, status, final_url, headers_json, body, stored_at, \
                        expires_at, etag, last_modified, vary_json, byte_len \
                 FROM http_cache WHERE partition = ?1 AND url = ?2",
            )?;
            stmt.bind_text(1, partition)?;
            stmt.bind_text(2, url)?;
            if stmt.step()? {
                Some(CachedHttpRow {
                    partition: stmt.col_text(0),
                    url: stmt.col_text(1),
                    status: stmt.col_i64(2).clamp(0, u16::MAX as i64) as u16,
                    final_url: stmt.col_text(3),
                    headers_json: stmt.col_text(4),
                    body: stmt.col_blob(5),
                    stored_at: stmt.col_i64(6),
                    expires_at: stmt.col_i64(7),
                    etag: stmt.col_opt_text(8),
                    last_modified: stmt.col_opt_text(9),
                    vary_json: stmt.col_text(10),
                    last_access: now_unix,
                    byte_len: stmt.col_i64(11).max(0) as usize,
                })
            } else {
                None
            }
        };
        if row.is_some() {
            let mut upd = db.prepare(
                "UPDATE http_cache SET last_access = ?1 WHERE partition = ?2 AND url = ?3",
            )?;
            upd.bind_i64(1, now_unix)?;
            upd.bind_text(2, partition)?;
            upd.bind_text(3, url)?;
            upd.step()?;
        }
        Ok(row)
    }

    pub fn put(&self, row: &CachedHttpRow) -> Result<(), String> {
        let effective_len = if row.byte_len == 0 {
            row.body.len()
        } else {
            row.byte_len
        };
        let byte_len_i64 = i64::try_from(effective_len)
            .map_err(|_| "http_cache byte_len exceeds i64::MAX".to_string())?;
        let db = lock_db(&self.db)?;
        if self.max_bytes == 0 || effective_len > self.max_bytes {
            let mut del = db.prepare("DELETE FROM http_cache WHERE partition = ?1 AND url = ?2")?;
            del.bind_text(1, &row.partition)?;
            del.bind_text(2, &row.url)?;
            del.step()?;
            return Ok(());
        }
        db.with_tx(|tx| {
            {
                let mut stmt = tx.prepare(
                    "INSERT INTO http_cache (\
                        partition, url, status, final_url, headers_json, body, stored_at, \
                        expires_at, etag, last_modified, vary_json, last_access, byte_len\
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13) \
                     ON CONFLICT(partition, url) DO UPDATE SET \
                        status = excluded.status, \
                        final_url = excluded.final_url, \
                        headers_json = excluded.headers_json, \
                        body = excluded.body, \
                        stored_at = excluded.stored_at, \
                        expires_at = excluded.expires_at, \
                        etag = excluded.etag, \
                        last_modified = excluded.last_modified, \
                        vary_json = excluded.vary_json, \
                        last_access = excluded.last_access, \
                        byte_len = excluded.byte_len",
                )?;
                stmt.bind_text(1, &row.partition)?;
                stmt.bind_text(2, &row.url)?;
                stmt.bind_i64(3, i64::from(row.status))?;
                stmt.bind_text(4, &row.final_url)?;
                stmt.bind_text(5, &row.headers_json)?;
                stmt.bind_blob(6, &row.body)?;
                stmt.bind_i64(7, row.stored_at)?;
                stmt.bind_i64(8, row.expires_at)?;
                stmt.bind_opt_text(9, row.etag.as_deref())?;
                stmt.bind_opt_text(10, row.last_modified.as_deref())?;
                stmt.bind_text(11, &row.vary_json)?;
                stmt.bind_i64(12, row.last_access)?;
                stmt.bind_i64(13, byte_len_i64)?;
                stmt.step()?;
            }

            let mut total = query_http_cache_total_bytes(tx)?;
            if total > self.max_bytes {
                let mut victims: Vec<(String, String)> = Vec::new();
                {
                    let mut sel = tx.prepare(
                        "SELECT partition, url, byte_len FROM http_cache \
                         WHERE NOT (partition = ?1 AND url = ?2) \
                         ORDER BY last_access ASC, rowid ASC",
                    )?;
                    sel.bind_text(1, &row.partition)?;
                    sel.bind_text(2, &row.url)?;
                    while total > self.max_bytes && sel.step()? {
                        let p = sel.col_text(0);
                        let u = sel.col_text(1);
                        let sz = sel.col_i64(2).max(0) as usize;
                        victims.push((p, u));
                        total = total.saturating_sub(sz);
                    }
                }
                if !victims.is_empty() {
                    let mut del =
                        tx.prepare("DELETE FROM http_cache WHERE partition = ?1 AND url = ?2")?;
                    for (p, u) in &victims {
                        del.bind_text(1, p)?;
                        del.bind_text(2, u)?;
                        del.step()?;
                        del.reset()?;
                    }
                }
            }
            Ok(())
        })
    }

    pub fn delete(&self, partition: &str, url: &str) -> Result<(), String> {
        let db = lock_db(&self.db)?;
        let mut stmt = db.prepare("DELETE FROM http_cache WHERE partition = ?1 AND url = ?2")?;
        stmt.bind_text(1, partition)?;
        stmt.bind_text(2, url)?;
        stmt.step()?;
        Ok(())
    }

    pub fn clear(&self) -> Result<(), String> {
        let db = lock_db(&self.db)?;
        db.exec("DELETE FROM http_cache")
    }

    pub fn total_bytes(&self) -> Result<usize, String> {
        let db = lock_db(&self.db)?;
        query_http_cache_total_bytes(&db)
    }
}

#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdbStoreMeta {
    pub key_path_json: Option<String>,
    pub auto_inc: bool,
}

#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdbIndexMeta {
    pub index_name: String,
    pub key_path_json: String,
    pub unique: bool,
    pub multi_entry: bool,
}

#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdbIndexEntry {
    pub index_key_json: String,
    pub primary_key_json: String,
    pub val_json: String,
}

#[allow(dead_code)]
pub struct IndexedDbStore {
    db: Mutex<SqliteDb>,
}

#[allow(dead_code)]
impl IndexedDbStore {
    fn from_db(db: SqliteDb) -> Result<Self, String> {
        db.exec(
            "CREATE TABLE IF NOT EXISTS idb_meta (\
                origin TEXT NOT NULL, \
                db_name TEXT NOT NULL, \
                version INTEGER NOT NULL, \
                PRIMARY KEY (origin, db_name)\
            );\
            CREATE TABLE IF NOT EXISTS idb_stores (\
                origin TEXT NOT NULL, \
                db_name TEXT NOT NULL, \
                store_name TEXT NOT NULL, \
                key_path TEXT, \
                auto_inc INTEGER NOT NULL DEFAULT 0, \
                next_id INTEGER NOT NULL DEFAULT 1, \
                PRIMARY KEY (origin, db_name, store_name)\
            );\
            CREATE TABLE IF NOT EXISTS idb_records (\
                origin TEXT NOT NULL, \
                db_name TEXT NOT NULL, \
                store_name TEXT NOT NULL, \
                key_json TEXT NOT NULL, \
                val_json TEXT NOT NULL, \
                PRIMARY KEY (origin, db_name, store_name, key_json)\
            );\
            CREATE TABLE IF NOT EXISTS idb_indexes (\
                origin TEXT NOT NULL, \
                db_name TEXT NOT NULL, \
                store_name TEXT NOT NULL, \
                index_name TEXT NOT NULL, \
                key_path_json TEXT NOT NULL, \
                unique_flag INTEGER NOT NULL DEFAULT 0, \
                multi_entry INTEGER NOT NULL DEFAULT 0, \
                PRIMARY KEY (origin, db_name, store_name, index_name)\
            );\
            CREATE TABLE IF NOT EXISTS idb_index_entries (\
                origin TEXT NOT NULL, \
                db_name TEXT NOT NULL, \
                store_name TEXT NOT NULL, \
                index_name TEXT NOT NULL, \
                index_key_json TEXT NOT NULL, \
                primary_key_json TEXT NOT NULL, \
                PRIMARY KEY (origin, db_name, store_name, index_name, index_key_json, primary_key_json)\
            );\
            CREATE INDEX IF NOT EXISTS idx_idb_entries_pk \
                ON idb_index_entries (origin, db_name, store_name, primary_key_json);",
        )?;
        Ok(Self { db: Mutex::new(db) })
    }

    fn next_auto_inc_for_explicit_key(explicit: &str) -> Option<i64> {
        let trimmed = explicit.trim();
        if let Ok(num) = trimmed.parse::<i64>() {
            return (num >= 1).then(|| num.saturating_add(1));
        }
        if let Ok(num) = trimmed.parse::<f64>() {
            if num.is_finite() && num >= 1.0 {
                const MAX_IDB_KEY_GEN: f64 = 9_007_199_254_740_992.0;
                let floored = num.min(MAX_IDB_KEY_GEN).floor() as i64;
                return Some(floored.saturating_add(1));
            }
        }
        None
    }

    fn load_indexes_tx(
        db: &SqliteDb,
        origin: &str,
        db_name: &str,
        store_name: &str,
    ) -> Result<Vec<IdbIndexMeta>, String> {
        let mut stmt = db.prepare(
            "SELECT index_name, key_path_json, unique_flag, multi_entry \
             FROM idb_indexes \
             WHERE origin = ?1 AND db_name = ?2 AND store_name = ?3 \
             ORDER BY index_name ASC",
        )?;
        stmt.bind_text(1, origin)?;
        stmt.bind_text(2, db_name)?;
        stmt.bind_text(3, store_name)?;
        let mut out = Vec::new();
        while stmt.step()? {
            out.push(IdbIndexMeta {
                index_name: stmt.col_text(0),
                key_path_json: stmt.col_text(1),
                unique: stmt.col_i64(2) != 0,
                multi_entry: stmt.col_i64(3) != 0,
            });
        }
        Ok(out)
    }

    pub fn open(path: &Path) -> Result<Self, String> {
        Self::from_db(SqliteDb::open(path)?)
    }

    pub fn open_in_memory() -> Result<Self, String> {
        Self::from_db(SqliteDb::open_in_memory()?)
    }

    pub fn get_db_version(&self, origin: &str, db_name: &str) -> Result<u64, String> {
        let db = lock_db(&self.db)?;
        let mut stmt =
            db.prepare("SELECT version FROM idb_meta WHERE origin = ?1 AND db_name = ?2")?;
        stmt.bind_text(1, origin)?;
        stmt.bind_text(2, db_name)?;
        if stmt.step()? {
            Ok(stmt.col_i64(0).max(0) as u64)
        } else {
            Ok(0)
        }
    }

    pub fn set_db_version(&self, origin: &str, db_name: &str, ver: u64) -> Result<(), String> {
        let ver_i64 =
            i64::try_from(ver).map_err(|_| "indexeddb version exceeds i64::MAX".to_string())?;
        let db = lock_db(&self.db)?;
        let mut stmt = db.prepare(
            "INSERT INTO idb_meta (origin, db_name, version) VALUES (?1, ?2, ?3) \
             ON CONFLICT(origin, db_name) DO UPDATE SET version = excluded.version",
        )?;
        stmt.bind_text(1, origin)?;
        stmt.bind_text(2, db_name)?;
        stmt.bind_i64(3, ver_i64)?;
        stmt.step()?;
        Ok(())
    }

    pub fn delete_db(&self, origin: &str, db_name: &str) -> Result<(), String> {
        let db = lock_db(&self.db)?;
        db.with_tx(|tx| {
            for sql in [
                "DELETE FROM idb_index_entries WHERE origin = ?1 AND db_name = ?2",
                "DELETE FROM idb_indexes WHERE origin = ?1 AND db_name = ?2",
                "DELETE FROM idb_records WHERE origin = ?1 AND db_name = ?2",
                "DELETE FROM idb_stores WHERE origin = ?1 AND db_name = ?2",
                "DELETE FROM idb_meta WHERE origin = ?1 AND db_name = ?2",
            ] {
                let mut stmt = tx.prepare(sql)?;
                stmt.bind_text(1, origin)?;
                stmt.bind_text(2, db_name)?;
                stmt.step()?;
            }
            Ok(())
        })
    }

    pub fn list_stores(&self, origin: &str, db_name: &str) -> Result<Vec<String>, String> {
        let db = lock_db(&self.db)?;
        let mut stmt = db.prepare(
            "SELECT store_name FROM idb_stores \
             WHERE origin = ?1 AND db_name = ?2 ORDER BY store_name ASC",
        )?;
        stmt.bind_text(1, origin)?;
        stmt.bind_text(2, db_name)?;
        let mut out = Vec::new();
        while stmt.step()? {
            out.push(stmt.col_text(0));
        }
        Ok(out)
    }

    pub fn get_store_meta(
        &self,
        origin: &str,
        db_name: &str,
        store_name: &str,
    ) -> Result<Option<IdbStoreMeta>, String> {
        let db = lock_db(&self.db)?;
        let mut stmt = db.prepare(
            "SELECT key_path, auto_inc FROM idb_stores \
             WHERE origin = ?1 AND db_name = ?2 AND store_name = ?3",
        )?;
        stmt.bind_text(1, origin)?;
        stmt.bind_text(2, db_name)?;
        stmt.bind_text(3, store_name)?;
        if stmt.step()? {
            Ok(Some(IdbStoreMeta {
                key_path_json: stmt.col_opt_text(0),
                auto_inc: stmt.col_i64(1) != 0,
            }))
        } else {
            Ok(None)
        }
    }

    pub fn create_store(
        &self,
        origin: &str,
        db_name: &str,
        store_name: &str,
        key_path: Option<&str>,
        auto_inc: bool,
    ) -> Result<(), String> {
        let db = lock_db(&self.db)?;
        let mut stmt = db.prepare(
            "INSERT INTO idb_stores (origin, db_name, store_name, key_path, auto_inc, next_id) \
             VALUES (?1, ?2, ?3, ?4, ?5, 1) \
             ON CONFLICT(origin, db_name, store_name) DO UPDATE SET \
                key_path = excluded.key_path, \
                auto_inc = excluded.auto_inc",
        )?;
        stmt.bind_text(1, origin)?;
        stmt.bind_text(2, db_name)?;
        stmt.bind_text(3, store_name)?;
        stmt.bind_opt_text(4, key_path)?;
        stmt.bind_i64(5, i64::from(auto_inc))?;
        stmt.step()?;
        Ok(())
    }

    pub fn delete_store(
        &self,
        origin: &str,
        db_name: &str,
        store_name: &str,
    ) -> Result<(), String> {
        let db = lock_db(&self.db)?;
        db.with_tx(|tx| {
            for sql in [
                "DELETE FROM idb_index_entries WHERE origin = ?1 AND db_name = ?2 AND store_name = ?3",
                "DELETE FROM idb_indexes WHERE origin = ?1 AND db_name = ?2 AND store_name = ?3",
                "DELETE FROM idb_records WHERE origin = ?1 AND db_name = ?2 AND store_name = ?3",
                "DELETE FROM idb_stores WHERE origin = ?1 AND db_name = ?2 AND store_name = ?3",
            ] {
                let mut stmt = tx.prepare(sql)?;
                stmt.bind_text(1, origin)?;
                stmt.bind_text(2, db_name)?;
                stmt.bind_text(3, store_name)?;
                stmt.step()?;
            }
            Ok(())
        })
    }

    pub fn list_indexes(
        &self,
        origin: &str,
        db_name: &str,
        store_name: &str,
    ) -> Result<Vec<IdbIndexMeta>, String> {
        let db = lock_db(&self.db)?;
        Self::load_indexes_tx(&db, origin, db_name, store_name)
    }

    pub fn get_index(
        &self,
        origin: &str,
        db_name: &str,
        store_name: &str,
        index_name: &str,
    ) -> Result<Option<IdbIndexMeta>, String> {
        let db = lock_db(&self.db)?;
        let mut stmt = db.prepare(
            "SELECT index_name, key_path_json, unique_flag, multi_entry \
             FROM idb_indexes \
             WHERE origin = ?1 AND db_name = ?2 AND store_name = ?3 AND index_name = ?4",
        )?;
        stmt.bind_text(1, origin)?;
        stmt.bind_text(2, db_name)?;
        stmt.bind_text(3, store_name)?;
        stmt.bind_text(4, index_name)?;
        if stmt.step()? {
            Ok(Some(IdbIndexMeta {
                index_name: stmt.col_text(0),
                key_path_json: stmt.col_text(1),
                unique: stmt.col_i64(2) != 0,
                multi_entry: stmt.col_i64(3) != 0,
            }))
        } else {
            Ok(None)
        }
    }

    pub fn create_index(
        &self,
        origin: &str,
        db_name: &str,
        store_name: &str,
        index_name: &str,
        key_path_json: &str,
        unique: bool,
        multi_entry: bool,
        initial_entries: &[(String, String)],
    ) -> Result<(), String> {
        let db = lock_db(&self.db)?;
        db.with_tx(|tx| {
            {
                let mut exists = tx.prepare(
                    "SELECT 1 FROM idb_indexes \
                     WHERE origin = ?1 AND db_name = ?2 AND store_name = ?3 AND index_name = ?4 \
                     LIMIT 1",
                )?;
                exists.bind_text(1, origin)?;
                exists.bind_text(2, db_name)?;
                exists.bind_text(3, store_name)?;
                exists.bind_text(4, index_name)?;
                if exists.step()? {
                    return Err("ConstraintError: Index already exists".to_string());
                }
            }

            if unique {
                let mut seen_keys: HashMap<&str, &str> = HashMap::new();
                for (index_key_json, primary_key_json) in initial_entries {
                    if let Some(&prev_pk) = seen_keys.get(index_key_json.as_str()) {
                        if !multi_entry || prev_pk != primary_key_json.as_str() {
                            return Err(
                                "ConstraintError: Unique index constraint violated".to_string(),
                            );
                        }
                    } else {
                        seen_keys.insert(index_key_json.as_str(), primary_key_json.as_str());
                    }
                }
            }

            {
                let mut ins_meta = tx.prepare(
                    "INSERT INTO idb_indexes \
                        (origin, db_name, store_name, index_name, key_path_json, unique_flag, multi_entry) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                )?;
                ins_meta.bind_text(1, origin)?;
                ins_meta.bind_text(2, db_name)?;
                ins_meta.bind_text(3, store_name)?;
                ins_meta.bind_text(4, index_name)?;
                ins_meta.bind_text(5, key_path_json)?;
                ins_meta.bind_i64(6, i64::from(unique))?;
                ins_meta.bind_i64(7, i64::from(multi_entry))?;
                ins_meta.step()?;
            }

            if !initial_entries.is_empty() {
                let mut ins_entry = tx.prepare(
                    "INSERT OR IGNORE INTO idb_index_entries \
                        (origin, db_name, store_name, index_name, index_key_json, primary_key_json) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                )?;
                for (index_key_json, primary_key_json) in initial_entries {
                    ins_entry.bind_text(1, origin)?;
                    ins_entry.bind_text(2, db_name)?;
                    ins_entry.bind_text(3, store_name)?;
                    ins_entry.bind_text(4, index_name)?;
                    ins_entry.bind_text(5, index_key_json)?;
                    ins_entry.bind_text(6, primary_key_json)?;
                    ins_entry.step()?;
                    ins_entry.reset()?;
                }
            }

            Ok(())
        })
    }

    pub fn delete_index(
        &self,
        origin: &str,
        db_name: &str,
        store_name: &str,
        index_name: &str,
    ) -> Result<bool, String> {
        let db = lock_db(&self.db)?;
        db.with_tx(|tx| {
            {
                let mut del_entries = tx.prepare(
                    "DELETE FROM idb_index_entries \
                     WHERE origin = ?1 AND db_name = ?2 AND store_name = ?3 AND index_name = ?4",
                )?;
                del_entries.bind_text(1, origin)?;
                del_entries.bind_text(2, db_name)?;
                del_entries.bind_text(3, store_name)?;
                del_entries.bind_text(4, index_name)?;
                del_entries.step()?;
            }
            let removed_meta = {
                let mut del_meta = tx.prepare(
                    "DELETE FROM idb_indexes \
                     WHERE origin = ?1 AND db_name = ?2 AND store_name = ?3 AND index_name = ?4",
                )?;
                del_meta.bind_text(1, origin)?;
                del_meta.bind_text(2, db_name)?;
                del_meta.bind_text(3, store_name)?;
                del_meta.bind_text(4, index_name)?;
                del_meta.step()?;
                tx.changes()
            };
            Ok(removed_meta > 0)
        })
    }

    pub fn put(
        &self,
        origin: &str,
        db_name: &str,
        store_name: &str,
        key_json: Option<&str>,
        val_json: &str,
    ) -> Result<String, String> {
        let db = lock_db(&self.db)?;
        db.with_tx(|tx| {
            let resolved_key = match key_json {
                Some(explicit) => {
                    if let Ok(num) = explicit.trim().parse::<i64>() {
                        if num >= 1 {
                            let next = num.saturating_add(1);
                            let mut upd = tx.prepare(
                                "UPDATE idb_stores SET next_id = MAX(next_id, ?1) \
                                 WHERE origin = ?2 AND db_name = ?3 AND store_name = ?4 AND auto_inc != 0",
                            )?;
                            upd.bind_i64(1, next)?;
                            upd.bind_text(2, origin)?;
                            upd.bind_text(3, db_name)?;
                            upd.bind_text(4, store_name)?;
                            upd.step()?;
                        }
                    }
                    explicit.to_string()
                }
                None => {
                    let existing = {
                        let mut sel = tx.prepare(
                            "SELECT next_id FROM idb_stores \
                             WHERE origin = ?1 AND db_name = ?2 AND store_name = ?3",
                        )?;
                        sel.bind_text(1, origin)?;
                        sel.bind_text(2, db_name)?;
                        sel.bind_text(3, store_name)?;
                        if sel.step()? {
                            Some(sel.col_i64(0).max(1))
                        } else {
                            None
                        }
                    };
                    let id = match existing {
                        Some(cur) => {
                            let mut upd = tx.prepare(
                                "UPDATE idb_stores SET next_id = ?1 \
                                 WHERE origin = ?2 AND db_name = ?3 AND store_name = ?4",
                            )?;
                            upd.bind_i64(1, cur.saturating_add(1))?;
                            upd.bind_text(2, origin)?;
                            upd.bind_text(3, db_name)?;
                            upd.bind_text(4, store_name)?;
                            upd.step()?;
                            cur
                        }
                        None => {
                            let mut ins = tx.prepare(
                                "INSERT INTO idb_stores \
                                    (origin, db_name, store_name, key_path, auto_inc, next_id) \
                                 VALUES (?1, ?2, ?3, NULL, 1, 2)",
                            )?;
                            ins.bind_text(1, origin)?;
                            ins.bind_text(2, db_name)?;
                            ins.bind_text(3, store_name)?;
                            ins.step()?;
                            1
                        }
                    };
                    id.to_string()
                }
            };

            let mut stmt = tx.prepare(
                "INSERT INTO idb_records (origin, db_name, store_name, key_json, val_json) \
                 VALUES (?1, ?2, ?3, ?4, ?5) \
                 ON CONFLICT(origin, db_name, store_name, key_json) DO UPDATE SET \
                    val_json = excluded.val_json",
            )?;
            stmt.bind_text(1, origin)?;
            stmt.bind_text(2, db_name)?;
            stmt.bind_text(3, store_name)?;
            stmt.bind_text(4, &resolved_key)?;
            stmt.bind_text(5, val_json)?;
            stmt.step()?;
            Ok(resolved_key)
        })
    }

    pub fn put_with_indexes<F>(
        &self,
        origin: &str,
        db_name: &str,
        store_name: &str,
        key_json: Option<&str>,
        val_json: &str,
        is_add: bool,
        index_entries_fn: F,
    ) -> Result<String, String>
    where
        F: FnOnce(&str, &str, &[IdbIndexMeta]) -> Result<(String, Vec<(String, Vec<String>)>), String>,
    {
        let db = lock_db(&self.db)?;
        db.with_tx(|tx| {
            let (auto_inc, cur_next_id) = {
                let mut sel = tx.prepare(
                    "SELECT auto_inc, next_id FROM idb_stores \
                     WHERE origin = ?1 AND db_name = ?2 AND store_name = ?3",
                )?;
                sel.bind_text(1, origin)?;
                sel.bind_text(2, db_name)?;
                sel.bind_text(3, store_name)?;
                if sel.step()? {
                    (sel.col_i64(0) != 0, sel.col_i64(1).max(1))
                } else {
                    return Err("NotFoundError: Object store not found".to_string());
                }
            };

            let resolved_key = match key_json {
                Some(explicit) => {
                    if auto_inc {
                        if let Some(next) = Self::next_auto_inc_for_explicit_key(explicit) {
                            if next > cur_next_id {
                                let mut upd = tx.prepare(
                                    "UPDATE idb_stores SET next_id = MAX(next_id, ?1) \
                                     WHERE origin = ?2 AND db_name = ?3 AND store_name = ?4 \
                                       AND auto_inc != 0",
                                )?;
                                upd.bind_i64(1, next)?;
                                upd.bind_text(2, origin)?;
                                upd.bind_text(3, db_name)?;
                                upd.bind_text(4, store_name)?;
                                upd.step()?;
                            }
                        }
                    }
                    explicit.to_string()
                }
                None => {
                    if !auto_inc {
                        return Err(
                            "DataError: Key is required when autoIncrement is false".to_string(),
                        );
                    }
                    let mut upd = tx.prepare(
                        "UPDATE idb_stores SET next_id = ?1 \
                         WHERE origin = ?2 AND db_name = ?3 AND store_name = ?4",
                    )?;
                    upd.bind_i64(1, cur_next_id.saturating_add(1))?;
                    upd.bind_text(2, origin)?;
                    upd.bind_text(3, db_name)?;
                    upd.bind_text(4, store_name)?;
                    upd.step()?;
                    cur_next_id.to_string()
                }
            };

            if is_add {
                let mut exists = tx.prepare(
                    "SELECT 1 FROM idb_records \
                     WHERE origin = ?1 AND db_name = ?2 AND store_name = ?3 AND key_json = ?4 \
                     LIMIT 1",
                )?;
                exists.bind_text(1, origin)?;
                exists.bind_text(2, db_name)?;
                exists.bind_text(3, store_name)?;
                exists.bind_text(4, &resolved_key)?;
                if exists.step()? {
                    return Err("ConstraintError: Key already exists".to_string());
                }
            }

            let indexes = Self::load_indexes_tx(tx, origin, db_name, store_name)?;
            let (final_val_json, per_index_keys) =
                index_entries_fn(&resolved_key, val_json, &indexes)?;

            {
                let mut del_old = tx.prepare(
                    "DELETE FROM idb_index_entries \
                     WHERE origin = ?1 AND db_name = ?2 AND store_name = ?3 \
                       AND primary_key_json = ?4",
                )?;
                del_old.bind_text(1, origin)?;
                del_old.bind_text(2, db_name)?;
                del_old.bind_text(3, store_name)?;
                del_old.bind_text(4, &resolved_key)?;
                del_old.step()?;
            }

            {
                let index_by_name: HashMap<&str, &IdbIndexMeta> = indexes
                    .iter()
                    .map(|meta| (meta.index_name.as_str(), meta))
                    .collect();
                let mut check_unique = if indexes.iter().any(|meta| meta.unique) {
                    Some(tx.prepare(
                        "SELECT 1 FROM idb_index_entries \
                         WHERE origin = ?1 AND db_name = ?2 AND store_name = ?3 \
                           AND index_name = ?4 AND index_key_json = ?5 AND primary_key_json != ?6 \
                         LIMIT 1",
                    )?)
                } else {
                    None
                };
                let mut seen_unique: HashMap<&str, HashSet<&str>> = HashMap::new();
                for (index_name, keys) in &per_index_keys {
                    let meta = index_by_name
                        .get(index_name.as_str())
                        .copied()
                        .ok_or_else(|| "NotFoundError: Index not found".to_string())?;
                    if !meta.unique {
                        continue;
                    }
                    let seen = seen_unique.entry(index_name.as_str()).or_default();
                    if let Some(stmt) = check_unique.as_mut() {
                        for index_key_json in keys {
                            if !seen.insert(index_key_json.as_str()) {
                                if !meta.multi_entry {
                                    return Err(
                                        "ConstraintError: Unique index constraint violated"
                                            .to_string(),
                                    );
                                }
                                continue;
                            }
                            stmt.bind_text(1, origin)?;
                            stmt.bind_text(2, db_name)?;
                            stmt.bind_text(3, store_name)?;
                            stmt.bind_text(4, index_name)?;
                            stmt.bind_text(5, index_key_json)?;
                            stmt.bind_text(6, &resolved_key)?;
                            let conflict = stmt.step()?;
                            stmt.reset()?;
                            if conflict {
                                return Err(
                                    "ConstraintError: Unique index constraint violated".to_string(),
                                );
                            }
                        }
                    }
                }
            }

            {
                let mut upsert = tx.prepare(
                    "INSERT INTO idb_records (origin, db_name, store_name, key_json, val_json) \
                     VALUES (?1, ?2, ?3, ?4, ?5) \
                     ON CONFLICT(origin, db_name, store_name, key_json) DO UPDATE SET \
                        val_json = excluded.val_json",
                )?;
                upsert.bind_text(1, origin)?;
                upsert.bind_text(2, db_name)?;
                upsert.bind_text(3, store_name)?;
                upsert.bind_text(4, &resolved_key)?;
                upsert.bind_text(5, &final_val_json)?;
                upsert.step()?;
            }

            if per_index_keys.iter().any(|(_, keys)| !keys.is_empty()) {
                let mut ins = tx.prepare(
                    "INSERT OR IGNORE INTO idb_index_entries \
                        (origin, db_name, store_name, index_name, index_key_json, primary_key_json) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                )?;
                for (index_name, keys) in &per_index_keys {
                    for index_key_json in keys {
                        ins.bind_text(1, origin)?;
                        ins.bind_text(2, db_name)?;
                        ins.bind_text(3, store_name)?;
                        ins.bind_text(4, index_name)?;
                        ins.bind_text(5, index_key_json)?;
                        ins.bind_text(6, &resolved_key)?;
                        ins.step()?;
                        ins.reset()?;
                    }
                }
            }

            Ok(resolved_key)
        })
    }

    pub fn get(
        &self,
        origin: &str,
        db_name: &str,
        store_name: &str,
        key_json: &str,
    ) -> Result<Option<String>, String> {
        let db = lock_db(&self.db)?;
        let mut stmt = db.prepare(
            "SELECT val_json FROM idb_records \
             WHERE origin = ?1 AND db_name = ?2 AND store_name = ?3 AND key_json = ?4",
        )?;
        stmt.bind_text(1, origin)?;
        stmt.bind_text(2, db_name)?;
        stmt.bind_text(3, store_name)?;
        stmt.bind_text(4, key_json)?;
        if stmt.step()? {
            Ok(Some(stmt.col_text(0)))
        } else {
            Ok(None)
        }
    }

    pub fn delete(
        &self,
        origin: &str,
        db_name: &str,
        store_name: &str,
        key_json: &str,
    ) -> Result<(), String> {
        let db = lock_db(&self.db)?;
        db.with_tx(|tx| {
            for sql in [
                "DELETE FROM idb_index_entries \
                 WHERE origin = ?1 AND db_name = ?2 AND store_name = ?3 AND primary_key_json = ?4",
                "DELETE FROM idb_records \
                 WHERE origin = ?1 AND db_name = ?2 AND store_name = ?3 AND key_json = ?4",
            ] {
                let mut stmt = tx.prepare(sql)?;
                stmt.bind_text(1, origin)?;
                stmt.bind_text(2, db_name)?;
                stmt.bind_text(3, store_name)?;
                stmt.bind_text(4, key_json)?;
                stmt.step()?;
            }
            Ok(())
        })
    }

    pub fn delete_keys(
        &self,
        origin: &str,
        db_name: &str,
        store_name: &str,
        primary_keys: &[String],
    ) -> Result<(), String> {
        if primary_keys.is_empty() {
            return Ok(());
        }
        let db = lock_db(&self.db)?;
        db.with_tx(|tx| {
            let mut del_entries = tx.prepare(
                "DELETE FROM idb_index_entries \
                 WHERE origin = ?1 AND db_name = ?2 AND store_name = ?3 AND primary_key_json = ?4",
            )?;
            let mut del_records = tx.prepare(
                "DELETE FROM idb_records \
                 WHERE origin = ?1 AND db_name = ?2 AND store_name = ?3 AND key_json = ?4",
            )?;
            for pk in primary_keys {
                del_entries.bind_text(1, origin)?;
                del_entries.bind_text(2, db_name)?;
                del_entries.bind_text(3, store_name)?;
                del_entries.bind_text(4, pk)?;
                del_entries.step()?;
                del_entries.reset()?;

                del_records.bind_text(1, origin)?;
                del_records.bind_text(2, db_name)?;
                del_records.bind_text(3, store_name)?;
                del_records.bind_text(4, pk)?;
                del_records.step()?;
                del_records.reset()?;
            }
            Ok(())
        })
    }

    pub fn clear(&self, origin: &str, db_name: &str, store_name: &str) -> Result<(), String> {
        let db = lock_db(&self.db)?;
        db.with_tx(|tx| {
            for sql in [
                "DELETE FROM idb_index_entries \
                 WHERE origin = ?1 AND db_name = ?2 AND store_name = ?3",
                "DELETE FROM idb_records \
                 WHERE origin = ?1 AND db_name = ?2 AND store_name = ?3",
            ] {
                let mut stmt = tx.prepare(sql)?;
                stmt.bind_text(1, origin)?;
                stmt.bind_text(2, db_name)?;
                stmt.bind_text(3, store_name)?;
                stmt.step()?;
            }
            Ok(())
        })
    }

    pub fn get_index_entries(
        &self,
        origin: &str,
        db_name: &str,
        store_name: &str,
        index_name: &str,
    ) -> Result<Vec<IdbIndexEntry>, String> {
        let db = lock_db(&self.db)?;
        let mut stmt = db.prepare(
            "SELECT e.index_key_json, e.primary_key_json, r.val_json \
             FROM idb_index_entries e \
             INNER JOIN idb_records r \
                ON r.origin = e.origin \
               AND r.db_name = e.db_name \
               AND r.store_name = e.store_name \
               AND r.key_json = e.primary_key_json \
             WHERE e.origin = ?1 AND e.db_name = ?2 AND e.store_name = ?3 AND e.index_name = ?4 \
             ORDER BY e.index_key_json ASC, e.primary_key_json ASC",
        )?;
        stmt.bind_text(1, origin)?;
        stmt.bind_text(2, db_name)?;
        stmt.bind_text(3, store_name)?;
        stmt.bind_text(4, index_name)?;
        let mut out = Vec::new();
        while stmt.step()? {
            out.push(IdbIndexEntry {
                index_key_json: stmt.col_text(0),
                primary_key_json: stmt.col_text(1),
                val_json: stmt.col_text(2),
            });
        }
        Ok(out)
    }

    pub fn get_all(
        &self,
        origin: &str,
        db_name: &str,
        store_name: &str,
    ) -> Result<Vec<(String, String)>, String> {
        let db = lock_db(&self.db)?;
        let mut stmt = db.prepare(
            "SELECT key_json, val_json FROM idb_records \
             WHERE origin = ?1 AND db_name = ?2 AND store_name = ?3 \
             ORDER BY key_json ASC",
        )?;
        stmt.bind_text(1, origin)?;
        stmt.bind_text(2, db_name)?;
        stmt.bind_text(3, store_name)?;
        let mut out = Vec::new();
        while stmt.step()? {
            out.push((stmt.col_text(0), stmt.col_text(1)));
        }
        Ok(out)
    }

    pub fn count(&self, origin: &str, db_name: &str, store_name: &str) -> Result<usize, String> {
        let db = lock_db(&self.db)?;
        let mut stmt = db.prepare(
            "SELECT COUNT(*) FROM idb_records \
             WHERE origin = ?1 AND db_name = ?2 AND store_name = ?3",
        )?;
        stmt.bind_text(1, origin)?;
        stmt.bind_text(2, db_name)?;
        stmt.bind_text(3, store_name)?;
        if stmt.step()? {
            Ok(stmt.col_i64(0).max(0) as usize)
        } else {
            Ok(0)
        }
    }
}

#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CacheStorageEntry {
    pub origin: String,
    pub cache_name: String,
    pub req_url: String,
    pub status: u16,
    pub status_text: String,
    pub headers_json: String,
    pub body: Vec<u8>,
}

#[allow(dead_code)]
pub struct CacheStorageDb {
    db: Mutex<SqliteDb>,
}

fn read_cache_storage_entry(stmt: &SqliteStmt<'_>) -> CacheStorageEntry {
    CacheStorageEntry {
        origin: stmt.col_text(0),
        cache_name: stmt.col_text(1),
        req_url: stmt.col_text(2),
        status: stmt.col_i64(3).clamp(0, u16::MAX as i64) as u16,
        status_text: stmt.col_text(4),
        headers_json: stmt.col_text(5),
        body: stmt.col_blob(6),
    }
}

#[allow(dead_code)]
impl CacheStorageDb {
    fn from_db(db: SqliteDb) -> Result<Self, String> {
        db.exec(
            "CREATE TABLE IF NOT EXISTS cache_storage_meta (\
                origin TEXT NOT NULL, \
                cache_name TEXT NOT NULL, \
                PRIMARY KEY (origin, cache_name)\
            );\
            CREATE TABLE IF NOT EXISTS cache_storage (\
                origin TEXT NOT NULL, \
                cache_name TEXT NOT NULL, \
                req_url TEXT NOT NULL, \
                status INTEGER NOT NULL, \
                status_text TEXT NOT NULL, \
                headers_json TEXT NOT NULL, \
                body BLOB NOT NULL, \
                PRIMARY KEY (origin, cache_name, req_url)\
            );",
        )?;
        Ok(Self { db: Mutex::new(db) })
    }

    pub fn open(path: &Path) -> Result<Self, String> {
        Self::from_db(SqliteDb::open(path)?)
    }

    pub fn open_in_memory() -> Result<Self, String> {
        Self::from_db(SqliteDb::open_in_memory()?)
    }

    pub fn ensure_cache(&self, origin: &str, cache_name: &str) -> Result<(), String> {
        let db = lock_db(&self.db)?;
        let mut stmt = db.prepare(
            "INSERT OR IGNORE INTO cache_storage_meta (origin, cache_name) VALUES (?1, ?2)",
        )?;
        stmt.bind_text(1, origin)?;
        stmt.bind_text(2, cache_name)?;
        stmt.step()?;
        Ok(())
    }

    pub fn has_cache(&self, origin: &str, cache_name: &str) -> Result<bool, String> {
        let db = lock_db(&self.db)?;
        let mut stmt = db.prepare(
            "SELECT 1 FROM cache_storage_meta WHERE origin = ?1 AND cache_name = ?2 \
             UNION ALL \
             SELECT 1 FROM cache_storage WHERE origin = ?1 AND cache_name = ?2 \
             LIMIT 1",
        )?;
        stmt.bind_text(1, origin)?;
        stmt.bind_text(2, cache_name)?;
        stmt.step()
    }

    pub fn delete_cache(&self, origin: &str, cache_name: &str) -> Result<bool, String> {
        let db = lock_db(&self.db)?;
        db.with_tx(|tx| {
            let removed_entries = {
                let mut del_entries = tx.prepare(
                    "DELETE FROM cache_storage WHERE origin = ?1 AND cache_name = ?2",
                )?;
                del_entries.bind_text(1, origin)?;
                del_entries.bind_text(2, cache_name)?;
                del_entries.step()?;
                tx.changes()
            };
            let removed_meta = {
                let mut del_meta = tx.prepare(
                    "DELETE FROM cache_storage_meta WHERE origin = ?1 AND cache_name = ?2",
                )?;
                del_meta.bind_text(1, origin)?;
                del_meta.bind_text(2, cache_name)?;
                del_meta.step()?;
                tx.changes()
            };
            Ok(removed_entries > 0 || removed_meta > 0)
        })
    }

    pub fn cache_names(&self, origin: &str) -> Result<Vec<String>, String> {
        let db = lock_db(&self.db)?;
        let mut stmt = db.prepare(
            "SELECT cache_name FROM cache_storage_meta WHERE origin = ?1 ORDER BY rowid ASC",
        )?;
        stmt.bind_text(1, origin)?;
        let mut out = Vec::new();
        while stmt.step()? {
            out.push(stmt.col_text(0));
        }
        Ok(out)
    }

    pub fn put(&self, entry: &CacheStorageEntry) -> Result<(), String> {
        let db = lock_db(&self.db)?;
        db.with_tx(|tx| {
            {
                let mut meta = tx.prepare(
                    "INSERT OR IGNORE INTO cache_storage_meta (origin, cache_name) VALUES (?1, ?2)",
                )?;
                meta.bind_text(1, &entry.origin)?;
                meta.bind_text(2, &entry.cache_name)?;
                meta.step()?;
            }
            let mut stmt = tx.prepare(
                "INSERT INTO cache_storage \
                    (origin, cache_name, req_url, status, status_text, headers_json, body) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) \
                 ON CONFLICT(origin, cache_name, req_url) DO UPDATE SET \
                    status = excluded.status, \
                    status_text = excluded.status_text, \
                    headers_json = excluded.headers_json, \
                    body = excluded.body",
            )?;
            stmt.bind_text(1, &entry.origin)?;
            stmt.bind_text(2, &entry.cache_name)?;
            stmt.bind_text(3, &entry.req_url)?;
            stmt.bind_i64(4, i64::from(entry.status))?;
            stmt.bind_text(5, &entry.status_text)?;
            stmt.bind_text(6, &entry.headers_json)?;
            stmt.bind_blob(7, &entry.body)?;
            stmt.step()?;
            Ok(())
        })
    }

    pub fn match_entry(
        &self,
        origin: &str,
        cache_name: Option<&str>,
        req_url: &str,
    ) -> Result<Option<CacheStorageEntry>, String> {
        let db = lock_db(&self.db)?;
        match cache_name {
            Some(name) => {
                let mut stmt = db.prepare(
                    "SELECT origin, cache_name, req_url, status, status_text, headers_json, body \
                     FROM cache_storage \
                     WHERE origin = ?1 AND cache_name = ?2 AND req_url = ?3",
                )?;
                stmt.bind_text(1, origin)?;
                stmt.bind_text(2, name)?;
                stmt.bind_text(3, req_url)?;
                if stmt.step()? {
                    Ok(Some(read_cache_storage_entry(&stmt)))
                } else {
                    Ok(None)
                }
            }
            None => {
                let mut stmt = db.prepare(
                    "SELECT c.origin, c.cache_name, c.req_url, c.status, c.status_text, c.headers_json, c.body \
                     FROM cache_storage c \
                     LEFT JOIN cache_storage_meta m \
                        ON m.origin = c.origin AND m.cache_name = c.cache_name \
                     WHERE c.origin = ?1 AND c.req_url = ?2 \
                     ORDER BY COALESCE(m.rowid, 9223372036854775807) ASC, c.rowid ASC \
                     LIMIT 1",
                )?;
                stmt.bind_text(1, origin)?;
                stmt.bind_text(2, req_url)?;
                if stmt.step()? {
                    Ok(Some(read_cache_storage_entry(&stmt)))
                } else {
                    Ok(None)
                }
            }
        }
    }

    pub fn delete_entry(
        &self,
        origin: &str,
        cache_name: &str,
        req_url: &str,
    ) -> Result<bool, String> {
        let db = lock_db(&self.db)?;
        let mut stmt = db.prepare(
            "DELETE FROM cache_storage \
             WHERE origin = ?1 AND cache_name = ?2 AND req_url = ?3",
        )?;
        stmt.bind_text(1, origin)?;
        stmt.bind_text(2, cache_name)?;
        stmt.bind_text(3, req_url)?;
        stmt.step()?;
        Ok(db.changes() > 0)
    }

    pub fn keys(&self, origin: &str, cache_name: &str) -> Result<Vec<String>, String> {
        let db = lock_db(&self.db)?;
        let mut stmt = db.prepare(
            "SELECT req_url FROM cache_storage \
             WHERE origin = ?1 AND cache_name = ?2 ORDER BY rowid ASC",
        )?;
        stmt.bind_text(1, origin)?;
        stmt.bind_text(2, cache_name)?;
        let mut out = Vec::new();
        while stmt.step()? {
            out.push(stmt.col_text(0));
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(prefix: &str) -> Self {
            let pid = std::process::id();
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!("{prefix}_{pid}_{nanos}_{seq}"));
            std::fs::create_dir_all(&path).expect("create temp dir");
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn phase4a_winsqlite3_wal_kv_cookies_http_cache_idb_and_cache_storage() {
        assert!(is_available(), "winsqlite3.dll must be available on Windows");
        let tmp = TempDir::new("madify_phase4a_sqlite");

        // 1. WAL journal mode and transaction rollback/commit semantics
        {
            let db_path = tmp.path.join("nested").join("wal_check.db");
            let db = SqliteDb::open(&db_path).expect("open wal db");
            {
                let mut stmt = db.prepare("PRAGMA journal_mode;").expect("prepare pragma");
                assert!(stmt.step().expect("step pragma"));
                assert_eq!(stmt.col_text(0).to_ascii_lowercase(), "wal");
            }
            db.exec("CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT NOT NULL);")
                .expect("create t");
            db.with_tx(|tx| {
                let mut s = tx.prepare("INSERT INTO t (id, v) VALUES (?1, ?2)")?;
                s.bind_i64(1, 1)?;
                s.bind_text(2, "committed")?;
                s.step()?;
                Ok(())
            })
            .expect("commit tx");
            let rollback_res: Result<(), String> = db.with_tx(|tx| {
                let mut s = tx.prepare("INSERT INTO t (id, v) VALUES (?1, ?2)")?;
                s.bind_i64(1, 2)?;
                s.bind_text(2, "rolled_back")?;
                s.step()?;
                Err("force rollback".to_string())
            });
            assert!(rollback_res.is_err());
            {
                let mut stmt = db.prepare("SELECT COUNT(*) FROM t").expect("count t");
                assert!(stmt.step().expect("step count"));
                assert_eq!(stmt.col_i64(0), 1);
            }
        }

        // 2. OriginKvDb persistence across reopen
        {
            let kv_path = tmp.path.join("origin_kv.db");
            {
                let kv = OriginKvDb::open(&kv_path).expect("open kv");
                kv.set("https://a.example", "tok", "v1").expect("set v1");
                kv.set("https://a.example", "tok", "v2").expect("set v2");
                kv.set_batch(
                    "https://a.example",
                    &[
                        ("k1".to_string(), "1".to_string()),
                        ("k2".to_string(), "".to_string()),
                    ],
                )
                .expect("set_batch");
                kv.set("https://b.example", "tok", "other")
                    .expect("set b");
                kv.remove("https://a.example", "k1").expect("remove k1");
            }
            {
                let kv = OriginKvDb::open(&kv_path).expect("reopen kv");
                let all = kv.load_all().expect("load_all");
                let a = all.get("https://a.example").expect("scope a");
                assert_eq!(a.len(), 2);
                assert_eq!(a.get("tok").map(String::as_str), Some("v2"));
                assert_eq!(a.get("k2").map(String::as_str), Some(""));
                assert_eq!(
                    all.get("https://b.example")
                        .and_then(|m| m.get("tok"))
                        .map(String::as_str),
                    Some("other")
                );
                kv.clear_scope("https://a.example").expect("clear a");
                let after = kv.load_all().expect("load_all after clear");
                assert!(!after.contains_key("https://a.example"));
                assert!(after.contains_key("https://b.example"));
            }
        }

        // 3. CookieDb upsert, delete, purge_expired, replace_all across reopen
        {
            let cookie_path = tmp.path.join("cookies.db");
            let session = CookieRow {
                partition: "https://site-a.test".to_string(),
                domain: "site-a.test".to_string(),
                path: "/".to_string(),
                name: "sid".to_string(),
                value: "alpha".to_string(),
                host_only: true,
                secure: true,
                http_only: true,
                same_site: "Lax".to_string(),
                expires_unix: None,
            };
            let expired = CookieRow {
                partition: "https://site-a.test".to_string(),
                domain: "site-a.test".to_string(),
                path: "/".to_string(),
                name: "old".to_string(),
                value: "gone".to_string(),
                host_only: false,
                secure: false,
                http_only: false,
                same_site: "None".to_string(),
                expires_unix: Some(1_000),
            };
            let valid = CookieRow {
                partition: "https://site-b.test".to_string(),
                domain: "site-b.test".to_string(),
                path: "/app".to_string(),
                name: "pref".to_string(),
                value: "dark".to_string(),
                host_only: true,
                secure: true,
                http_only: false,
                same_site: "Strict".to_string(),
                expires_unix: Some(9_999_999_999),
            };
            {
                let cdb = CookieDb::open(&cookie_path).expect("open cookie db");
                cdb.upsert(&session).expect("upsert session");
                cdb.upsert(&expired).expect("upsert expired");
                cdb.upsert(&valid).expect("upsert valid");

                let mut updated_session = session.clone();
                updated_session.value = "beta".to_string();
                cdb.upsert(&updated_session).expect("update session");

                assert_eq!(cdb.purge_expired(2_000).expect("purge"), 1);
                cdb.delete("https://site-a.test", "site-a.test", "/", "sid")
                    .expect("delete sid");

                let remaining = cdb.load_all().expect("load remaining");
                assert_eq!(remaining, vec![valid.clone()]);

                cdb.replace_all(&[updated_session.clone(), valid.clone()])
                    .expect("replace_all");
            }
            {
                let cdb = CookieDb::open(&cookie_path).expect("reopen cookie db");
                let loaded = cdb.load_all().expect("load reopened cookies");
                assert_eq!(loaded.len(), 2);
                assert!(loaded.iter().any(|c| c.name == "sid" && c.value == "beta" && c.expires_unix.is_none()));
                assert!(loaded.iter().any(|c| c == &valid));
            }
        }

        // 4. PartitionedHttpCacheDb isolation and LRU max_bytes enforcement
        {
            let cache_path = tmp.path.join("http_cache.db");
            let url = "https://cdn.example/app.js";
            let row_a = CachedHttpRow {
                partition: "https://siteA.test".to_string(),
                url: url.to_string(),
                status: 200,
                final_url: url.to_string(),
                headers_json: r#"[["content-type","application/javascript"]]"#.to_string(),
                body: vec![b'A'; 100],
                stored_at: 100,
                expires_at: 5_000,
                etag: Some("\"etag-a\"".to_string()),
                last_modified: Some("Mon, 01 Jan 2024 00:00:00 GMT".to_string()),
                vary_json: "[]".to_string(),
                last_access: 100,
                byte_len: 100,
            };
            let row_b = CachedHttpRow {
                partition: "https://siteB.test".to_string(),
                url: url.to_string(),
                status: 200,
                final_url: url.to_string(),
                headers_json: r#"[["content-type","application/javascript"]]"#.to_string(),
                body: vec![b'B'; 100],
                stored_at: 110,
                expires_at: 5_000,
                etag: Some("\"etag-b\"".to_string()),
                last_modified: None,
                vary_json: "[]".to_string(),
                last_access: 110,
                byte_len: 100,
            };
            let row_c = CachedHttpRow {
                partition: "https://siteC.test".to_string(),
                url: "https://cdn.example/lib.js".to_string(),
                status: 200,
                final_url: "https://cdn.example/lib.js".to_string(),
                headers_json: "[]".to_string(),
                body: vec![b'C'; 100],
                stored_at: 300,
                expires_at: 6_000,
                etag: None,
                last_modified: None,
                vary_json: "[]".to_string(),
                last_access: 300,
                byte_len: 100,
            };
            {
                let cache = PartitionedHttpCacheDb::open(&cache_path, 250).expect("open http cache");
                cache.put(&row_a).expect("put a");
                cache.put(&row_b).expect("put b");
                assert_eq!(cache.total_bytes().expect("total"), 200);

                // Touch siteA so siteB becomes the LRU victim.
                let hit_a = cache
                    .get("https://siteA.test", url, 250)
                    .expect("get a")
                    .expect("hit a");
                assert_eq!(hit_a.body, vec![b'A'; 100]);
                assert_eq!(hit_a.etag.as_deref(), Some("\"etag-a\""));
                assert_eq!(hit_a.last_access, 250);

                let hit_b = cache
                    .get("https://siteB.test", url, 150)
                    .expect("get b")
                    .expect("hit b");
                assert_eq!(hit_b.body, vec![b'B'; 100]);
                assert_eq!(hit_b.etag.as_deref(), Some("\"etag-b\""));

                cache.put(&row_c).expect("put c triggers LRU eviction");
                assert_eq!(cache.total_bytes().expect("total after lru"), 200);
                assert!(cache.get("https://siteB.test", url, 310).expect("get evicted b").is_none());
                assert!(cache.get("https://siteA.test", url, 310).expect("get kept a").is_some());
                assert!(cache.get("https://siteC.test", &row_c.url, 310).expect("get kept c").is_some());
            }
            {
                let cache = PartitionedHttpCacheDb::open(&cache_path, 250).expect("reopen http cache");
                assert_eq!(cache.total_bytes().expect("reopen total"), 200);
                cache.delete("https://siteA.test", url).expect("delete a");
                assert_eq!(cache.total_bytes().expect("after delete"), 100);
                cache.clear().expect("clear cache");
                assert_eq!(cache.total_bytes().expect("after clear"), 0);
            }
        }

        // 5. IndexedDbStore versioned stores, auto-increment, and CRUD across reopen
        {
            let idb_path = tmp.path.join("indexeddb.db");
            let origin = "https://idb.example";
            {
                let idb = IndexedDbStore::open(&idb_path).expect("open idb");
                assert_eq!(idb.get_db_version(origin, "app").expect("ver 0"), 0);
                idb.set_db_version(origin, "app", 3).expect("set ver 3");
                idb.create_store(origin, "app", "notes", Some("id"), true)
                    .expect("create notes");
                idb.create_store(origin, "app", "prefs", None, false)
                    .expect("create prefs");
                assert_eq!(
                    idb.list_stores(origin, "app").expect("list stores"),
                    vec!["notes".to_string(), "prefs".to_string()]
                );

                let k1 = idb
                    .put(origin, "app", "notes", None, r#"{"text":"first"}"#)
                    .expect("put 1");
                let k2 = idb
                    .put(origin, "app", "notes", None, r#"{"text":"second"}"#)
                    .expect("put 2");
                assert_eq!(k1, "1");
                assert_eq!(k2, "2");

                let pk = idb
                    .put(origin, "app", "prefs", Some("\"theme\""), r#""dark""#)
                    .expect("put pref");
                assert_eq!(pk, "\"theme\"");
            }
            {
                let idb = IndexedDbStore::open(&idb_path).expect("reopen idb");
                assert_eq!(idb.get_db_version(origin, "app").expect("ver 3"), 3);
                let k3 = idb
                    .put(origin, "app", "notes", None, r#"{"text":"third"}"#)
                    .expect("put 3");
                assert_eq!(k3, "3");
                assert_eq!(idb.count(origin, "app", "notes").expect("count"), 3);
                assert_eq!(
                    idb.get(origin, "app", "notes", "2").expect("get 2").as_deref(),
                    Some(r#"{"text":"second"}"#)
                );
                assert_eq!(
                    idb.get_all(origin, "app", "notes").expect("get_all"),
                    vec![
                        ("1".to_string(), r#"{"text":"first"}"#.to_string()),
                        ("2".to_string(), r#"{"text":"second"}"#.to_string()),
                        ("3".to_string(), r#"{"text":"third"}"#.to_string()),
                    ]
                );

                idb.delete(origin, "app", "notes", "2").expect("delete 2");
                assert!(idb.get(origin, "app", "notes", "2").expect("get deleted").is_none());
                assert_eq!(idb.count(origin, "app", "notes").expect("count 2"), 2);

                idb.clear(origin, "app", "notes").expect("clear notes");
                assert_eq!(idb.count(origin, "app", "notes").expect("count 0"), 0);
                let k4 = idb
                    .put(origin, "app", "notes", None, r#"{"text":"fourth"}"#)
                    .expect("put 4 monotonic");
                assert_eq!(k4, "4");

                idb.delete_store(origin, "app", "prefs").expect("delete prefs");
                assert_eq!(
                    idb.list_stores(origin, "app").expect("list after delete_store"),
                    vec!["notes".to_string()]
                );

                idb.delete_db(origin, "app").expect("delete_db");
                assert_eq!(idb.get_db_version(origin, "app").expect("ver after delete"), 0);
                assert!(idb.list_stores(origin, "app").expect("stores after delete").is_empty());
            }

            let mem_idb = IndexedDbStore::open_in_memory().expect("open in-memory idb");
            mem_idb.set_db_version(origin, "mem", 1).expect("mem ver");
            assert_eq!(mem_idb.get_db_version(origin, "mem").expect("get mem ver"), 1);
        }

        // 6. CacheStorageDb binary responses, cache lifecycle, and origin isolation
        {
            let cs_path = tmp.path.join("cache_storage.db");
            let origin = "https://pwa.example";
            let binary_body = vec![0x00, 0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0xFF, 0x00, 0x42];
            let entry_v1 = CacheStorageEntry {
                origin: origin.to_string(),
                cache_name: "v1".to_string(),
                req_url: "https://pwa.example/logo.png".to_string(),
                status: 200,
                status_text: "OK".to_string(),
                headers_json: r#"[["content-type","image/png"]]"#.to_string(),
                body: binary_body.clone(),
            };
            let entry_v2 = CacheStorageEntry {
                origin: origin.to_string(),
                cache_name: "v2".to_string(),
                req_url: "https://pwa.example/app.css".to_string(),
                status: 200,
                status_text: "OK".to_string(),
                headers_json: r#"[["content-type","text/css"]]"#.to_string(),
                body: b"body{color:#fff}".to_vec(),
            };
            {
                let cs = CacheStorageDb::open(&cs_path).expect("open cache_storage");
                cs.ensure_cache(origin, "v1").expect("ensure v1");
                assert!(cs.has_cache(origin, "v1").expect("has v1"));
                assert!(!cs.has_cache(origin, "v2").expect("no v2 yet"));
                assert_eq!(cs.cache_names(origin).expect("names v1"), vec!["v1".to_string()]);

                cs.put(&entry_v1).expect("put v1");
                cs.put(&entry_v2).expect("put v2");
            }
            {
                let cs = CacheStorageDb::open(&cs_path).expect("reopen cache_storage");
                assert_eq!(
                    cs.cache_names(origin).expect("names reopened"),
                    vec!["v1".to_string(), "v2".to_string()]
                );
                assert_eq!(
                    cs.keys(origin, "v1").expect("keys v1"),
                    vec!["https://pwa.example/logo.png".to_string()]
                );

                let matched = cs
                    .match_entry(origin, Some("v1"), "https://pwa.example/logo.png")
                    .expect("match v1")
                    .expect("entry v1");
                assert_eq!(matched, entry_v1);
                assert_eq!(matched.body, binary_body);

                let matched_any = cs
                    .match_entry(origin, None, "https://pwa.example/app.css")
                    .expect("match any")
                    .expect("entry v2");
                assert_eq!(matched_any, entry_v2);

                assert!(cs
                    .match_entry("https://other.example", None, "https://pwa.example/logo.png")
                    .expect("origin isolation")
                    .is_none());

                assert!(cs
                    .delete_entry(origin, "v1", "https://pwa.example/logo.png")
                    .expect("delete entry"));
                assert!(!cs
                    .delete_entry(origin, "v1", "https://pwa.example/logo.png")
                    .expect("delete missing entry"));
                assert!(cs
                    .match_entry(origin, Some("v1"), "https://pwa.example/logo.png")
                    .expect("match after delete")
                    .is_none());

                assert!(cs.delete_cache(origin, "v2").expect("delete v2"));
                assert!(!cs.has_cache(origin, "v2").expect("v2 deleted"));
                assert!(!cs.delete_cache(origin, "v2").expect("delete missing v2"));
            }

            let mem_cs = CacheStorageDb::open_in_memory().expect("in-memory cache_storage");
            mem_cs.ensure_cache(origin, "ephemeral").expect("ensure mem");
            assert!(mem_cs.has_cache(origin, "ephemeral").expect("has mem"));
        }
    }

    #[test]
    fn phase9_idb_secondary_indexes_unique_rollback_multi_entry_and_cascade_delete() {
        assert!(is_available(), "winsqlite3.dll must be available on Windows");
        let tmp = TempDir::new("madify_phase9_idb_indexes");
        let idb_path = tmp.path.join("indexeddb_phase9.db");
        let origin = "https://app.example";
        let other_origin = "https://other.example";
        let db_name = "main_db";

        {
            let idb = IndexedDbStore::open(&idb_path).expect("open idb");
            idb.set_db_version(origin, db_name, 1).expect("set ver");
            assert_eq!(
                idb.get_store_meta(origin, db_name, "users")
                    .expect("missing store meta"),
                None
            );

            idb.create_store(origin, db_name, "users", Some("\"id\""), true)
                .expect("create users");
            idb.create_store(
                origin,
                db_name,
                "composite",
                Some(r#"["tenant","id"]"#),
                false,
            )
            .expect("create composite");
            idb.create_store(origin, db_name, "kv", None, false)
                .expect("create kv");
            idb.create_store(other_origin, db_name, "users", Some("\"id\""), true)
                .expect("create other origin users");

            assert_eq!(
                idb.get_store_meta(origin, db_name, "users")
                    .expect("users meta"),
                Some(IdbStoreMeta {
                    key_path_json: Some("\"id\"".to_string()),
                    auto_inc: true,
                })
            );
            assert_eq!(
                idb.get_store_meta(origin, db_name, "composite")
                    .expect("composite meta"),
                Some(IdbStoreMeta {
                    key_path_json: Some(r#"["tenant","id"]"#.to_string()),
                    auto_inc: false,
                })
            );
            assert_eq!(
                idb.get_store_meta(origin, db_name, "kv").expect("kv meta"),
                Some(IdbStoreMeta {
                    key_path_json: None,
                    auto_inc: false,
                })
            );

            // Seed a pre-existing record so create_index backfills initial_entries atomically.
            let seed_key = idb
                .put(
                    origin,
                    db_name,
                    "users",
                    None,
                    r#"{"id":1,"email":"alice@example.com","tags":["rust","web"]}"#,
                )
                .expect("seed user 1");
            assert_eq!(seed_key, "1");

            // Reject unique create_index with duplicate index_key_json and verify rollback.
            let dup_init_err = idb
                .create_index(
                    origin,
                    db_name,
                    "users",
                    "by_email",
                    "\"email\"",
                    true,
                    false,
                    &[
                        ("\"dup@example.com\"".to_string(), "1".to_string()),
                        ("\"dup@example.com\"".to_string(), "2".to_string()),
                    ],
                )
                .expect_err("duplicate unique initial entries must fail");
            assert_eq!(
                dup_init_err,
                "ConstraintError: Unique index constraint violated"
            );
            assert_eq!(
                idb.get_index(origin, db_name, "users", "by_email")
                    .expect("get rolled-back index"),
                None
            );

            // Create indexes out of order and verify ASC ordering and initial deduplication.
            idb.create_index(
                origin,
                db_name,
                "users",
                "by_tags",
                "\"tags\"",
                false,
                true,
                &[
                    ("\"rust\"".to_string(), "1".to_string()),
                    ("\"web\"".to_string(), "1".to_string()),
                    ("\"rust\"".to_string(), "1".to_string()),
                ],
            )
            .expect("create by_tags");
            idb.create_index(
                origin,
                db_name,
                "users",
                "by_email",
                "\"email\"",
                true,
                false,
                &[("\"alice@example.com\"".to_string(), "1".to_string())],
            )
            .expect("create by_email");
            idb.create_index(
                origin,
                db_name,
                "users",
                "by_handle",
                "\"handles\"",
                true,
                true,
                &[
                    ("\"alice_h\"".to_string(), "1".to_string()),
                    ("\"alice_h\"".to_string(), "1".to_string()),
                ],
            )
            .expect("create unique multiEntry by_handle");
            idb.create_index(
                origin,
                db_name,
                "users",
                "by_compound",
                r#"["role","email"]"#,
                false,
                false,
                &[],
            )
            .expect("create by_compound");
            idb.create_index(
                other_origin,
                db_name,
                "users",
                "by_email",
                "\"email\"",
                true,
                false,
                &[],
            )
            .expect("create other origin by_email");

            let dup_name_err = idb
                .create_index(
                    origin,
                    db_name,
                    "users",
                    "by_email",
                    "\"email\"",
                    true,
                    false,
                    &[],
                )
                .expect_err("duplicate index_name must fail");
            assert_eq!(dup_name_err, "ConstraintError: Index already exists");

            assert_eq!(
                idb.list_indexes(origin, db_name, "users")
                    .expect("list indexes"),
                vec![
                    IdbIndexMeta {
                        index_name: "by_compound".to_string(),
                        key_path_json: r#"["role","email"]"#.to_string(),
                        unique: false,
                        multi_entry: false,
                    },
                    IdbIndexMeta {
                        index_name: "by_email".to_string(),
                        key_path_json: "\"email\"".to_string(),
                        unique: true,
                        multi_entry: false,
                    },
                    IdbIndexMeta {
                        index_name: "by_handle".to_string(),
                        key_path_json: "\"handles\"".to_string(),
                        unique: true,
                        multi_entry: true,
                    },
                    IdbIndexMeta {
                        index_name: "by_tags".to_string(),
                        key_path_json: "\"tags\"".to_string(),
                        unique: false,
                        multi_entry: true,
                    },
                ]
            );
            assert_eq!(
                idb.get_index_entries(origin, db_name, "users", "by_tags")
                    .expect("initial by_tags"),
                vec![
                    IdbIndexEntry {
                        index_key_json: "\"rust\"".to_string(),
                        primary_key_json: "1".to_string(),
                        val_json:
                            r#"{"id":1,"email":"alice@example.com","tags":["rust","web"]}"#
                                .to_string(),
                    },
                    IdbIndexEntry {
                        index_key_json: "\"web\"".to_string(),
                        primary_key_json: "1".to_string(),
                        val_json:
                            r#"{"id":1,"email":"alice@example.com","tags":["rust","web"]}"#
                                .to_string(),
                    },
                ]
            );

            // Missing store and missing key on non-autoInc store must error.
            assert!(idb
                .put_with_indexes(origin, db_name, "missing", Some("1"), "{}", false, |_, v, _| {
                    Ok((v.to_string(), Vec::new()))
                })
                .is_err());
            assert!(idb
                .put_with_indexes(origin, db_name, "kv", None, "{}", false, |_, v, _| {
                    Ok((v.to_string(), Vec::new()))
                })
                .is_err());

            // is_add rejects existing primary key without mutating records or indexes.
            let add_dup = idb
                .put_with_indexes(
                    origin,
                    db_name,
                    "users",
                    Some("1"),
                    r#"{"id":1,"email":"other@example.com"}"#,
                    true,
                    |_, v, _| {
                        Ok((
                            v.to_string(),
                            vec![("by_email".to_string(), vec!["\"other@example.com\"".to_string()])],
                        ))
                    },
                )
                .expect_err("add existing primary key must fail");
            assert_eq!(add_dup, "ConstraintError: Key already exists");

            // Auto-increment put_with_indexes with unique collision rolls back next_id, record, and sibling indexes.
            let unique_fail = idb
                .put_with_indexes(
                    origin,
                    db_name,
                    "users",
                    None,
                    r#"{"email":"alice@example.com","tags":["rolled_back"]}"#,
                    true,
                    |rk, _v, indexes| {
                        assert_eq!(rk, "2");
                        assert_eq!(indexes.len(), 4);
                        Ok((
                            format!(r#"{{"id":{rk},"email":"alice@example.com"}}"#),
                            vec![
                                ("by_tags".to_string(), vec!["\"rolled_back\"".to_string()]),
                                (
                                    "by_email".to_string(),
                                    vec!["\"alice@example.com\"".to_string()],
                                ),
                            ],
                        ))
                    },
                )
                .expect_err("colliding unique email must roll back");
            assert_eq!(
                unique_fail,
                "ConstraintError: Unique index constraint violated"
            );
            assert!(idb.get(origin, db_name, "users", "2").expect("get 2").is_none());
            assert_eq!(
                idb.get_index_entries(origin, db_name, "users", "by_tags")
                    .expect("by_tags after rollback")
                    .len(),
                2
            );

            // Next auto-increment insert gets id 2 because failed tx rolled back next_id.
            let k2 = idb
                .put_with_indexes(
                    origin,
                    db_name,
                    "users",
                    None,
                    r#"{"email":"bob@example.com","tags":["rust","sql","rust"]}"#,
                    true,
                    |rk, _v, _| {
                        Ok((
                            format!(
                                r#"{{"id":{rk},"email":"bob@example.com","tags":["rust","sql","rust"]}}"#
                            ),
                            vec![
                                (
                                    "by_email".to_string(),
                                    vec!["\"bob@example.com\"".to_string()],
                                ),
                                (
                                    "by_handle".to_string(),
                                    vec!["\"bob_h\"".to_string(), "\"bob_h\"".to_string()],
                                ),
                                (
                                    "by_tags".to_string(),
                                    vec![
                                        "\"rust\"".to_string(),
                                        "\"sql\"".to_string(),
                                        "\"rust\"".to_string(),
                                    ],
                                ),
                            ],
                        ))
                    },
                )
                .expect("put user 2");
            assert_eq!(k2, "2");

            // Explicit numeric key 10 advances next_id to 11.
            let k10 = idb
                .put_with_indexes(
                    origin,
                    db_name,
                    "users",
                    Some("10"),
                    r#"{"id":10,"email":"carol@example.com"}"#,
                    true,
                    |_, v, _| {
                        Ok((
                            v.to_string(),
                            vec![(
                                "by_email".to_string(),
                                vec!["\"carol@example.com\"".to_string()],
                            )],
                        ))
                    },
                )
                .expect("put user 10");
            assert_eq!(k10, "10");

            let k11 = idb
                .put_with_indexes(
                    origin,
                    db_name,
                    "users",
                    None,
                    r#"{"email":"dave@example.com"}"#,
                    true,
                    |rk, _, _| {
                        Ok((
                            format!(r#"{{"id":{rk},"email":"dave@example.com"}}"#),
                            vec![(
                                "by_email".to_string(),
                                vec!["\"dave@example.com\"".to_string()],
                            )],
                        ))
                    },
                )
                .expect("put user 11");
            assert_eq!(k11, "11");

            // Updating an existing record to collide with another record's unique multiEntry key rolls back cleanly.
            let update_conflict = idb
                .put_with_indexes(
                    origin,
                    db_name,
                    "users",
                    Some("2"),
                    r#"{"id":2,"email":"bob@example.com","handles":["alice_h"]}"#,
                    false,
                    |_, v, _| {
                        Ok((
                            v.to_string(),
                            vec![
                                (
                                    "by_email".to_string(),
                                    vec!["\"bob@example.com\"".to_string()],
                                ),
                                (
                                    "by_handle".to_string(),
                                    vec!["\"alice_h\"".to_string()],
                                ),
                                ("by_tags".to_string(), vec!["\"changed\"".to_string()]),
                            ],
                        ))
                    },
                )
                .expect_err("colliding unique multiEntry update must roll back");
            assert_eq!(
                update_conflict,
                "ConstraintError: Unique index constraint violated"
            );
            assert!(idb
                .get_index_entries(origin, db_name, "users", "by_tags")
                .expect("by_tags preserved after update rollback")
                .iter()
                .any(|e| e.primary_key_json == "2" && e.index_key_json == "\"sql\""));

            // Updating an existing record with the same unique email and new tags replaces old tags cleanly.
            idb.put_with_indexes(
                origin,
                db_name,
                "users",
                Some("2"),
                r#"{"id":2,"email":"bob@example.com","tags":["sqlite"]}"#,
                false,
                |_, v, _| {
                    Ok((
                        v.to_string(),
                        vec![
                            (
                                "by_email".to_string(),
                                vec!["\"bob@example.com\"".to_string()],
                            ),
                            ("by_handle".to_string(), vec!["\"bob_h\"".to_string()]),
                            ("by_tags".to_string(), vec!["\"sqlite\"".to_string()]),
                        ],
                    ))
                },
            )
            .expect("update user 2 without self-conflict");
            let tags_after_update = idb
                .get_index_entries(origin, db_name, "users", "by_tags")
                .expect("by_tags after update");
            assert_eq!(
                tags_after_update
                    .iter()
                    .filter(|e| e.primary_key_json == "2")
                    .map(|e| e.index_key_json.as_str())
                    .collect::<Vec<_>>(),
                vec!["\"sqlite\""]
            );

            // Non-multiEntry unique index rejects duplicate keys in the same batch.
            let batch_dup = idb
                .put_with_indexes(
                    origin,
                    db_name,
                    "users",
                    Some("10"),
                    r#"{"id":10,"email":"carol@example.com"}"#,
                    false,
                    |_, v, _| {
                        Ok((
                            v.to_string(),
                            vec![(
                                "by_email".to_string(),
                                vec![
                                    "\"carol@example.com\"".to_string(),
                                    "\"carol@example.com\"".to_string(),
                                ],
                            )],
                        ))
                    },
                )
                .expect_err("duplicate batch keys on non-multiEntry unique index must fail");
            assert_eq!(
                batch_dup,
                "ConstraintError: Unique index constraint violated"
            );

            // Insert into other origin to confirm isolation during cascades.
            idb.put_with_indexes(
                other_origin,
                db_name,
                "users",
                None,
                r#"{"email":"alice@example.com"}"#,
                true,
                |rk, _, _| {
                    Ok((
                        format!(r#"{{"id":{rk},"email":"alice@example.com"}}"#),
                        vec![(
                            "by_email".to_string(),
                            vec!["\"alice@example.com\"".to_string()],
                        )],
                    ))
                },
            )
            .expect("other origin put");
        }

        // Reopen from disk and verify persistence + delete/delete_keys/clear/delete_index/delete_store/delete_db cascades.
        {
            let idb = IndexedDbStore::open(&idb_path).expect("reopen idb");
            assert_eq!(
                idb.list_indexes(origin, db_name, "users")
                    .expect("list indexes reopened")
                    .len(),
                4
            );
            assert_eq!(
                idb.get_index_entries(origin, db_name, "users", "by_email")
                    .expect("by_email reopened")
                    .len(),
                4
            );

            // delete_index removes index meta & entries while preserving records and sibling indexes.
            assert!(idb
                .delete_index(origin, db_name, "users", "by_compound")
                .expect("delete by_compound"));
            assert!(!idb
                .delete_index(origin, db_name, "users", "by_compound")
                .expect("delete missing by_compound"));
            assert_eq!(
                idb.get_index(origin, db_name, "users", "by_compound")
                    .expect("deleted index gone"),
                None
            );

            // Single delete removes record and its index entries, releasing its unique email.
            idb.delete(origin, db_name, "users", "1").expect("delete 1");
            assert!(!idb
                .get_index_entries(origin, db_name, "users", "by_email")
                .expect("by_email after delete 1")
                .iter()
                .any(|e| e.primary_key_json == "1"));
            idb.put_with_indexes(
                origin,
                db_name,
                "users",
                Some("12"),
                r#"{"id":12,"email":"alice@example.com"}"#,
                true,
                |_, v, _| {
                    Ok((
                        v.to_string(),
                        vec![(
                            "by_email".to_string(),
                            vec!["\"alice@example.com\"".to_string()],
                        )],
                    ))
                },
            )
            .expect("reclaim released unique email");

            // delete_keys atomically deletes multiple records and their index entries.
            idb.delete_keys(origin, db_name, "users", &[])
                .expect("delete_keys empty");
            idb.delete_keys(
                origin,
                db_name,
                "users",
                &["10".to_string(), "11".to_string()],
            )
            .expect("delete_keys 10 and 11");
            assert_eq!(idb.count(origin, db_name, "users").expect("count after batch"), 2);
            assert_eq!(
                idb.get_index_entries(origin, db_name, "users", "by_email")
                    .expect("by_email after batch")
                    .len(),
                2
            );

            // clear removes all records & index entries while keeping index definitions intact.
            idb.clear(origin, db_name, "users").expect("clear users");
            assert_eq!(idb.count(origin, db_name, "users").expect("count 0"), 0);
            assert!(idb
                .get_index_entries(origin, db_name, "users", "by_email")
                .expect("by_email empty after clear")
                .is_empty());
            assert_eq!(
                idb.list_indexes(origin, db_name, "users")
                    .expect("indexes kept after clear")
                    .len(),
                3
            );

            // Store still auto-increments monotonically and populates indexes after clear.
            let k13 = idb
                .put_with_indexes(
                    origin,
                    db_name,
                    "users",
                    None,
                    r#"{"email":"postclear@example.com"}"#,
                    true,
                    |rk, _, _| {
                        Ok((
                            format!(r#"{{"id":{rk},"email":"postclear@example.com"}}"#),
                            vec![(
                                "by_email".to_string(),
                                vec!["\"postclear@example.com\"".to_string()],
                            )],
                        ))
                    },
                )
                .expect("put after clear");
            assert_eq!(k13, "13");
            assert_eq!(
                idb.get_index_entries(origin, db_name, "users", "by_email")
                    .expect("by_email after clear put")
                    .len(),
                1
            );

            // delete_store cascades records, indexes, and index entries for that store only.
            idb.create_index(
                origin,
                db_name,
                "composite",
                "by_tenant",
                "\"tenant\"",
                false,
                false,
                &[],
            )
            .expect("create composite index");
            idb.delete_store(origin, db_name, "users")
                .expect("delete users store");
            assert!(idb
                .list_indexes(origin, db_name, "users")
                .expect("users indexes removed")
                .is_empty());
            assert!(idb
                .get_index_entries(origin, db_name, "users", "by_email")
                .expect("users entries removed")
                .is_empty());
            assert_eq!(
                idb.list_indexes(origin, db_name, "composite")
                    .expect("sibling store index preserved")
                    .len(),
                1
            );

            // delete_db cascades all stores, records, indexes, and entries for (origin, db_name) only.
            idb.delete_db(origin, db_name).expect("delete_db");
            assert!(idb
                .list_indexes(origin, db_name, "composite")
                .expect("composite indexes removed by delete_db")
                .is_empty());
            assert_eq!(
                idb.get_index_entries(other_origin, db_name, "users", "by_email")
                    .expect("other origin entries preserved")
                    .len(),
                1
            );
        }
    }
}
