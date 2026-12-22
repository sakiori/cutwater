---
"cutwater": minor
---

`cutwater publish` writes the checksums of a release's files itself and signs them where the project asks for it, so a project no longer has a job for either.

Every release with files now has `SHA256SUMS` among them, a line for each file, uploaded and linked with the others. A fixed group has one, over the files of all its members, in the generic package of the first member with `assets`, in the order the group lists its `units`.

The component's new input `sign-checksums`, off by default, adds the signature `SHA256SUMS.sigstore.json`, a Sigstore bundle that cosign makes with the job's ID token. Its certificate names the project that includes the component. The signature is made before anything is published, so one that cannot be made stops the release while nothing is out. The ID token is `COSIGN_ID_TOKEN`; of the processes that `cutwater publish` starts cosign alone receives it, and the commands of the inputs `setup` and `prepare` see it, as they see every variable of the job. A job of your own that runs `cutwater publish` signs with the new option `--sign-with <cosign>`. Sigstore's public instance accepts the ID tokens of GitLab.com, not those of a self-managed instance.

A project that lists `SHA256SUMS` or `SHA256SUMS.sigstore.json` among a unit's `assets` is refused by every command, with the line to remove. In the merge request that raises cutwater:

1. Remove from `assets` in `.cutwater/config.toml` every file that the jobs you delete in step 2 made, whatever its name: the checksums, the signature, such as `dist/SHA256SUMS.sig`, and a certificate or key beside it. Nothing builds such a file any more, and `publish` fails on the release commit for a pattern that matches no file, when the configuration of that commit can no longer change. Narrow a pattern such as `dist/*` that matches a file named `SHA256SUMS` or `SHA256SUMS.sigstore.json`, if something still makes one.
2. Delete the job that wrote the checksums and the one that signed them, and set `sign-checksums: true` if there was one. `cutwater-publish` then needs the jobs that build the files, where it named the signing job in `needs`.
3. If a signature had another file name or form, tell those who verify it: it is now a bundle of `SHA256SUMS`, and the README shows the command. The certificate names the same pipeline as that of a job of the project's own.

In the record of `cutwater publish --json` the `sha256` of an asset is null for a signature that a dry run did not make.

A file that an interrupted run uploaded for a unit with a registry, and that the run which completes the release did not build, is now linked and listed in `SHA256SUMS` with a warning, as for a unit without a registry, where an `assets` pattern names it; before, it stayed in the package unmentioned. A release that still needs its signature is refused then.

A release of a unit without a registry that is complete also stays as it is when its job runs again and builds one more file: `publish` warns and passes, as the published checksums name the release's files.
