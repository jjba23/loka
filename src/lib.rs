// loka -- a lock screen and session authenticator written in Rust, GTK4 and
// GNU Guile Scheme
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! Loka: a compositor-enforced Wayland lock screen and session authenticator.
//!
//! The crate owns everything a lock needs: the compositor-enforced surfaces
//! and their layer-shell fallback, the PAM conversation and its reviewed
//! helper fallback, the retry policy, the logind triggers, and the Scheme
//! settings file that decides how the lock is drawn.
//!
//! One decision precedes all of it: [`auth::capability`] verifies what this
//! machine can actually check before a surface exists.  A screen whose password
//! nothing can check would be a session its owner cannot get back into, so that
//! machine gets a lock that unlocks without a password instead, and a
//! fail-closed configuration (`LOKA_LOCK_STRICT`, `LOKA_LOCK_FAIL_CLOSED`)
//! refuses to lock rather than do either.
//!
//! ```
//! use loka::policy::retry_delay_ms;
//!
//! assert_eq!(retry_delay_ms(0), 0);
//! assert_eq!(retry_delay_ms(1), 1_000);
//! ```
//!
//! The binary is deliberately small: `loka --lock` starts a lock process,
//! `loka --lock-now` is the entry point that process runs, `loka --check`
//! reports what this machine can do without asking for a password,
//! `loka --print-settings` prints the settings a lock screen would use without
//! needing a display, and `loka --test-auth` checks one password in the
//! terminal and says who answered.

#![deny(unsafe_op_in_unsafe_fn)]

pub mod auth;
pub mod elf;
pub mod guile;
pub mod locker;
pub mod logind;
pub mod policy;
pub mod report;
pub mod settings;
pub mod sources;
pub mod theme;
