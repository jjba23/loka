// loka -- a lock screen and session authenticator written in Rust, GTK4 and
// GNU Guile Scheme
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! The background paths, and the one command that writes one down.
//!
//! A background is a file the lock screen decodes itself: a still image in
//! [`Kind::Image`], a movie or an animated GIF in [`Kind::Video`].  Nothing
//! here starts another program, and nothing here depends on a wallpaper engine.
//!
//! `loka --set-background PATH` appends a marked `(loka! ...)` form to the
//! settings file instead of asking the user to hand-write Scheme.  Appending
//! is deliberate: a later form wins in Scheme, existing comments and settings
//! stay untouched, and the file remains a file the user can read and edit.
//! Repeating the command appends another block; the last one is what the lock
//! screen uses.

use std::fmt::Write as _;
use std::fs;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

/// What a background file is, as far as its name can tell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Image,
    Video,
    Unknown,
}

/// Still-image formats GDK can load.
pub const IMAGE_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "webp", "avif", "bmp", "tif", "tiff", "svg",
];

/// Moving backgrounds.  GIF is here because GTK's media backend animates it;
/// a still GIF is displayed as its first frame, which is still the right
/// picture.
pub const VIDEO_EXTENSIONS: &[&str] = &[
    "mp4", "webm", "mkv", "mov", "m4v", "ogv", "avi", "mpg", "mpeg", "gif",
];

/// The kind a path's extension names, ignoring case.
pub fn kind_for_path(path: impl AsRef<Path>) -> Kind {
    let Some(extension) = path.as_ref().extension().and_then(|value| value.to_str()) else {
        return Kind::Unknown;
    };

    if IMAGE_EXTENSIONS
        .iter()
        .any(|candidate| extension.eq_ignore_ascii_case(candidate))
    {
        Kind::Image
    } else if VIDEO_EXTENSIONS
        .iter()
        .any(|candidate| extension.eq_ignore_ascii_case(candidate))
    {
        Kind::Video
    } else {
        Kind::Unknown
    }
}

impl Kind {
    /// A word for the command's report.
    pub fn name(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Video => "video",
            Self::Unknown => "unknown",
        }
    }
}

/// What `--set-background` did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Applied {
    pub config: PathBuf,
    pub source: PathBuf,
    pub kind: Kind,
}

/// Resolve `source`, decide what it is, and append the matching form to
/// `config`.
pub fn set(config: &Path, source: &Path) -> Result<Applied, String> {
    let source = expand_tilde(source);
    let source = fs::canonicalize(&source)
        .map_err(|error| format!("could not find {}: {error}", source.display()))?;
    let Some(source_text) = source.to_str() else {
        return Err(format!(
            "{} is not valid UTF-8; Scheme strings cannot represent this path",
            source.display()
        ));
    };
    let metadata = fs::metadata(&source)
        .map_err(|error| format!("could not read {}: {error}", source.display()))?;

    if !metadata.is_file() {
        return Err(format!(
            "{} is not a regular file; a background must be a file, not a device or a directory",
            source.display()
        ));
    }

    let kind = kind_for_path(&source);

    if kind == Kind::Unknown {
        return Err(format!(
            "{} has no known image or video extension; use one of: {}",
            source.display(),
            known_extensions().join(", ")
        ));
    }

    // An image replaces a video, so setting one after the other switches.
    // A video leaves an existing image in place: it wins while it plays and
    // the image is the fallback when this machine cannot decode it.
    let existing = match fs::read_to_string(config) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => {
            return Err(format!(
                "could not read the settings file {}: {error}",
                config.display()
            ));
        }
    };
    let directory = match config.parent() {
        Some(directory) if !directory.as_os_str().is_empty() => directory,
        _ => Path::new("."),
    };

    fs::create_dir_all(directory).map_err(|error| {
        format!(
            "could not create the settings directory {}: {error}",
            directory.display()
        )
    })?;

    let mut addition = String::new();

    if !existing.is_empty() && !existing.ends_with('\n') {
        addition.push('\n');
    }

    addition.push_str("\n;; loka --set-background\n");

    if !imports_config(&existing) {
        addition.push_str("(use-modules (loka config))\n\n");
    }

    match kind {
        Kind::Image => {
            let _ = writeln!(
                addition,
                "(loka! #:background-video \"\" #:background-image {})",
                scheme_string(source_text)
            );
        }
        Kind::Video => {
            let _ = writeln!(
                addition,
                "(loka! #:background-video {})",
                scheme_string(source_text)
            );
        }
        Kind::Unknown => unreachable!("unknown kinds were refused above"),
    }

    fs::OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(config)
        .and_then(|mut file| std::io::Write::write_all(&mut file, addition.as_bytes()))
        .map_err(|error| {
            format!(
                "could not update the settings file {}: {error}",
                config.display()
            )
        })?;

    Ok(Applied {
        config: config.to_owned(),
        source,
        kind,
    })
}

/// True when the file has a real top-level `(use-modules ... (loka config))`
/// form, not merely a comment or a string mentioning one.  A multiline import
/// may be missed, which only adds a harmless duplicate import.
fn imports_config(text: &str) -> bool {
    text.lines().any(|line| {
        let line = line.trim_start();

        line.starts_with("(use-modules") && line.contains("(loka config)")
    })
}

/// Escape a path as a Scheme string.  The settings file is evaluated, so a
/// quote or a backslash in a filename must not be able to end the string.
pub fn scheme_string(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len() + 2);

    escaped.push('"');

    for character in value.chars() {
        match character {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\\\""),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\t' => escaped.push_str("\\t"),
            other => escaped.push(other),
        }
    }

    escaped.push('"');

    escaped
}

/// Expand a leading `~/` the way the lock screen expands a settings path.
/// The shell normally does this, but a quoted argument should work too.
fn expand_tilde(path: &Path) -> PathBuf {
    if let Some(value) = path.to_str()
        && let Some(rest) = value.strip_prefix("~/")
        && let Some(home) = std::env::var_os("HOME").filter(|value| !value.is_empty())
    {
        return PathBuf::from(home).join(rest);
    }

    path.to_owned()
}

fn known_extensions() -> Vec<&'static str> {
    let mut extensions = Vec::new();

    for extension in IMAGE_EXTENSIONS.iter().chain(VIDEO_EXTENSIONS) {
        if !extensions.contains(extension) {
            extensions.push(*extension);
        }
    }

    extensions
}

#[cfg(test)]
mod tests {
    use super::{Kind, kind_for_path, scheme_string, set};

    #[test]
    fn extensions_are_classified_without_case() {
        assert_eq!(kind_for_path("wall.PNG"), Kind::Image);
        assert_eq!(kind_for_path("wall.jpg"), Kind::Image);
        assert_eq!(kind_for_path("wall.webm"), Kind::Video);
        assert_eq!(kind_for_path("loop.gif"), Kind::Video);
        assert_eq!(kind_for_path("wall.txt"), Kind::Unknown);
        assert_eq!(kind_for_path("wall"), Kind::Unknown);
    }

    #[test]
    fn a_path_becomes_a_quoted_scheme_string() {
        assert_eq!(scheme_string("/tmp/a b.png"), "\"/tmp/a b.png\"");
        assert_eq!(
            scheme_string("/tmp/a\"b\\c.png"),
            "\"/tmp/a\\\"b\\\\c.png\""
        );
        assert_eq!(scheme_string("/tmp/a\nb.png"), "\"/tmp/a\\nb.png\"");
    }

    #[test]
    fn an_image_is_appended_to_an_existing_file() {
        let directory = tempfile::tempdir().expect("tempdir");
        let config = directory.path().join("settings.scm");
        let picture = directory.path().join("wall.png");

        std::fs::write(
            &config,
            "(use-modules (loka config))\n(loka! #:panel \"#000000\")",
        )
        .expect("settings");
        std::fs::write(&picture, b"not really a png").expect("picture");

        let applied = set(&config, &picture).expect("applied");

        assert_eq!(applied.kind, Kind::Image);

        let text = std::fs::read_to_string(&config).expect("settings read");

        assert!(text.contains("(loka! #:background-video \"\" #:background-image"));
        assert!(text.contains(&picture.to_string_lossy().into_owned()));
        assert_eq!(text.matches("(use-modules (loka config))").count(), 1);
        assert!(text.contains(";; loka --set-background"));
        assert_eq!(applied.config, config);
    }

    #[test]
    fn a_comment_is_not_mistaken_for_an_import() {
        let directory = tempfile::tempdir().expect("tempdir");
        let config = directory.path().join("settings.scm");
        let picture = directory.path().join("wall.png");

        std::fs::write(
            &config,
            ";; (use-modules (loka config)) -- just an example in a comment\n",
        )
        .expect("settings");
        std::fs::write(&picture, b"picture").expect("picture");

        set(&config, &picture).expect("applied");

        let text = std::fs::read_to_string(&config).expect("settings read");
        let imports = text
            .lines()
            .filter(|line| {
                let line = line.trim_start();

                line.starts_with("(use-modules") && line.contains("(loka config)")
            })
            .count();

        assert_eq!(imports, 1);
        assert!(text.contains("(loka! #:background-video \"\" #:background-image"));
    }

    #[test]
    fn a_video_leaves_the_image_as_its_fallback() {
        let directory = tempfile::tempdir().expect("tempdir");
        let config = directory.path().join("settings.scm");
        let picture = directory.path().join("wall.png");
        let video = directory.path().join("rain.mp4");

        std::fs::write(&picture, b"picture").expect("picture");
        std::fs::write(&video, b"video").expect("video");
        set(&config, &picture).expect("image first");
        set(&config, &video).expect("video second");

        let text = std::fs::read_to_string(&config).expect("settings");
        let video_form = text
            .lines()
            .find(|line| line.starts_with("(loka! #:background-video \"") && !line.contains("\"\""))
            .expect("a video form");

        assert!(video_form.contains("rain.mp4"));
        assert!(text.contains("(loka! #:background-video \"\" #:background-image"));
    }

    #[test]
    fn a_non_utf8_path_is_refused_before_the_config_is_touched() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;

        let directory = tempfile::tempdir().expect("tempdir");
        let config = directory.path().join("settings.scm");
        let picture = directory
            .path()
            .join(OsString::from_vec(b"wall-\xff.png".to_vec()));

        std::fs::write(&picture, b"picture").expect("picture");

        let error = set(&config, &picture).expect_err("a non-UTF-8 path is refused");

        assert!(error.contains("UTF-8"), "{error}");
        assert!(!config.exists());
    }

    #[test]
    fn a_video_key_is_chosen_and_a_missing_file_is_refused() {
        let directory = tempfile::tempdir().expect("tempdir");
        let config = directory.path().join("nested/settings.scm");
        let video = directory.path().join("loop.mp4");

        std::fs::write(&video, b"not really a video").expect("video");

        let applied = set(&config, &video).expect("applied");

        assert_eq!(applied.kind, Kind::Video);

        let text = std::fs::read_to_string(&config).expect("created settings");

        assert!(text.contains("(use-modules (loka config))"));
        assert!(text.contains("(loka! #:background-video"));

        assert!(set(&config, &directory.path().join("missing.png")).is_err());
        assert!(set(&config, &config).is_err());
    }
}
