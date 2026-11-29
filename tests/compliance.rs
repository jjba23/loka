// loka -- a Wayland lock screen and session authenticator written in Rust,
// GTK4 and GNU Guile Scheme
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! The compliance matrix: every control in `docs/compliance.org`, one test per
//! control, and the gate's decision on top.
//!
//! These tests build a machine in a struct ([`Facts`]) and, for the controls
//! that read the filesystem, a handful of temporary files.  No display, no PAM
//! library and no password: a security claim that needs any of those to be
//! checked is a claim nobody can check.

use std::os::unix::fs::PermissionsExt;

use loka::auth::{self, Capability};
use loka::compliance::{self, Control, Facts, Finding, Profile, Report, Status};
use loka::policy;

/// The catalog document the matrix is written for.  Compiled in, so a test
/// fails when the code and the documentation drift apart.
const CATALOG: &str = include_str!("../docs/compliance.org");

/// This file, for the proof names below.
const TESTS: &str = include_str!("compliance.rs");

fn finding(report: &Report, control: Control) -> &Finding {
    report
        .findings
        .iter()
        .find(|finding| finding.control == control)
        .expect("the report always contains every control")
}

fn evaluate(facts: &Facts) -> Report {
    compliance::evaluate(facts, Profile::Standard)
}

// ---------------------------------------------------------------------------
// LK-01 Session identity
// ---------------------------------------------------------------------------

#[test]
fn lk01_a_missing_session_user_is_refused() {
    let mut facts = Facts::reference();

    facts.user = None;

    let report = evaluate(&facts);

    assert_eq!(
        finding(&report, Control::SessionIdentity).status,
        Status::Fail
    );
    assert!(!report.is_compliant());

    // A name with whitespace is not a single account either.
    facts.user = Some("two words".to_owned());

    assert_eq!(
        finding(&evaluate(&facts), Control::SessionIdentity).status,
        Status::Fail
    );

    // The reference user passes.
    assert_eq!(
        finding(&evaluate(&Facts::reference()), Control::SessionIdentity).status,
        Status::Pass
    );
}

// ---------------------------------------------------------------------------
// LK-02 A display to cover
// ---------------------------------------------------------------------------

#[test]
fn lk02_a_lock_with_no_display_is_refused() {
    let mut facts = Facts::reference();

    facts.display = false;

    let report = evaluate(&facts);

    assert_eq!(finding(&report, Control::Display).status, Status::Fail);
    assert!(!report.is_compliant());
}

// ---------------------------------------------------------------------------
// LK-03 A lock surface path
// ---------------------------------------------------------------------------

#[test]
fn lk03_a_compositor_with_no_lock_surface_is_refused() {
    let mut facts = Facts::reference();

    facts.session_lock = false;
    facts.layer_shell = false;

    // No profile helps when the compositor offers nothing to draw on.
    for profile in [Profile::Standard, Profile::Compat] {
        let report = compliance::evaluate(&facts, profile);

        assert_eq!(finding(&report, Control::LockSurface).status, Status::Fail);
        assert!(!report.is_compliant());
    }
}

// ---------------------------------------------------------------------------
// LK-04 Compositor enforcement
// ---------------------------------------------------------------------------

#[test]
fn lk04_the_layer_shell_overlay_is_refused_by_default() {
    let mut facts = Facts::reference();

    facts.session_lock = false;
    facts.layer_shell = true;

    let report = evaluate(&facts);

    assert_eq!(
        finding(&report, Control::CompositorLock).status,
        Status::Fail
    );
    assert!(!report.is_compliant());

    // The other presentation control still passes: there is something to draw.
    assert_eq!(finding(&report, Control::LockSurface).status, Status::Pass);
}

#[test]
fn lk04_the_compat_profile_accepts_the_overlay_with_a_warning() {
    let mut facts = Facts::reference();

    facts.session_lock = false;
    facts.layer_shell = true;

    let report = compliance::evaluate(&facts, Profile::Compat);

    assert_eq!(
        finding(&report, Control::CompositorLock).status,
        Status::Warn
    );
    assert!(report.is_compliant());
    assert!(report.text().contains("1 warn"));

    // The profile is only ever about this one control: a missing password
    // check is still fatal under compat.
    facts.capability = Capability::NoPassword {
        reason: "no stack".to_owned(),
    };

    assert!(!compliance::evaluate(&facts, Profile::Compat).is_compliant());
}

// ---------------------------------------------------------------------------
// LK-05 A password can be checked
// ---------------------------------------------------------------------------

#[test]
fn lk05_a_machine_that_cannot_check_a_password_is_never_locked() {
    let mut facts = Facts::reference();

    facts.capability = Capability::NoPassword {
        reason: "nothing can check a password".to_owned(),
    };

    for profile in [Profile::Standard, Profile::Compat] {
        let report = compliance::evaluate(&facts, profile);
        let password = finding(&report, Control::PasswordCheck);

        assert_eq!(password.status, Status::Fail);
        assert!(password.detail.contains("nothing can check a password"));
        assert!(!report.is_compliant());
        assert!(report.blocker().unwrap().contains("LK-05"));
    }

    // A verified PAM stack and the host's helper both pass.
    for capability in [
        Capability::Pam {
            service: "login".to_owned(),
            library: "libpam.so.0".to_owned(),
            modules: std::path::PathBuf::from("/usr/lib/security"),
        },
        Capability::Helper {
            helper: "/usr/sbin/unix_chkpwd".to_owned(),
        },
    ] {
        facts.capability = capability;

        assert_eq!(
            finding(&evaluate(&facts), Control::PasswordCheck).status,
            Status::Pass
        );
    }
}

// ---------------------------------------------------------------------------
// LK-06 Trustworthy auth configuration
// ---------------------------------------------------------------------------

#[test]
fn lk06_a_world_writable_pam_service_is_refused() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let file = directory.path().join("loka-lock");

    std::fs::write(&file, "auth required pam_unix.so\n").expect("the service file");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o666)).expect("a lax mode");

    let problem = compliance::admin_stack_problem(&file, compliance::session_uid())
        .expect("a service a peer can write");

    assert!(problem.contains("writable by group or others"), "{problem}");

    // 0644 is what every distribution ships.
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644))
        .expect("the distribution mode");

    assert_eq!(
        compliance::admin_stack_problem(&file, compliance::session_uid()),
        None
    );
}

#[test]
fn lk06_a_private_service_a_peer_can_write_is_refused() {
    let runtime = tempfile::tempdir().expect("a temporary runtime directory");
    let directory = runtime.path().join("pam.d");

    std::fs::create_dir(&directory).expect("the service directory");
    std::fs::write(directory.join("loka-lock"), "auth required pam_unix.so\n")
        .expect("the service file");
    // What loka writes: a 0600 file in the private directory.  The directory is
    // what this test is about.
    std::fs::set_permissions(
        directory.join("loka-lock"),
        std::fs::Permissions::from_mode(0o600),
    )
    .expect("the private service mode");
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o755))
        .expect("a lax directory");

    let problem = compliance::private_stack_problem(&directory, compliance::session_uid())
        .expect("a directory a peer can read");

    assert!(problem.contains("reachable by other users"), "{problem}");

    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700))
        .expect("the private mode");

    assert_eq!(
        compliance::private_stack_problem(&directory, compliance::session_uid()),
        None
    );

    // The file itself has to be private too, not only its directory.
    std::fs::set_permissions(
        directory.join("loka-lock"),
        std::fs::Permissions::from_mode(0o644),
    )
    .expect("a lax file mode");

    assert!(
        compliance::private_stack_problem(&directory, compliance::session_uid())
            .expect("a service a peer can read")
            .contains("reachable by other users")
    );
}

#[test]
fn lk06_a_service_file_not_owned_by_root_is_refused() {
    // Meaningful only for a normal user; a root test process owns everything.
    if compliance::session_uid() == 0 {
        return;
    }

    let directory = tempfile::tempdir().expect("a temporary directory");
    let file = directory.path().join("loka-lock");

    std::fs::write(&file, "auth required pam_unix.so\n").expect("the service file");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644))
        .expect("the distribution mode");

    let problem = compliance::admin_stack_problem(&file, 0).expect("a service owned by a user");

    assert!(problem.contains("owned by uid"), "{problem}");
}

#[test]
fn lk06_a_symlinked_private_service_is_refused() {
    let runtime = tempfile::tempdir().expect("a temporary runtime directory");
    let directory = runtime.path().join("pam.d");

    std::fs::create_dir(&directory).expect("the service directory");
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700))
        .expect("the private mode");

    let elsewhere = runtime.path().join("elsewhere");

    std::fs::write(&elsewhere, "auth required pam_deny.so\n").expect("the decoy stack");
    std::os::unix::fs::symlink(&elsewhere, directory.join("loka-lock"))
        .expect("a symlink in the way");

    let problem = compliance::private_stack_problem(&directory, compliance::session_uid())
        .expect("a symlinked service");

    assert!(problem.contains("not a regular file"), "{problem}");
}

// ---------------------------------------------------------------------------
// LK-07 Private runtime directory
// ---------------------------------------------------------------------------

#[test]
fn lk07_a_lax_runtime_directory_is_refused() {
    assert!(compliance::runtime_problem(None).is_some());
    assert!(compliance::runtime_problem(Some(std::path::Path::new("run/user/1000"))).is_some());

    let runtime = tempfile::tempdir().expect("a temporary runtime directory");

    std::fs::set_permissions(runtime.path(), std::fs::Permissions::from_mode(0o755))
        .expect("a lax mode");

    let problem = compliance::runtime_problem(Some(runtime.path())).expect("a public directory");

    assert!(problem.contains("lets other users in"), "{problem}");
}

#[test]
fn lk07_an_owner_only_runtime_directory_passes() {
    let runtime = tempfile::tempdir().expect("a temporary runtime directory");

    std::fs::set_permissions(runtime.path(), std::fs::Permissions::from_mode(0o700))
        .expect("the private mode");

    assert_eq!(compliance::runtime_problem(Some(runtime.path())), None);

    // A symlink is not a private directory, whatever it points at.
    let link = runtime.path().join("link");

    std::os::unix::fs::symlink(runtime.path(), &link).expect("a symlinked runtime directory");

    assert!(compliance::runtime_problem(Some(&link)).is_some());
}

// ---------------------------------------------------------------------------
// LK-08 Persistent attempt throttle
// ---------------------------------------------------------------------------

#[test]
fn lk08_a_symlinked_attempt_log_is_refused() {
    let runtime = tempfile::tempdir().expect("a temporary runtime directory");
    let directory = runtime.path().join("loka");

    std::fs::create_dir(&directory).expect("the state directory");
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700))
        .expect("the private mode");

    let elsewhere = runtime.path().join("elsewhere");

    std::fs::write(&elsewhere, "0\n").expect("a decoy count");
    std::os::unix::fs::symlink(&elsewhere, directory.join("lock-failures"))
        .expect("a symlink in the way");

    let problem = compliance::throttle_problem(Some(&directory.join("lock-failures")))
        .expect("a symlinked state file");

    assert!(problem.contains("symlink"), "{problem}");

    // A public state directory is no better.
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o777))
        .expect("a lax directory");

    assert!(
        compliance::throttle_problem(Some(&runtime.path().join("loka/lock-failures"))).is_some()
    );
}

#[test]
fn lk08_an_attempt_log_in_a_private_directory_passes() {
    let runtime = tempfile::tempdir().expect("a temporary runtime directory");
    let directory = runtime.path().join("loka");

    // Missing is fine: the lock creates it under the directory LK-07 checked.
    assert_eq!(
        compliance::throttle_problem(Some(&runtime.path().join("loka/lock-failures"))),
        None
    );

    std::fs::create_dir(&directory).expect("the state directory");
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700))
        .expect("the private mode");
    std::fs::write(directory.join("lock-failures"), "2\n").expect("the state file");
    std::fs::set_permissions(
        directory.join("lock-failures"),
        std::fs::Permissions::from_mode(0o600),
    )
    .expect("the private mode");

    assert_eq!(
        compliance::throttle_problem(Some(&directory.join("lock-failures"))),
        None
    );
}

// ---------------------------------------------------------------------------
// LK-09 One attempt at a time
// ---------------------------------------------------------------------------

#[test]
fn lk09_one_attempt_at_a_time_is_enforced() {
    assert!(policy::submission_allowed(false, false, true));
    assert!(!policy::submission_allowed(true, false, true));
    assert!(!policy::submission_allowed(false, true, true));
    assert!(!policy::submission_allowed(false, false, false));

    assert_eq!(
        finding(&evaluate(&Facts::reference()), Control::SingleAttempt).status,
        Status::Pass
    );
}

// ---------------------------------------------------------------------------
// LK-10 Growing backoff
// ---------------------------------------------------------------------------

#[test]
fn lk10_the_backoff_doubles_to_its_cap() {
    assert_eq!(policy::retry_delay_ms(0), 0);
    assert_eq!(policy::retry_delay_ms(1), 1_000);
    assert_eq!(policy::retry_delay_ms(2), 2_000);
    assert_eq!(policy::retry_delay_ms(3), 4_000);
    assert_eq!(policy::retry_delay_ms(4), 8_000);
    assert_eq!(policy::retry_delay_ms(5), 16_000);
    assert_eq!(policy::retry_delay_ms(6), policy::MAX_DELAY_MS);
    assert_eq!(policy::retry_delay_ms(u32::MAX), policy::MAX_DELAY_MS);

    assert_eq!(
        finding(&evaluate(&Facts::reference()), Control::Backoff).status,
        Status::Pass
    );
}

// ---------------------------------------------------------------------------
// LK-11 Secret lifetime
// ---------------------------------------------------------------------------

#[test]
fn lk11_a_password_is_wiped() {
    let mut secret = *b"hunter2";

    auth::wipe(&mut secret);

    assert_eq!(secret, [0u8; 7]);
    assert_eq!(
        finding(&evaluate(&Facts::reference()), Control::SecretLifetime).status,
        Status::Pass
    );
}

// ---------------------------------------------------------------------------
// LK-12 Unpresentable lock released
// ---------------------------------------------------------------------------

#[test]
fn lk12_an_unpresentable_lock_is_released() {
    use loka::locker::{EXIT_NO_SURFACE, Recovery, recovery_action};

    let no_surface = Some(i32::from(EXIT_NO_SURFACE));

    assert_eq!(
        recovery_action(no_surface, false, false),
        Recovery::Software
    );
    assert_eq!(recovery_action(no_surface, false, true), Recovery::None);
    assert_eq!(recovery_action(None, true, false), Recovery::Restart);
    assert_eq!(recovery_action(Some(0), false, false), Recovery::None);

    assert_eq!(
        finding(&evaluate(&Facts::reference()), Control::UnpresentableLock).status,
        Status::Pass
    );
}

// ---------------------------------------------------------------------------
// LK-13 Never lock out
// ---------------------------------------------------------------------------

#[test]
fn lk13_a_non_compliant_machine_is_never_locked() {
    let healthy = evaluate(&Facts::reference());

    assert!(healthy.is_compliant());

    let mut broken = Facts::reference();

    broken.user = None;
    broken.display = false;
    broken.session_lock = false;
    broken.layer_shell = false;
    broken.capability = Capability::NoPassword {
        reason: "self-test".to_owned(),
    };
    broken.auth_config = Some("a peer can write the PAM service".to_owned());
    broken.runtime = Some("XDG_RUNTIME_DIR is public".to_owned());
    broken.throttle = Some("the attempt log is a symlink".to_owned());

    let report = evaluate(&broken);

    assert!(!report.is_compliant());
    assert_eq!(report.failures().count(), 8);
    assert!(
        report
            .blocker()
            .unwrap()
            .starts_with("not compliant (LK-01")
    );

    // And the invariant that reads the gate reports it as satisfied: the
    // failure is a skip, not a lock.
    assert_eq!(
        finding(&healthy, Control::NeverLockOut).status,
        Status::Pass
    );
    assert_eq!(finding(&report, Control::NeverLockOut).status, Status::Pass);
}

// ---------------------------------------------------------------------------
// The matrix and its documentation
// ---------------------------------------------------------------------------

#[test]
fn every_control_has_a_proving_test_in_the_matrix() {
    for control in Control::ALL {
        assert!(
            !control.proofs().is_empty(),
            "{} has no proof",
            control.id()
        );

        for proof in control.proofs() {
            let name = proof.rsplit("::").next().expect("a test function name");

            assert!(proof.starts_with("tests/compliance.rs::"), "{proof}");
            assert!(
                TESTS.contains(&format!("fn {name}(")),
                "{} names a test that does not exist: {name}",
                control.id()
            );
        }
    }
}

#[test]
fn the_documentation_matches_the_catalog() {
    for control in Control::ALL {
        assert!(
            CATALOG.contains(control.id()),
            "{} is not in docs/compliance.org",
            control.id()
        );
        assert!(
            CATALOG.contains(control.title()),
            "{} has no documented title",
            control.id()
        );

        for proof in control.proofs() {
            let name = proof.rsplit("::").next().expect("a test function name");

            assert!(
                CATALOG.contains(name),
                "{} does not document {name}",
                control.id()
            );
        }
    }

    assert!(CATALOG.contains("LOKA_LOCK_COMPLIANCE"));
}
