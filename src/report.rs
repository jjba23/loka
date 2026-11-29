// loka -- a lock screen and session authenticator written in Rust, GTK4 and
// GNU Guile Scheme
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! What `loka --check` prints, and what a shell's own check reports.
//!
//! Nothing here asks for a password or takes a lock.  It reads the same
//! decisions the lock screen will make: which PAM library loads and can run
//! which stack, whether the setuid helper may stand in, whether any password
//! can be checked at all, and whether a surface can be presented.

use std::fmt::Write;
use std::path::Path;

use crate::auth::{self, Capability, Stack};
use crate::{locker, settings};

/// The report as text, ready to print.
pub fn text(config: &Path) -> String {
    let mut report = String::new();

    let _ = writeln!(report, "loka {}", env!("CARGO_PKG_VERSION"));
    let _ = writeln!(
        report,
        "user: {}",
        auth::session_user().unwrap_or_else(|| "unknown".to_owned())
    );

    locker::init_for_report();

    let _ = writeln!(report, "presentation: {}", locker::presentation_summary());

    // The settings are resolved here, without a display: a file that cannot be
    // read is named, and the defaults are what a lock would draw.
    match settings::load(config) {
        Ok(settings) => {
            let _ = writeln!(report, "settings: {}", settings.summary());
        }
        Err(error) => {
            let _ = writeln!(
                report,
                "settings: unavailable ({error}); the defaults apply"
            );
        }
    }

    // The decision the lock screen will act on, before the facts behind it:
    // every line below explains this one.
    let capability = auth::capability();
    let _ = writeln!(report, "authentication: {}", capability.summary());
    let _ = writeln!(
        report,
        "lock screen: {}",
        match auth::blocker() {
            // A fail-closed configuration refuses the passwordless screen.
            Some(reason) => format!("refuses to lock ({reason})"),
            None if capability.checks_passwords() => "asks for a password".to_owned(),
            None => "unlocks without a password (no check can succeed on this machine)".to_owned(),
        }
    );

    let _ = writeln!(report, "pam candidates:");

    for candidate in auth::candidates() {
        let present = if candidate.starts_with('/') && std::path::Path::new(&candidate).is_file() {
            " (present)"
        } else {
            ""
        };

        let _ = writeln!(report, "  {candidate}{present}");
    }

    let _ = writeln!(report, "loaded: {}", auth::pam_path().unwrap_or("none"));

    match auth::planned_stack() {
        Stack::Admin(name) => {
            let _ = writeln!(report, "service: {name} (administrator policy)");
        }
        Stack::Private(directory) => {
            let _ = writeln!(
                report,
                "service: per-user pam_unix stack in {}",
                directory.display()
            );
        }
        Stack::LocalFallback => {
            let _ = writeln!(
                report,
                "service: none; only the host's unix_chkpwd could answer"
            );
        }
    }

    let helper = auth::local_helper();
    let strict = auth::strict_mode();

    let _ = writeln!(report, "helper: {}", helper.as_deref().unwrap_or("none"));
    let _ = writeln!(
        report,
        "strict: {}",
        if strict { "on (PAM only)" } else { "off" }
    );
    let _ = writeln!(
        report,
        "fail closed: {}",
        if auth::fail_closed_mode() {
            "on (never lock when no password can be checked)"
        } else {
            "off (a passwordless lock screen is preferred to being locked out)"
        }
    );
    let _ = writeln!(
        report,
        "helper fallback: {}",
        if !auth::fallback_allowed(strict, helper.is_some()) {
            if strict {
                "refused (strict mode)"
            } else {
                "refused (no trustworthy helper)"
            }
        } else if matches!(capability, Capability::Pam { .. }) {
            "allowed, but unused (a PAM stack can check a password)"
        } else {
            "used (no PAM stack on this machine could check a password)"
        }
    );

    if !auth::notes().is_empty() {
        let _ = writeln!(report, "probe:");

        for note in auth::notes() {
            let _ = writeln!(report, "  {note}");
        }
    }

    report
}
