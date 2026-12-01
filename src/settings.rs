// loka -- a lock screen and session authenticator written in Rust, GTK4 and
// GNU Guile Scheme
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! The lock screen's own settings: a Scheme file this program reads itself.
//!
//! A lock screen started by a shell can be handed the theme that shell drew;
//! a lock screen started by a keybinding or by logind reads its own Scheme.
//! This module is that second path, and it needs no other program: libguile
//! evaluates `$XDG_CONFIG_HOME/loka/settings.scm` (or `--config PATH`),
//! `(loka config)` resolves the options, and [`crate::theme::Theme::from_alist`]
//! turns them into the types the lock screen draws with.
//!
//! A settings file that is missing is not an error: the defaults are what a lock
//! screen with nothing configured draws.  A file that raises is reported by the
//! caller and the defaults are used, because locking must never be refused
//! because a colour is wrong.
//!
//! The scheme directories are the ones `(loka theme)` has always been found in;
//! `(loka config)` is installed beside it.

use std::fmt::Write;
use std::path::{Path, PathBuf};

use crate::guile::{Guile, SchemeValue};
use crate::theme::Theme;

/// The settings file a lock screen reads when no path is given.
pub fn default_config_path() -> PathBuf {
    config_directory().join("loka/settings.scm")
}

/// `$XDG_CONFIG_HOME`, or `~/.config` when it is unset.
pub fn config_directory() -> PathBuf {
    if let Some(directory) = std::env::var_os("XDG_CONFIG_HOME").filter(|value| !value.is_empty()) {
        return PathBuf::from(directory);
    }

    if let Some(home) = std::env::var_os("HOME").filter(|value| !value.is_empty()) {
        return PathBuf::from(home).join(".config");
    }

    PathBuf::from(".")
}

/// The directories `(loka config)` may live in, most specific first.
///
/// Only paths the user or the installer chose.  A relative directory and an
/// arbitrary build directory are attacker-writable in packaged builds; the
/// source-tree candidate is compiled in for debug builds only, so `cargo run`
/// works from a checkout without becoming a release-time load path.
pub fn scheme_paths() -> Vec<PathBuf> {
    let mut candidates = Vec::new();

    if let Some(directory) = std::env::var_os("LOKA_SCHEME_DIR").filter(|value| !value.is_empty()) {
        candidates.push(PathBuf::from(directory));
    }

    if let Ok(executable) = std::env::current_exe()
        && let Some(bin) = executable.parent()
        && let Some(prefix) = bin.parent()
    {
        candidates.push(prefix.join("share/guile/site/3.0"));
    }

    #[cfg(debug_assertions)]
    candidates.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("scheme"));

    candidates.push(PathBuf::from("/usr/share/guile/site/3.0"));

    let mut paths = Vec::new();

    for candidate in candidates {
        let directory = std::fs::canonicalize(&candidate).unwrap_or(candidate);

        if directory.is_dir() && !paths.contains(&directory) {
            paths.push(directory);
        }
    }

    paths
}

/// Where a [`Settings`] value came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// The settings file was read.
    File,
    /// There is no such file: the defaults are the settings.
    Absent,
    /// The file could not be read: the defaults are the settings, because a
    /// wrong colour must never keep a session unlocked.
    Unreadable,
}

/// The settings a settings file resolved, in the lock screen's own types.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// The file these settings came from, whether it existed or not.
    pub config: PathBuf,
    /// Whether that file was read.
    pub origin: Origin,
    pub theme: Theme,
}

impl Settings {
    /// The defaults, and the path they would have been read from.
    ///
    /// These are [`Theme::default`], which `tests/theme.rs` pins against the
    /// values `scheme/loka/theme.scm` starts with, so a missing file draws
    /// exactly what the installed module would have answered.
    pub fn defaults(config: impl Into<PathBuf>) -> Self {
        Self {
            config: config.into(),
            origin: Origin::Absent,
            theme: Theme::default(),
        }
    }

    /// The defaults, for a file that is there but could not be read.
    ///
    /// The caller has already reported why; a lock screen with default colours
    /// is still a lock screen.
    pub fn unreadable(config: impl Into<PathBuf>) -> Self {
        Self {
            config: config.into(),
            origin: Origin::Unreadable,
            theme: Theme::default(),
        }
    }

    /// The alist `(loka config)` answered, as the lock screen's own types.
    pub fn from_alist(config: PathBuf, entries: &[(String, SchemeValue)]) -> Self {
        Self {
            config,
            origin: Origin::File,
            theme: Theme::from_alist(entries),
        }
    }

    /// True when a settings file was actually read.
    pub fn loaded(&self) -> bool {
        self.origin == Origin::File
    }

    /// One line for `--check`.
    pub fn summary(&self) -> String {
        let mut summary = format!(
            "{} (surface {}, background {}, clock {} at {}px",
            self.source(),
            self.theme.surface.name(),
            self.theme.background,
            self.theme.clock_format,
            self.theme.clock_size
        );

        if !self.theme.background_image.is_empty() {
            summary.push_str(&format!(", wallpaper {}", self.theme.background_image));
        }

        if !self.theme.background_video.is_empty() {
            summary.push_str(&format!(", video {}", self.theme.background_video));
        }

        let mut widgets = Vec::new();

        if self.theme.music {
            widgets.push("music");
        }

        if self.theme.weather {
            widgets.push("weather");
        }

        if self.theme.battery {
            widgets.push("battery");
        }

        if !widgets.is_empty() {
            summary.push_str(&format!(", widgets {}", widgets.join("+")));
        }

        summary.push(')');

        summary
    }

    /// Every resolved key, one per line, for `--print-settings`.
    ///
    /// The keys are the ones a settings file names, so this is the file's own
    /// vocabulary rather than a Rust field name a user cannot write.
    pub fn text(&self) -> String {
        let mut text = String::new();
        let theme = &self.theme;

        let _ = writeln!(text, "loka {}", env!("CARGO_PKG_VERSION"));
        let _ = writeln!(text, "settings: {}", self.source());
        let _ = writeln!(text, "surface: {}", theme.surface.name());
        let _ = writeln!(text, "background: {}", theme.background);
        let _ = writeln!(text, "background-image: {}", shown(&theme.background_image));
        let _ = writeln!(text, "background-video: {}", shown(&theme.background_video));
        let _ = writeln!(text, "background-blur: {}", theme.background_blur);
        let _ = writeln!(text, "background-dim: {}", theme.background_dim);
        let _ = writeln!(text, "background-fit: {}", theme.background_fit.name());
        let _ = writeln!(text, "gradient-start: {}", shown(&theme.gradient_start));
        let _ = writeln!(text, "gradient-end: {}", shown(&theme.gradient_end));
        let _ = writeln!(text, "panel: {}", theme.panel);
        let _ = writeln!(text, "panel-border: {}", theme.panel_border);
        let _ = writeln!(text, "panel-border-width: {}", theme.panel_border_width);
        let _ = writeln!(text, "panel-shadow: {}", theme.panel_shadow);
        let _ = writeln!(text, "panel-halign: {}", theme.panel_halign.name());
        let _ = writeln!(text, "panel-valign: {}", theme.panel_valign.name());
        let _ = writeln!(text, "panel-margin: {}", theme.panel_margin);
        let _ = writeln!(text, "foreground: {}", theme.foreground);
        let _ = writeln!(text, "accent: {}", theme.accent);
        let _ = writeln!(text, "error-color: {}", theme.error_color);
        let _ = writeln!(text, "font-family: {}", shown(&theme.font_family));
        let _ = writeln!(text, "clock-format: {}", theme.clock_format);
        let _ = writeln!(text, "date-format: {}", theme.date_format);
        let _ = writeln!(text, "clock-size: {}", theme.clock_size);
        let _ = writeln!(text, "date-size: {}", theme.date_size);
        let _ = writeln!(text, "clock-weight: {}", theme.clock_weight);
        let _ = writeln!(text, "panel-radius: {}", theme.panel_radius);
        let _ = writeln!(text, "panel-padding: {}", theme.panel_padding);
        let _ = writeln!(text, "entry-width: {}", theme.entry_width);
        let _ = writeln!(
            text,
            "entry-placeholder: {}",
            shown(&theme.entry_placeholder)
        );
        let _ = writeln!(text, "entry-radius: {}", theme.entry_radius);
        let _ = writeln!(text, "entry-background: {}", theme.entry_background);
        let _ = writeln!(text, "entry-border: {}", theme.entry_border);
        let _ = writeln!(text, "show-date: {}", theme.show_date);
        let _ = writeln!(text, "show-prompt: {}", theme.show_prompt);
        let _ = writeln!(text, "show-unlock-button: {}", theme.show_unlock_button);
        let _ = writeln!(text, "fade-in: {}", theme.fade_in);
        let _ = writeln!(text, "fade-ms: {}", theme.fade_ms);
        let _ = writeln!(text, "hide-cursor: {}", theme.hide_cursor);
        let _ = writeln!(text, "prompt: {}", theme.prompt);
        let _ = writeln!(text, "message: {}", theme.locked_message);
        let _ = writeln!(text, "widget-background: {}", theme.widget_background);
        let _ = writeln!(text, "widget-border: {}", theme.widget_border);
        let _ = writeln!(text, "widget-radius: {}", theme.widget_radius);
        let _ = writeln!(text, "widget-padding: {}", theme.widget_padding);
        let _ = writeln!(text, "widget-margin: {}", theme.widget_margin);
        let _ = writeln!(text, "widget-size: {}", theme.widget_size);
        let _ = writeln!(text, "music: {}", theme.music);
        let _ = writeln!(text, "music-position: {}", theme.music_position.name());
        let _ = writeln!(text, "music-art: {}", theme.music_art);
        let _ = writeln!(text, "music-controls: {}", theme.music_controls);
        let _ = writeln!(text, "weather: {}", theme.weather);
        let _ = writeln!(text, "weather-position: {}", theme.weather_position.name());
        let _ = writeln!(text, "weather-location: {}", shown(&theme.weather_location));
        let _ = writeln!(text, "weather-units: {}", theme.weather_units.name());
        let _ = writeln!(text, "weather-refresh: {}", theme.weather_refresh);
        let _ = writeln!(text, "battery: {}", theme.battery);
        let _ = writeln!(text, "battery-position: {}", theme.battery_position.name());
        let _ = writeln!(
            text,
            "extra-css: {}",
            if theme.extra_css.is_empty() {
                "(empty)"
            } else {
                theme.extra_css.as_str()
            }
        );

        text
    }

    fn source(&self) -> String {
        match self.origin {
            Origin::File => self.config.display().to_string(),
            Origin::Absent => format!("{} (absent; the defaults)", self.config.display()),
            Origin::Unreadable => format!("{} (not read; the defaults)", self.config.display()),
        }
    }
}

/// A value for `--print-settings`: an empty optional string is named.
fn shown(value: &str) -> &str {
    if value.is_empty() { "(none)" } else { value }
}

/// Read `config`, or answer the defaults when there is no such file.
///
/// Guile is only started when there is a file to evaluate: a lock screen with
/// nothing configured must not depend on the Scheme runtime to know what it
/// looks like.
pub fn load(config: &Path) -> Result<Settings, String> {
    if !config.is_file() {
        return Ok(Settings::defaults(config));
    }

    let guile = Guile::init(&scheme_paths())
        .map_err(|error| format!("the Scheme runtime could not start: {error}"))?;

    guile
        .settings(config)
        .map_err(|error| format!("could not read the settings: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_config_path_is_under_the_config_directory() {
        let path = default_config_path();

        assert!(path.ends_with("loka/settings.scm"));
    }

    #[test]
    fn the_scheme_paths_never_include_the_working_directory() {
        for path in scheme_paths() {
            assert!(path.is_absolute(), "{} is relative", path.display());
        }
    }

    #[test]
    fn the_defaults_are_the_themes_defaults() {
        let settings = Settings::defaults("/nonexistent/settings.scm");

        assert_eq!(settings.theme, Theme::default());
        assert!(!settings.loaded());
        assert!(settings.summary().contains("absent"));
    }

    #[test]
    fn an_unreadable_file_says_so() {
        let settings = Settings::unreadable("/tmp/settings.scm");

        assert!(!settings.loaded());
        assert!(settings.summary().contains("not read"));
    }

    #[test]
    fn an_alist_overrides_only_the_keys_it_names() {
        let entries = vec![
            (
                "background".to_owned(),
                SchemeValue::Text("#101820".to_owned()),
            ),
            (
                "locked-message".to_owned(),
                SchemeValue::Text("Locked".to_owned()),
            ),
            ("future-option".to_owned(), SchemeValue::Integer(3)),
        ];
        let settings = Settings::from_alist(PathBuf::from("/tmp/settings.scm"), entries.as_slice());

        assert_eq!(settings.theme.background, "#101820");
        assert_eq!(settings.theme.panel, Theme::default().panel);
        assert_eq!(settings.theme.locked_message, "Locked");
        assert!(settings.text().contains("background: #101820"));
    }
}
