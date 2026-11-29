// hasp -- a lock screen and session authenticator written in Rust, GTK4 and
// GNU Guile Scheme
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! The lock screen.
//!
//! Locking is not a panel that can be clicked away.  On a compositor that
//! implements `ext-session-lock-v1`, hasp asks the compositor for a session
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
//! A lock nobody can open is not a lock, it is a brick.  The screen therefore
//! asks [`crate::auth::capability`] what this machine can actually check before
//! it draws anything, and presents one of two things:
//!
//! * [`UnlockMode::Password`] when a verified PAM stack or the host's setuid
//!   `unix_chkpwd` can check the session password;
//! * [`UnlockMode::Passwordless`] when nothing on this machine can: no entry,
//!   an honest line explaining why, and an Unlock button.  Enter, space,
//!   Escape or a click unlocks it, so the owner gets their session back.
//!
//! A password screen also relaxes into the second mode at run time if two
//! attempts in a row come back "authentication is unavailable" -- the answer
//! then does not depend on what was typed, and holding the session hostage
//! behind it would be the lockout this design exists to avoid.  Only a
//! fail-closed configuration (`HASP_LOCK_STRICT` or `HASP_LOCK_FAIL_CLOSED`)
//! keeps the old refusal to lock.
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
use std::fs;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use gtk4 as gtk;
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};

use crate::auth::{self, AuthOutcome};
use crate::logind::{self, Trigger};
use crate::policy;
use crate::settings::Settings;
use crate::sources;
use crate::theme::Theme;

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
const PRESENT_DEADLINE: Duration = Duration::from_secs(2);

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
/// A host shell can run `hasp --watch` once and leave the process alive; the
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
/// `--lock` and `--watch` start `hasp --lock-now` as another process, and that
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
/// in this process; `hasp --lock` is the same entry point a keybinding uses.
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

/// The hasp binary a lock process should run.
///
/// A shell that links this crate is not necessarily named hasp, so the
/// executable cannot be `current_exe`: `HASP_BIN` is obeyed first, then a
/// sibling `hasp` beside the caller, then `$PATH`.  Running `hasp --lock`
/// itself hits the sibling case on its own binary.
fn hasp_executable() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("HASP_BIN")
        && !path.is_empty()
    {
        return Some(PathBuf::from(path));
    }

    if let Ok(current) = std::env::current_exe() {
        if current.file_name().and_then(|name| name.to_str()) == Some("hasp") {
            return Some(current);
        }

        if let Some(directory) = current.parent() {
            let sibling = directory.join("hasp");

            if sibling.is_file() {
                return Some(sibling);
            }
        }
    }

    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|directory| directory.join("hasp"))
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

        let Some(executable) = hasp_executable() else {
            log("could not find hasp to start the lock screen; set HASP_BIN");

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
            command.env("HASP_LOCK_READY_FILE", path);
        }

        if let Some(path) = &live {
            command.env("HASP_LOCK_LIVE_FILE", path);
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
        .map(|path| path.join("hasp").join("lock-ready"))
}

/// The marker a lock screen leaves while it has a surface on screen.  The
/// shell's supervisor restarts a locker that dies without removing it.
fn live_path() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("HASP_LOCK_LIVE_FILE")
        && !path.is_empty()
    {
        return Some(PathBuf::from(path));
    }

    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
        .map(|path| path.join("hasp").join("lock-live"))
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

        if let Some(path) = std::env::var_os("HASP_LOCK_READY_FILE")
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

/// How a lock screen lets its owner back in.
///
/// This is [`crate::auth::capability`] as the surface sees it.  The difference
/// matters to the owner: one screen asks for a secret, the other explains that
/// this machine cannot check one and unlocks on a deliberate key press or
/// click.  Neither mode ever unlocks on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UnlockMode {
    /// A password, checked by the verified stack.
    #[default]
    Password,
    /// No password this machine can check: the screen unlocks without one.
    Passwordless,
}

struct Locker {
    application: gtk::Application,
    theme: Theme,
    windows: Vec<gtk::ApplicationWindow>,
    entry: Option<gtk::PasswordEntry>,
    /// The button on the primary surface: it submits a password, or unlocks a
    /// screen that has none.
    button: Option<gtk::Button>,
    error: Option<gtk::Label>,
    clocks: Vec<gtk::Label>,
    dates: Vec<gtk::Label>,
    /// The line above the controls on every surface.  Kept so a screen that
    /// stops asking for a password can say so without rebuilding: the
    /// compositor owns these windows, and a lock that drops them for even one
    /// frame is a lock the session may not get back.
    messages: Vec<gtk::Label>,
    /// How this screen lets its owner back in.  Decided once, before a surface
    /// exists, and only ever relaxed while it is up.
    unlock: UnlockMode,
    /// Attempts that came back "authentication is unavailable".  Two of them
    /// in a row end the password prompt.
    unavailable: u8,
    /// When the surfaces last reached the screen.  A key that arrives with the
    /// lock -- the Return that was already on its way, say -- must not dismiss
    /// a screen that never got a chance to be one.
    armed: Instant,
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
}

use gtk::glib;

/// Why the lock screen cannot cover this session, or `None` when one of the
/// two presentation paths can.  Pure, so the rule can be read and tested
/// without a display.
pub fn presentation_blocker(
    has_display: bool,
    session_lock: bool,
    layer_shell: bool,
) -> Option<&'static str> {
    if !has_display {
        Some("there is no display to cover")
    } else if !session_lock && !layer_shell {
        Some("the compositor has neither ext-session-lock-v1 nor layer shell")
    } else {
        None
    }
}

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

/// Initialises GTK for `--check`, whose report asks the display which
/// presentation path exists.  Harmless if there is no display or GTK was
/// already initialised.
pub fn init_for_report() {
    let _ = gtk::init();
}

/// What `--check` reports for the presentation half.  GTK must already be
/// initialised (`init_for_report`) for the display to be discoverable.
pub fn presentation_summary() -> String {
    let display = gtk::gdk::Display::default();

    if display.is_none() {
        return "unavailable (there is no display to cover)".to_owned();
    }

    if sys::is_supported() {
        return "ext-session-lock-v1 (the compositor owns the lock surfaces)".to_owned();
    }

    if layer_shell_available() {
        return "layer shell (compatibility overlay; the compositor has no ext-session-lock-v1)"
            .to_owned();
    }

    "unavailable (the compositor has neither ext-session-lock-v1 nor layer shell)".to_owned()
}

/// Why this machine cannot lock, or `None` when it can.
///
/// Asked before the first lock surface exists.  A lock this compositor cannot
/// enforce, or a screen whose password this machine cannot check, is not a
/// lock worth taking: it would leave the session covered with no way back in.
pub fn blocker() -> Option<String> {
    let display = gtk::gdk::Display::default();
    let session_lock = display.is_some() && sys::is_supported();
    let layer_shell = display.is_some() && layer_shell_available();

    if let Some(reason) = presentation_blocker(display.is_some(), session_lock, layer_shell) {
        return Some(reason.to_owned());
    }

    auth::blocker()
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
        .application_id("org.jointhefreeworld.hasp.lock")
        .build();

    application.connect_activate(activate);

    LOCK_FAILED.with(|failed| failed.set(false));
    LOCK_UNPRESENTED.with(|unpresented| unpresented.set(false));
    LOCK_READY.with(|ready| ready.set(false));

    let exit = application.run_with_args(&["hasp-lock"]);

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

    // What this machine can check, asked before a surface exists.  A machine
    // that cannot check a password gets a screen that unlocks without one:
    // the alternative is a session its owner cannot get back into.
    let capability = auth::capability();
    let unlock = if capability.checks_passwords() {
        UnlockMode::Password
    } else {
        UnlockMode::Passwordless
    };

    if unlock == UnlockMode::Passwordless {
        log(&format!(
            "{}; this lock screen will unlock without a password",
            capability.summary()
        ));
    }

    let theme = LOADED_THEME
        .with(|slot| slot.borrow().clone())
        .unwrap_or_default();

    install_css(&theme);

    let state = Rc::new(RefCell::new(Locker {
        application: application.clone(),
        theme,
        windows: Vec::new(),
        entry: None,
        button: None,
        error: None,
        clocks: Vec::new(),
        dates: Vec::new(),
        messages: Vec::new(),
        unlock,
        unavailable: 0,
        armed: Instant::now(),
        failures: load_failures(),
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
    }));

    CURRENT_LOCKER.with(|slot| *slot.borrow_mut() = Some(Rc::clone(&state)));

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
        }

        glib::ControlFlow::Continue
    });

    tick_clock(&state);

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
    let Some(path) = std::env::var_os("HASP_LOCK_READY_FILE") else {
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
        .title("hasp lock")
        .build();

    window.set_deletable(false);
    window.add_css_class("hasp-lock");

    // There is no window-manager close, no click outside that ends a lock, and
    // no key that ends one a password could end.  Escape belongs to the screen
    // that has no password to ask for.
    window.connect_close_request(|_| glib::Propagation::Stop);
    connect_passwordless_keys(&window, state);

    let weak = Rc::downgrade(state);

    window.connect_map(move |_| {
        if let Some(state) = weak.upgrade() {
            arm_passwordless_keys(&state);
            mark_presented(&state);
        }
    });

    let content = build_content(state, primary);

    window.set_child(Some(&content.overlay));

    // The session-lock library destroys a window when its output disappears.
    // Detach its widgets before GTK frees the children, and rebuild if the
    // primary output -- the one with the password field -- was the one lost.
    {
        let clock = content.clock.clone();
        let date = content.date.clone();
        let message = content.message.clone();
        let entry = content.entry.clone();
        let button = content.button.clone();
        let error = content.error.clone();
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
                locker.messages.retain(|candidate| candidate != &message);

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
        locker.messages.clear();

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
        .title("hasp lock")
        .build();

    window.set_deletable(false);
    window.add_css_class("hasp-lock");
    window.connect_close_request(|_| glib::Propagation::Stop);
    connect_passwordless_keys(&window, state);

    let weak = Rc::downgrade(state);

    window.connect_map(move |_| {
        if let Some(state) = weak.upgrade() {
            arm_passwordless_keys(&state);
            mark_presented(&state);
        }
    });

    window.set_child(Some(&build_content(state, primary).overlay));

    window.init_layer_shell();
    window.set_layer(Layer::Overlay);
    window.set_namespace(Some("hasp-lock"));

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
}

// ---------------------------------------------------------------------------
// The surfaces' content
// ---------------------------------------------------------------------------

/// The widgets one lock window shows.  The handles come back with the tree so
/// a destroyed session window can be detached from the locker's borrowed
/// lists before GTK frees its children.
struct Content {
    overlay: gtk::Overlay,
    clock: gtk::Label,
    date: gtk::Label,
    message: gtk::Label,
    entry: Option<gtk::PasswordEntry>,
    button: Option<gtk::Button>,
    error: Option<gtk::Label>,
}

fn build_content(state: &Rc<RefCell<Locker>>, primary: bool) -> Content {
    let (theme, mode) = {
        let locker = state.borrow();

        (locker.theme.clone(), locker.unlock)
    };
    let overlay = gtk::Overlay::new();
    let background = gtk::Box::new(gtk::Orientation::Vertical, 0);

    background.add_css_class("hasp-lock-background");
    background.set_hexpand(true);
    background.set_vexpand(true);
    overlay.set_child(Some(&background));

    let panel = gtk::Box::new(gtk::Orientation::Vertical, 10);

    panel.add_css_class("hasp-lock-panel");
    panel.set_halign(gtk::Align::Center);
    panel.set_valign(gtk::Align::Center);
    overlay.add_overlay(&panel);

    let clock = gtk::Label::new(None);

    clock.add_css_class("hasp-lock-clock");
    panel.append(&clock);

    let date = gtk::Label::new(None);

    date.add_css_class("hasp-lock-date");
    panel.append(&date);

    // The line above the controls.  A screen with no password says why rather
    // than asking for one it could not check.
    let message = gtk::Label::new(Some(match (primary, mode) {
        (true, UnlockMode::Password) => theme.prompt.as_str(),
        (true, UnlockMode::Passwordless) => theme.unavailable_message.as_str(),
        (false, _) => theme.locked_message.as_str(),
    }));

    message.add_css_class("hasp-lock-message");

    if primary && mode == UnlockMode::Passwordless {
        message.add_css_class("hasp-lock-unavailable");
        message.set_wrap(true);
        message.set_max_width_chars(48);
    }

    panel.append(&message);

    {
        let mut locker = state.borrow_mut();

        locker.clocks.push(clock.clone());
        locker.dates.push(date.clone());
        locker.messages.push(message.clone());
    }

    if !primary {
        return Content {
            overlay,
            clock,
            date,
            message,
            entry: None,
            button: None,
            error: None,
        };
    }

    let entry = match mode {
        UnlockMode::Password => Some(build_password_entry(state, &theme, &panel)),
        UnlockMode::Passwordless => None,
    };
    let button = gtk::Button::with_label("Unlock");

    button.add_css_class("hasp-lock-unlock");
    button.set_halign(gtk::Align::Center);
    panel.append(&button);

    let weak = Rc::downgrade(state);

    button.connect_clicked(move |_| {
        let Some(state) = weak.upgrade() else {
            return;
        };
        let (passwordless, text) = {
            let locker = state.borrow();

            (
                locker.unlock == UnlockMode::Passwordless,
                locker
                    .entry
                    .as_ref()
                    .map(|entry| entry.text().to_string())
                    .unwrap_or_default(),
            )
        };

        if passwordless {
            // No secret to check: the click is the whole answer.
            log("the Unlock button ended a lock with no password");
            unlock(&state);
        } else {
            submit(&state, text);
        }
    });

    let error = match mode {
        UnlockMode::Password => {
            let error = gtk::Label::new(None);

            error.add_css_class("hasp-lock-error");
            panel.append(&error);

            Some(error)
        }
        UnlockMode::Passwordless => None,
    };

    {
        let mut locker = state.borrow_mut();

        locker.entry = entry.clone();
        locker.button = Some(button.clone());
        locker.error = error.clone();
    }

    Content {
        overlay,
        clock,
        date,
        message,
        entry,
        button: Some(button),
        error,
    }
}

/// The password field, and the `activate` signal that submits it.
fn build_password_entry(
    state: &Rc<RefCell<Locker>>,
    theme: &Theme,
    panel: &gtk::Box,
) -> gtk::PasswordEntry {
    let entry = gtk::PasswordEntry::new();

    entry.set_show_peek_icon(false);
    entry.set_size_request(theme.entry_width as i32, -1);
    entry.set_halign(gtk::Align::Center);
    panel.append(&entry);

    let weak = Rc::downgrade(state);

    entry.connect_activate(move |entry| {
        if let Some(state) = weak.upgrade() {
            submit(&state, entry.text().to_string());
        }
    });

    entry
}

/// How long a lock screen has to be on screen before a key may unlock it.
///
/// A key press can be in flight when a lock appears -- the Return the owner
/// pressed in a terminal a moment before locking, a held key repeating -- and
/// a screen dismissed by a keystroke it never saw is not a screen at all.
const PASSWORDLESS_GRACE: Duration = Duration::from_millis(750);

/// Records that the lock is on screen now, and that a key may end it.
fn arm_passwordless_keys(state: &Rc<RefCell<Locker>>) {
    let now = Instant::now();

    if let Ok(mut locker) = state.try_borrow_mut() {
        locker.armed = now;
    }
}

/// Enter, space or Escape unlocks a screen that has no password to ask for.
///
/// Only a deliberate key asks: a single modifier or a bare character typed by
/// a pocket keyboard does not end the lock.
fn connect_passwordless_keys(window: &gtk::ApplicationWindow, state: &Rc<RefCell<Locker>>) {
    let keys = gtk::EventControllerKey::new();
    let weak = Rc::downgrade(state);

    keys.connect_key_pressed(move |_, key, _, _| {
        let Some(state) = weak.upgrade() else {
            return glib::Propagation::Proceed;
        };
        let (passwordless, armed) = {
            let locker = state.borrow();

            (
                locker.unlock == UnlockMode::Passwordless,
                locker.armed.elapsed() >= PASSWORDLESS_GRACE,
            )
        };

        if passwordless
            && armed
            && matches!(
                key,
                gtk::gdk::Key::Return
                    | gtk::gdk::Key::KP_Enter
                    | gtk::gdk::Key::space
                    | gtk::gdk::Key::Escape
            )
        {
            log("a deliberate key ended a lock with no password");
            unlock(&state);

            return glib::Propagation::Stop;
        }

        glib::Propagation::Proceed
    });

    window.add_controller(keys);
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

        if locker.unlock == UnlockMode::Passwordless
            || locker.unlocked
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

            if policy::give_up_asking(locker.unavailable, auth::refuse_without_auth()) {
                drop(locker);
                stop_asking(state);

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
            } else if auth::strict_mode() {
                "Authentication is unavailable. The screen stays locked."
            } else {
                "Authentication is unavailable. Try again; a screen that cannot check a \
                 password unlocks without one."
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

/// Stops asking for a password the machine cannot check.
///
/// The live surfaces are transformed, not rebuilt: the compositor owns a
/// session lock's windows, and a lock that drops them for even one frame leaves
/// the session showing the compositor's own "locked, no surface" background.
/// The entry is hidden, every surface's line is replaced with the explanation,
/// and the button and key controller already unlock a passwordless screen.  A
/// deliberate relaxation with a loud log line, and what keeps hasp from locking
/// an owner out of their own session.
fn stop_asking(state: &Rc<RefCell<Locker>>) {
    {
        let mut locker = state.borrow_mut();

        if locker.unlocked || locker.unlock == UnlockMode::Passwordless {
            return;
        }

        locker.unlock = UnlockMode::Passwordless;
        locker.authenticating = false;
        locker.retrying = false;
        locker.failures = 0;
        locker.unavailable = 0;

        if let Some(source) = locker.retry_source.take() {
            sources::remove(source);
        }

        if let Some(entry) = locker.entry.take() {
            entry.set_text("");
            entry.set_visible(false);
        }

        for message in &locker.messages {
            message.set_text(&locker.theme.unavailable_message);
            message.add_css_class("hasp-lock-unavailable");
            message.set_wrap(true);
            message.set_max_width_chars(48);
        }

        if let Some(error) = &locker.error {
            error.set_text("");
        }
    }

    // A count carried over from a stack that could not answer must not throttle
    // a screen that no longer asks.
    clear_failures();
    log("nothing this machine can run checks a password; the lock screen now unlocks without one");
}

fn apply_backoff(state: &Rc<RefCell<Locker>>) {
    let mut locker = state.borrow_mut();

    if locker.unlock == UnlockMode::Passwordless
        || locker.failures == 0
        || locker.retrying
        || locker.unlocked
    {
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
        "Authentication is unavailable. One more attempt unlocks without a password."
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

        log(if locker.unlock == UnlockMode::Passwordless {
            "releasing a lock that had no password to ask for"
        } else {
            "the password was accepted; releasing the lock"
        });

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

fn failure_path() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("HASP_LOCK_STATE_FILE")
        && !path.is_empty()
    {
        return Some(PathBuf::from(path));
    }

    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
        .map(|path| path.join("hasp").join("lock-failures"))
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
    eprintln!("hasp-lock: {message}");
}
