//! The repository's settings, `.cutwater/config.toml`.

use std::path::Path;

use anyhow::{Context, Result, bail};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use toml::Spanned;

use crate::adapter::AdapterKind;
use crate::channel::Template;

/// The configuration file, relative to the repository root.
pub const CONFIG_FILE: &str = ".cutwater/config.toml";

/// The settings of cutwater for one repository, in `.cutwater/config.toml`.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
#[schemars(title = "cutwater configuration")]
pub struct Config {
    /// The branch that releases are made from and that merge requests target.
    #[serde(default = "default_branch")]
    pub default_branch: String,
    /// The branch that holds the release merge request's commit. A merge
    /// request from this branch of the same project is exempt from the
    /// changeset rule of `check`.
    #[serde(default = "release_branch")]
    pub release_branch: String,
    /// The title of the release merge request, and the first line of its
    /// commit.
    #[serde(default = "release_title")]
    pub release_title: String,
    /// How `mr` and `publish` reach GitLab.
    #[serde(default)]
    pub gitlab: GitLabSettings,
    /// How `publish` publishes.
    #[serde(default)]
    pub publish: PublishSettings,
    /// The npm adapter's settings. Its discovery finds the packages of a
    /// pnpm workspace (`pnpm-workspace.yaml`), an npm workspace
    /// (`workspaces` in `package.json`) or a single `package.json`, at the
    /// repository root.
    #[serde(default)]
    pub npm: NpmSettings,
    /// The Cargo adapter's settings. Its discovery finds the members of the
    /// workspace in the root `Cargo.toml`, or the single crate it declares,
    /// as `cargo metadata` reports them, so cargo must be on the `PATH`.
    #[serde(default)]
    pub cargo: AdapterSettings,
    /// The Maven adapter's settings. Its discovery finds the aggregator
    /// POMs whose version is `${revision}` and that define `revision`
    /// themselves, outside the modules of another such POM, wherever they
    /// lie in the repository; each is a unit, named after its `artifactId`.
    #[serde(default)]
    pub maven: AdapterSettings,
    /// Units listed by hand. A listed unit overrides the discovered unit of
    /// the same name; it needs `path` and `adapter` only when no adapter
    /// discovers it.
    #[serde(default, rename = "unit")]
    pub units: Vec<UnitSettings>,
    /// Fixed groups: units that always share one version and one tag.
    #[serde(default, rename = "group")]
    pub groups: Vec<GroupSettings>,
    /// Channels: releases that a schedule makes of the default branch, such
    /// as nightly builds, without changesets and without a commit. They
    /// stand beside the units, whose releases they do not touch.
    #[serde(default, rename = "channel")]
    pub channels: Vec<ChannelSettings>,
    /// Repository checks: commands that `check`, `goal` or both run after
    /// their own checks. A check receives the units and the plan as JSON on
    /// standard input, runs in the repository root, and fails the step with
    /// a non-zero exit; what it prints appears in the step's output.
    #[serde(default, rename = "check")]
    pub checks: Vec<CheckSettings>,
    #[serde(skip)]
    #[schemars(skip)]
    lines: LineIndex,
}

fn default_branch() -> String {
    "main".to_string()
}

fn release_branch() -> String {
    "cutwater/release".to_string()
}

fn release_title() -> String {
    "Release".to_string()
}

/// The variable that holds the bot token by default.
pub const DEFAULT_TOKEN_VARIABLE: &str = "CUTWATER_GITLAB_TOKEN";

/// The variable of GitLab CI's job token, which `mr` cannot use: commits
/// made with it start no pipelines.
pub const JOB_TOKEN_VARIABLE: &str = "CI_JOB_TOKEN";

/// The variables in which GitLab CI gives every job a credential of its
/// own. One of them cannot hold the npm token: the variable that holds it
/// is taken from every process but npm's, and the job's other tools use
/// these.
const GITLAB_TOKEN_VARIABLES: [&str; 4] = [
    JOB_TOKEN_VARIABLE,
    "CI_REGISTRY_PASSWORD",
    "CI_DEPENDENCY_PROXY_PASSWORD",
    "CI_DEPLOY_PASSWORD",
];

/// How `mr` and `publish` reach GitLab. The instance and the project are
/// those of the pipeline, from `CI_SERVER_URL` and `CI_PROJECT_ID`.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct GitLabSettings {
    /// The environment variable that holds the bot's token: a personal
    /// access token of a bot user, or a project access token, with the
    /// `api` scope, whose commits start pipelines. Never `CI_JOB_TOKEN`.
    #[serde(default = "token_variable")]
    pub token_variable: String,
    /// Usernames of merge queue accounts. A release merge request assigned
    /// to one of them is queued, and `mr` leaves it as it is.
    #[serde(default)]
    pub merge_queue: Vec<String>,
}

impl Default for GitLabSettings {
    fn default() -> Self {
        Self {
            token_variable: token_variable(),
            merge_queue: Vec::new(),
        }
    }
}

fn token_variable() -> String {
    DEFAULT_TOKEN_VARIABLE.to_string()
}

/// How `publish` publishes.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct PublishSettings {
    /// How many seconds after its latest successful publication `publish`
    /// stops waiting for the registries to list the versions a commit
    /// releases, so a version published late is waited for as long as the
    /// first; a publication that fails does not prolong the wait. A
    /// version that its registry does not list by then gets no tag and
    /// fails the run. In the last five minutes of the job's timeout, which
    /// are left to the tags, `publish` neither waits nor publishes.
    #[serde(default = "registry_timeout")]
    #[schemars(range(min = 1))]
    pub registry_timeout: u64,
}

impl Default for PublishSettings {
    fn default() -> Self {
        Self {
            registry_timeout: registry_timeout(),
        }
    }
}

fn registry_timeout() -> u64 {
    1800
}

/// A repository check: a command that a step runs after its own checks.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct CheckSettings {
    /// The check's name, unique among the checks, for the step's output.
    #[schemars(with = "String")]
    pub name: Spanned<String>,
    /// The program and its arguments, run in the repository root without a
    /// shell.
    pub command: Vec<String>,
    /// The steps that run the check.
    pub steps: Vec<CheckStep>,
}

/// A step that runs repository checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum CheckStep {
    /// `cutwater check`, in merge request pipelines.
    Check,
    /// `cutwater goal`, in the release merge request's pipelines.
    Goal,
}

/// How an adapter discovers units, and how its units are tagged.
#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct AdapterSettings {
    /// Whether the adapter's publishable packages are units. Private npm
    /// packages are never units, and a crate with `publish = false` is one
    /// only when it is listed by hand.
    #[serde(default)]
    pub discover: bool,
    /// Names of discovered packages that are not units.
    #[serde(default)]
    #[schemars(with = "Vec<String>")]
    pub exclude: Vec<Spanned<String>>,
    /// The template of the release tags of the adapter's units that set
    /// none of their own, with the placeholders `{unit}` and `{version}`,
    /// such as `{unit}-v{version}`.
    pub tag: Option<String>,
}

/// How the npm adapter discovers units, how its units are tagged, and how
/// npm authenticates when `publish` publishes them.
#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct NpmSettings {
    /// Whether the publishable packages are units. Private npm packages
    /// never are.
    #[serde(default)]
    pub discover: bool,
    /// Names of discovered packages that are not units.
    #[serde(default)]
    #[schemars(with = "Vec<String>")]
    pub exclude: Vec<Spanned<String>>,
    /// The template of the release tags of the npm units that set none of
    /// their own, with the placeholders `{unit}` and `{version}`, such as
    /// `{unit}-v{version}`.
    pub tag: Option<String>,
    /// The environment variable that holds the token of the npm registry.
    /// While it is set, npm receives, for its questions to the registry and
    /// its publications, a temporary user configuration in place of
    /// `~/.npmrc`, which names the variable as the token of the registry in
    /// the package's `publishConfig.registry`; the file never holds the
    /// token. For a package that names no registry it is npm's public
    /// registry, and only where npm's own configuration sends the package
    /// there too; otherwise `publish` stops and asks for
    /// `publishConfig.registry`. No other process receives the variable, so
    /// it is one of the project's own, never one GitLab sets for every job,
    /// such as `CI_JOB_TOKEN`.
    /// Where it is unset, `publish` publishes only with the job's ID token
    /// for npm's trusted publishing, `NPM_ID_TOKEN`, and fails before it
    /// publishes anything without one. Default: none, and npm authenticates
    /// as its own configuration says.
    pub token_variable: Option<String>,
}

/// What every adapter's settings say of discovery and tags.
pub struct Discovery<'a> {
    pub discover: bool,
    pub exclude: &'a [Spanned<String>],
    pub tag: Option<&'a str>,
}

/// A unit: what is versioned and released as one.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct UnitSettings {
    /// The unit's name, unique in the repository: for a discovered unit, its
    /// package's name. The version manifest records the unit's releases
    /// under it, so a unit under another name is a new one.
    #[schemars(with = "String")]
    pub name: Spanned<String>,
    /// The unit's directory, relative to the repository root.
    pub path: Option<String>,
    /// The ecosystem adapter that versions and publishes the unit; `none`
    /// for a unit of no ecosystem, whose version the version manifest alone
    /// holds and which no registry takes. A crate with `publish = false`
    /// that is listed with `cargo` has no registry either. The release of
    /// such a unit is its tag, its GitLab release and its `assets`, and
    /// `cutwater init --unit` adds it.
    pub adapter: Option<AdapterKind>,
    /// Patterns of the files the unit ships, relative to its path, in the
    /// syntax of `.gitignore`: a pattern naming a directory covers everything
    /// under it, a pattern starting with `!` excludes, and the last pattern
    /// that applies to a file decides. Without patterns, or with exclusions
    /// only, every file under the path is shipped. Whatever the patterns
    /// say, a unit never ships the files of units nested under it, nor
    /// `.changeset/` or `.cutwater/`.
    pub shipped: Option<Vec<String>>,
    /// Patterns of the files the unit is built from beyond those it ships,
    /// such as sources outside its path, relative to the repository root,
    /// in the syntax of `shipped`; a pattern starting with `/` is anchored
    /// at the root. A change to a file they select changes the unit as a
    /// change to a shipped file does, even when other units ship it or are
    /// built from it too; the unit neither packs nor publishes these files.
    /// Without a pattern that includes, they select nothing, and an
    /// exclusion takes no file away from those the unit ships. Changes to
    /// `.changeset/` and `.cutwater/` never count.
    pub built_from: Option<Vec<String>>,
    /// The template of the unit's release tags, with the placeholders
    /// `{unit}` and `{version}`. Default: the `tag` of the unit's adapter;
    /// a unit has to have one of the two. A member of a fixed group takes
    /// the group's tags and sets none. A change holds from the unit's next
    /// release on, as the version manifest records the tag of the last one.
    pub tag: Option<String>,
    /// Patterns of the release assets, relative to the repository root, in
    /// glob syntax: files that CI builds before `publish`, which uploads
    /// them to the project's generic package registry and links them from
    /// the release. Every pattern must match a file. `{version}` stands for
    /// the version the unit releases, so that a pattern can name one file,
    /// and a character class for one character of a name, never for a `/`.
    /// A change holds from the unit's next release on.
    /// `publish` writes `SHA256SUMS` over the files itself, so no pattern
    /// names it or its signature, `SHA256SUMS.sigstore.json`.
    #[schemars(with = "Option<Vec<String>>")]
    pub assets: Option<Vec<Spanned<String>>>,
    /// Files the published package of an npm unit must hold, relative to
    /// the package's root, with `/` separators and without patterns: files
    /// that CI builds or stages before `publish`. `publish` looks for them
    /// in the packed archives before it publishes anything, and fails with
    /// the missing ones.
    pub required_files: Option<Vec<String>>,
    /// The package name of the unit's release assets in the generic package
    /// registry, of letters, digits, `.`, `_`, `-` and `+`. Default: the
    /// unit's name with every other character replaced by `-`. A change
    /// holds from the unit's next release on.
    pub registry_name: Option<String>,
}

impl UnitSettings {
    /// The patterns of the unit's release assets, as written.
    pub fn asset_patterns(&self) -> Vec<String> {
        self.assets
            .iter()
            .flatten()
            .map(|pattern| pattern.get_ref().clone())
            .collect()
    }
}

/// A fixed group: two or more units that always share one version.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct GroupSettings {
    /// The group's name.
    #[schemars(with = "String")]
    pub name: Spanned<String>,
    /// The names of the group's units; a unit belongs to at most one group.
    pub units: Vec<String>,
    /// The template of the group's release tags, with the placeholders
    /// `{group}` and `{version}`. A change holds from the group's next
    /// release on, as the version manifest records the tag of the last one.
    #[schemars(required)]
    pub tag: Option<String>,
}

/// A channel: releases of whatever the default branch holds when
/// `cutwater channel tag` runs, each recorded by its tag alone.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct ChannelSettings {
    /// The channel's name, unique among the channels.
    #[schemars(with = "String")]
    pub name: Spanned<String>,
    /// The file that says what the code contains of the upstream, relative
    /// to the repository root, in the form of `schema/upstream.schema.json`.
    /// The base of the channel's versions is the upstream release it names
    /// with the patch number raised by one.
    pub base: String,
    /// The template of the channel's tags,
    /// `<prefix>{base}-<label>.{date}.{n}`, such as
    /// `v{base}-nightly.{date}.{n}`: `{date}` is the UTC day as `YYYYMMDD`,
    /// and `{n}` numbers the day's releases from 1 to 99. The version is the
    /// tag without the prefix.
    #[schemars(with = "String")]
    pub tag: Template,
}

impl Config {
    /// Reads the configuration of the repository at `root`. From here on no
    /// process this one starts receives the variable `npm.token-variable`
    /// names, but the npm commands that use it: whoever reads the
    /// configuration cannot leave that out.
    pub fn load(root: &Path) -> Result<Config> {
        let path = root.join(CONFIG_FILE);
        if !path.is_file() {
            bail!(
                "{CONFIG_FILE} is missing, so this repository is not set up for cutwater; \
                 run `cutwater init` to set it up"
            );
        }
        let text =
            std::fs::read_to_string(&path).with_context(|| format!("cannot read {CONFIG_FILE}"))?;
        let config = Self::parse(&text)?;
        if let Some(variable) = &config.npm.token_variable {
            crate::adapter::keep_npm_token_to_npm(variable);
        }
        Ok(config)
    }

    /// Parses and checks the text of a configuration file.
    pub fn parse(text: &str) -> Result<Config> {
        let mut config: Config =
            toml::from_str(text).map_err(|err| anyhow::anyhow!("{CONFIG_FILE}: {err}"))?;
        config.lines = LineIndex::new(text);
        for (setting, branch) in [
            ("default-branch", &config.default_branch),
            ("release-branch", &config.release_branch),
        ] {
            if branch.trim().is_empty() {
                bail!("{CONFIG_FILE}: `{setting}` is empty; name a branch");
            }
        }
        if config.release_title.trim().is_empty() {
            bail!(
                "{CONFIG_FILE}: `release-title` is empty; give the release merge request a title"
            );
        }
        let variable = &config.gitlab.token_variable;
        if !is_variable_name(variable) {
            bail!(
                "{CONFIG_FILE}: `gitlab.token-variable` is `{variable}`, which is not the name of \
                 an environment variable"
            );
        }
        if variable == JOB_TOKEN_VARIABLE {
            bail!(
                "{CONFIG_FILE}: `gitlab.token-variable` names {JOB_TOKEN_VARIABLE}, but commits \
                 made with the CI job token start no pipelines, so the release merge request \
                 would never be checked; name the variable of a bot's token"
            );
        }
        if let Some(variable) = &config.npm.token_variable
            && !is_variable_name(variable)
        {
            bail!(
                "{CONFIG_FILE}: `npm.token-variable` is `{variable}`, which is not the name of an \
                 environment variable; name the variable that holds the token, never the token"
            );
        }
        if let Some(variable) = &config.npm.token_variable
            && GITLAB_TOKEN_VARIABLES.contains(&variable.as_str())
        {
            bail!(
                "{CONFIG_FILE}: `npm.token-variable` names {variable}, a variable GitLab sets \
                 itself and the job's other tools read, while the variable named here reaches \
                 npm's questions and publications alone: git, cargo, Maven and repository \
                 checks would lose it. Give the publishing job a variable of the project's own \
                 with its value, as `NPM_REGISTRY_TOKEN: ${variable}` under the job's \
                 `variables`, and name that one"
            );
        }
        for (index, check) in config.checks.iter().enumerate() {
            let name = check.name.get_ref();
            let line = config.line(&check.name);
            if name.trim().is_empty() {
                bail!("{CONFIG_FILE}, line {line}: a repository check has an empty `name`");
            }
            if let Some(first) = config.checks[..index]
                .iter()
                .find(|other| other.name.get_ref() == name)
            {
                bail!(
                    "{CONFIG_FILE}, lines {} and {line}: two repository checks are named `{name}`",
                    config.line(&first.name)
                );
            }
            if check
                .command
                .first()
                .is_none_or(|program| program.is_empty())
            {
                bail!(
                    "{CONFIG_FILE}, line {line}: repository check `{name}` has no `command`; \
                     name the program and its arguments"
                );
            }
            if check.steps.is_empty() {
                bail!(
                    "{CONFIG_FILE}, line {line}: repository check `{name}` names no `steps`; \
                     name `check`, `goal` or both"
                );
            }
        }
        for (index, channel) in config.channels.iter().enumerate() {
            let name = channel.name.get_ref();
            let line = config.line(&channel.name);
            if name.trim().is_empty() {
                bail!("{CONFIG_FILE}, line {line}: a channel has an empty `name`");
            }
            for other in &config.channels[..index] {
                let same = if other.name.get_ref() == name {
                    format!("are named `{name}`")
                } else if other.tag == channel.tag {
                    format!("have the `tag` `{}`", channel.tag)
                } else {
                    continue;
                };
                bail!(
                    "{CONFIG_FILE}, lines {} and {line}: two channels {same}",
                    config.line(&other.name)
                );
            }
        }
        for unit in &config.units {
            for pattern in unit.assets.iter().flatten() {
                if let Some(name) = crate::assets::names_a_written_file(pattern.get_ref()) {
                    let signed = if name == crate::assets::SIGNATURE {
                        ", and signs it where the CI component's input `sign-checksums` asks for it"
                    } else {
                        ""
                    };
                    bail!(
                        "{CONFIG_FILE}, line {}: the `assets` of unit `{}` list `{}`, but \
                         `publish` writes {} over the release's files itself{signed}; remove \
                         `{}` from this line, the job that makes the file, and from `assets` \
                         every other file that job makes",
                        config.line(pattern),
                        unit.name.get_ref(),
                        pattern.get_ref(),
                        crate::assets::CHECKSUMS,
                        pattern.get_ref()
                    );
                }
            }
        }
        if config.publish.registry_timeout == 0 {
            bail!(
                "{CONFIG_FILE}: `publish.registry-timeout` is 0; give the registry at least one \
                 second to list a published version"
            );
        }
        if config.default_branch == config.release_branch {
            bail!(
                "{CONFIG_FILE}: `release-branch` and `default-branch` are both `{}`; \
                 the release merge request needs a branch of its own",
                config.release_branch
            );
        }
        for kind in AdapterKind::ALL {
            let settings = config.discovery(kind);
            if !settings.discover && !settings.exclude.is_empty() {
                bail!(
                    "{CONFIG_FILE}, line {}: `{kind}.exclude` excludes discovered units, \
                     but `{kind}.discover` is off; turn discovery on or remove the exclusions",
                    config.line(&settings.exclude[0])
                );
            }
        }
        Ok(config)
    }

    pub fn discovery(&self, kind: AdapterKind) -> Discovery<'_> {
        let settings = match kind {
            AdapterKind::Npm => {
                return Discovery {
                    discover: self.npm.discover,
                    exclude: &self.npm.exclude,
                    tag: self.npm.tag.as_deref(),
                };
            }
            AdapterKind::Cargo => &self.cargo,
            AdapterKind::Maven => &self.maven,
            // Nothing discovers a unit without an adapter.
            AdapterKind::None => {
                return Discovery {
                    discover: false,
                    exclude: &[],
                    tag: None,
                };
            }
        };
        Discovery {
            discover: settings.discover,
            exclude: &settings.exclude,
            tag: settings.tag.as_deref(),
        }
    }

    /// Whether the tag `tag` is a channel's, and so no unit's.
    pub fn is_channel_tag(&self, tag: &str) -> bool {
        self.channels
            .iter()
            .any(|channel| channel.tag.read(tag).is_some())
    }

    /// The entry of the unit `unit`; `None` for one that is not listed.
    pub fn listed(&self, unit: &str) -> Option<&UnitSettings> {
        self.units
            .iter()
            .find(|settings| settings.name.get_ref() == unit)
    }

    /// The line of the configuration file where `value` starts.
    pub fn line<T>(&self, value: &Spanned<T>) -> usize {
        self.lines.line(value.span().start)
    }
}

/// Whether `name` can name an environment variable: letters, digits and
/// `_`, not starting with a digit.
fn is_variable_name(name: &str) -> bool {
    name.chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// The JSON Schema of the configuration file, as the repository publishes it.
#[expect(
    clippy::expect_used,
    reason = "a schemars schema is a JSON value, which always serializes"
)]
pub fn json_schema() -> String {
    let schema = schemars::schema_for!(Config);
    let mut text = serde_json::to_string_pretty(&schema).expect("a schema serializes to JSON");
    text.push('\n');
    text
}

/// The start offsets of a text's lines.
#[derive(Debug, Default)]
struct LineIndex(Vec<usize>);

impl LineIndex {
    fn new(text: &str) -> Self {
        Self(
            std::iter::once(0)
                .chain(text.match_indices('\n').map(|(at, _)| at + 1))
                .collect(),
        )
    }

    /// The one-based line of `offset`.
    fn line(&self, offset: usize) -> usize {
        self.0.partition_point(|&start| start <= offset)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn error(text: &str) -> String {
        format!("{:#}", Config::parse(text).unwrap_err())
    }

    #[test]
    fn defaults() {
        let config = Config::parse("").unwrap();
        assert_eq!(config.default_branch, "main");
        assert_eq!(config.release_branch, "cutwater/release");
        assert!(!config.npm.discover && !config.cargo.discover);
    }

    #[test]
    fn unknown_setting_names_the_setting_and_its_line() {
        let message =
            error("[npm]\ndiscover = true\n\n[[unit]]\nname = \"api\"\nshiped = [\"src/**\"]\n");
        assert!(message.contains("line 6"), "{message}");
        assert!(message.contains("unknown field `shiped`"), "{message}");
    }

    #[test]
    fn unknown_top_level_setting() {
        let message = error("default-branch = \"main\"\nmade-up-setting = true\n");
        assert!(message.contains("line 2"), "{message}");
        assert!(message.contains("`made-up-setting`"), "{message}");
    }

    #[test]
    fn unknown_adapter() {
        let message = error("[[unit]]\nname = \"api\"\npath = \"api\"\nadapter = \"gradle\"\n");
        assert!(message.contains("line 4"), "{message}");
        assert!(message.contains("gradle"), "{message}");
    }

    #[test]
    fn release_branch_must_differ_from_default_branch() {
        let message = error("default-branch = \"trunk\"\nrelease-branch = \"trunk\"\n");
        assert!(message.contains("`release-branch`"), "{message}");
    }

    #[test]
    fn exclusions_need_discovery() {
        let message = error("[cargo]\nexclude = [\"xtask\"]\n");
        assert!(message.contains("line 2"), "{message}");
        assert!(message.contains("`cargo.discover`"), "{message}");
    }

    #[test]
    fn forge_and_merge_request_defaults() {
        let config = Config::parse("").unwrap();
        assert_eq!(config.release_title, "Release");
        assert_eq!(config.gitlab.token_variable, "CUTWATER_GITLAB_TOKEN");
        assert!(config.gitlab.merge_queue.is_empty() && config.checks.is_empty());
    }

    #[test]
    fn the_job_token_variable_is_refused() {
        let message = error("[gitlab]\ntoken-variable = \"CI_JOB_TOKEN\"\n");
        assert!(
            message.contains("`gitlab.token-variable` names CI_JOB_TOKEN"),
            "{message}"
        );
        let message = error("[gitlab]\ntoken-variable = \"BOT TOKEN\"\n");
        assert!(
            message.contains("not the name of an environment variable"),
            "{message}"
        );
    }

    #[test]
    fn npm_token_is_named_by_its_variable() {
        let config = Config::parse("[npm]\ntoken-variable = \"NPM_TOKEN\"\n").unwrap();
        assert_eq!(config.npm.token_variable.as_deref(), Some("NPM_TOKEN"));
        assert_eq!(Config::parse("").unwrap().npm.token_variable, None);
        // A token written where its variable's name belongs is refused.
        let message = error("[npm]\ntoken-variable = \"npm_aB3-secret/value\"\n");
        assert!(
            message.contains("`npm.token-variable` is `npm_aB3-secret/value`")
                && message.contains("never the token"),
            "{message}"
        );
        let message = error("[cargo]\ntoken-variable = \"CARGO_TOKEN\"\n");
        assert!(
            message.contains("unknown field `token-variable`"),
            "{message}"
        );
    }

    /// A variable GitLab gives every job is no place for a token kept to
    /// npm: naming it would take it from every other process of the job.
    #[test]
    fn gitlab_s_own_token_variables_are_refused_for_npm() {
        for variable in [
            "CI_JOB_TOKEN",
            "CI_REGISTRY_PASSWORD",
            "CI_DEPENDENCY_PROXY_PASSWORD",
            "CI_DEPLOY_PASSWORD",
        ] {
            let message = error(&format!("[npm]\ntoken-variable = \"{variable}\"\n"));
            assert!(
                message.contains(&format!(
                    "`npm.token-variable` names {variable}, a variable GitLab sets itself"
                )) && message.contains(&format!("NPM_REGISTRY_TOKEN: ${variable}")),
                "{message}"
            );
        }
        let config = Config::parse("[npm]\ntoken-variable = \"CI_NPM_TOKEN\"\n").unwrap();
        assert_eq!(config.npm.token_variable.as_deref(), Some("CI_NPM_TOKEN"));
    }

    #[test]
    fn repository_checks_need_a_name_a_command_and_steps() {
        let check = |body: &str| error(&format!("[[check]]\nname = \"lint\"\n{body}"));
        assert!(check("command = []\nsteps = [\"check\"]\n").contains("has no `command`"));
        assert!(check("command = [\"lint\"]\nsteps = []\n").contains("names no `steps`"));
        assert!(check("command = [\"lint\"]\nsteps = [\"publish\"]\n").contains("publish"));
        let message = error(
            "[[check]]\nname = \"lint\"\ncommand = [\"a\"]\nsteps = [\"check\"]\n\n\
             [[check]]\nname = \"lint\"\ncommand = [\"b\"]\nsteps = [\"goal\"]\n",
        );
        assert!(
            message.contains("lines 2 and 7: two repository checks are named `lint`"),
            "{message}"
        );
    }

    #[test]
    fn channels_have_a_name_and_tags_of_their_own() {
        let channel = |name: &str, tag: &str| {
            format!("[[channel]]\nname = \"{name}\"\nbase = \"base.toml\"\ntag = \"{tag}\"\n\n")
        };
        let nightly = channel("nightly", "v{base}-nightly.{date}.{n}");
        let weekly = channel("weekly", "v{base}-weekly.{date}.{n}");
        let config = Config::parse(&format!("{nightly}{weekly}")).unwrap();
        assert!(config.is_channel_tag("v0.1.14-weekly.20261222.1"));
        assert!(!config.is_channel_tag("v0.1.14"));

        let message = error(&format!("{nightly}{nightly}"));
        assert!(
            message.contains("lines 2 and 7: two channels are named `nightly`"),
            "{message}"
        );
        let message = error(&format!(
            "{nightly}{}",
            nightly.replace("\"nightly\"", "\"n\"")
        ));
        assert!(message.contains("two channels have the `tag`"), "{message}");
        let message = error(&channel(" ", "v{base}-nightly.{date}.{n}"));
        assert!(
            message.contains("line 2: a channel has an empty"),
            "{message}"
        );
        let message = error(&channel("nightly", "v{version}"));
        assert!(
            message.contains("line 4") && message.contains("is not of the form"),
            "{message}"
        );
    }

    #[test]
    fn line_index() {
        let lines = LineIndex::new("a\nbc\n\nd");
        assert_eq!(
            [0, 1, 2, 4, 5, 6].map(|offset| lines.line(offset)),
            [1, 1, 2, 2, 3, 4]
        );
    }
}
