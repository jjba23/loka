// loka -- a lock screen and session authenticator written in Rust, GTK4 and
// GNU Guile Scheme
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! What `loka --check` prints.
//!
//! Nothing here asks for a password or takes a lock.  It prints the compliance
//! matrix the lock screen will act on -- ending in the decision itself --
//! followed by the facts behind it: which `libpam` loaded, which stack was
//! verified, and whether the setuid helper may stand in.

use std::fmt::Write;
use std::path::Path;

use crate::auth::{self, Capability, Stack};
use crate::compliance;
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

    // The display has to be discoverable before the matrix can ask the
    // compositor what it supports.
    locker::init_for_report();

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

    // The matrix, ending in the decision.  Nothing below repeats a row.
    let _ = write!(report, "{}", compliance::check().text());

    let capability = auth::capability();
    let helper = auth::local_helper();
    let strict = auth::strict_mode();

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

    let _ = writeln!(report, "helper: {}", helper.as_deref().unwrap_or("none"));
    let _ = writeln!(
        report,
        "strict: {}",
        if strict { "on (PAM only)" } else { "off" }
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
