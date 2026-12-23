---
"cutwater": minor
---

New: channels, releases that a schedule makes of the default branch as it is, such as nightly builds, without changesets. A `[[channel]]` in `.cutwater/config.toml` names a file that says what the code contains of the upstream and a tag template, such as `v{base}-nightly.{date}.{n}`. `cutwater channel tag` computes the next version and creates its tag through GitLab, and `next`, `check`, `version` and `notes` serve the monitoring and the pipeline of the tag. The README describes them under _Channels_.

`cutwater publish` checks the scopes of the bot's token before it publishes anything, and fails where GitLab hides the project's releases from the token, which it took for a project without releases before.
