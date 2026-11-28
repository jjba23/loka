;; hasp -- a lock screen and session authenticator written in Rust, GTK4 and
;; GNU Guile Scheme
;;
;; SPDX-License-Identifier: MIT
;; Copyright © Josep Bigorra <jjbigorra@gmail.com>

(use-modules (guix packages)
             (gnu)
             (gnu packages)
             (gnu packages admin)
             (gnu packages build-tools)
             (gnu packages glib)
             (gnu packages gtk)
             (gnu packages guile)
             (gnu packages linux)
             (gnu packages pkg-config)
             (gnu packages rust)
             (gnu packages xorg))

(packages->manifest
 (list guile-3.0
       (list rust "out")
       (list rust "cargo")
       (list rust "tools")
       (list rust "rust-src")
       pkg-config
       wayland
       gtk
       gtk4-layer-shell
       linux-pam
       dbus
       xvfb-run
       ;; `libtiff-4.pc` names liblzma in Requires.private.
       xz
       adwaita-icon-theme
       coreutils
       procps
       util-linux))
