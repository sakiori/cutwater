# cutwater

`cutwater` releases the packages of a repository through one merge request that a bot keeps up to date. Authors state each change's version bump in a changeset file, reviewed with the change. Merging the release merge request publishes every package whose version is missing from its registry, in dependency order, and only then tags it and creates the GitLab Release.

It combines practices that other tools offer apart: changeset files in the format of [Changesets](https://github.com/changesets/changesets) instead of versions derived from commit messages, one release merge request that a bot maintains and never merges, and publication from the very commit that landed the release, for npm packages, Cargo crates and Maven units of one repository together, on GitLab.

cutwater supports npm packages (pnpm and npm workspaces, single packages), Cargo crates (workspaces, single crates) and Maven units (aggregators with CI-friendly versions and the modules that share them, built with Maven 3.9 or later and deployed to a Maven repository), released through GitLab, on GitLab.com or a self-managed instance. Yarn and Bun workspaces, Maven 4, Maven Central's Portal and Nexus staging repositories are not supported.

## Install

Each release of cutwater is a GitLab Release with the tag `<version>`, such as `1.2.3`, the crate `cutwater` on crates.io, and the npm package `cutwater`, which installs the executable for its platform from one of the packages `@sakiori/cutwater-bin-<os>-<cpu>`. The executables are built for Linux on x86_64 and arm64, statically linked against musl, and for macOS on Apple silicon. There is none for Macs on Intel, where `cargo install --locked cutwater` builds one.

```sh
cargo binstall cutwater                        # the release archive
cargo install --locked cutwater                # built from the crate
npm install --save-dev cutwater                # the npm package
mise use gitlab:sakiori-oss/cutwater           # the release archive
```

In GitLab CI, the [CI/CD component](#the-gitlab-cicd-component) installs cutwater itself.

Each archive and each platform package carries, beside the executable, `THIRD-PARTY-NOTICES.txt`, the licenses and notices of the crates it is built from, of the Rust toolchain's compiler-builtins and, on Linux, of musl and Zig, and `RUST-LIBRARY-COPYRIGHT.html`, the notices of the Rust standard library. The Release links the archives `cutwater-<version>-<target>.tar.gz`, `SHA256SUMS` and its Sigstore bundle, `SHA256SUMS.sigstore.json`, signed by the pipeline of cutwater's default branch:

```sh
cosign verify-blob --bundle SHA256SUMS.sigstore.json \
  --certificate-identity https://gitlab.com/sakiori-oss/cutwater//.gitlab-ci.yml@refs/heads/main \
  --certificate-oidc-issuer https://gitlab.com SHA256SUMS
sha256sum --check --ignore-missing SHA256SUMS
```

To build it from source, with a Rust toolchain (`rust-toolchain.toml` names the one the project uses; `rust-version` in `Cargo.toml` is the oldest supported):

```sh
cargo install --locked --path .
```

## Quick start

1. **Set the repository up.** On a clean checkout of the default branch:

   ```sh
   cutwater init
   ```

   `init` turns on discovery for the npm packages, Cargo crates and Maven units it finds and asks each one's registry whether it lists the version the files declare; those versions become the released ones. A Maven unit, whose files hold the snapshot of its next release, takes the highest final version its deploy repository holds. For a package that was never published, `init` refuses and says so: declare each such package new, and run it again:

   ```sh
   cutwater init --new my-crate --new @acme/web
   ```

   Commit `.cutwater/config.toml` and `.cutwater/versions.toml`.

2. **Describe a change.** On a branch that changes a package, add a changeset, which asks for the units, their bumps and the entry:

   ```sh
   cutwater add
   ```

   or names them without asking:

   ```sh
   cutwater add --unit my-crate:minor --message "Add the export command."
   ```

   Commit it with the change, and check the branch as its merge request pipeline will:

   ```sh
   git add .changeset
   git commit -m "feat: add the export command"
   cutwater check --base main
   ```

   A new package is first released once a changeset names it, at the version its files declare. A unit whose files hold no version is [added](#units-without-a-registry) first.

3. **Add the CI/CD component** to `.gitlab-ci.yml`, by the tag of a release of cutwater, and keep default branch pipelines from being cancelled:

   ```yaml
   workflow:
     auto_cancel:
       on_new_commit: none

   include:
     - component: gitlab.com/sakiori-oss/cutwater/release@0.1.0
       inputs:
         image: node:24-trixie
         setup:
           - corepack enable
         prepare:
           - pnpm install --frozen-lockfile
   ```

   This suits a pnpm workspace. For an npm workspace or a single package, leave out `setup` and use `npm ci` in place of `pnpm install`; for Cargo crates, use an image with cargo, such as `rust:1-trixie`, and neither `setup` nor `prepare`; for Maven units, an image with Maven 3.9 or later and a JDK, such as `maven:3.9-eclipse-temurin-21`, and a `prepare` that writes Maven's settings with the deploy repository's credentials, as [Maven units](#maven-units) shows. A repository with several ecosystems needs an image with all their tools, or a `setup` that installs the ones its image lacks.

4. **Set the project up**, as [Project settings](#project-settings) explains:

   - a bot user with the Maintainer role, and its personal access token with the `api` scope in the masked, protected CI/CD variable `CUTWATER_GITLAB_TOKEN`, scoped to the environments `cutwater-*`;
   - the default branch, the release tags and the release branch `cutwater/release` protected;
   - a merge method under which the release merge request's pipeline checks the tree that lands;
   - the registries' credentials, scoped to the environment `cutwater-publish`: `NPM_TOKEN`, once `token-variable = "NPM_TOKEN"` under `[npm]` in `.cutwater/config.toml` names it to `cutwater publish`, which hands npm the variable's name and writes the token nowhere, `CARGO_REGISTRY_TOKEN`, and those of a Maven deploy repository, which `prepare` writes into Maven's settings. A package's first publication needs these tokens, as npm and crates.io add a trusted publisher only to a package that exists; from its second release on, their trusted publishing can replace them (`npm-auth`, `crates-io-auth`);
   - the resource groups `cutwater-mr` and `cutwater-publish` set to process the oldest pipeline first.

5. **Merge, and release.** When the change lands, `cutwater-mr` applies the pending changesets on the branch `cutwater/release` and opens the merge request **Release**, which lists every unit's next version and changelog entry; it keeps it up to date as more changes land. Its pipeline runs `cutwater-goal`, which checks what the release would publish. Merging it is the release: the pipeline of the commit that lands runs `cutwater-publish`, which publishes what the registries lack, in dependency order, then tags the commit and creates the GitLab Release. `cutwater status` and `cutwater version --dry-run` show the next release on any checkout.

## Reference

### Configuration

The settings live in `.cutwater/config.toml`; [`schema/config.schema.json`](https://gitlab.com/sakiori-oss/cutwater/-/blob/main/schema/config.schema.json) describes them for editors, [`schema/versions.schema.json`](https://gitlab.com/sakiori-oss/cutwater/-/blob/main/schema/versions.schema.json) the version manifest, and [`schema/upstream.schema.json`](https://gitlab.com/sakiori-oss/cutwater/-/blob/main/schema/upstream.schema.json) the file a [channel](#channels) takes its versions' base from. A repository whose publishable npm packages, Cargo crates and Maven units are its units needs only:

```toml
[npm]
discover = true
tag = "{unit}-v{version}"

[cargo]
discover = true
tag = "{unit}-v{version}"

[maven]
discover = true
tag = "{unit}-v{version}"
```

A unit ships every file under its directory, or the files its `shipped` patterns select, but never the files of a unit nested under it. A unit built from files it does not ship, such as an npm package compiled from a crate elsewhere in the repository, names them with `built-from` patterns, relative to the repository root, in the syntax of `shipped`:

```toml
[[unit]]
name = "@acme/node"
built-from = ["/crates/core/", "!/crates/core/benches/"]
```

A change to those files then needs a changeset for the unit, as a change to its shipped files does, even when other units ship them or are built from them too. `built-from` only widens what changes the unit: the unit neither packs nor publishes those files, patterns that only exclude select nothing, where in `shipped` they leave every file under the path, and an exclusion takes no file away from those the unit ships. Changes to `.changeset/` and `.cutwater/` count for no unit. Like `shipped`, `built-from` is set in a `[[unit]]` entry; for a discovered unit, an entry with its `name` and the setting is enough.

Releases are tagged by a template that the configuration states: `tag` in a unit's `[[unit]]` entry, or under its adapter, as above, for the units that set none of their own, with the placeholders `{unit}` and `{version}`; a fixed group states its own, with `{group}` and `{version}`, and its members set none. `init` writes the templates. Every command refuses a configuration that leaves a unit or a group without one, and names the line to add, and one that would give two units the same tags.

These settings may change at any time, and units may come, go, and join or leave fixed groups: the change holds from the next release on. `cutwater version` records the tag of each unit's release in the manifest beside its version, as `api = { version = "1.4.2", tag = "api-v1.4.2" }`, and `publish` looks for the release under that tag. A version that `init` recorded as released before has no tag there: `api = { version = "1.4.2", seeded = true }`.

The manifest records releases under the unit's name, so a unit listed under another name is a new one: the old entry leaves the manifest with the next release, and the new name starts as any new unit does, at the version its files declare. Its registry holds that version already where the unit was released under the old name, and a registry never replaces a version, so raise the version in the package's files, as from 1.0.0 to 1.1.0, in the merge request that changes the name; `goal` refuses the release otherwise. The same holds for a unit that was removed and is listed again. Change the name once the last release under the old one is published and tagged, as no pipeline completes or reports that release afterwards.

A unit need not go to a registry: [Units without a registry](#units-without-a-registry) describes a unit of no ecosystem, such as a Go command-line tool, and a crate with `publish = false`.

### Commands

- `cutwater init` sets a repository up: it turns on discovery for the npm packages, Cargo crates and Maven units it finds and asks each one's registry, through `npm view` or `cargo info` with the repository's and the environment's settings, whether it lists the declared version. A listed version goes into `.cutwater/versions.toml`, the version manifest, as seeded; for any other answer `init` refuses, because an unreachable, replaced or denying registry looks like one without the package. `cutwater init --new <unit>` declares a unit that was never published, which gets no manifest entry, and `cutwater init --published <unit>` seeds a declared version the registry does not list, such as a yanked one, without asking. `init` writes the tag templates into the configuration. A Maven unit is seeded with the highest final version its deploy repository holds, which Maven reads as for `publish`; `init` refuses when it holds none, until `--new` declares the unit new, and when that version is not below the release its `revision` leads to, and `--published` does not apply to it. `init` also sets every Maven producer property to its producer's `revision`, and refuses a unit that refers to another with a literal version. In a repository on Changesets it imports the fixed groups, ignored packages and base branch of `.changeset/config.json`, names the settings it does not carry over, keeps Changesets' tag format for the npm units (`{unit}@{version}` in a workspace, `v{version}` for a single package), and leaves the pending changesets in place; it refuses while Changesets is in prerelease mode or declares linked groups. Crates that inherit `workspace.package.version` become one fixed group. In a repository that is set up, `cutwater init --unit <unit>` adds a [unit without a registry](#units-without-a-registry) that the configuration lists, from the project's tags.
- `cutwater add` creates a changeset file in `.changeset/`, in the format of [Changesets](https://github.com/changesets/changesets). In a terminal it asks for the units, their bumps and the entry, with the units the branch changed preselected. `cutwater add --unit api:minor --message "Add the export endpoint"` does the same without asking, and `cutwater add --empty` records that a change releases nothing.
- `cutwater check` fails a merge request whose commits change a unit's shipped files, or files it is built from, without a changeset for that unit, and lists the merge request's edits and deletions of other merge requests' pending changesets. For a unit of a fixed group, a changeset that names any member of the group will do; the changelog of a member that no changeset names then says that it has no changes, unless it updates dependencies. In a merge request pipeline it compares HEAD with the merge base of the merge request's diff base, and in a merged results or merge train pipeline with the target branch commit the pipeline merged onto; elsewhere, pass `--base <commit>`. The clone must reach that commit, so raise `GIT_DEPTH` if it is shallow. It also fails when a unit's `package.json` or `Cargo.toml` holds another version than the manifest, or a Maven unit's `revision` does not lead above it, or when a merge request other than the release merge request changes the manifest, because only `cutwater version` changes released versions, and `cutwater init --unit` adds the entries of [units without a registry](#units-without-a-registry), which `check` accepts where the project's tags bear them out; when such a unit is listed and not added; when a Maven unit breaks the rules of [Maven units](#maven-units); and when the tree cannot be planned, for a dependency cycle or units that share a version outside a fixed group, or its pending changesets cannot be released, as where they lead a unit to the tag that another unit's last release has. Where this version of cutwater cannot read the manifest of the base, `check` warns and passes a merge request that writes one it can read, once the project has every tag the entries record; `goal` does the same.
- `cutwater status` lists the pending changesets and every release they make: the unit's current and next version, and why it is released, by its own changesets, its fixed group, or a dependency released at a version outside the range the unit declares. A unit removed from the repository leaves the manifest with the next release. `cutwater status --json` prints the same as JSON.
- `cutwater version` applies the pending changesets to the working tree. Each unit takes the highest bump its changesets name, and a fixed group the highest version among its members; a new member of a group releases with it. A unit whose dependency is released outside the range it declares, as npm, Cargo or Maven judges it, takes a patch release; for a peer dependency whose minor or major release leaves the range, a major release, since its rewritten peer range drops the versions its consumers install. Units that share one written version, such as crates inheriting `workspace.package.version`, must form a fixed group. It writes the versions into the manifest, `package.json` and `Cargo.toml` (once, in `workspace.package`, for crates that inherit it), and into a Maven unit's `revision` and the properties that refer to it the snapshot of its next patch, or in prerelease mode of its final version, rewrites dependents' ranges that no longer accept the new versions, keeping their operator, prepends each released unit's `CHANGELOG.md` in the layout of Changesets, titled with the package's name, refreshes `pnpm-lock.yaml`, `package-lock.json` and `Cargo.lock` with pnpm, npm and cargo, and deletes the changesets; when a step fails, it puts every file back. `workspace:*`, `workspace:^` and `workspace:~` follow the new versions by themselves; an explicit range such as `workspace:~1.2.0` is rewritten like any other, and a pnpm catalog range in `pnpm-workspace.yaml`. Yarn and Bun workspaces are refused. The new entry goes before the newest release that a changelog holds, a heading that starts with a version, as `## 1.2.3` of Changesets or `## [1.2.3]`, `## [1.2.3] - <date>` and `## [1.2.3](<url>) - <date>` of [Keep a Changelog](https://keepachangelog.com) and the tools that follow it; an `## [Unreleased]` section and any other text above that release stay where they are, and no release notes take them. In a changelog with an `Unreleased` heading and no release yet, the entry goes at the end, above the link definitions. A new unit's first release is the version its files declare; a unit whose files hold none is released from the version `cutwater init --unit` recorded. `cutwater version --dry-run` prints the plan and the files it would change, and changes nothing.
- `cutwater pre enter <label>` records prerelease mode in `.cutwater/pre.toml`: releases become `<version>-<label>.<n>`, and the prereleases' changelog entries and dependency updates are kept for the final release, which also rewrites the ranges that name prereleases. `cutwater pre exit` makes the next release final. Merge both like any other change.
- `cutwater mr` runs in pipelines of the default branch and keeps the release merge request. It reads the default branch's tip through GitLab's API, fetches it from `origin` when the clone lacks it, and applies the pending changesets to it as `cutwater version` does, in a scratch working tree. It writes the result, with a file written through a symbolic link committed as the link's target and a link out of the repository refused, as one commit on top of the tip onto the release branch (`release-branch`, `cutwater/release` by default) through the commits API, replacing what the branch held, and creates or updates the merge request into the default branch, titled `release-title` (`Release` by default), whose description lists every released unit's next version and changelog entry, once under the names of all units whose releases are the same, as a fixed group's members' often are. It leaves the release branch as it is when its commit, which it fetches from `origin` like the tip, makes the same changes on top of the tip, or on top of an older commit where the project merges with merge commits, so that an unchanged release keeps its pipeline and approvals. It leaves a merge request alone, and says so, while it is set to merge automatically, is in a merge train, or is assigned to one of the merge queue accounts `gitlab.merge-queue` names; the first run after it leaves the queue updates it. With nothing pending, it closes the merge request with a note. It warns, in its output and in the description, when the project merges with merge commits without merged results pipelines or merge trains, because the merge request's pipeline then does not check the tree that lands. It never merges, approves, assigns or queues a merge request. `cutwater mr --dry-run` says what it would write and changes nothing on GitLab.
- `mr`, `publish` and `channel tag` authenticate with the token in `CUTWATER_GITLAB_TOKEN`, or in the variable `gitlab.token-variable` names: a personal access token of a bot user, as GitLab.com Free requires, or a project access token, with the `api` scope and the right to push to the release branch, kept in a masked and protected CI/CD variable. They refuse the CI job token: commits and tags made with it start no pipelines, and it acts with the rights of whoever started the pipeline. They reach the instance at `CI_SERVER_URL` and the project `CI_PROJECT_ID`, both set in GitLab CI, and also trust the certificates of `CI_SERVER_TLS_CA_FILE` where the runner sets it. The token never appears in the tool's output or errors.
- `cutwater goal` checks the release merge request in its pipeline. The units it releases are those whose manifest entry it changes against the target branch commit, found as `check` finds its base, or `--base <commit>`. It fails when a pending changeset names one of them with a bump, since its change would ship under the released version without it; a changeset for any other unit waits for the next release. It also fails when the manifest and the units' files disagree, when the project has the tag of a release already, as the tags of `origin` tell, since `publish` never moves a tag and could not release that version, when the registry of a unit without an earlier entry holds the version of its first release already, since `publish` never replaces a version and would announce changes that the published package does not have, or cannot say, when tags of its template name a later release, since it would come after that and be taken for the latest, when the tag recorded for the release is not the one its template gives, and when what would be published fails the adapter's checks. The npm adapter packs each released package with pnpm or npm as publishing does, lifecycle scripts included, so pnpm needs the workspace installed, and checks that the packed `package.json` carries the released version, no `workspace:` or `catalog:` reference, and ranges that accept the released versions of the units it depends on. The Cargo adapter runs `cargo package` for the released crates together, which builds each packaged crate; when one released crate refers to another with a version, as a dependency of any kind, this needs cargo 1.90 or newer, the first to package crates of a workspace against each other's new versions, and `goal` refuses an older one. The Maven adapter runs the release build of each released unit with `install` and checks the POMs its modules would deploy.
- `cutwater publish` runs in pipelines of the default branch and publishes each unit from its release commit.

  In GitLab CI a commit is released by its own push pipeline alone, the one that starts when the commit lands on the default branch, however often its jobs are run again. In every other pipeline of the default branch `publish` changes nothing and checks that the releases are complete: in a later commit's, and in one of the release commit itself that was scheduled, started by hand, by the API or by a trigger, or that is the child of another pipeline, as the jobs that build a release's files need not have run there. The same holds where a job checks out another commit than its pipeline's. A release that its push pipeline left unfinished is completed in that pipeline: run its `publish` job again, and before it the jobs that build the release's files where their artifacts have expired. Where that pipeline cannot complete it, because it has no jobs, as after a push with `[skip ci]` or `ci.skip` or with an invalid `.gitlab-ci.yml`, was deleted, or needs another configuration than its commit has, add a changeset for the unit, and for every unpublished unit released since that depends on it, directly or through another unit, as those wait for the version that is never published: their next releases take the place of the unfinished ones. Outside GitLab CI `publish` releases the commit that is checked out.

  The release commit of a unit is the commit on the default branch's first-parent history that last changed the unit's entry in `.cutwater/versions.toml`, which is the merge commit of the release merge request where the project merges with merge commits. In a shallow clone `publish` deepens the history from `origin` until it reaches the release commits. A manifest in that history which this version of cutwater cannot read is passed over where the unit's entry is the same before and after it. Otherwise the unit was released where no commit tells it, and the job fails and names the units to add a changeset for: their next releases it can tell. In the release commit's push pipeline it asks each unit's registry, through `npm view` or `cargo info` with the repository's and the environment's settings, whether it holds the version, and publishes what is missing in dependency order: an npm package is packed as `goal` packs it and its archive published with `npm publish`, under its prerelease label as the distribution tag, as `latest` when it is above the registry's `latest`, and as `superseded` when it is below; a crate is published with `cargo publish --locked`, one at a time, after every crate it refers to with a version, development dependencies included; a Maven unit's missing files are uploaded one at a time with the deploy plugin's `deploy-file`, after every unit it refers to. It publishes every missing unit before it waits for the registries to list them, so the credentials a publication needs are used at the start of the job and the registries' delays do not add up; only a crate waits earlier, for the crates it depends on, which cargo resolves from the registry, unless another unit it depends on holds it back whatever the registries list. A wait ends `publish.registry-timeout` seconds (1800 by default) after the run's latest successful publication, so a unit published late is waited for as long as the first, and a publication that fails does not prolong the wait. In the last five minutes of the job's timeout, which GitLab names in `CI_JOB_STARTED_AT` and `CI_JOB_TIMEOUT`, it neither waits nor begins a publication: they are left to the tags, and a unit not published by then to the next run. A job whose timeout is five minutes or less therefore publishes nothing at all, which matters where a job of your own, not the component's, runs `cutwater publish`: give it a timeout that covers the publications, the wait and those five minutes. When the two variables cannot be read, it warns, naming the variable, and runs without this limit. When a registry cannot answer the check before the publications, the run stops there: it publishes and tags nothing, a unit that is listed already included, and running the job again is the way on. It stops the same way when the release build of a Maven unit fails, which says what the unit deploys; running the job again then helps only once the build succeeds. A unit whose publication fails holds back the publication of the units that depend on it, as does a dependency whose earlier release is missing from its registry or whose registry cannot answer about it, and a crate that its registry does not list in time. The registry has the last word on a failed publication: it is asked after the failure and again at the end of the wait, and a unit it lists is released, with the failure as a warning. Once its registry lists a unit, or every member of a fixed group, whether this run published it or an earlier one, it uploads the unit's release assets and tags the release commit with the tag the manifest records, creating the GitLab release, whose notes are the version's entry in each member's `CHANGELOG.md`, each distinct entry once under the names of the members that have it. The tag follows from the unit's own listing alone: an npm package or a Maven unit is published before its registry is seen to list the units it depends on, so it may be published and tagged while a dependency of the same release is not yet listed, and can be installed only once that is. The wait asks about every unit the run published until its end, also about a crate that an earlier wait, before a crate that depends on it, gave up on. A unit that its registry does not list when the wait ends, or whose registry does not answer, gets no tag and no release, and the job fails and says of each unit left what holds it; running the job again publishes only what is still missing and creates the tags and releases still missing, so a slow package delays its own tag until then, and no other's. A unit that waits for an earlier release its registry lacks is published only by a run after that release's own pipeline published it; where the registry could not answer about the earlier release, running the job again is enough. A tag that exists on the release commit without a release gets its release; a tag on another commit fails the job, as tags are never moved. Before it publishes anything, it checks that the bot may create every tag it is about to create or release, given its token's scopes, the project's protected tags and the bot's role, as GitLab requires that right for a release of a protected tag too; as in GitLab, a rule that names a group lets the bot create tags only where the project is shared with that very group with the Developer role or higher and the bot is a member of that group itself, not through a group above it, with the Developer role or higher. In every other pipeline it fails when a released version is missing from its registry after its release commit's push pipeline finished, and warns while that pipeline still runs or when the version is published but untagged, naming the push pipeline whose `publish` job to retry. A tag with its release counts as proof of publication without asking the registry, for a [unit without a registry](#units-without-a-registry) only where the release links its files, by the configuration of its release commit, and versions that `init` recorded as released before, marked `seeded` in the manifest, are neither published nor tagged. `cutwater publish --dry-run` says what it would publish, upload and tag, and writes to no registry and not to GitLab; `cutwater publish --json` prints the record of the run, every unit with its version, registry, tag and whether it was published or found present, and every asset and tag, for later jobs to act on.
- `cutwater released` names the units whose release commit is HEAD, one per line with its version and adapter, or with `--json` with their tags too. It follows the rule of `cutwater publish`: in a GitLab CI pipeline that does not release HEAD, a merge request's included, it names none and says why on standard error. It reaches neither GitLab nor a registry, so CI can decide early whether a pipeline builds and signs release files. `cutwater released --dotenv <file>` also writes the answer to the file as variables for CI: `CUTWATER_RELEASED`, `true` or `false`, and, when the commit releases exactly one tag, a unit's or a fixed group's, `CUTWATER_RELEASED_VERSION` and `CUTWATER_RELEASED_TAG`.
- `cutwater channel tag`, `next`, `check`, `version` and `notes` make releases on a schedule, such as nightly builds, without changesets: [Channels](#channels).
- Release assets are files that CI builds before `publish`, which a unit lists as glob patterns relative to the repository root:

  ```toml
  [[unit]]
  name = "@acme/cli"
  assets = ["dist/*.tar.gz"]
  ```

  `{version}` in a pattern stands for the version the unit releases, so a unit can name each file, as in `dist/cli-{version}-x86_64-unknown-linux-musl.tar.gz`, and a file of another version beside it is no asset. `publish` uploads them to the project's generic package registry, under the unit's registry name and version, and links each from the release under its file name, as tools that install from releases expect, so that the members of a fixed group may not have assets of the same name; a file of the same name already there is kept when its checksum matches and fails the job when it does not. Every pattern must match a file. A pattern can hold alternatives in braces, across directories too, as `dist/{linux/cli,macos/cli-mac}`; a character class such as `[a-z]` stands for one character of a name, never for a `/`. The registry name is the unit's name with every character but letters, digits, `.`, `_`, `-` and `+` replaced by `-`, `-acme-cli` here, unless the unit sets `registry-name`; two units with the same registry name make every command refuse.

  `publish` writes one more file itself, `SHA256SUMS`: a line for each file of the release, in the format `sha256sum --check` reads. It is uploaded after the files it names and linked from the release like them, so no job of the project makes it. An `assets` pattern that names `SHA256SUMS` or its signature is refused when the configuration is read, with the line to remove, and so is, before anything is published, a file of that name that a wider pattern such as `dist/*` matches. A fixed group has one release and therefore one `SHA256SUMS`, over the files of all its members; it lies in the generic package of the first member with `assets`, in the order the group lists its `units`.

  `publish` signs `SHA256SUMS` where the project asks for it, with the input `sign-checksums` of the [CI/CD component](#the-gitlab-cicd-component). The signature is a Sigstore bundle, the release's file `SHA256SUMS.sigstore.json`, which [cosign](https://docs.sigstore.dev/cosign/) makes with the job's ID token: its certificate names the project whose pipeline released the files, also where another project's component defines the job, and Sigstore's public transparency log records it. It covers every file through its checksum. `publish` makes and verifies the signature before it publishes anything, so one that cannot be made stops the release while nothing is out. Whoever downloads the files of a project `acme/cli` on GitLab.com, with its configuration in `.gitlab-ci.yml` and the default branch `main`, verifies them so:

  ```sh
  cosign verify-blob --bundle SHA256SUMS.sigstore.json \
    --certificate-identity https://gitlab.com/acme/cli//.gitlab-ci.yml@refs/heads/main \
    --certificate-oidc-issuer https://gitlab.com SHA256SUMS
  sha256sum --check --ignore-missing SHA256SUMS
  ```

  The files, their checksums and the signature stay together when a run is interrupted and a later one completes the release. The later run keeps what the package holds. It refuses files built to other bytes, and a `SHA256SUMS` over other files. A signature made again would have other bytes, so it keeps the one that is there, once cosign confirms that it signs these checksums, and makes one only where there is none. Where cosign does not confirm it, the job fails and is to run again before anything is deleted, as cosign fails also when it cannot reach Sigstore. A file that an earlier run left in the package and this one did not build is the release's too where an `assets` pattern names it: `publish` links it, lists it in `SHA256SUMS` with the checksum the package registry gives, and warns. It makes no signature over such a file, as the signature would vouch for it: where the release still needs one, it fails before it publishes anything.

  Outside the component, `cutwater publish --sign-with <cosign>` signs, with the cosign given by its path or its name on the `PATH` and an ID token with the audience `sigstore` in `COSIGN_ID_TOKEN`. `--dry-run` signs nothing and needs no token: it says which releases would be signed.
- An npm unit names with `required-files` the files its published package must hold that the repository does not: what CI builds or stages before `publish`, each by its path below the package's root, without patterns:

  ```toml
  [[unit]]
  name = "@acme/node"
  required-files = ["dist/index.js", "prebuilds/linux-x64/acme.node"]
  ```

  Once the registries answered and before it publishes anything, `publish` packs every npm package it is about to publish, once, and looks in each packed archive, where the package's `files` and `.npmignore` have had their say, for the version of the release and for the files the unit requires. It fails with what is wrong and then publishes nothing, a unit that lacks nothing included; the archive it checked is the one it publishes, and it never packs a package again for its publication. A run that has failed before that packs nothing, and `publish --dry-run` packs and checks as well. `goal` does not look for the required files, as the release merge request's pipeline need not build what a release ships. `required-files` on a unit of another adapter makes every command refuse.
- `publish` creates tags, releases and packages with the bot token `mr` uses, which needs at least the Developer role and the right to create the release tags where they are protected, so that what it may do does not depend on who merged. Registry credentials stay with the environment: `cutwater` never logs in and never writes a token. For npm, `npm.token-variable` names the environment variable that holds the registry's token:

  ```toml
  [npm]
  token-variable = "NPM_TOKEN"
  ```

  While the variable is set, `cutwater` gives npm, for each question to the registry and each publication, a temporary user configuration with `--userconfig`, whose one line names the variable as the token of the package's registry, here `//registry.npmjs.org/:_authToken=${NPM_TOKEN}`: npm takes the token from its environment, the file never holds it, and the file is gone when npm ends, failed or not.

  The file takes the place of `~/.npmrc`, and of a file that `NPM_CONFIG_USERCONFIG` names, as setup templates do: npm reads neither then. So the registry belongs in the package, as `publishConfig.registry` in its `package.json`, and a registry that `~/.npmrc` named, for the package's scope or for all, moves there. For a package that names none, the token is bound to npm's public registry, `https://registry.npmjs.org/`, and only where npm's own configuration sends the package there too: `cutwater` asks npm first, without the file and without the token, and where the answer is another registry it stops before any request that carries the token and says to set `publishConfig.registry`, so that a token for a private registry never goes to the public one; it stops as well where npm's configuration sets `registry` to nothing, as a bare `registry=` in an `.npmrc` does, and npm has no registry at all. A registry is reached over `https`; `http` is accepted only for one on the same machine, as the token would travel unencrypted. Whatever else npm needs, such as a proxy or a certificate authority, belongs in the project's `.npmrc` or in `NPM_CONFIG_` variables.

  The variable reaches `npm view` and `npm publish` alone, and the job's ID tokens `NPM_ID_TOKEN` and `SIGSTORE_ID_TOKEN` `npm publish` alone, as `COSIGN_ID_TOKEN` reaches cosign alone: no other process that `cutwater` starts once it has read the configuration receives them, neither git, nor a package manager that packs, with the lifecycle scripts it runs, nor cargo, Maven or a repository check. The variable is therefore one of the project's own. One that GitLab sets for every job and the job's other tools read, `CI_JOB_TOKEN`, `CI_REGISTRY_PASSWORD`, `CI_DEPENDENCY_PROXY_PASSWORD` or `CI_DEPLOY_PASSWORD`, is refused when the configuration is read: Maven with `${env.CI_JOB_TOKEN}` in its settings, for one, would lose it without a word. To publish to GitLab's package registry with the job token, give the publishing job a variable with its value, as `NPM_REGISTRY_TOKEN: $CI_JOB_TOKEN` under its `variables`, and name that one.

  When the variable is unset or empty, `publish` goes on only where the job holds `NPM_ID_TOKEN`, the ID token of npm's trusted publishing, with which npm publishes as it does without the setting; otherwise it fails before it publishes anything and names the variable, also where npm would have found a token another way, such as an `NPM_CONFIG_` variable: with `npm.token-variable` set, the variable it names is the one place for the token. When the job holds both the variable and `NPM_ID_TOKEN`, npm tries trusted publishing first and publishes with the token where the registry trusts the pipeline for no such package, as at a package's first publication; npm says which it used only in its verbose log, so `publish` warns that both are set. Without `npm.token-variable`, npm takes a token or trusted publishing, with provenance, from its own configuration and the job's environment. cargo takes the registry's token from the environment, `CARGO_REGISTRY_TOKEN` or `CARGO_REGISTRIES_<NAME>_TOKEN`, which `cutwater` passes to cargo alone, never to npm, pnpm, lifecycle scripts or repository checks.
- Repository checks are commands that `check`, `goal` or both run after their own checks, each in the repository root:

  ```toml
  [[check]]
  name = "exports"
  command = ["node", "scripts/check-exports.mjs"]
  steps = ["goal"]
  ```

  A check reads JSON on standard input: `step`, `units` (each with `name`, `path`, `adapter`, `group`, the `released` version of the manifest and the `declared` version of its files), and `plan.releases` (each with `unit`, `adapter`, `current` and `next`), which in `check` are the releases the pending changesets make and in `goal` those the release merge request makes. What it prints appears in the step's output, and a non-zero exit fails the step.

`cutwater` runs the installed git, 2.15 or newer. Cargo units need `cargo metadata`, so cargo must be on the `PATH` where the repository has them; Maven units need `mvn` for `init`, `goal` and `publish` only, and `cutwater version` runs the tool of each lockfile it refreshes. Through rustup, that cargo honours the repository's `rust-toolchain.toml` and may first install the toolchain it names; a cargo older than the workspace needs makes `cutwater` exit with 2.

`cutwater` exits with 1 when a rule is violated, such as a change without a changeset, and with 2 when it cannot reach a verdict: an invalid configuration or changeset, a failing git, or a missing tool.

### Maven units

A Maven unit is a directory whose aggregator POM sets its version to `${revision}` and defines `revision` itself; its modules, down to their own modules, take that version, from a parent within the unit or by declaring `${revision}`, and every command refuses a module that takes another. Maven discovery finds every such aggregator that is not a module of another, wherever it lies, and names the unit after its `artifactId`. The default branch always holds snapshots: a unit's `revision` is the snapshot of its next release, a semantic version followed by `-SNAPSHOT` such as `1.4.1-SNAPSHOT`, and its released versions live in `.cutwater/versions.toml` alone, so a snapshot deployment from the default branch never meets a released version. A new unit's first release is its `revision` without `-SNAPSHOT`.

A unit refers to another through a version property that holds the other's `revision`, which `cutwater version` keeps equal, so that a change to both fits one merge request and builds in one reactor:

```xml
<properties>
  <revision>0.4.1-SNAPSHOT</revision>
  <billing.version>1.4.1-SNAPSHOT</billing.version>
</properties>
<dependencies>
  <dependency>
    <groupId>com.acme</groupId>
    <artifactId>billing-api</artifactId>
    <version>${billing.version}</version>
  </dependency>
</dependencies>
```

`check` fails when such a property differs from its producer's `revision`, when a unit refers to another with a literal version, and when it inherits from another unit's POM, which Maven 3 allows only with a literal version. cutwater reads the POMs itself, without running Maven, so it does not see references in profiles or versions set by parents outside the repository; a POM it cannot read stops a command only where a unit needs it.

A dependent's deployed POM names one version of each producer, which Maven's nearest-wins mediation gives the dependent's consumers, so a unit takes a patch release whenever a unit it depends on with the `compile` or `runtime` scope or imports as a BOM is released, and its changelog entry names the new version; `test`, `provided`, `system` and optional dependencies and plugins release nothing. A unit whose `dependencyManagement` manages another unit's version, as a BOM does, is released with it, but managing a version orders no publication, so a BOM may manage a unit that imports it.

A release builds only the units it publishes, one Maven invocation each, in dependency order and in the unit's directory, with `-Drevision` set to the unit's released version and each producer property to its producer's released version from the manifest. Each build installs into a local repository of the job's own, where the units built after it find it; producers the release does not publish resolve from the repositories of the build, which must therefore reach the deploy repository. As properties of the command line reach no deployed POM, every unit needs the flatten plugin, resolving `revision` and interpolating dependencies:

```xml
<plugin>
  <groupId>org.codehaus.mojo</groupId>
  <artifactId>flatten-maven-plugin</artifactId>
  <version>1.7.3</version>
  <configuration>
    <updatePomFile>true</updatePomFile>
    <pomElements>
      <dependencies>interpolate</dependencies>
      <dependencyManagement>interpolate</dependencyManagement>
    </pomElements>
  </configuration>
  <executions>
    <execution>
      <id>flatten</id>
      <phase>process-resources</phase>
      <goals><goal>flatten</goal></goals>
    </execution>
    <execution>
      <id>flatten-clean</id>
      <phase>clean</phase>
      <goals><goal>clean</goal></goals>
    </execution>
  </executions>
</plugin>
```

`goal` runs the release builds with `install` and fails when a POM that a module would deploy has a parent, a dependency, a managed dependency, also of a profile, or a version of its own that is a snapshot or still holds a `${…}` reference. `publish` reads each module's deploy repository from the unit's effective POMs, with one Maven invocation: the release repository of `distributionManagement`, or `altReleaseDeploymentRepository` or `altDeploymentRepository` set as a property; modules that skip deployment, through `maven.deploy.skip` or the deploy plugin's `skip`, are left out. It builds and installs the unit, and asks that repository, through Maven with a local repository of the run's own, empty at first, for every file the build installed: each module's POM, main artifact and attached artifacts. The questions reach the deploy repository alone: they run with the `<server>` entries of the repository and of the mirrors from the user and global settings, as written, the settings' proxies and mirrors, none of which then mirrors the deploy repository, and the settings-security file, but no profile and no other repository; they find the settings as the build does, through `MAVEN_ARGS` and the `.mvn/maven.config` nearest to the unit's directory. `publish` uploads each missing file on its own with the deploy plugin's `deploy-file`, the POM last, and a file's missing SHA-1 alone, asks again, and counts the unit as published only once every file and its SHA-1 are there, so that a retry completes a deployment interrupted between modules or between the files of one, and never uploads again what the repository holds. A file whose SHA-1 in the repository does not match it stops `publish` before it uploads anything: a repository that refuses replacements keeps that SHA-1, so delete the file and its checksums there before retrying, or release a new version. Maven warns for each upload that the main artifact's extension was overridden, which is how it uploads one file alone. A retry rebuilds the unit, so it completes a module the repository partly holds only when the files there are those the new build made: a resumable deployment needs a reproducible build, with `project.build.outputTimestamp` set, and otherwise `publish` stops before uploading anything, naming the files that differ. Detached signatures and attestations (`.asc`, `.sigstore`, `.sigstore.json`) need no checksums, as Maven keeps none, and a signature the repository holds stands when the file it signs matches the new build's. The deploy repository must be reachable through Maven's built-in transports and accept deployments file by file, as GitLab's package registry and the hosted repositories of Nexus and Artifactory do.

The jobs of `goal` and `publish` need a JDK, Maven 3.9 or later, as they refuse an older Maven before running it, and Maven's settings with a `<server>` of the deploy repository's id; Maven's `MAVEN_ARGS` and `.mvn/maven.config` add options to every invocation, such as `--settings`. For GitLab's package registry, `prepare` can write:

```yaml
prepare:
  - |
    mkdir -p "$HOME/.m2"
    cat > "$HOME/.m2/settings.xml" <<'EOF'
    <settings>
      <servers>
        <server>
          <id>gitlab-maven</id>
          <configuration>
            <httpHeaders>
              <property>
                <name>Job-Token</name>
                <value>${env.CI_JOB_TOKEN}</value>
              </property>
            </httpHeaders>
          </configuration>
        </server>
      </servers>
    </settings>
    EOF
```

### Units without a registry

Two kinds of unit go to no registry. A unit of no ecosystem, such as a Go command-line tool, is listed with `adapter = "none"`; its files hold no version, so `.cutwater/versions.toml` alone does, and `cutwater version` raises it there. A crate with `publish = false`, which the Cargo adapter's discovery leaves out, is listed with its `path` and `adapter = "cargo"`; its version lives in `Cargo.toml` and `Cargo.lock` as any crate's. Changesets, changelogs and fixed groups work for both as for any unit, alone in a repository or beside units with a registry.

```toml
[[unit]]
name = "kvm"
path = "cmd/kvm"
adapter = "none"
assets = ["dist/kvm-*"]
```

The release of such a unit is its tag, its GitLab Release and its release assets, so the project's tags are its registry: they alone tell what was released. List the unit, then add it:

```sh
cutwater init --unit kvm
```

`init --unit` asks `origin` for the project's tags, or the repository itself where it has no such remote, and writes two things. Into the configuration, the unit's tag template, as `tag` of its `[[unit]]` entry or of its fixed group, unless one is stated already: `v{version}` for the repository's only unit, or a group of every unit, and `{unit}-v{version}` or `{group}-v{version}` otherwise. Into the manifest, the highest final version that a tag of that template names, as released already: `kvm = { version = "0.2.0", seeded = true }`. A prerelease tag above it is no release: the command leaves it out and names it, so an abandoned `v1.0.0-beta.1` does not move the next release to 1.0.0. Nobody writes that entry by hand. The command refuses where what it finds contradicts what it is told:

- No tag has the template's form, or the tags of that form name prereleases alone. Then either the unit was never released, which `--new kvm` says, and a unit without an adapter starts from 0.0.0, from which a `minor` changeset leads to 0.1.0; or its tags have another form, such as `v{version}` for a tool released before a second one joined it, and its `tag` states that form before the command runs; the template may change once the unit is added.
- `--new` names a unit whose tags exist.
- A crate's `Cargo.toml` declares a version below a tag. A crate whose declared version no tag names is new, as any unit whose first release is the version its files declare, and gets no entry.

Commit the two files with the change that lists the unit. `check` accepts the new entry where it is what the command writes, also in a repository whose manifest exists, and fails a merge request in which such a unit is listed and not added, its entry differs from what the command writes, or its changeset comes without the entry; `goal` fails a release whose tag exists already or that is below the releases its tags name.

A build takes the version from `cutwater released`, which prints each unit the commit releases with its version, or, when the commit releases one tag, from `CUTWATER_RELEASED_VERSION` of the component, and hands it to the compiler, as a Go build does with `-ldflags -X`.

`publish` asks no registry about these units and publishes nothing. It uploads the unit's assets to its generic package, tags the release commit and creates the Release, which links each file and the `SHA256SUMS` over them; in `publish --json` the unit's `state` is `no-registry` and its `registry` is null.

A release counts as published only with its files, and the unit's generic package is the record of them: the release commit's pipeline uploads every file there before it links any. The files of the release are those of the package that one of the unit's asset patterns names, `SHA256SUMS` and its signature; any other file there, such as one another job uploaded, is ignored. A tag whose Release does not link each of them, or whose package holds none for one of the patterns, as after a Release created by hand or by a job of the project's own, is incomplete.

The pipeline of the release commit completes such a release: it uploads the files the package lacks and links those the Release lacks, also one that an interrupted run uploaded and this one did not build, which a warning names, as nothing built now accounts for it: `SHA256SUMS` lists it with the checksum the package registry gives, and a release that is to be signed is refused. It refuses, before it writes anything, a Release that links a file of the same name from elsewhere, and a package that holds one with another checksum, as after an interrupted run whose files are then built to other bytes. Where no Release exists yet, the message names the package to delete by hand before the job runs again; where one does, its files are out and stay, and the message names the ways to complete it that replace none and keep the files, `SHA256SUMS` and its signature together. A file that an asset pattern names and that reached the package after the release was finished is in no `SHA256SUMS`, so it is to be deleted from the package, not linked.

A pipeline that does not release the commit, which has no files to compare, fails while the tag, its Release, a file's link or a pattern's file is missing after the release commit's push pipeline finished, saying which, and warns while that pipeline runs. It judges a release by the configuration of its release commit, so new `assets` patterns or another `registry-name` hold from the unit's next release on. Where this version of cutwater cannot read that configuration, the tag and the Release count as the release, and a warning says that its files were not compared. Whether a release was to be signed only its own pipeline knows; any other asks for the signature that the package holds. What no pipeline can see is a file that was never built: the package holds what the release commit's pipeline had, so a build that leaves out a platform under `dist/kvm-*` releases without it.

A release that is complete stays as it is. When its job runs again and builds the files to other bytes, or one more file, `publish` replaces and adds nothing, warns that the files built differ from the published ones, and passes; a build that is to reproduce a release builds the same bytes. In a fixed group with units that have a registry, the group's tag waits for those.

#### Two tools released together

A repository holds two Go tools, `cmd/kvm` and `cmd/keenetic`, built from shared code in `internal/` with one `go.mod`, and has released both under one tag, `v0.1.0` and `v0.2.0`, with a tag job of its own: a job for the protected tags `v*` that checks the tag, builds the tools and publishes them with the project's scripts.

Such a repository has no unit that `cutwater init` finds, so `init` refuses, and the configuration is written by hand. Of the two files `init` would have created, write `.cutwater/config.toml`, and let `init --unit` create the other, the manifest `.cutwater/versions.toml`. List both tools, with what they are built from, in one fixed group:

```toml
[[unit]]
name = "kvm"
path = "cmd/kvm"
adapter = "none"
shipped = ["!*_test.go", "!testdata/", "!*.md"]
built-from = ["/internal/", "/go.mod", "/go.sum", "!*_test.go", "!testdata/", "!*.md"]
assets = ["dist/kvm-*"]

[[unit]]
name = "keenetic"
path = "cmd/keenetic"
adapter = "none"
shipped = ["!*_test.go", "!testdata/", "!*.md"]
built-from = ["/internal/", "/go.mod", "/go.sum", "!*_test.go", "!testdata/", "!*.md"]
assets = ["dist/keenetic-*"]

[[group]]
name = "tools"
units = ["kvm", "keenetic"]
```

- A unit ships the files under its `path` alone. Without `built-from`, a change to `internal/`, `go.mod` or `go.sum` would need no changeset and release nothing.
- The patterns with `!` let a change to Go tests, test data or Markdown go without a changeset: those in `shipped` under the unit's `path`, those in `built-from` outside it.
- The group gives both tools one version, one tag and one Release, which links the files of both. Without it, each tool is released by itself, as `kvm-v0.3.0` and `keenetic-v0.3.0`.
- The members of a group may not have assets of the same name, so a file that covers both, such as a manual, belongs to one of them. `SHA256SUMS` over the files of both is `publish`'s to write.

`cutwater init --unit kvm --unit keenetic` then adds `tag = "v{version}"` to the group, as the group holds every unit, and records both tools at 0.2.0. That releases nothing: the first release through cutwater is the one a changeset leads to, 0.3.0 for a `minor` changeset that names either tool. `cutwater version` writes each tool's changelog under its path, `cmd/kvm/CHANGELOG.md` and `cmd/keenetic/CHANGELOG.md`, and the Release's notes give each distinct entry once.

The pipeline builds the files in the release commit's pipeline, before `cutwater-publish`, which takes the artifacts of earlier stages. Where your runners take jobs by their tags, name them for `cutwater-publish` in the component's input [`publish-tags`](#the-gitlab-cicd-component), as it does not take the pipeline's default ones. `adapter = "none"`, the job `.cutwater-release` and `CUTWATER_RELEASED_VERSION` need cutwater 0.4.0 or newer:

```yaml
include:
  - component: gitlab.com/sakiori-oss/cutwater/release@0.4.0
    inputs:
      image: golang:1-trixie

build-release:
  stage: build
  rules:
    - !reference [.cutwater-release, rules]
  script:
    - !reference [.cutwater-release, script]
    - ./build-release.sh "$CUTWATER_RELEASED_VERSION"
  artifacts:
    paths:
      - dist/
```

The move changes four things, in the same merge request:

- The project's own tag job goes, with its rule for tags, the script that checked the tag before it released, and the script that uploaded the files and created the Release; the build script stays, called by the job above. cutwater creates the tag, and a job that runs for the tag would build and release the same version a second time.
- The bot creates the tags. Where they are protected, as `v*` for the Maintainer role, the bot must be among those allowed to create them, as [Project settings](#project-settings) says; `publish` checks that before it writes anything.
- A release is no longer made by creating a tag. It is made by merging the release merge request, which exists once a changeset is pending.
- The files move. Each unit's assets lie in the generic package named after the unit, `kvm` and `keenetic` here (`registry-name` changes that, and two units cannot share one), under the version without a `v`: `packages/generic/kvm/0.3.0/kvm-linux-amd64`. The Release links each file under its name at the root, so its permanent address is `releases/v0.3.0/downloads/kvm-linux-amd64`. Whoever downloads by the package's address, or by a link path the old job chose, such as `downloads/binaries/kvm-linux-amd64`, changes it; a tool that picks a file from the Release by its name, as mise does, goes on as before.

### Channels

A channel releases whatever the default branch holds, on a schedule: a nightly build, for one. Nobody writes a changeset for it or merges a release merge request, and nothing in the repository records it. The release is its tag, such as `v2.4.1-nightly.20260131.1`, and the tag's pipeline builds and publishes it with the project's own jobs. A repository may have channels alone, or beside units that are released from changesets; neither touches the other's versions and tags.

Channels are for a project that carries another project's code, a fork or a distribution, and releases more often than that upstream does. The version says which upstream release a build contains: code that contains the upstream's 2.4.0 is released as `2.4.1-nightly.<day>.<number>`, a prerelease of the next patch, which semantic versioning sorts after 2.4.0 and before the upstream's own 2.4.1.

```toml
[[channel]]
name = "nightly"
base = ".cutwater/upstream.toml"
tag = "v{base}-nightly.{date}.{n}"
```

`base` names a file of the repository that says what the code contains of the upstream. Whoever brings a newer state of the upstream into the code, a person or a tool, changes the file in the same merge request:

```toml
name = "atlas"

# The newest release of atlas that this code contains.
[release]
version = "2.4.0"
tag = "v2.4.0"
commit = "5f2c8e0b7d9a41c36e8f0a2b4d6c8e1f3a5b7c9d"

# How far the code was taken from atlas, beyond that release.
[taken]
commit = "91d3a7f05c2be84f6a1097de35bc48f2e06d7a1b"
tag = "v2.5.0-beta.3"
```

- `[release]` gives the versions their base. `version` is a final version, without a prerelease; `tag` and `commit` are where the upstream's repository has it. A `tag` that spells out another version than `version`, as `v2.4.0` beside `24.0.0`, is refused.
- `[taken]` is for code that holds more of the upstream than the release, such as a build between two releases or the tip of a branch: `commit` is the newest commit of the upstream in the code, and `tag` its tag, where it has one. The release notes tell by it which commits are the upstream's. Leave the table out where the code was taken up to the release and no further.

A channel requires that the default branch holds the upstream's history, as after a merge: both commits must be ancestors of the commit that is released. cutwater never contacts the upstream and goes by the project's own history, since a base that is too high could never be lowered again: every later version has to sort after it. In a project that squashes the upstream's code into a commit of its own, `tag`, `next` and `check` therefore fail and name the commit that is missing. So they do for a release that the upstream tagged on a branch of its own, which the code does not contain: such a release cannot be named, only the newest one that the code contains.

In the channel's `tag`, `{base}` is the `version` under `[release]` with its patch number raised by one, `{date}` the UTC day as `YYYYMMDD`, by GitLab's clock, and `{n}` the number of the release among the day's, from 1 to 99. The template has the form `<prefix>{base}-<label>.{date}.{n}` and no other, as its order is what makes a later release sort after an earlier one. The version is the tag without the prefix.

#### The commands of a channel

- `cutwater channel tag` runs in a scheduled pipeline of the default branch and is the only command that decides a version. It takes the tip of the default branch on `origin`, whatever commit the pipeline checked out, so that an old job that is run again never releases old code as the newest. Where the tip is unreleased, it computes the next version from the base file, the day the job began and the channel's tags, and creates the annotated tag through GitLab's API with the bot's token, so that the tag's pipeline runs as the bot. Where the tip carries a finished release, one whose tag has its GitLab Release, there is nothing new to release, and it succeeds without a tag. Where the tip's highest tag has no GitLab Release and is the highest of the channel, its release can still be finished, and the command fails and names the pipeline to repair. Where another tag has overtaken it, as two runs around midnight may leave them, `check` would never pass it, so the tip counts as unreleased and takes the next number. An unfinished release below the tip is only a warning, as is GitLab's not answering about it. A warning also names an update that the base file seems to have missed: commits that contain none of the project's.

  It stops, before it creates a tag, where the base file names a commit that the code does not contain, and where a GitLab Release with the next tag's name exists without its tag; delete that Release, or tag on the next day. It also refuses a version that would not come after every release of the channel, by semantic versioning and by the number `YYYYMMDD * 100 + n`, with which an app can number its builds where a platform asks for a growing integer, as Android's `versionCode` does. So a base file that names an older release than before stops the channel, as whoever has the last release installed would never be offered the next.

  `--dry-run` creates nothing: it says what the command would do and fails when the bot may not create the tag, so a rehearsal finds an expired token, one without the `api` scope or a lost role before the night does. It does not check the permissions of a fine-grained token, and a warning says so.
- `cutwater channel next` says where the channel stands: the base, the release at the tip and whether it is finished, or the release that `tag` would make. `--json` prints one object with `channel`, `tip`, `upstream` (the base file), `base`, `release`, `published`, `next` and `unfinished`. `release` is the tag by which the tip is released or can still be, and `published` is `true` once it has its GitLab Release, `false` before, and `null` without such a tag or where GitLab cannot be asked; `next` is the tag to come where there is no `release`, and `unfinished` then the channel's newest tag, when the commit it stands on is not released.
- `cutwater channel check` runs twice in the tag's pipeline, before the builds and again before the publication, and fails, with every reason, unless all of this holds, whatever created the tag: it has the channel's form and stands on the checked-out commit; that commit is in the first-parent history of the default branch, and no earlier release stands on a later commit there; the tag's day had begun when the pipeline did; the base is the one its base file gives, and the code contains the commits which that file names; every other tag of the channel, whatever commit it stands on, sorts before it; and no tag on its commit has a GitLab Release yet, which it can tell only where the token sees the project's releases. Of several tags on one commit it therefore passes the highest alone, and none once the commit is released.
- `cutwater channel version` prints the version to build, the tag's. In a pipeline without a tag, and on a machine, it is that of a rehearsal: the number 0 of the day the pipeline began, which no release takes. `--dotenv <file>` also writes it as variables for the jobs that follow: `CUTWATER_CHANNEL_VERSION` and, for a tag, `CUTWATER_CHANNEL_TAG`. It needs no network.
- `cutwater channel notes` prints the release's notes in Markdown: the subjects of the commits that the project made since the channel's previous release, newest first. Where the code moved to another state of the upstream, a line above them names both, as ``Updates atlas from `v2.4.0` to `v2.5.0-beta.3`.`` The upstream's own commits, those that `[release]` and `[taken]` name and all before them, are left out, also where the update that brought them was reverted since the previous release, and what the project changed on the branch that took them in is listed. So are the commits a merge brought in, in place of the merge. A commit that changes nothing but the base file is left out too, as the line above names what it records.

`check`, `version` and `notes` take the tag of their pipeline, `CI_COMMIT_TAG`, or one named as an argument. With several channels, the tag tells its channel, and the other commands take `--channel <name>`. `next` and `check` read the project's releases with the bot's token where the job has it, and otherwise with the job token, so the tag's pipeline needs no token of the bot. The clone may be shallow: the commands fetch what they need from `origin`, which for all but `version` is the whole history.

#### The pipeline of a channel

```yaml
.cutwater:
  image: node:24-trixie
  before_script:
    - npm install --global cutwater@0.5.0

nightly-tag:
  extends: .cutwater
  stage: deploy
  needs: []
  rules:
    - if: $CI_PIPELINE_SOURCE == "schedule" && $CI_COMMIT_BRANCH == $CI_DEFAULT_BRANCH
  environment:
    name: cutwater-channel
    action: prepare
  resource_group: cutwater-channel
  interruptible: false
  script:
    - cutwater channel tag

nightly-version:
  extends: .cutwater
  stage: .pre
  variables:
    GIT_DEPTH: "0"
  rules:
    - if: $CI_COMMIT_TAG =~ /-nightly\./
  script:
    - cutwater channel check
    - cutwater channel notes > release-notes.md
    - cutwater channel version --dotenv version.env
  artifacts:
    paths:
      - release-notes.md
    reports:
      dotenv: version.env

nightly-build:
  stage: build
  rules:
    - if: $CI_COMMIT_TAG =~ /-nightly\./
  script:
    - ./build.sh "$CUTWATER_CHANNEL_VERSION"
  artifacts:
    paths:
      - dist/

nightly-release:
  extends: .cutwater
  stage: deploy
  rules:
    - if: $CI_COMMIT_TAG =~ /-nightly\./
  resource_group: cutwater-channel-release
  interruptible: false
  script:
    - cutwater channel check
    - ./publish.sh "$CUTWATER_CHANNEL_VERSION"
    - >-
      curl --fail-with-body --header "JOB-TOKEN: $CI_JOB_TOKEN"
      --data-urlencode "tag_name=$CI_COMMIT_TAG"
      --data-urlencode "name=Nightly $CUTWATER_CHANNEL_VERSION"
      --data-urlencode "description@release-notes.md"
      "$CI_API_V4_URL/projects/$CI_PROJECT_ID/releases"
```

The first `check` saves the builds of a tag that may not be released. The second is the one that counts: a higher release may have been tagged, and even finished, while this one was built, and only a check in the job that publishes, with one such job at a time by its `resource_group`, keeps a lower version from coming out after a higher one. Keep the check, the publication and the GitLab Release in that one job.

The GitLab Release comes last, since it is what marks the release finished. When a job fails before it, run the pipeline's failed jobs again, or a new pipeline for the tag once the artifacts have expired. That works until the channel's next release is tagged: from then on `check` refuses the older one, and its changes are in the newer.

The project needs, beside the schedule on the default branch, the bot's token in the variable that `gitlab.token-variable` names, `CUTWATER_GITLAB_TOKEN` by default, scoped to the environment of `nightly-tag` alone, and the channel's tags protected, as `v*-nightly.*`, so that only the bot creates them; [Project settings](#project-settings) says how. The channel commands need cutwater 0.5.0 or newer. The CI/CD component has no job for a channel.

A channel may take over from another tool: every tag of its form counts as a release of the channel, whoever created it and on whatever branch, so the next number and the order follow from the tags that are there.

Never delete the tag of a release: its number would go to another commit, and whoever has the first build installed would not be offered the second. The exception is a tag that `check` refused before anything was published from it. Where one stands in the way, such as a tag of a later day, which would stop the channel until then, delete it; the refusal names the tag and its commit.

### The GitLab CI/CD component

The component `release` runs the commands in the pipelines they belong to: `cutwater-check` runs `cutwater check` in every merge request pipeline but the release merge request's, `cutwater-goal` runs `cutwater goal` in the release merge request's pipelines, and `cutwater-mr` and `cutwater-publish` run `cutwater mr` and `cutwater publish` in every pipeline of the default branch, where `cutwater-released` tells the project's own jobs whether the pipeline releases its commit. It needs GitLab 18.7 or newer. Include it by a release tag of cutwater, a plain version such as `1.2.3`:

```yaml
include:
  - component: gitlab.com/sakiori-oss/cutwater/release@0.1.0
    inputs:
      image: node:24-trixie
      setup:
        - corepack enable
      prepare:
        - pnpm install --frozen-lockfile
```

The component is not in the CI/CD Catalog, so partial versions such as `@1.2` and `~latest` do not resolve: GitLab's documentation requires a catalog release to be created by the `release` keyword in a CI job, not through the Releases API, through which cutwater creates its releases, and the only other way, `glab repo publish catalog`, is experimental and behind a feature flag.

Every job installs the cutwater release that the tag names, on Linux or on a Mac with Apple silicon: it downloads the archive of the runner's platform, `SHA256SUMS` and `SHA256SUMS.sigstore.json`, verifies with cosign, pinned by version and checksum in the component, that cutwater's release pipeline signed `SHA256SUMS`, and checks the archive against it; it fails before running anything when either check fails. The tool lives outside the project directory, so no package takes it in. A component included by a branch or a commit has no release to install and fails, unless `binary` names an executable the pipeline built, as cutwater's own pipeline does.

The inputs:

- `image`, required: the image the jobs run in. It needs a POSIX shell, git 2.15 or newer, curl, tar, gzip, `sha256sum` or `shasum`, and the tools of the repository's units: cargo for Cargo units, npm or pnpm for npm units, as `cutwater version` refreshes lockfiles and `goal` packs with them, and Maven 3.9 or later with a JDK for Maven units, which `goal` and `publish` build.
- `setup` (none): commands every job runs after installing cutwater, such as `corepack enable` or installing a Rust toolchain.
- `prepare` (none): commands `cutwater-goal` and `cutwater-publish` run after `setup` and before the tool: registry credentials that the tool does not hand over itself, such as Maven's settings, the installation of a pnpm workspace, which packing with lifecycle scripts needs, and files that earlier jobs built for the packages. The npm token needs no command here: `npm.token-variable` names its variable.
- `release-branch` (`cutwater/release`): the release merge request's branch, which `release-branch` in `.cutwater/config.toml` must name too; every job refuses to run when they differ.
- `check-stage`, `goal-stage` (`test`), `mr-stage`, `publish-stage` (`deploy`): the jobs' stages. `cutwater-check` and `cutwater-mr` start at once; `cutwater-goal` and `cutwater-publish` wait for the jobs of earlier stages and take their artifacts.
- `publish-tags` (none): the runner tags of `cutwater-publish`, in place of the pipeline's default tags; without tags it runs untagged. npm's trusted publishing works only on GitLab.com's shared runners, such as `saas-linux-small-amd64`.
- `publish-timeout` (`1h`): the timeout of `cutwater-publish`, which GitLab also gives its ID tokens as their lifetime, 5 minutes when a job sets none. It must exceed the time the job takes until its last publication, `publish.registry-timeout` and five minutes for the tags; in its last five minutes `cutwater publish` ends its wait for the registries and begins no publication, so with a timeout of five minutes or less it publishes nothing. A registry that refuses an ID token near its expiry is reported with the expiry.
- `environment` (`cutwater-publish`) and `mr-environment` (`cutwater-mr`): the environments `cutwater-publish` and `cutwater-mr` prepare, without deploying. CI/CD variables scoped to them reach these jobs alone: the bot token both, the registry tokens `cutwater-publish`; trusted publishers can name `cutwater-publish`.
- `npm-auth` (`token`): `token` leaves npm the token in the variable that `npm.token-variable` in `.cutwater/config.toml` names, or, without that setting, its own configuration, as a package's first publication needs; `trusted-publishing`, for a package that npm already lists, gives `cutwater-publish` the ID token npm's trusted publishing exchanges, `NPM_ID_TOKEN`, and the one its provenance needs, `SIGSTORE_ID_TOKEN`, both of which `cutwater publish` hands to `npm publish` alone.
- `crates-io-auth` (`token`): `token` leaves cargo the token in `CARGO_REGISTRY_TOKEN`; `trusted-publishing` gives `cutwater-publish` the ID token `CRATES_IO_ID_TOKEN`, which `cutwater publish` exchanges for a crates.io token at crates.io's trusted publishing endpoint, or the one `CUTWATER_CRATES_IO_TOKENS` names, just before it publishes the first crate, so a run that publishes no crate exchanges nothing. It keeps the ID token from every process it starts, gives the crates.io token to `cargo publish` alone, where the build scripts of the crate's verification build can read it as they can a `CARGO_REGISTRY_TOKEN`, and revokes it once the last crate is published, or however the run ends. A job that is canceled or times out revokes nothing, and the token expires 30 minutes after the exchange. crates.io exchanges an ID token once, so a crate whose turn comes later than that, after waiting for the crates it depends on, is not published and is left to the next run of the job. A crate that names `crates-io` as its only registry in `publish` is published the same way. A set `CARGO_REGISTRY_TOKEN`, as the first publication of a crate needs, takes its place, with a warning. crates.io trusts pipelines of GitLab.com only.
- `sign-checksums` (`false`): whether `cutwater-publish` signs the `SHA256SUMS` of every release that has files, as [Commands](#commands) describes. It gives the job the ID token `COSIGN_ID_TOKEN` for cosign, which the job downloads at the component's pinned version when the commit releases something. Sigstore's public instance accepts the ID tokens of GitLab.com, not those of a self-managed instance.
- `download-url` (the generic package registry of `gitlab.com/sakiori-oss/cutwater`): where the releases lie, each in `<version>/`.
- `cosign-url` (cosign's GitHub releases): where cosign's releases lie, each in `v<version>/`.
- `trusted-root` (none): a Sigstore trusted root file in the project, for runners that cannot reach Sigstore's public trust root.
- `binary` (none): an executable the pipeline built, relative to the project directory, which the jobs run instead of a release.

A self-managed instance that mirrors the component mirrors the releases with it, in the same layout, and points `download-url` at them, and `cosign-url` at a copy of cosign's releases when its runners cannot reach GitHub. Where they cannot reach Sigstore either, `cosign trusted-root` or Sigstore's TUF repository gives the trusted root, which the project commits and names in `trusted-root`. The signature stays that of cutwater's release pipeline on GitLab.com.

`cutwater-check` and `cutwater-goal` clone the whole history, as they compare with the merge request's base; the other jobs take the project's clone depth, and `cutwater-publish` deepens it as far as the release commits lie. GitLab does not run `cutwater-mr` and `cutwater-publish` again by itself when they fail (`retry: 0`), as each changes something outside the pipeline, and they and `cutwater-released` restore no cache (`cache: []`). Any job's keywords can be overridden by a job of the same name in the including pipeline: GitLab replaces a keyword whose value is a string or a list, such as `stage`, `retry`, `cache` and `needs`, which the component leaves to the stages, and merges one whose value is a map, such as `variables`.

A job that must run only after a release is published, such as one that deploys a snapshot depending on newly released versions or builds the image of a released unit, needs `cutwater-publish`. In the release commit's pipeline it then starts once the publication succeeded, and reads the record of the run, which `cutwater publish --json` prints, from the artifact `cutwater-publish.json`:

```yaml
deploy-snapshot:
  stage: .post
  needs:
    - cutwater-publish
  rules:
    - if: $CI_COMMIT_BRANCH == $CI_DEFAULT_BRANCH
  script:
    - ./deploy-snapshot.sh cutwater-publish.json
```

A job that works only for a release, such as one that builds the files a release publishes, asks `cutwater-released`. That job runs in the stage `.pre` of every pipeline of the default branch and reports three variables, as a dotenv report: `CUTWATER_RELEASED`, which is `true` where `cutwater released` names a unit, so in the pipeline whose `cutwater-publish` releases it, as [Commands](#commands) describes, and `false` in every other; and, when the commit releases exactly one tag, `CUTWATER_RELEASED_VERSION` and `CUTWATER_RELEASED_TAG`. A commit that releases several tags sets the first alone, and its jobs run `cutwater released --json` themselves; a job that extends the component's `.cutwater-tool` has cutwater to run. A job of a later stage receives the variables; a job with `needs` receives them only when `cutwater-released` is among them, without `artifacts: false`.

The hidden job `.cutwater-release` holds the rule and the first line of the script of such a job:

```yaml
build-release:
  stage: build
  rules:
    - !reference [.cutwater-release, rules]
  script:
    - !reference [.cutwater-release, script]
    - ./build-release.sh "$CUTWATER_RELEASED_VERSION"
```

GitLab decides which jobs a pipeline has before any of them runs, so no rule can ask `cutwater released`, and rules cannot read the variables of a dotenv report. The rule therefore only approximates: it creates the job for a push to the default branch that changes `.cutwater/versions.toml`, as the push of every release commit does. The line of the script decides: on the default branch it lets the job go on when `CUTWATER_RELEASED` is `true`, ends it successfully when it is `false`, saying that the pipeline releases nothing, and fails it when the variable is not set, as in a job whose `needs` leave out `cutwater-released`. A push that changes the versions file and releases nothing thus starts these jobs, and each ends at once. Off the default branch the line does nothing, so a job that also builds the same files in merge request pipelines, with a rule of its own for them, takes it too, and needs `cutwater-released` with `optional: true`, as that job exists only on the default branch.

A pipeline that builds cutwater itself, for the `binary` input, defines `cutwater-released` again with the stage of that build and `needs` that name it, as cutwater's own pipeline does.

### Project settings

The project needs:

- the bot's token in the CI/CD variable `gitlab.token-variable` names, `CUTWATER_GITLAB_TOKEN` by default, masked and protected, with the default branch protected so that its pipelines receive it, and scoped to the environments `cutwater-mr` and `cutwater-publish`, with the scope `cutwater-*` or once for each, so that no other job of a pipeline, a test job or a repository's build script, receives it; registry tokens scoped to `cutwater-publish` alike;
- default branch pipelines that are never cancelled automatically, because no other pipeline releases the commit of a cancelled one ([Commands](#commands)): `workflow: auto_cancel: on_new_commit: none` in the pipeline, or _Auto-cancel redundant pipelines_ off in the project's CI/CD settings;
- the release tags protected, so that only the bot creates them where the tier lets a protection rule name a user, and otherwise for the Maintainer role, which the bot then needs;
- a merge method under which the release merge request's pipeline checks the tree that lands: fast-forward merges, merge commits with semi-linear history, merged results pipelines or merge trains;
- the release branch protected, so that only the bot pushes and force pushes it where the tier lets a protection rule name a user, and otherwise the Maintainer role, which the bot then needs, with merging into it allowed to no one;
- where units have release assets, duplicate generic packages refused, so that a later upload cannot shadow a release's file: in the group's _Settings_ > _Packages and registries_, _Duplicate packages_, turn off _Allow duplicates_ in the _Generic_ row, which needs the group's Owner role;
- the registries' publishing credentials, CI/CD variables scoped to the environment `cutwater-publish`: for npm a token in the variable that `npm.token-variable` in `.cutwater/config.toml` names, which `cutwater publish` names to npm without writing it anywhere, or npm's trusted publishing (`npm-auth`); for cargo `CARGO_REGISTRY_TOKEN`, or crates.io's trusted publishing (`crates-io-auth`); a package's first publication needs the token, as both registries add a trusted publisher only to a package that exists; for Maven the deploy repository's credentials, in a `<server>` of Maven's settings with the repository's id, which `prepare` writes;
- for a private registry, the read credentials that `cutwater-goal` needs too, to install and pack against it, to ask it about a unit's first release, or to build a Maven unit against producers from the deploy repository: CI/CD variables scoped to all environments (`*`), as `cutwater-goal` prepares none, which `prepare` writes in both jobs. With `npm.token-variable` set, npm reads the token from the variable it names alone, so give `cutwater-goal` that variable under its `variables`, with a token that may read, such as `$CI_JOB_TOKEN` for GitLab's package registry. A registry that answers a job without them as if the package did not exist leaves `cutwater-goal` to take a version it holds for a free one;
- the resource groups `cutwater-mr` and `cutwater-publish` set to process the oldest pipeline first, through the API once they exist: `PUT /projects/:id/resource_groups/cutwater-mr` with `process_mode=oldest_first`, and the same for `cutwater-publish`.

## Contributing and security

[CONTRIBUTING.md](https://gitlab.com/sakiori-oss/cutwater/-/blob/main/CONTRIBUTING.md) describes how to build and test cutwater, how merge requests land and how cutwater releases itself. Report a vulnerability as [SECURITY.md](https://gitlab.com/sakiori-oss/cutwater/-/blob/main/SECURITY.md) describes, never in a public issue.

## License

MIT
