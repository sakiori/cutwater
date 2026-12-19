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
# A git already there is used only if it runs: CI's cache may hold one built on
# another system release, against a C library or zlib this one lacks. No program
# of the build links any other library, so git answers for them all.
if [ "$("$prefix/bin/git" --version 2> /dev/null)" != "git version $version" ]; then
  src=$(mktemp -d)
  trap 'rm -rf "$src"' EXIT
  curl --fail --silent --show-error --location --proto '=https' --output "$src/git.tar.xz" \
    "https://www.kernel.org/pub/software/scm/git/git-$version.tar.xz"
  echo "$sha256  $src/git.tar.xz" | shasum -a 256 --check --strict -
  tar -C "$src" -xJf "$src/git.tar.xz"
  make -C "$src/git-$version" -j"$(getconf _NPROCESSORS_ONLN)" prefix="$prefix" \
    NO_GETTEXT=YesPlease NO_TCLTK=YesPlease NO_PERL=YesPlease NO_PYTHON=YesPlease NO_CURL=YesPlease NO_OPENSSL=YesPlease install > /dev/null
fi
PATH="$prefix/bin:$PATH"
export PATH
git --version | grep -Fqx "git version $version"
cargo nextest run --locked
