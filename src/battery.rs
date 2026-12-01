// loka -- a lock screen and session authenticator written in Rust, GTK4 and
// GNU Guile Scheme
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! The battery card's data.
//!
//! This reads `/sys/class/power_supply` and nothing else: no D-Bus service, no
//! subprocess, no privileged call.  A machine with no battery simply has no
//! card, and a machine with several picks the first one the kernel calls
//! `Battery`.
//!
//! The directory is a parameter so the parser can be tested against a temporary
//! tree without a battery, exactly as the kernel would lay one out.

use std::fs;
use std::path::Path;

/// What the battery is doing, as far as the kernel's `status` file says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Charging,
    Discharging,
    Full,
    NotCharging,
    Unknown,
}

impl State {
    fn from_status(status: &str) -> Self {
        match status.trim() {
            "Charging" => Self::Charging,
            "Discharging" => Self::Discharging,
            "Full" => Self::Full,
            "Not charging" => Self::NotCharging,
            _ => Self::Unknown,
        }
    }

    /// The short suffix the card shows, or `None` when the state adds nothing.
    pub fn label(self) -> Option<&'static str> {
        match self {
            Self::Charging => Some("charging"),
            Self::Discharging => None,
            Self::Full => Some("full"),
            Self::NotCharging => Some("not charging"),
            Self::Unknown => None,
        }
    }
}

/// One battery's charge and state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Battery {
    pub percent: u32,
    pub state: State,
}

impl Battery {
    /// The line the card shows, e.g. `82% · charging`.
    pub fn label(self) -> String {
        match self.state.label() {
            Some(state) => format!("{}% · {state}", self.percent),
            None => format!("{}%", self.percent),
        }
    }
}

/// The machine's first battery, or `None` when there is none.
pub fn read() -> Option<Battery> {
    read_from(Path::new("/sys/class/power_supply"))
}

/// The first battery under `root`, for tests and for a machine whose sysfs is
/// mounted somewhere else.
pub fn read_from(root: &Path) -> Option<Battery> {
    let entries = fs::read_dir(root).ok()?;

    for entry in entries.flatten() {
        let directory = entry.path();
        let kind = fs::read_to_string(directory.join("type")).unwrap_or_default();

        if kind.trim() != "Battery" {
            continue;
        }

        let Some(percent) = fs::read_to_string(directory.join("capacity"))
            .ok()
            .and_then(|value| value.trim().parse::<u32>().ok())
            .map(|value| value.min(100))
        else {
            continue;
        };
        let state = fs::read_to_string(directory.join("status"))
            .map(|status| State::from_status(&status))
            .unwrap_or(State::Unknown);

        return Some(Battery { percent, state });
    }

    None
}

#[cfg(test)]
mod tests {
    use super::{Battery, State, read_from};
    use std::fs;

    fn battery(root: &std::path::Path, name: &str, kind: &str, capacity: &str, status: &str) {
        let directory = root.join(name);

        fs::create_dir_all(&directory).expect("the battery directory");
        fs::write(directory.join("type"), kind).expect("type");
        fs::write(directory.join("capacity"), capacity).expect("capacity");
        fs::write(directory.join("status"), status).expect("status");
    }

    #[test]
    fn a_charging_battery_is_read() {
        let directory = tempfile::tempdir().expect("tempdir");

        battery(directory.path(), "BAT0", "Battery", "82\n", "Charging\n");

        let battery = read_from(directory.path()).expect("a battery");

        assert_eq!(battery.percent, 82);
        assert_eq!(battery.state, State::Charging);
        assert_eq!(battery.label(), "82% · charging");
    }

    #[test]
    fn a_machine_with_no_battery_has_no_card() {
        let directory = tempfile::tempdir().expect("tempdir");

        battery(directory.path(), "AC", "Mains", "100", "Unknown");

        assert_eq!(read_from(directory.path()), None);
    }

    #[test]
    fn capacity_is_clamped_and_a_missing_status_is_unknown() {
        let directory = tempfile::tempdir().expect("tempdir");
        let bat = directory.path().join("BAT0");

        fs::create_dir_all(&bat).expect("the battery directory");
        fs::write(bat.join("type"), "Battery").expect("type");
        fs::write(bat.join("capacity"), "140").expect("capacity");

        assert_eq!(
            read_from(directory.path()),
            Some(Battery {
                percent: 100,
                state: State::Unknown,
            })
        );
    }

    #[test]
    fn every_state_has_the_suffix_the_card_shows() {
        assert_eq!(State::Discharging.label(), None);
        assert_eq!(State::Full.label(), Some("full"));
        assert_eq!(State::NotCharging.label(), Some("not charging"));
        assert_eq!(
            Battery {
                percent: 9,
                state: State::Discharging
            }
            .label(),
            "9%"
        );
    }
}
