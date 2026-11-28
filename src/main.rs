// hasp -- a lock screen and session authenticator written in Rust, GTK4 and
// GNU Guile Scheme
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

use std::process::ExitCode;

use hasp::{locker, report};

const USAGE: &str = "\
hasp -- a Wayland lock screen, Rust and GNU Guile Scheme

Usage: hasp [OPTIONS]

Options:
  --lock          Start a lock screen for this session
  --lock-now      Present the lock screen in this process (internal; the lock
                  process is started with this, never by hand)
  --watch         Follow logind and lock when the session is left
  --check         Print how this machine would lock and authenticate, then exit
  --version, -v   Print the version and exit
  -h, --help      Print this help and exit

The theme is Scheme: ~/.config/hasp/theme.scm, or the installed
(hasp theme) module for its defaults.  HASP_SCHEME_DIR overrides the module
directory, HASP_LOCK_STRICT=1 refuses the unix_chkpwd fallback, and HASP_BIN
names the binary `--lock' should start.
";

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(message) => {
            eprintln!("hasp: {message}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<ExitCode, String> {
    let mut lock = false;
    let mut lock_now = false;
    let mut watch = false;
    let mut check = false;

    for argument in std::env::args().skip(1) {
        match argument.as_str() {
            "--lock" | "lock" => lock = true,
            "--lock-now" | "lock-now" => lock_now = true,
            "--watch" | "watch" => watch = true,
            "--check" | "check" => check = true,
            "--version" | "-v" | "-V" => {
                println!("hasp {}", env!("CARGO_PKG_VERSION"));

                return Ok(ExitCode::SUCCESS);
            }
            "-h" | "--help" => {
                print!("{USAGE}");

                return Ok(ExitCode::SUCCESS);
            }
            other => return Err(format!("unknown argument {other:?}; try --help")),
        }
    }

    if check {
        print!("{}", report::text());

        return Ok(ExitCode::SUCCESS);
    }

    // The lock process started by `--lock` re-enters here.  Running the lock
    // in the caller would block whichever shell asked for it.
    if lock_now {
        return Ok(locker::run().into());
    }

    if watch {
        return Ok(locker::watch().into());
    }

    if lock {
        locker::lock();

        return Ok(ExitCode::SUCCESS);
    }

    print!("{USAGE}");

    Ok(ExitCode::FAILURE)
}
