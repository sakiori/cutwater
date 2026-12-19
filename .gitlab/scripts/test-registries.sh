#!/bin/sh
# Runs the tests that publish to real registries on this machine, neither of
# which reaches any other registry: Verdaccio, pinned with its dependency
# tree by .gitlab/verdaccio/package-lock.json, and cargo-http-registry, built
# into target/ on first use from its crate, pinned here, with the
# dependencies that the crate's Cargo.lock pins, as crates.io publishes no
# binary of it. Its source lies outside the checkout, whose workspace would
# otherwise claim the crate.
#
# usage: .gitlab/scripts/test-registries.sh   (with npm on the PATH)
set -eu

version=0.1.8
sha256=193f465b09986c2c07ae55bf52131fb51ab2cd89c18ebfca1672cf13e7eb92cd

cd "$(dirname "$0")/../.."
root="$PWD/target/cargo-http-registry-$version"
if [ ! -x "$root/bin/cargo-http-registry" ]; then
  src=$(mktemp -d)
  trap 'rm -rf "$src"' EXIT
  curl --fail --silent --show-error --location --proto '=https' --tlsv1.2 --output "$src/crate.tar.gz" \
    "https://static.crates.io/crates/cargo-http-registry/cargo-http-registry-$version.crate"
  echo "$sha256  $src/crate.tar.gz" | shasum -a 256 --check --strict -
  tar -xf "$src/crate.tar.gz" -C "$src" --strip-components=1
  cargo install --locked --quiet --path "$src" --root "$root"
fi
npm ci --prefix .gitlab/verdaccio --ignore-scripts --no-audit --no-fund
CUTWATER_TEST_VERDACCIO="$PWD/.gitlab/verdaccio/node_modules/.bin/verdaccio"
CUTWATER_TEST_CARGO_HTTP_REGISTRY="$root/bin/cargo-http-registry"
export CUTWATER_TEST_VERDACCIO CUTWATER_TEST_CARGO_HTTP_REGISTRY
cargo nextest run --locked --test registries --run-ignored only
