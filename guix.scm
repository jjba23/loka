;; loka -- a lock screen and session authenticator written in Rust, GTK4 and
;; GNU Guile Scheme
;;
;; SPDX-License-Identifier: MIT
;; Copyright © Josep Bigorra <jjbigorra@gmail.com>

(use-modules (guix packages)
             (guix gexp)
             (guix git-download)
             (guix import crate)
             (guix build-system cargo)
             ((guix licenses)
              #:prefix license:)
             (gnu packages admin)
             (gnu packages freedesktop)
             (gnu packages glib)
             (gnu packages gtk)
             (gnu packages guile)
             (gnu packages linux)
             (gnu packages pkg-config)
             (gnu packages xorg))

(define %source-dir
  (dirname (current-filename)))

(define-public loka
  (package
    (name "loka")
    (version "0.5.3")
    (source
     (local-file %source-dir
                 #:recursive? #t
                 #:select? (git-predicate %source-dir)))
    (build-system cargo-build-system)
    (arguments
     '(#:cargo-package-crates '("loka")
       #:install-source? #f
       #:tests? #t
       #:phases
       (modify-phases %standard-phases
         (replace 'check
           (lambda* (#:key tests? #:allow-other-keys)
             (when tests?
               (setenv "HOME" (getcwd))
               (setenv "XDG_RUNTIME_DIR" (getcwd))
               (setenv "GTK_A11Y" "test")
               (setenv "GDK_BACKEND" "x11")
               (setenv "GSK_RENDERER" "cairo")
               (invoke "xvfb-run" "-a" "cargo" "test" "--locked"))))
         (replace 'install
           (lambda* (#:key outputs #:allow-other-keys)
             (let* ((out (assoc-ref outputs "out")))
               (install-file "target/release/loka"
                             (string-append out "/bin"))
               (install-file "scheme/loka/theme.scm"
                             (string-append out
                                            "/share/guile/site/3.0/loka"))
               (install-file "scheme/loka/config.scm"
                             (string-append out
                                            "/share/guile/site/3.0/loka"))
               (install-file "packaging/pam/loka-lock"
                             (string-append out "/share/doc/loka/pam"))
               (install-file "README.org"
                             (string-append out "/share/doc/loka"))
               (install-file "NEWS.org"
                             (string-append out "/share/doc/loka"))
               (install-file "LICENSE"
                             (string-append out "/share/licenses/loka"))))))))
    (native-inputs (list guile-3.0 pkg-config xvfb-run dbus))
    (inputs
     (append
      (cargo-inputs-from-lockfile "Cargo.lock")
      (list gtk gtk4-layer-shell guile-3.0 linux-pam wayland)))
    (home-page "https://github.com/jjba23/loka")
    (synopsis "Wayland lock screen and session authenticator")
    (description
     "Loka is a compositor-enforced Wayland lock screen with a layer-shell
fallback, a PAM conversation and a reviewed unix_chkpwd fallback, logind
triggers, and a GNU Guile Scheme theme.")
    (license license:expat)))

loka
