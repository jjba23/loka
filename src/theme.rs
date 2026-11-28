// hasp -- a lock screen and session authenticator written in Rust, GTK4 and
// GNU Guile Scheme
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! The lock's look, as Scheme hands it over.
//!
//! The defaults in [`Theme::default`] are the same values
//! `scheme/hasp/theme.scm` starts with; the Scheme module is the authority and
//! the Rust copy is what a machine without a readable module still draws.  A
//! test pins the two together, so a default changed on one side cannot drift
//! silently on the other.
//!
//! A user's `~/.config/hasp/theme.scm` is evaluated inside `(hasp theme)` and
//! calls `configure-lock!`; only the keys it names change.

use std::path::PathBuf;

use crate::guile::{Guile, SchemeValue};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Theme {
    /// The colour behind every monitor's lock surface.
    pub background: String,
    /// The colour of the centred panel.
    pub panel: String,
    /// Text colour for the clock, date, prompt and messages.
    pub foreground: String,
    /// The colour of "Incorrect password." and the other refusals.
    pub error_color: String,
    /// A `strftime(3)` format for the clock.
    pub clock_format: String,
    /// A `strftime(3)` format for the date under the clock.
    pub date_format: String,
    pub clock_size: u32,
    pub date_size: u32,
    pub panel_radius: u32,
    pub panel_padding: u32,
    /// The password entry's minimum width.
    pub entry_width: u32,
    /// The line above the password entry on the primary monitor.
    pub prompt: String,
    /// The line every other monitor shows.
    pub locked_message: String,
    /// The line a lock that cannot check a password shows instead of the
    /// password entry, so its owner knows the screen still lets them back in.
    pub unavailable_message: String,
    /// CSS appended after the generated rules, for what the keys do not name.
    pub extra_css: String,
}

impl Default for Theme {
    fn default() -> Self {
        Self {
            background: "#0c0e12".to_owned(),
            panel: "#181b22".to_owned(),
            foreground: "#eef1f7".to_owned(),
            error_color: "#ff8f8f".to_owned(),
            clock_format: "%H:%M".to_owned(),
            date_format: "%A, %d %B".to_owned(),
            clock_size: 64,
            date_size: 18,
            panel_radius: 18,
            panel_padding: 32,
            entry_width: 320,
            prompt: "Enter your password".to_owned(),
            locked_message: "Locked".to_owned(),
            unavailable_message:
                "Authentication is unavailable on this machine. Press Enter or click Unlock."
                    .to_owned(),
            extra_css: String::new(),
        }
    }
}

impl Theme {
    /// Apply the alist `(lock-theme)` returned.  Unknown keys are ignored so a
    /// newer Scheme module can carry keys an older Rust side does not know.
    pub fn from_alist(entries: &[(String, SchemeValue)]) -> Self {
        let mut theme = Self::default();

        for (key, value) in entries {
            match (key.as_str(), value) {
                ("background", SchemeValue::Text(value)) if !value.is_empty() => {
                    theme.background = value.clone();
                }
                ("panel", SchemeValue::Text(value)) if !value.is_empty() => {
                    theme.panel = value.clone();
                }
                ("foreground", SchemeValue::Text(value)) if !value.is_empty() => {
                    theme.foreground = value.clone();
                }
                ("error-color", SchemeValue::Text(value)) if !value.is_empty() => {
                    theme.error_color = value.clone();
                }
                ("clock-format", SchemeValue::Text(value)) if !value.is_empty() => {
                    theme.clock_format = value.clone();
                }
                ("date-format", SchemeValue::Text(value)) if !value.is_empty() => {
                    theme.date_format = value.clone();
                }
                ("prompt", SchemeValue::Text(value)) => theme.prompt = value.clone(),
                ("locked-message", SchemeValue::Text(value)) => {
                    theme.locked_message = value.clone()
                }
                ("unavailable-message", SchemeValue::Text(value)) => {
                    theme.unavailable_message = value.clone()
                }
                ("extra-css", SchemeValue::Text(value)) => theme.extra_css = value.clone(),
                ("clock-size", SchemeValue::Integer(value)) => {
                    theme.clock_size = pixels(*value, 12, 240);
                }
                ("date-size", SchemeValue::Integer(value)) => {
                    theme.date_size = pixels(*value, 8, 96);
                }
                ("panel-radius", SchemeValue::Integer(value)) => {
                    theme.panel_radius = pixels(*value, 0, 96);
                }
                ("panel-padding", SchemeValue::Integer(value)) => {
                    theme.panel_padding = pixels(*value, 0, 128);
                }
                ("entry-width", SchemeValue::Integer(value)) => {
                    theme.entry_width = pixels(*value, 160, 1600);
                }
                _ => {}
            }
        }

        theme
    }

    /// The stylesheet the lock surfaces are drawn with.
    pub fn css(&self) -> String {
        format!(
            "\
.hasp-lock-background {{
    background-color: {background};
}}
.hasp-lock-panel {{
    padding: {padding}px;
    border-radius: {radius}px;
    background-color: {panel};
}}
.hasp-lock-clock {{
    font-size: {clock_size}px;
    font-weight: 300;
    color: {foreground};
}}
.hasp-lock-date {{
    font-size: {date_size}px;
    color: {foreground};
    opacity: 0.72;
}}
.hasp-lock-message {{
    margin-top: 8px;
    color: {foreground};
    opacity: 0.82;
}}
.hasp-lock-error {{
    color: {error};
    min-height: 24px;
}}
.hasp-lock-unavailable {{
    color: {error};
}}
{extra}",
            background = self.background,
            panel = self.panel,
            foreground = self.foreground,
            error = self.error_color,
            clock_size = self.clock_size,
            date_size = self.date_size,
            padding = self.panel_padding,
            radius = self.panel_radius,
            extra = self.extra_css,
        )
    }
}

fn pixels(value: i64, minimum: u32, maximum: u32) -> u32 {
    value.clamp(i64::from(minimum), i64::from(maximum)) as u32
}

/// The directories `(hasp theme)` may live in, most specific first.
///
/// Only paths the user or the installer chose.  A relative directory and an
/// arbitrary build directory are attacker-writable in packaged builds; the
/// source-tree candidate is compiled in for debug builds only, so `cargo run`
/// works from a checkout without becoming a release-time load path.
pub fn scheme_paths() -> Vec<PathBuf> {
    let mut candidates = Vec::new();

    if let Some(directory) = std::env::var_os("HASP_SCHEME_DIR") {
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

/// `$XDG_CONFIG_HOME/hasp/theme.scm`, or the same under `$HOME`.
pub fn config_path() -> Option<PathBuf> {
    if let Some(directory) = std::env::var_os("XDG_CONFIG_HOME")
        && !directory.is_empty()
    {
        return Some(PathBuf::from(directory).join("hasp").join("theme.scm"));
    }

    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(|home| {
            PathBuf::from(home)
                .join(".config")
                .join("hasp")
                .join("theme.scm")
        })
}

/// Read the theme from the installed module and the user's file.
pub fn load() -> Result<Theme, String> {
    let guile = Guile::init(&scheme_paths())
        .map_err(|error| format!("the Scheme runtime could not start: {error}"))?;

    guile
        .theme(config_path().as_deref())
        .map_err(|error| format!("the lock theme could not be read: {error}"))
}

/// A one-line description for `--check`.
pub fn summary() -> String {
    let source = config_path()
        .filter(|path| path.is_file())
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| "module defaults".to_owned());

    match load() {
        Ok(theme) => format!(
            "{source} (background {}, clock {} at {}px)",
            theme.background, theme.clock_format, theme.clock_size
        ),
        Err(error) => format!("unavailable ({error})"),
    }
}

#[cfg(test)]
mod tests {
    use super::{Theme, pixels};
    use crate::guile::SchemeValue;

    #[test]
    fn sizes_are_clamped_before_they_reach_gtk() {
        assert_eq!(pixels(-4, 0, 96), 0);
        assert_eq!(pixels(48, 0, 96), 48);
        assert_eq!(pixels(900, 0, 96), 96);
    }

    #[test]
    fn an_alist_overrides_only_the_keys_it_names() {
        let entries = vec![
            (
                "background".to_owned(),
                SchemeValue::Text("#101820".to_owned()),
            ),
            ("clock-size".to_owned(), SchemeValue::Integer(96)),
            ("unknown".to_owned(), SchemeValue::Bool(true)),
        ];
        let theme = Theme::from_alist(&entries);

        assert_eq!(theme.background, "#101820");
        assert_eq!(theme.clock_size, 96);
        assert_eq!(theme.panel, Theme::default().panel);
        assert_eq!(theme.prompt, Theme::default().prompt);
    }

    #[test]
    fn the_stylesheet_carries_the_values_gtk_needs() {
        let theme = Theme::default();
        let css = theme.css();

        assert!(css.contains("background-color: #0c0e12;"));
        assert!(css.contains("font-size: 64px;"));
        assert!(css.contains(".hasp-lock-error"));
    }
}
