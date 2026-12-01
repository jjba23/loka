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

/// A surface preset paints a palette, and colours named beside it win --
/// whichever order the keywords appear in.  A video path is a video, not an
/// image, and a white veil is not needed to see the difference.
fn surface_presets_and_video_backgrounds_resolve(guile: &Guile, directory: &Path) {
    let preset = write(
        directory,
        r##"
(use-modules (loka config))

(loka! #:surface "Solid"
       #:background-video "~/Videos/rain.webm"
       #:background-blur 24)
"##,
    );
    let resolved = guile.settings(&preset).expect("the preset is read");
    let theme = &resolved.theme;

    assert_eq!(theme.surface, loka::theme::SurfaceStyle::Solid);
    assert_eq!(theme.background_video, "~/Videos/rain.webm");
    assert_eq!(theme.panel, "#181b22");
    assert_eq!(theme.widget_background, "#14181f");
    assert_eq!(theme.background_blur, 24);
    assert!(resolved.text().contains("surface: solid"));
    assert!(
        resolved
            .text()
            .contains("background-video: ~/Videos/rain.webm")
    );

    // The explicit panel and widget colours are not lost because the preset
    // was named in the same call, nor because of keyword order.
    let explicit = write(
        directory,
        r##"
(use-modules (loka config))

(loka! #:panel "#123456"
       #:widget-background "#234567"
       #:surface 'solid)
"##,
    );
    let theme = guile
        .settings(&explicit)
        .expect("explicit colours with a preset")
        .theme;

    assert_eq!(theme.surface, loka::theme::SurfaceStyle::Solid);
    assert_eq!(theme.panel, "#123456");
    assert_eq!(theme.widget_background, "#234567");
    // Colours the preset owns and the file did not override stay solid.
    assert_eq!(theme.panel_border, "rgba(255, 255, 255, 0.08)");
}

/// The setup helper writes forms that switch backgrounds: an image clears a
/// video, a video leaves the image as a fallback, and the file still evaluates.
fn set_background_switches_between_image_and_video(guile: &Guile, directory: &Path) {
    let config = directory.join("set-background.scm");
    let picture = directory.join("wall.png");
    let video = directory.join("rain.mp4");

    std::fs::write(&picture, b"not decoded by this test").expect("picture");
    std::fs::write(&video, b"not decoded by this test").expect("video");

    let image = loka::background::set(&config, &picture).expect("set image");

    assert_eq!(image.kind, loka::background::Kind::Image);

    let theme = guile
        .settings(&config)
        .expect("read the image settings")
        .theme;

    assert_eq!(
        theme.background_image,
        picture.to_string_lossy().into_owned()
    );
    assert!(theme.background_video.is_empty());

    let video = loka::background::set(&config, &video).expect("set video");

    assert_eq!(video.kind, loka::background::Kind::Video);

    let theme = guile
        .settings(&config)
        .expect("read the video settings")
        .theme;

    assert_eq!(
        theme.background_video,
        video.source.to_string_lossy().into_owned()
    );
    // The image is the fallback while the video plays; it is not discarded.
    assert_eq!(
        theme.background_image,
        picture.to_string_lossy().into_owned()
    );

    // And back again: an image after a video must be the one that is drawn.
    loka::background::set(&config, &picture).expect("set image again");

    let theme = guile
        .settings(&config)
        .expect("read the image settings again")
        .theme;

    assert_eq!(
        theme.background_image,
        picture.to_string_lossy().into_owned()
    );
    assert!(theme.background_video.is_empty());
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

/// The visual refresh and the mini widgets: colours with alpha, a wallpaper,
/// alignment, typography, and booleans that can be turned off as well as on.
fn the_visual_and_widget_keys_resolve(guile: &Guile, directory: &Path) {
    let config = write(
        directory,
        r##"
(use-modules (loka config))

(loka! #:background-image "~/Pictures/wall.png"
       #:background-blur 48
       #:background-dim 0
       #:background-fit 'contain
       #:gradient-start "#101020"
       #:gradient-end "#302030"
       #:panel "rgba(10, 12, 16, 0.50)"
       #:panel-border "rgba(255, 255, 255, 0.20)"
       #:panel-border-width 0
       #:panel-shadow #f
       #:panel-halign 'start
       #:panel-valign 'end
       #:panel-margin 120
       #:font-family "Inter Display"
       #:accent "#abcdef"
       #:clock-weight 250
       #:entry-placeholder "Password"
       #:entry-radius 18
       #:entry-background "rgba(5, 6, 7, 0.40)"
       #:entry-border "rgba(255, 255, 255, 0.30)"
       #:show-date #f
       #:show-prompt #f
       #:show-unlock-button #f
       #:fade-in #f
       #:fade-ms 700
       #:hide-cursor #f
       #:widget-background "rgba(9, 9, 9, 0.50)"
       #:widget-border "rgba(255, 255, 255, 0.25)"
       #:widget-radius 22
       #:widget-padding 18
       #:widget-margin 44
       #:widget-size 15
       #:music #t
       #:music-art #f
       #:music-controls #f
       #:music-position 'bottom-left
       #:weather #t
       #:weather-location "Oslo"
       #:weather-units 'imperial
       #:weather-refresh 120
       #:battery #t
       #:battery-position "top-center")
"##,
    );
    let resolved = guile
        .settings(&config)
        .expect("the visual settings are read");
    let theme = &resolved.theme;

    assert_eq!(theme.background_image, "~/Pictures/wall.png");
    assert_eq!(theme.background_blur, 48);
    assert_eq!(theme.background_dim, 0);
    assert_eq!(theme.background_fit, loka::theme::BackgroundFit::Contain);
    assert_eq!(theme.gradient_start, "#101020");
    assert_eq!(theme.gradient_end, "#302030");
    assert_eq!(theme.panel, "rgba(10, 12, 16, 0.50)");
    assert_eq!(theme.panel_border_width, 0);
    assert!(!theme.panel_shadow);
    assert_eq!(theme.panel_halign, loka::theme::Anchor::Start);
    assert_eq!(theme.panel_valign, loka::theme::Anchor::End);
    assert_eq!(theme.panel_margin, 120);
    assert_eq!(theme.font_family, "Inter Display");
    assert_eq!(theme.accent, "#abcdef");
    assert_eq!(theme.clock_weight, 250);
    assert_eq!(theme.entry_placeholder, "Password");
    assert_eq!(theme.entry_radius, 18);
    assert_eq!(theme.entry_background, "rgba(5, 6, 7, 0.40)");
    assert!(!theme.show_date);
    assert!(!theme.show_prompt);
    assert!(!theme.show_unlock_button);
    assert!(!theme.fade_in);
    assert_eq!(theme.fade_ms, 700);
    assert!(!theme.hide_cursor);
    assert_eq!(theme.widget_background, "rgba(9, 9, 9, 0.50)");
    assert_eq!(theme.widget_radius, 22);
    assert_eq!(theme.widget_padding, 18);
    assert_eq!(theme.widget_margin, 44);
    assert_eq!(theme.widget_size, 15);
    assert!(theme.music);
    assert!(!theme.music_art);
    assert!(!theme.music_controls);
    assert_eq!(theme.music_position, loka::theme::Position::BottomLeft);
    assert!(theme.weather);
    assert_eq!(theme.weather_location, "Oslo");
    assert_eq!(theme.weather_units, loka::theme::WeatherUnits::Imperial);
    assert_eq!(theme.weather_refresh, 120);
    assert!(theme.battery);
    assert_eq!(theme.battery_position, loka::theme::Position::TopCenter);

    let css = theme.css();

    assert!(css.contains("linear-gradient(135deg, #101020, #302030)"));
    assert!(css.contains("font-family: \"Inter Display\";"));
    assert!(css.contains(".loka-lock-entry {\n    font-family: \"Inter Display\";"));
    assert!(css.contains("border: 0px solid rgba(255, 255, 255, 0.20);"));
    assert!(!css.contains("0 24px 70px"));
    assert!(css.contains(".loka-lock-weather-temp"));

    let text = resolved.text();

    assert!(text.contains("music: true"));
    assert!(text.contains("fade-in: false"));
    assert!(text.contains("weather-location: Oslo"));
    assert!(text.contains("background-fit: contain"));
    assert!(text.contains("music-position: bottom-left"));
    assert!(text.contains("battery-position: top-center"));

    let summary = resolved.summary();

    assert!(summary.contains("wallpaper ~/Pictures/wall.png"));
    assert!(summary.contains("widgets music+weather+battery"));
}

fn main() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let guile = Guile::init(&settings::scheme_paths()).expect("Guile starts");

    a_complete_file_sets_every_key(&guile, directory.path());
    the_visual_and_widget_keys_resolve(&guile, directory.path());
    surface_presets_and_video_backgrounds_resolve(&guile, directory.path());
    set_background_switches_between_image_and_video(&guile, directory.path());
    a_missing_file_yields_the_defaults();
    a_broken_file_is_an_error_with_defaults_still_available(&guile, directory.path());
    unknown_keys_and_unset_values_are_ignored(&guile, directory.path());
    the_removed_unavailable_message_key_is_ignored(&guile, directory.path());
    a_file_written_against_the_theme_module_still_works(&guile, directory.path());

    println!("loka config: ok");
}
