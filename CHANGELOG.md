# cutwater

## 0.4.0

### Minor Changes

- The CI/CD component now decides whether a pipeline releases its commit, so a project no longer writes that itself. Its new job `cutwater-released` runs in the stage `.pre` of every pipeline of the default branch and reports `CUTWATER_RELEASED`, `true` in the push pipeline of a release commit and `false` in every other, and, when the commit releases exactly one tag, `CUTWATER_RELEASED_VERSION` and `CUTWATER_RELEASED_TAG`. Its new hidden job `.cutwater-release` holds the rule and the first script line of a job that works only for a release, taken with `!reference [.cutwater-release, rules]` and `!reference [.cutwater-release, script]`; the README, under "The GitLab CI/CD component", shows such a job and says what the rule cannot know. A project that includes the component gets this one job, and may then delete its own job that ran `cutwater released` and its own rule and script line for release jobs. A job that read the released version or tag out of `cutwater-publish.json` may read the two variables instead when the commit releases exactly one tag, once `cutwater-released` is among its `needs`.

  Two things to know before taking this version. The publication now waits for `cutwater-released` as it waits for every job of an earlier stage, so a failure of that job, such as a download that did not come through, holds `cutwater-publish` back until the job is run again. And a project that gives the component the `binary` input a file its own pipeline builds must define `cutwater-released` again with the stage and the `needs` of that build, since the stage `.pre` comes before it; the README shows how.

  `cutwater-mr` and `cutwater-publish` now have `retry: 0`, and they and `cutwater-released` `cache: []`: a project may delete the same settings from its own pipeline, and one that wants a retry or a cache there defines the job again with it.

  `cutwater released --dotenv <file>` writes these variables to a file.
- `cutwater-publish` now has a timeout, the new component input `publish-timeout`, one hour by default: set it higher when a publication takes longer. `publish.registry-timeout`, now 1800 seconds by default instead of 600, no longer bounds a wait after each unit: `cutwater publish` stops waiting for the registries that many seconds after its latest successful publication. In the last five minutes of the job's timeout it neither waits nor begins a publication, so that the tags have time: a job of your own that runs `cutwater publish` with a timeout of five minutes or less publishes nothing, and needs a longer one. Nothing else has to change in a project that includes the component.

  `cutwater publish` publishes every missing unit first and then waits for the registries to list them, instead of waiting after each unit, so the registries' delays no longer add up between publications and the job's ID tokens are used at its start. A crate is the exception: it still waits first for the crates it depends on, which cargo resolves from the registry.

  A unit gets its tag and release once its registry lists it, and a fixed group once every member is listed, whether this run published it or an earlier one. A dependent npm package or Maven unit may therefore be published and tagged while a dependency of the same release is not yet listed. A unit that is not listed when the wait ends gets no tag, and the job fails and says of each unit left what holds it; running the job again publishes only what is still missing and creates the tags and releases still missing. A unit whose publication failed although its registry lists the version is released, with the failure as a warning. When a registry cannot answer before anything is published, the run stops and publishes and tags nothing, a unit already listed included; run the job again. A Maven unit whose release build fails stops the run the same way, and running the job again helps only once the build succeeds.

  GitLab gives a job's ID tokens the job's timeout as their lifetime, 5 minutes for a job without one, which is why the job has one now; a registry that refuses an ID token near its expiry is reported with the expiry. With `crates-io-auth: trusted-publishing`, `cutwater publish` itself exchanges `CRATES_IO_ID_TOKEN` for a crates.io token just before it publishes the first crate, for a crate that names `crates-io` in `publish` too, keeps the ID token from every process it starts, and revokes the crates.io token once the last crate is published, or however the run ends. The component's shell no longer exchanges it, and a canceled job revokes nothing: the token expires 30 minutes after the exchange. A crate whose turn comes after those 30 minutes is not published, with that reason, and is left to the next run.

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
