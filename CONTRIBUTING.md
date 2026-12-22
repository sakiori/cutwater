# Contributing

## Building and testing

cutwater builds with the Rust toolchain that `rust-toolchain.toml` names, which rustup installs; `rust-version` in `Cargo.toml` is the oldest supported. The tests run git 2.15 or newer, a POSIX `sh`, curl, and the ecosystem tools the tool runs: npm and pnpm, with Node.js, and cargo.

```sh
cargo build --locked
cargo nextest run --workspace --locked   # the tests; add a name to run the ones that match
```

Builds and tests carry no debug information; `CARGO_PROFILE_DEV_DEBUG=true` before a command brings it back for that run. nextest does not run doctests, of which there are none; a documentation example needs `cargo test --doc`.

Every change must pass the checks that CI runs. Each is a task of [mise](https://mise.jdx.dev), which installs the tools they use, [cargo-nextest](https://nexte.st/), Node.js and pnpm among them, at the versions CI runs; have [rustup](https://rustup.rs) on the machine first:

```sh
mise trust && mise install
mise run rust:clippy       # one check; `mise tasks` lists them all
mise run rust:check        # every Rust check; commit first, as its last step packages the crate
mise run test-registries   # publishes to a local Verdaccio and a local cargo-http-registry
mise run test-component    # runs cosign and shellcheck on the CI/CD component's steps
mise run test-git          # the tests with the oldest supported git
mise run test-maven        # runs Maven 3 on a JDK 25
```

The `rust:*` tasks come from the shared CI flow, [sakiori-oss/ci](https://gitlab.com/sakiori-oss/ci), whose version `.gitlab-ci.yml` pins: `.mise/tasks/sakiori-ci-rust.toml` is an exact copy of the flow's file, and the job `rust-standard` fails when it, the nextest settings or the dev profile leave the flow's standard, so do not edit it. The job `sakiori-ci-tool-versions` fails when a version in `mise.toml` is not the flow's, so raising the flow's version takes the three together: the copy, `mise.toml` and `mise.lock`, as the flow's README says under [Versions](https://gitlab.com/sakiori-oss/ci#versions). A check of this project's own is a task and a job of another name, as the four `test-*` ones are:

- `test-registries` and `test-git` build cargo-http-registry and git 2.15 from source into `target/` on first use; their scripts in `.gitlab/scripts/` pin both. npm installs Verdaccio from the lockfile under `.gitlab/verdaccio`.
- `test-maven` needs a JDK 25 and Maven 3 on the machine: the `mvn` on the `PATH`, or the one `CUTWATER_TEST_MVN` names. Its tests have settings and local repositories of their own and `file://` and HTTP deploy repositories on the machine; the plugins they run come from Maven Central once, into `target/tmp/maven-plugins`, which the tests' settings then make the mirror of Maven Central.
- The tests of `tests/registries.rs`, `tests/component.rs` and `tests/maven.rs` that need these tools are ignored by default, so `rust:test` leaves them out.

The lints in `[workspace.lints]` of `Cargo.toml` apply to every crate: no unsafe code, and no `unwrap` or `expect` outside tests, which `clippy.toml` allows, except in the few places marked `#[expect]` with the reason they cannot fail.

Beside these checks, merge request pipelines run shellcheck on `.gitlab/scripts/`, and, when a change can affect the build, build the Linux release archives. `.gitlab/scripts/build-release.sh <target>` builds an archive, once `rustup target add <target>` has added the target: a Linux target with cargo-zigbuild and zig, a macOS target on macOS with the Xcode Command Line Tools, each with cargo-about and the toolchain's `rust-src` component for the third-party notices, which `cargo run --locked -p xtask -- notices <dir> <target>` writes. On Linux the flow's image carries zig, cargo-zigbuild and cargo-about; on Apple silicon macOS the flow's tools component installs Rust and cargo-about.

## Merge requests

A merge request that changes cutwater's behaviour describes the change and its reason, and brings the README and the tests along with it.

A merge request that changes the crate's shipped files (`src/`, `Cargo.toml`, `Cargo.lock`, `LICENSE`, `README.md` and the component in `templates/`) or an npm package under `npm/` needs a changeset, which `cutwater-check` requires: `cutwater add` for a change that releases, or `cutwater add --empty` for one that releases nothing (`cargo run -- add` runs the tool of the checkout).

Merge request titles and commit messages follow [Conventional Commits](https://www.conventionalcommits.org/): `feat:`, `fix:`, `docs:`, `test:`, `ci:`, `chore:` and so on. The changesets, not the commit types, decide the release.

A merge request lands through the merge queue: once it is ready, a Maintainer assigns it to the `sakiori-merge` account (`glab mr update <id> --ready --assignee sakiori-merge`). The queue takes one merge request at a time: it rebases it onto `main`, waits for its pipeline and merges it. Nobody merges a merge request by hand, sets auto-merge on it or rebases one that is queued. The release merge request is queued the same way; `gitlab.merge-queue` in `.cutwater/config.toml` names the account, so `cutwater-mr` leaves a queued release merge request as it is.

Merge request pipelines run on the group's runners, the Linux jobs on the unprotected one tagged `linux-check`, except the merge queue's, which `sakiori-merge` starts for a head it rebased, on the unprotected one tagged `linux-queue`, and the release merge request's, below. The Linux jobs that check a change and compile Rust compile through kache, the compile cache those runners configure, which the flow's image carries; the runner's cache keeps only Cargo's downloads and the Maven plugins of the Maven tests. A fork outside the group does not have them, so a merge request from such a fork gets its pipeline only when a member of this project with at least the Developer role, having read the change, runs it in this project.

## Releasing cutwater

cutwater releases itself through its own component, with the executable that its pipeline builds from the commit it runs for, so that a release commit's code publishes itself. Its units, in `.cutwater/config.toml`, form one fixed group tagged `<version>`, without a `v`: the crate `cutwater`, whose release assets are the four archives; the npm package `cutwater`, the unit `cutwater-npm`; and the four platform packages, which `npm/check-package.mjs` refuses to pack without their executable and its notices; `required-files` names the files the pipeline stages in each npm package, which `cutwater publish` looks for in the archives it packed. `cargo run --locked -p xtask -- notices <dir> <target>` writes the notices with cargo-about, from `about.toml` and `about.hbs`; it fails when a crate's license is not one that `about.toml` accepts, when `about.toml` accepts other licenses than `deny.toml` allows, when a license text is the SPDX reference text that cargo-about writes where it finds none of the crate's own, and when the notices carry an unfilled copyright line, such as `Copyright <year> <owner>`; a clarification in `about.toml` of the crate's license files fixes either, and the few crates that ship no text of their own, or ship an unfilled template as their license, are named in xtask with the reason. The release merge request's pipeline builds the four targets and checks every package that the release publishes. The push pipeline of the release commit, which the component's `cutwater-released` job names with `cutwater released`, builds them again, stages the npm packages and publishes; `cutwater-publish` signs the archives' `SHA256SUMS` first, as the component's input `sign-checksums` asks. No other pipeline builds, signs or stages a release, neither a later commit's nor one scheduled or started by hand or by the API on the release commit; its `cutwater-publish` passes where the release's tag and Release exist, and fails where the release is unpublished, as its files are missing. The Linux jobs of a pipeline that GitLab runs for a protected ref, the default branch's pipelines and the release merge request's when GitLab gives it protected runners, run on the group's runner tagged `linux`, which takes jobs of protected refs only, and each of them clones a fresh working copy, since that runner runs build and test code beside the jobs that hold the bot's and the registries' credentials; every other pipeline runs its Linux jobs on an unprotected one, tagged `linux-check`, `linux-queue` or `linux-intake`. The flow's `pipeline` component chooses the runner, as [its README](https://gitlab.com/sakiori-oss/ci#pipeline) describes, by `CI_COMMIT_REF_PROTECTED`, the predicate by which GitLab gives a pipeline protected runners, so a protected pipeline never falls back to the unprotected one. The macOS targets are built on the group's runner tagged `sakiori-oss-macos`, which takes jobs of protected refs only.

The project's settings, beyond those the README's _Project settings_ lists for every project that uses the component:

- `CUTWATER_GITLAB_TOKEN`: the personal access token of the group's release bot, with the `api` scope, masked, protected and hidden, with the environment scope `cutwater-*`. The bot needs the Maintainer role: the protected tag pattern `*.*.*` lets Maintainers create the release tags, and the protected branch `cutwater/release` lets Maintainers push and force push, and no one merge into it.
- _Allow merge request pipelines to access protected variables and runners_, in the CI/CD settings: the release merge request's pipeline, between the protected `cutwater/release` and `main`, then runs its Linux jobs on the protected Linux runner and builds the macOS targets, and its check covers the macOS packages. GitLab grants this only when the user whose push started the pipeline, the bot, may update both `cutwater/release` and `main`. Without it, `cutwater-goal` fails and says why. With it, every job of that pipeline receives the protected variables that no environment scopes, which is why the bot token and the registry tokens are scoped to the environments of `cutwater-mr` and `cutwater-publish`.
- The runners tagged `linux`, `linux-check`, `linux-queue`, `linux-intake` and `sakiori-oss-macos` enabled for the project.
- _Minimum role to use pipeline variables_: _No one allowed_, and no project or group CI/CD variable that the flow's README, in _What the separation of merge requests and releases relies on_, keeps to the flow: those that choose the runner, the Git strategy and the job images.
- For the first publication of each package, as both registries require, set before the first release merge request is merged: `NPM_TOKEN`, which `npm.token-variable` in `.cutwater/config.toml` names to `cutwater publish`, a granular npm token of an account that may publish to the scope `@sakiori`, with read and write access to all packages, as the new unscoped `cutwater` needs, and _Bypass two-factor authentication_ checked, and `CARGO_REGISTRY_TOKEN`, a crates.io token with the `publish-new` and `publish-update` scopes for the crate `cutwater`; each masked, protected and hidden, scoped to the environment `cutwater-publish`, and expiring within days.
- After the first publication: a trusted publisher for each npm package, with namespace `sakiori-oss`, project `cutwater`, CI file `.gitlab-ci.yml` and environment `cutwater-publish`, and one for the crate on crates.io with the same namespace, project, workflow file path and environment. npm drops a trusted publisher that no publication used within two days, so the next release follows soon. Then delete `NPM_TOKEN` and `CARGO_REGISTRY_TOKEN` and revoke both tokens: the pipeline publishes through trusted publishing whenever they are absent.

## Security

Report a vulnerability as [SECURITY.md](SECURITY.md) describes, never in a public issue.
