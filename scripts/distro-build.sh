#!/usr/bin/env bash
# loka -- build the package on each distribution, in a container
#
# SPDX-License-Identifier: MIT
# Copyright © Josep Bigorra <jjbigorra@gmail.com>
#
# The recipes in packaging/ are the same tree staged four ways, and this script
# proves it on the distributions themselves: each recipe is run in its own
# container image, the resulting package is installed the way that distribution
# installs one, and the installed binary answers its headless checks.
#
# The working tree is copied in, not a tag, so what is tested is what is about
# to be committed.  Nothing outside dist/containers/ is written: a run keeps its
# script, its log and its artifacts in dist/containers/<distro>/.
#
# The toolchain is the crate's own rust-version, installed with rustup: several
# of these images ship a rustc older than edition 2024, which is the caveat the
# package recipes document too.
set -euo pipefail
unset CDPATH

cd "$(dirname "${BASH_SOURCE[0]}")/.."
root=$PWD
out=$root/dist/containers
# The cargo registry and the rustup toolchain are the same for every project
# and every distribution, so they live in the user cache rather than in each
# checkout's dist/ directory.
cache=${DISTRO_BUILD_CACHE:-${XDG_CACHE_HOME:-$HOME/.cache}/distro-build}

pkg=loka
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
msrv=$(sed -n 's/^rust-version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)

# The build inputs, in each distribution's own names: the lists that
# packaging/debian/control, packaging/opensuse/loka.spec and the PKGBUILD
# carry, so a name a recipe gets wrong fails here before it fails a user.
deps_debian="build-essential debhelper cargo rustc pkg-config libgtk-4-dev libgtk4-layer-shell-dev guile-3.0-dev libwayland-dev libpam0g-dev libglib2.0-dev xvfb xauth dbus hicolor-icon-theme adwaita-icon-theme"
deps_fedora="gcc gcc-c++ make pkgconf-pkg-config gtk4-devel gtk4-layer-shell-devel guile30-devel wayland-devel pam-devel glib2-devel xorg-x11-server-Xvfb cargo rust rpm-build tar"
deps_opensuse="gcc gcc-c++ make pkg-config gtk4-devel gtk4-layer-shell-devel guile-devel wayland-devel pam-devel glib2-devel xvfb cargo rust rpm-build tar"
deps_arch="base-devel glib2 gtk4 gtk4-layer-shell guile hicolor-icon-theme pam wayland cargo pkgconf rust xorg-server-xvfb"
deps_void="base-devel git findutils util-linux xz pkg-config gtk4-devel gtk4-layer-shell-devel guile-devel wayland-devel pam-devel rust cargo"

# The template's runtime dependencies, installed on Void so that a name its
# `depends` gets wrong fails this run instead of a user's install.
deps_void_runtime="gtk4 gtk4-layer-shell guile pam-libs hicolor-icon-theme adwaita-icon-theme"

# What the installed binary is asked: no display, no compositor, no settings
# file.  Each prints and exits, so a package that installed but cannot find its
# Scheme modules fails here.
smoke=(--version --print-settings)

distros=(debian ubuntu fedora opensuse arch void)

usage() {
  cat <<'EOF'
Usage: scripts/distro-build.sh [--list] [--distro NAME]... [--keep]

  --list           print the distributions this script knows
  --distro NAME    build only this one (repeatable)
  --keep           keep the copy of the tree the run built in

Without --distro every distribution in the list is built, one after another.
A failed run does not stop the others; the exit status is non-zero if any
failed.  Artifacts and logs stay in dist/containers/<distro>/.

Environment:
  CONTAINER_ENGINE   podman or docker (default: whichever is on $PATH)
  IMAGE_DEBIAN, IMAGE_UBUNTU, IMAGE_FEDORA, IMAGE_OPENSUSE, IMAGE_ARCH,
  IMAGE_VOID         override the image of one distribution
EOF
}

die() { printf 'distro-build: %s\n' "$*" >&2; exit 1; }

engine() {
  if [[ -n "${CONTAINER_ENGINE:-}" ]]; then
    printf '%s' "$CONTAINER_ENGINE"
  elif command -v podman >/dev/null 2>&1; then
    printf '%s' podman
  elif command -v docker >/dev/null 2>&1; then
    printf '%s' docker
  else
    die "no container engine: install podman or docker, or set CONTAINER_ENGINE"
  fi
}

image_of() {
  case "$1" in
    # loka calls gtk4-layer-shell's session-lock entry points, which arrived in
    # 1.2: Debian 13 ships 1.0.4, testing and unstable ship 1.3.0.
    debian) printf '%s' "${IMAGE_DEBIAN:-docker.io/library/debian:sid}" ;;
    ubuntu) printf '%s' "${IMAGE_UBUNTU:-docker.io/library/ubuntu:noble}" ;;
    fedora) printf '%s' "${IMAGE_FEDORA:-registry.fedoraproject.org/fedora:latest}" ;;
    opensuse) printf '%s' "${IMAGE_OPENSUSE:-registry.opensuse.org/opensuse/tumbleweed:latest}" ;;
    arch) printf '%s' "${IMAGE_ARCH:-docker.io/library/archlinux:latest}" ;;
    void) printf '%s' "${IMAGE_VOID:-ghcr.io/void-linux/void-glibc:latest}" ;;
    *) die "unknown distribution: $1" ;;
  esac
}

deps_of() {
  case "$1" in
    debian | ubuntu) printf '%s' "$deps_debian" ;;
    fedora) printf '%s' "$deps_fedora" ;;
    opensuse) printf '%s' "$deps_opensuse" ;;
    arch) printf '%s' "$deps_arch" ;;
    void) printf '%s' "$deps_void" ;;
  esac
}

# What every run shares: the tree, the toolchain, a source archive and the
# smoke checks.
prelude() {
  cat <<'EOS'
set -euxo pipefail

# Rootless podman maps container root onto a subuid on the host, which this user
# cannot delete or overwrite: hand the tree back before the container exits.
hand_back() { chmod -R a+rwX /work 2>/dev/null || true; }
trap hand_back EXIT

copy_tree() {
  mkdir -p /work
  tar -C /src --exclude=./target --exclude=./dist --exclude=./.git \
      --exclude=./result --exclude=./.direnv -cf - . |
    tar -C /work -xf -
  cd /work
}

rustup_toolchain() {
  export RUSTUP_HOME=/opt/rustup CARGO_HOME=/opt/cargo
  curl --proto '=https' --tlsv1.2 -fsSL https://sh.rustup.rs |
    env RUSTUP_INIT_SKIP_PATH_CHECK=yes sh -s -- -y --profile minimal \
      --default-toolchain "$MSRV" --no-modify-path
  export PATH="/opt/cargo/bin:$PATH"
  # makepkg runs as an unprivileged user, and cargo writes its registry cache
  # under CARGO_HOME: both directories have to be writable, not just readable.
  chmod -R a+rwX /opt/rustup /opt/cargo
  cargo --version
}

# A source archive with the prefix the spec's %autosetup expects, made from the
# copied tree rather than from the tag, so uncommitted work is what is built.
source_archive() {
  local target=$1 staging=/tmp/source-root
  rm -rf "$staging"
  mkdir -p "$staging/$PKG-$VERSION"
  tar -C /work --exclude=./target --exclude=./dist --exclude=./.git \
      --exclude=./result --exclude=./.direnv -cf - . |
    tar -C "$staging/$PKG-$VERSION" -xf -
  tar -C "$staging" -czf "$target" "$PKG-$VERSION"
}

artifacts() {
  mkdir -p /out
}

smoke() {
  local binary=$1
EOS
  local check
  for check in "${smoke[@]}"; do
    printf '  "$binary" %s\n' "$check"
  done
  cat <<'EOS'
}
EOS
}

# Debian and Ubuntu differ in the image and in nothing else: apt, debhelper, and
# the same control file.
debian_body() {
  cat <<'EOS'
copy_tree
export DEBIAN_FRONTEND=noninteractive
apt-get update
# shellcheck disable=SC2086
apt-get install -y --no-install-recommends ca-certificates curl lintian $DEPS
rustup_toolchain
# dpkg looks for its rules in ./debian; the recipe lives in packaging/debian.
ln -s packaging/debian debian
dpkg-buildpackage -b -uc -us
artifacts
cp /*.deb /out/
# The file list has to be the one the recipe stages: the binary, the Scheme
# modules, the documentation and the licence.
main_deb=$(ls /*.deb | grep -v dbgsym | head -n 1)
listing=$(dpkg -c "$main_deb")
printf '%s\n' "$listing"
for want in "usr/bin/$PKG" "usr/share/guile/site/3.0/$PKG/" "usr/share/doc/$PKG/" "usr/share/licenses/$PKG/LICENSE"; do
  [[ $listing == *"$want"* ]] || { echo "the .deb does not carry $want"; exit 1; }
done
# Nothing but what the control file declares: a missing Depends shows up as a
# binary that cannot start, which is what the smoke checks are for.
apt-get install -y --no-install-recommends /*.deb
smoke "/usr/bin/$PKG"
# lintian reads the .deb and its control file, and only errors fail the run.
lintian --fail-on error "$main_deb"
EOS
}

# Fedora and openSUSE both build the opening spec; only the package manager and
# the install flags differ.
fedora_body() {
  cat <<'EOS'
copy_tree
# shellcheck disable=SC2086
dnf install -y ca-certificates curl tar gzip $DEPS
rustup_toolchain
mkdir -p /rpmbuild/SOURCES
source_archive "/rpmbuild/SOURCES/$PKG-$VERSION.tar.gz"
rpmbuild -bb --define "_topdir /rpmbuild" "packaging/opensuse/$PKG.spec"
artifacts
cp /rpmbuild/RPMS/*/*.rpm /out/
dnf install -y /rpmbuild/RPMS/*/*.rpm
smoke "/usr/bin/$PKG"
EOS
}

opensuse_body() {
  cat <<'EOS'
copy_tree
zypper --non-interactive --gpg-auto-import-keys refresh
# shellcheck disable=SC2086
zypper --non-interactive install --no-recommends ca-certificates curl tar gzip $DEPS
rustup_toolchain
mkdir -p /rpmbuild/SOURCES
source_archive "/rpmbuild/SOURCES/$PKG-$VERSION.tar.gz"
rpmbuild -bb --define "_topdir /rpmbuild" "packaging/opensuse/$PKG.spec"
artifacts
cp /rpmbuild/RPMS/*/*.rpm /out/
zypper --non-interactive install --allow-unsigned-rpm /rpmbuild/RPMS/*/*.rpm
smoke "/usr/bin/$PKG"
EOS
}

# makepkg refuses to run as root, so the container keeps a builder user, and the
# tarball the PKGBUILD names is put where makepkg looks before it downloads.
arch_body() {
  cat <<'EOS'
copy_tree
# shellcheck disable=SC2086
pacman -Syu --noconfirm --needed ca-certificates curl tar $DEPS
rustup_toolchain
useradd -m builder
cd "/work/packaging/arch"
# The tarball here is the working tree, not the tagged archive the PKGBUILD
# names, so its bytes cannot match a pinned checksum: --skipinteg keeps the
# run about the recipe and the installed binary, not about the sum.
source_archive "/work/packaging/arch/$PKG-$VERSION.tar.gz"
chown -R builder /work
su builder -s /bin/bash -c "cd /work/packaging/arch && PATH=/opt/cargo/bin:\$PATH RUSTUP_HOME=/opt/rustup CARGO_HOME=/opt/cargo makepkg --noconfirm --skipinteg"
artifacts
cp /work/packaging/arch/*.pkg.tar.zst /out/
pacman -U --noconfirm /work/packaging/arch/*.pkg.tar.zst
smoke "/usr/bin/$PKG"
EOS
}

# A full xbps-src run needs a void-packages checkout, which is a gigabyte and a
# half; this replays the template's build and install steps, which is what a
# template gets wrong in practice: the dependency names and the staging path.
void_body() {
  cat <<'EOS'
copy_tree
xbps-install -Syu xbps
xbps-install -yu
# shellcheck disable=SC2086
xbps-install -y ca-certificates curl git tar findutils util-linux xz $DEPS $VOID_RUNTIME
rustup_toolchain

if grep -qE '^checksum=$' "packaging/voidlinux/template"; then
  echo "note: the template's checksum is empty, so xbps-src has no archive to verify."
  echo "note: replaying the template's build and install steps instead."
  cargo build --release --locked
  cargo test --locked
  DESTDIR=/work/stage scripts/install.sh --prefix=/usr --destdir=/work/stage --no-build
  artifacts
  tar -C /work/stage -czf "/out/$PKG-$VERSION-staged.tar.gz" .
  smoke "/work/stage/usr/bin/$PKG"
  exit 0
fi

# A real xbps-src build: the template goes into a void-packages checkout, the
# source is the release archive the template names, and the package is installed
# the way Void installs one.  XBPS_ALLOW_CHROOT_BREAKOUT is what lets xbps-src
# run as root inside this container; it is the mode void-packages documents for
# CI.
if [ ! -d /cache/void-packages/.git ]; then
  git clone --depth 1 https://github.com/void-linux/void-packages /cache/void-packages
fi
export XBPS_ALLOW_CHROOT_BREAKOUT=1
cd /cache/void-packages
[ -d masterdir ] || ./xbps-src binary-bootstrap
rm -rf "srcpkgs/$PKG"
mkdir -p "srcpkgs/$PKG"
cp "/work/packaging/voidlinux/template" "srcpkgs/$PKG/template"
./xbps-src pkg "$PKG"
artifacts
cp hostdir/binpkgs/*.xbps /out/
xbps-install -y --repository="/cache/void-packages/hostdir/binpkgs" "$PKG"

# The package has to carry what the recipe stages, which is a check no
# interpreter can fail.
files=$(xbps-query -f "$PKG")
for want in "usr/bin/$PKG" "usr/share/guile/site/3.0/$PKG/" "usr/share/doc/$PKG/" "usr/share/licenses/$PKG/"; do
  [[ $files == *"$want"* ]] || { echo "the package does not carry $want"; exit 1; }
done

# Void's guile does not start in this container: it aborts before main, with no
# message, while the same guile 3.0.11 runs on Arch.  Ask it first, so a broken
# interpreter is reported as the environment's problem rather than as a package
# that cannot find its Scheme modules.
if guile -c '(display 1)' >/dev/null 2>&1; then
  smoke "/usr/bin/$PKG"
else
  echo "note: this container's guile does not start, so the Scheme checks are skipped."
  echo "note: the binary still has to run, and it is asked for its version."
  "/usr/bin/$PKG" --version
fi
EOS
}

write_script() {
  local distro=$1 dir=$2
  {
    prelude
    case "$distro" in
      debian | ubuntu) debian_body ;;
      fedora) fedora_body ;;
      opensuse) opensuse_body ;;
      arch) arch_body ;;
      void) void_body ;;
    esac
  } >"$dir/run.sh"
}

run_distro() {
  local distro=$1 dir=$out/$1 image status=0
  local -a entry
  image=$(image_of "$distro")

  rm -rf "$dir"
  mkdir -p "$dir/work" "$dir/artifacts"
  write_script "$distro" "$dir"

  # The Void base image ships sh, not bash, so it gets bash first.
  entry=(bash /run.sh)
  [[ $distro == void ]] &&
    entry=(sh -c 'xbps-install -Sy bash tar >/dev/null && exec bash /run.sh')

  printf '\n== %s (%s)\n' "$distro" "$image"
  "$(engine)" run --rm \
    --security-opt label=disable \
    -e PKG="$pkg" -e VERSION="$version" -e MSRV="$msrv" \
    -e DEPS="$(deps_of "$distro")" -e VOID_RUNTIME="$deps_void_runtime" \
    -v "$root:/src:ro" -v "$dir/work:/work" -v "$dir/artifacts:/out" \
    -v "$dir/run.sh:/run.sh:ro" \
    -v "$cache/cargo:/opt/cargo" -v "$cache/rustup:/opt/rustup" \
    -v "$cache/void:/cache" \
    -w /work "$image" "${entry[@]}" 2>&1 | tee "$dir/build.log" || status=$?

  if [[ $status -eq 0 ]]; then
    printf '== %s: ok\n' "$distro"
  else
    printf '== %s: failed (%s/build.log)\n' "$distro" "${dir#"$root"/}"
  fi
  return "$status"
}

selected=()
keep=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    --list)
      printf '%s\n' "${distros[@]}"
      exit 0
      ;;
    --distro)
      [[ $# -ge 2 ]] || die "--distro needs a name"
      selected+=("$2")
      shift 2
      ;;
    --distro=*)
      selected+=("${1#--distro=}")
      shift
      ;;
    --keep)
      keep=1
      shift
      ;;
    -h | --help)
      usage
      exit 0
      ;;
    *)
      printf 'distro-build: unknown option %s\n' "$1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

[[ ${#selected[@]} -gt 0 ]] || selected=("${distros[@]}")

name=
for name in "${selected[@]}"; do
  image_of "$name" >/dev/null
done

mkdir -p "$out" "$cache/cargo" "$cache/rustup"

failed=()
for name in "${selected[@]}"; do
  run_distro "$name" || failed+=("$name")
done

printf '\n== summary\n'
for name in "${selected[@]}"; do
  if printf '%s\n' "${failed[@]:-}" | grep -qx "$name"; then
    printf '  %-9s failed\n' "$name"
  else
    printf '  %-9s ok\n' "$name"
  fi
done

if [[ $keep -eq 0 ]]; then
  # The copied tree is what made the disk grow; the log and the artifacts stay.
  for name in "${selected[@]}"; do
    rm -rf "${out:?}/$name/work"
  done
fi

[[ ${#failed[@]} -eq 0 ]]
