// hasp -- a lock screen and session authenticator written in Rust, GTK4 and
// GNU Guile Scheme
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! Hasp: the lock screen and session authenticator hasp used to carry.
//!
//! The crate owns everything a lock needs: the compositor-enforced surfaces
//! and their layer-shell fallback, the PAM conversation and its reviewed
//! helper fallback, the retry policy, the logind triggers, and the Scheme
//! theme that decides how the lock is drawn.
//!
//! ```
//! use hasp::policy::retry_delay_ms;
//!
//! assert_eq!(retry_delay_ms(0), 0);
//! assert_eq!(retry_delay_ms(1), 1_000);
//! ```
//!
//! The binary is deliberately small: `hasp --lock` starts a lock process,
//! `hasp --lock-now` is the entry point that process runs, and `hasp --check`
//! reports what this machine can do without asking for a password.

#![deny(unsafe_op_in_unsafe_fn)]

pub mod auth;
pub mod guile;
pub mod locker;
pub mod logind;
pub mod policy;
pub mod report;
pub mod sources;
pub mod theme;
