// loka -- a lock screen and session authenticator written in Rust, GTK4 and
// GNU Guile Scheme
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use loka::auth::{self, AuthOutcome};
use loka::compliance;
use loka::settings::{self, Settings};
use loka::{locker, report};

const USAGE: &str = "\
loka -- a Wayland lock screen, Rust and GNU Guile Scheme

Usage: loka [OPTIONS]

Options:
  --lock          Start a lock screen for this session
  --lock-now      Present the lock screen in this process (internal; the lock
                  process is started with this, never by hand)
  --watch         Follow logind and lock when the session is left
  --config PATH   Read the settings file at PATH
                  (default: $XDG_CONFIG_HOME/loka/settings.scm)
  --set-background PATH
                  Use an image, video or animated GIF as the lock screen
                  background: append the right setting to the settings file,
                  then print how to preview it.  A leading `~' is expanded;
                  the saved path is absolute.  Repeated runs append, and the
                  last background form wins
  --check         Print how this machine would lock and authenticate, then exit
  --compliance    Print the security compliance matrix, then exit 0 when this
                  machine may be locked and 1 when it may not
  --print-settings  Print the settings a lock screen would use, then exit
  --preview       Draw the lock surface in an ordinary window: a theme preview
                  that never locks, never covers the session and never asks
                  for a password
  --test-auth     Type a password here and print which stack checked it
  --version, -v   Print the version and exit
  -h, --help      Print this help and exit

The settings are Scheme: ~/.config/loka/settings.scm imports (loka config) and
calls (loka! ...), or names an option of its own.  The installed module carries
the defaults, and a missing or broken file is reported and the defaults used:
a colour is never a reason to leave a session unlocked.
LOKA_SCHEME_DIR overrides the module directory, LOKA_PAM_LIB names the libpam to
load, LOKA_LOCK_STRICT=1 refuses the unix_chkpwd fallback,
LOKA_LOCK_COMPLIANCE=compat accepts the layer-shell overlay when the compositor
has no ext-session-lock-v1 (every other control stays required), and LOKA_BIN
names the binary `--lock' should start.  A machine that fails a required
control is never locked: the session is left as it is and the reason is logged.
";

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(message) => {
            eprintln!("loka: {message}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<ExitCode, String> {
    let mut lock = false;
    let mut lock_now = false;
    let mut watch = false;
    let mut check = false;
    let mut compliance = false;
    let mut print_settings = false;
    let mut preview = false;
    let mut test_auth = false;
    let mut set_background: Option<PathBuf> = None;
    let mut config: Option<PathBuf> = None;

    let mut arguments = std::env::args_os().skip(1);

    while let Some(argument) = arguments.next() {
        let Some(argument_text) = argument.to_str() else {
            return Err(format!(
                "argument {argument:?} is not valid UTF-8; try --help"
            ));
        };

        match argument_text {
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
            "--compliance" | "compliance" => compliance = true,
            "--print-settings" | "print-settings" => print_settings = true,
            "--preview" | "preview" => preview = true,
            "--test-auth" | "test-auth" => test_auth = true,
            "--set-background" => {
                let Some(path) = arguments.next() else {
                    return Err("--set-background needs a path; try --help".to_owned());
                };

                set_background = Some(PathBuf::from(path));
            }
            "--version" | "-v" | "-V" => {
                println!("loka {}", env!("CARGO_PKG_VERSION"));

                return Ok(ExitCode::SUCCESS);
            }
            "-h" | "--help" => {
                print!("{USAGE}");

                return Ok(ExitCode::SUCCESS);
            }
            other => {
                if let Some(path) = other.strip_prefix("--config=") {
                    config = Some(PathBuf::from(path));
                } else if let Some(path) = other.strip_prefix("--set-background=") {
                    set_background = Some(PathBuf::from(path));
                } else {
                    return Err(format!("unknown argument {other:?}; try --help"));
                }
            }
        }
    }

    let config = config.unwrap_or_else(settings::default_config_path);

    // The setup helper is deliberately before every display and Scheme path:
    // it writes one form and exits, so it works over SSH and on a machine with
    // no compositor.
    if let Some(source) = set_background {
        let applied = loka::background::set(&config, &source)?;
        let config = shell_quote(&applied.config);

        println!(
            "background {} set in {}: {}",
            applied.kind.name(),
            applied.config.display(),
            applied.source.display()
        );
        println!(
            "run `loka --preview --config {config}` to see it, or `loka --lock --config {config}` to use it."
        );

        return Ok(ExitCode::SUCCESS);
    }

    if check {
        print!("{}", report::text(&config));

        return Ok(ExitCode::SUCCESS);
    }

    // The gate on its own: the matrix, then the one decision it makes, with an
    // exit status a script can read.  Never asks for a password, never locks.
    if compliance {
        locker::init_for_report();

        let matrix = compliance::check();

        print!("{}", matrix.text());

        // The matrix ends with the decision; the exit status is the
        // machine-readable half of it.
        return Ok(if matrix.is_compliant() {
            ExitCode::SUCCESS
        } else {
            ExitCode::from(1)
        });
    }

    // The resolved settings, without a display and without a lock: the one way
    // to check what a settings file really means on a machine with no session.
    if print_settings {
        print!("{}", resolved(&config).text());

        return Ok(ExitCode::SUCCESS);
    }

    if preview {
        return Ok(locker::preview(resolved(&config)).into());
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

/// A path safe to paste after a shell command.
fn shell_quote(path: &Path) -> String {
    let mut quoted = String::from("'");

    for character in path.to_string_lossy().chars() {
        if character == '\'' {
            quoted.push_str("'\\''");
        } else {
            quoted.push(character);
        }
    }

    quoted.push('\'');

    quoted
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
            eprintln!("loka: {error}; using the defaults");

            Settings::unreadable(config)
        }
    }
}

/// `loka --test-auth`: check one password here, in the terminal.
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
        println!(
            "this machine cannot check a password, so loka will not lock: {}",
            capability.summary()
        );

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
                "not checked: the stack could not reach the credential store, so loka will \
                 not take a lock"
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
