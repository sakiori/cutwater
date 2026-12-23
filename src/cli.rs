//! The command line.

use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};

use crate::changeset::Bump;
use crate::commands;

/// Releases the units of a repository through one merge request that a bot
/// keeps up to date, from changeset files reviewed with each change.
#[derive(Debug, Parser)]
#[command(name = "cutwater", version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Set the repository up: create .cutwater/config.toml for the npm
    /// packages and Cargo crates it finds, importing the settings of
    /// Changesets, and seed the version manifest with the versions their
    /// registries list. With --unit, in a repository that is set up, add
    /// units that no registry takes.
    Init(InitArgs),
    /// Create a changeset: the units a change releases, their bumps and the
    /// entry for the release notes. Without arguments, asks in the terminal.
    Add(AddArgs),
    /// Check that a merge request carries a changeset for every unit whose
    /// shipped files, or files it is built from, it changes, list its edits
    /// of other merge requests' pending changesets, and check that the
    /// units' files hold the versions of the manifest and that the pending
    /// changesets can be released.
    Check(CheckArgs),
    /// List the pending changesets and the releases they make: each unit's
    /// current and next version and why it is released.
    Status(StatusArgs),
    /// Apply the pending changesets: write the new versions, the
    /// references of dependents, the changelogs and the version manifest,
    /// delete the changesets and refresh the lockfiles.
    Version(VersionArgs),
    /// Enter or leave prerelease mode.
    #[command(subcommand)]
    Pre(PreCommand),
    /// Bring the release merge request up to date, in a pipeline of the
    /// default branch: apply the pending changesets to the default branch's
    /// tip, commit the result onto the release branch through GitLab's API
    /// and create or update the merge request, or close it when nothing is
    /// pending. Never merges it.
    Mr(MrArgs),
    /// Check the release merge request, in its pipeline: no pending
    /// changeset names a unit it releases, the units' files hold the
    /// manifest's versions, the project's tags and the registries have
    /// room for the release, and what would be published passes the
    /// adapters' checks; then run the repository checks.
    Goal(GoalArgs),
    /// Publish the release, in a pipeline of the default branch: in the push
    /// pipeline of a unit's release commit, publish what its registry lacks
    /// in dependency order, upload its release assets and their SHA256SUMS,
    /// then tag the release commit and create the GitLab release; in every
    /// other pipeline, check that the releases were published.
    Publish(PublishArgs),
    /// Name the units this commit releases: those whose release commit is
    /// HEAD, one per line with its version and adapter; none in a GitLab CI
    /// pipeline in which `publish` releases nothing. Reaches neither GitLab
    /// nor any registry; a shallow clone is deepened from `origin` as
    /// `publish` deepens it.
    Released(ReleasedArgs),
    /// Release a channel, such as nightly builds: tag the default branch as
    /// it is, on a schedule, without changesets and without a commit.
    #[command(subcommand)]
    Channel(ChannelCommand),
}

#[derive(Debug, Args)]
pub struct AddArgs {
    /// A unit the change releases and its bump: major, minor, patch or none.
    /// Repeat it for several units.
    #[arg(
        long = "unit",
        value_name = "NAME:BUMP",
        value_parser = unit_bump,
        requires = "message",
        conflicts_with = "empty"
    )]
    pub units: Vec<(String, Bump)>,
    /// The entry for the release notes.
    #[arg(long, short, requires = "units", conflicts_with = "empty")]
    pub message: Option<String>,
    /// Create a changeset that releases nothing, for a change that needs no
    /// release.
    #[arg(long)]
    pub empty: bool,
}

#[derive(Debug, Args)]
pub struct CheckArgs {
    /// The commit to compare with, normally the merge request's diff base;
    /// the comparison starts from its merge base with HEAD. Default: the
    /// commit CI_MERGE_REQUEST_DIFF_BASE_SHA names.
    #[arg(long, value_name = "COMMIT")]
    pub base: Option<String>,
}

#[derive(Debug, Args)]
pub struct MrArgs {
    /// Say what would be written and how the merge request would change,
    /// and change nothing on GitLab.
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Debug, Args)]
pub struct GoalArgs {
    /// The commit to compare the version manifest with, normally the merge
    /// request's target; the comparison starts from its merge base with
    /// HEAD. Default: as for `check`, from GitLab's CI variables.
    #[arg(long, value_name = "COMMIT")]
    pub base: Option<String>,
}

#[derive(Debug, Args)]
pub struct PublishArgs {
    /// Say what would be published, uploaded and tagged, and write nothing
    /// to any registry or to GitLab.
    #[arg(long)]
    pub dry_run: bool,
    /// Sign the SHA256SUMS of every release this run makes with this
    /// cosign, a path or a name on the PATH, and the job's ID token in
    /// COSIGN_ID_TOKEN, before anything is published, and add the
    /// signature to the release as SHA256SUMS.sigstore.json. The CI
    /// component passes it with the input `sign-checksums`.
    #[arg(long, value_name = "COSIGN")]
    pub sign_with: Option<std::path::PathBuf>,
    /// Print the record of the run as JSON on standard output: what was
    /// published, uploaded and tagged, and what was found present.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct ReleasedArgs {
    /// Print the commit and its released units, with their tags, as JSON.
    #[arg(long)]
    pub json: bool,
    /// Also write the answer to this file as variables for CI, a GitLab
    /// dotenv report: `CUTWATER_RELEASED`, `true` or `false`, and, when the
    /// commit releases exactly one tag, `CUTWATER_RELEASED_VERSION` and
    /// `CUTWATER_RELEASED_TAG`.
    #[arg(long, value_name = "FILE")]
    pub dotenv: Option<std::path::PathBuf>,
}

#[derive(Debug, Args)]
pub struct InitArgs {
    /// In a repository that is set up, a unit that no registry takes and
    /// that .cutwater/config.toml lists, to add: its tag template is
    /// written into the configuration, unless one is stated, and the
    /// version manifest gets the highest final version that the project's
    /// tags of that template name, as released already. Repeat it for
    /// several units.
    #[arg(long = "unit", value_name = "UNIT")]
    pub units: Vec<String>,
    /// A unit that was never published: it gets no manifest entry, and its
    /// first release is the version its files declare. With --unit, a unit
    /// that was never released, which no tag names: one without an adapter
    /// starts from 0.0.0. Repeat it for several units.
    #[arg(long = "new", value_name = "UNIT")]
    pub new: Vec<String>,
    /// A unit whose declared version is published although its registry
    /// does not list it, as a yanked version: it is seeded with that version
    /// without asking. Repeat it for several units.
    #[arg(long = "published", value_name = "UNIT")]
    pub published: Vec<String>,
}

#[derive(Debug, Args)]
pub struct StatusArgs {
    /// Print the status as JSON.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct VersionArgs {
    /// Print the plan and the files it would change, and change nothing.
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Debug, Subcommand)]
pub enum PreCommand {
    /// Record prerelease mode in .cutwater/pre.toml: from the next release
    /// on, releases are prereleases <version>-<label>.<n>.
    Enter {
        /// The prerelease label, such as beta or rc; also the npm
        /// distribution tag of the prereleases.
        label: String,
    },
    /// Make the next release leave prerelease mode with final versions.
    Exit,
}

#[derive(Debug, Subcommand)]
pub enum ChannelCommand {
    /// Tag the tip of the default branch as the channel's next release, in a
    /// scheduled pipeline of the default branch: compute the version from
    /// the base file, the UTC day and the channel's tags, and create the tag
    /// through GitLab's API with the bot's token, so that the tag's pipeline
    /// runs as the bot and makes the release. A tip whose release is
    /// finished gets no other tag; one whose release has no GitLab Release
    /// yet fails the run, which names the pipeline to repair, unless another
    /// tag has overtaken it. A base file that names a commit the code does
    /// not contain stops it.
    Tag {
        #[command(flatten)]
        channel: ChannelName,
        /// Say what would be done and check that the bot, by its token's
        /// scope and its role, may create the tag, and create nothing.
        #[arg(long)]
        dry_run: bool,
    },
    /// Say where the channel stands: the base, the release at the tip of the
    /// default branch and whether it is finished, or the release that `tag`
    /// would make there. Changes nothing.
    Next {
        #[command(flatten)]
        channel: ChannelName,
        /// Print the state as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Check a tag, in its pipeline, before anything is built and again
    /// before it is published, whatever created it: that it is a release of
    /// a channel, on the checked-out commit of the default branch, of a day
    /// that has begun, with the base that commit gives and contains, after
    /// every other tag of the channel, and that its commit is not released
    /// yet.
    Check {
        /// The tag. Default: the tag of the pipeline, CI_COMMIT_TAG.
        tag: Option<String>,
    },
    /// Print the version that the pipeline builds: its tag's, or in a
    /// pipeline without a tag, and outside one, that of a rehearsal, number
    /// 0 of the day the pipeline began. Needs no network.
    Version {
        /// The tag. Default: the tag of the pipeline, CI_COMMIT_TAG.
        tag: Option<String>,
        #[command(flatten)]
        channel: ChannelName,
        /// Also write the answer to this file as variables for CI, a GitLab
        /// dotenv report: `CUTWATER_CHANNEL_VERSION` and, for a tag,
        /// `CUTWATER_CHANNEL_TAG`.
        #[arg(long, value_name = "FILE")]
        dotenv: Option<std::path::PathBuf>,
    },
    /// Print the release notes of a tag, in Markdown: the project's own
    /// commits since the channel's previous release, without the upstream's,
    /// and the state of the upstream the code moved to.
    Notes {
        /// The tag. Default: the tag of the pipeline, CI_COMMIT_TAG.
        tag: Option<String>,
    },
}

#[derive(Debug, Args)]
pub struct ChannelName {
    /// The channel, where the repository has several.
    #[arg(long, value_name = "NAME")]
    pub channel: Option<String>,
}

fn unit_bump(value: &str) -> Result<(String, Bump), String> {
    let (name, bump) = value
        .rsplit_once(':')
        .ok_or_else(|| format!("`{value}` is not NAME:BUMP"))?;
    if name.is_empty() {
        return Err(format!("`{value}` names no unit"));
    }
    Ok((name.to_string(), bump.parse()?))
}

/// Runs the command line and returns the process's exit status: 1 when a
/// rule is violated, 2 when the tool cannot reach a verdict or deliver it.
pub fn main() -> ExitCode {
    let cli = Cli::parse();
    let result = match cli.command {
        Command::Init(args) => commands::init::run(&args),
        Command::Add(args) => commands::add::run(&args),
        Command::Check(args) => commands::check::run(&args),
        Command::Status(args) => commands::status::run(&args),
        Command::Version(args) => commands::version::run(&args),
        Command::Pre(command) => commands::pre::run(&command),
        Command::Mr(args) => commands::mr::run(&args),
        Command::Goal(args) => commands::goal::run(&args),
        Command::Publish(args) => commands::publish::run(&args),
        Command::Released(args) => commands::released::run(&args),
        Command::Channel(command) => commands::channel::run(&command),
    };
    match result {
        Ok(code) => code,
        // The reader of standard output is gone, as `head` leaves; the
        // command stopped at its next output, so `version` stops before it
        // writes the tree or after it wrote all of it.
        Err(err) if crate::output::is_broken_pipe(&err) => ExitCode::from(2),
        Err(err) => {
            eprintln!("error: {err:#}");
            ExitCode::from(2)
        }
    }
}
