---
"cutwater": minor
---

The CI/CD component now decides whether a pipeline releases its commit, so a project no longer writes that itself. Its new job `cutwater-released` runs in the stage `.pre` of every pipeline of the default branch and reports `CUTWATER_RELEASED`, `true` in the push pipeline of a release commit and `false` in every other, and, when the commit releases exactly one tag, `CUTWATER_RELEASED_VERSION` and `CUTWATER_RELEASED_TAG`. Its new hidden job `.cutwater-release` holds the rule and the first script line of a job that works only for a release, taken with `!reference [.cutwater-release, rules]` and `!reference [.cutwater-release, script]`; the README, under "The GitLab CI/CD component", shows such a job and says what the rule cannot know. A project that includes the component gets this one job, and may then delete its own job that ran `cutwater released` and its own rule and script line for release jobs. A job that read the released version or tag out of `cutwater-publish.json` may read the two variables instead when the commit releases exactly one tag, once `cutwater-released` is among its `needs`.

Two things to know before taking this version. The publication now waits for `cutwater-released` as it waits for every job of an earlier stage, so a failure of that job, such as a download that did not come through, holds `cutwater-publish` back until the job is run again. And a project that gives the component the `binary` input a file its own pipeline builds must define `cutwater-released` again with the stage and the `needs` of that build, since the stage `.pre` comes before it; the README shows how.

`cutwater-mr` and `cutwater-publish` now have `retry: 0`, and they and `cutwater-released` `cache: []`: a project may delete the same settings from its own pipeline, and one that wants a retry or a cache there defines the job again with it.

`cutwater released --dotenv <file>` writes these variables to a file.
