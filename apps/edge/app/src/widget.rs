//! The Today widget on macOS and Android (ADR 0027). What it shows is
//! worked out in `atrium_edge_client::widget`; this module keeps its
//! snapshot current and turns its taps into the dashboard's queued writes:
//!
//! - After the views, the connection or the preferences change, the
//!   snapshot is built again (a second later, so a burst of changes makes
//!   one) and written to `widget/today.json` in the app's data folder.
//! - When what it shows changed, the widget is asked to reload. On macOS
//!   that is `WidgetCenter`, through `libAtriumWidget.dylib` in the
//!   bundle's Frameworks (WidgetKit only takes that call from the app's
//!   own process). On Android the app writes `widget/reload`, which the
//!   widget's file observer (started with the activity) answers by
//!   drawing every Today widget again. Changes that only move the sync
//!   time do not reload it.
//! - A tap on a status icon writes `widget/actions/<n>.json` and wakes the
//!   app: a Darwin notification from the macOS widget's App Intent, a JNI
//!   call (`WidgetBridge.wake`) from the Android widget. The app takes the
//!   file and steps the task with `Dashboard::update_task`, so the change
//!   is shown at once, sent with an idempotency key and queued while
//!   offline, like a click in the window.
//! - The filter is one for the window and every widget (`ui.focus`,
//!   `ui.todayScope`). A chip tap writes `widget/state.json` and wakes the
//!   app the same way; the app saves it to the preferences, so the window
//!   follows (`prefs:changed`), and the snapshot then names it. A change
//!   of filter in the window reloads the widget at once.
//! - On Android the widget also refreshes in the background (ADR 0038):
//!   its job calls `WidgetBridge.refresh` every 15 minutes and after a tap
//!   made while the app is not running. With the app running in the
//!   process, its dashboard fetches and its loop writes; without it, a
//!   dashboard over the same files takes the taps, sends them, fetches
//!   what the widget shows and writes the snapshot, with no window.
//!
//! The macOS widget extension is sandboxed: it reaches only `widget/`, by
//! a temporary exception in its entitlements (no App Group, since the app
//! is not signed by a team). See `apps/edge/widget/macos`. The Android
//! widget runs in the app's own process and reads the same folder; see
//! `apps/edge/app/gen/android/app/src/main/java/dev/atrium/edge/widget`.

use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use atrium_edge_client::widget::{Scope, Widget, Written};
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::Notify;

use crate::dashboard;

/// How long a change waits for others before the snapshot is built.
const SETTLE: Duration = Duration::from_millis(1200);
/// The fewest seconds between two reloads the app asks for (WidgetKit
/// budgets them, and a phone's widget need not redraw for every sync); a
/// tap on the widget is answered at once.
const MIN_RELOAD: Duration = Duration::from_secs(20);
/// Built again at least this often: the date, holds that run out, "as of".
const TICK: Duration = Duration::from_secs(60);

pub struct State {
    widget: Widget,
    dirty: Notify,
    /// A turn of the loop wrote the snapshot (and reloaded the widget if
    /// it changed).
    written: Notify,
}

/// Wakes the loop when the widget wrote an action (the Darwin notification,
/// or the Android widget's JNI call).
static ACTIONS: OnceLock<Arc<Notify>> = OnceLock::new();

extern "C" fn on_action() {
    if let Some(n) = ACTIONS.get() {
        n.notify_one();
    }
}

pub fn setup(app: &AppHandle, data_dir: &Path) {
    let state = Arc::new(State {
        widget: Widget::new(data_dir.join("widget")),
        dirty: Notify::new(),
        written: Notify::new(),
    });
    app.manage(state.clone());
    #[cfg(target_os = "android")]
    let _ = LIVE.set(app.clone());
    let actions = ACTIONS.get_or_init(|| Arc::new(Notify::new())).clone();
    let bridge = bridge::load(state.widget.dir());
    match &bridge {
        Some(b) => b.observe(on_action),
        None => {
            tracing::info!("no widget bridge in the bundle: the widget reloads on its own schedule")
        }
    }
    tauri::async_runtime::spawn(run(app.clone(), state, actions, bridge));
}

/// The running app, for a background refresh in its process.
#[cfg(target_os = "android")]
static LIVE: OnceLock<AppHandle> = OnceLock::new();

/// One background refresh at a time without the app.
#[cfg(target_os = "android")]
static ALONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The longest a background refresh runs; the snapshot is written with the
/// widget's taps before it fetches.
#[cfg(target_os = "android")]
const REFRESH_LIMIT: Duration = Duration::from_secs(45);
/// How long a background refresh waits for each of the hub's answers.
#[cfg(target_os = "android")]
const ALONE_TIMEOUT: Duration = Duration::from_secs(15);
/// How long it waits for the running app to write the snapshot.
#[cfg(target_os = "android")]
const WRITTEN_WAIT: Duration = Duration::from_secs(5);

/// Android's background refresh (`WidgetBridge.refresh`, ADR 0038): with
/// the app running in this process, its dashboard fetches and sends, and
/// its loop writes the snapshot and takes the widget's taps; without it,
/// the dashboard over the same files does it once, with no window.
/// Answers whether the snapshot was written.
#[cfg(target_os = "android")]
async fn refresh(data_dir: &Path) -> bool {
    if let Some(app) = LIVE.get() {
        let dash = app.state::<dashboard::State>().dash.clone();
        atrium_edge_client::widget::sync(&dash, Vec::new()).await;
        let state = app.state::<Arc<State>>().inner().clone();
        let written = state.written.notified();
        tokio::pin!(written);
        written.as_mut().enable();
        on_action();
        return tokio::time::timeout(WRITTEN_WAIT, written).await.is_ok();
    }
    let _one = ALONE.lock().await;
    let url = std::fs::read_to_string(data_dir.join("edge.yaml"))
        .ok()
        .and_then(|t| atrium_edge_client::Settings::from_yaml(&t).ok())
        .and_then(|s| s.hub_url);
    let (Some(url), Some(token)) = (url, crate::token::load(data_dir)) else {
        tracing::info!("widget refresh: not paired");
        return false;
    };
    let client =
        atrium_edge_client::HubClient::with_agent(&url, &token, ALONE_TIMEOUT, crate::AGENT);
    let hub = Arc::new(atrium_edge_client::SharedClient::new(
        Some(url),
        Some(client),
    ));
    let dash = match crate::open_dashboard(data_dir, hub, Arc::new(Quiet)) {
        Ok(d) => d,
        Err(e) => {
            tracing::warn!(error = %e, "cannot open the dashboard for the widget");
            return false;
        }
    };
    let prefs = atrium_edge_client::FilePrefs::new(data_dir.join("prefs.json"));
    let widget = Widget::new(data_dir.join("widget"));
    let update = atrium_edge_client::widget::refresh(&widget, &dash, &prefs).await;
    match &update.written {
        Ok(_) => tracing::info!(
            reachable = ?dash.connection().reachable,
            "widget refresh without the app: snapshot written"
        ),
        Err(e) => tracing::warn!(error = %e, "cannot write the widget's snapshot"),
    }
    update.written.is_ok()
}

/// No window to tell: a background refresh's dashboard changes only files.
#[cfg(target_os = "android")]
struct Quiet;

#[cfg(target_os = "android")]
impl atrium_edge_client::Sink for Quiet {
    fn views_changed(&self, _: &[atrium_edge_client::ViewKey]) {}
    fn write_settled(&self, _: &atrium_edge_client::Settled) {}
    fn connection_changed(&self, _: &atrium_edge_client::Connection) {}
}

/// Something the widget shows may have changed.
pub fn changed(app: &AppHandle) {
    if let Some(s) = app.try_state::<Arc<State>>() {
        s.dirty.notify_one();
    }
}

/// A write was refused: a task finished from the widget is not held.
pub fn refused(app: &AppHandle, target: &str) {
    if let Some(s) = app.try_state::<Arc<State>>() {
        s.widget.forget(target);
        s.dirty.notify_one();
    }
}

async fn run(
    app: AppHandle,
    state: Arc<State>,
    actions: Arc<Notify>,
    bridge: Option<bridge::Bridge>,
) {
    let mut last_reload: Option<Instant> = None;
    let mut owed = false;
    // The filter the widget last showed: a new one is drawn at once.
    let mut shown: Option<(String, Scope)> = None;
    // Taps made while the app was not running.
    let mut tapped = true;
    loop {
        let dash = app.state::<dashboard::State>().dash.clone();
        let store = app.state::<dashboard::State>().prefs.clone();
        let update = state
            .widget
            .update(&dash, store.as_ref(), tapped, chrono::Utc::now());
        if !update.sends.is_empty() {
            let d = dash.clone();
            tauri::async_runtime::spawn(async move {
                for id in update.sends {
                    d.send(id).await;
                }
            });
        }
        if let Some(saved) = &update.saved {
            let _ = app.emit("prefs:changed", saved);
        }
        let snapshot = update.snapshot;
        match &update.written {
            Ok(Written::Changed) => owed = true,
            Ok(Written::Quiet | Written::Unchanged) => {}
            Err(e) => tracing::warn!(error = %e, "cannot write the widget's snapshot"),
        }
        let now_shown = Some((snapshot.filter.clone(), snapshot.scope));
        let refiltered = shown.is_some() && shown != now_shown;
        shown = now_shown;
        if owed && (tapped || refiltered || last_reload.is_none_or(|t| t.elapsed() >= MIN_RELOAD)) {
            if let Some(b) = &bridge {
                b.reload();
            }
            last_reload = Some(Instant::now());
            owed = false;
        }
        state.written.notify_waiters();
        let wait = if owed {
            MIN_RELOAD.saturating_sub(last_reload.map_or(Duration::ZERO, |t| t.elapsed()))
        } else {
            TICK
        };
        tapped = false;
        tokio::select! {
            () = actions.notified() => tapped = true,
            () = state.dirty.notified() => tokio::time::sleep(SETTLE).await,
            () = tokio::time::sleep(wait) => {}
        }
    }
}

/// `libAtriumWidget.dylib` (`apps/edge/widget/macos/Bridge.swift`):
/// `WidgetCenter` and the widget's Darwin notification, loaded at run time
/// so that the Rust build needs no Swift.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)] // dlopen/dlsym and two calls into the bridge; each block says why it is sound
mod bridge {
    use std::ffi::{CStr, CString, c_char, c_int, c_void};
    use std::os::unix::ffi::OsStrExt;

    unsafe extern "C" {
        fn dlopen(path: *const c_char, mode: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
        fn dlerror() -> *const c_char;
    }
    const RTLD_NOW: c_int = 0x2;

    pub struct Bridge {
        reload: extern "C" fn(),
        observe: extern "C" fn(extern "C" fn()),
    }

    impl Bridge {
        /// Asks WidgetKit to reload the Today widget.
        pub fn reload(&self) {
            (self.reload)();
        }

        /// Calls `f` (on a background queue) whenever the widget writes an
        /// action.
        pub fn observe(&self, f: extern "C" fn()) {
            (self.observe)(f);
        }
    }

    fn error() -> String {
        // SAFETY: dlerror returns null or a NUL-terminated string that stays
        // valid until the next dl* call on this thread.
        let e = unsafe { dlerror() };
        if e.is_null() {
            "unknown error".into()
        } else {
            // SAFETY: checked non-null above; NUL-terminated by contract.
            unsafe { CStr::from_ptr(e) }.to_string_lossy().into_owned()
        }
    }

    pub fn load(_dir: &std::path::Path) -> Option<Bridge> {
        let exe = std::env::current_exe().ok()?;
        let path = exe
            .parent()?
            .parent()?
            .join("Frameworks")
            .join("libAtriumWidget.dylib");
        if !path.exists() {
            return None;
        }
        let c = CString::new(path.as_os_str().as_bytes()).ok()?;
        // SAFETY: a valid NUL-terminated path; the library has no
        // initialisers beyond the Swift runtime's.
        let handle = unsafe { dlopen(c.as_ptr(), RTLD_NOW) };
        if handle.is_null() {
            tracing::warn!(path = %path.display(), error = error(), "cannot load the widget bridge");
            return None;
        }
        // SAFETY: a handle dlopen returned and NUL-terminated names.
        let reload = unsafe { dlsym(handle, c"atrium_widget_reload".as_ptr()) };
        // SAFETY: as above.
        let observe = unsafe { dlsym(handle, c"atrium_widget_observe".as_ptr()) };
        if reload.is_null() || observe.is_null() {
            tracing::warn!(error = error(), "the widget bridge lacks its functions");
            return None;
        }
        // SAFETY: Bridge.swift exports both with `@_cdecl` and exactly these
        // C signatures: `void (void)` and `void (void (*)(void))`. The
        // library is never closed, so the pointers stay valid.
        Some(unsafe {
            Bridge {
                reload: std::mem::transmute::<*mut c_void, extern "C" fn()>(reload),
                observe: std::mem::transmute::<*mut c_void, extern "C" fn(extern "C" fn())>(
                    observe,
                ),
            }
        })
    }
}

/// The Android widget (`dev.atrium.edge.widget` in `gen/android`) lives in
/// the app's process. A reload is the file `widget/reload`, which the
/// widget's `FileObserver` watches; a tap calls `WidgetBridge.wake` over
/// JNI, which wakes the loop.
#[cfg(target_os = "android")]
mod bridge {
    use std::ffi::c_void;
    use std::path::{Path, PathBuf};

    use jni::JNIEnv;
    use jni::objects::{JClass, JString};
    use jni::sys::{JNI_FALSE, JNI_TRUE, jboolean};

    pub struct Bridge {
        file: PathBuf,
    }

    impl Bridge {
        /// Asks the widget to draw itself again: a new `reload` file,
        /// written beside and moved into place, so the observer sees one
        /// event.
        pub fn reload(&self) {
            let tmp = self.file.with_extension("tmp");
            let stamp = chrono::Utc::now().timestamp_millis().to_string();
            if let Err(e) =
                std::fs::write(&tmp, stamp).and_then(|()| std::fs::rename(&tmp, &self.file))
            {
                tracing::warn!(error = %e, "cannot ask the widget to reload");
            }
        }

        /// The widget calls [`Java_dev_atrium_edge_widget_WidgetBridge_wake`]
        /// itself: nothing to register.
        pub fn observe(&self, _f: extern "C" fn()) {}
    }

    pub fn load(dir: &Path) -> Option<Bridge> {
        Some(Bridge {
            file: dir.join("reload"),
        })
    }

    /// `WidgetBridge.wake()` (a `@JvmStatic external fun`): the widget
    /// wrote a tap or a filter. Called on the widget's thread; it only
    /// wakes the loop. False when the app has not started in this process
    /// (a background refresh may have loaded the library without it).
    #[allow(unsafe_code)] // an exported symbol the JVM looks up by name; it takes no arguments it reads
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_dev_atrium_edge_widget_WidgetBridge_wake(
        _env: *mut c_void,
        _class: *mut c_void,
    ) -> jboolean {
        if super::ACTIONS.get().is_none() {
            return JNI_FALSE;
        }
        super::on_action();
        JNI_TRUE
    }

    /// `WidgetBridge.refresh(dataDir)` (ADR 0038), from the widget's
    /// background job, on its worker thread: blocks until the snapshot is
    /// written (true) or the refresh gave up.
    #[allow(unsafe_code)] // an exported symbol the JVM looks up by name
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_dev_atrium_edge_widget_WidgetBridge_refresh(
        mut env: JNIEnv,
        _class: JClass,
        data_dir: JString,
    ) -> jboolean {
        logcat::init();
        let Ok(dir) = env.get_string(&data_dir).map(String::from) else {
            tracing::warn!("widget refresh: no data folder");
            return JNI_FALSE;
        };
        // A panic must not unwind into the JVM.
        let done = std::panic::catch_unwind(|| {
            // The timer is made inside the runtime.
            tauri::async_runtime::block_on(async {
                tokio::time::timeout(super::REFRESH_LIMIT, super::refresh(Path::new(&dir)))
                    .await
                    .unwrap_or(false)
            })
        });
        match done {
            Ok(true) => JNI_TRUE,
            Ok(false) => JNI_FALSE,
            Err(_) => {
                tracing::error!("the widget's background refresh panicked");
                JNI_FALSE
            }
        }
    }

    /// Rust's log in logcat (tag `Atrium`) for a background refresh: the
    /// activity, which sends stdout there, may not have started.
    mod logcat {
        use std::ffi::{CString, c_char, c_int};
        use std::io::Write;

        #[allow(unsafe_code)] // liblog's C function, called once in Line::drop
        #[link(name = "log")]
        unsafe extern "C" {
            fn __android_log_write(prio: c_int, tag: *const c_char, text: *const c_char) -> c_int;
        }
        const INFO: c_int = 4;

        /// One event, written to logcat when it is complete.
        struct Line(Vec<u8>);

        impl Write for Line {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.extend_from_slice(buf);
                Ok(buf.len())
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        impl Drop for Line {
            #[allow(unsafe_code)] // one call into liblog with two NUL-terminated strings
            fn drop(&mut self) {
                self.0.retain(|&b| b != 0);
                let Ok(text) = CString::new(std::mem::take(&mut self.0)) else {
                    return;
                };
                // SAFETY: both pointers are NUL-terminated strings that
                // outlive the call; liblog copies them.
                unsafe { __android_log_write(INFO, c"Atrium".as_ptr(), text.as_ptr()) };
            }
        }

        /// Sends `tracing`, and panics, to logcat unless the app already
        /// set it up.
        pub fn init() {
            let set = tracing_subscriber::fmt()
                .with_env_filter(tracing_subscriber::EnvFilter::new("info"))
                .with_ansi(false)
                .without_time()
                .with_writer(|| Line(Vec::new()))
                .try_init();
            if set.is_ok() {
                std::panic::set_hook(Box::new(|p| tracing::error!("{p}")));
            }
        }
    }
}
