#!/bin/sh
# Stages the npm packages for packing: each platform package's cutwater and
# third-party notices, from the release archive of its target in dist/, and
# LICENSE in every package. `cutwater publish` signs the checksums of the
# same archives afterwards, in the same job, so npm ships the executables of
# the signed archives.
#
# The release merge request's pipeline always stages, for cutwater-goal.
# Otherwise only a pipeline that releases cutwater stages, as `cutwater
# released` says by the rule in README.md, Commands: it alone builds the
# archives, and one that is missing there fails it.
#
# usage: .gitlab/scripts/stage-npm.sh   (with cutwater on the PATH)
set -eu

if [ -z "${CI_MERGE_REQUEST_IID:-}" ]; then
  released=$(cutwater released)
  if [ -z "$released" ]; then
    echo "this pipeline releases nothing, so no npm package is staged"
    exit 0
  fi
fi

version=$(sed -n '/^\[package\]/,/^\[/s/^version = "\(.*\)"$/\1/p' Cargo.toml)
[ -n "$version" ] || { echo "cannot read the version from Cargo.toml" >&2; exit 1; }
for entry in \
  x86_64-unknown-linux-musl:linux-x64 \
  aarch64-unknown-linux-musl:linux-arm64 \
  x86_64-apple-darwin:darwin-x64 \
  aarch64-apple-darwin:darwin-arm64; do
  target=${entry%%:*}
  package="npm/cutwater-bin-${entry#*:}"
  archive="dist/cutwater-$version-$target.tar.gz"
  if [ ! -f "$archive" ]; then
    case "$target" in
      *-apple-darwin)
        echo "dist/ lacks ${archive#dist/}. The macOS runner builds it, in a merge request pipeline only when the release branch and the target branch are protected and the project allows merge request pipelines to access protected runners (CONTRIBUTING.md, Releasing cutwater)." >&2
        ;;
      *) echo "dist/ lacks ${archive#dist/}" >&2 ;;
    esac
    exit 1
  fi
  rm -f "$package/cutwater" "$package/THIRD-PARTY-NOTICES.txt" "$package/RUST-LIBRARY-COPYRIGHT.html"
  tar -xzf "$archive" -C "$package" cutwater THIRD-PARTY-NOTICES.txt RUST-LIBRARY-COPYRIGHT.html
  echo "staged $package/cutwater from $archive"
done
for package in npm/cutwater npm/cutwater-bin-*; do
  cp LICENSE "$package/LICENSE"
done
