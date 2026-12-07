#
# spec file for package loka
#
# Copyright (c) 2026 SUSE LLC and contributors
#
# All modifications and additions to the file contributed by third parties
# remain the property of their copyright owners, unless otherwise agreed
# upon. The license for this file, and modifications and additions to the
# file, is the same license as for the pristine package itself (unless the
# license for the pristine package is not an Open Source License, in which
# case the license is the MIT License). An "Open Source License" is a
# license that conforms to the Open Source Definition (Version 1.9)
# published by the Open Source Initiative.

# Please submit bugfixes or comments via http://bugs.opensuse.org/
#

Name:           loka
Version:        0.7.2
Release:        0
Summary:        Wayland lock screen and session authenticator in Rust and GNU Guile Scheme
License:        MIT
URL:            https://github.com/jjba23/loka
Source0:        %{name}-%{version}.tar.gz
BuildRequires:  cargo
BuildRequires:  gcc
BuildRequires:  pkgconfig
BuildRequires:  pkgconfig(glib-2.0)
BuildRequires:  pkgconfig(gtk4)
BuildRequires:  pkgconfig(gtk4-layer-shell-0)
BuildRequires:  pkgconfig(guile-3.0)
BuildRequires:  pkgconfig(pam)
BuildRequires:  pkgconfig(wayland-client)
BuildRequires:  rust
BuildRequires:  xvfb
BuildRequires:  xauth
# The shared libraries are rpm's to name: its ELF dependency generator
# writes the soname requires, and the package that provides one is called
# libgtk-4-1 on openSUSE and gtk4 on Fedora.  The two here are the
# runtime pieces that carry no soname.
Requires:       guile
Requires:       hicolor-icon-theme
Requires:       pam

%description
loka covers the session and will not let go: it asks the compositor for
ext-session-lock-v1, falls back to a layer-shell surface where the protocol is
missing, and verifies the password through PAM.

Its colours and layout are described in a GNU Guile Scheme theme that loka
evaluates itself with libguile, and a settings file that is missing or broken
still leaves a working lock: a colour is never a reason to leave a session
unlocked.  The reviewed PAM stack ships as documentation at
/usr/share/doc/loka/pam/loka-lock, never as /etc/pam.d/loka-lock; without it
loka borrows a session stack, writes a private pam_unix service, or falls back
to unix_chkpwd, in that order.

%prep
%autosetup

%build
# rpm 4.20 and later extract into a per-package build directory and leave
# the working directory there; older versions leave it one level above.
[ -d %{name}-%{version} ] && cd %{name}-%{version} || true

# `cargo build' fetches crates.io, which an OBS build cannot reach: vendor the
# registry (the cargo_vendor service, or cargo vendor plus a .cargo/config.toml
# source replacement) and add --offline to this command and to %check.
cargo build --release --locked --bin loka

%check
# rpm 4.20 and later extract into a per-package build directory and leave
# the working directory there; older versions leave it one level above.
[ -d %{name}-%{version} ] && cd %{name}-%{version} || true

# A lock test that never maps a window still needs a display, and GLib must not
# write dconf state into the build user's home.
export HOME=%{_builddir}/home
export XDG_RUNTIME_DIR=%{_builddir}/home
export GTK_A11Y=test GDK_BACKEND=x11 GSK_RENDERER=cairo
mkdir -p "$HOME"
# The tests find the source tree's scheme/ through the debug build's
# manifest directory; spell the path out for Guile as well, so the check
# does not depend on which profile the test binary was built with.
export GUILE_LOAD_PATH="$PWD/scheme${GUILE_LOAD_PATH:+:$GUILE_LOAD_PATH}"
xvfb-run -a cargo test --locked

%install
# rpm 4.20 and later extract into a per-package build directory and leave
# the working directory there; older versions leave it one level above.
[ -d %{name}-%{version} ] && cd %{name}-%{version} || true

# One installer for every recipe: scripts/install.sh stages the binary, the two
# Scheme modules, the reviewed PAM stack as documentation, the documents and the
# licence.
scripts/install.sh --prefix /usr --destdir %{buildroot} --no-build

%files
%license %{_datadir}/licenses/%{name}/LICENSE
%{_datadir}/doc/%{name}
%{_bindir}/loka
%dir %{_datadir}/guile
%dir %{_datadir}/guile/site
%dir %{_datadir}/guile/site/3.0
%{_datadir}/guile/site/3.0/loka

%changelog
* Mon Dec 07 2026 Josep Bigorra <jjbigorra@gmail.com> - 0.7.2
- Pin Guix master.
* Wed Dec 02 2026 Josep Bigorra <jjbigorra@gmail.com> - 0.7.1
- Builds against Guix master at ecbebf72; nothing else changed.
* Tue Dec 01 2026 Josep Bigorra <jjbigorra@gmail.com> - 0.7.0
- Video and animated-GIF lock-screen backgrounds, frosted/solid/ghost surface presets, and a native --set-background setup command.
* Tue Dec 01 2026 Josep Bigorra <jjbigorra@gmail.com> - 0.6.0
- Frosted glass, visual options and opt-in secure mini widgets: blurred wallpapers, translucent panels, MPRIS music, weather and battery cards, and a safe --preview.
* Mon Nov 30 2026 Josep Bigorra <jjbigorra@gmail.com> - 0.5.5
- The release logic is one ritual, the same in every project: `maak release' writes the copies, the notes, the commit, the tag, the push and the release on the forge.
* Mon Nov 30 2026 Josep Bigorra <jjbigorra@gmail.com> - 0.5.4
- Continuous integration: every pull request now runs the suite on Byggsteg

* Mon Nov 30 2026 Josep Bigorra <jjbigorra@gmail.com> - 0.5.3
- The badges are the crystal-glass set of ggg 2.4.0
* Sun Nov 29 2026 Josep Bigorra <jjbigorra@gmail.com> - 0.5.2
- New upstream release: the container harness builds and installs the package
  on Void Linux with xbps-src, and checks the Debian package harder
* Sun Nov 29 2026 Josep Bigorra <jjbigorra@gmail.com> - 0.5.1
- New upstream release: the packaging fixes the container runs turned up
- Find the source directory on rpm 4.20 and later, and give %check the source
  tree's scheme/ directory
- Name no libraries here: rpm's ELF generator writes the soname requires
* Sun Nov 29 2026 Josep Bigorra <jjbigorra@gmail.com> - 0.4.0
- Initial package: the lock screen, the (loka config) settings language and the
  (loka theme) module, staged by scripts/install.sh
- The reviewed PAM stack is installed as documentation under
  /usr/share/doc/loka/pam/, never as /etc/pam.d/loka-lock
