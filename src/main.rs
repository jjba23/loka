// hasp -- a lock screen and session authenticator written in Rust, GTK4 and
// GNU Guile Scheme
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use hasp::auth::{self, AuthOutcome};
use hasp::settings::{self, Settings};
use hasp::{locker, report};

const USAGE: &str = "\
hasp -- a Wayland lock screen, Rust and GNU Guile Scheme

Usage: hasp [OPTIONS]

Options:
  --lock          Start a lock screen for this session
  --lock-now      Present the lock screen in this process (internal; the lock
                  process is started with this, never by hand)
  --watch         Follow logind and lock when the session is left
  --config PATH   Read the settings file at PATH
                  (default: $XDG_CONFIG_HOME/hasp/settings.scm)
  --check         Print how this machine would lock and authenticate, then exit
  --print-settings  Print the settings a lock screen would use, then exit
  --test-auth     Type a password here and print which stack checked it
  --version, -v   Print the version and exit
  -h, --help      Print this help and exit

The settings are Scheme: ~/.config/hasp/settings.scm imports (hasp config) and
calls (hasp! ...), or names an option of its own.  The installed module carries
the defaults, and a missing or broken file is reported and the defaults used:
a colour is never a reason to leave a session unlocked.
HASP_SCHEME_DIR overrides the module directory, HASP_PAM_LIB names the libpam to
load, HASP_LOCK_STRICT=1 refuses the unix_chkpwd fallback, HASP_LOCK_FAIL_CLOSED=1
refuses to lock at all when no password can be checked, and HASP_BIN names the
binary `--lock' should start.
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
    let mut print_settings = false;
    let mut test_auth = false;
    let mut config: Option<PathBuf> = None;

    let mut arguments = std::env::args().skip(1);

    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--config" => {
                let Some(path) = arguments.next() else {
                    return Err("--config needs a path; try --help".to_owned());
                };

                config = Some(PathBuf::from(path));
            }
            "--lock" | "lock" => lock = true,
            "--lock-now" | "lock-now" => lock_now = true,
            "--watch" | "watch" => watch = true,
            "--check" | "check" => check = true,
            "--print-settings" | "print-settings" => print_settings = true,
            "--test-auth" | "test-auth" => test_auth = true,
            "--version" | "-v" | "-V" => {
                println!("hasp {}", env!("CARGO_PKG_VERSION"));

                return Ok(ExitCode::SUCCESS);
            }
            "-h" | "--help" => {
                print!("{USAGE}");

                return Ok(ExitCode::SUCCESS);
            }
            other => {
                if let Some(path) = other.strip_prefix("--config=") {
                    config = Some(PathBuf::from(path));
                } else {
                    return Err(format!("unknown argument {other:?}; try --help"));
                }
            }
        }
    }

    let config = config.unwrap_or_else(settings::default_config_path);

    if check {
        print!("{}", report::text(&config));

        return Ok(ExitCode::SUCCESS);
    }

    // The resolved settings, without a display and without a lock: the one way
    // to check what a settings file really means on a machine with no session.
    if print_settings {
        print!("{}", resolved(&config).text());

        return Ok(ExitCode::SUCCESS);
    }

    if test_auth {
        return test_auth_command();
    }

    // The lock process started by `--lock` re-enters here.  Running the lock
    // in the caller would block whichever shell asked for it.
    if lock_now {
        return Ok(locker::run(resolved(&config)).into());
    }

    if watch {
        locker::use_config(config);

        return Ok(locker::watch().into());
    }

    if lock {
        locker::use_config(config);
        locker::lock();

        return Ok(ExitCode::SUCCESS);
    }

    print!("{USAGE}");

    Ok(ExitCode::FAILURE)
}

/// The settings a lock screen works from: the file's, or the defaults when it
/// cannot be read.
///
/// Locking is never refused because a settings file is wrong.  The error is
/// reported on stderr, and the screen comes up with colours that work.
fn resolved(config: &Path) -> Settings {
    match settings::load(config) {
        Ok(settings) => settings,
        Err(error) => {
            eprintln!("hasp: {error}; using the defaults");

            Settings::unreadable(config)
        }
    }
}

/// `hasp --test-auth`: check one password here, in the terminal.
///
/// A lock screen cannot explain itself, so this is what a user runs when the
/// password they know is right is refused: it prints the path the lock would
/// use, asks for the password without echoing it, and names the answer.
fn test_auth_command() -> Result<ExitCode, String> {
    let capability = auth::capability();

    println!("authentication: {}", capability.summary());

    for note in auth::notes() {
        println!("tried: {note}");
    }

    if !capability.checks_passwords() {
        match auth::blocker() {
            Some(reason) => {
                println!("this machine cannot check a password, and hasp will not lock: {reason}")
            }
            None => println!(
                "this machine cannot check a password; the lock screen unlocks without one"
            ),
        }

        return Ok(ExitCode::SUCCESS);
    }

    println!();

    let mut secret = read_password("password: ")?.into_bytes();
    let outcome = auth::authenticate(&mut secret);

    // The same wipe the lock screen does, whatever the answer was.
    auth::wipe(&mut secret);

    match outcome {
        AuthOutcome::Ok => {
            println!("accepted: this machine can check your password");

            Ok(ExitCode::SUCCESS)
        }
        AuthOutcome::Denied => {
            println!(
                "refused: the stack checked the password and said no (a wrong password, a \
                 locked or expired account, or too many attempts)"
            );

            Ok(ExitCode::FAILURE)
        }
        AuthOutcome::Unavailable => {
            println!(
                "not checked: the stack could not reach the credential store, so the lock \
                 screen would unlock without a password"
            );

            Ok(ExitCode::FAILURE)
        }
    }
}

/// Reads a password from the terminal, with echo off when there is one.
fn read_password(prompt: &str) -> Result<String, String> {
    let interactive = unsafe { libc::isatty(libc::STDIN_FILENO) } == 1;
    let mut original: libc::termios = unsafe { std::mem::zeroed() };
    let restore = interactive && unsafe { libc::tcgetattr(libc::STDIN_FILENO, &mut original) } == 0;

    if restore {
        let mut quiet = original;

        quiet.c_lflag &= !libc::ECHO;
        unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSAFLUSH, &quiet) };
    }

    print!("{prompt}");

    if let Err(error) = std::io::stdout().flush() {
        // A closed stdout is not a reason to lose the password read.
        let _ = error;
    }

    let mut line = String::new();
    let read = std::io::stdin().lock().read_line(&mut line);

    if restore {
        unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSAFLUSH, &original) };
        // The owner's Enter was not echoed either.
        println!();
    }

    read.map_err(|error| format!("could not read the password: {error}"))?;

    Ok(line.trim_end_matches(['\r', '\n']).to_owned())
}
