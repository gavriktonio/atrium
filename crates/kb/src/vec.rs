//! Loads the statically linked sqlite-vec extension into a connection.

use std::ffi::{c_char, c_int};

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
#[allow(unsafe_code)]
pub(crate) fn load(conn: &Connection) -> Result<()> {
    if version(conn).is_some() {
        return Ok(());
    }
    // SAFETY: the `sqlite-vec` crate compiles sqlite-vec.c with SQLITE_CORE,
    // so its init function calls the bundled SQLite directly and ignores the
    // API-routines pointer. Its real signature is the standard extension
    // entry point; the crate declares it without arguments, hence the cast.
    // `conn.handle()` is a valid, open connection for the duration of the call.
    let rc = unsafe {
        let init: InitFn = std::mem::transmute(sqlite_vec::sqlite3_vec_init as *const ());
        init(conn.handle(), std::ptr::null_mut(), std::ptr::null())
    };
    if rc != ffi::SQLITE_OK {
        return Err(Error::Config(format!("sqlite-vec init failed: code {rc}")));
    }
    version(conn)
        .map(|_| ())
        .ok_or_else(|| Error::Config("sqlite-vec did not register".into()))
}

pub(crate) fn version(conn: &Connection) -> Option<String> {
    conn.query_row("SELECT vec_version()", [], |r| r.get(0))
        .ok()
}
