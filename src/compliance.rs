// loka -- a Wayland lock screen and session authenticator written in Rust,
// GTK4 and GNU Guile Scheme
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! The compliance gate: what loka demands of a machine before it covers a
//! session.
//!
//! A lock screen is only worth taking when it can be enforced, opened and
//! trusted.  A screen whose password nothing can check, or whose windows the
//! compositor does not own, is not a weaker lock -- it is a session its owner
//! may not get back, or a picture of a lock that anyone can dismiss.  This
//! module is the list of conditions loka insists on, the check that reads them
//! from the running machine, and the one decision that follows:
//!
//! * every required control passes: a lock may be taken;
//! * any required control fails: **no lock is taken**.  The session is left
//!   exactly as it was, the failing controls are logged, and `--lock` exits
//!   successfully.  Locking out the owner is never the answer to a machine that
//!   cannot do the job.
//!
//! The catalog is deliberately small and every entry is provable.  A control is
//! either a *fact* about this machine (a compositor protocol, the permissions of
//! a PAM service, a private runtime directory) or an *invariant* of the program
//! (the retry policy, the wipe of the secret, the release of a lock that never
//! presented).  Facts are evaluated from [`Facts`], a plain struct with no
//! syscalls in [`evaluate`], so the matrix can be tested without a display, a
//! PAM library or a password.  Invariants are re-run as self-checks, so the
//! report records what the binary in front of the owner actually does, not what
//! its source said once.
//!
//! `LOKA_LOCK_COMPLIANCE=compat` marks one control advisory: the layer-shell
//! overlay a compositor without `ext-session-lock-v1` can present is accepted
//! with a warning.  Everything else stays required in both profiles, and an
//! unrecognised value is the stricter profile.
//!
//! The catalog, the profiles, the remediation for each failure and the test
//! matrix that proves every control are in `docs/compliance.org`; a test fails
//! when this file and that document disagree.

use std::ffi::CString;
use std::fmt::Write as _;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::auth::{self, Capability, Stack};
use crate::locker::{self, EXIT_NO_SURFACE, PRESENT_DEADLINE, Recovery};
use crate::policy;

/// The variable that selects a compliance profile.
pub const PROFILE_VAR: &str = "LOKA_LOCK_COMPLIANCE";

/// How strictly the compositor-enforcement control is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Profile {
    /// `ext-session-lock-v1` or no lock.  The default.
    #[default]
    Standard,
    /// The layer-shell overlay is accepted, with a warning.
    Compat,
}

impl Profile {
    /// The name printed by `--check` and `--compliance`.
    pub fn name(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Compat => "compat",
        }
    }

    /// Reads the documented spellings.  Anything else is [`Profile::Standard`]:
    /// a typo must never loosen the gate.
    pub fn from_value(value: Option<&str>) -> Self {
        match value.map(str::trim) {
            Some(value)
                if value.eq_ignore_ascii_case("compat")
                    || value.eq_ignore_ascii_case("compatibility") =>
            {
                Self::Compat
            }
            _ => Self::Standard,
        }
    }

    /// The profile this process was started with.
    pub fn current() -> Self {
        Self::from_value(std::env::var(PROFILE_VAR).ok().as_deref())
    }
}

/// Every condition in the catalog, in report order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Control {
    SessionIdentity,
    Display,
    LockSurface,
    CompositorLock,
    PasswordCheck,
    AuthConfiguration,
    RuntimeDirectory,
    AttemptThrottle,
    SingleAttempt,
    Backoff,
    SecretLifetime,
    UnpresentableLock,
    NeverLockOut,
}

impl Control {
    /// The catalog, in the order `--compliance` prints it.
    pub const ALL: [Control; 13] = [
        Control::SessionIdentity,
        Control::Display,
        Control::LockSurface,
        Control::CompositorLock,
        Control::PasswordCheck,
        Control::AuthConfiguration,
        Control::RuntimeDirectory,
        Control::AttemptThrottle,
        Control::SingleAttempt,
        Control::Backoff,
        Control::SecretLifetime,
        Control::UnpresentableLock,
        Control::NeverLockOut,
    ];

    /// The stable identifier the documentation and the tests use.
    pub fn id(self) -> &'static str {
        match self {
            Self::SessionIdentity => "LK-01",
            Self::Display => "LK-02",
            Self::LockSurface => "LK-03",
            Self::CompositorLock => "LK-04",
            Self::PasswordCheck => "LK-05",
            Self::AuthConfiguration => "LK-06",
            Self::RuntimeDirectory => "LK-07",
            Self::AttemptThrottle => "LK-08",
            Self::SingleAttempt => "LK-09",
            Self::Backoff => "LK-10",
            Self::SecretLifetime => "LK-11",
            Self::UnpresentableLock => "LK-12",
            Self::NeverLockOut => "LK-13",
        }
    }

    /// The one-line name of the control.
    pub fn title(self) -> &'static str {
        match self {
            Self::SessionIdentity => "session identity",
            Self::Display => "a display to cover",
            Self::LockSurface => "a lock surface path",
            Self::CompositorLock => "compositor enforcement",
            Self::PasswordCheck => "a password can be checked",
            Self::AuthConfiguration => "trustworthy auth config",
            Self::RuntimeDirectory => "private runtime directory",
            Self::AttemptThrottle => "persistent attempt throttle",
            Self::SingleAttempt => "one attempt at a time",
            Self::Backoff => "growing backoff",
            Self::SecretLifetime => "secret lifetime",
            Self::UnpresentableLock => "unpresentable lock released",
            Self::NeverLockOut => "never lock out",
        }
    }

    /// Only the compositor-enforcement control is advisory, and only under
    /// `compat`; everything else must pass for a lock to be taken.
    fn is_required(self, profile: Profile) -> bool {
        !matches!((self, profile), (Self::CompositorLock, Profile::Compat))
    }

    /// The tests that prove this control.  Kept next to the catalog so the
    /// matrix cannot drift away from the code it describes.
    pub fn proofs(self) -> &'static [&'static str] {
        match self {
            Self::SessionIdentity => {
                &["tests/compliance.rs::lk01_a_missing_session_user_is_refused"]
            }
            Self::Display => &["tests/compliance.rs::lk02_a_lock_with_no_display_is_refused"],
            Self::LockSurface => {
                &["tests/compliance.rs::lk03_a_compositor_with_no_lock_surface_is_refused"]
            }
            Self::CompositorLock => &[
                "tests/compliance.rs::lk04_the_layer_shell_overlay_is_refused_by_default",
                "tests/compliance.rs::lk04_the_compat_profile_accepts_the_overlay_with_a_warning",
            ],
            Self::PasswordCheck => &[
                "tests/compliance.rs::lk05_a_machine_that_cannot_check_a_password_is_never_locked",
            ],
            Self::AuthConfiguration => &[
                "tests/compliance.rs::lk06_a_world_writable_pam_service_is_refused",
                "tests/compliance.rs::lk06_a_private_service_a_peer_can_write_is_refused",
                "tests/compliance.rs::lk06_a_service_file_not_owned_by_root_is_refused",
                "tests/compliance.rs::lk06_a_symlinked_private_service_is_refused",
            ],
            Self::RuntimeDirectory => &[
                "tests/compliance.rs::lk07_a_lax_runtime_directory_is_refused",
                "tests/compliance.rs::lk07_an_owner_only_runtime_directory_passes",
            ],
            Self::AttemptThrottle => &[
                "tests/compliance.rs::lk08_a_symlinked_attempt_log_is_refused",
                "tests/compliance.rs::lk08_an_attempt_log_in_a_private_directory_passes",
            ],
            Self::SingleAttempt => &["tests/compliance.rs::lk09_one_attempt_at_a_time_is_enforced"],
            Self::Backoff => &["tests/compliance.rs::lk10_the_backoff_doubles_to_its_cap"],
            Self::SecretLifetime => &["tests/compliance.rs::lk11_a_password_is_wiped"],
            Self::UnpresentableLock => {
                &["tests/compliance.rs::lk12_an_unpresentable_lock_is_released"]
            }
            Self::NeverLockOut => {
                &["tests/compliance.rs::lk13_a_non_compliant_machine_is_never_locked"]
            }
        }
    }
}

/// How one control came out on this machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Pass,
    /// An advisory control failed.  Printed, never blocking.
    Warn,
    Fail,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Warn => "warn",
            Self::Fail => "fail",
        }
    }
}

/// One control's result on this machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub control: Control,
    pub status: Status,
    pub detail: String,
}

/// The whole matrix, with the profile it was read under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub profile: Profile,
    pub findings: Vec<Finding>,
}

impl Report {
    /// True when no required control failed.
    pub fn is_compliant(&self) -> bool {
        !self
            .findings
            .iter()
            .any(|finding| finding.status == Status::Fail)
    }

    /// The failing controls, in catalog order.
    pub fn failures(&self) -> impl Iterator<Item = &Finding> {
        self.findings
            .iter()
            .filter(|finding| finding.status == Status::Fail)
    }

    /// The failing controls, by id, in catalog order.
    fn failing_ids(&self) -> Vec<&'static str> {
        self.failures()
            .map(|finding| finding.control.id())
            .collect()
    }

    /// Why a lock must not be taken, or `None` when one may be.
    pub fn blocker(&self) -> Option<String> {
        let detail = &self.failures().next()?.detail;

        Some(format!(
            "not compliant ({}): {detail}; the session is left unlocked",
            self.failing_ids().join(", ")
        ))
    }

    /// The matrix as text, ready for `--check` and `--compliance`.
    pub fn text(&self) -> String {
        let mut text = String::new();
        let count = |status| {
            self.findings
                .iter()
                .filter(|finding| finding.status == status)
                .count()
        };

        let _ = writeln!(
            text,
            "compliance: {} (profile {}, {} controls: {} pass, {} warn, {} fail)",
            if self.is_compliant() {
                "compliant"
            } else {
                "not compliant"
            },
            self.profile.name(),
            self.findings.len(),
            count(Status::Pass),
            count(Status::Warn),
            count(Status::Fail),
        );
        let _ = writeln!(
            text,
            "  {:<6} {:<5} {:<30} detail",
            "id", "state", "control"
        );

        for finding in &self.findings {
            let _ = writeln!(
                text,
                "  {:<6} {:<5} {:<30} {}",
                finding.control.id(),
                finding.status.label(),
                finding.control.title(),
                finding.detail,
            );
        }

        // The decision itself, so a caller never has to restate it.
        let _ = writeln!(
            text,
            "lock: {}",
            if self.is_compliant() {
                "allowed; every required control passes".to_owned()
            } else {
                format!(
                    "refused ({}); the session is left unlocked",
                    self.failing_ids().join(", ")
                )
            }
        );

        text
    }
}

/// Everything [`evaluate`] needs, gathered once.
///
/// Plain data on purpose: the matrix is tested by building a machine in a
/// struct, not by reproducing a display, a PAM library and an administrator's
/// policy inside a test binary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Facts {
    pub user: Option<String>,
    pub display: bool,
    pub session_lock: bool,
    pub layer_shell: bool,
    /// What can check the session password, exactly as `auth` decided it.
    pub capability: Capability,
    /// A problem with the PAM service, its directory or the fallback helper;
    /// `None` when nothing a peer can write takes part in authentication.
    pub auth_config: Option<String>,
    /// A problem with `XDG_RUNTIME_DIR`; `None` when it is private.
    pub runtime: Option<String>,
    /// A problem with the failed-attempt state file; `None` when it persists.
    pub throttle: Option<String>,
}

impl Facts {
    /// A machine that passes every control.
    ///
    /// This is not a claim about the running machine: it is the reference the
    /// gate's own self-check and the tests compare against.
    pub fn reference() -> Facts {
        Facts {
            user: Some("reference".to_owned()),
            display: true,
            session_lock: true,
            layer_shell: true,
            capability: Capability::Pam {
                service: "login".to_owned(),
                library: "libpam.so.0".to_owned(),
                modules: PathBuf::from("/usr/lib/security"),
            },
            auth_config: None,
            runtime: None,
            throttle: None,
        }
    }
}

/// Reads every fact on the running machine and evaluates the catalog.
///
/// The PAM preflight and the compositor's protocol list are the same answers
/// the lock screen acts on: one probe per process, never a second opinion.
pub fn check() -> Report {
    evaluate(&facts(), Profile::current())
}

/// The facts of this process, without judging them.
fn facts() -> Facts {
    let (display, session_lock, layer_shell) = locker::presentation_facts();

    Facts {
        user: auth::session_user(),
        display,
        session_lock,
        layer_shell,
        capability: auth::capability().clone(),
        auth_config: auth_configuration_problem(),
        runtime: runtime_problem(runtime_directory().as_deref()),
        throttle: throttle_problem(locker::failure_path().as_deref()),
    }
}

/// Evaluates the catalog against `facts`.  No syscalls, no display, no PAM.
pub fn evaluate(facts: &Facts, profile: Profile) -> Report {
    let mut report = Report {
        profile,
        findings: findings(facts, profile),
    };

    // LK-13 is the gate checking itself, so it is recorded last.
    report
        .findings
        .push(finding(Control::NeverLockOut, profile, gate_holds()));

    report
}

/// LK-01 to LK-12.  Separate from [`evaluate`] because the gate's own
/// self-check is one of these facts and cannot evaluate itself.
fn findings(facts: &Facts, profile: Profile) -> Vec<Finding> {
    let mut findings = Vec::with_capacity(Control::ALL.len());
    let mut record = |control: Control, outcome: Result<String, String>| {
        findings.push(finding(control, profile, outcome));
    };

    record(Control::SessionIdentity, identity(facts));
    record(Control::Display, display(facts));
    record(Control::LockSurface, lock_surface(facts));
    record(Control::CompositorLock, compositor_lock(facts));
    record(Control::PasswordCheck, password(facts));
    record(Control::AuthConfiguration, auth_configuration(facts));
    record(Control::RuntimeDirectory, runtime_state(facts));
    record(Control::AttemptThrottle, attempt_throttle(facts));
    record(Control::SingleAttempt, invariant(Control::SingleAttempt));
    record(Control::Backoff, invariant(Control::Backoff));
    record(Control::SecretLifetime, invariant(Control::SecretLifetime));
    record(
        Control::UnpresentableLock,
        invariant(Control::UnpresentableLock),
    );

    findings
}

fn finding(control: Control, profile: Profile, outcome: Result<String, String>) -> Finding {
    let (status, detail) = match outcome {
        Ok(detail) => (Status::Pass, detail),
        Err(detail) if control.is_required(profile) => (Status::Fail, detail),
        // An advisory control is read under compat: printed, not blocking.
        Err(detail) => (Status::Warn, detail),
    };

    Finding {
        control,
        status,
        detail,
    }
}

fn identity(facts: &Facts) -> Result<String, String> {
    match facts.user.as_deref() {
        None | Some("") => Err("the session user could not be determined".to_owned()),
        Some(user) if user.chars().any(char::is_whitespace) => Err(format!(
            "the session user {user:?} is not a single account name"
        )),
        Some(user) => Ok(format!(
            "the lock authenticates {user:?}, the process owner"
        )),
    }
}

fn display(facts: &Facts) -> Result<String, String> {
    if facts.display {
        Ok("a display is present to cover".to_owned())
    } else {
        Err("there is no display to cover".to_owned())
    }
}

fn lock_surface(facts: &Facts) -> Result<String, String> {
    match (facts.session_lock, facts.layer_shell) {
        (true, _) => Ok("ext-session-lock-v1 is available".to_owned()),
        (false, true) => Ok("layer shell is available".to_owned()),
        (false, false) => Err(
            "the compositor has neither ext-session-lock-v1 nor layer shell, so no lock surface exists"
                .to_owned(),
        ),
    }
}

fn compositor_lock(facts: &Facts) -> Result<String, String> {
    if facts.session_lock {
        Ok("ext-session-lock-v1: the compositor owns the lock surfaces".to_owned())
    } else {
        Err(
            "the compositor has no ext-session-lock-v1; only a keyboard-grabbing layer-shell \
             overlay is possible, which the compositor does not enforce"
                .to_owned(),
        )
    }
}

fn password(facts: &Facts) -> Result<String, String> {
    match &facts.capability {
        Capability::Pam {
            service, library, ..
        } => Ok(format!(
            "PAM service {service:?} from {library} can check the session password"
        )),
        Capability::Helper { helper } => Ok(format!(
            "the host's {helper} can check the session password"
        )),
        Capability::NoPassword { reason } => Err(format!(
            "no password can be checked ({reason}); a lock that cannot be opened is not a lock"
        )),
    }
}

fn auth_configuration(facts: &Facts) -> Result<String, String> {
    match &facts.auth_config {
        None => Ok("nothing a peer can write takes part in authentication".to_owned()),
        Some(problem) => Err(problem.clone()),
    }
}

fn runtime_state(facts: &Facts) -> Result<String, String> {
    match &facts.runtime {
        None => Ok("XDG_RUNTIME_DIR is private to the session user".to_owned()),
        Some(problem) => Err(problem.clone()),
    }
}

fn attempt_throttle(facts: &Facts) -> Result<String, String> {
    match &facts.throttle {
        None => Ok("failed attempts are kept in a private state file".to_owned()),
        Some(problem) => Err(problem.clone()),
    }
}

/// Re-runs the program invariants rather than taking them on trust.
fn invariant(control: Control) -> Result<String, String> {
    match control {
        Control::SingleAttempt => {
            if !policy::submission_allowed(false, false, true)
                || policy::submission_allowed(true, false, true)
                || policy::submission_allowed(false, true, true)
            {
                return Err("the submission policy admits a second attempt".to_owned());
            }

            Ok("a submission is refused while one runs or while the backoff waits".to_owned())
        }
        Control::Backoff => {
            let expected = [
                0u64,
                1_000,
                2_000,
                4_000,
                8_000,
                16_000,
                policy::MAX_DELAY_MS,
            ];

            for (failures, delay) in expected.iter().enumerate() {
                if policy::retry_delay_ms(failures as u32) != *delay {
                    return Err(format!(
                        "the delay after {failures} refusals is not {delay} ms"
                    ));
                }
            }

            if policy::retry_delay_ms(u32::MAX) != policy::MAX_DELAY_MS {
                return Err("the delay does not saturate at its cap".to_owned());
            }

            Ok(format!(
                "1 s doubling to a {} s cap, saturating",
                policy::MAX_DELAY_MS / 1000
            ))
        }
        Control::SecretLifetime => {
            let mut secret = *b"loka-self-check";

            auth::wipe(&mut secret);

            if secret.iter().any(|byte| *byte != 0) {
                return Err("auth::wipe left bytes behind".to_owned());
            }

            Ok("the password buffer is zeroed as soon as the stack has seen it".to_owned())
        }
        Control::UnpresentableLock => {
            if locker::recovery_action(Some(i32::from(EXIT_NO_SURFACE)), false, false)
                != Recovery::Software
            {
                return Err("a lock that never presented is not retried".to_owned());
            }

            if locker::recovery_action(None, true, false) != Recovery::Restart {
                return Err("a locker that died behind a surface is not replaced".to_owned());
            }

            if PRESENT_DEADLINE > Duration::from_secs(5) {
                return Err("the presentation deadline is longer than five seconds".to_owned());
            }

            Ok(format!(
                "a surfaceless lock is released after {} s",
                PRESENT_DEADLINE.as_secs()
            ))
        }
        other => Err(format!("{} has no self-check", other.id())),
    }
}

/// The gate checking itself: a required failure must skip the lock, and a
/// passing machine must be allowed one.
fn gate_holds() -> Result<String, String> {
    let healthy = Report {
        profile: Profile::Standard,
        findings: findings(&Facts::reference(), Profile::Standard),
    };

    if !healthy.is_compliant() {
        return Err("a compliant machine would be refused a lock".to_owned());
    }

    let mut broken = Facts::reference();

    broken.capability = Capability::NoPassword {
        reason: "gate self-check".to_owned(),
    };

    let broken = Report {
        profile: Profile::Standard,
        findings: findings(&broken, Profile::Standard),
    };

    if broken.is_compliant() {
        return Err("a machine that cannot check a password would still be locked".to_owned());
    }

    Ok("a failing control skips the lock; a passing machine may lock".to_owned())
}

// ---------------------------------------------------------------------------
// The facts, gathered
// ---------------------------------------------------------------------------

/// The effective user whose session this is.
pub fn session_uid() -> u32 {
    unsafe { libc::geteuid() }
}

/// `$XDG_RUNTIME_DIR`, when it names one.
fn runtime_directory() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
}

/// Which authentication file takes part, and whether a peer could write it.
fn auth_configuration_problem() -> Option<String> {
    match auth::planned_stack() {
        Stack::Admin(_) => {
            let Some(path) = auth::stack_file_path() else {
                return Some("the administrator's PAM service file could not be found".to_owned());
            };

            admin_stack_problem(&path, 0)
        }
        Stack::Private(directory) => private_stack_problem(directory, session_uid()),
        // Only the host's setuid helper takes part; LK-05 already refuses a
        // machine that has none.
        Stack::LocalFallback => {
            auth::local_helper().and_then(|helper| helper_problem(Path::new(&helper)))
        }
    }
}

/// An administrator's PAM service: a regular file, owned by `owner`, that no
/// group or other user can write.
pub fn admin_stack_problem(path: &Path, owner: u32) -> Option<String> {
    let Ok(metadata) = fs::metadata(path) else {
        return Some(format!(
            "the PAM service file {} could not be read",
            path.display()
        ));
    };

    if !metadata.is_file() {
        return Some(format!(
            "{} is not a regular PAM service file",
            path.display()
        ));
    }

    if metadata.uid() != owner {
        return Some(format!(
            "{} is owned by uid {}, not {owner}",
            path.display(),
            metadata.uid()
        ));
    }

    if metadata.mode() & 0o022 != 0 {
        return Some(format!("{} is writable by group or others", path.display()));
    }

    None
}

/// loka's private PAM service: an owner-only directory holding an owner-only
/// regular file, reached without following a symlink.
pub fn private_stack_problem(directory: &Path, owner: u32) -> Option<String> {
    let Ok(metadata) = fs::symlink_metadata(directory) else {
        return Some(format!(
            "the private PAM directory {} is missing",
            directory.display()
        ));
    };

    if !metadata.is_dir() {
        return Some(format!(
            "{} is not a private directory (a symlink is not one)",
            directory.display()
        ));
    }

    if metadata.uid() != owner {
        return Some(format!(
            "{} is owned by uid {}, not {owner}",
            directory.display(),
            metadata.uid()
        ));
    }

    if metadata.mode() & 0o077 != 0 {
        return Some(format!(
            "{} is reachable by other users (mode {:o})",
            directory.display(),
            metadata.mode() & 0o777
        ));
    }

    let file = directory.join("loka-lock");
    let Ok(metadata) = fs::symlink_metadata(&file) else {
        return Some(format!(
            "the private PAM service {} is missing",
            file.display()
        ));
    };

    if !metadata.is_file() {
        return Some(format!(
            "{} is not a regular file (a symlink is not one)",
            file.display()
        ));
    }

    if metadata.uid() != owner {
        return Some(format!(
            "{} is owned by uid {}, not {owner}",
            file.display(),
            metadata.uid()
        ));
    }

    if metadata.mode() & 0o077 != 0 {
        return Some(format!(
            "{} is reachable by other users (mode {:o})",
            file.display(),
            metadata.mode() & 0o777
        ));
    }

    None
}

/// The fallback helper: root-owned, setuid or setgid, and not writable by a
/// peer.
fn helper_problem(path: &Path) -> Option<String> {
    if auth::helper_trustworthy(path) {
        None
    } else {
        Some(format!(
            "{} is not a root-owned setuid helper that no peer can write",
            path.display()
        ))
    }
}

/// `XDG_RUNTIME_DIR` must be an absolute, owner-only directory this user owns.
pub fn runtime_problem(directory: Option<&Path>) -> Option<String> {
    let Some(directory) = directory else {
        return Some(
            "XDG_RUNTIME_DIR is not set, so the lock has nowhere private to keep its state"
                .to_owned(),
        );
    };

    if !directory.is_absolute() {
        return Some(format!(
            "XDG_RUNTIME_DIR ({}) is not an absolute path",
            directory.display()
        ));
    }

    let Ok(metadata) = fs::symlink_metadata(directory) else {
        return Some(format!(
            "XDG_RUNTIME_DIR ({}) does not exist",
            directory.display()
        ));
    };

    if !metadata.is_dir() {
        return Some(format!(
            "XDG_RUNTIME_DIR ({}) is not a directory (a symlink is not one)",
            directory.display()
        ));
    }

    let owner = session_uid();

    if metadata.uid() != owner {
        return Some(format!(
            "XDG_RUNTIME_DIR ({}) is owned by uid {}, not {owner}",
            directory.display(),
            metadata.uid()
        ));
    }

    if metadata.mode() & 0o077 != 0 {
        return Some(format!(
            "XDG_RUNTIME_DIR ({}) lets other users in (mode {:o}); chmod 700 it",
            directory.display(),
            metadata.mode() & 0o777
        ));
    }

    None
}

/// The failed-attempt file must be one this user owns and no peer can write,
/// in a directory of the same kind.  A missing directory is fine: it is created
/// under the runtime directory LK-07 already checked.
pub fn throttle_problem(path: Option<&Path>) -> Option<String> {
    let Some(path) = path else {
        return Some(
            "the failed-attempt count has no state file; a restarted lock would grant a free guess"
                .to_owned(),
        );
    };

    if !path.is_absolute() {
        return Some(format!(
            "the failed-attempt state file {} is not an absolute path",
            path.display()
        ));
    }

    let owner = session_uid();

    if let Ok(metadata) = fs::symlink_metadata(path) {
        if metadata.file_type().is_symlink() {
            return Some(format!(
                "{} is a symlink; a peer could redirect the attempt count",
                path.display()
            ));
        }

        if !metadata.is_file() {
            return Some(format!("{} is not a regular file", path.display()));
        }

        if metadata.uid() != owner {
            return Some(format!(
                "{} is owned by uid {}, not {owner}",
                path.display(),
                metadata.uid()
            ));
        }

        if metadata.mode() & 0o022 != 0 {
            return Some(format!("{} is writable by group or others", path.display()));
        }
    }

    let Some(directory) = path.parent() else {
        return Some(format!(
            "the failed-attempt state file {} has no directory",
            path.display()
        ));
    };

    let Ok(metadata) = fs::symlink_metadata(directory) else {
        // It will be created under the runtime directory, which LK-07 checks.
        return None;
    };

    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Some(format!(
            "the lock-state directory {} is not a directory (a symlink is not one)",
            directory.display()
        ));
    }

    if metadata.uid() != owner {
        return Some(format!(
            "the lock-state directory {} is owned by uid {}, not {owner}",
            directory.display(),
            metadata.uid()
        ));
    }

    if metadata.mode() & 0o022 != 0 {
        return Some(format!(
            "the lock-state directory {} is writable by others",
            directory.display()
        ));
    }

    if !writable(directory) {
        return Some(format!(
            "the lock-state directory {} is not writable, so the throttle cannot persist",
            directory.display()
        ));
    }

    None
}

fn writable(path: &Path) -> bool {
    let Ok(path) = CString::new(path.as_os_str().as_encoded_bytes()) else {
        return false;
    };

    unsafe { libc::access(path.as_ptr(), libc::W_OK) == 0 }
}

#[cfg(test)]
mod tests {
    use super::{Capability, Control, Facts, Profile, Status, evaluate};

    #[test]
    fn every_control_has_an_id_a_title_and_a_proof() {
        for (index, control) in Control::ALL.iter().enumerate() {
            assert_eq!(control.id(), format!("LK-{:02}", index + 1));
            assert!(!control.title().is_empty());
            assert!(!control.proofs().is_empty(), "{}", control.id());
        }
    }

    #[test]
    fn the_reference_machine_passes_every_required_control() {
        let report = evaluate(&Facts::reference(), Profile::Standard);

        assert!(report.is_compliant(), "{}", report.text());
        assert_eq!(report.findings.len(), Control::ALL.len());
    }

    #[test]
    fn an_uncommonsensed_profile_value_is_the_stricter_one() {
        assert_eq!(Profile::from_value(None), Profile::Standard);
        assert_eq!(Profile::from_value(Some("")), Profile::Standard);
        assert_eq!(Profile::from_value(Some("compat")), Profile::Compat);
        assert_eq!(Profile::from_value(Some(" Compat ")), Profile::Compat);
        assert_eq!(Profile::from_value(Some("loose")), Profile::Standard);
    }

    #[test]
    fn the_layer_shell_overlay_is_a_warning_only_under_compat() {
        let mut facts = Facts::reference();

        facts.session_lock = false;
        facts.layer_shell = true;

        let standard = evaluate(&facts, Profile::Standard);

        assert!(!standard.is_compliant());
        assert_eq!(standard.failures().count(), 1);

        let compat = evaluate(&facts, Profile::Compat);

        assert!(compat.is_compliant());
        assert!(
            compat
                .findings
                .iter()
                .any(|finding| finding.status == Status::Warn)
        );
    }

    #[test]
    fn a_passwordless_machine_is_never_compliant() {
        let mut facts = Facts::reference();

        facts.capability = Capability::NoPassword {
            reason: "no stack".to_owned(),
        };

        for profile in [Profile::Standard, Profile::Compat] {
            assert!(!evaluate(&facts, profile).is_compliant());
        }
    }
}
