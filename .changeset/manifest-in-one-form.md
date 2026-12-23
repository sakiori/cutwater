---
"cutwater": minor
---

**Breaking:** `cutwater publish` and `cutwater released` no longer find a release that lies before the version manifest took its present form. cutwater 0.4.0 changed the entries of `.cutwater/versions.toml` from `api = "1.4.2"` to `api = { version = "1.4.2", tag = "api-v1.4.2" }`, and it found the releases made before that change by the tags the entries record. Now a unit's release commit comes from the history of its entry alone.

Nothing changes for a project in which every unit has been released since its manifest was converted, or whose manifest never had the old form and could always be read.

A project that still has bare versions in `.cutwater/versions.toml` sees every command that reads the file stop at the first of those lines. Take 0.4.0 first, by the steps in its changelog, release every unit once, then raise cutwater further.

A project that converted the manifest and has not released every unit since sees `publish` and `released` fail with `cannot tell the release commit of <units>`. No release of any unit is published until then, and the release merge request does not say so before it is merged. So release every unit with the version of cutwater you have before you raise it. If you meet the message after raising it, add one changeset that names all these units, and with them every unit whose release the failure stopped: running the jobs of that release again cannot finish it. Then merge the release merge request, which the pipeline keeps up to date as before; its pipeline publishes as usual.

A manifest that one commit broke and a later one restored stops nothing, as before, where the entries are the same on both sides. Where an entry differs, `publish` and `released` fail with the same message.
