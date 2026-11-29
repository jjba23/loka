// loka -- a lock screen and session authenticator written in Rust, GTK4 and
// GNU Guile Scheme
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! Authenticating the session user.
//!
//! PAM is not linked.  The lock screen loads the running system's `libpam` at
//! run time, because the library that answers owns the module directory and
//! knows the setuid helper those modules exec.  The declarations below are the
//! whole ABI boundary; they are reviewed against `security/pam_appl.h`.
//!
//! A store-built loka (Nix, Guix) links its own C library, so the host's
//! `libpam` cannot always be loaded into it: that library may need the host's
//! `libaudit` and `libeconf`, which the store's loader does not search, and may
//! be built against a newer glibc than the one already in the process.  Two
//! consequences follow, and both are handled here:
//!
//! * the dependencies of a host library are read from its own `DT_NEEDED`
//!   entries and opened first ([`crate::elf`]), so the host `libpam` — and
//!   with it the administrator's stack — loads whenever the process's C
//!   library is new enough for it;
//! * when it is not, the store's own `libpam` answers, and its `pam_unix` execs
//!   the store's `unix_chkpwd`, which is not setuid: every password would come
//!   back as `PAM_AUTHINFO_UNAVAIL`.
//!
//! The second case is why loka does not take "the library loaded" for an
//! answer.  Before the screen is covered it verifies, for the stack it is
//! about to use, that every module the stack requires is installed in that
//! library's own module directory and that a `pam_unix` verifier has a setuid
//! helper to reach the shadow database.  Only a stack that passes becomes a
//! [`Capability::Pam`].  Otherwise the host's setuid `unix_chkpwd` is asked
//! directly — the same credential check `pam_unix` makes, through the one
//! helper every distribution installs for exactly this purpose — and when even
//! that is unavailable the lock screen presents itself with no password at all
//! rather than trapping its owner behind a check that can never succeed.  That
//! last case is [`Capability::NoPassword`]; `LOKA_LOCK_FAIL_CLOSED` (or
//! `LOKA_LOCK_STRICT`) makes such a machine refuse to lock instead.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

use crate::elf;

// ---------------------------------------------------------------------------
// security/pam_appl.h
// ---------------------------------------------------------------------------

const PAM_SUCCESS: c_int = 0;
const PAM_PERM_DENIED: c_int = 6;
const PAM_AUTH_ERR: c_int = 7;
const PAM_AUTHINFO_UNAVAIL: c_int = 9;
const PAM_USER_UNKNOWN: c_int = 10;
const PAM_MAXTRIES: c_int = 11;
const PAM_NEW_AUTHTOK_REQD: c_int = 12;
const PAM_ACCT_EXPIRED: c_int = 13;
const PAM_CONV_ERR: c_int = 19;

const PAM_SILENT: c_int = 0x8000;
const PAM_DISALLOW_NULL_AUTHTOK: c_int = 0x0001;

const PAM_PROMPT_ECHO_OFF: c_int = 1;
const PAM_PROMPT_ECHO_ON: c_int = 2;
const PAM_ERROR_MSG: c_int = 3;
const PAM_TEXT_INFO: c_int = 4;

#[repr(C)]
struct PamMessage {
    msg_style: c_int,
    msg: *const c_char,
}

#[repr(C)]
struct PamResponse {
    resp: *mut c_char,
    resp_retcode: c_int,
}

type ConversationFn = unsafe extern "C" fn(
    count: c_int,
    messages: *const *const PamMessage,
    responses: *mut *mut PamResponse,
    data: *mut c_void,
) -> c_int;

#[repr(C)]
struct PamConv {
    conv: Option<ConversationFn>,
    appdata_ptr: *mut c_void,
}

type PamStart = unsafe extern "C" fn(
    service: *const c_char,
    user: *const c_char,
    conversation: *const PamConv,
    handle: *mut *mut c_void,
) -> c_int;

type PamStartConfdir = unsafe extern "C" fn(
    service: *const c_char,
    user: *const c_char,
    conversation: *const PamConv,
    confdir: *const c_char,
    handle: *mut *mut c_void,
) -> c_int;

type PamEnd = unsafe extern "C" fn(handle: *mut c_void, status: c_int) -> c_int;
type PamAuthenticate = unsafe extern "C" fn(handle: *mut c_void, flags: c_int) -> c_int;
type PamStrError = unsafe extern "C" fn(handle: *mut c_void, status: c_int) -> *const c_char;

// ---------------------------------------------------------------------------
// Results and diagnostics
// ---------------------------------------------------------------------------

/// What the lock screen is allowed to conclude from one attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthOutcome {
    /// The password was accepted.
    Ok,
    /// The password was wrong (or the account cannot try again now).
    Denied,
    /// The password could not be checked at all.
    Unavailable,
}

/// Which stack would answer on this machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stack {
    /// An administrator's `/etc/pam.d/<name>` file; authoritative when it runs.
    Admin(&'static str),
    /// loka's own `pam_unix` service in the user's runtime directory.
    Private(PathBuf),
    /// No PAM service and no library: only the host's helper can answer.
    LocalFallback,
}

/// What can check this session's password, verified before the screen is
/// covered.
///
/// This is the whole decision the lock screen acts on: with [`Capability::Pam`]
/// or [`Capability::Helper`] it shows a password, and with
/// [`Capability::NoPassword`] it unlocks without one.  It is computed once per
/// process by [`capability`], so the screen, `--check` and the report cannot
/// disagree about what this machine can do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Capability {
    /// A PAM stack this process verified it can run, in a library it loaded.
    Pam {
        library: String,
        service: String,
        /// The directory the stack's modules were resolved in.
        modules: PathBuf,
    },
    /// The host's setuid helper, when no PAM stack on this machine could check
    /// a password.
    Helper { helper: String },
    /// Nothing can check a password: the lock must unlock without one.
    NoPassword { reason: String },
}

impl Capability {
    /// False only when no password can be checked on this machine.
    pub fn checks_passwords(&self) -> bool {
        !matches!(self, Self::NoPassword { .. })
    }

    /// One line for `--check` and the `--test-auth` header.
    pub fn summary(&self) -> String {
        match self {
            Self::Pam {
                library,
                service,
                modules,
            } => format!(
                "password (PAM service {service:?} from {library}, modules in {})",
                modules.display()
            ),
            Self::Helper { helper } => format!(
                "password (the host's {helper}; no PAM stack on this machine could check one)"
            ),
            Self::NoPassword { reason } => format!("passwordless ({reason})"),
        }
    }
}

// ---------------------------------------------------------------------------
// libpam at run time
// ---------------------------------------------------------------------------

struct Pam {
    handle: *mut c_void,
    path: String,
    /// Where this library looks for modules, most specific first.
    module_dirs: Vec<PathBuf>,
    /// Where this library looks for service files, most specific first.
    config_dirs: Vec<PathBuf>,
    start: PamStart,
    start_confdir: Option<PamStartConfdir>,
    end: PamEnd,
    authenticate: PamAuthenticate,
    acct_mgmt: PamAuthenticate,
    strerror: PamStrError,
}

// The handle and the function pointers are immutable after `open`, and every
// call creates its own PAM handle, so sharing the resolved library is safe.
unsafe impl Send for Pam {}
unsafe impl Sync for Pam {}

impl Drop for Pam {
    fn drop(&mut self) {
        // The instance a probe keeps is never dropped; a candidate that failed
        // verification is, and releasing it leaves the process as it was.
        if !self.handle.is_null() {
            unsafe { libc::dlclose(self.handle) };
        }
    }
}

impl Pam {
    fn open(path: &str) -> Result<Self, String> {
        let handle = open_shared_object(Path::new(path), 0, false)?;

        macro_rules! resolve {
            ($symbol:literal) => {{
                let name = concat!($symbol, "\0");
                let symbol = unsafe { libc::dlsym(handle, name.as_ptr() as *const c_char) };

                if symbol.is_null() {
                    unsafe { libc::dlclose(handle) };

                    return Err(format!("{path} does not export {}", $symbol));
                }

                unsafe { std::mem::transmute(symbol) }
            }};
        }

        let start: PamStart = resolve!("pam_start");
        let end: PamEnd = resolve!("pam_end");
        let authenticate: PamAuthenticate = resolve!("pam_authenticate");
        let acct_mgmt: PamAuthenticate = resolve!("pam_acct_mgmt");
        let strerror: PamStrError = resolve!("pam_strerror");

        // Optional: only a libpam older than 1.4 lacks it, and only a machine
        // with no session stack to borrow asks for it.
        let optional = b"pam_start_confdir\0";
        let confdir = unsafe { libc::dlsym(handle, optional.as_ptr() as *const c_char) };
        let start_confdir = if confdir.is_null() {
            None
        } else {
            Some(unsafe { std::mem::transmute::<*mut c_void, PamStartConfdir>(confdir) })
        };

        Ok(Self {
            handle,
            path: path.to_owned(),
            module_dirs: module_directories(path),
            config_dirs: config_directories(path),
            start,
            start_confdir,
            end,
            authenticate,
            acct_mgmt,
            strerror,
        })
    }
}

// ---------------------------------------------------------------------------
// The libraries a distribution keeps, and their dependencies
// ---------------------------------------------------------------------------

/// Where a distribution keeps its libraries.
///
/// `/usr/lib64` and `/lib64` are Fedora, openSUSE, Arch and their relatives;
/// Debian-style multiarch directories carry an architecture triple, so those
/// are discovered rather than listed.  Every one of them is a host path: a
/// store build simply finds none of them.
const LIBRARY_DIRS: [&str; 9] = [
    "/usr/lib64",
    "/lib64",
    "/usr/lib",
    "/lib",
    "/usr/local/lib",
    "/usr/local/lib64",
    "/opt/local/lib",
    "/opt/homebrew/lib",
    "/usr/pkg/lib",
];

/// The sonames `libpam` is installed under.
///
/// `libpam.so.0` is Linux-PAM; the numbered ones are OpenPAM on the BSDs, and
/// macOS keeps a major version in the name.
const SONAMES: [&str; 8] = [
    "libpam.so.0",
    "libpam.so.6",
    "libpam.so.5",
    "libpam.so.4",
    "libpam.so.3",
    "libpam.so.2",
    "libpam.so.1",
    "libpam.so",
];

/// macOS names its PAM library with the major version, not `libpam.so`.
const DYLIB: &str = "libpam.2.dylib";

fn is_glibc_soname(soname: &str) -> bool {
    matches!(
        soname,
        "libc.so.6"
            | "libm.so.6"
            | "libmvec.so.1"
            | "libpthread.so.0"
            | "libdl.so.2"
            | "librt.so.1"
            | "libresolv.so.2"
            | "libutil.so.1"
            | "libanl.so.1"
    ) || soname.starts_with("ld-linux")
        || soname.starts_with("libnss_")
}

/// The library directories to try, most host-specific first.
///
/// `LOKA_PAM_LIB` names one library explicitly and is reported even when it
/// does not load: a typo there is a configuration error, not something to
/// paper over with the next candidate.  The path the build linked against comes
/// after the host's own libraries, because a store build's `libpam` cannot
/// reach the host's setuid helper; the loader's own search is the last resort.
pub fn candidates() -> Vec<String> {
    let mut paths: Vec<String> = Vec::new();

    if let Some(library) = std::env::var("LOKA_PAM_LIB")
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
    {
        push_unique(&mut paths, library);
    }

    for directory in library_directories() {
        for soname in SONAMES {
            let path = directory.join(soname);

            if path.is_file() {
                push_unique(&mut paths, path.to_string_lossy().into_owned());
            }
        }

        let dylib = directory.join(DYLIB);

        if dylib.is_file() {
            push_unique(&mut paths, dylib.to_string_lossy().into_owned());
        }
    }

    if let Some(libdir) = option_env!("LOKA_PAM_LIBDIR")
        && !libdir.is_empty()
    {
        push_unique(&mut paths, format!("{libdir}/libpam.so.0"));
    }

    // By name, through the loader: it knows paths this list cannot.
    for soname in ["libpam.so.0", "libpam.so", DYLIB] {
        push_unique(&mut paths, soname.to_owned());
    }

    paths
}

fn library_directories() -> Vec<PathBuf> {
    let mut directories: Vec<PathBuf> = LIBRARY_DIRS.iter().map(PathBuf::from).collect();

    for multiarch in multiarch_directories() {
        push_path(&mut directories, multiarch.clone());
    }

    directories
}

/// Debian-style `/usr/lib/<triple>` directories, discovered rather than
/// guessed: the triple differs per architecture.
fn multiarch_directories() -> &'static [PathBuf] {
    static MULTIARCH: OnceLock<Vec<PathBuf>> = OnceLock::new();

    MULTIARCH.get_or_init(|| {
        let mut directories = Vec::new();

        for root in ["/usr/lib", "/lib", "/usr/local/lib"] {
            let Ok(entries) = fs::read_dir(root) else {
                continue;
            };

            for entry in entries.flatten() {
                let name = entry.file_name();
                let name = name.to_string_lossy();

                if name.contains("-linux-gnu") && entry.path().is_dir() {
                    directories.push(entry.path());
                }
            }
        }

        directories
    })
}

fn push_unique(paths: &mut Vec<String>, path: String) {
    if !paths.contains(&path) {
        paths.push(path);
    }
}

/// Only absolute directories are kept.  PAM never searches a relative module
/// path, so neither may the verification that stands in for it.
fn push_path(paths: &mut Vec<PathBuf>, path: PathBuf) {
    if path.is_absolute() && !paths.contains(&path) {
        paths.push(path);
    }
}

/// `dlopen`, with the host's dependencies opened first.
///
/// A store build's loader cannot find the distribution's `libaudit` or
/// `libeconf`, so the object that needs them fails to load even though the
/// files are present.  Reading `DT_NEEDED` from the object makes the retry
/// deterministic; the loader's own error text is only a fallback for objects
/// whose section headers were stripped.
fn open_shared_object(path: &Path, depth: u32, global: bool) -> Result<*mut c_void, String> {
    let name = CString::new(path.as_os_str().as_encoded_bytes())
        .map_err(|_| format!("{} is not a usable library path", path.display()))?;
    let flags = libc::RTLD_NOW
        | if global {
            libc::RTLD_GLOBAL
        } else {
            libc::RTLD_LOCAL
        };

    // First, as the loader would: a store library finds its own dependencies
    // through its own runpath, and mixing a distribution dependency into it
    // would be worse than not loading it at all.
    let mut handle = unsafe { libc::dlopen(name.as_ptr(), flags) };

    if handle.is_null() {
        // A distribution library needs the distribution's dependencies, which
        // a store process's loader does not search: open them first.
        preload_dependencies(path, depth);

        handle = unsafe { libc::dlopen(name.as_ptr(), flags) };
    }

    let mut attempt = 0;
    let mut error = None;

    while handle.is_null() && attempt < 8 {
        attempt += 1;

        // `dlerror` consumes the message, so it is read once and kept: the
        // report a user sees has to say what the loader actually said.
        let message = loader_error();
        let soname = message
            .as_deref()
            .and_then(missing_soname)
            .map(str::to_owned);

        error = message.or(error);

        let Some(soname) = soname else {
            break;
        };
        let Some(dependency) = host_library(&soname) else {
            break;
        };

        if open_shared_object(&dependency, depth + 1, true).is_err() {
            break;
        }

        handle = unsafe { libc::dlopen(name.as_ptr(), flags) };
    }

    if handle.is_null() {
        return Err(match error.or_else(loader_error) {
            Some(error) => format!("{} could not be loaded: {error}", path.display()),
            None => format!("{} could not be loaded", path.display()),
        });
    }

    Ok(handle)
}

/// Opens everything `path` says it needs, so that the loader finds them
/// already in this process.
fn preload_dependencies(path: &Path, depth: u32) {
    if depth > 4 {
        return;
    }

    for soname in elf::needed(path).unwrap_or_default() {
        if soname.contains('/') || is_glibc_soname(&soname) || already_loaded(&soname) {
            continue;
        }

        if let Some(dependency) = host_library(&soname) {
            // A dependency that still fails is the loader's to report: the
            // object's own error names what is really missing.
            let _ = open_shared_object(&dependency, depth + 1, true);
        }
    }
}

/// The last `dlerror` message, without leaving it in the loader's state.
fn loader_error() -> Option<String> {
    let error = unsafe { libc::dlerror() };

    if error.is_null() {
        return None;
    }

    Some(
        unsafe { CStr::from_ptr(error) }
            .to_string_lossy()
            .into_owned(),
    )
}

/// The soname a loader error says it could not open.
///
/// The message is either `<soname>: cannot open shared object file` or, when
/// the loader names the object it was loading, `<path>: <soname>: cannot open
/// shared object file`.  A soname never contains a `/`, which is what
/// distinguishes the two.
fn missing_soname(error: &str) -> Option<&str> {
    let (head, _) = error.split_once(": cannot open shared object file")?;
    let token = head.rsplit([':', ' ']).next()?.trim();

    if token.is_empty() || token.contains('/') {
        return None;
    }

    Some(token)
}

fn already_loaded(soname: &str) -> bool {
    let Ok(name) = CString::new(soname) else {
        return false;
    };
    let handle = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_NOLOAD) };

    if handle.is_null() {
        return false;
    }

    unsafe { libc::dlclose(handle) };

    true
}

/// A distribution copy of `soname`, if this machine has one.
fn host_library(soname: &str) -> Option<PathBuf> {
    if soname.is_empty() || soname.contains('/') {
        return None;
    }

    library_directories()
        .into_iter()
        .map(|directory| directory.join(soname))
        .find(|candidate| candidate.is_file())
}

// ---------------------------------------------------------------------------
// The directories an installed PAM names
// ---------------------------------------------------------------------------

/// The absolute paths an object's own bytes name.
///
/// This is how the module directory is known exactly: Linux-PAM's
/// `install_module` is built with an absolute path, so `/usr/lib64/security/`
/// or `/nix/store/<hash>-linux-pam/lib/security/` appears in the library
/// itself.  Guessing from the library's location is only the fallback, because
/// a distribution may separate them (`/usr/lib/x86_64-linux-gnu`).
fn named_paths(library: &str) -> Vec<String> {
    /// A file larger than this is not a PAM library.
    const MAX_OBJECT: u64 = 16 * 1024 * 1024;

    let Ok(metadata) = fs::metadata(library) else {
        return Vec::new();
    };

    if !metadata.is_file() || metadata.len() > MAX_OBJECT {
        return Vec::new();
    }

    let Ok(bytes) = fs::read(library) else {
        return Vec::new();
    };

    let mut paths = Vec::new();
    let mut start = None;

    for (index, byte) in bytes.iter().enumerate() {
        if path_byte(*byte) {
            if start.is_none() {
                start = Some(index);
            }

            continue;
        }

        if let Some(from) = start.take() {
            push_run(&bytes, from, index, &mut paths);
        }
    }

    if let Some(from) = start {
        push_run(&bytes, from, bytes.len(), &mut paths);
    }

    paths
}

fn path_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'.' | b'_' | b'-' | b'+')
}

fn push_run(bytes: &[u8], from: usize, to: usize, out: &mut Vec<String>) {
    if to <= from || to - from > 512 || bytes[from] != b'/' {
        return;
    }

    let run = String::from_utf8_lossy(&bytes[from..to]);
    let trimmed = run.trim_end_matches('/');

    if trimmed.len() > 1 && !out.iter().any(|seen| seen == trimmed) {
        out.push(trimmed.to_owned());
    }
}

/// The directories a loaded `libpam` looks for modules in.
fn module_directories(library: &str) -> Vec<PathBuf> {
    let mut directories = Vec::new();

    for path in named_paths(library) {
        if path.ends_with("/security") {
            push_path(&mut directories, PathBuf::from(path));
        }
    }

    if let Some(parent) = Path::new(library).parent() {
        // Store builds keep modules beside the library; OpenPAM installs them
        // straight into the library directory.
        push_path(&mut directories, parent.join("security"));
        push_path(&mut directories, parent.to_path_buf());

        if let Some(prefix) = parent.parent() {
            for libdir in ["lib", "lib64", "libexec"] {
                push_path(&mut directories, prefix.join(libdir).join("security"));
            }
        }
    }

    for base in LIBRARY_DIRS.map(PathBuf::from) {
        push_path(&mut directories, base.join("security"));
        push_path(&mut directories, base);
    }

    for multiarch in multiarch_directories() {
        push_path(&mut directories, multiarch.join("security"));
        push_path(&mut directories, multiarch.clone());
    }

    directories
}

/// The directories a loaded `libpam` looks for service files in.
fn config_directories(library: &str) -> Vec<PathBuf> {
    let mut directories = Vec::new();

    for path in named_paths(library) {
        if let Some(index) = path.find("/pam.d") {
            push_path(
                &mut directories,
                PathBuf::from(&path[..index + "/pam.d".len()]),
            );
        }
    }

    directories.extend(CONFIG_DIRS.iter().map(PathBuf::from));

    directories
}

/// The directories a service file may live in, most authoritative first.
///
/// `/etc/pam.d` is where an administrator writes; `/usr/lib/pam.d` is the
/// vendor directory Linux-PAM 1.6 reads next (openSUSE, Fedora, Debian, Arch);
/// the rest cover BSD package prefixes and macOS.
const CONFIG_DIRS: [&str; 6] = [
    "/etc/pam.d",
    "/usr/lib/pam.d",
    "/usr/etc/pam.d",
    "/usr/local/etc/pam.d",
    "/opt/local/etc/pam.d",
    "/usr/pkg/etc/pam.d",
];

fn find_config(name: &str, directories: &[PathBuf]) -> Option<PathBuf> {
    if name.contains('/') {
        let path = PathBuf::from(name);

        return path.is_file().then_some(path);
    }

    directories
        .iter()
        .map(|directory| directory.join(name))
        .find(|candidate| candidate.is_file())
}

// ---------------------------------------------------------------------------
// Reading a PAM stack
// ---------------------------------------------------------------------------

/// One line of a PAM service file that matters to a whole stack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthLine {
    /// `<kind> <control> <module> [arguments]`.
    Module {
        name: String,
        /// True when a missing or refusing module must not fail the stack: the
        /// control is `optional`, or the module is written `-pam_...`.
        optional: bool,
    },
    /// `include <file>`, `substack <file>` or Debian's `@include <file>`.
    Include(String),
}

/// The `kind` lines of one PAM configuration file, in order.
///
/// `kind` is `auth` or `account`.  Lines for the other types, comments and
/// malformed lines are skipped: a stack is read the way PAM reads it, not
/// validated as if this were the only parser.
pub fn config_lines(kind: &str, text: &str) -> Vec<AuthLine> {
    let mut lines = Vec::new();

    for line in text.lines() {
        let tokens = tokens(line);

        if tokens.len() < 2 {
            continue;
        }

        // Debian spells a whole-file include `@include common-auth`.
        if tokens[0].starts_with('@') {
            if tokens[0] == "@include" {
                lines.push(AuthLine::Include(tokens[1].clone()));
            }

            continue;
        }

        if tokens[0] != kind || tokens.len() < 3 {
            continue;
        }

        let control = tokens[1].to_ascii_lowercase();

        if control == "include" || control == "substack" {
            lines.push(AuthLine::Include(tokens[2].clone()));

            continue;
        }

        lines.push(AuthLine::Module {
            name: tokens[2].trim_start_matches('-').to_owned(),
            optional: control == "optional" || tokens[2].starts_with('-'),
        });
    }

    lines
}

/// Splits a PAM line, keeping `[...]` controls together and dropping comments.
fn tokens(line: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut brackets = 0usize;

    for character in line.chars() {
        match character {
            '#' if brackets == 0 && current.is_empty() => break,
            '[' => {
                brackets += 1;
                current.push(character);
            }
            ']' => {
                brackets = brackets.saturating_sub(1);
                current.push(character);
            }
            character if character.is_whitespace() && brackets == 0 => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            character => current.push(character),
        }
    }

    if !current.is_empty() {
        tokens.push(current);
    }

    tokens
}

/// The lines of `kind` in a service file, with every `include` followed.
fn stack_lines(file: &Path, kind: &str, directories: &[PathBuf]) -> Result<Vec<AuthLine>, String> {
    let mut out = Vec::new();
    let mut seen = Vec::new();

    flatten(file, kind, directories, 0, &mut seen, &mut out)?;

    Ok(out)
}

fn flatten(
    file: &Path,
    kind: &str,
    directories: &[PathBuf],
    depth: u32,
    seen: &mut Vec<PathBuf>,
    out: &mut Vec<AuthLine>,
) -> Result<(), String> {
    if depth > 16 {
        return Err(format!("{} includes more than 16 files", file.display()));
    }

    let identity = fs::canonicalize(file).unwrap_or_else(|_| file.to_path_buf());

    if seen.contains(&identity) {
        return Ok(());
    }

    seen.push(identity);

    let text = fs::read_to_string(file)
        .map_err(|error| format!("{} could not be read: {error}", file.display()))?;

    for line in config_lines(kind, &text) {
        match line {
            AuthLine::Module { .. } => out.push(line),
            AuthLine::Include(name) => {
                let Some(included) = find_config(&name, directories) else {
                    return Err(format!(
                        "{} includes {name}, which is not installed",
                        file.display()
                    ));
                };

                flatten(&included, kind, directories, depth + 1, seen, out)?;
            }
        }
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// The preflight
// ---------------------------------------------------------------------------

/// What can check this session's password, decided once.
///
/// The lock screen calls this before it builds a surface, and `authenticate`
/// answers through exactly what it decided: a machine whose stack cannot check
/// a password never reaches the attempt that would fail.
pub fn capability() -> &'static Capability {
    &probe().capability
}

/// What the preflight tried, for `--check` and the log.
pub fn notes() -> &'static [String] {
    &probe().notes
}

/// The library loka actually verified, for `--check`.
pub fn pam_path() -> Option<&'static str> {
    probe().pam.as_ref().map(|pam| pam.path.as_str())
}

/// The stack the preflight verified.
pub fn planned_stack() -> &'static Stack {
    &probe().stack
}

/// The names of the libraries and helpers a lock will try, for `--check`.
struct Probing {
    capability: Capability,
    pam: Option<Pam>,
    stack: Stack,
    notes: Vec<String>,
}

static PROBE: OnceLock<Probing> = OnceLock::new();

fn probe() -> &'static Probing {
    PROBE.get_or_init(run_probe)
}

fn run_probe() -> Probing {
    let stack = stack_plan();
    let mut notes = Vec::new();

    let Some(user) = session_user().and_then(|user| CString::new(user).ok()) else {
        return Probing {
            capability: Capability::NoPassword {
                reason: "the session user could not be determined".to_owned(),
            },
            pam: None,
            stack,
            notes,
        };
    };

    let mut verified: Option<(Pam, PathBuf)> = None;
    // The first candidate's failure is the one worth reporting: the list is
    // ordered by preference, so it is the library this machine would have used.
    let mut reason: Option<String> = None;

    for candidate in candidates() {
        let pam = match Pam::open(&candidate) {
            Ok(pam) => pam,
            Err(error) => {
                reason.get_or_insert_with(|| error.clone());
                notes.push(error);

                continue;
            }
        };

        match verify_stack(&pam, &stack, &user) {
            Ok((modules, module_notes)) => {
                notes.extend(module_notes);
                verified = Some((pam, modules));

                break;
            }
            Err(error) => {
                reason.get_or_insert_with(|| error.clone());
                notes.push(error);
            }
        }
    }

    let strict = strict_mode();

    match verified {
        Some((pam, modules)) => {
            log(&format!(
                "authentication library: {} (modules in {})",
                pam.path,
                modules.display()
            ));

            Probing {
                capability: Capability::Pam {
                    service: service_name(&stack).to_owned(),
                    library: pam.path.clone(),
                    modules,
                },
                pam: Some(pam),
                stack,
                notes,
            }
        }
        None => {
            let reason = reason.unwrap_or_else(|| "no PAM library could be loaded".to_owned());
            let capability = match installed_helper() {
                Some(helper) if fallback_allowed(strict, true) => {
                    log(&format!(
                        "no PAM stack on this machine can check a password; \
                         the host's {helper} will answer"
                    ));

                    Capability::Helper {
                        helper: helper.to_owned(),
                    }
                }
                Some(_) => Capability::NoPassword {
                    reason: format!("{reason}; strict lock mode refuses the unix_chkpwd fallback"),
                },
                None => Capability::NoPassword {
                    reason: format!("{reason}; no trustworthy unix_chkpwd is installed"),
                },
            };

            Probing {
                capability,
                pam: None,
                stack,
                notes,
            }
        }
    }
}

/// Why this machine cannot check a password, or `None` when it can, or when a
/// passwordless lock is what it should do instead.
///
/// Only a fail-closed configuration refuses to lock: everything else locks,
/// because a session its owner cannot get back into is worse than a screen
/// that unlocks without a password.
pub fn blocker() -> Option<String> {
    match capability() {
        Capability::NoPassword { reason } if refuse_without_auth() => Some(format!(
            "{reason}; LOKA_LOCK_FAIL_CLOSED refuses a lock with no password to check"
        )),
        _ => None,
    }
}

/// TRUE when `LOKA_LOCK_STRICT` or `LOKA_LOCK_FAIL_CLOSED` asks for a
/// fail-closed lock screen: PAM or nothing, never the host's helper and never a
/// passwordless screen.
pub fn refuse_without_auth() -> bool {
    strict_mode() || fail_closed_mode()
}

/// TRUE when `LOKA_LOCK_STRICT` asks for a fail-closed lock screen: PAM or
/// nothing, never the host's helper.
pub fn strict_mode() -> bool {
    strict_from_value(std::env::var("LOKA_LOCK_STRICT").ok().as_deref())
}

/// TRUE when `LOKA_LOCK_FAIL_CLOSED` refuses the passwordless lock screen that
/// a machine with no usable password check would otherwise present.
pub fn fail_closed_mode() -> bool {
    strict_from_value(std::env::var("LOKA_LOCK_FAIL_CLOSED").ok().as_deref())
}

/// The documented spellings of the lock's boolean switches.
pub fn strict_from_value(value: Option<&str>) -> bool {
    match value.map(str::trim) {
        Some(value) if !value.is_empty() => {
            value == "1"
                || value.eq_ignore_ascii_case("true")
                || value.eq_ignore_ascii_case("yes")
                || value.eq_ignore_ascii_case("on")
        }
        _ => false,
    }
}

/// What can check the session password on this machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasswordPath {
    /// A PAM stack this process can start.
    Pam,
    /// The host's setuid helper, with no usable PAM stack in the way.
    Helper,
    /// Nothing: no password can be checked.
    None,
}

/// The helper's rule in one place: a trustworthy helper must be installed and
/// strict mode must be off.
///
/// It is only consulted when no PAM stack on this machine could check a
/// password.  A stack that runs owns the answer and its refusal is final, so
/// `pam_faillock` and a locked account are never talked around.
pub fn fallback_allowed(strict: bool, helper_available: bool) -> bool {
    !strict && helper_available
}

/// The preflight's rule in one place, so it can be read and tested without a
/// PAM library or a display.
pub fn password_path(pam_ready: bool, helper_available: bool, strict: bool) -> PasswordPath {
    if pam_ready {
        PasswordPath::Pam
    } else if fallback_allowed(strict, helper_available) {
        PasswordPath::Helper
    } else {
        PasswordPath::None
    }
}

fn service_name(stack: &Stack) -> &'static str {
    match stack {
        Stack::Admin(service) => service,
        Stack::Private(_) => "loka-lock",
        Stack::LocalFallback => "other",
    }
}

fn stack_file(stack: &Stack) -> Option<PathBuf> {
    match stack {
        Stack::Admin(service) => find_config(service, &CONFIG_DIRS.map(PathBuf::from)),
        Stack::Private(directory) => Some(directory.join("loka-lock")),
        Stack::LocalFallback => None,
    }
}

/// Confirms that `pam` can run `stack` and that the stack can really check a
/// password on this machine.
///
/// The directory the modules resolved in is returned, together with notes that
/// explain what was skipped: an `optional` module that is not installed cannot
/// break a stack, so it is not a reason to refuse one.
fn verify_stack(pam: &Pam, stack: &Stack, user: &CStr) -> Result<(PathBuf, Vec<String>), String> {
    let service = service_name(stack);
    let Some(file) = stack_file(stack) else {
        return Err("there is no PAM service file to read".to_owned());
    };

    if !stack_starts(pam, stack, user) {
        return Err(format!(
            "the loaded libpam could not start the {service} service"
        ));
    }

    let auth = stack_lines(&file, "auth", &pam.config_dirs)?;
    let account = stack_lines(&file, "account", &pam.config_dirs)?;
    let mut notes = Vec::new();
    let mut required = 0usize;
    let mut directory: Option<PathBuf> = None;

    for line in auth.iter().chain(account.iter()) {
        let AuthLine::Module { name, optional } = line else {
            continue;
        };

        let Some(path) = module_path(name, &pam.module_dirs) else {
            if *optional {
                notes.push(format!("{name} is optional and not installed; skipped"));

                continue;
            }

            return Err(format!(
                "{name}, which the {service} stack requires, is not installed for {}",
                pam.path
            ));
        };

        // A verifier is checked whether or not its answer can block the stack:
        // an `optional` one that is installed is the module a password would
        // reach, and its helper has to work.
        if is_unix_verifier(name)
            && let Some(problem) = unix_verifier_problem(&path)
        {
            return Err(problem);
        }

        if *optional {
            continue;
        }

        required += 1;

        if directory.is_none() {
            directory = path.parent().map(Path::to_path_buf);
        }
    }

    if required == 0 {
        return Err(format!(
            "the {service} stack names no module that has to check a password"
        ));
    }

    Ok((
        directory.unwrap_or_else(|| PathBuf::from("/lib/security")),
        notes,
    ))
}

fn module_path(name: &str, directories: &[PathBuf]) -> Option<PathBuf> {
    if name.contains('/') {
        let path = PathBuf::from(name);

        return path.is_file().then_some(path);
    }

    directories
        .iter()
        .map(|directory| directory.join(name))
        .find(|candidate| candidate.is_file())
}

/// TRUE for the modules that compare a password against the shadow database.
fn is_unix_verifier(name: &str) -> bool {
    let base = Path::new(name)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();

    base.starts_with("pam_unix")
}

/// Why a `pam_unix` module cannot check a password here, or `None` when it can.
///
/// `pam_unix` reads `/etc/shadow` itself when the process may, and otherwise
/// execs `unix_chkpwd` — through the absolute path its own build baked in.  The
/// helper path is read from the module's bytes for that reason: a store build
/// names a store path that is not setuid, and a NixOS build names
/// `/run/wrappers/bin/unix_chkpwd`, which only exists there.
fn unix_verifier_problem(module: &Path) -> Option<String> {
    if unsafe { libc::geteuid() } == 0 || fs::File::open("/etc/shadow").is_ok() {
        // The module can read the shadow entry in this process.
        return None;
    }

    if helper_trustworthy(module) {
        // BSD and macOS install `pam_unix` itself setuid.
        return None;
    }

    match named_helper(module) {
        Some(helper) if helper_trustworthy(&helper) => None,
        Some(helper) => Some(format!(
            "{} checks passwords with {}, which is not a setuid root helper",
            module.display(),
            helper.display()
        )),
        None => match installed_helper() {
            Some(_) => None,
            None => Some(format!(
                "{} needs unix_chkpwd, and this machine has no trustworthy one",
                module.display()
            )),
        },
    }
}

/// The `unix_chkpwd` a module execs, as its own bytes name it.
fn named_helper(module: &Path) -> Option<PathBuf> {
    /// A module larger than this is not one loka will scan.
    const MAX_MODULE: u64 = 8 * 1024 * 1024;
    const NEEDLE: &[u8] = b"unix_chkpwd";

    let metadata = fs::metadata(module).ok()?;

    if !metadata.is_file() || metadata.len() > MAX_MODULE {
        return None;
    }

    let bytes = fs::read(module).ok()?;
    let mut from = 0;

    while let Some(offset) = find(&bytes[from..], NEEDLE) {
        let at = from + offset;
        let mut start = at;

        while start > 0 && path_byte(bytes[start - 1]) {
            start -= 1;
        }

        if start < at && bytes[start] == b'/' {
            let text = String::from_utf8_lossy(&bytes[start..at + NEEDLE.len()]);
            let path = PathBuf::from(text.as_ref());

            if path.is_absolute() {
                return Some(path);
            }
        }

        from = at + NEEDLE.len();
    }

    None
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }

    haystack
        .windows(needle.len())
        .position(|slice| slice == needle)
}

// ---------------------------------------------------------------------------
// The conversation
// ---------------------------------------------------------------------------

struct Conversation {
    password: *const c_char,
    username: *const c_char,
}

fn free_answers(answers: *mut PamResponse, count: c_int) {
    if answers.is_null() {
        return;
    }

    // SAFETY: PAM allocated `count` consecutive `PamResponse` values for this
    // conversation.  A negative count is treated as empty, and the allocation
    // is still released below.
    let responses = unsafe { std::slice::from_raw_parts_mut(answers, count.max(0) as usize) };

    for response in responses {
        if !response.resp.is_null() {
            // SAFETY: PAM's response is a NUL-terminated allocation; its
            // length is valid for the volatile wipe before `free`.
            unsafe {
                wipe_bytes(std::slice::from_raw_parts_mut(
                    response.resp as *mut u8,
                    libc::strlen(response.resp),
                ));
                libc::free(response.resp as *mut c_void);
            }

            response.resp = std::ptr::null_mut();
        }
    }

    // SAFETY: `answers` came from `calloc` and has not been freed.
    unsafe { libc::free(answers as *mut c_void) };
}

unsafe extern "C" fn conversation(
    count: c_int,
    messages: *const *const PamMessage,
    responses: *mut *mut PamResponse,
    data: *mut c_void,
) -> c_int {
    if count <= 0 || count > 16 || messages.is_null() || responses.is_null() || data.is_null() {
        return PAM_CONV_ERR;
    }

    // SAFETY: the caller checked that `data`, `messages` and `responses` are
    // non-null and that `count` is between 1 and 16, so both arrays are valid
    // for that many entries.  The conversation state outlives the PAM call.
    let state = unsafe { &mut *(data as *mut Conversation) };
    let messages = unsafe { std::slice::from_raw_parts(messages, count as usize) };
    // SAFETY: `calloc` returns either null (handled below) or `count` zeroed
    // `PamResponse` values, which is exactly the slice created here.
    let answers = unsafe { libc::calloc(count as usize, std::mem::size_of::<PamResponse>()) }
        as *mut PamResponse;

    if answers.is_null() {
        return PAM_CONV_ERR;
    }

    // SAFETY: the allocation above is this many entries and is not aliased
    // while the callback fills it.
    let answers = unsafe { std::slice::from_raw_parts_mut(answers, count as usize) };

    for (message, answer) in messages.iter().zip(answers.iter_mut()) {
        let message = *message;

        if message.is_null() {
            free_answers(answers.as_mut_ptr(), count);
            return PAM_CONV_ERR;
        }

        match unsafe { (*message).msg_style } {
            // Every password prompt gets the one password the owner typed.  A
            // stack that asks twice (a second factor that reuses the password,
            // a retry after a module's own internal failure) is answering the
            // same question, and refusing it would fail an attempt that should
            // have succeeded.
            PAM_PROMPT_ECHO_OFF => {
                answer.resp = unsafe { libc::strdup(state.password) };

                if answer.resp.is_null() {
                    free_answers(answers.as_mut_ptr(), count);
                    return PAM_CONV_ERR;
                }
            }
            PAM_PROMPT_ECHO_ON => {
                answer.resp = unsafe { libc::strdup(state.username) };

                if answer.resp.is_null() {
                    free_answers(answers.as_mut_ptr(), count);
                    return PAM_CONV_ERR;
                }
            }
            PAM_ERROR_MSG | PAM_TEXT_INFO => {}
            _ => {
                free_answers(answers.as_mut_ptr(), count);
                return PAM_CONV_ERR;
            }
        }
    }

    unsafe { *responses = answers.as_mut_ptr() };

    PAM_SUCCESS
}

// ---------------------------------------------------------------------------
// The services
// ---------------------------------------------------------------------------

const SERVICE_FILE: &str = "auth required pam_unix.so\naccount required pam_unix.so\n";

/// The service names a lock screen may borrow, most specific first.
///
/// `loka-lock` is the reviewed stack a site installs; `login` is what every
/// distribution ships for a session; `system-auth` and `password-auth` are the
/// RHEL spelling, and `common-auth` the Debian/Arch one, for a machine whose
/// greeter policy lives in that fragment.
const SERVICES: [&str; 5] = [
    "loka-lock",
    "login",
    "system-auth",
    "password-auth",
    "common-auth",
];

fn service_exists(name: &str) -> bool {
    find_config(name, &CONFIG_DIRS.map(PathBuf::from)).is_some()
}

/// Writes a minimal per-user PAM service to `<runtime_dir>/loka/pam.d` and
/// returns that directory.
///
/// The service is only a fallback for a machine with no session stack to
/// borrow -- a host with the `common-*` fragments and no `login`, say.  PAM's
/// compiled-in `other` stack would deny every password.  `pam_unix` covers
/// local accounts through the host's `unix_chkpwd`.
///
/// `runtime_dir` must be absolute (`$XDG_RUNTIME_DIR`, normally).  A relative
/// or missing path returns `None` instead of falling back to `/tmp`: a PAM
/// service another user could write is worse than a locked screen.  A symlink
/// anywhere in the path is refused too, and the directories are created and
/// confirmed to be this user's, mode `0700`.
pub fn confdir(runtime_dir: &Path) -> Option<PathBuf> {
    if !runtime_dir.is_absolute() {
        return None;
    }

    let root = runtime_dir.join("loka");
    let directory = root.join("pam.d");

    for path in [&root, &directory] {
        if !private_directory(path) {
            return None;
        }
    }

    let file = directory.join("loka-lock");
    let mut handle = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&file)
        .ok()?;

    // PAM refuses a service file others can write, and so does this: the file
    // is checked as opened, not as named.
    let metadata = handle.metadata().ok()?;

    if !metadata.is_file()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o077 != 0
    {
        return None;
    }

    handle
        .set_permissions(fs::Permissions::from_mode(0o600))
        .ok()?;
    handle.write_all(SERVICE_FILE.as_bytes()).ok()?;

    Some(directory)
}

/// Creates `path` if it is missing, then confirms it is a directory this user
/// owns that nobody else can write, reached without following a symlink.
fn private_directory(path: &Path) -> bool {
    if fs::symlink_metadata(path).is_err() && fs::create_dir(path).is_err() {
        return false;
    }

    let Ok(metadata) = fs::symlink_metadata(path) else {
        return false;
    };

    // `symlink_metadata` does not follow: a symlink in the way is not a
    // directory here, which is the whole point of asking it.
    if !metadata.is_dir() || metadata.uid() != unsafe { libc::geteuid() } {
        return false;
    }

    if metadata.mode() & 0o077 != 0 {
        // The directory may predate this call, so its mode is set rather than
        // assumed.
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));

        let Ok(metadata) = fs::symlink_metadata(path) else {
            return false;
        };

        if metadata.mode() & 0o077 != 0 {
            return false;
        }
    }

    true
}

fn runtime_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
}

/// Which stack would answer, without authenticating.
pub fn stack_plan() -> Stack {
    for service in SERVICES {
        if service_exists(service) {
            return Stack::Admin(service);
        }
    }

    if let Some(directory) = runtime_dir().and_then(|path| confdir(&path)) {
        Stack::Private(directory)
    } else {
        Stack::LocalFallback
    }
}

/// Whether PAM can start the stack `stack` names.  This is a read of the
/// configuration, not an authentication: no module is asked for a password.
fn stack_starts(pam: &Pam, stack: &Stack, user: &CStr) -> bool {
    let conversation = PamConv {
        conv: Some(refuse_conversation),
        appdata_ptr: std::ptr::null_mut(),
    };
    let mut handle: *mut c_void = std::ptr::null_mut();

    let status = match stack {
        Stack::Admin(service) => {
            let Ok(service) = CString::new(*service) else {
                return false;
            };

            unsafe { (pam.start)(service.as_ptr(), user.as_ptr(), &conversation, &mut handle) }
        }
        Stack::Private(directory) => {
            let Some(start_confdir) = pam.start_confdir else {
                return false;
            };
            let Ok(directory) = CString::new(directory.as_os_str().as_encoded_bytes()) else {
                return false;
            };

            unsafe {
                start_confdir(
                    c"loka-lock".as_ptr(),
                    user.as_ptr(),
                    &conversation,
                    directory.as_ptr(),
                    &mut handle,
                )
            }
        }
        Stack::LocalFallback => return false,
    };

    if !handle.is_null() {
        unsafe { (pam.end)(handle, status) };
    }

    status == PAM_SUCCESS
}

/// A conversation the preflight never expects to be called: `pam_start` reads
/// the stack, it does not hold a password conversation.
unsafe extern "C" fn refuse_conversation(
    _count: c_int,
    _messages: *const *const PamMessage,
    _responses: *mut *mut PamResponse,
    _data: *mut c_void,
) -> c_int {
    PAM_CONV_ERR
}

// ---------------------------------------------------------------------------
// Authentication
// ---------------------------------------------------------------------------

/// Verifies the password for the session user, through exactly the path
/// [`capability`] verified.  `password` is wiped before the function returns,
/// whatever the outcome.
pub fn authenticate(password: &mut [u8]) -> AuthOutcome {
    let probe = probe();

    match &probe.capability {
        Capability::Pam { .. } => match probe.pam.as_ref() {
            Some(pam) => pam_authenticate(pam, &probe.stack, password),
            None => AuthOutcome::Unavailable,
        },
        Capability::Helper { .. } => local_verify(password),
        // A passwordless screen never asks; an attempt that arrives anyway is
        // not something this machine can answer.
        Capability::NoPassword { .. } => AuthOutcome::Unavailable,
    }
}

fn pam_authenticate(pam: &Pam, stack: &Stack, password: &mut [u8]) -> AuthOutcome {
    let Ok(secret) = CString::new(&password[..]) else {
        log("the password contains a NUL byte; refusing to send it to PAM");

        return AuthOutcome::Unavailable;
    };

    let Some(Ok(user)) = session_user().map(CString::new) else {
        return AuthOutcome::Unavailable;
    };

    let mut conversation_state = Conversation {
        password: secret.as_ptr(),
        username: user.as_ptr(),
    };
    let conversation = PamConv {
        conv: Some(conversation),
        appdata_ptr: &mut conversation_state as *mut Conversation as *mut c_void,
    };

    let mut handle: *mut c_void = std::ptr::null_mut();

    let status = match stack {
        Stack::Admin(service) => {
            log(&format!("authenticating with PAM service {service}"));

            match CString::new(*service) {
                Ok(name) => unsafe {
                    (pam.start)(name.as_ptr(), user.as_ptr(), &conversation, &mut handle)
                },
                Err(_) => PAM_CONV_ERR,
            }
        }
        Stack::Private(directory) => {
            let Some(start_confdir) = pam.start_confdir else {
                log("this libpam predates pam_start_confdir");

                wipe_cstring(&secret);

                return AuthOutcome::Unavailable;
            };
            let Ok(directory) = CString::new(directory.as_os_str().as_encoded_bytes()) else {
                wipe_cstring(&secret);

                return AuthOutcome::Unavailable;
            };

            log(&format!(
                "authenticating with the per-user PAM stack {}",
                directory.to_string_lossy()
            ));

            unsafe {
                start_confdir(
                    c"loka-lock".as_ptr(),
                    user.as_ptr(),
                    &conversation,
                    directory.as_ptr(),
                    &mut handle,
                )
            }
        }
        Stack::LocalFallback => {
            wipe_cstring(&secret);

            return AuthOutcome::Unavailable;
        }
    };

    if status != PAM_SUCCESS {
        log(&format!("PAM could not start (status {status})"));

        if !handle.is_null() {
            unsafe { (pam.end)(handle, status) };
        }

        wipe_cstring(&secret);

        return AuthOutcome::Unavailable;
    }

    let mut status = unsafe { (pam.authenticate)(handle, PAM_SILENT | PAM_DISALLOW_NULL_AUTHTOK) };

    // The password was the right one; an expired password is a password
    // manager's problem, not a reason to keep an already-running session
    // covered.  The clock is what asks for a new one.
    if status == PAM_NEW_AUTHTOK_REQD {
        log("the password is correct but expired; unlocking");
    } else if status == PAM_SUCCESS {
        status = unsafe { (pam.acct_mgmt)(handle, PAM_SILENT) };

        if status == PAM_NEW_AUTHTOK_REQD {
            log("the account's password has expired; unlocking");
        }
    }

    if status != PAM_SUCCESS && status != PAM_NEW_AUTHTOK_REQD {
        let message = unsafe {
            let text = (pam.strerror)(handle, status);

            if text.is_null() {
                "unknown PAM status".to_owned()
            } else {
                CStr::from_ptr(text).to_string_lossy().into_owned()
            }
        };

        log(&format!(
            "PAM refused authentication (status {status}): {message}"
        ));
    }

    unsafe { (pam.end)(handle, status) };
    wipe_cstring(&secret);

    match status {
        // The password was right.  An expired one is the clock's business, not
        // a reason to keep an already-running session covered.
        PAM_SUCCESS | PAM_NEW_AUTHTOK_REQD => AuthOutcome::Ok,
        // A definitive refusal: the stack checked and said no.
        PAM_PERM_DENIED | PAM_AUTH_ERR | PAM_USER_UNKNOWN | PAM_MAXTRIES | PAM_ACCT_EXPIRED => {
            AuthOutcome::Denied
        }
        // The status this module exists for: the stack ran but could not reach
        // the credential store, so no password could have been checked.  The
        // lock screen treats that as a broken machine, not a wrong password.
        PAM_AUTHINFO_UNAVAIL => {
            log("PAM could not reach the credential store");

            AuthOutcome::Unavailable
        }
        _ => AuthOutcome::Unavailable,
    }
}

// ---------------------------------------------------------------------------
// The host's setuid helper
// ---------------------------------------------------------------------------

/// Everywhere a distribution has installed `unix_chkpwd`.
///
/// `/run/wrappers/bin` is NixOS's setuid wrapper directory, and the `security`
/// entries cover a PAM build that keeps its helper beside its modules.
const LOCAL_HELPERS: [&str; 10] = [
    "/usr/sbin/unix_chkpwd",
    "/sbin/unix_chkpwd",
    "/usr/libexec/unix_chkpwd",
    "/usr/lib/security/unix_chkpwd",
    "/usr/lib64/security/unix_chkpwd",
    "/usr/local/sbin/unix_chkpwd",
    "/usr/local/libexec/unix_chkpwd",
    "/run/wrappers/bin/unix_chkpwd",
    "/usr/pkg/libexec/unix_chkpwd",
    "/opt/local/libexec/unix_chkpwd",
];

/// The host's setuid password helper, if this machine has a trustworthy one.
///
/// Only a regular file owned by root that granted itself a setuid or setgid bit
/// and that no group or other user can write is accepted: a helper another user
/// could replace would be a password thief, not an authenticator.
pub fn local_helper() -> Option<String> {
    LOCAL_HELPERS
        .iter()
        .map(Path::new)
        .find(|path| helper_trustworthy(path))
        .map(|path| path.to_string_lossy().into_owned())
}

fn installed_helper() -> Option<&'static str> {
    LOCAL_HELPERS
        .iter()
        .copied()
        .find(|path| helper_trustworthy(Path::new(path)))
}

fn helper_trustworthy(path: &Path) -> bool {
    if !path.is_absolute() {
        return false;
    }

    let Ok(metadata) = fs::metadata(path) else {
        return false;
    };

    if !metadata.is_file() || metadata.uid() != 0 {
        return false;
    }

    let mode = metadata.mode();

    // Setuid root is what every Linux distribution installs.  Setgid is enough
    // where the helper is group `shadow` and reads the file that way, and a
    // setuid `pam_unix` (BSD, macOS) is the same privilege by another route.
    mode & 0o6000 != 0 && mode & 0o022 == 0
}

fn local_verify(password: &[u8]) -> AuthOutcome {
    let Some(helper) = installed_helper() else {
        log("this machine has no trustworthy unix_chkpwd; the screen stays locked");

        return AuthOutcome::Unavailable;
    };

    let Some(Ok(user)) = session_user().map(CString::new) else {
        return AuthOutcome::Unavailable;
    };

    let mut child = match Command::new(helper)
        .arg(user.to_string_lossy().as_ref())
        .arg("nonull")
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(error) => {
            log(&format!("could not run {helper}: {error}"));

            return AuthOutcome::Unavailable;
        }
    };

    let delivered = match child.stdin.take() {
        Some(mut stdin) => {
            let written = stdin
                .write_all(password)
                .and_then(|()| stdin.write_all(b"\n"))
                .is_ok();

            // Closing the pipe is what ends the helper's read loop.
            drop(stdin);
            written
        }
        None => false,
    };

    let status = match child.wait() {
        Ok(status) => status,
        Err(error) => {
            log(&format!("{helper} could not be reaped: {error}"));

            return AuthOutcome::Unavailable;
        }
    };

    if !delivered {
        return AuthOutcome::Unavailable;
    }

    match status.code() {
        Some(PAM_SUCCESS) => {
            log("password accepted by the host's unix_chkpwd");

            AuthOutcome::Ok
        }
        Some(PAM_AUTH_ERR | PAM_USER_UNKNOWN | PAM_MAXTRIES | PAM_NEW_AUTHTOK_REQD) => {
            log("the host's unix_chkpwd refused the password");

            AuthOutcome::Denied
        }
        code => {
            log(&format!(
                "the host's unix_chkpwd could not answer (status {})",
                code.map_or_else(|| "signal".to_owned(), |value| value.to_string())
            ));

            AuthOutcome::Unavailable
        }
    }
}

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

/// Ends a password's lifetime in memory.  Volatile so the compiler cannot
/// decide the writes are dead.
pub fn wipe(bytes: &mut [u8]) {
    wipe_bytes(bytes);
}

fn wipe_bytes(bytes: &mut [u8]) {
    for byte in bytes.iter_mut() {
        unsafe { std::ptr::write_volatile(byte, 0) };
    }
}

fn wipe_cstring(value: &CString) {
    unsafe {
        libc::explicit_bzero(value.as_ptr() as *mut c_void, value.as_bytes().len());
    }
}

/// The user the shell belongs to -- never a name typed at the lock screen.
pub fn session_user() -> Option<String> {
    unsafe {
        let entry = libc::getpwuid(libc::geteuid());

        if entry.is_null() || (*entry).pw_name.is_null() {
            return None;
        }

        Some(
            CStr::from_ptr((*entry).pw_name)
                .to_string_lossy()
                .into_owned(),
        )
    }
}

fn log(message: &str) {
    eprintln!("loka-lock: {message}");
}

#[cfg(test)]
mod tests {
    use super::{
        AuthLine, CONFIG_DIRS, PAM_AUTHINFO_UNAVAIL, PasswordPath, PathBuf, config_lines,
        missing_soname, named_helper, password_path,
    };

    #[test]
    fn the_status_that_started_the_helper_fallback_is_still_the_one_documented() {
        assert_eq!(PAM_AUTHINFO_UNAVAIL, 9);
    }

    #[test]
    fn the_preflight_is_pam_then_the_helper_then_nothing() {
        assert_eq!(password_path(true, false, false), PasswordPath::Pam);
        assert_eq!(password_path(true, true, true), PasswordPath::Pam);
        assert_eq!(password_path(false, true, false), PasswordPath::Helper);
        assert_eq!(password_path(false, true, true), PasswordPath::None);
        assert_eq!(password_path(false, false, false), PasswordPath::None);
    }

    #[test]
    fn an_auth_line_is_read_the_way_pam_reads_it() {
        let text = "\
# a comment
auth      required   pam_env.so
auth      optional   pam_gnome_keyring.so only_if=gdm,gdm-password
auth      required   -pam_echo.so nonsense
auth      [success=1 default=ignore]  pam_succeed_if.so  user ingroup nopasswdlogin
auth      substack   common-auth
@include  common-auth
account   required   pam_unix.so
session   required   pam_unix.so
";
        let lines = config_lines("auth", text);

        assert_eq!(
            lines,
            vec![
                AuthLine::Module {
                    name: "pam_env.so".to_owned(),
                    optional: false
                },
                AuthLine::Module {
                    name: "pam_gnome_keyring.so".to_owned(),
                    optional: true
                },
                // A `-` module tolerates its own absence.
                AuthLine::Module {
                    name: "pam_echo.so".to_owned(),
                    optional: true
                },
                // Bracket controls are not `optional`: their default action is
                // what decides, and guessing it wrong would skip a verifier.
                AuthLine::Module {
                    name: "pam_succeed_if.so".to_owned(),
                    optional: false
                },
                AuthLine::Include("common-auth".to_owned()),
                AuthLine::Include("common-auth".to_owned()),
            ]
        );
    }

    #[test]
    fn a_malformed_line_is_skipped_rather_than_guessed() {
        for text in ["auth", "auth required", "garbage line here", "", "   "] {
            assert!(
                config_lines("auth", text).is_empty(),
                "{text:?} names no module"
            );
        }
    }

    #[test]
    fn the_loader_error_is_understood_with_and_without_a_prefix() {
        assert_eq!(
            missing_soname("libaudit.so.1: cannot open shared object file: No such file"),
            Some("libaudit.so.1")
        );
        assert_eq!(
            missing_soname(
                "/usr/lib64/libpam.so.0: libaudit.so.1: cannot open shared object file: No such file"
            ),
            Some("libaudit.so.1")
        );
        // A path is not a soname: the retry loop must not try to open it from
        // a distribution directory.
        assert_eq!(
            missing_soname("/usr/lib64/libpam.so.0: cannot open shared object file: No such file"),
            None
        );
        assert_eq!(missing_soname("file too short"), None);
    }

    #[test]
    fn the_config_directories_start_where_an_administrator_writes() {
        assert_eq!(CONFIG_DIRS[0], "/etc/pam.d");
        // The vendor directory Linux-PAM 1.6 reads next on openSUSE, Fedora,
        // Debian and Arch.
        assert_eq!(CONFIG_DIRS[1], "/usr/lib/pam.d");
    }

    #[test]
    fn a_module_that_names_no_helper_names_nothing() {
        // A file with no `unix_chkpwd` in it: the caller then falls back to the
        // paths a distribution installs.
        let directory = tempfile::tempdir().expect("a temporary directory");
        let module = directory.path().join("pam_permit.so");

        std::fs::write(&module, b"not a module, and no helper path").expect("the file");

        assert_eq!(named_helper(&module), None);
    }

    #[test]
    fn a_module_names_the_helper_its_build_baked_in() {
        // The case that broke a store-built loka: the module names a helper
        // path from another system, and that path is what has to be checked.
        let directory = tempfile::tempdir().expect("a temporary directory");
        let module = directory.path().join("pam_unix.so");

        std::fs::write(
            &module,
            b"\0\0/run/wrappers/bin/unix_chkpwd\0unix_chkpwd abnormal exit: %d\0",
        )
        .expect("the file");

        assert_eq!(
            named_helper(&module),
            Some(PathBuf::from("/run/wrappers/bin/unix_chkpwd"))
        );
    }
}
