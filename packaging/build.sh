#!/bin/sh
# Builds the .deb, the .rpm and the Arch package into dist/. Needs cargo, the GTK and
# libadwaita development packages, python3 and nfpm (https://nfpm.goreleaser.com). The packages work on
# systems with the glibc of this one or a newer one: releases are built on Ubuntu 24.04.
set -eu
cd "$(dirname "$0")/.."

# Not target/release: programs may be running from there.
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-target/package}"
# No path of this computer in the programs.
export RUSTFLAGS="--remap-path-prefix=$PWD=/hidra --remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo"
export CARGO_PROFILE_RELEASE_STRIP=symbols
cargo build --release --locked

VERSION=$(packaging/version.sh)
GLIBC=$(getconf GNU_LIBC_VERSION | cut -d' ' -f2)
BIN_DIR=$CARGO_TARGET_DIR/release
export VERSION GLIBC BIN_DIR
packaging/third-party.py > "$BIN_DIR/THIRD-PARTY-NOTICES"
cat packaging/copyright LICENSE > "$BIN_DIR/copyright"
rm -rf dist
mkdir dist
for format in deb rpm archlinux; do
    # nfpm leaves the "beta.1" of "1.0.0-beta.1" out of an Arch package's version; it keeps
    # "1.0.0beta.1", which pacman takes for older than "1.0.0".
    [ "$format" != archlinux ] || VERSION=$(echo "$VERSION" | tr -d -)
    nfpm package --config packaging/nfpm.yaml --packager "$format" --target dist/
done
# A pre-release has a "~" in its file names, which GitHub turns into ".": the names in
# SHA256SUMS must be those of the downloads.
for file in dist/*~*; do
    [ ! -e "$file" ] || mv "$file" "$(echo "$file" | tr '~' .)"
done
