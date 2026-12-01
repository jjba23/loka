// loka -- a lock screen and session authenticator written in Rust, GTK4 and
// GNU Guile Scheme
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! The lock screen.
//!
//! Locking is not a panel that can be clicked away.  On a compositor that
//! implements `ext-session-lock-v1`, loka asks the compositor for a session
//! lock: the compositor owns the surfaces, nothing can be placed above them,
//! and the session stays locked if this process dies.  A compositor without
//! the protocol (and X11) gets one overlay layer surface per output with the
//! keyboard taken exclusively on the primary output; that path is a
//! compatibility fallback, not a claim of compositor enforcement.
//!
//! The security properties are the C locker's, unchanged: fail closed, no
//! username field, one attempt at a time on a worker thread, the password
//! wiped as soon as PAM has seen it, a doubling delay after each refusal, and
//! no close button, Escape or click-outside that ends the lock.  There is no
//! command-line or D-Bus unlock path.
//!
//! A lock nobody can open is not a lock, it is a brick.  Before a surface
//! exists the screen asks [`crate::compliance::check`] whether this machine may
//! be locked at all: a display, a lock surface, a password something can really
//! check, private state files.  One required control failing means no lock is
//! taken -- the session is left exactly as it was and the reason is logged,
//! which is the opposite of a lockout.
//!
//! There is no passwordless lock screen: a screen a keystroke dismisses is not a
//! lock, and one that covers the session while its password cannot be checked
//! is a trap.  If the checking stack stops answering at run time, two identical
//! "authentication is unavailable" answers release the lock instead.
//!
//! The windows follow the monitor model.  A hotplug rebuilds the fallback
//! surfaces, and a protocol lock whose primary output disappears is rebuilt
//! from the outputs that remain, so the password field never stays on a window
//! the compositor has already taken away.  One state machine carries the
//! policy ([`RebuildState`]): a burst of changes is one rebuild, a change
//! caused by the rebuild itself is dropped, and an unlocked session never
//! rebuilds.
//!
//! logind's triggers (`Lock`, `PrepareForSleep`, and the session's
//! `Active=false`) live in [`crate::logind`].  A shell calls [`watch_logind`]
//! once; a trigger starts this lock screen as a separate process, so the
//! surface never belongs to the process that was running a moment ago.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::rc::Rc;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};

use gtk::gio::prelude::*;
use gtk::prelude::*;
use gtk4 as gtk;
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};

use crate::auth::{self, AuthOutcome};
use crate::background::{self, Kind as BackgroundKind};
use crate::background_view::BackgroundView;
use crate::battery;
use crate::blur;
use crate::compliance;
use crate::logind::{self, Trigger};
use crate::mpris;
use crate::policy;
use crate::settings::Settings;
use crate::sources;
use crate::theme::{Anchor, BackgroundFit, Position, Theme};
use crate::weather;

thread_local! {
    /// The last lock process this shell started, so a second logind trigger
    /// while it is still running does not start another one.
    static SPAWNED_LOCKER: RefCell<Option<Child>> = const { RefCell::new(None) };
    static WATCHING_LOGIND: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// A logind trigger can overlap a manual `--lock`.  GTK forwards the second
    /// launch to this process as another activation, which must not build a
    /// second set of lock surfaces over the first.
    static LOCKING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The active lock state owns the session-lock instance and every widget.
    /// Signal and timer callbacks are weak so they cannot revive it; this is
    /// the one strong reference that keeps it alive for the lock's lifetime.
    static CURRENT_LOCKER: RefCell<Option<Rc<RefCell<Locker>>>> = const { RefCell::new(None) };
    /// Set when the fallback cannot provide a real input grab.  The lock then
    /// exits with a failure instead of presenting a lock screen that Alt-Tab
    /// can reach behind.
    static LOCK_FAILED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static LOCK_READY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Set when the lock was taken but no surface reached the screen.  The
    /// lock is released before exit, and the shell retries with the CPU
    /// renderer instead of leaving the compositor's background covering the
    /// session with no way in.
    static LOCK_UNPRESENTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The theme read from Scheme before the screen was built.  `run` fills
    /// it once; `activate` clones it into the lock state.
    static LOADED_THEME: RefCell<Option<Theme>> = const { RefCell::new(None) };
    /// The shell's supervisor spends one software-renderer retry per lock
    /// chain; this remembers that it was already spent.
    static SOFTWARE_RETRY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static RESTARTS: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
    static SUPERVISING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The decoded wallpaper, kept for every surface of this lock: decoding and
    /// blurring a 4K image once per monitor would be a visible stall.
    static WALLPAPER: RefCell<Option<(String, u32, Option<gtk::gdk::Texture>)>> =
        const { RefCell::new(None) };
    /// One media stream per video path, shared by every monitor's picture:
    /// decoding the same movie once per surface would spend the battery for
    /// an identical set of frames.
    static VIDEO: RefCell<Option<(String, gtk::MediaFile)>> = const { RefCell::new(None) };
    /// The preview keeps its widgets alive here, exactly as the lock keeps its
    /// own in `CURRENT_LOCKER`; `--preview` never touches the lock state.
    static PREVIEW_LOCKER: RefCell<Option<Rc<RefCell<Locker>>>> = const { RefCell::new(None) };
}

/// The settings file `--lock` and `--watch` hand to the lock process they
/// start, when the user named one.  Set once, before the first spawn.
static SETTINGS_PATH: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Exit status for "the lock was requested but no surface reached the screen".
/// The locker has released the compositor lock by the time it returns this,
/// so the shell can safely try again with a different renderer.
pub const EXIT_NO_SURFACE: u8 = 75;

/// How long a taken lock may go without a visible surface.  Compositors draw
/// their own "locked, no surface" background (niri's is solid red); a lock
/// that cannot present must let go rather than leave that covering the session.
pub const PRESENT_DEADLINE: Duration = Duration::from_secs(2);

/// How many times the supervisor may take the lock back after a locker died
/// without unlocking.  A locker that keeps dying is left alone instead of
/// being restarted forever.
const MAX_RESTARTS: u8 = 3;

/// Starts logind's `Lock`, `PrepareForSleep` and session `Active=false`
/// triggers.  Idempotent; the shell calls it once at startup.
pub fn watch_logind() {
    WATCHING_LOGIND.with(|watching| {
        if watching.replace(true) {
            return;
        }

        logind::watch(|trigger, connection| {
            if trigger == Trigger::Sleeping {
                lock_before_sleep(connection);
            } else {
                lock();
            }
        });
    });
}

/// Run the logind watcher as a standalone process.
///
/// A host shell can run `loka --watch` once and leave the process alive; the
/// GLib main loop is what delivers the D-Bus signals.  Locking itself still
/// happens in a separate `--lock-now' process, so a host that exits does not
/// take an active lock screen with it.
pub fn watch() -> glib::ExitCode {
    watch_logind();

    let main_loop = glib::MainLoop::new(None, false);

    main_loop.run();

    glib::ExitCode::SUCCESS
}

/// Remember the settings file the lock screens this process starts must read.
///
/// `--lock` and `--watch` start `loka --lock-now` as another process, and that
/// process derives the default settings path from the environment exactly as
/// this one did; a path the user named with `--config` has to be handed over,
/// or the lock would read a different file than the one the user checked.
pub fn use_config(path: PathBuf) {
    let _ = SETTINGS_PATH.set(path);
}

fn settings_path() -> Option<PathBuf> {
    SETTINGS_PATH.get().cloned()
}

/// Starts one detached lock screen unless the previous one is still running.
/// The lock is a separate GTK application, so there is no window to present
/// in this process; `loka --lock` is the same entry point a keybinding uses.
/// Both logind and a shell's idle timer reach the lock through here.
pub fn lock() {
    reset_supervision();
    spawn_lock_screen(None);
}

/// Start a lock screen for `PrepareForSleep(true)`.
///
/// A sleep-delay inhibitor is taken before the child is spawned and kept until
/// the child writes its readiness file.  The child writes it only after the
/// compositor lock or a secure layer-shell fallback is actually up, so logind
/// cannot suspend into the gap between the signal and the lock.
fn lock_before_sleep(connection: &gtk::gio::DBusConnection) {
    let Some(inhibitor) = logind::sleep_delay_inhibitor(connection) else {
        log("logind refused the sleep-delay inhibitor; starting the lock anyway");

        lock();

        return;
    };
    let Some(path) = ready_path() else {
        log("no runtime directory for the lock readiness file; starting the lock anyway");

        drop(inhibitor);
        lock();

        return;
    };

    let _ = fs::remove_file(&path);

    if let Some(parent) = path.parent()
        && let Err(error) = fs::create_dir_all(parent)
    {
        log(&format!(
            "could not create the lock readiness directory: {error}"
        ));
        drop(inhibitor);
        lock();

        return;
    }

    reset_supervision();

    if !spawn_lock_screen(Some(&path)) {
        drop(inhibitor);

        return;
    }

    std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(10);

        while !path.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }

        if !path.exists() {
            log("the lock screen did not report readiness; releasing the sleep delay");
        }

        let _ = fs::remove_file(path);
        drop(inhibitor);
    });
}

fn spawn_lock_screen(ready_file: Option<&PathBuf>) -> bool {
    spawn_lock_screen_with(ready_file, false)
}

/// The loka binary a lock process should run.
///
/// A shell that links this crate is not necessarily named loka, so the
/// executable cannot be `current_exe`: `LOKA_BIN` is obeyed first, then a
/// sibling `loka` beside the caller, then `$PATH`.  Running `loka --lock`
/// itself hits the sibling case on its own binary.
fn loka_executable() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("LOKA_BIN")
        && !path.is_empty()
    {
        return Some(PathBuf::from(path));
    }

    if let Ok(current) = std::env::current_exe() {
        if current.file_name().and_then(|name| name.to_str()) == Some("loka") {
            return Some(current);
        }

        if let Some(directory) = current.parent() {
            let sibling = directory.join("loka");

            if sibling.is_file() {
                return Some(sibling);
            }
        }
    }

    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|directory| directory.join("loka"))
            .find(|candidate| candidate.is_file())
    })
}

/// Starts a lock process, optionally on GTK's CPU renderer.
///
/// A lock screen is a static page; the CPU renderer is enough, and it is the
/// fallback when the default (GL) renderer could not get a buffer onto the
/// screen.  The child inherits the environment either way.
fn spawn_lock_screen_with(ready_file: Option<&PathBuf>, software_renderer: bool) -> bool {
    let live = live_path();
    let started = SPAWNED_LOCKER.with(|slot| {
        let mut slot = slot.borrow_mut();

        if let Some(child) = slot.as_mut() {
            match child.try_wait() {
                Ok(None) => return false,
                Ok(Some(_)) | Err(_) => *slot = None,
            }
        }

        let Some(executable) = loka_executable() else {
            log("could not find loka to start the lock screen; set LOKA_BIN");

            return false;
        };
        let mut command = Command::new(executable);

        command.arg("--lock-now");

        // The settings path is the one this process was given; without it the
        // lock screen would read the default file, which may not be the one
        // already checked with `--print-settings`.
        if let Some(path) = settings_path() {
            command.arg("--config").arg(path);
        }

        if let Some(path) = ready_file {
            command.env("LOKA_LOCK_READY_FILE", path);
        }

        if let Some(path) = &live {
            command.env("LOKA_LOCK_LIVE_FILE", path);
        }

        if software_renderer {
            command.env("GSK_RENDERER", "cairo");
        }

        match command.spawn() {
            Ok(child) => {
                *slot = Some(child);
                true
            }
            Err(error) => {
                log(&format!("could not start the lock screen: {error}"));
                false
            }
        }
    });

    if started {
        ensure_lock_supervisor();
    }

    started
}

/// What the shell should do after a lock process exits.  Pure, so the rule can
/// be tested without a compositor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recovery {
    /// Nothing to do: the locker unlocked, or never took the lock.
    None,
    /// It had a surface on screen and died without unlocking the session.
    Restart,
    /// It released the lock because no surface reached the screen.
    Software,
}

pub fn recovery_action(code: Option<i32>, was_live: bool, tried_software: bool) -> Recovery {
    if was_live {
        return Recovery::Restart;
    }

    if code == Some(i32::from(EXIT_NO_SURFACE)) && !tried_software {
        return Recovery::Software;
    }

    Recovery::None
}

fn reset_supervision() {
    SOFTWARE_RETRY.with(|tried| tried.set(false));
    RESTARTS.with(|count| count.set(0));
}

/// Watches the lock process for as long as the shell runs.  A locker that dies
/// while the session is still locked must not leave the compositor showing its
/// own background: nothing else can release that lock, but another lock client
/// may take it over.
fn ensure_lock_supervisor() {
    SUPERVISING.with(|watching| {
        if watching.replace(true) {
            return;
        }

        glib::timeout_add_seconds_local(1, || {
            supervise_lock_screen();

            glib::ControlFlow::Continue
        });
    });
}

fn supervise_lock_screen() {
    let exited = SPAWNED_LOCKER.with(|slot| {
        let mut slot = slot.borrow_mut();
        let child = slot.as_mut()?;

        match child.try_wait() {
            Ok(Some(status)) => {
                *slot = None;

                Some(status)
            }
            Ok(None) => None,
            Err(error) => {
                log(&format!("could not watch the lock screen: {error}"));
                *slot = None;

                None
            }
        }
    });

    let Some(status) = exited else {
        return;
    };
    let live = live_path().is_some_and(|path| path.exists());
    let restarts = RESTARTS.with(std::cell::Cell::get);

    match recovery_action(
        status.code(),
        live,
        SOFTWARE_RETRY.with(std::cell::Cell::get),
    ) {
        Recovery::None => {}
        Recovery::Restart if restarts >= MAX_RESTARTS => {
            log("the lock screen keeps dying; not taking the lock again");
            remove_live();
        }
        Recovery::Restart => {
            RESTARTS.with(|count| count.set(restarts.saturating_add(1)));
            log("the lock screen died while the session was locked; taking the lock again");

            let _ = spawn_lock_screen(None);
        }
        Recovery::Software => {
            SOFTWARE_RETRY.with(|tried| tried.set(true));
            log("the lock screen could not present a surface; retrying with the software renderer");

            let _ = spawn_lock_screen_with(None, true);
        }
    }
}

fn ready_path() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
        .map(|path| path.join("loka").join("lock-ready"))
}

/// The marker a lock screen leaves while it has a surface on screen.  The
/// shell's supervisor restarts a locker that dies without removing it.
fn live_path() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("LOKA_LOCK_LIVE_FILE")
        && !path.is_empty()
    {
        return Some(PathBuf::from(path));
    }

    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
        .map(|path| path.join("loka").join("lock-live"))
}

fn write_live() {
    let Some(path) = live_path() else {
        return;
    };
    let Some(directory) = path.parent() else {
        return;
    };

    if fs::create_dir_all(directory).is_err() {
        log("could not create the runtime directory for the lock marker");

        return;
    }

    let _ = fs::set_permissions(
        directory,
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    );

    let written = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&path)
        .and_then(|mut file| {
            use std::io::Write;

            writeln!(file, "locked")
        });

    if written.is_err() {
        log("could not write the lock marker");
    }
}

fn remove_live() {
    if let Some(path) = live_path() {
        let _ = fs::remove_file(path);
    }
}

fn mark_ready() {
    LOCK_READY.with(|ready| {
        if ready.replace(true) {
            return;
        }

        if let Some(path) = std::env::var_os("LOKA_LOCK_READY_FILE")
            && let Err(error) = fs::write(&path, b"ready")
        {
            log(&format!("could not signal lock readiness: {error}"));
        }
    });
}

/// The handful of `gtk4-session-lock.h` entry points this slice calls.
///
/// The linked `gtk4-layer-shell` (1.2 or newer) exports them; the Rust crate's
/// bindings predate the session-lock half, so the declarations live here, next
/// to the code that uses them.  The library's own binding is used at run time
/// through the same soname the layer-shell crate links.
mod sys {
    use std::ffi::c_void;

    use gtk::glib;
    use gtk::prelude::*;
    use gtk4 as gtk;

    unsafe extern "C" {
        fn gtk_session_lock_is_supported() -> i32;
        fn gtk_session_lock_instance_new() -> *mut c_void;
        fn gtk_session_lock_instance_lock(instance: *mut c_void) -> i32;
        fn gtk_session_lock_instance_unlock(instance: *mut c_void);
        fn gtk_session_lock_instance_assign_window_to_monitor(
            instance: *mut c_void,
            window: *mut c_void,
            monitor: *mut c_void,
        );
    }

    pub fn is_supported() -> bool {
        unsafe { gtk_session_lock_is_supported() != 0 }
    }

    pub fn instance() -> Option<glib::Object> {
        let pointer = unsafe { gtk_session_lock_instance_new() };

        if pointer.is_null() {
            return None;
        }

        Some(unsafe {
            glib::translate::from_glib_full(pointer.cast::<glib::gobject_ffi::GObject>())
        })
    }

    pub fn lock(instance: &glib::Object) -> bool {
        unsafe { gtk_session_lock_instance_lock(instance.as_ptr().cast()) != 0 }
    }

    pub fn assign_window(
        instance: &glib::Object,
        window: &gtk::ApplicationWindow,
        monitor: &gtk::gdk::Monitor,
    ) {
        unsafe {
            gtk_session_lock_instance_assign_window_to_monitor(
                instance.as_ptr().cast(),
                window.as_ptr().cast(),
                monitor.as_ptr().cast(),
            );
        }
    }

    pub fn unlock(instance: &glib::Object) {
        unsafe {
            gtk_session_lock_instance_unlock(instance.as_ptr().cast());
        }
    }
}

/// When a monitor change may rebuild the lock windows.
///
/// This is the C locker's `rebuild_idle`/`rebuilding_session_lock` pair as one
/// value, so the guards cannot disagree with each other.  A request only
/// schedules an idle; the idle asks [`RebuildState::start`] and a stopped lock
/// refuses both.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RebuildState {
    #[default]
    Idle,
    Queued,
    Running,
    Stopped,
}

impl RebuildState {
    /// Queue one rebuild.  False for a burst, a rebuild already running, or a
    /// lock that has ended.
    pub fn request(&mut self) -> bool {
        if *self != Self::Idle {
            return false;
        }

        *self = Self::Queued;

        true
    }

    /// Take the queued rebuild.  False when the lock ended while the idle was
    /// waiting, which is the case that must not build windows again.
    pub fn start(&mut self) -> bool {
        if *self != Self::Queued {
            return false;
        }

        *self = Self::Running;

        true
    }

    pub fn finish(&mut self) {
        if *self == Self::Running {
            *self = Self::Idle;
        }
    }

    /// The lock ended: no later monitor change or queued idle builds anything.
    pub fn stop(&mut self) {
        *self = Self::Stopped;
    }
}

struct Locker {
    application: gtk::Application,
    theme: Theme,
    windows: Vec<gtk::ApplicationWindow>,
    entry: Option<gtk::PasswordEntry>,
    /// The button on the primary surface: it submits the password.
    button: Option<gtk::Button>,
    error: Option<gtk::Label>,
    clocks: Vec<gtk::Label>,
    dates: Vec<gtk::Label>,
    /// Attempts that came back "authentication is unavailable" since the last
    /// real answer.  Two of them in a row prove this screen cannot be opened by
    /// the person in front of it, and the lock is released.
    unavailable: u8,
    failures: u32,
    authenticating: bool,
    retrying: bool,
    unlocked: bool,
    session_lock: Option<glib::Object>,
    session_primary: bool,
    retry_source: Option<glib::SourceId>,
    /// True once a lock window has actually mapped.  This is the only proof
    /// that the compositor is showing a surface; asking it for the lock is
    /// not, and a lock with no face is a session nobody can get back into.
    presented: bool,
    rebuilds: RebuildState,
    rebuild_source: Option<glib::SourceId>,
    monitor_model: Option<(gtk::gio::ListModel, glib::SignalHandlerId)>,
    /// Keeps the application alive while no lock window is mapped yet (the
    /// compositor presents the protocol windows itself, after `lock()`).
    hold: Option<gtk::gio::ApplicationHoldGuard>,
    music: Option<Receiver<Option<mpris::MusicInfo>>>,
    music_info: Option<mpris::MusicInfo>,
    music_surfaces: Vec<MusicSurface>,
    /// The player the control buttons address; updated by the poller.
    music_player: Rc<RefCell<Option<String>>>,
    /// Album art, decoded once per URI.  `None` caches a URI that is not an
    /// image, so a player cannot make the lock retry a broken file every tick.
    music_art: HashMap<String, Option<gtk::gdk::Texture>>,
    weather: Option<Receiver<weather::Update>>,
    weather_info: Option<weather::Weather>,
    weather_failed: bool,
    /// True after the worker's `Done`: an ending receiver is then a finished
    /// cycle, not a failure that should retry in a minute.
    weather_finished: bool,
    weather_surfaces: Vec<WeatherSurface>,
    weather_next: Option<Instant>,
    battery: Option<battery::Battery>,
    battery_surfaces: Vec<BatterySurface>,
    battery_checked: Option<Instant>,
}

/// One surface's music card, kept so the poller can update every monitor.
struct MusicSurface {
    owner: gtk::Grid,
    card: gtk::Box,
    title: gtk::Label,
    artist: gtk::Label,
    art: gtk::Picture,
    controls: Option<gtk::Box>,
    play_button: Option<gtk::Button>,
}

struct WeatherSurface {
    owner: gtk::Grid,
    card: gtk::Box,
    temp: gtk::Label,
    detail: gtk::Label,
}

struct BatterySurface {
    owner: gtk::Grid,
    card: gtk::Box,
    label: gtk::Label,
}

impl Locker {
    fn new(application: gtk::Application, theme: Theme, preview: bool) -> Self {
        Self {
            application,
            theme,
            windows: Vec::new(),
            entry: None,
            button: None,
            error: None,
            clocks: Vec::new(),
            dates: Vec::new(),
            unavailable: 0,
            failures: if preview { 0 } else { load_failures() },
            authenticating: false,
            retrying: false,
            unlocked: false,
            session_lock: None,
            session_primary: false,
            retry_source: None,
            presented: false,
            rebuilds: RebuildState::Idle,
            rebuild_source: None,
            monitor_model: None,
            hold: None,
            music: None,
            music_info: None,
            music_surfaces: Vec::new(),
            music_player: Rc::new(RefCell::new(None)),
            music_art: HashMap::new(),
            weather: None,
            weather_info: None,
            weather_failed: false,
            weather_finished: false,
            weather_surfaces: Vec::new(),
            weather_next: None,
            battery: None,
            battery_surfaces: Vec::new(),
            battery_checked: None,
        }
    }
}

use gtk::glib;

/// True when this display is Wayland and speaks layer shell.
///
/// gtk4-layer-shell is about the protocol, not merely the library: on Broadway
/// or X11 `init_layer_shell()` asserts, so the backend is checked first.
fn layer_shell_available() -> bool {
    let Some(display) = gtk::gdk::Display::default() else {
        return false;
    };

    display.backend().is_wayland() && gtk4_layer_shell::is_supported()
}

/// Initialises GTK for `--check` and `--compliance`, whose reports ask the
/// display what the compositor supports.  Harmless if there is no display or
/// GTK was already initialised.
pub fn init_for_report() {
    let _ = gtk::init();
}

/// Why this machine may not be locked, or `None` when every required
/// compliance control passes.
///
/// This is the one gate: `--lock`, logind, a shell's idle timer and a restart
/// all reach the screen through it, so a non-compliant machine is never covered
/// and never has to be rescued.  The report behind the answer is what `--check`
/// and `--compliance` print.
pub fn blocker() -> Option<String> {
    compliance::check().blocker()
}

/// The facts about presentation the compliance gate needs: a display, the
/// compositor's own session lock, and the layer-shell fallback.
pub fn presentation_facts() -> (bool, bool, bool) {
    let display = gtk::gdk::Display::default();
    let present = display.is_some();

    (
        present,
        present && sys::is_supported(),
        present && layer_shell_available(),
    )
}

/// Runs the lock screen until a password is accepted.
///
/// The settings are read before this is called: a settings file that cannot be
/// read belongs in the log, not in a half-styled lock screen nobody can
/// dismiss, and the caller hands the defaults in when that happens.
pub fn run(settings: Settings) -> glib::ExitCode {
    if !settings.loaded() {
        log(&format!(
            "drawing the default settings: {}",
            settings.summary()
        ));
    }

    LOADED_THEME.with(|slot| *slot.borrow_mut() = Some(settings.theme));

    let application = gtk::Application::builder()
        .application_id("org.jointhefreeworld.loka.lock")
        .build();

    application.connect_activate(activate);

    LOCK_FAILED.with(|failed| failed.set(false));
    LOCK_UNPRESENTED.with(|unpresented| unpresented.set(false));
    LOCK_READY.with(|ready| ready.set(false));

    let exit = application.run_with_args(&["loka-lock"]);

    log(&format!("the lock screen ended ({exit:?})"));

    if LOCK_UNPRESENTED.with(std::cell::Cell::get) {
        // The lock is already released; the shell may try a different
        // renderer rather than showing a session that cannot be unlocked.
        glib::ExitCode::from(EXIT_NO_SURFACE)
    } else if LOCK_FAILED.with(std::cell::Cell::get) {
        glib::ExitCode::FAILURE
    } else {
        exit
    }
}

/// `--preview`: draw the lock surface in an ordinary window.
///
/// This is a theme author's view, not a lock.  It never asks the compliance
/// gate for a session lock, never takes one, never writes the lock's runtime
/// files and never authenticates: Enter and the Unlock button print a reminder
/// instead of calling PAM.  The window is decorated and titled, so it cannot be
/// mistaken for a covered session.
pub fn preview(settings: Settings) -> glib::ExitCode {
    log(&format!("showing a preview: {}", settings.summary()));

    LOADED_THEME.with(|slot| *slot.borrow_mut() = Some(settings.theme));

    let application = gtk::Application::builder()
        .application_id("org.jointhefreeworld.loka.preview")
        .build();

    application.connect_activate(|application| {
        let theme = LOADED_THEME
            .with(|slot| slot.borrow().clone())
            .unwrap_or_default();

        install_css(&theme);

        let state = Rc::new(RefCell::new(Locker::new(
            application.clone(),
            theme.clone(),
            true,
        )));

        PREVIEW_LOCKER.with(|slot| *slot.borrow_mut() = Some(Rc::clone(&state)));

        start_widgets(&state);

        let content = build_content(&state, true, true);
        let window = gtk::ApplicationWindow::builder()
            .application(application)
            .title("loka preview")
            .default_width(1200)
            .default_height(740)
            .build();

        window.add_css_class("loka-lock");
        window.set_child(Some(&content.overlay));

        if theme.hide_cursor {
            hide_pointer(window.upcast_ref());
        }

        let quitting = application.clone();

        window.connect_destroy(move |_| {
            PREVIEW_LOCKER.with(|slot| slot.borrow_mut().take());
            quitting.quit();
        });

        window.present();

        let weak = Rc::downgrade(&state);

        glib::timeout_add_seconds_local(1, move || {
            if let Some(state) = weak.upgrade() {
                tick_clock(&state);
                tick_widgets(&state);
            }

            glib::ControlFlow::Continue
        });

        tick_clock(&state);
        tick_widgets(&state);
    });

    application.run_with_args(&["loka-preview"])
}

fn activate(application: &gtk::Application) {
    if LOCKING.with(|locking| locking.replace(true)) {
        log("a lock screen is already up; ignoring another activation");

        return;
    }

    // Nothing has been covered yet, and nothing will be: fail here rather
    // than after the screen belongs to a lock that cannot be undone.
    if let Some(reason) = blocker() {
        log(&format!("not locking: {reason}"));
        fail_lock(application);

        return;
    }

    let theme = LOADED_THEME
        .with(|slot| slot.borrow().clone())
        .unwrap_or_default();

    install_css(&theme);

    let state = Rc::new(RefCell::new(Locker::new(application.clone(), theme, false)));

    CURRENT_LOCKER.with(|slot| *slot.borrow_mut() = Some(Rc::clone(&state)));

    start_widgets(&state);

    let protocol = sys::is_supported();
    let session = protocol && start_session_lock(&state);

    if !session {
        if protocol {
            // The compositor implements session-lock but refused this lock.
            // A weaker layer surface is not that lock; fail closed.
            log("ext-session-lock-v1 refused the lock; not falling back");
            fail_lock(application);
            return;
        }

        if !build_fallback_windows(&state) {
            fail_lock(application);
            return;
        }

        watch_monitors(&state);
    }

    // A compositor lock with nothing on screen is a session the owner cannot
    // get back into.  Give the first surface a moment, then let the lock go.
    arm_presentation_check(&state);

    // A restart must not give the next guess a free attempt.
    if state.borrow().failures > 0 {
        apply_backoff(&state);
    }

    let weak = Rc::downgrade(&state);
    glib::timeout_add_seconds_local(1, move || {
        if let Some(state) = weak.upgrade() {
            tick_clock(&state);
            tick_widgets(&state);
        }

        glib::ControlFlow::Continue
    });

    tick_clock(&state);
    tick_widgets(&state);

    // The application has no visible window until the compositor or the
    // fallback presents one; do not let GTK quit in the gap.
    state.borrow_mut().hold = Some(application.hold());
}

fn fail_lock(application: &gtk::Application) {
    LOCK_FAILED.with(|failed| failed.set(true));
    remove_live();
    CURRENT_LOCKER.with(|slot| slot.borrow_mut().take());
    // A suspend may be waiting for `mark_ready`; there will be no lock, so
    // end that wait now rather than at its timeout.
    finish_ready_wait();
    application.quit();
}

/// Releases a suspend's wait for the readiness file after a failed lock.
fn finish_ready_wait() {
    let Some(path) = std::env::var_os("LOKA_LOCK_READY_FILE") else {
        return;
    };

    if !std::path::Path::new(&path).exists()
        && let Err(error) = fs::write(&path, b"failed")
    {
        log(&format!("could not signal lock failure: {error}"));
    }
}

// ---------------------------------------------------------------------------
// The compositor-enforced path
// ---------------------------------------------------------------------------

fn start_session_lock(state: &Rc<RefCell<Locker>>) -> bool {
    if !sys::is_supported() {
        return false;
    }

    let Some(instance) = sys::instance() else {
        return false;
    };

    let weak = Rc::downgrade(state);
    instance.connect_local("monitor", false, move |values| {
        if let Some(monitor) = values
            .get(1)
            .and_then(|value| value.get::<gtk::gdk::Monitor>().ok())
            && let Some(state) = weak.upgrade()
            && !state.borrow().unlocked
        {
            create_session_window(&state, &monitor);
        }

        None
    });

    instance.connect_local("locked", false, move |_| {
        // Readiness is reported when a lock window maps, not here: this event
        // only says the compositor accepted the request, and a compositor can
        // accept a lock it then has no surface for.
        log("screen locked (ext-session-lock-v1)");

        None
    });

    let weak = Rc::downgrade(state);
    instance.connect_local("failed", false, move |_| {
        log("ext-session-lock-v1 refused the lock");

        if let Some(state) = weak.upgrade() {
            let application = state.borrow().application.clone();

            fail_lock(&application);
        }

        None
    });

    let weak = Rc::downgrade(state);
    instance.connect_local("unlocked", false, move |_| {
        // The compositor ended the lock on its own; do not ask it again.
        if let Some(state) = weak.upgrade() {
            let already_unlocked = state.borrow().unlocked;

            if !already_unlocked {
                unlock_local(&state);
            }
        }

        None
    });

    // The library emits `monitor` synchronously from `lock()`, for every
    // output, and the handler has to assign a window to the instance while
    // that runs.  The state must therefore hold the instance before asking
    // for the lock, not after; otherwise every window is built but never
    // attached, and the compositor is left locked with no surface at all.
    state.borrow_mut().session_lock = Some(instance.clone());

    let acquired = sys::lock(&instance);

    if !acquired {
        state.borrow_mut().session_lock = None;

        // Another locker may already own the session.  A weaker layer surface
        // would not be that lock, so report failure and fail closed.
        log("ext-session-lock-v1 could not start");

        return false;
    }

    true
}

fn create_session_window(state: &Rc<RefCell<Locker>>, monitor: &gtk::gdk::Monitor) {
    let primary = {
        let mut locker = state.borrow_mut();

        if locker.session_primary {
            false
        } else {
            locker.session_primary = true;
            true
        }
    };

    let window = gtk::ApplicationWindow::builder()
        .application(&state.borrow().application)
        .title("loka lock")
        .build();

    window.set_deletable(false);
    window.add_css_class("loka-lock");

    if state.borrow().theme.hide_cursor {
        hide_pointer(window.upcast_ref());
    }

    // There is no window-manager close, no click outside that ends a lock, and
    // no key that ends one: only the password can.
    window.connect_close_request(|_| glib::Propagation::Stop);

    let weak = Rc::downgrade(state);

    window.connect_map(move |_| {
        if let Some(state) = weak.upgrade() {
            mark_presented(&state);
        }
    });

    let content = build_content(state, primary, false);

    window.set_child(Some(&content.overlay));

    // The session-lock library destroys a window when its output disappears.
    // Detach its widgets before GTK frees the children, and rebuild if the
    // primary output -- the one with the password field -- was the one lost.
    {
        let clock = content.clock.clone();
        let date = content.date.clone();
        let entry = content.entry.clone();
        let button = content.button.clone();
        let error = content.error.clone();
        let widgets = content.widgets.clone();
        let handle = window.clone();
        let weak = Rc::downgrade(state);

        window.connect_destroy(move |_| {
            let Some(state) = weak.upgrade() else {
                return;
            };
            let mut lost_primary = false;

            {
                let mut locker = state.borrow_mut();

                locker.windows.retain(|candidate| candidate != &handle);
                locker.clocks.retain(|candidate| candidate != &clock);
                locker.dates.retain(|candidate| candidate != &date);
                locker
                    .music_surfaces
                    .retain(|surface| surface.owner != widgets);
                locker
                    .weather_surfaces
                    .retain(|surface| surface.owner != widgets);
                locker
                    .battery_surfaces
                    .retain(|surface| surface.owner != widgets);

                if let Some(entry) = &entry
                    && locker.entry.as_ref() == Some(entry)
                {
                    locker.entry = None;
                }

                if let Some(button) = &button
                    && locker.button.as_ref() == Some(button)
                {
                    locker.button = None;
                }

                if let Some(error) = &error
                    && locker.error.as_ref() == Some(error)
                {
                    locker.error = None;
                }

                if primary {
                    locker.session_primary = false;
                    lost_primary = true;
                }
            }

            if lost_primary {
                schedule_rebuild(&state);
            }
        });
    }

    state.borrow_mut().windows.push(window.clone());

    let instance = state.borrow().session_lock.clone();

    if let Some(instance) = instance {
        sys::assign_window(&instance, &window, monitor);
    }

    if primary {
        focus_entry(&state.borrow());
    }

    tick_clock(state);
    tick_widgets(state);
}

// ---------------------------------------------------------------------------
// The compatibility path
// ---------------------------------------------------------------------------

fn monitors_of(display: &gtk::gdk::Display) -> Vec<gtk::gdk::Monitor> {
    let model = display.monitors();
    let mut monitors = Vec::new();

    for index in 0..model.n_items() {
        if let Some(monitor) = model.item(index).and_downcast::<gtk::gdk::Monitor>() {
            monitors.push(monitor);
        }
    }

    monitors
}

fn current_monitors() -> Vec<gtk::gdk::Monitor> {
    gtk::gdk::Display::default()
        .map(|display| monitors_of(&display))
        .unwrap_or_default()
}

fn build_fallback_windows(state: &Rc<RefCell<Locker>>) -> bool {
    if !layer_shell_available() {
        log("cannot lock this session: no ext-session-lock-v1 and no layer shell");

        return false;
    }

    let Some(display) = gtk::gdk::Display::default() else {
        log("no display to cover: refusing a lock screen with no surface");

        return false;
    };
    let monitors = monitors_of(&display);

    // A display that currently reports no outputs still gets one surface, as
    // the C locker's monitor-less surface does; a compositor that adds an
    // output later goes through the rebuild below.
    if monitors.is_empty() {
        create_fallback_window(state, None, true);

        return true;
    }

    for (index, monitor) in monitors.iter().enumerate() {
        create_fallback_window(state, Some(monitor), index == 0);
    }

    true
}

/// Follow the monitor model while the compatibility lock is up.  The protocol
/// path reports new outputs itself and is rebuilt when its primary window
/// disappears, so it deliberately does not subscribe here.
fn watch_monitors(state: &Rc<RefCell<Locker>>) {
    let Some(display) = gtk::gdk::Display::default() else {
        return;
    };
    let model = display.monitors();
    let weak = Rc::downgrade(state);
    let handler = model.connect_items_changed(move |_, _, _, _| {
        if let Some(state) = weak.upgrade() {
            schedule_rebuild(&state);
        }
    });

    state.borrow_mut().monitor_model = Some((model, handler));
}

/// One idle per burst, so a hotplug rebuild never happens while the monitor
/// model is still emitting (a lock surface asks the model for its monitor).
fn schedule_rebuild(state: &Rc<RefCell<Locker>>) {
    if !state.borrow_mut().rebuilds.request() {
        return;
    }

    let weak = Rc::downgrade(state);
    let source = glib::idle_add_local_once(move || {
        if let Some(state) = weak.upgrade() {
            state.borrow_mut().rebuild_source = None;
            rebuild_windows(&state);
        }
    });

    state.borrow_mut().rebuild_source = Some(source);
}

/// Destroy every lock window and build the set the current monitor model and
/// lock path select.  This is the C `locker_rebuild`/`rebuild_session_lock`
/// pair; the state machine keeps a burst and its own churn from nesting.
fn rebuild_windows(state: &Rc<RefCell<Locker>>) {
    let session = {
        let mut locker = state.borrow_mut();

        if !locker.rebuilds.start() {
            return;
        }

        locker.entry = None;
        locker.button = None;
        locker.error = None;
        locker.clocks.clear();
        locker.dates.clear();
        locker.music_surfaces.clear();
        locker.weather_surfaces.clear();
        locker.battery_surfaces.clear();

        if locker.session_lock.is_some() {
            locker.session_primary = false;
        }

        locker.session_lock.is_some()
    };

    let windows = std::mem::take(&mut state.borrow_mut().windows);

    for window in windows {
        window.destroy();
    }

    if session {
        for monitor in current_monitors() {
            create_session_window(state, &monitor);
        }
    } else {
        build_fallback_windows(state);
    }

    if state.borrow().failures > 0 {
        apply_backoff(state);
    }

    state.borrow_mut().rebuilds.finish();
}

fn create_fallback_window(
    state: &Rc<RefCell<Locker>>,
    monitor: Option<&gtk::gdk::Monitor>,
    primary: bool,
) {
    let window = gtk::ApplicationWindow::builder()
        .application(&state.borrow().application)
        .title("loka lock")
        .build();

    window.set_deletable(false);
    window.add_css_class("loka-lock");
    window.connect_close_request(|_| glib::Propagation::Stop);

    if state.borrow().theme.hide_cursor {
        hide_pointer(window.upcast_ref());
    }

    let weak = Rc::downgrade(state);

    window.connect_map(move |_| {
        if let Some(state) = weak.upgrade() {
            mark_presented(&state);
        }
    });

    let content = build_content(state, primary, false);

    window.set_child(Some(&content.overlay));

    let widgets = content.widgets.clone();
    let weak = Rc::downgrade(state);

    window.connect_destroy(move |_| {
        if let Some(state) = weak.upgrade() {
            let mut locker = state.borrow_mut();

            locker
                .music_surfaces
                .retain(|surface| surface.owner != widgets);
            locker
                .weather_surfaces
                .retain(|surface| surface.owner != widgets);
            locker
                .battery_surfaces
                .retain(|surface| surface.owner != widgets);
        }
    });

    window.init_layer_shell();
    window.set_layer(Layer::Overlay);
    window.set_namespace(Some("loka-lock"));

    if let Some(monitor) = monitor {
        window.set_monitor(Some(monitor));
    }

    for edge in [Edge::Top, Edge::Right, Edge::Bottom, Edge::Left] {
        window.set_anchor(edge, true);
    }

    window.set_exclusive_zone(-1);
    window.set_keyboard_mode(if primary {
        KeyboardMode::Exclusive
    } else {
        KeyboardMode::None
    });

    state.borrow_mut().windows.push(window.clone());

    window.present();

    if primary {
        focus_entry(&state.borrow());
    }

    tick_clock(state);
    tick_widgets(state);
}

// ---------------------------------------------------------------------------
// The surfaces' content
// ---------------------------------------------------------------------------

/// The widgets one lock window shows.  The handles come back with the tree so
/// a destroyed session window can be detached from the locker's borrowed
/// lists before GTK frees its children.
struct Content {
    overlay: gtk::Overlay,
    widgets: gtk::Grid,
    clock: gtk::Label,
    date: gtk::Label,
    entry: Option<gtk::PasswordEntry>,
    button: Option<gtk::Button>,
    error: Option<gtk::Label>,
}

fn build_content(state: &Rc<RefCell<Locker>>, primary: bool, preview: bool) -> Content {
    let theme = state.borrow().theme.clone();
    let overlay = gtk::Overlay::new();

    overlay.set_hexpand(true);
    overlay.set_vexpand(true);

    let background = gtk::Box::new(gtk::Orientation::Vertical, 0);

    background.add_css_class("loka-lock-background");
    background.set_hexpand(true);
    background.set_vexpand(true);
    background.set_can_target(false);
    overlay.set_child(Some(&background));

    if let Some(picture) = background_picture(&theme) {
        overlay.add_overlay(&picture);
    }

    if theme.background_dim > 0 {
        let dim = gtk::Box::new(gtk::Orientation::Vertical, 0);

        dim.add_css_class("loka-lock-dim");
        dim.set_hexpand(true);
        dim.set_vexpand(true);
        dim.set_can_target(false);
        dim.set_can_focus(false);
        overlay.add_overlay(&dim);
    }

    let widgets = build_widget_layer(state, &theme);

    overlay.add_overlay(&widgets);

    let panel = gtk::Box::new(gtk::Orientation::Vertical, 10);

    panel.add_css_class("loka-lock-panel");
    panel.set_halign(anchor_align(theme.panel_halign));
    panel.set_valign(anchor_align(theme.panel_valign));

    let margin = theme.panel_margin.min(800) as i32;

    if theme.panel_halign != Anchor::Center {
        panel.set_margin_start(margin);
        panel.set_margin_end(margin);
    }

    if theme.panel_valign != Anchor::Center {
        panel.set_margin_top(margin);
        panel.set_margin_bottom(margin);
    }

    overlay.add_overlay(&panel);

    let clock = gtk::Label::new(None);

    clock.add_css_class("loka-lock-clock");
    panel.append(&clock);

    let date = gtk::Label::new(None);

    date.add_css_class("loka-lock-date");
    date.set_visible(theme.show_date);
    panel.append(&date);

    // The line above the controls: the prompt on the surface with the password,
    // a plain "locked" line on the others.  Hiding the prompt is a primary
    // surface choice; another monitor has nothing else to say.
    let message = gtk::Label::new(Some(if primary {
        theme.prompt.as_str()
    } else {
        theme.locked_message.as_str()
    }));

    message.add_css_class("loka-lock-message");
    message.set_visible(!primary || theme.show_prompt);
    panel.append(&message);

    {
        let mut locker = state.borrow_mut();

        locker.clocks.push(clock.clone());
        locker.dates.push(date.clone());
    }

    if !primary {
        return Content {
            overlay,
            widgets,
            clock,
            date,
            entry: None,
            button: None,
            error: None,
        };
    }

    let entry = Some(build_password_entry(state, &theme, &panel, preview));
    let mut button = None;

    if theme.show_unlock_button {
        let unlock = gtk::Button::with_label("Unlock");

        unlock.add_css_class("loka-lock-unlock");
        unlock.set_halign(gtk::Align::Center);
        panel.append(&unlock);

        let weak = Rc::downgrade(state);

        unlock.connect_clicked(move |_| {
            let Some(state) = weak.upgrade() else {
                return;
            };

            if preview {
                preview_note(&state);

                return;
            }

            let text = state
                .borrow()
                .entry
                .as_ref()
                .map(|entry| entry.text().to_string())
                .unwrap_or_default();

            submit(&state, text);
        });

        button = Some(unlock);
    }

    let error = gtk::Label::new(None);

    error.add_css_class("loka-lock-error");
    panel.append(&error);

    {
        let mut locker = state.borrow_mut();

        locker.entry = entry.clone();
        locker.button = button.clone();
        locker.error = Some(error.clone());
    }

    fade_in(&overlay, &theme);

    Content {
        overlay,
        widgets,
        clock,
        date,
        entry,
        button,
        error: Some(error),
    }
}

/// The password field, and the `activate` signal that submits it.
fn build_password_entry(
    state: &Rc<RefCell<Locker>>,
    theme: &Theme,
    panel: &gtk::Box,
    preview: bool,
) -> gtk::PasswordEntry {
    let entry = gtk::PasswordEntry::new();

    entry.add_css_class("loka-lock-entry");
    entry.set_show_peek_icon(false);
    entry.set_size_request(theme.entry_width as i32, -1);

    if !theme.entry_placeholder.is_empty() {
        entry.set_placeholder_text(Some(&theme.entry_placeholder));
    }
    entry.set_halign(gtk::Align::Center);
    panel.append(&entry);

    let weak = Rc::downgrade(state);

    entry.connect_activate(move |entry| {
        let Some(state) = weak.upgrade() else {
            return;
        };

        if preview {
            preview_note(&state);
        } else {
            submit(&state, entry.text().to_string());
        }
    });

    entry
}

/// A preview never asks this machine to check a password.
fn preview_note(state: &Rc<RefCell<Locker>>) {
    let locker = state.borrow();

    show_error(&locker, "Preview: passwords are not checked here.");
}

/// The wallpaper, decoded and blurred once for every surface of this lock, or
/// a local video painted by GTK's media backend.  Nothing is started: the
/// view owns the paintable and the compositor paints its frames.
fn background_picture(theme: &Theme) -> Option<gtk::Widget> {
    if !theme.background_video.trim().is_empty()
        && let Some((media, media_path)) = background_media(theme)
    {
        let paintable: gtk::gdk::Paintable = media.clone().upcast();
        let view = BackgroundView::new(&paintable, theme.background_blur, content_fit(theme));
        // A configured still image is the fallback for a codec this
        // machine cannot decode.  It is only decoded when both were set.
        let fallback = if theme.background_image.trim().is_empty() {
            None
        } else {
            wallpaper(theme)
        };

        // A missing codec must not leave a black rectangle in front of
        // the colour or gradient: draw the still image, or hide the view and
        // let the normal background show through.
        let weak = view.downgrade();

        media.connect_error_notify(move |media| {
            if let Some(error) = media.error() {
                log(&format!("could not play the background video: {error}"));

                // A later monitor must not inherit an already-failed
                // stream and miss the error that was emitted before it
                // connected: evict the cached stream.
                VIDEO.with(|slot| {
                    let mut slot = slot.borrow_mut();

                    if slot
                        .as_ref()
                        .is_some_and(|(cached, _)| *cached == media_path)
                    {
                        *slot = None;
                    }
                });

                if let Some(view) = weak.upgrade() {
                    view.show_fallback(fallback.as_ref());
                }
            }
        });

        // Play only after the error handler exists: a file that cannot be
        // type-found makes GtkMediaFile report at once.
        media.play();
        log(&format!(
            "playing the background video {}",
            theme.background_video
        ));

        return Some(view.upcast());
    }

    let texture = wallpaper(theme)?;
    let picture = fitted_picture(theme);

    picture.set_paintable(Some(&texture));

    Some(picture.upcast())
}

/// The common geometry of a background picture, before it is given a
/// paintable.
fn fitted_picture(theme: &Theme) -> gtk::Picture {
    let picture = gtk::Picture::new();

    picture.add_css_class("loka-lock-wallpaper");
    picture.set_content_fit(content_fit(theme));
    picture.set_can_shrink(true);
    picture.set_hexpand(true);
    picture.set_vexpand(true);
    picture.set_halign(gtk::Align::Fill);
    picture.set_valign(gtk::Align::Fill);
    picture.set_can_target(false);
    picture.set_can_focus(false);

    picture
}

/// The content fit both a still picture and the media view use.
fn content_fit(theme: &Theme) -> gtk::ContentFit {
    match theme.background_fit {
        BackgroundFit::Fill => gtk::ContentFit::Fill,
        BackgroundFit::Contain => gtk::ContentFit::Contain,
        BackgroundFit::Cover => gtk::ContentFit::Cover,
        BackgroundFit::ScaleDown => gtk::ContentFit::ScaleDown,
    }
}

/// A muted, looping media stream for `background-video`, when that path names
/// a local video (or animated GIF) that exists.
fn background_media(theme: &Theme) -> Option<(gtk::MediaFile, String)> {
    let path = expand_path(theme.background_video.as_str());

    if background::kind_for_path(&path) != BackgroundKind::Video {
        log(&format!(
            "background-video {path} is not a video or animated GIF; using the image background if there is one"
        ));

        return None;
    }

    match std::fs::metadata(&path) {
        Ok(metadata) if metadata.is_file() => {}
        Ok(_) => {
            log(&format!("background-video {path} is not a regular file"));

            return None;
        }
        Err(error) => {
            log(&format!("could not read background-video {path}: {error}"));

            return None;
        }
    }

    VIDEO.with(|slot| {
        let mut slot = slot.borrow_mut();

        if let Some((cached, media)) = slot.as_ref()
            && *cached == path
        {
            return Some((media.clone(), path));
        }

        let media = gtk::MediaFile::for_filename(&path);

        media.set_loop(true);
        media.set_muted(true);
        *slot = Some((path.clone(), media.clone()));

        Some((media, path))
    })
}

fn wallpaper(theme: &Theme) -> Option<gtk::gdk::Texture> {
    if theme.background_image.trim().is_empty() {
        return None;
    }

    WALLPAPER.with(|slot| {
        let mut slot = slot.borrow_mut();

        if let Some((path, blur, texture)) = slot.as_ref()
            && *path == theme.background_image
            && *blur == theme.background_blur
        {
            return texture.clone();
        }

        let path = expand_path(&theme.background_image);
        let texture = blur::texture(&path, theme.background_blur);

        if texture.is_none() {
            log(&format!("could not read the wallpaper {path}"));
        }

        *slot = Some((
            theme.background_image.clone(),
            theme.background_blur,
            texture.clone(),
        ));

        texture
    })
}

fn expand_path(path: &str) -> String {
    if let Some(rest) = path.strip_prefix("~/")
        && let Some(home) = std::env::var_os("HOME").filter(|value| !value.is_empty())
    {
        return PathBuf::from(home)
            .join(rest)
            .to_string_lossy()
            .into_owned();
    }

    path.to_owned()
}

/// Hide the pointer with a transparent cursor of our own.  Asking the cursor
/// theme for "none" is a lookup that a theme is free not to have, which would
/// turn an option into a no-op.
fn hide_pointer(window: &gtk::Window) {
    const BLANK: [u8; 4] = [0, 0, 0, 0];

    let texture = gtk::gdk::MemoryTexture::new(
        1,
        1,
        gtk::gdk::MemoryFormat::R8g8b8a8,
        &glib::Bytes::from_static(&BLANK),
        4,
    );
    let cursor = gtk::gdk::Cursor::from_texture(&texture, 0, 0, None);

    window.set_cursor(Some(&cursor));
}

/// A short fade-in when the surface first maps.  A tick callback ends itself;
/// no timer has to be remembered, and the later fallback still guarantees an
/// opaque screen if the frame clock never ticks.
fn fade_in(overlay: &gtk::Overlay, theme: &Theme) {
    if !theme.fade_in || theme.fade_ms == 0 {
        return;
    }

    overlay.set_opacity(0.0);

    let duration = f64::from(theme.fade_ms) / 1000.0;
    let start = Instant::now();

    overlay.add_tick_callback(move |overlay, _clock| {
        let progress = (start.elapsed().as_secs_f64() / duration).clamp(0.0, 1.0);

        overlay.set_opacity(progress);

        if progress >= 1.0 {
            glib::ControlFlow::Break
        } else {
            glib::ControlFlow::Continue
        }
    });

    // A frame clock that never ticks must not leave the lock transparent: a
    // screen with no visible field cannot be opened.  The fade is decoration;
    // this is the guarantee behind it.
    let fallback = overlay.clone();

    glib::timeout_add_local_once(
        Duration::from_millis(fade_fallback_ms(theme.fade_ms)),
        move || fallback.set_opacity(1.0),
    );
}

/// The fade's safety net is later than the fade itself, so a configured long
/// fade is not cut short when the frame clock is working.
fn fade_fallback_ms(milliseconds: u32) -> u64 {
    u64::from(milliseconds) + 400
}

fn anchor_align(anchor: Anchor) -> gtk::Align {
    match anchor {
        Anchor::Start => gtk::Align::Start,
        Anchor::Center => gtk::Align::Center,
        Anchor::End => gtk::Align::End,
    }
}

/// The six corners a mini widget can sit in.
struct WidgetCells {
    owner: gtk::Grid,
    top_left: gtk::Box,
    top_center: gtk::Box,
    top_right: gtk::Box,
    bottom_left: gtk::Box,
    bottom_center: gtk::Box,
    bottom_right: gtk::Box,
}

impl WidgetCells {
    fn new(owner: gtk::Grid, margin: i32) -> Self {
        Self {
            owner,
            top_left: widget_cell(gtk::Align::Start, gtk::Align::Start, margin),
            top_center: widget_cell(gtk::Align::Center, gtk::Align::Start, margin),
            top_right: widget_cell(gtk::Align::End, gtk::Align::Start, margin),
            bottom_left: widget_cell(gtk::Align::Start, gtk::Align::End, margin),
            bottom_center: widget_cell(gtk::Align::Center, gtk::Align::End, margin),
            bottom_right: widget_cell(gtk::Align::End, gtk::Align::End, margin),
        }
    }

    fn at(&self, position: Position) -> &gtk::Box {
        match position {
            Position::TopLeft => &self.top_left,
            Position::TopCenter => &self.top_center,
            Position::TopRight => &self.top_right,
            Position::BottomLeft => &self.bottom_left,
            Position::BottomCenter => &self.bottom_center,
            Position::BottomRight => &self.bottom_right,
        }
    }
}

fn widget_cell(halign: gtk::Align, valign: gtk::Align, margin: i32) -> gtk::Box {
    let cell = gtk::Box::new(gtk::Orientation::Vertical, 10);

    cell.set_halign(halign);
    cell.set_valign(valign);
    cell.set_margin_start(margin);
    cell.set_margin_end(margin);
    cell.set_margin_top(margin);
    cell.set_margin_bottom(margin);
    cell.set_can_focus(false);

    cell
}

fn build_widget_layer(state: &Rc<RefCell<Locker>>, theme: &Theme) -> gtk::Grid {
    let grid = gtk::Grid::new();

    grid.add_css_class("loka-lock-widget-layer");
    grid.set_hexpand(true);
    grid.set_vexpand(true);
    // Equal columns keep the outer two corners at the actual edges; without
    // this the grid is only as wide as the cards happen to be.
    grid.set_column_homogeneous(true);
    grid.set_can_focus(false);

    let margin = theme.widget_margin.min(400) as i32;
    let cells = WidgetCells::new(grid.clone(), margin);
    let spacer = gtk::Box::new(gtk::Orientation::Vertical, 0);

    spacer.set_vexpand(true);

    grid.attach(&cells.top_left, 0, 0, 1, 1);
    grid.attach(&cells.top_center, 1, 0, 1, 1);
    grid.attach(&cells.top_right, 2, 0, 1, 1);
    grid.attach(&spacer, 1, 1, 1, 1);
    grid.attach(&cells.bottom_left, 0, 2, 1, 1);
    grid.attach(&cells.bottom_center, 1, 2, 1, 1);
    grid.attach(&cells.bottom_right, 2, 2, 1, 1);

    if theme.music {
        build_music_card(state, &cells, theme);
    }

    if theme.weather {
        build_weather_card(state, &cells, theme);
    }

    if theme.battery {
        build_battery_card(state, &cells, theme);
    }

    grid
}

fn build_music_card(state: &Rc<RefCell<Locker>>, cells: &WidgetCells, theme: &Theme) {
    let card = gtk::Box::new(gtk::Orientation::Vertical, 8);

    card.add_css_class("loka-lock-widget");
    card.add_css_class("loka-lock-music");
    card.set_can_focus(false);
    card.set_visible(false);

    let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let art = gtk::Picture::new();

    art.add_css_class("loka-lock-music-art");
    art.set_size_request(56, 56);
    art.set_content_fit(gtk::ContentFit::Cover);
    art.set_can_shrink(true);
    art.set_visible(false);

    let text = gtk::Box::new(gtk::Orientation::Vertical, 2);

    text.set_valign(gtk::Align::Center);

    let title = gtk::Label::new(None);

    title.add_css_class("loka-lock-widget-title");
    title.set_ellipsize(gtk::pango::EllipsizeMode::End);
    title.set_max_width_chars(28);
    title.set_xalign(0.0);

    let artist = gtk::Label::new(None);

    artist.add_css_class("loka-lock-widget-subtitle");
    artist.set_ellipsize(gtk::pango::EllipsizeMode::End);
    artist.set_max_width_chars(28);
    artist.set_xalign(0.0);

    text.append(&title);
    text.append(&artist);
    row.append(&art);
    row.append(&text);
    card.append(&row);

    let mut controls_box = None;
    let mut play_button = None;

    if theme.music_controls {
        let controls = gtk::Box::new(gtk::Orientation::Horizontal, 4);

        controls.set_halign(gtk::Align::Center);
        controls.set_can_focus(false);

        let player = Rc::clone(&state.borrow().music_player);

        for (icon, command, label) in [
            (
                "media-skip-backward-symbolic",
                mpris::Control::Previous,
                "Previous track",
            ),
            (
                "media-playback-start-symbolic",
                mpris::Control::PlayPause,
                "Play or pause",
            ),
            (
                "media-skip-forward-symbolic",
                mpris::Control::Next,
                "Next track",
            ),
        ] {
            let button = gtk::Button::from_icon_name(icon);

            button.add_css_class("loka-lock-widget-button");
            button.update_property(&[gtk::accessible::Property::Label(label)]);
            button.set_can_focus(false);

            let player = Rc::clone(&player);

            button.connect_clicked(move |_| {
                if let Some(player) = player.borrow().clone() {
                    mpris::control(player, command);
                }
            });

            if command == mpris::Control::PlayPause {
                play_button = Some(button.clone());
            }

            controls.append(&button);
        }

        card.append(&controls);
        controls_box = Some(controls);
    }

    cells.at(theme.music_position).append(&card);

    state.borrow_mut().music_surfaces.push(MusicSurface {
        owner: cells.owner.clone(),
        card,
        title,
        artist,
        art,
        controls: controls_box,
        play_button,
    });
}

fn build_weather_card(state: &Rc<RefCell<Locker>>, cells: &WidgetCells, theme: &Theme) {
    let card = gtk::Box::new(gtk::Orientation::Vertical, 2);

    card.add_css_class("loka-lock-widget");
    card.add_css_class("loka-lock-weather");
    card.set_can_focus(false);
    card.set_visible(false);

    let temp = gtk::Label::new(None);

    temp.add_css_class("loka-lock-weather-temp");
    temp.set_xalign(0.0);

    let detail = gtk::Label::new(None);

    detail.add_css_class("loka-lock-widget-subtitle");
    detail.set_ellipsize(gtk::pango::EllipsizeMode::End);
    detail.set_max_width_chars(30);
    detail.set_xalign(0.0);

    card.append(&temp);
    card.append(&detail);
    cells.at(theme.weather_position).append(&card);

    state.borrow_mut().weather_surfaces.push(WeatherSurface {
        owner: cells.owner.clone(),
        card,
        temp,
        detail,
    });
}

fn build_battery_card(state: &Rc<RefCell<Locker>>, cells: &WidgetCells, theme: &Theme) {
    let card = gtk::Box::new(gtk::Orientation::Horizontal, 6);

    card.add_css_class("loka-lock-widget");
    card.add_css_class("loka-lock-battery");
    card.set_can_focus(false);
    card.set_visible(false);

    let label = gtk::Label::new(None);

    label.add_css_class("loka-lock-widget-subtitle");
    card.append(&label);
    cells.at(theme.battery_position).append(&card);

    state.borrow_mut().battery_surfaces.push(BatterySurface {
        owner: cells.owner.clone(),
        card,
        label,
    });
}

fn focus_entry(locker: &Locker) {
    if let Some(entry) = &locker.entry {
        entry.grab_focus();
    } else if let Some(button) = &locker.button {
        // A screen with no field to type in still has something to press.
        button.grab_focus();
    }
}

fn tick_clock(state: &Rc<RefCell<Locker>>) {
    let Ok(now) = glib::DateTime::now_local() else {
        return;
    };

    let locker = state.borrow();
    let time = now
        .format(&locker.theme.clock_format)
        .map(|value| value.to_string())
        .unwrap_or_else(|_| "--:--".to_owned());
    let date = now
        .format(&locker.theme.date_format)
        .map(|value| value.to_string())
        .unwrap_or_default();

    for label in &locker.clocks {
        label.set_text(&time);
    }

    for label in &locker.dates {
        label.set_text(&date);
    }
}

// ---------------------------------------------------------------------------
// Mini widgets
// ---------------------------------------------------------------------------
//
// A widget is presentation only.  It draws inside the lock surface, it can
// hide when there is nothing to say, and its controls call MPRIS transport
// methods -- never `submit`, `unlock` or `release_lock`.  The data comes from
// worker threads through channels, so a slow weather service or a player that
// stopped answering cannot stall the surface.

fn start_widgets(state: &Rc<RefCell<Locker>>) {
    let theme = state.borrow().theme.clone();

    if theme.music {
        let receiver = mpris::spawn(Duration::from_secs(2));

        state.borrow_mut().music = Some(receiver);
    }

    if theme.weather && !theme.weather_location.trim().is_empty() {
        spawn_weather(state);
    }

    let battery = battery::read();
    let mut locker = state.borrow_mut();

    locker.battery = battery;
    locker.battery_checked = Some(Instant::now());
}

fn tick_widgets(state: &Rc<RefCell<Locker>>) {
    update_music(state);
    update_weather(state);
    update_battery(state);
}

fn update_music(state: &Rc<RefCell<Locker>>) {
    {
        let mut locker = state.borrow_mut();

        if let Some(receiver) = locker.music.take() {
            let mut latest: Option<Option<mpris::MusicInfo>> = None;
            let mut keep = true;

            loop {
                match receiver.try_recv() {
                    Ok(info) => latest = Some(info),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        keep = false;
                        latest = Some(None);
                        break;
                    }
                }
            }

            if keep {
                locker.music = Some(receiver);
            }

            if let Some(info) = latest {
                locker.music_info = info;
            }
        }
    }

    let (info, art_enabled, controls_enabled) = {
        let locker = state.borrow();

        (
            locker.music_info.clone(),
            locker.theme.music_art,
            locker.theme.music_controls,
        )
    };
    let uri = info
        .as_ref()
        .map(|info| info.art_uri.as_str())
        .unwrap_or_default();
    let art = if art_enabled && !uri.is_empty() {
        art_texture(state, uri)
    } else {
        None
    };
    let player = info.as_ref().map(|info| info.player.clone());
    let shared = Rc::clone(&state.borrow().music_player);

    *shared.borrow_mut() = player;

    let locker = state.borrow();

    for surface in &locker.music_surfaces {
        let Some(info) = &info else {
            surface.card.set_visible(false);

            continue;
        };

        surface.card.set_visible(true);
        surface.title.set_text(&info.title_line());
        surface.artist.set_text(&info.subtitle_line());

        match &art {
            Some(texture) => {
                surface.art.set_paintable(Some(texture));
                surface.art.set_visible(true);
            }
            None => surface.art.set_visible(false),
        }

        if let Some(button) = &surface.play_button {
            button.set_icon_name(if info.status == "Playing" {
                "media-playback-pause-symbolic"
            } else {
                "media-playback-start-symbolic"
            });
        }

        if let Some(controls) = &surface.controls {
            controls.set_visible(controls_enabled && info.can_control);
        }
    }
}

/// Album art is a local file a player chose to publish.  It is still a file:
/// reject a device, a pipe or an unreasonably large image before asking GDK to
/// decode it on the UI thread.
const MAX_ART_BYTES: u64 = 8 * 1024 * 1024;

fn art_texture(state: &Rc<RefCell<Locker>>, uri: &str) -> Option<gtk::gdk::Texture> {
    let mut locker = state.borrow_mut();

    if let Some(cached) = locker.music_art.get(uri) {
        return cached.clone();
    }

    // A player may publish a cover per track; keeping every one of them alive
    // for the whole lock would grow without bound.
    if locker.music_art.len() >= 32 {
        locker.music_art.clear();
    }

    let texture = gtk::gio::File::for_uri(uri).path().and_then(|path| {
        let metadata = fs::metadata(&path).ok()?;

        if !metadata.is_file() || metadata.len() > MAX_ART_BYTES {
            return None;
        }

        gtk::gdk::Texture::from_filename(path).ok()
    });

    locker.music_art.insert(uri.to_owned(), texture.clone());

    texture
}

fn update_weather(state: &Rc<RefCell<Locker>>) {
    {
        let mut locker = state.borrow_mut();

        if let Some(receiver) = locker.weather.take() {
            let mut keep = true;

            loop {
                match receiver.try_recv() {
                    Ok(weather::Update::Ready(weather)) => {
                        locker.weather_info = Some(weather);
                        locker.weather_failed = false;
                        locker.weather_finished = false;
                        locker.weather_next = Some(
                            Instant::now()
                                + Duration::from_secs(u64::from(locker.theme.weather_refresh)),
                        );
                    }
                    Ok(weather::Update::Done) => {
                        locker.weather_finished = true;
                        locker.weather_failed = false;
                        locker.weather_next = Some(
                            Instant::now()
                                + Duration::from_secs(u64::from(locker.theme.weather_refresh)),
                        );
                    }
                    Ok(weather::Update::Failed) => {
                        locker.weather_finished = false;
                        locker.weather_failed = true;
                        locker.weather_next = Some(Instant::now() + Duration::from_secs(60));
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        keep = false;

                        if !locker.weather_finished {
                            locker.weather_failed = true;
                            locker.weather_next = Some(Instant::now() + Duration::from_secs(60));
                        }

                        break;
                    }
                }
            }

            if keep {
                locker.weather = Some(receiver);
            }
        }
    }

    let (info, failed) = {
        let locker = state.borrow();

        (locker.weather_info.clone(), locker.weather_failed)
    };
    {
        let locker = state.borrow();

        for surface in &locker.weather_surfaces {
            match (&info, failed) {
                (Some(weather), _) => {
                    surface.temp.set_text(&weather.temp);
                    surface.detail.set_text(&weather.detail());
                    surface.card.set_visible(true);
                }
                (None, true) => {
                    surface.temp.set_text("--");
                    surface.detail.set_text("Weather unavailable");
                    surface.card.set_visible(true);
                }
                (None, false) => surface.card.set_visible(false),
            }
        }
    }

    let due = {
        let locker = state.borrow();

        locker.weather.is_none()
            && locker.theme.weather
            && !locker.theme.weather_location.trim().is_empty()
            && locker
                .weather_next
                .is_some_and(|next| Instant::now() >= next)
    };

    if due {
        spawn_weather(state);
    }
}

fn spawn_weather(state: &Rc<RefCell<Locker>>) {
    let (location, units, refresh) = {
        let locker = state.borrow();

        (
            locker.theme.weather_location.clone(),
            locker.theme.weather_units,
            locker.theme.weather_refresh,
        )
    };
    let receiver = weather::spawn(location, units, refresh, weather::cache_path());
    let mut locker = state.borrow_mut();

    locker.weather = Some(receiver);
    locker.weather_next = Some(Instant::now() + Duration::from_secs(u64::from(refresh)));
    locker.weather_failed = false;
    locker.weather_finished = false;
}

fn update_battery(state: &Rc<RefCell<Locker>>) {
    if state.borrow().battery_surfaces.is_empty() {
        return;
    }

    let due = {
        let locker = state.borrow();

        locker
            .battery_checked
            .is_none_or(|checked| checked.elapsed() >= Duration::from_secs(5))
    };

    if due {
        let battery = battery::read();
        let mut locker = state.borrow_mut();

        locker.battery = battery;
        locker.battery_checked = Some(Instant::now());
    }

    let locker = state.borrow();

    for surface in &locker.battery_surfaces {
        match locker.battery {
            Some(battery) => {
                surface.label.set_text(&battery.label());
                surface.card.set_visible(true);
            }
            None => surface.card.set_visible(false),
        }
    }
}

// ---------------------------------------------------------------------------
// Authentication
// ---------------------------------------------------------------------------

fn submit(state: &Rc<RefCell<Locker>>, password: String) {
    {
        let mut locker = state.borrow_mut();
        let sensitive = locker
            .entry
            .as_ref()
            .map(gtk::prelude::WidgetExt::is_sensitive)
            .unwrap_or(false);

        if locker.unlocked
            || !policy::submission_allowed(locker.authenticating, locker.retrying, sensitive)
        {
            return;
        }

        if password.is_empty() {
            show_error(&locker, "Enter your password.");
            focus_entry(&locker);

            return;
        }

        locker.authenticating = true;

        if let Some(entry) = &locker.entry {
            entry.set_text("");
            entry.set_sensitive(false);
        }

        show_error(&locker, "Checking…");
    }

    let mut secret = password.into_bytes();
    let weak = Rc::downgrade(state);

    glib::spawn_future_local(async move {
        let outcome = gtk::gio::spawn_blocking(move || {
            let outcome = auth::authenticate(&mut secret);

            auth::wipe(&mut secret);

            outcome
        })
        .await
        .unwrap_or(AuthOutcome::Unavailable);

        if let Some(state) = weak.upgrade() {
            delivered(&state, outcome);
        }
    });
}

fn delivered(state: &Rc<RefCell<Locker>>, outcome: AuthOutcome) {
    {
        let mut locker = state.borrow_mut();

        if locker.unlocked {
            return;
        }

        locker.authenticating = false;

        if outcome == AuthOutcome::Ok {
            drop(locker);
            unlock(state);

            return;
        }

        if outcome == AuthOutcome::Unavailable {
            // The stack ran and could not check anything, so the answer does
            // not depend on what was typed: asking again would be a trap.  One
            // attempt already proves it; the second is the owner confirming
            // that the password was right and the machine is wrong.
            locker.unavailable = locker.unavailable.saturating_add(1);

            if policy::authentication_unusable(locker.unavailable) {
                drop(locker);
                abandon(state);

                return;
            }
        } else {
            // A wrong password is an answer, and it resets the count.
            locker.unavailable = 0;
        }

        locker.failures = locker.failures.saturating_add(1);
        save_failures(locker.failures);

        if let Some(entry) = &locker.entry {
            entry.set_sensitive(false);
        }

        show_error(
            &locker,
            if outcome == AuthOutcome::Denied {
                "Incorrect password."
            } else {
                "Authentication is unavailable. Try again; a machine that cannot check a \
                 password releases the lock rather than trap you behind it."
            },
        );

        locker.retrying = true;

        let delay = policy::retry_delay_ms(locker.failures);
        let weak = Rc::downgrade(state);
        let source = glib::timeout_add_local_once(Duration::from_millis(delay), move || {
            if let Some(state) = weak.upgrade() {
                let mut locker = state.borrow_mut();

                locker.retrying = false;
                locker.retry_source = None;

                if locker.unlocked {
                    return;
                }

                if let Some(entry) = &locker.entry {
                    entry.set_text("");
                    entry.set_sensitive(true);
                    entry.grab_focus();
                }

                show_error(&locker, retry_hint(&locker));
            }
        });

        locker.retry_source = Some(source);
    }
}

/// Releases a lock whose password this machine has proved it cannot check.
///
/// Two "authentication is unavailable" answers do not depend on what was typed,
/// so the screen can never be opened by the person in front of it.  Covering the
/// session with it would be the lockout the compliance gate exists to avoid:
/// loka lets go, loudly, and leaves the session unlocked.  This is the run-time
/// half of LK-05 -- the preflight normally refuses such a machine before a
/// surface exists.
fn abandon(state: &Rc<RefCell<Locker>>) {
    log(
        "the checking stack cannot answer on this machine; releasing the lock instead of \
         holding a session nobody can open",
    );

    clear_failures();
    release_lock(state);
    CURRENT_LOCKER.with(|slot| slot.borrow_mut().take());

    let application = state.borrow().application.clone();

    application.quit();
}

fn apply_backoff(state: &Rc<RefCell<Locker>>) {
    let mut locker = state.borrow_mut();

    if locker.failures == 0 || locker.retrying || locker.unlocked {
        return;
    }

    if let Some(entry) = &locker.entry {
        entry.set_sensitive(false);
    }

    show_error(&locker, "Wait before trying again.");

    let delay = policy::retry_delay_ms(locker.failures);
    let weak = Rc::downgrade(state);
    let source = glib::timeout_add_local_once(Duration::from_millis(delay), move || {
        if let Some(state) = weak.upgrade() {
            let mut locker = state.borrow_mut();

            locker.retrying = false;
            locker.retry_source = None;

            if locker.unlocked {
                return;
            }

            if let Some(entry) = &locker.entry {
                entry.set_text("");
                entry.set_sensitive(true);
                entry.grab_focus();
            }

            show_error(&locker, retry_hint(&locker));
        }
    });

    locker.retrying = true;
    locker.retry_source = Some(source);
}

/// What the line under the controls says once another attempt is allowed.
///
/// A stack that could not check the password keeps its explanation: replacing
/// it with "Try again." would hide the one thing the owner needs to know.
fn retry_hint(locker: &Locker) -> &'static str {
    if locker.unavailable > 0 {
        "Authentication is unavailable. One more attempt releases the lock."
    } else {
        "Try again."
    }
}

fn show_error(locker: &Locker, message: &str) {
    if let Some(error) = &locker.error {
        error.set_text(message);
    }
}

/// Ends the local lock state after a successful PAM authentication.
fn unlock(state: &Rc<RefCell<Locker>>) {
    let (windows, session, application) = {
        let mut locker = state.borrow_mut();

        if locker.unlocked {
            return;
        }

        log("the password was accepted; releasing the lock");

        locker.unlocked = true;
        locker.retrying = false;
        locker.authenticating = false;
        locker.rebuilds.stop();

        if let Some(source) = locker.retry_source.take() {
            sources::remove(source);
        }

        if let Some(source) = locker.rebuild_source.take() {
            sources::remove(source);
        }

        if let Some((model, handler)) = locker.monitor_model.take() {
            model.disconnect(handler);
        }

        (
            std::mem::take(&mut locker.windows),
            locker.session_lock.take(),
            locker.application.clone(),
        )
    };

    clear_failures();
    remove_live();

    match session {
        Some(instance) => {
            // The compositor owns these windows; ask it to end the lock and
            // only drop the references.
            sys::unlock(&instance);

            drop(windows);
        }
        None => {
            for window in windows {
                window.destroy();
            }
        }
    }

    CURRENT_LOCKER.with(|slot| slot.borrow_mut().take());
    application.quit();
}

/// The compositor ended the lock itself: forget the state without asking it
/// to unlock a second time.
fn unlock_local(state: &Rc<RefCell<Locker>>) {
    let application = {
        let mut locker = state.borrow_mut();

        if locker.unlocked {
            return;
        }

        log("the compositor ended the lock");

        locker.unlocked = true;
        locker.rebuilds.stop();

        if let Some(source) = locker.retry_source.take() {
            sources::remove(source);
        }

        if let Some(source) = locker.rebuild_source.take() {
            sources::remove(source);
        }

        if let Some((model, handler)) = locker.monitor_model.take() {
            model.disconnect(handler);
        }

        locker.session_lock = None;
        locker.windows.clear();
        locker.application.clone()
    };

    clear_failures();
    remove_live();
    CURRENT_LOCKER.with(|slot| slot.borrow_mut().take());
    application.quit();
}

// ---------------------------------------------------------------------------
// Turning a taken lock into a surface
// ---------------------------------------------------------------------------

/// Records the first time a lock window reaches the screen.  This is when the
/// screen is really covered, so it is also when a suspend may proceed and when
/// the shell knows a crash needs a replacement lock.
fn mark_presented(state: &Rc<RefCell<Locker>>) {
    let first = {
        let mut locker = state.borrow_mut();

        if locker.presented {
            false
        } else {
            locker.presented = true;
            true
        }
    };

    if first {
        write_live();
        mark_ready();
    }
}

/// Releases a lock that never reached the screen.
///
/// This is deliberately not an unlock: the owner did not authenticate, and the
/// session is only spared a compositor background it could never leave.  The
/// exit status tells the shell to retry before giving up on locking at all.
fn arm_presentation_check(state: &Rc<RefCell<Locker>>) {
    let weak = Rc::downgrade(state);

    glib::timeout_add_local_once(PRESENT_DEADLINE, move || {
        let Some(state) = weak.upgrade() else {
            return;
        };
        let (presented, unlocked) = {
            let locker = state.borrow();

            (locker.presented, locker.unlocked)
        };

        if presented || unlocked {
            return;
        }

        log("the lock has no surface on screen; releasing it instead of covering the session");
        release_lock(&state);
        LOCK_UNPRESENTED.with(|unpresented| unpresented.set(true));
        finish_ready_wait();

        let application = state.borrow().application.clone();

        CURRENT_LOCKER.with(|slot| slot.borrow_mut().take());
        application.quit();
    });
}

fn release_lock(state: &Rc<RefCell<Locker>>) {
    let (instance, windows) = {
        let mut locker = state.borrow_mut();

        // Mark the lock ended first: the library emits `unlocked` from
        // `sys::unlock`, and that handler must not try to unlock (or borrow
        // this state) a second time.
        locker.unlocked = true;
        locker.rebuilds.stop();

        if let Some(source) = locker.rebuild_source.take() {
            sources::remove(source);
        }

        if let Some((model, handler)) = locker.monitor_model.take() {
            model.disconnect(handler);
        }

        (
            locker.session_lock.take(),
            std::mem::take(&mut locker.windows),
        )
    };

    match instance {
        Some(instance) => {
            // The library unmaps and destroys the windows with the lock.
            sys::unlock(&instance);
            drop(windows);
        }
        None => {
            for window in windows {
                window.destroy();
            }
        }
    }

    remove_live();
}

// ---------------------------------------------------------------------------
// The failed-attempt count
// ---------------------------------------------------------------------------

pub fn failure_path() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("LOKA_LOCK_STATE_FILE")
        && !path.is_empty()
    {
        return Some(PathBuf::from(path));
    }

    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
        .map(|path| path.join("loka").join("lock-failures"))
}

fn load_failures() -> u32 {
    let Some(path) = failure_path() else {
        return 0;
    };

    fs::read_to_string(path)
        .ok()
        .and_then(|contents| contents.trim().parse::<u32>().ok())
        .unwrap_or(0)
        .min(60)
}

fn save_failures(failures: u32) {
    let Some(path) = failure_path() else {
        return;
    };

    let Some(directory) = path.parent() else {
        return;
    };

    if fs::create_dir_all(directory).is_err() {
        log("could not create the lock-state directory");

        return;
    }

    let _ = fs::set_permissions(
        directory,
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    );

    let result = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&path)
        .and_then(|mut file| {
            use std::io::Write;

            writeln!(file, "{failures}")
        });

    if result.is_err() {
        log("could not persist the failed-attempt count");
    }
}

fn clear_failures() {
    if let Some(path) = failure_path() {
        let _ = fs::remove_file(path);
    }
}

// ---------------------------------------------------------------------------
// Presentation
// ---------------------------------------------------------------------------

fn install_css(theme: &Theme) {
    let Some(display) = gtk::gdk::Display::default() else {
        return;
    };

    let css = gtk::CssProvider::new();

    css.load_from_string(&theme.css());

    gtk::style_context_add_provider_for_display(
        &display,
        &css,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
}

fn log(message: &str) {
    eprintln!("loka-lock: {message}");
}

#[cfg(test)]
mod tests {
    use super::fade_fallback_ms;

    #[test]
    fn the_fade_fallback_never_cuts_a_long_fade_short() {
        assert_eq!(fade_fallback_ms(220), 620);
        assert_eq!(fade_fallback_ms(2000), 2400);
    }
}
