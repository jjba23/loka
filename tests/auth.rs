// loka -- a Wayland lock screen and session authenticator written in Rust,
// GTK4 and GNU Guile Scheme
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! The lock screen's authentication boundary, without a display or a password.

use std::os::unix::fs::{MetadataExt, PermissionsExt};

use loka::auth::{self, PasswordPath, password_path};

#[test]
fn a_password_path_is_pam_then_the_helper_then_nothing() {
    // A stack this process verified is enough on its own, whatever the strict
    // setting says: the helper is only a stand-in for a stack that cannot run.
    assert_eq!(password_path(true, false, false), PasswordPath::Pam);
    assert_eq!(password_path(true, true, false), PasswordPath::Pam);
    assert_eq!(password_path(true, true, true), PasswordPath::Pam);

    // Without PAM, a machine with a helper and strict mode off can still check.
    assert_eq!(password_path(false, true, false), PasswordPath::Helper);
    assert_eq!(password_path(false, true, true), PasswordPath::None);
    assert_eq!(password_path(false, false, false), PasswordPath::None);
}

#[test]
fn candidates_exist_and_are_searched_host_first() {
    let paths = auth::candidates();

    assert!(paths.len() >= 2, "the loader's own search is always last");

    // The last entries are bare sonames: the loader knows paths this list
    // cannot, and a store build needs it to find its own library.
    assert_eq!(paths.last().map(String::as_str), Some("libpam.2.dylib"));
    assert!(paths.iter().any(|path| path == "libpam.so.0"));

    for (index, path) in paths.iter().enumerate() {
        if path.contains('/') {
            assert!(path.starts_with('/'), "{path} is not absolute");
            assert!(path.contains("libpam"), "{path} is not a PAM library");
        }

        assert!(!paths[index + 1..].contains(path), "{path} repeats");
    }

    // A distribution library comes before the store copy the build linked
    // against: only the distribution one knows the host's setuid helper.
    let host = paths
        .iter()
        .position(|path| path == "/usr/lib64/libpam.so.0")
        .or_else(|| paths.iter().position(|path| path.contains("/usr/lib")));
    let store = paths.iter().position(|path| path.contains("/nix/store/"));

    if let (Some(host), Some(store)) = (host, store) {
        assert!(host < store, "the host library is tried first");
    }
}

#[test]
fn the_per_user_service_is_private_and_reusable() {
    let runtime = tempfile::tempdir().expect("a temporary runtime directory");
    let directory = auth::confdir(runtime.path()).expect("a writable runtime directory");

    assert_eq!(directory, runtime.path().join("loka").join("pam.d"));

    for path in [runtime.path().join("loka"), directory.clone()] {
        let mode = std::fs::metadata(&path)
            .expect("the service directory")
            .permissions()
            .mode()
            & 0o777;

        assert_eq!(mode, 0o700, "{} is not private", path.display());
    }

    let file = directory.join("loka-lock");
    let contents = std::fs::read_to_string(&file).expect("the service file");

    assert!(contents.contains("auth required pam_unix.so"));
    assert!(contents.contains("account required pam_unix.so"));

    let mode = std::fs::metadata(&file)
        .expect("the service file")
        .permissions()
        .mode()
        & 0o777;

    assert_eq!(mode, 0o600);

    // A second lock in the same session rewrites the same file, not another.
    assert_eq!(auth::confdir(runtime.path()), Some(directory));
}

#[test]
fn an_unsafe_runtime_directory_is_refused() {
    assert_eq!(auth::confdir(std::path::Path::new("")), None);
    assert_eq!(auth::confdir(std::path::Path::new("run/user/1000")), None);

    // A symlink where the service file goes.
    let runtime = tempfile::tempdir().expect("a temporary runtime directory");
    let directory = runtime.path().join("loka").join("pam.d");

    std::fs::create_dir_all(&directory).expect("the service directory");

    let elsewhere = runtime.path().join("elsewhere");

    std::fs::write(&elsewhere, "auth required pam_deny.so\n").expect("the decoy stack");

    std::os::unix::fs::symlink(&elsewhere, directory.join("loka-lock"))
        .expect("a symlink in the way");

    assert_eq!(auth::confdir(runtime.path()), None);

    // A symlink where a directory of the path goes: a PAM service another
    // location could swap would be a password thief.
    let linked = tempfile::tempdir().expect("a temporary runtime directory");
    let target = linked.path().join("target");

    std::fs::create_dir_all(&target).expect("the target directory");
    std::os::unix::fs::symlink(&target, linked.path().join("loka")).expect("a symlinked root");

    assert_eq!(auth::confdir(linked.path()), None);
}

#[test]
fn a_directory_others_can_write_is_made_private_or_refused() {
    let runtime = tempfile::tempdir().expect("a temporary runtime directory");
    let root = runtime.path().join("loka");

    std::fs::create_dir_all(&root).expect("the service directory");
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o777)).expect("a lax mode");

    // The mode is set rather than assumed: the directory may predate this call.
    let directory = auth::confdir(runtime.path()).expect("the directory is repaired");

    let mode = std::fs::metadata(&directory)
        .expect("the service directory")
        .permissions()
        .mode()
        & 0o777;

    assert_eq!(mode, 0o700);
}

#[test]
fn the_local_helper_is_a_privileged_root_file_or_absent() {
    let Some(helper) = auth::local_helper() else {
        // A build sandbox or a container without shadow simply has none.
        return;
    };

    let metadata = std::fs::metadata(&helper).expect("the helper");

    assert!(metadata.is_file());
    assert_eq!(metadata.uid(), 0);
    assert!(
        metadata.mode() & 0o6000 != 0,
        "{helper} grants no privilege, so it cannot read the shadow database"
    );
    assert_eq!(
        metadata.mode() & 0o022,
        0,
        "{helper} is group/world writable"
    );
}

#[test]
fn the_session_user_is_the_process_owner() {
    let user = auth::session_user().expect("the process's own account");

    assert!(!user.is_empty());
    assert!(!user.contains(' '));
}

#[test]
fn the_helper_needs_no_strict_mode_and_a_trustworthy_helper() {
    // The rule is only consulted when no PAM stack could check a password, so
    // a refusal here never overrides a stack that works.
    assert!(auth::fallback_allowed(false, true));
    assert!(!auth::fallback_allowed(true, true));
    assert!(!auth::fallback_allowed(false, false));
}

#[test]
fn strict_mode_reads_the_documented_spellings() {
    for value in ["1", "true", "TRUE", "yes", "On", " on "] {
        assert!(auth::strict_from_value(Some(value)), "{value}");
    }

    for value in ["", "0", "false", "off", "no", "strictly"] {
        assert!(!auth::strict_from_value(Some(value)), "{value}");
    }

    assert!(!auth::strict_from_value(None));
}

#[test]
fn the_capability_says_whether_a_password_can_be_checked() {
    let password = auth::Capability::Pam {
        library: "/usr/lib64/libpam.so.0".to_owned(),
        service: "login".to_owned(),
        modules: std::path::PathBuf::from("/usr/lib64/security"),
    };

    assert!(password.checks_passwords());
    assert!(password.summary().contains("login"));

    let helper = auth::Capability::Helper {
        helper: "/usr/sbin/unix_chkpwd".to_owned(),
    };

    assert!(helper.checks_passwords());

    let none = auth::Capability::NoPassword {
        reason: "nothing can check a password".to_owned(),
    };

    assert!(!none.checks_passwords());
    assert!(none.summary().contains("no password can be checked"));
}
