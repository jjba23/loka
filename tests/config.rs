// loka -- a lock screen and session authenticator written in Rust, GTK4 and
// GNU Guile Scheme
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! The lock screen's own Scheme settings, read without a shell and without a
//! display: the language `(loka config)` builds, the types it resolves to, and
//! the errors a broken file produces.
//!
//! libtest runs a `#[test]` on a worker thread; Guile's GC signal delivery
//! needs the process main thread.  This test binary therefore has its own main
//! and no libtest harness, and one `Guile` handle serves every check.

use std::path::Path;

use loka::guile::Guile;
use loka::settings::{self, Settings};
use loka::theme::Theme;

fn write(directory: &Path, body: &str) -> std::path::PathBuf {
    let path = directory.join("settings.scm");

    std::fs::write(&path, body).expect("write the settings file");

    path
}

/// A complete settings file: every message, colour, format, size and the CSS a
/// lock screen draws with.
fn a_complete_file_sets_every_key(guile: &Guile, directory: &Path) {
    let config = write(
        directory,
        r##"
(use-modules (loka config))

(loka! #:message "Locked by loka"
       #:prompt "Enter the passphrase"
       #:background "#07090d"
       #:panel "#12161d"
       #:foreground "#e8ecf5"
       #:error-color "#ffb4b4"
       #:clock-format "%H:%M:%S"
       #:date-format "%d %B"
       #:clock-size 88
       #:date-size 20
       #:panel-radius 24
       #:panel-padding 40
       #:entry-width 420
       #:extra-css ".loka-lock-clock { letter-spacing: 2px; }")
"##,
    );
    let resolved = guile.settings(&config).expect("the settings are read");
    let theme = &resolved.theme;

    assert_eq!(resolved.config, config);
    assert!(resolved.loaded());
    assert_eq!(theme.locked_message, "Locked by loka");
    assert_eq!(theme.prompt, "Enter the passphrase");
    assert_eq!(theme.background, "#07090d");
    assert_eq!(theme.panel, "#12161d");
    assert_eq!(theme.foreground, "#e8ecf5");
    assert_eq!(theme.error_color, "#ffb4b4");
    assert_eq!(theme.clock_format, "%H:%M:%S");
    assert_eq!(theme.date_format, "%d %B");
    assert_eq!(theme.clock_size, 88);
    assert_eq!(theme.date_size, 20);
    assert_eq!(theme.panel_radius, 24);
    assert_eq!(theme.panel_padding, 40);
    assert_eq!(theme.entry_width, 420);
    assert_eq!(theme.extra_css, ".loka-lock-clock { letter-spacing: 2px; }");

    // The stylesheet the lock screen installs carries the file's values.
    let css = theme.css();

    assert!(css.contains("background-color: #07090d;"));
    assert!(css.contains("font-size: 88px;"));
    assert!(css.contains("letter-spacing: 2px;"));

    // `--print-settings` reports the file's own vocabulary, resolved.
    let text = resolved.text();

    assert!(text.contains("background: #07090d"));
    assert!(text.contains("message: Locked by loka"));
    assert!(text.contains("clock-size: 88"));
    assert!(text.contains("settings: "));
}

/// No file is not an error, and it is not a Guile start either: a lock screen
/// with nothing configured draws the defaults.
fn a_missing_file_yields_the_defaults() {
    let absent = Path::new("/nonexistent/loka/settings.scm");
    let resolved = settings::load(absent).expect("a missing file is not an error");

    assert_eq!(resolved.theme, Theme::default());
    assert!(!resolved.loaded());
    assert!(resolved.summary().contains("absent"));
}

/// A file that raises is an error, and the defaults are still what a lock
/// screen would draw: locking is never refused because a colour is wrong.
fn a_broken_file_is_an_error_with_defaults_still_available(guile: &Guile, directory: &Path) {
    let broken = write(directory, "(use-modules (loka config)) (loka! #:background");
    let error = guile
        .settings(&broken)
        .expect_err("a broken settings file must not be accepted");

    assert!(
        format!("{error}").contains("Scheme raised an exception"),
        "{error}"
    );

    // What the caller falls back to.
    assert_eq!(Settings::defaults(&broken).theme, Theme::default());

    // The runtime survived the caught exception, and the broken file left no
    // half-applied setting behind: the next read starts from the defaults.
    let after = write(
        directory,
        "(use-modules (loka config)) (loka! #:prompt \"Again\")",
    );
    let resolved = guile
        .settings(&after)
        .expect("a good file after a broken one");

    assert_eq!(resolved.theme.prompt, "Again");
    assert_eq!(resolved.theme.background, Theme::default().background);
}

/// An option the settings language does not know is ignored, not refused, and
/// `#f` means "keep the default".
fn unknown_keys_and_unset_values_are_ignored(guile: &Guile, directory: &Path) {
    let extended = write(
        directory,
        r#"
(use-modules (loka config))
(loka! #:prompt "Enter your password"
       #:background #f
       #:future-option 1
       #:future-list '(a b))
"#,
    );
    let theme = guile
        .settings(&extended)
        .expect("an unknown option is ignored")
        .theme;

    assert_eq!(theme.prompt, "Enter your password");
    // `#:background #f` is "unset", so the default stays.
    assert_eq!(theme.background, Theme::default().background);
    assert_eq!(theme.panel, Theme::default().panel);
}

/// The passwordless screen is gone, and so is the key that described it.  A
/// settings file that still names it loads like any other unknown option --
/// ignored, never an error, and never a promise that a lock lets anyone in.
fn the_removed_unavailable_message_key_is_ignored(guile: &Guile, directory: &Path) {
    let config = write(
        directory,
        r#"
(use-modules (loka config))
(loka! #:unavailable-message "Press Enter to unlock."
       #:prompt "Enter your password")
"#,
    );
    let resolved = guile
        .settings(&config)
        .expect("a file naming a removed key still loads");

    assert!(resolved.loaded());
    assert_eq!(resolved.theme.prompt, "Enter your password");
    assert_eq!(
        resolved.theme.locked_message,
        Theme::default().locked_message
    );
}

/// The theme module is still the language's floor: a file that names it
/// directly, as `configure-lock!' always allowed, resolves the same way.
fn a_file_written_against_the_theme_module_still_works(guile: &Guile, directory: &Path) {
    let config = write(
        directory,
        r##"
(use-modules (loka theme))
(configure-lock! #:background "#101820" #:clock-size 96)
"##,
    );
    let theme = guile
        .settings(&config)
        .expect("the theme module is read")
        .theme;

    assert_eq!(theme.background, "#101820");
    assert_eq!(theme.clock_size, 96);
    assert_eq!(theme.prompt, Theme::default().prompt);
}

fn main() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let guile = Guile::init(&settings::scheme_paths()).expect("Guile starts");

    a_complete_file_sets_every_key(&guile, directory.path());
    a_missing_file_yields_the_defaults();
    a_broken_file_is_an_error_with_defaults_still_available(&guile, directory.path());
    unknown_keys_and_unset_values_are_ignored(&guile, directory.path());
    the_removed_unavailable_message_key_is_ignored(&guile, directory.path());
    a_file_written_against_the_theme_module_still_works(&guile, directory.path());

    println!("loka config: ok");
}
