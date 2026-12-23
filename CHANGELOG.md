# cutwater

## 0.5.0

### Minor Changes

- **Breaking:** `cutwater publish` and `cutwater released` no longer find a release that lies before the version manifest took its present form. cutwater 0.4.0 changed the entries of `.cutwater/versions.toml` from `api = "1.4.2"` to `api = { version = "1.4.2", tag = "api-v1.4.2" }`, and it found the releases made before that change by the tags the entries record. Now a unit's release commit comes from the history of its entry alone.

  Nothing changes for a project in which every unit has been released since its manifest was converted, or whose manifest never had the old form and could always be read.

  A project that still has bare versions in `.cutwater/versions.toml` sees every command that reads the file stop at the first of those lines. Take 0.4.0 first, by the steps in its changelog, release every unit once, then raise cutwater further.

  A project that converted the manifest and has not released every unit since sees `publish` and `released` fail with `cannot tell the release commit of <units>`. No release of any unit is published until then, and the release merge request does not say so before it is merged. So release every unit with the version of cutwater you have before you raise it. If you meet the message after raising it, add one changeset that names all these units, and with them every unit whose release the failure stopped: running the jobs of that release again cannot finish it. Then merge the release merge request, which the pipeline keeps up to date as before; its pipeline publishes as usual.

  A manifest that one commit broke and a later one restored stops nothing, as before, where the entries are the same on both sides. Where an entry differs, `publish` and `released` fail with the same message.
- **Breaking:** cutwater no longer ships a binary for Macs on Intel. The release has no archive `cutwater-<version>-x86_64-apple-darwin.tar.gz`, and the npm package `cutwater` no longer installs `@sakiori/cutwater-bin-darwin-x64`, whose published versions stay on npm. On such a Mac, `cargo install --locked cutwater` builds an executable from the crate. The npm package says so when it is started there, and so do the jobs of the CI/CD component on such a runner. A Mac with Apple silicon whose Node.js is built for Intel needs one built for arm64.

  The Linux executables no longer hold paths of the machine that built them.
- New: channels, releases that a schedule makes of the default branch as it is, such as nightly builds, without changesets. A `[[channel]]` in `.cutwater/config.toml` names a file that says what the code contains of the upstream and a tag template, such as `v{base}-nightly.{date}.{n}`. `cutwater channel tag` computes the next version and creates its tag through GitLab, and `next`, `check`, `version` and `notes` serve the monitoring and the pipeline of the tag. The README describes them under _Channels_.

  `cutwater publish` checks the scopes of the bot's token before it publishes anything, and fails where GitLab hides the project's releases from the token, which it took for a project without releases before.
- `cutwater publish` now releases a commit only in that commit's own push pipeline on the default branch, the pipeline in which `cutwater-released` reports `true` and the project's jobs build the files of a release. Until now it looked at the branch alone. When the release commit's pipeline had failed before the publication, a scheduled pipeline on the same commit, or one started by hand or by the API, ran `publish` as a release: it could publish npm packages without the files that the build jobs make, and it tagged and announced a unit without a registry and without `assets` although nothing had been built. A job of a later commit's pipeline that checked out the release commit did the same.

  In every other pipeline of the default branch, `publish` now does on the release commit what it does on a later one: it changes nothing and checks the releases. It fails when a version is missing from its registry, or the release of a unit without a registry is incomplete, and warns when a published version has no tag or no GitLab release yet. Either way it names the push pipeline to repair, also where a newer pipeline of another kind exists on the commit. Running a job of the push pipeline again still publishes, and outside GitLab CI nothing changes.

  Where no pipeline can complete a release, the message says so instead of naming a job to run again: GitLab has no push pipeline of the release commit, or one without jobs, as after `[skip ci]` or with an invalid `.gitlab-ci.yml`. It then says to add a changeset for the unit and for every unpublished unit released since that depends on it, directly or not, which would otherwise wait for the missing version for ever. Where a unit was not published because it waits for an earlier release, the message names the push pipeline of that release's commit and gives the same advice for the case that this pipeline cannot publish it.

  `cutwater released` follows the same rule: in GitLab CI it names units in the push pipeline of the default branch alone, when that pipeline's commit is checked out, and elsewhere prints none, with the reason on standard error.

  What to change, if your project relied on the old behaviour:

  - You finished a failed release by starting a new pipeline on the release commit: run the jobs of its push pipeline again instead, the build jobs first where their artifacts have expired. If that pipeline does not exist, has no jobs, or cannot succeed with the configuration of its commit, add a changeset for the unit and for every unpublished unit released since that depends on it, directly or not; their next releases take the place of the unfinished ones.
  - You run `cutwater publish` in a child pipeline, or in one that a schedule, a trigger or the API starts, or after checking out another commit than the pipeline's: move the job to the push pipeline of the release commit, as the CI/CD component has it. Elsewhere it no longer publishes.
  - You call `cutwater released` in another pipeline, such as the release merge request's, to learn the version: read it from `.cutwater/versions.toml` there.
  - You test `CI_PIPELINE_SOURCE` beside `cutwater released` in a script of your own: the test is no longer needed.

### Patch Changes

- `publish --dry-run` names each file that it would upload, `SHA256SUMS` and its signature included. The README says that one changeset for any member of a fixed group satisfies `check`, and its example of two tools released together leaves tests and Markdown without a changeset and points tagged runners to `publish-tags`; and it says how `cutwater-goal` gets the token of a private npm registry where `npm.token-variable` is set.
- `cutwater version` and `cutwater publish` read the release headings of Keep a Changelog, such as `## [1.2.3](<url>) - 2026-12-23`: in a changelog that has them, the new entry goes before the newest release, after the introduction and the `Unreleased` section, instead of above the introduction, and the release notes hold that entry alone.

## 0.4.0

### Minor Changes

- The CI/CD component now decides whether a pipeline releases its commit, so a project no longer writes that itself. Its new job `cutwater-released` runs in the stage `.pre` of every pipeline of the default branch and reports `CUTWATER_RELEASED`, `true` in the push pipeline of a release commit and `false` in every other, and, when the commit releases exactly one tag, `CUTWATER_RELEASED_VERSION` and `CUTWATER_RELEASED_TAG`. Its new hidden job `.cutwater-release` holds the rule and the first script line of a job that works only for a release, taken with `!reference [.cutwater-release, rules]` and `!reference [.cutwater-release, script]`; the README, under "The GitLab CI/CD component", shows such a job and says what the rule cannot know. A project that includes the component gets this one job, and may then delete its own job that ran `cutwater released` and its own rule and script line for release jobs. A job that read the released version or tag out of `cutwater-publish.json` may read the two variables instead when the commit releases exactly one tag, once `cutwater-released` is among its `needs`.

  Two things to know before taking this version. The publication now waits for `cutwater-released` as it waits for every job of an earlier stage, so a failure of that job, such as a download that did not come through, holds `cutwater-publish` back until the job is run again. And a project that gives the component the `binary` input a file its own pipeline builds must define `cutwater-released` again with the stage and the `needs` of that build, since the stage `.pre` comes before it; the README shows how.

  `cutwater-mr` and `cutwater-publish` now have `retry: 0`, and they and `cutwater-released` `cache: []`: a project may delete the same settings from its own pipeline, and one that wants a retry or a cache there defines the job again with it.

  `cutwater released --dotenv <file>` writes these variables to a file.
- A unit no longer needs a registry: a project that releases only executables releases them through cutwater too. And the settings that name release tags may change at any time, as the version manifest now records the tag of each release. Every project on 0.3.0 converts its manifest once; the steps are below.

  **Units without a registry.** A unit that belongs to no ecosystem, such as a Go command-line tool, is listed with `adapter = "none"`, its `path` and its `assets`. Its files hold no version: `.cutwater/versions.toml` alone does, `cutwater version` raises it there, and the build takes it from `cutwater released` or, when the commit releases one tag, from `CUTWATER_RELEASED_VERSION`. A crate with `publish = false` can be a unit as well: list it with its `path` and `adapter = "cargo"`, as Cargo's discovery still leaves it out. Before, such a unit failed at publication.

  The project's tags tell what such a unit released before. `cutwater init --unit <unit>`, in a repository that is set up, writes the unit's tag template into the configuration where none is stated, and records in the manifest the highest final version the tags of `origin` name, as released already; a prerelease tag above it is left out and named, so an abandoned prerelease does not move the next release. `--new <unit>` says that a unit was never released, and one without an adapter then starts from 0.0.0. Nobody writes the entry by hand: `cutwater check` accepts it where it is what the command writes, and fails a merge request in which such a unit is listed and not added.

  `cutwater publish` asks no registry about these units and publishes nothing: their release is the tag, the GitLab release and the unit's release assets. The unit's generic package is the record of its files, as the release commit's pipeline uploads every file there before it links any. A tag whose release does not link every file of the package that the unit's asset patterns name, or whose package holds none for one of the patterns, is not a published release; other files in the package are ignored. The release commit's pipeline uploads and links what is missing, with a warning that names a file an earlier run left and this one did not build, and refuses a release or a package that holds another file under the same name; a later pipeline fails while the tag, its release, a file's link or a pattern's file is missing, and says which. A finished release is judged by the configuration of its release commit, so a change of `assets` or `registry-name` holds from the next release on. A release that is complete stays as it is when its job runs again and builds the files to other bytes: `publish` replaces nothing, warns that the files differ, and passes. In the record of `cutwater publish --json` the `state` of such a unit is the new `no-registry`, with `registry` null, and a tag whose release was completed has the new state `release-completed`.

  **The manifest records the tag of each release.** An entry is `api = { version = "1.4.2", tag = "api-v1.4.2" }`, and `cutwater publish` looks for the release under that tag, whatever the configuration says since. So a tag template may change, a unit may be added or removed, join, leave or change a fixed group, and a group may be renamed: the released version stays released, and the next release gets the new name. In 0.3.0 `publish` worked the tag out from the current settings and took a released version for a missing one after such a change. Every unit and fixed group now states its tag template; the default that followed the number of units is gone.

  To take this version, a project on 0.3.0 makes these changes in the merge request that raises cutwater:

  1. Merge no release while you do this, and wait until the pipeline of the last one has tagged it.
  2. In `.cutwater/versions.toml`, write each entry that is a bare version as a table with the tag of that release: `api = "1.4.2"` becomes `api = { version = "1.4.2", tag = "api-v1.4.2" }`. The members of a fixed group all get the group's tag, such as `web = { version = "2.1.0", tag = "frontend-v2.1.0" }`. The tags are those the project's releases have on GitLab. An entry with `seeded = true` stays as it is. This is the one time the file is edited by hand.
  3. In `.cutwater/config.toml`, state the tag templates that are left to the default: `tag` under `[npm]`, `[cargo]` or `[maven]` or in a `[[unit]]` entry, and in every `[[group]]` entry. The default was `v{version}` for a repository's only unit or a group of every unit, and `{unit}-v{version}` or `{group}-v{version}` otherwise. Every command names the line that is missing.
  4. Change scripts of your own that read `.cutwater/versions.toml`: the manifests in the tags of earlier releases keep the old form.

  `cutwater check` cannot read the manifest of the base in that merge request, says so, and passes once the project has every tag the entries record. After it lands, `publish` finds the earlier releases by their tags and publishes nothing again. An open release merge request is rewritten by the next pipeline of the default branch.

  Further changes for every project:

  - `cutwater goal` asks `origin` for the project's tags and fails when it cannot reach it. It fails a release whose tag the project has already, and one that is below the highest release that tags of the unit's template name, as it would be taken for the latest.
  - `cutwater goal` asks the registry about the first release of a unit, one without an entry in the manifest yet, and fails when the registry holds that version already or does not answer; where the registry is private, `cutwater-goal` needs its read credentials. Before, a unit that was listed under another name, or removed and listed again, was tagged and announced at a version published long ago, and its changes were published nowhere. Raise the version in the package's files in the merge request that changes the name.
  - `cutwater check` fails a merge request whose pending changesets cannot be released, as where they lead a unit to the tag that another unit's last release has. Before, only `cutwater mr` said so, on the default branch.
  - The hooks of the clone, such as `post-checkout`, do not run for the temporary checkout of `cutwater mr`, which leaves the index of a commit in progress alone and is complete also in a clone with a sparse working tree.
  - An `assets` pattern that can match no file, such as one that ends in `/`, or that lists `/` in a character class is refused when the configuration is read.
- Two things a project's pipeline wrote by hand before `cutwater publish` now belong to `.cutwater/config.toml`.

  The npm token is named, not written. `token-variable` under `[npm]` names the environment variable that holds the registry's token, such as `NPM_TOKEN`. While the variable is set, `cutwater` gives npm, for each question to the registry and each publication, a temporary user configuration whose one line names the variable as the token of the package's registry; npm takes the token from its environment, and the file never holds it and is gone when npm ends, failed or not. A project that sets it deletes the lines of its `prepare` that write `_authToken` into `~/.npmrc`, and moves what else it kept there:

  - npm no longer reads `~/.npmrc`, nor a file that `NPM_CONFIG_USERCONFIG` names, so the registry goes into each package as `publishConfig.registry`. For a package that names none the token is bound to npm's public registry, and only where npm's own configuration sends the package there too: otherwise the run stops before any request that carries the token and asks for `publishConfig.registry`, and it stops as well where npm's configuration sets `registry` to nothing. Other settings, such as a proxy, go to the project's `.npmrc` or to `NPM_CONFIG_` variables.
  - A registry is reached over `https`; `http` is accepted only for one on the same machine.
  - The variable is one of the project's own. `CI_JOB_TOKEN`, `CI_REGISTRY_PASSWORD`, `CI_DEPENDENCY_PROXY_PASSWORD` and `CI_DEPLOY_PASSWORD`, which GitLab sets for every job, are refused, as naming one would take it from the job's other tools, such as Maven with `${env.CI_JOB_TOKEN}` in its settings. To publish to GitLab's package registry with the job token, give the publishing job a variable with its value, as `NPM_REGISTRY_TOKEN: $CI_JOB_TOKEN` under its `variables`, and name that one.
  - When the variable is unset or empty, `publish` goes on only where the job holds `NPM_ID_TOKEN`, so npm's trusted publishing works as before, with the token for a package's first publication alone; without either it fails before it publishes anything and names the variable. When the job holds both, npm tries trusted publishing first and falls back to the token, and `publish` warns that both are set.

  The files of a release are named. `{version}` in an `assets` pattern stands for the version the unit releases, so a unit can list each archive, as in `dist/cli-{version}-x86_64-unknown-linux-musl.tar.gz`, and a file of another version left beside it is no asset; a pattern that used `{version}` as a glob alternative for a file literally named `version` now means the version. And an npm unit lists with `required-files` the files its published package must hold that the repository does not, such as `dist/index.js` or a prebuilt binary, each by its path below the package's root. A project that sets it deletes the script that tested for those files before `cutwater publish`.

  Two things change for every project with npm units:

  - `cutwater publish` packs every npm package it is about to publish once, before the first publication, checks each archive for the version of the release and the required files, and publishes exactly those archives. A package whose archive is wrong stops the run before anything is published, where it used to fail at its own turn, after the packages before it were published. `publish --dry-run` packs and checks too, so it runs the packages' packing scripts.
  - The job's ID tokens `NPM_ID_TOKEN` and `SIGSTORE_ID_TOKEN` now reach `npm publish` alone, and the variable `npm.token-variable` names `npm view` and `npm publish` alone. No other process `cutwater` starts receives them: not git, not packing with the lifecycle scripts it runs, not cargo, Maven or a repository check. A packing script that read one of them no longer finds it.
- `cutwater-publish` now has a timeout, the new component input `publish-timeout`, one hour by default: set it higher when a publication takes longer. `publish.registry-timeout`, now 1800 seconds by default instead of 600, no longer bounds a wait after each unit: `cutwater publish` stops waiting for the registries that many seconds after its latest successful publication. In the last five minutes of the job's timeout it neither waits nor begins a publication, so that the tags have time: a job of your own that runs `cutwater publish` with a timeout of five minutes or less publishes nothing, and needs a longer one. Nothing else has to change in a project that includes the component.

  `cutwater publish` publishes every missing unit first and then waits for the registries to list them, instead of waiting after each unit, so the registries' delays no longer add up between publications and the job's ID tokens are used at its start. A crate is the exception: it still waits first for the crates it depends on, which cargo resolves from the registry.

  A unit gets its tag and release once its registry lists it, and a fixed group once every member is listed, whether this run published it or an earlier one. A dependent npm package or Maven unit may therefore be published and tagged while a dependency of the same release is not yet listed. A unit that is not listed when the wait ends gets no tag, and the job fails and says of each unit left what holds it; running the job again publishes only what is still missing and creates the tags and releases still missing. A unit whose publication failed although its registry lists the version is released, with the failure as a warning. When a registry cannot answer before anything is published, the run stops and publishes and tags nothing, a unit already listed included; run the job again. A Maven unit whose release build fails stops the run the same way, and running the job again helps only once the build succeeds.

  GitLab gives a job's ID tokens the job's timeout as their lifetime, 5 minutes for a job without one, which is why the job has one now; a registry that refuses an ID token near its expiry is reported with the expiry. With `crates-io-auth: trusted-publishing`, `cutwater publish` itself exchanges `CRATES_IO_ID_TOKEN` for a crates.io token just before it publishes the first crate, for a crate that names `crates-io` in `publish` too, keeps the ID token from every process it starts, and revokes the crates.io token once the last crate is published, or however the run ends. The component's shell no longer exchanges it, and a canceled job revokes nothing: the token expires 30 minutes after the exchange. A crate whose turn comes after those 30 minutes is not published, with that reason, and is left to the next run.
- `cutwater publish` writes the checksums of a release's files itself and signs them where the project asks for it, so a project no longer has a job for either.

  Every release with files now has `SHA256SUMS` among them, a line for each file, uploaded and linked with the others. A fixed group has one, over the files of all its members, in the generic package of the first member with `assets`, in the order the group lists its `units`.

  The component's new input `sign-checksums`, off by default, adds the signature `SHA256SUMS.sigstore.json`, a Sigstore bundle that cosign makes with the job's ID token. Its certificate names the project that includes the component. The signature is made before anything is published, so one that cannot be made stops the release while nothing is out. The ID token is `COSIGN_ID_TOKEN`; of the processes that `cutwater publish` starts cosign alone receives it, and the commands of the inputs `setup` and `prepare` see it, as they see every variable of the job. A job of your own that runs `cutwater publish` signs with the new option `--sign-with <cosign>`. Sigstore's public instance accepts the ID tokens of GitLab.com, not those of a self-managed instance.

  A project that lists `SHA256SUMS` or `SHA256SUMS.sigstore.json` among a unit's `assets` is refused by every command, with the line to remove. In the merge request that raises cutwater:

  1. Remove from `assets` in `.cutwater/config.toml` every file that the jobs you delete in step 2 made, whatever its name: the checksums, the signature, such as `dist/SHA256SUMS.sig`, and a certificate or key beside it. Nothing builds such a file any more, and `publish` fails on the release commit for a pattern that matches no file, when the configuration of that commit can no longer change. Narrow a pattern such as `dist/*` that matches a file named `SHA256SUMS` or `SHA256SUMS.sigstore.json`, if something still makes one.
  2. Delete the job that wrote the checksums and the one that signed them, and set `sign-checksums: true` if there was one. `cutwater-publish` then needs the jobs that build the files, where it named the signing job in `needs`.
  3. If a signature had another file name or form, tell those who verify it: it is now a bundle of `SHA256SUMS`, and the README shows the command. The certificate names the same pipeline as that of a job of the project's own.

  In the record of `cutwater publish --json` the `sha256` of an asset is null for a signature that a dry run did not make.

  A file that an interrupted run uploaded for a unit with a registry, and that the run which completes the release did not build, is now linked and listed in `SHA256SUMS` with a warning, as for a unit without a registry, where an `assets` pattern names it; before, it stayed in the package unmentioned. A release that still needs its signature is refused then.

  A release of a unit without a registry that is complete also stays as it is when its job runs again and builds one more file: `publish` warns and passes, as the published checksums name the release's files.

### Patch Changes

- cutwater reports an inconsistency in its own state as an error instead of panicking.
- cutwater quotes a failed cargo from its first error on, so a cargo that waits for a lock another cargo holds no longer puts `Blocking waiting for file lock on …` in front of the reason a registry query, a packaging, a publication or a lockfile refresh failed.

## 0.3.0

### Minor Changes

- A unit names the files it is built from beyond those it ships, such as sources outside its folder, with `built-from` patterns relative to the repository root, in the syntax of `shipped`. A change to them needs a changeset for the unit in `check`, and `add` preselects the unit, as for a change to its shipped files; the unit neither packs nor publishes them.

### Patch Changes

- cutwater is built with serde_json 1.0.157 and url 2.5.9, which fix the advisories RUSTSEC-2026-0649, RUSTSEC-2026-0650 and RUSTSEC-2026-0659 of serde_json and RUSTSEC-2026-0592 of url.

## 0.2.0

### Minor Changes

- cutwater releases Maven units: an aggregator POM whose version is `${revision}`, with the modules that share it, while the default branch holds the snapshot of its next release. Dependents refer to producers through version properties that `cutwater version` keeps equal to the producers' revisions, and are released with a patch when a producer they depend on at run time is. The release merge request's `goal` builds the released units with their released versions and checks the POMs they would deploy, `publish` deploys only the files the deploy repository lacks, asking that repository alone, and `init` seeds a Maven unit with the highest final version its deploy repository holds.

## 0.1.0

### Minor Changes

- cutwater releases the packages of a repository, npm packages and Cargo crates on GitLab, through one merge request that a bot keeps up to date, from changeset files reviewed with each change. Its GitLab CI/CD component runs the checks, the release merge request and the publication in the pipelines they belong to.
