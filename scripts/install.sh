#!/usr/bin/env bash
# loka -- a lock screen and session authenticator written in Rust, GTK4 and
# GNU Guile Scheme
#
# SPDX-License-Identifier: MIT
# Copyright © Josep Bigorra <jjbigorra@gmail.com>
#
# Install loka under a prefix without a package manager.  A distribution
# recipe can use the same staging shape with --destdir.
set -euo pipefail
unset CDPATH

cd "$(dirname "${BASH_SOURCE[0]}")/.."
root=$PWD

usage() {
  cat <<'EOF'
Usage: scripts/install.sh [--prefix DIR] [--destdir DIR] [--binary PATH]
                          [--debug] [--no-build]

  --prefix DIR   install prefix (default: /usr/local)
  --destdir DIR  staging root, as used by package recipes (or $DESTDIR)
  --binary PATH  install this loka instead of building one
  --debug        install the debug profile
  --no-build     use the existing binary in the target directory
EOF
}

prefix=/usr/local
destdir=${DESTDIR:-}
binary=
debug=0
build=1

while [[ $# -gt 0 ]]; do
  case "$1" in
    --prefix)
      [[ $# -ge 2 ]] || { usage >&2; exit 2; }
      prefix=$2
      shift 2
      ;;
    --prefix=*)
      prefix=${1#--prefix=}
      shift
      ;;
    --destdir)
      [[ $# -ge 2 ]] || { usage >&2; exit 2; }
      destdir=$2
      shift 2
      ;;
    --destdir=*)
      destdir=${1#--destdir=}
      shift
      ;;
    --binary)
      [[ $# -ge 2 ]] || { usage >&2; exit 2; }
      binary=$2
      build=0
      shift 2
      ;;
    --binary=*)
      binary=${1#--binary=}
      build=0
      shift
      ;;
    --debug)
      debug=1
      shift
      ;;
    --no-build)
      build=0
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      printf 'install: unknown option %s\n' "$1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

if [[ $build -eq 1 ]]; then
  cargo build --locked --bin loka
  [[ $debug -eq 1 ]] || cargo build --locked --release --bin loka
fi

profile=release
[[ $debug -eq 1 ]] && profile=debug

if [[ -n "$binary" ]]; then
  [[ $binary = /* ]] || binary=$root/$binary
else
  binary=$root/target/$profile/loka
fi

[[ -x "$binary" ]] || {
  printf 'install: %s is missing; run without --no-build first\n' "$binary" >&2
  exit 1
}

if [[ -n "$destdir" ]]; then
  root=$destdir${prefix}
else
  root=$prefix
fi

install -Dm755 "$binary" "$root/bin/loka"
install -d "$root/share/guile/site/3.0"
cp -R "$PWD/scheme/loka" "$root/share/guile/site/3.0/loka"
install -Dm644 "$PWD/packaging/pam/loka-lock" \
  "$root/share/doc/loka/pam/loka-lock"
install -Dm644 "$PWD/README.org" "$root/share/doc/loka/README.org"
install -Dm644 "$PWD/NEWS.org" "$root/share/doc/loka/NEWS.org"
install -Dm644 "$PWD/LICENSE" "$root/share/licenses/loka/LICENSE"

printf 'installed loka to %s\n' "$root/bin/loka"
printf 'installed (loka config) and (loka theme) to %s\n' \
  "$root/share/guile/site/3.0/loka"
printf 'the PAM example is %s; review it before installing it as /etc/pam.d/loka-lock\n' \
  "$root/share/doc/loka/pam/loka-lock"
