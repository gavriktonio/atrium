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
//!
//! The macOS widget extension is sandboxed: it reaches only `widget/`, by
//! a temporary exception in its entitlements (no App Group, since the app
//! is not signed by a team). See `apps/edge/widget/macos`. The Android
//! widget runs in the app's own process and reads the same folder; see
//! `apps/edge/app/gen/android/app/src/main/java/dev/atrium/edge/widget`.

use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use atrium_edge_client::widget::{self, Input, Scope, Widget, Written};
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
    });
    app.manage(state.clone());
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
        if tapped {
            let taken = state.widget.take_actions();
            if !taken.is_empty() {
                let ids = widget::apply_actions(&state.widget, &dash, &taken);
                let d = dash.clone();
                tauri::async_runtime::spawn(async move {
                    for id in ids {
                        d.send(id).await;
                    }
                });
            }
        }
        let store = app.state::<dashboard::State>().prefs.clone();
        let mut input = Input::from_dashboard(&dash, store.load(), &dash.connection());
        let choice = state.widget.choice();
        let mut prefs = input.prefs.clone();
        if let Some((c, _)) = &choice
            && widget::apply_choice(&input, &mut prefs, c)
        {
            match store.save(prefs) {
                Ok(saved) => {
                    let _ = app.emit("prefs:changed", &saved);
                    input.prefs = saved;
                }
                Err(e) => tracing::warn!(error = %e, "cannot save the widget's filter"),
            }
        }
        let snapshot = state.widget.snapshot(&input, chrono::Utc::now());
        let written = state.widget.write(&snapshot);
        match &written {
            Ok(Written::Changed) => owed = true,
            Ok(Written::Quiet | Written::Unchanged) => {}
            Err(e) => tracing::warn!(error = %e, "cannot write the widget's snapshot"),
        }
        if let (Some((_, read)), Ok(_)) = (&choice, &written) {
            state.widget.settle_choice(read);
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
    /// wakes the loop.
    #[allow(unsafe_code)] // an exported symbol the JVM looks up by name; it takes no arguments it reads
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_dev_atrium_edge_widget_WidgetBridge_wake(
        _env: *mut c_void,
        _class: *mut c_void,
    ) {
        super::on_action();
    }
}
