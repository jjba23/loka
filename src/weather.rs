// loka -- a lock screen and session authenticator written in Rust, GTK4 and
// GNU Guile Scheme
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! The weather card's data.
//!
//! The card is off by default.  When it is on, a worker thread asks wttr.in
//! over HTTPS for the place the settings file names, with one fixed host, one
//! fixed request shape and a bounded response.  Nothing else in the lock screen
//! touches the network, and the lock screen never waits for this thread: the
//! card simply appears when an answer arrives.
//!
//! The service is asked for a plain-text line (`%t|%C|%l`: temperature,
//! condition, place), so no JSON parser, no shell and no second request are
//! involved.  A cached answer is drawn immediately on the next lock and is
//! refreshed in the background when it is older than `weather-refresh`.
//!
//! A failure is not an error a user has to dismiss: the last good answer stays
//! on screen, or the card says it is unavailable.  The lock itself never
//! depends on this module.

use std::fs;
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gtk4::gio;
use gtk4::prelude::*;

use crate::theme::WeatherUnits;

/// The one host this module talks to.
pub const SERVICE: &str = "wttr.in";

/// The largest answer that is accepted, in bytes.
const MAX_RESPONSE: usize = 64 * 1024;

/// The largest cache file that is read, in bytes.
const MAX_CACHE_BYTES: u64 = 16 * 1024;

/// What the weather card shows.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Weather {
    /// The temperature, e.g. `10°C`.
    pub temp: String,
    /// The condition, e.g. `Mist`.
    pub condition: String,
    /// The place the service answered for.
    pub place: String,
}

impl Weather {
    /// The condition and place, as the card's second line.
    pub fn detail(&self) -> String {
        match (self.condition.is_empty(), self.place.is_empty()) {
            (false, false) => format!("{} · {}", self.condition, self.place),
            (false, true) => self.condition.clone(),
            (true, false) => self.place.clone(),
            (true, true) => "weather".to_owned(),
        }
    }
}

/// One answer from the worker thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Update {
    /// An answer, from the cache or the service.
    Ready(Weather),
    /// No answer, and no cached answer either.
    Failed,
    /// The worker finished after a ready answer; this is not a failure.
    Done,
}

/// Start a worker that sends the cached weather and then, when it is stale, a
/// fresh one.  The thread stops when the receiver is dropped.
pub fn spawn(
    location: String,
    units: WeatherUnits,
    refresh_secs: u32,
    cache: Option<PathBuf>,
) -> Receiver<Update> {
    let (sender, receiver) = mpsc::channel();

    std::thread::spawn(move || {
        let location = location.trim().to_owned();

        if location.is_empty() {
            let _ = sender.send(Update::Failed);

            return;
        }

        let cached = cache.as_deref().and_then(read_cache);

        if let Some((fetched_at, weather)) = &cached {
            if sender.send(Update::Ready(weather.clone())).is_err() {
                return;
            }

            if fetched_at.saturating_add(u64::from(refresh_secs)) > now() {
                let _ = sender.send(Update::Done);
                return;
            }
        }

        match fetch(&location, units) {
            Ok(weather) => {
                if let Some(path) = &cache {
                    write_cache(path, now(), &weather);
                }

                if sender.send(Update::Ready(weather)).is_err() {
                    return;
                }

                let _ = sender.send(Update::Done);
            }
            Err(error) => {
                log(&format!("could not fetch the weather: {error}"));

                // A stale answer can stay on screen, but the next attempt is
                // still a retry, not the configured refresh interval.
                let _ = sender.send(Update::Failed);
            }
        }
    });

    receiver
}

/// Where the last good answer is kept, under `$XDG_CACHE_HOME`.
pub fn cache_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|value| !value.is_empty())
                .map(|home| PathBuf::from(home).join(".cache"))
        })?;

    Some(base.join("loka").join("weather"))
}

/// Parse the one line wttr.in answers with.
///
/// The format is `%t|%C|%l`, so `+10°C|Mist|Oslo` is a good answer.  An HTML
/// error page, an empty answer and "unknown location" are not.
pub fn parse(body: &str) -> Option<Weather> {
    let line = body.lines().map(str::trim).find(|line| !line.is_empty())?;
    let lowered = line.to_ascii_lowercase();

    if lowered.contains("<html") || lowered.contains("unknown location") {
        return None;
    }

    let mut parts = line.splitn(3, '|');
    let temp = clean(parts.next()?, 24);
    let condition = clean(parts.next().unwrap_or_default(), 80);
    let place = clean(parts.next().unwrap_or_default(), 80);

    if !temp.chars().any(|character| character.is_ascii_digit()) {
        return None;
    }

    Some(Weather {
        temp: temp.trim_start_matches('+').to_owned(),
        condition,
        place,
    })
}

/// The request path for a place and a unit system.
pub fn request_path(location: &str, units: WeatherUnits) -> String {
    let unit = match units {
        WeatherUnits::Metric => "m",
        WeatherUnits::Imperial => "u",
    };

    format!(
        "/{}?format=%t%7C%C%7C%l&{unit}",
        percent_encode(location.trim())
    )
}

/// Percent-encode a place name for the request path.
pub fn percent_encode(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());

    for byte in value.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(char::from(*byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }

    encoded
}

/// The body of an HTTP response, after the status and headers.
///
/// Handles `Content-Length`, `Transfer-Encoding: chunked` and a connection
/// that simply closes.  A non-2xx status is not a body.
pub fn http_body(response: &[u8]) -> Option<String> {
    let (head_end, separator) = find(response, b"\r\n\r\n")
        .map(|index| (index, 4))
        .or_else(|| find(response, b"\n\n").map(|index| (index, 2)))?;
    let head = std::str::from_utf8(&response[..head_end]).ok()?;
    let mut lines = head.lines();
    let status = lines.next()?;
    let code = status.split_whitespace().nth(1)?.parse::<u16>().ok()?;

    if !(200..300).contains(&code) {
        return None;
    }

    let mut chunked = false;
    let mut length = None;

    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };

        match name.trim().to_ascii_lowercase().as_str() {
            "transfer-encoding" if value.to_ascii_lowercase().contains("chunked") => {
                chunked = true;
            }
            "content-length" => length = value.trim().parse::<usize>().ok(),
            _ => {}
        }
    }

    let body = response.get(head_end + separator..)?;
    let bytes = if chunked {
        dechunk(body)?
    } else if let Some(length) = length {
        body.get(..length.min(body.len()))?.to_vec()
    } else {
        body.to_vec()
    };

    if bytes.len() > MAX_RESPONSE {
        return None;
    }

    Some(String::from_utf8_lossy(&bytes).trim().to_owned())
}

fn fetch(location: &str, units: WeatherUnits) -> Result<Weather, String> {
    let client = gio::SocketClient::new();

    // HTTPS only, no proxy auto-detection: the request is one GET to one host.
    client.set_tls(true);
    client.set_timeout(10);
    client.set_enable_proxy(false);

    let cancellable = gio::Cancellable::new();
    let watchdog = cancellable.clone();

    // A read on a stalled TLS stream is bounded by cancelling it from a second
    // thread; the worker itself is already off the UI thread.
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(15));
        watchdog.cancel();
    });

    let connection = client
        .connect_to_host(SERVICE, 443, Some(&cancellable))
        .map_err(|error| format!("could not reach {SERVICE}: {error}"))?;
    let request = format!(
        "GET {} HTTP/1.0\r\nHost: {SERVICE}\r\nUser-Agent: loka/{}\r\nAccept: text/plain\r\nConnection: close\r\n\r\n",
        request_path(location, units),
        env!("CARGO_PKG_VERSION")
    );
    let output = connection.output_stream();
    let (written, error) = output
        .write_all(request.as_bytes(), Some(&cancellable))
        .map_err(|error| format!("could not send the request: {error}"))?;

    if let Some(error) = error {
        return Err(format!("could not send the request: {error}"));
    }

    if written < request.len() {
        return Err("the request was cut short".to_owned());
    }

    let input = connection.input_stream();
    let mut response = Vec::new();

    loop {
        let bytes = input
            .read_bytes(4096, Some(&cancellable))
            .map_err(|error| format!("could not read the answer: {error}"))?;

        if bytes.is_empty() {
            break;
        }

        response.extend_from_slice(&bytes);

        if response.len() > MAX_RESPONSE {
            return Err("the answer was larger than the lock screen accepts".to_owned());
        }
    }

    let body = http_body(&response)
        .ok_or_else(|| "the weather service did not answer with a page".to_owned())?;

    parse(&body).ok_or_else(|| "the weather service did not answer with weather".to_owned())
}

fn read_cache(path: &Path) -> Option<(u64, Weather)> {
    let metadata = fs::symlink_metadata(path).ok()?;

    // The cache is a plain file this program wrote, not a symlink to a device
    // or a file that happens to be enormous.
    if !metadata.file_type().is_file() || metadata.len() > MAX_CACHE_BYTES {
        return None;
    }

    let text = fs::read_to_string(path).ok()?;
    let mut fetched = None;
    let mut weather = Weather::default();

    for line in text.lines() {
        let Some((key, value)) = line.split_once(' ') else {
            continue;
        };

        match key {
            "fetched" => fetched = value.trim().parse::<u64>().ok(),
            "temp" => weather.temp = clean(value, 24),
            "condition" => weather.condition = clean(value, 80),
            "place" => weather.place = clean(value, 80),
            _ => {}
        }
    }

    if weather.temp.is_empty() {
        return None;
    }

    Some((fetched?, weather))
}

fn write_cache(path: &Path, fetched: u64, weather: &Weather) {
    let Some(directory) = path.parent() else {
        return;
    };

    if fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
        return;
    }

    if fs::create_dir_all(directory).is_err() {
        return;
    }

    let _ = fs::set_permissions(
        directory,
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    );

    let body = format!(
        "loka-weather 1\nfetched {fetched}\ntemp {}\ncondition {}\nplace {}\n",
        weather.temp, weather.condition, weather.place
    );
    let written = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .and_then(|mut file| file.write_all(body.as_bytes()));

    if written.is_err() {
        log("could not cache the weather");
    }
}

fn dechunk(data: &[u8]) -> Option<Vec<u8>> {
    let mut body = Vec::new();
    let mut cursor = 0;

    loop {
        let line_end = data.get(cursor..)?.iter().position(|byte| *byte == b'\n')? + cursor;
        let line = std::str::from_utf8(&data[cursor..line_end])
            .ok()?
            .trim_end_matches('\r');
        let size = usize::from_str_radix(line.split(';').next()?.trim(), 16).ok()?;

        cursor = line_end + 1;

        if size == 0 {
            return Some(body);
        }

        let chunk_end = cursor.checked_add(size)?;

        body.extend_from_slice(data.get(cursor..chunk_end)?);
        cursor = chunk_end;

        // The CRLF after each chunk is part of the framing, not the body.
        if data.get(cursor..cursor.checked_add(2)?) == Some(b"\r\n") {
            cursor += 2;
        } else if data.get(cursor) == Some(&b'\n') {
            cursor += 1;
        } else {
            return None;
        }

        if body.len() > MAX_RESPONSE {
            return None;
        }
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn clean(value: &str, maximum: usize) -> String {
    value
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .take(maximum)
        .collect::<String>()
        .trim()
        .to_owned()
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn log(message: &str) {
    eprintln!("loka-lock: weather: {message}");
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{
        Update, Weather, http_body, parse, percent_encode, read_cache, request_path, spawn,
    };
    use crate::theme::WeatherUnits;

    #[test]
    fn a_plain_text_answer_is_read() {
        let weather = parse("+10°C|Mist|Oslo\n").expect("weather");

        assert_eq!(weather.temp, "10°C");
        assert_eq!(weather.condition, "Mist");
        assert_eq!(weather.place, "Oslo");
        assert_eq!(weather.detail(), "Mist · Oslo");
    }

    #[test]
    fn an_error_page_is_not_weather() {
        assert!(parse("<html><body>502</body></html>").is_none());
        assert!(parse("Unknown location; please try ~Oslo").is_none());
        assert!(parse("").is_none());
        assert!(parse("Mist|Oslo").is_none());
    }

    #[test]
    fn a_place_is_encoded_for_the_request() {
        assert_eq!(percent_encode("Oslo"), "Oslo");
        assert_eq!(percent_encode("New York"), "New%20York");
        assert_eq!(percent_encode("São Paulo"), "S%C3%A3o%20Paulo");
        assert_eq!(
            request_path("New York", WeatherUnits::Imperial),
            "/New%20York?format=%t%7C%C%7C%l&u"
        );
    }

    #[test]
    fn a_content_length_response_is_read() {
        let response = b"HTTP/1.1 200 OK\r\nContent-Length: 14\r\n\r\n+10\xc2\xb0C|Mist|Os";

        assert_eq!(http_body(response).as_deref(), Some("+10°C|Mist|Os"));
    }

    #[test]
    fn a_chunked_response_is_read() {
        let response = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\n+10\xc2\xb0\r\n2\r\nC|\r\n4\r\nMist\r\n0\r\n\r\n";

        assert_eq!(http_body(response).as_deref(), Some("+10°C|Mist"));
    }

    #[test]
    fn a_non_2xx_answer_has_no_body() {
        assert!(http_body(b"HTTP/1.1 500 nope\r\nContent-Length: 2\r\n\r\nno").is_none());
    }

    #[test]
    fn the_cache_round_trips() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("weather");
        let weather = Weather {
            temp: "10°C".to_owned(),
            condition: "Mist".to_owned(),
            place: "Oslo".to_owned(),
        };

        super::write_cache(&path, 1_700_000_000, &weather);

        let (fetched, read) = read_cache(&path).expect("a cached answer");

        assert_eq!(fetched, 1_700_000_000);
        assert_eq!(read, weather);
    }

    #[test]
    fn a_fresh_cache_answers_and_finishes_without_a_fetch() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("weather");
        let weather = Weather {
            temp: "10°C".to_owned(),
            condition: "Mist".to_owned(),
            place: "Oslo".to_owned(),
        };

        super::write_cache(&path, super::now(), &weather);

        let receiver = spawn("Oslo".to_owned(), WeatherUnits::Metric, 900, Some(path));
        let timeout = Duration::from_secs(2);

        assert_eq!(
            receiver.recv_timeout(timeout).expect("the cached answer"),
            Update::Ready(weather)
        );
        assert_eq!(
            receiver
                .recv_timeout(timeout)
                .expect("the end of the cycle"),
            Update::Done
        );
        assert!(receiver.recv_timeout(timeout).is_err());
    }

    #[test]
    fn an_empty_place_fails_without_a_request() {
        let receiver = spawn(String::new(), WeatherUnits::Metric, 900, None);

        assert_eq!(receiver.recv().expect("one answer"), Update::Failed);
    }

    #[test]
    fn a_live_request_answers_when_asked_for() {
        if std::env::var_os("LOKA_NETWORK_TESTS").is_none() {
            return;
        }

        let weather = super::fetch("Oslo", WeatherUnits::Metric).expect("a live answer");

        assert!(!weather.temp.is_empty());
        assert!(!weather.detail().is_empty());
    }
}
