---
"cutwater": minor
"cutwater-npm": minor
---

**Breaking:** cutwater no longer ships a binary for Macs on Intel. The release has no archive `cutwater-<version>-x86_64-apple-darwin.tar.gz`, and the npm package `cutwater` no longer installs `@sakiori/cutwater-bin-darwin-x64`, whose published versions stay on npm. On such a Mac, `cargo install --locked cutwater` builds an executable from the crate. The npm package says so when it is started there, and so do the jobs of the CI/CD component on such a runner. A Mac with Apple silicon whose Node.js is built for Intel needs one built for arm64.

The Linux executables no longer hold paths of the machine that built them.
