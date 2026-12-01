// loka -- a lock screen and session authenticator written in Rust, GTK4 and
// GNU Guile Scheme
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! The music card's data and controls.
//!
//! MPRIS is a read-mostly protocol: a player publishes its track on the session
//! bus, and anyone who can talk to that bus may ask.  This module does two
//! things and nothing else:
//!
//! * a worker thread polls the players' `Metadata` and `PlaybackStatus` and
//!   sends a snapshot to the lock screen; and
//! * a button may call `PlayPause`, `Next` or `Previous` on a bus name that
//!   starts with `org.mpris.MediaPlayer2.`.
//!
//! It cannot unlock the session, start a program, read a file, or call any
//! other method.  Album art is read from the `file://` URI a player publishes,
//! because that is how players publish it; a URI that is not a local file is
//! ignored rather than fetched.
//!
//! The poller runs on its own thread with its own connection, so a player that
//! stops answering delays nothing on screen.  It stops when the lock screen
//! drops the receiver.

use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use gtk4::gio;
use gtk4::glib;
use gtk4::glib::prelude::*;

/// The bus-name prefix every MPRIS player has.
pub const BUS_PREFIX: &str = "org.mpris.MediaPlayer2.";

const OBJECT_PATH: &str = "/org/mpris/MediaPlayer2";
const PLAYER_INTERFACE: &str = "org.mpris.MediaPlayer2.Player";
const PROPERTIES_INTERFACE: &str = "org.freedesktop.DBus.Properties";
const DBUS_NAME: &str = "org.freedesktop.DBus";
const DBUS_PATH: &str = "/org/freedesktop/DBus";
const DBUS_INTERFACE: &str = "org.freedesktop.DBus";

/// The three controls the card offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    PlayPause,
    Next,
    Previous,
}

impl Control {
    fn method(self) -> &'static str {
        match self {
            Self::PlayPause => "PlayPause",
            Self::Next => "Next",
            Self::Previous => "Previous",
        }
    }
}

/// A snapshot of the player the card is showing.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MusicInfo {
    /// The player's bus name, used to address the controls.
    pub player: String,
    pub title: String,
    pub artist: String,
    /// The player's own `PlaybackStatus`: Playing, Paused or Stopped.
    pub status: String,
    /// A `file://` URI for the album art, when the player publishes one.
    pub art_uri: String,
    /// Whether the player says it accepts transport controls.
    pub can_control: bool,
}

impl MusicInfo {
    /// The first line of the card.
    pub fn title_line(&self) -> String {
        if self.title.trim().is_empty() {
            "Unknown track".to_owned()
        } else {
            self.title.clone()
        }
    }

    /// The second line of the card.
    pub fn subtitle_line(&self) -> String {
        if !self.artist.trim().is_empty() {
            self.artist.clone()
        } else {
            let name = self.player.strip_prefix(BUS_PREFIX).unwrap_or(&self.player);
            // `org.mpris.MediaPlayer2.mpv.instance-abc` is the player `mpv';
            // the instance suffix distinguishes two copies, not two programs.
            let name = name.split('.').next().unwrap_or(name);

            name.replace('_', " ")
        }
    }
}

/// Whether a bus name is one this module is allowed to call.
pub fn valid_player(name: &str) -> bool {
    name.starts_with(BUS_PREFIX) && name.len() > BUS_PREFIX.len()
}

/// Start the poller.  It sends the current snapshot on every poll, and stops
/// when the receiver is dropped.
pub fn spawn(interval: Duration) -> Receiver<Option<MusicInfo>> {
    let (sender, receiver) = mpsc::channel();

    std::thread::spawn(move || {
        let Ok(connection) = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)
        else {
            let _ = sender.send(None);

            return;
        };
        loop {
            let info = poll(&connection);

            // Sending even an unchanged snapshot is the liveness check: a
            // dropped receiver is how an unlocked session tells this thread to
            // stop.  The lock screen keeps only the newest message.
            if sender.send(info).is_err() {
                return;
            }

            std::thread::sleep(interval);
        }
    });

    receiver
}

/// Call one transport method on one player.  The call happens on a short-lived
/// worker so a stuck player cannot freeze the lock surface.
pub fn control(player: String, command: Control) {
    if !valid_player(&player) {
        return;
    }

    std::thread::spawn(move || {
        let Ok(connection) = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)
        else {
            return;
        };
        let called = connection.call_sync(
            Some(&player),
            OBJECT_PATH,
            PLAYER_INTERFACE,
            command.method(),
            None,
            None,
            gio::DBusCallFlags::NONE,
            500,
            gio::Cancellable::NONE,
        );

        if let Err(error) = called {
            log(&format!("could not send {}: {error}", command.method()));
        }
    });
}

fn poll(connection: &gio::DBusConnection) -> Option<MusicInfo> {
    let mut best: Option<(u8, MusicInfo)> = None;

    for player in players(connection) {
        let Some(properties) = properties(connection, &player) else {
            continue;
        };
        let info = info_from_properties(&player, &properties);
        let rank = match info.status.as_str() {
            "Playing" => 3,
            "Paused" => 2,
            _ => 1,
        };

        if best.as_ref().is_none_or(|(best_rank, _)| rank > *best_rank) {
            best = Some((rank, info));
        }
    }

    best.map(|(_, info)| info)
}

fn players(connection: &gio::DBusConnection) -> Vec<String> {
    let reply = connection.call_sync(
        Some(DBUS_NAME),
        DBUS_PATH,
        DBUS_INTERFACE,
        "ListNames",
        None,
        None,
        gio::DBusCallFlags::NONE,
        500,
        gio::Cancellable::NONE,
    );

    let Ok(reply) = reply else {
        return Vec::new();
    };
    let Some((names,)) = reply.get::<(Vec<String>,)>() else {
        return Vec::new();
    };

    names
        .into_iter()
        .filter(|name| valid_player(name) && !name.ends_with(".playerctld"))
        .collect()
}

fn properties(
    connection: &gio::DBusConnection,
    player: &str,
) -> Option<HashMap<String, glib::Variant>> {
    let reply = connection
        .call_sync(
            Some(player),
            OBJECT_PATH,
            PROPERTIES_INTERFACE,
            "GetAll",
            Some(&(PLAYER_INTERFACE,).to_variant()),
            None,
            gio::DBusCallFlags::NONE,
            500,
            gio::Cancellable::NONE,
        )
        .ok()?;
    let (properties,) = reply.get::<(HashMap<String, glib::Variant>,)>()?;

    Some(properties)
}

/// Turn a player's properties into what the card draws.  Public so the mapping
/// can be tested without a session bus.
pub fn info_from_properties(
    player: &str,
    properties: &HashMap<String, glib::Variant>,
) -> MusicInfo {
    let metadata = properties
        .get("Metadata")
        .and_then(|value| value.get::<HashMap<String, glib::Variant>>())
        .unwrap_or_default();
    let text = |key: &str| {
        metadata
            .get(key)
            .and_then(|value| value.get::<String>())
            .map(|value| clean(&value))
            .unwrap_or_default()
    };

    MusicInfo {
        player: player.to_owned(),
        title: text("xesam:title"),
        artist: metadata
            .get("xesam:artist")
            .and_then(|value| value.get::<Vec<String>>())
            .map(|artists| clean(&artists.join(", ")))
            .unwrap_or_default(),
        status: properties
            .get("PlaybackStatus")
            .and_then(|value| value.get::<String>())
            .unwrap_or_default(),
        art_uri: text("mpris:artUrl"),
        can_control: properties
            .get("CanControl")
            .and_then(|value| value.get::<bool>())
            .unwrap_or(false),
    }
}

fn clean(value: &str) -> String {
    value
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .take(200)
        .collect::<String>()
        .trim()
        .to_owned()
}

fn log(message: &str) {
    eprintln!("loka-lock: mpris: {message}");
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use gtk4::glib;

    use super::{BUS_PREFIX, Control, MusicInfo, info_from_properties, valid_player};

    fn properties() -> HashMap<String, glib::Variant> {
        let metadata = glib::VariantDict::new(None);

        metadata.insert("xesam:title", "A Song");
        metadata.insert("xesam:artist", vec!["An Artist".to_string()]);
        metadata.insert("mpris:artUrl", "file:///tmp/cover.png");

        let player = glib::VariantDict::new(None);

        player.insert("Metadata", metadata.end());
        player.insert("PlaybackStatus", "Playing");
        player.insert("CanControl", true);

        player.end().get().expect("an a{sv} of properties")
    }

    #[test]
    fn a_playing_player_is_read() {
        let info = info_from_properties("org.mpris.MediaPlayer2.mpd", &properties());

        assert_eq!(info.title, "A Song");
        assert_eq!(info.artist, "An Artist");
        assert_eq!(info.status, "Playing");
        assert_eq!(info.art_uri, "file:///tmp/cover.png");
        assert!(info.can_control);
        assert_eq!(info.title_line(), "A Song");
        assert_eq!(info.subtitle_line(), "An Artist");
    }

    #[test]
    fn a_missing_title_says_so_and_a_missing_artist_names_the_player() {
        let info = info_from_properties("org.mpris.MediaPlayer2.firefox.instance", &HashMap::new());

        assert_eq!(info.title_line(), "Unknown track");
        assert_eq!(info.subtitle_line(), "firefox");
        assert!(!info.can_control);
    }

    #[test]
    fn only_mpris_bus_names_are_called() {
        assert!(valid_player("org.mpris.MediaPlayer2.spotify"));
        assert!(valid_player("org.mpris.MediaPlayer2.mpd"));
        assert!(!valid_player("org.mpris.MediaPlayer2."));
        assert!(!valid_player("org.freedesktop.login1"));
        assert!(!valid_player(""));
    }

    #[test]
    fn the_three_controls_name_their_methods() {
        assert_eq!(Control::PlayPause.method(), "PlayPause");
        assert_eq!(Control::Next.method(), "Next");
        assert_eq!(Control::Previous.method(), "Previous");
    }

    #[test]
    fn a_snapshot_with_no_player_is_empty() {
        assert_eq!(MusicInfo::default().player, "");
        assert_eq!(BUS_PREFIX, "org.mpris.MediaPlayer2.");
    }
}
