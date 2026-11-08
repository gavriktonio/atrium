//! Loads the statically linked sqlite-vec extension into a connection.

use std::ffi::{CStr, c_char, c_int};

use lifehub_core::{Error, Result};
use rusqlite::{Connection, ffi};

type InitFn = unsafe extern "C" fn(
    *mut ffi::sqlite3,
    *mut *mut c_char,
    *const ffi::sqlite3_api_routines,
) -> c_int;

/// Registers `vec0` and the `vec_*` functions on this connection (no-op if
/// already there). Works on the hub's shared [`lifehub_store::Db`]
/// connection, so nothing global has to happen before it is opened.
pub(crate) fn load(conn: &Connection) -> Result<()> {
    if version(conn).is_some() {
        return Ok(());
    }
    init(conn)?;
    version(conn)
        .map(|_| ())
        .ok_or_else(|| Error::Config("sqlite-vec did not register".into()))
}

/// Runs sqlite-vec's entry point on `conn`, unconditionally.
#[allow(unsafe_code)]
pub(crate) fn init(conn: &Connection) -> Result<()> {
    let mut err_msg: *mut c_char = std::ptr::null_mut();
    // SAFETY: the `sqlite-vec` crate compiles sqlite-vec.c with SQLITE_CORE,
    // so its init function calls the bundled SQLite directly and ignores the
    // API-routines pointer. Its real signature is the standard extension
    // entry point; the crate declares it without arguments, hence the cast.
    // `conn.handle()` is a valid, open connection for the duration of the
    // call, and `err_msg` is a valid `char**` it may write an
    // sqlite3_malloc'd message through.
    let rc = unsafe {
        let init: InitFn = std::mem::transmute(sqlite_vec::sqlite3_vec_init as *const ());
        init(conn.handle(), &mut err_msg, std::ptr::null())
    };
    let message = if err_msg.is_null() {
        None
    } else {
        // SAFETY: a non-null message is a NUL-terminated string allocated by
        // SQLite; we copy it and free it exactly once with sqlite3_free.
        unsafe {
            let text = CStr::from_ptr(err_msg).to_string_lossy().into_owned();
            ffi::sqlite3_free(err_msg.cast());
            Some(text)
        }
    };
    if rc != ffi::SQLITE_OK {
        return Err(Error::Config(format!(
            "sqlite-vec init failed (code {rc}): {}",
            message.as_deref().unwrap_or("no message")
        )));
    }
    Ok(())
}

pub(crate) fn version(conn: &Connection) -> Option<String> {
    conn.query_row("SELECT vec_version()", [], |r| r.get(0))
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_once() {
        let conn = Connection::open_in_memory().unwrap();
        load(&conn).unwrap();
        load(&conn).unwrap();
        assert!(version(&conn).unwrap().starts_with('v'));
    }

    /// SQLite refuses to redefine a function while a statement is running.
    /// A clashing `vec_distance_l2` makes sqlite-vec's init fail after
    /// registering `vec_version`, and it reports through `pzErrMsg`. This
    /// used to dereference a null pointer and crash.
    #[test]
    fn init_failure_returns_the_message() {
        use rusqlite::functions::FunctionFlags;
        let conn = Connection::open_in_memory().unwrap();
        conn.create_scalar_function("vec_distance_l2", 2, FunctionFlags::SQLITE_UTF8, |_| {
            Ok(0.0)
        })
        .unwrap();
        let mut stmt = conn
            .prepare("WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c LIMIT 5) SELECT x FROM c")
            .unwrap();
        let mut rows = stmt.query([]).unwrap();
        rows.next().unwrap();
        let err = init(&conn).unwrap_err().to_string();
        assert!(err.contains("vec_distance_l2"), "{err}");
        drop(rows);
        drop(stmt);
        // The connection is still usable afterwards.
        conn.query_row("SELECT 1", [], |r| r.get::<_, i64>(0))
            .unwrap();
    }
}
