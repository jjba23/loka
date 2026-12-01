// loka -- a lock screen and session authenticator written in Rust, GTK4 and
// GNU Guile Scheme
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! The lock's look, as Scheme hands it over.
//!
//! The defaults in [`Theme::default`] are the same values
//! `scheme/loka/theme.scm` starts with; the Scheme module is the authority and
//! the Rust copy is what a machine without a readable module still draws.  A
//! test pins the two together, so a default changed on one side cannot drift
//! silently on the other.
//!
//! A user's `$XDG_CONFIG_HOME/loka/settings.scm` imports `(loka config)` and
//! calls `loka!`; only the keys it names change.  [`crate::settings`] is where
//! that file is read, and this module is the type it resolves to.
//!
//! The visual half is deliberately data, not GTK: colours, a blurred wallpaper,
//! translucency, corner radii, alignment and the mini widgets all resolve here,
//! so `loka --print-settings` can describe a lock screen without a display and
//! the tests can pin the stylesheet without a compositor.  [`Theme::css`] is
//! the one place a colour becomes a rule.

use std::fmt::Write as _;

use crate::guile::SchemeValue;

/// Where a mini widget sits on the lock surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Position {
    TopLeft,
    TopCenter,
    TopRight,
    BottomLeft,
    BottomCenter,
    BottomRight,
}

impl Position {
    /// The spelling a settings file uses.
    pub fn from_value(value: &SchemeValue) -> Option<Self> {
        let name = text_value(value)?.to_ascii_lowercase();

        match name.as_str() {
            "top-left" | "topleft" => Some(Self::TopLeft),
            "top-center" | "topcentre" | "top" => Some(Self::TopCenter),
            "top-right" | "topright" => Some(Self::TopRight),
            "bottom-left" | "bottomleft" => Some(Self::BottomLeft),
            "bottom-center" | "bottomcentre" | "bottom" => Some(Self::BottomCenter),
            "bottom-right" | "bottomright" => Some(Self::BottomRight),
            _ => None,
        }
    }

    /// The name `--print-settings` prints.
    pub fn name(self) -> &'static str {
        match self {
            Self::TopLeft => "top-left",
            Self::TopCenter => "top-center",
            Self::TopRight => "top-right",
            Self::BottomLeft => "bottom-left",
            Self::BottomCenter => "bottom-center",
            Self::BottomRight => "bottom-right",
        }
    }

    /// The horizontal and vertical anchor this position means.
    pub fn anchor(self) -> (Anchor, Anchor) {
        match self {
            Self::TopLeft => (Anchor::Start, Anchor::Start),
            Self::TopCenter => (Anchor::Center, Anchor::Start),
            Self::TopRight => (Anchor::End, Anchor::Start),
            Self::BottomLeft => (Anchor::Start, Anchor::End),
            Self::BottomCenter => (Anchor::Center, Anchor::End),
            Self::BottomRight => (Anchor::End, Anchor::End),
        }
    }
}

/// One axis of alignment, shared by the panel and the widget corners.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Anchor {
    Start,
    Center,
    End,
}

impl Anchor {
    pub fn from_value(value: &SchemeValue) -> Option<Self> {
        match text_value(value)?.to_ascii_lowercase().as_str() {
            "start" | "left" | "top" => Some(Self::Start),
            "center" | "centre" | "middle" => Some(Self::Center),
            "end" | "right" | "bottom" => Some(Self::End),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Center => "center",
            Self::End => "end",
        }
    }
}

/// How a wallpaper is fitted to the surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackgroundFit {
    Fill,
    Contain,
    Cover,
    ScaleDown,
}

impl BackgroundFit {
    pub fn from_value(value: &SchemeValue) -> Option<Self> {
        match text_value(value)?.to_ascii_lowercase().as_str() {
            "fill" => Some(Self::Fill),
            "contain" => Some(Self::Contain),
            "cover" => Some(Self::Cover),
            "scale-down" | "scaledown" => Some(Self::ScaleDown),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Fill => "fill",
            Self::Contain => "contain",
            Self::Cover => "cover",
            Self::ScaleDown => "scale-down",
        }
    }
}

/// A named surface material for the panel and the mini widget cards.
///
/// A preset is only a starting point: colours named explicitly in the same
/// settings file always win, whatever order they appear in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SurfaceStyle {
    #[default]
    Frosted,
    Solid,
    Ghost,
}

impl SurfaceStyle {
    pub fn from_value(value: &SchemeValue) -> Option<Self> {
        match text_value(value)?.to_ascii_lowercase().as_str() {
            "frosted" | "glass" | "blur" => Some(Self::Frosted),
            "solid" | "opaque" => Some(Self::Solid),
            "ghost" | "clear" | "translucent" => Some(Self::Ghost),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Frosted => "frosted",
            Self::Solid => "solid",
            Self::Ghost => "ghost",
        }
    }
}

/// The units the weather card asks the service for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WeatherUnits {
    Metric,
    Imperial,
}

impl WeatherUnits {
    pub fn from_value(value: &SchemeValue) -> Option<Self> {
        match text_value(value)?.to_ascii_lowercase().as_str() {
            "metric" | "celsius" | "c" => Some(Self::Metric),
            "imperial" | "fahrenheit" | "f" => Some(Self::Imperial),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Metric => "metric",
            Self::Imperial => "imperial",
        }
    }
}

/// The look of the lock screen, resolved from Scheme.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Theme {
    /// The colour behind every monitor's lock surface.
    pub background: String,
    /// A wallpaper path (`~` is expanded by the lock screen).
    pub background_image: String,
    /// A video or animated GIF path (`~` is expanded by the lock screen).
    pub background_video: String,
    /// How strongly the wallpaper is blurred, in pixels; `0` is sharp.
    ///
    /// For a video the media view paints a clipped GSK blur; for a still
    /// image the lock screen blurs the decoded pixels itself.
    pub background_blur: u32,
    /// A black veil over the wallpaper, in percent.
    pub background_dim: u32,
    /// How the wallpaper is fitted.
    pub background_fit: BackgroundFit,
    /// The named surface preset the panel and widgets start from.
    pub surface: SurfaceStyle,
    /// The first colour of an optional diagonal gradient.
    pub gradient_start: String,
    /// The second colour of that gradient; both must be set to draw it.
    pub gradient_end: String,
    /// The colour of the centred panel.
    pub panel: String,
    /// The panel's border colour.
    pub panel_border: String,
    /// The panel's border width, in pixels.
    pub panel_border_width: u32,
    /// Whether the panel carries a soft drop shadow.
    pub panel_shadow: bool,
    /// Where the panel sits horizontally.
    pub panel_halign: Anchor,
    /// Where the panel sits vertically.
    pub panel_valign: Anchor,
    /// Space between the panel and its edge when it is not centred.
    pub panel_margin: u32,
    /// Text colour for the clock, date, prompt and messages.
    pub foreground: String,
    /// The accent used for focus rings and hover states.
    pub accent: String,
    /// The colour of "Incorrect password." and the other refusals.
    pub error_color: String,
    /// An optional font family for every piece of text.
    pub font_family: String,
    /// A `strftime(3)` format for the clock.
    pub clock_format: String,
    /// A `strftime(3)` format for the date under the clock.
    pub date_format: String,
    pub clock_size: u32,
    pub date_size: u32,
    /// The clock's font weight, 100 to 900.
    pub clock_weight: u32,
    pub panel_radius: u32,
    pub panel_padding: u32,
    /// The password entry's minimum width.
    pub entry_width: u32,
    /// A placeholder shown while the password field is empty.
    pub entry_placeholder: String,
    /// The password entry's corner radius.
    pub entry_radius: u32,
    /// The password entry's fill.
    pub entry_background: String,
    /// The password entry's border colour.
    pub entry_border: String,
    /// Whether the date under the clock is drawn.
    pub show_date: bool,
    /// Whether the prompt above the password field is drawn.
    pub show_prompt: bool,
    /// Whether the Unlock button is drawn (Enter always submits).
    pub show_unlock_button: bool,
    /// Whether the surfaces fade in when the lock appears.
    pub fade_in: bool,
    /// How long that fade lasts, in milliseconds.
    pub fade_ms: u32,
    /// Whether the pointer is hidden while the lock is up.
    pub hide_cursor: bool,
    /// The line above the password entry on the primary monitor.
    pub prompt: String,
    /// The line every other monitor shows.
    pub locked_message: String,
    /// The fill of a mini widget's frosted card.
    pub widget_background: String,
    /// The border of a mini widget's card.
    pub widget_border: String,
    pub widget_radius: u32,
    pub widget_padding: u32,
    /// Space between a widget card and the edge of the surface.
    pub widget_margin: u32,
    /// The base text size of a widget card.
    pub widget_size: u32,
    /// Whether the music card is drawn.
    pub music: bool,
    pub music_position: Position,
    /// Whether the current track's album art is drawn.
    pub music_art: bool,
    /// Whether the previous/play-pause/next buttons are drawn.
    pub music_controls: bool,
    /// Whether the weather card is drawn.
    pub weather: bool,
    pub weather_position: Position,
    /// The place name the weather service is asked about.
    pub weather_location: String,
    pub weather_units: WeatherUnits,
    /// How often the weather is refreshed, in seconds.
    pub weather_refresh: u32,
    /// Whether the battery card is drawn.
    pub battery: bool,
    pub battery_position: Position,
    /// CSS appended after the generated rules, for what the keys do not name.
    pub extra_css: String,
}

impl Default for Theme {
    fn default() -> Self {
        Self {
            background: "#0c0e12".to_owned(),
            background_image: String::new(),
            background_video: String::new(),
            background_blur: 32,
            background_dim: 20,
            background_fit: BackgroundFit::Cover,
            surface: SurfaceStyle::Frosted,
            gradient_start: String::new(),
            gradient_end: String::new(),
            panel: "rgba(24, 27, 34, 0.72)".to_owned(),
            panel_border: "rgba(255, 255, 255, 0.10)".to_owned(),
            panel_border_width: 1,
            panel_shadow: true,
            panel_halign: Anchor::Center,
            panel_valign: Anchor::Center,
            panel_margin: 0,
            foreground: "#eef1f7".to_owned(),
            accent: "#7aa2f7".to_owned(),
            error_color: "#ff8f8f".to_owned(),
            font_family: String::new(),
            clock_format: "%H:%M".to_owned(),
            date_format: "%A, %d %B".to_owned(),
            clock_size: 64,
            date_size: 18,
            clock_weight: 300,
            panel_radius: 18,
            panel_padding: 32,
            entry_width: 320,
            entry_placeholder: String::new(),
            entry_radius: 12,
            entry_background: "rgba(10, 12, 16, 0.55)".to_owned(),
            entry_border: "rgba(255, 255, 255, 0.14)".to_owned(),
            show_date: true,
            show_prompt: true,
            show_unlock_button: true,
            fade_in: true,
            fade_ms: 220,
            hide_cursor: true,
            prompt: "Enter your password".to_owned(),
            locked_message: "Locked".to_owned(),
            widget_background: "rgba(20, 24, 31, 0.55)".to_owned(),
            widget_border: "rgba(255, 255, 255, 0.10)".to_owned(),
            widget_radius: 18,
            widget_padding: 14,
            widget_margin: 28,
            widget_size: 13,
            music: false,
            music_position: Position::TopRight,
            music_art: true,
            music_controls: true,
            weather: false,
            weather_position: Position::TopLeft,
            weather_location: String::new(),
            weather_units: WeatherUnits::Metric,
            weather_refresh: 900,
            battery: false,
            battery_position: Position::BottomRight,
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
                ("background-image", SchemeValue::Text(value)) => {
                    theme.background_image = value.clone();
                }
                ("background-video", SchemeValue::Text(value)) => {
                    theme.background_video = value.clone();
                }
                ("surface", value) => {
                    if let Some(style) = SurfaceStyle::from_value(value) {
                        theme.surface = style;
                    }
                }
                ("background-fit", value) => {
                    if let Some(fit) = BackgroundFit::from_value(value) {
                        theme.background_fit = fit;
                    }
                }
                ("gradient-start", SchemeValue::Text(value)) => {
                    theme.gradient_start = value.clone();
                }
                ("gradient-end", SchemeValue::Text(value)) => {
                    theme.gradient_end = value.clone();
                }
                ("panel", SchemeValue::Text(value)) if !value.is_empty() => {
                    theme.panel = value.clone();
                }
                ("panel-border", SchemeValue::Text(value)) if !value.is_empty() => {
                    theme.panel_border = value.clone();
                }
                ("panel-halign", value) => {
                    if let Some(anchor) = Anchor::from_value(value) {
                        theme.panel_halign = anchor;
                    }
                }
                ("panel-valign", value) => {
                    if let Some(anchor) = Anchor::from_value(value) {
                        theme.panel_valign = anchor;
                    }
                }
                ("panel-shadow", SchemeValue::Bool(value)) => theme.panel_shadow = *value,
                ("foreground", SchemeValue::Text(value)) if !value.is_empty() => {
                    theme.foreground = value.clone();
                }
                ("accent", SchemeValue::Text(value)) if !value.is_empty() => {
                    theme.accent = value.clone();
                }
                ("error-color", SchemeValue::Text(value)) if !value.is_empty() => {
                    theme.error_color = value.clone();
                }
                ("font-family", SchemeValue::Text(value)) => theme.font_family = value.clone(),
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
                ("entry-placeholder", SchemeValue::Text(value)) => {
                    theme.entry_placeholder = value.clone();
                }
                ("entry-background", SchemeValue::Text(value)) if !value.is_empty() => {
                    theme.entry_background = value.clone();
                }
                ("entry-border", SchemeValue::Text(value)) if !value.is_empty() => {
                    theme.entry_border = value.clone();
                }
                ("widget-background", SchemeValue::Text(value)) if !value.is_empty() => {
                    theme.widget_background = value.clone();
                }
                ("widget-border", SchemeValue::Text(value)) if !value.is_empty() => {
                    theme.widget_border = value.clone();
                }
                ("music-position", value) => {
                    if let Some(position) = Position::from_value(value) {
                        theme.music_position = position;
                    }
                }
                ("weather-position", value) => {
                    if let Some(position) = Position::from_value(value) {
                        theme.weather_position = position;
                    }
                }
                ("weather-location", SchemeValue::Text(value)) => {
                    theme.weather_location = value.clone();
                }
                ("weather-units", value) => {
                    if let Some(units) = WeatherUnits::from_value(value) {
                        theme.weather_units = units;
                    }
                }
                ("battery-position", value) => {
                    if let Some(position) = Position::from_value(value) {
                        theme.battery_position = position;
                    }
                }
                ("show-date", SchemeValue::Bool(value)) => theme.show_date = *value,
                ("show-prompt", SchemeValue::Bool(value)) => theme.show_prompt = *value,
                ("show-unlock-button", SchemeValue::Bool(value)) => {
                    theme.show_unlock_button = *value;
                }
                ("fade-in", SchemeValue::Bool(value)) => theme.fade_in = *value,
                ("hide-cursor", SchemeValue::Bool(value)) => theme.hide_cursor = *value,
                ("music", SchemeValue::Bool(value)) => theme.music = *value,
                ("music-art", SchemeValue::Bool(value)) => theme.music_art = *value,
                ("music-controls", SchemeValue::Bool(value)) => theme.music_controls = *value,
                ("weather", SchemeValue::Bool(value)) => theme.weather = *value,
                ("battery", SchemeValue::Bool(value)) => theme.battery = *value,
                ("extra-css", SchemeValue::Text(value)) => theme.extra_css = value.clone(),
                ("background-blur", SchemeValue::Integer(value)) => {
                    theme.background_blur = pixels(*value, 0, 128);
                }
                ("background-dim", SchemeValue::Integer(value)) => {
                    theme.background_dim = pixels(*value, 0, 100);
                }
                ("panel-border-width", SchemeValue::Integer(value)) => {
                    theme.panel_border_width = pixels(*value, 0, 12);
                }
                ("panel-margin", SchemeValue::Integer(value)) => {
                    theme.panel_margin = pixels(*value, 0, 800);
                }
                ("clock-size", SchemeValue::Integer(value)) => {
                    theme.clock_size = pixels(*value, 12, 240);
                }
                ("date-size", SchemeValue::Integer(value)) => {
                    theme.date_size = pixels(*value, 8, 96);
                }
                ("clock-weight", SchemeValue::Integer(value)) => {
                    theme.clock_weight = pixels(*value, 100, 900);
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
                ("entry-radius", SchemeValue::Integer(value)) => {
                    theme.entry_radius = pixels(*value, 0, 64);
                }
                ("fade-ms", SchemeValue::Integer(value)) => {
                    theme.fade_ms = pixels(*value, 0, 4000);
                }
                ("widget-radius", SchemeValue::Integer(value)) => {
                    theme.widget_radius = pixels(*value, 0, 64);
                }
                ("widget-padding", SchemeValue::Integer(value)) => {
                    theme.widget_padding = pixels(*value, 0, 64);
                }
                ("widget-margin", SchemeValue::Integer(value)) => {
                    theme.widget_margin = pixels(*value, 0, 400);
                }
                ("widget-size", SchemeValue::Integer(value)) => {
                    theme.widget_size = pixels(*value, 8, 48);
                }
                ("weather-refresh", SchemeValue::Integer(value)) => {
                    theme.weather_refresh = pixels(*value, 60, 86_400);
                }
                _ => {}
            }
        }

        theme
    }

    /// The stylesheet the lock surfaces are drawn with.
    ///
    /// Every value a settings file supplies ends up here.  Colours are passed
    /// through as CSS colour syntax (so `#rrggbb`, `rgba(...)` and named
    /// colours all work); the font family is quoted and escaped because it is
    /// the one value that is not already CSS.
    pub fn css(&self) -> String {
        let mut css = String::new();
        let font = self.font_rule();

        let _ = writeln!(
            css,
            "\
.loka-lock-background {{
    background-color: {background};
}}",
            background = self.background,
        );

        if !self.gradient_start.is_empty() && !self.gradient_end.is_empty() {
            let _ = writeln!(
                css,
                "\
.loka-lock-background {{
    background-image: linear-gradient(135deg, {start}, {end});
}}",
                start = self.gradient_start,
                end = self.gradient_end,
            );
        }

        let _ = writeln!(
            css,
            "\
.loka-lock-wallpaper {{
    opacity: 1;
}}
.loka-lock-dim {{
    background-color: rgba(0, 0, 0, {dim:.2});
}}
.loka-lock-panel {{
    padding: {padding}px;
    border-radius: {radius}px;
    background-color: {panel};
    border: {border_width}px solid {border};
{shadow}}}\
.loka-lock-clock {{
{font}    font-size: {clock_size}px;
    font-weight: {clock_weight};
    color: {foreground};
    text-shadow: 0 2px 24px rgba(0, 0, 0, 0.42);
}}
.loka-lock-date {{
{font}    font-size: {date_size}px;
    color: {foreground};
    opacity: 0.72;
    text-shadow: 0 1px 16px rgba(0, 0, 0, 0.42);
}}
.loka-lock-message {{
    margin-top: 8px;
{font}    color: {foreground};
    opacity: 0.82;
}}
.loka-lock-error {{
{font}    color: {error};
    min-height: 24px;
}}
.loka-lock-entry {{
{font}    padding: 10px 14px;
    border-radius: {entry_radius}px;
    background-color: {entry_background};
    background-image: none;
    box-shadow: none;
    border: 1px solid {entry_border};
    color: {foreground};
}}
.loka-lock-entry:focus {{
    border-color: {accent};
}}
.loka-lock-unlock {{
    padding: 8px 22px;
    border-radius: 999px;
    background-color: rgba(255, 255, 255, 0.06);
    background-image: none;
    box-shadow: none;
    text-shadow: none;
    border: 1px solid {panel_border};
    color: {foreground};
{font}    font-weight: 500;
}}
.loka-lock-unlock:hover {{
    border-color: {accent};
    background-color: rgba(255, 255, 255, 0.10);
    background-image: none;
}}
.loka-lock-widget {{
    padding: {widget_padding}px;
    border-radius: {widget_radius}px;
    background-color: {widget_background};
    border: 1px solid {widget_border};
    box-shadow: 0 12px 36px rgba(0, 0, 0, 0.28);
    color: {foreground};
{font}}}\
.loka-lock-widget-title {{
    font-size: {title_size}px;
    font-weight: 600;
    color: {foreground};
}}
.loka-lock-widget-subtitle {{
    font-size: {widget_size}px;
    color: {foreground};
    opacity: 0.70;
}}
.loka-lock-weather-temp {{
    font-size: {weather_size}px;
    font-weight: 300;
    color: {foreground};
}}
.loka-lock-music-art {{
    border-radius: 10px;
}}
.loka-lock-widget button {{
    padding: 2px 7px;
    border-radius: 9px;
    background-color: transparent;
    background-image: none;
    box-shadow: none;
    text-shadow: none;
    border: none;
    color: {foreground};
    font-size: {control_size}px;
}}
.loka-lock-widget button:hover {{
    background-color: rgba(255, 255, 255, 0.10);
    color: {accent};
}}
{extra}",
            dim = f64::from(self.background_dim) / 100.0,
            padding = self.panel_padding,
            radius = self.panel_radius,
            panel = self.panel,
            border_width = self.panel_border_width,
            border = self.panel_border,
            shadow = if self.panel_shadow {
                "    box-shadow: 0 24px 70px rgba(0, 0, 0, 0.45);\n"
            } else {
                ""
            },
            font = font,
            clock_size = self.clock_size,
            clock_weight = self.clock_weight,
            foreground = self.foreground,
            date_size = self.date_size,
            error = self.error_color,
            entry_radius = self.entry_radius,
            entry_background = self.entry_background,
            entry_border = self.entry_border,
            accent = self.accent,
            panel_border = self.panel_border,
            widget_padding = self.widget_padding,
            widget_radius = self.widget_radius,
            widget_background = self.widget_background,
            widget_border = self.widget_border,
            title_size = self.widget_size + 3,
            widget_size = self.widget_size,
            weather_size = self.widget_size * 2,
            control_size = self.widget_size + 3,
            extra = self.extra_css,
        );

        css
    }

    fn font_rule(&self) -> String {
        if self.font_family.trim().is_empty() {
            String::new()
        } else {
            format!("    font-family: \"{}\";\n", css_escape(&self.font_family))
        }
    }
}

fn text_value(value: &SchemeValue) -> Option<String> {
    match value {
        SchemeValue::Text(value) | SchemeValue::Symbol(value) => Some(value.clone()),
        _ => None,
    }
}

fn css_escape(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());

    for character in value.chars() {
        match character {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\\\""),
            '\n' | '\r' => escaped.push(' '),
            other => escaped.push(other),
        }
    }

    escaped
}

fn pixels(value: i64, minimum: u32, maximum: u32) -> u32 {
    value.clamp(i64::from(minimum), i64::from(maximum)) as u32
}

#[cfg(test)]
mod tests {
    use super::{Anchor, BackgroundFit, Position, Theme, WeatherUnits, pixels};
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
    fn the_visual_keys_resolve_to_their_types() {
        let entries = vec![
            (
                "background-image".to_owned(),
                SchemeValue::Text("~/Pictures/wall.png".to_owned()),
            ),
            ("background-blur".to_owned(), SchemeValue::Integer(48)),
            ("background-dim".to_owned(), SchemeValue::Integer(35)),
            (
                "background-fit".to_owned(),
                SchemeValue::Symbol("contain".to_owned()),
            ),
            (
                "panel-halign".to_owned(),
                SchemeValue::Symbol("start".to_owned()),
            ),
            (
                "panel-valign".to_owned(),
                SchemeValue::Symbol("end".to_owned()),
            ),
            ("panel-shadow".to_owned(), SchemeValue::Bool(false)),
            ("music".to_owned(), SchemeValue::Bool(true)),
            (
                "music-position".to_owned(),
                SchemeValue::Text("bottom-left".to_owned()),
            ),
            (
                "weather-units".to_owned(),
                SchemeValue::Symbol("imperial".to_owned()),
            ),
            ("weather-refresh".to_owned(), SchemeValue::Integer(60)),
        ];
        let theme = Theme::from_alist(&entries);

        assert_eq!(theme.background_image, "~/Pictures/wall.png");
        assert_eq!(theme.background_blur, 48);
        assert_eq!(theme.background_dim, 35);
        assert_eq!(theme.background_fit, BackgroundFit::Contain);
        assert_eq!(theme.panel_halign, Anchor::Start);
        assert_eq!(theme.panel_valign, Anchor::End);
        assert!(!theme.panel_shadow);
        assert!(theme.music);
        assert_eq!(theme.music_position, Position::BottomLeft);
        assert_eq!(theme.weather_units, WeatherUnits::Imperial);
        assert_eq!(theme.weather_refresh, 60);
    }

    #[test]
    fn an_unknown_position_keeps_the_default() {
        let entries = vec![(
            "music-position".to_owned(),
            SchemeValue::Text("over-there".to_owned()),
        )];
        let theme = Theme::from_alist(&entries);

        assert_eq!(theme.music_position, Theme::default().music_position);
    }

    #[test]
    fn the_stylesheet_carries_the_values_gtk_needs() {
        let theme = Theme::default();
        let css = theme.css();

        assert!(css.contains("background-color: #0c0e12;"));
        assert!(css.contains("font-size: 64px;"));
        assert!(css.contains(".loka-lock-error"));
        assert!(css.contains(".loka-lock-widget"));
        assert!(css.contains("box-shadow: 0 24px 70px rgba(0, 0, 0, 0.45);"));
        assert!(css.contains("background-color: rgba(0, 0, 0, 0.20);"));
    }

    #[test]
    fn a_gradient_and_a_font_reach_the_stylesheet() {
        let entries = vec![
            (
                "gradient-start".to_owned(),
                SchemeValue::Text("#0b1020".to_owned()),
            ),
            (
                "gradient-end".to_owned(),
                SchemeValue::Text("#2a1a30".to_owned()),
            ),
            (
                "font-family".to_owned(),
                SchemeValue::Text("Inter Display".to_owned()),
            ),
        ];
        let theme = Theme::from_alist(&entries);
        let css = theme.css();

        assert!(css.contains("linear-gradient(135deg, #0b1020, #2a1a30)"));
        assert!(css.contains("font-family: \"Inter Display\";"));
    }

    #[test]
    fn a_font_family_cannot_close_its_own_rule() {
        let entries = vec![(
            "font-family".to_owned(),
            SchemeValue::Text("Evil\"; } body { color: red".to_owned()),
        )];
        let css = Theme::from_alist(&entries).css();

        assert!(css.contains("font-family: \"Evil\\\"; } body { color: red\";"));
        assert!(!css.contains("body { color: red;"));
    }

    #[test]
    fn every_position_names_its_anchor() {
        assert_eq!(Position::TopLeft.name(), "top-left");
        assert_eq!(
            Position::BottomCenter.anchor(),
            (Anchor::Center, Anchor::End)
        );
        assert_eq!(Anchor::Center.name(), "center");
        assert_eq!(BackgroundFit::ScaleDown.name(), "scale-down");
        assert_eq!(WeatherUnits::Metric.name(), "metric");
    }
}
