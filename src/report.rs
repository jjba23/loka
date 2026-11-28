// hasp -- a lock screen and session authenticator written in Rust, GTK4 and
// GNU Guile Scheme
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! What `hasp --check` prints, and what a shell's own check reports.
//!
//! Nothing here asks for a password or takes a lock.  It reads the same
//! decisions the lock screen will make: which PAM library loads, which stack
//! answers, whether the setuid helper may stand in, and whether a surface can
//! be presented at all.

use std::fmt::Write;

use crate::auth::{self, Stack};
use crate::{locker, theme};

/// The report as text, ready to print.
pub fn text() -> String {
    let mut report = String::new();

    let _ = writeln!(report, "hasp {}", env!("CARGO_PKG_VERSION"));
    let _ = writeln!(
        report,
        "user: {}",
        auth::session_user().unwrap_or_else(|| "unknown".to_owned())
    );

    locker::init_for_report();

    let _ = writeln!(report, "presentation: {}", locker::presentation_summary());
    let _ = writeln!(report, "theme: {}", theme::summary());
    let _ = writeln!(report, "pam candidates:");

    for candidate in auth::candidates() {
        let present = if candidate.starts_with('/') && std::path::Path::new(&candidate).is_file() {
            " (present)"
        } else {
            ""
        };

        let _ = writeln!(report, "  {candidate}{present}");
    }

    let _ = writeln!(
        report,
        "loaded: {}",
        auth::pam_path().unwrap_or_else(|| "none".to_owned())
    );

    let stack = auth::stack_plan();
    let admin_policy = matches!(stack, Stack::Admin(_));

    match stack {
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
                "service: none; only the host's unix_chkpwd can answer"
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
        "helper fallback: {}",
        if auth::fallback_allowed(admin_policy, helper.is_some(), strict) {
            "allowed (no administrator policy)"
        } else if admin_policy {
            "refused (administrator policy is authoritative)"
        } else if strict {
            "refused (strict mode)"
        } else {
            "refused (no trustworthy helper)"
        }
    );

    let _ = writeln!(
        report,
        "authentication preflight: {}",
        match auth::blocker() {
            None => "allowed (a password can be checked)".to_owned(),
            Some(reason) => format!("refused ({reason})"),
        }
    );

    report
}
