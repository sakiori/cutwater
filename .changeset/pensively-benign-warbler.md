---
"cutwater": minor
"cutwater-npm": minor
"@sakiori/cutwater-bin-linux-x64": minor
"@sakiori/cutwater-bin-linux-arm64": minor
"@sakiori/cutwater-bin-darwin-x64": minor
"@sakiori/cutwater-bin-darwin-arm64": minor
---

A unit names the files it is built from beyond those it ships, such as sources outside its folder, with `built-from` patterns relative to the repository root, in the syntax of `shipped`. A change to them needs a changeset for the unit in `check`, and `add` preselects the unit, as for a change to its shipped files; the unit neither packs nor publishes them.
