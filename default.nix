# hasp -- a lock screen and session authenticator written in Rust, GTK4 and
# GNU Guile Scheme
#
# SPDX-License-Identifier: MIT
# Copyright © Josep Bigorra <jjbigorra@gmail.com>

{
  lib,
  rustPlatform,
  pkg-config,
  gtk4,
  gtk4-layer-shell,
  guile,
  pam,
  wayland,
  xvfb-run,
  dbus,
  fontconfig,
  hicolor-icon-theme,
  adwaita-icon-theme,
  mesa,
}:

rustPlatform.buildRustPackage (finalAttrs: {
  pname = "hasp";
  version = "0.3.0";

  src = lib.cleanSourceWith {
    src = ./.;
    filter =
      path: type:
      let
        base = baseNameOf (toString path);
      in
      !(builtins.elem (toString path) [ (toString ./target) ])
      && !(builtins.elem base [ "result" "dist" ".direnv" ])
      && lib.cleanSourceFilter path type;
  };

  cargoLock.lockFile = ./Cargo.lock;

  nativeBuildInputs = [ pkg-config ];

  buildInputs = [
    gtk4
    gtk4-layer-shell
    guile
    pam
    wayland
    mesa
  ];

  doCheck = true;

  nativeCheckInputs = [
    xvfb-run
    dbus
    fontconfig
    hicolor-icon-theme
    adwaita-icon-theme
    guile
  ];

  # A test binary that never maps a window still needs a display, and GLib
  # must not write dconf state into the build user's home.
  checkPhase = ''
    runHook preCheck

    export HOME=$TMPDIR
    export XDG_RUNTIME_DIR=$TMPDIR
    export GTK_A11Y=test
    export GDK_BACKEND=x11
    export GSK_RENDERER=cairo

    xvfb-run -a cargo test --locked

    runHook postCheck
  '';

  postInstall = ''
    install -d $out/share/guile/site/3.0
    cp -R $src/scheme/hasp $out/share/guile/site/3.0/hasp
    install -Dm644 $src/packaging/pam/hasp-lock \
      $out/share/doc/hasp/pam/hasp-lock
    install -Dm644 $src/README.org $out/share/doc/hasp/README.org
    install -Dm644 $src/NEWS.org $out/share/doc/hasp/NEWS.org
    install -Dm644 $src/LICENSE $out/share/licenses/hasp/LICENSE
  '';

  meta = with lib; {
    description = "Wayland lock screen and session authenticator in Rust and Guile Scheme";
    homepage = "https://github.com/jjba23/hasp";
    license = licenses.mit;
    platforms = platforms.linux;
    mainProgram = "hasp";
  };
})
