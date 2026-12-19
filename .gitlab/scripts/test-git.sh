#!/bin/sh
# Runs the tests with the oldest git the README supports, which it builds
# from source into target/ on first use. The version and the SHA-256 of its
# source archive are pinned here.
#
# usage: .gitlab/scripts/test-git.sh
set -eu

version=2.15.0
sha256=107116489f10b758b51af1c5dbdb9a274917b0fb67dc8eaefcdabc7bc3eb3e6a

cd "$(dirname "$0")/../.."
prefix="$PWD/target/git-$version"
# A git already there is used only if it runs and is where it was built: CI's
# cache may hold one built on another system release, against a C library or
# zlib this one lacks, or in another directory, where it would not find its own
# commands. No program of the build links any other library, so git answers for
# them all.
rebuild=
if [ ! -e "$prefix/bin/git" ]; then
  rebuild="target/ has no git"
elif ! found=$("$prefix/bin/git" --version 2> /dev/null); then
  rebuild="the one in target/ does not run"
elif [ "$found" != "git version $version" ]; then
  rebuild="the one in target/ says: $found"
elif ! found=$("$prefix/bin/git" --exec-path 2> /dev/null); then
  rebuild="the one in target/ does not say where its commands are"
elif [ "$found" != "$prefix/libexec/git-core" ]; then
  rebuild="the one in target/ was built for $found"
fi
if [ -n "$rebuild" ]; then
  echo "Building git $version: $rebuild"
  src=$(mktemp -d)
  trap 'rm -rf "$src"' EXIT
  curl --fail --silent --show-error --location --proto '=https' --output "$src/git.tar.xz" \
    "https://www.kernel.org/pub/software/scm/git/git-$version.tar.xz"
  echo "$sha256  $src/git.tar.xz" | shasum -a 256 --check --strict -
  tar -C "$src" -xJf "$src/git.tar.xz"
  # NO_INSTALL_HARDLINKS installs the built-in commands as symbolic links to
  # git: CI's cache stores every hard link as a file of its own. This release
  # has no INSTALL_SYMLINKS.
  make -C "$src/git-$version" -j"$(getconf _NPROCESSORS_ONLN)" prefix="$prefix" \
    NO_GETTEXT=YesPlease NO_TCLTK=YesPlease NO_PERL=YesPlease NO_PYTHON=YesPlease NO_CURL=YesPlease NO_OPENSSL=YesPlease \
    NO_INSTALL_HARDLINKS=YesPlease install > /dev/null
fi
PATH="$prefix/bin:$PATH"
export PATH
git --version | grep -Fqx "git version $version"
cargo nextest run --locked
