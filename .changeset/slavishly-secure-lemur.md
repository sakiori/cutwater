---
"cutwater": minor
---

`cutwater publish` now releases a commit only in that commit's own push pipeline on the default branch, the pipeline in which `cutwater-released` reports `true` and the project's jobs build the files of a release. Until now it looked at the branch alone. When the release commit's pipeline had failed before the publication, a scheduled pipeline on the same commit, or one started by hand or by the API, ran `publish` as a release: it could publish npm packages without the files that the build jobs make, and it tagged and announced a unit without a registry and without `assets` although nothing had been built. A job of a later commit's pipeline that checked out the release commit did the same.

In every other pipeline of the default branch, `publish` now does on the release commit what it does on a later one: it changes nothing and checks the releases. It fails when a version is missing from its registry, or the release of a unit without a registry is incomplete, and warns when a published version has no tag or no GitLab release yet. Either way it names the push pipeline to repair, also where a newer pipeline of another kind exists on the commit. Running a job of the push pipeline again still publishes, and outside GitLab CI nothing changes.

Where no pipeline can complete a release, the message says so instead of naming a job to run again: GitLab has no push pipeline of the release commit, or one without jobs, as after `[skip ci]` or with an invalid `.gitlab-ci.yml`. It then says to add a changeset for the unit and for every unpublished unit released since that depends on it, directly or not, which would otherwise wait for the missing version for ever. Where a unit was not published because it waits for an earlier release, the message names the push pipeline of that release's commit and gives the same advice for the case that this pipeline cannot publish it.

`cutwater released` follows the same rule: in GitLab CI it names units in the push pipeline of the default branch alone, when that pipeline's commit is checked out, and elsewhere prints none, with the reason on standard error.

What to change, if your project relied on the old behaviour:

- You finished a failed release by starting a new pipeline on the release commit: run the jobs of its push pipeline again instead, the build jobs first where their artifacts have expired. If that pipeline does not exist, has no jobs, or cannot succeed with the configuration of its commit, add a changeset for the unit and for every unpublished unit released since that depends on it, directly or not; their next releases take the place of the unfinished ones.
- You run `cutwater publish` in a child pipeline, or in one that a schedule, a trigger or the API starts, or after checking out another commit than the pipeline's: move the job to the push pipeline of the release commit, as the CI/CD component has it. Elsewhere it no longer publishes.
- You call `cutwater released` in another pipeline, such as the release merge request's, to learn the version: read it from `.cutwater/versions.toml` there.
- You test `CI_PIPELINE_SOURCE` beside `cutwater released` in a script of your own: the test is no longer needed.
