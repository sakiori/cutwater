//! `channel`: the releases of a channel. `tag` alone decides a version, from
//! the base file and the channel's tags on `origin`, and creates the tag;
//! the commands of the tag's pipeline take the version from the tag.

use std::collections::{BTreeMap, BTreeSet};
use std::process::ExitCode;

use anyhow::{Context, Result, anyhow, bail};
use chrono::SecondsFormat;
use serde::Serialize;

use super::quoted;
use crate::channel::{self, MAX_PER_DAY, Release, Tag, Upstream};
use crate::ci;
use crate::cli::ChannelCommand;
use crate::config::{CONFIG_FILE, ChannelSettings, Config};
use crate::forge::Forge;
use crate::forge::access::{TagRight, TagRights};
use crate::forge::gitlab::{BotCommand, Connection, GitLab};
use crate::git::Git;

/// The tag of a tag pipeline.
const COMMIT_TAG_VARIABLE: &str = "CI_COMMIT_TAG";
const PIPELINE_CREATED_VARIABLE: &str = "CI_PIPELINE_CREATED_AT";
const JOB_STARTED_VARIABLE: &str = "CI_JOB_STARTED_AT";

pub fn run(command: &ChannelCommand) -> Result<ExitCode> {
    let cwd = std::env::current_dir().context("cannot read the current directory")?;
    let git = Git::discover(&cwd)?;
    let config = Config::load(git.root())?;
    match command {
        ChannelCommand::Tag { channel, dry_run } => {
            tag(&git, &config, channel.channel.as_deref(), *dry_run)
        }
        ChannelCommand::Next { channel, json } => {
            next(&git, &config, channel.channel.as_deref(), *json)
        }
        ChannelCommand::Check { tag } => check(&git, &config, tag.as_deref()),
        ChannelCommand::Version {
            tag,
            channel,
            dotenv,
        } => version(
            &git,
            &config,
            tag.as_deref(),
            channel.channel.as_deref(),
            dotenv.as_deref(),
        ),
        ChannelCommand::Notes { tag } => notes(&git, &config, tag.as_deref()),
    }
}

/// The channel `named`, or the only one.
fn channel_of<'c>(config: &'c Config, named: Option<&str>) -> Result<&'c ChannelSettings> {
    let names = || quoted(config.channels.iter().map(|channel| channel.name.get_ref()));
    match (config.channels.as_slice(), named) {
        ([], _) => bail!("{CONFIG_FILE} has no channel; add a `[[channel]]`"),
        ([channel], None) => Ok(channel),
        (_, None) => bail!(
            "{CONFIG_FILE} has several channels; name one of {} with `--channel`",
            names()
        ),
        (channels, Some(name)) => channels
            .iter()
            .find(|channel| channel.name.get_ref() == name)
            .with_context(|| format!("{CONFIG_FILE} has no channel `{name}`, only {}", names())),
    }
}

/// The tag a command is about: the one given, or else the pipeline's.
fn tag_of(given: Option<&str>) -> Option<String> {
    given
        .map(str::to_string)
        .or_else(|| ci::variable(COMMIT_TAG_VARIABLE))
}

/// The tag a command is about, which it cannot do without.
fn required_tag(given: Option<&str>) -> Result<String> {
    tag_of(given).with_context(|| {
        format!("name a tag, or run this in the pipeline of one, which sets {COMMIT_TAG_VARIABLE}")
    })
}

/// The channel and the release that the tag `name` names, or why it names
/// none.
fn read_tag<'c>(config: &'c Config, name: &str) -> Result<(&'c ChannelSettings, Tag), String> {
    config
        .channels
        .iter()
        .find_map(|channel| Some((channel, channel.tag.read(name)?)))
        .ok_or_else(|| {
            let forms = quoted(
                config
                    .channels
                    .iter()
                    .map(|channel| channel.tag.to_string()),
            );
            format!(
                "`{name}` is no release of a channel: {CONFIG_FILE} has {}, where `{{date}}` is a \
                 day as YYYYMMDD and `{{n}}` a number from 1 to {MAX_PER_DAY}",
                if forms.is_empty() {
                    "no channel"
                } else {
                    &forms
                }
            )
        })
}

/// The base file of `channel` in the commit `commit`.
fn upstream_at(git: &Git, channel: &ChannelSettings, commit: &str) -> Result<Upstream> {
    let file = &channel.base;
    let text = git.file_at(commit, file)?.with_context(|| {
        format!(
            "the commit {commit} has no `{file}`, which the channel `{}` takes the base of its \
             versions from; it says what the code contains of the upstream",
            channel.name.get_ref()
        )
    })?;
    Upstream::parse(&text).map_err(|problem| anyhow!("{file} in the commit {commit}: {problem}"))
}

/// The releases of `channel`: those of the project's tags `tags` that have
/// its form, whoever created them and on whatever branch.
fn releases(tags: BTreeMap<String, String>, channel: &ChannelSettings) -> Vec<Release> {
    tags.into_iter()
        .filter_map(|(name, commit)| {
            Some(Release {
                tag: channel.tag.read(&name)?,
                commit,
            })
        })
        .collect()
}

/// Brings the whole history of `reference` on `origin` into the clone and
/// returns the commit it points at there.
fn fetch_history(git: &Git, reference: &str) -> Result<String> {
    let mut args = vec!["fetch", "--no-tags", "--quiet"];
    if git.is_shallow()? {
        args.push("--unshallow");
    }
    args.extend(["origin", reference]);
    git.run(&args)
        .with_context(|| format!("cannot fetch the history of {reference} from `origin`"))?;
    git.commit("FETCH_HEAD")?
        .with_context(|| format!("{reference} on `origin` is no commit"))
}

/// The commits of the first-parent history of `commit`, newest first.
fn first_parents(git: &Git, commit: &str) -> Result<Vec<String>> {
    let history = git.run(&["rev-list", "--first-parent", commit])?;
    Ok(history.lines().map(str::to_string).collect())
}

/// The commits of the upstream that the base file of `commit` names and that
/// the history of `commit`, which the clone holds whole, does not contain.
/// The base would follow from a release that is not in the code, and could
/// not fall again once it is released.
fn not_contained(
    git: &Git,
    channel: &ChannelSettings,
    upstream: &Upstream,
    commit: &str,
) -> Result<Vec<String>> {
    let (file, name) = (&channel.base, &upstream.name);
    let mut problems = Vec::new();
    for (key, named) in upstream.commits() {
        if git.commit(named)?.is_none() || !git.is_ancestor(named, commit)? {
            problems.push(format!(
                "`{key}` in {file} is {named}, which the history of {commit} does not contain; \
                 name a commit that it contains, or merge {name} with its history"
            ));
        }
    }
    Ok(problems)
}

/// The base file that `release` was made with, where it had one of the same
/// upstream.
fn upstream_of(
    git: &Git,
    channel: &ChannelSettings,
    upstream: &Upstream,
    release: &Release,
) -> Result<Option<Upstream>> {
    Ok(git
        .file_at(&release.commit, &channel.base)?
        .and_then(|text| Upstream::parse(&text).ok())
        .filter(|before| before.name == upstream.name))
}

/// The tip of the default branch on `origin` and the channel as that commit
/// configures it, whatever commit is checked out: a job that is run again
/// days later must not release the code of its own day as the newest.
struct Tip {
    branch: String,
    commit: String,
    channel: ChannelSettings,
    upstream: Upstream,
    releases: Vec<Release>,
}

impl Tip {
    fn read(git: &Git, branch: &str, named: Option<&str>) -> Result<Tip> {
        // Before the branch: a release that another run makes in between
        // then leaves this one its own tag's name, which GitLab refuses,
        // and never the next number on an older commit.
        let tags = git.project_tags()?;
        let reference = format!("refs/heads/{branch}");
        let listed = git
            .run(&["ls-remote", "origin", &reference])
            .with_context(|| format!("cannot look up `{branch}` on `origin`"))?;
        let commit = listed
            .split_whitespace()
            .next()
            .with_context(|| {
                format!("`origin` has no branch `{branch}`, the configured default branch")
            })?
            .to_string();
        super::mr::fetch(git, branch, &[&commit])?;
        let text = git
            .file_at(&commit, CONFIG_FILE)?
            .with_context(|| format!("the tip of `{branch}`, {commit}, has no {CONFIG_FILE}"))?;
        let channel = channel_of(&Config::parse(&text)?, named)?.clone();
        Ok(Tip {
            upstream: upstream_at(git, &channel, &commit)?,
            releases: releases(tags, &channel),
            channel,
            commit,
            branch: branch.to_string(),
        })
    }

    /// The newest release, where the commit it stands on is not released.
    fn unfinished(&self, forge: &dyn Forge) -> Result<Option<&Tag>> {
        let newest = self
            .releases
            .iter()
            .max_by(|a, b| a.tag.version.cmp(&b.tag.version));
        let Some(Release { tag, commit }) = newest else {
            return Ok(None);
        };
        let released = channel::released(&self.releases, commit, |tag| finished(forge, tag))?;
        Ok(released.is_none().then_some(tag))
    }

    /// The release that a tag created now would make at an unreleased tip,
    /// or why there can be none. The day is GitLab's, as `check` measures
    /// the tag by it: a runner's clock may be wrong.
    fn next(&self, git: &Git) -> Result<Result<Tag, Vec<String>>> {
        let day = channel::utc_day(ci::time(JOB_STARTED_VARIABLE)?);
        let base = self.upstream.base();
        let next = match channel::next(&self.channel.tag, &base, day, &self.releases) {
            Ok(next) => next,
            Err(why) => return Ok(Err(vec![why])),
        };
        if git.is_shallow()? {
            fetch_history(git, &format!("refs/heads/{}", self.branch))?;
        }
        let (channel, upstream, commit) = (&self.channel, &self.upstream, &self.commit);
        let problems = not_contained(git, channel, upstream, commit)?;
        if !problems.is_empty() {
            return Ok(Err(problems));
        }
        if let Some(previous) = previous(git, commit, &next, &self.releases)? {
            let upstreams = upstream_commits(git, channel, upstream, commit, previous)?;
            warn_of_unnamed_update(git, channel, upstream, commit, previous, &upstreams)?;
        }
        Ok(Ok(next))
    }
}

/// Whether the release of `tag` is finished: its pipeline creates the
/// GitLab Release last.
fn finished(forge: &dyn Forge, tag: &Tag) -> Result<bool> {
    let release = forge.release(&tag.name).with_context(|| {
        format!(
            "whether the release of `{}` is finished is unknown",
            tag.name
        )
    })?;
    Ok(release.is_some())
}

/// That the release of `tag` is not finished, and what finishes it.
fn unfinished(forge: &dyn Forge, tag: &Tag) -> String {
    let what = match forge.tag_pipeline(&tag.name) {
        Ok(None) => ", and no pipeline ran for it: run a pipeline for the tag".to_string(),
        Ok(Some(pipeline)) if !pipeline.finished() => {
            format!(": its pipeline {} is `{}`", pipeline.url, pipeline.status)
        }
        Ok(Some(pipeline)) => format!(
            ": its pipeline {} ended as `{}`; run its failed jobs again, or a new pipeline for \
             the tag",
            pipeline.url, pipeline.status
        ),
        Err(err) => format!("; look at the pipeline of the tag, which is not known here: {err:#}"),
    };
    format!(
        "`{}` has no GitLab Release, so its release is not finished{what}",
        tag.name
    )
}

/// Says why the channel can have no next release.
fn refuse(problems: &[String]) -> ExitCode {
    eprintln!("error: the next release cannot be tagged:");
    for problem in problems {
        eprintln!("  {problem}");
    }
    ExitCode::from(1)
}

fn tag(git: &Git, config: &Config, named: Option<&str>, dry_run: bool) -> Result<ExitCode> {
    let branch = &config.default_branch;
    if !dry_run {
        super::check_pipeline("channel tag", branch)?;
    }
    let forge = GitLab::connect(Connection::from_env(
        &config.gitlab,
        BotCommand::ChannelTag,
    )?)?;
    let tip = Tip::read(git, branch, named)?;
    crate::outln!("The tip of `{branch}` is {}.", tip.commit)?;
    let mut code = ExitCode::SUCCESS;
    // The tag that a dry run asks about; that of the release at the tip has
    // the form of the next one.
    let released = channel::released(&tip.releases, &tip.commit, |tag| finished(&forge, tag))?;
    let asked = if let Some(release) = released {
        crate::outln!(
            "It carries the finished release `{}`: nothing to tag.",
            release.name
        )?;
        release.clone()
    } else if let Some(release) = channel::to_finish(&tip.releases, &tip.commit) {
        let problem = unfinished(&forge, release);
        if dry_run {
            crate::outln!("It would get no tag: {problem}.")?;
        } else {
            eprintln!("error: the tip gets no new tag, as it carries one: {problem}");
            code = ExitCode::from(1);
        }
        release.clone()
    } else {
        let next = match tip.next(git)? {
            Ok(next) => next,
            Err(problems) => return Ok(refuse(&problems)),
        };
        // `check` would take the new release for a finished one.
        if finished(&forge, &next)? {
            return Ok(refuse(&[format!(
                "the next tag is `{}`, and a GitLab Release of that name exists already, without \
                 its tag; delete that Release, or tag on the next day, by UTC",
                next.name
            )]));
        }
        match tip.unfinished(&forge) {
            Ok(None) => {}
            Ok(Some(newest)) => eprintln!("warning: {}", unfinished(&forge, newest)),
            Err(err) => eprintln!("warning: {err:#}"),
        }
        if dry_run {
            crate::outln!("Would create the tag `{}` there.", next.name)?;
        } else {
            create(&forge, &tip, &next)?;
        }
        next
    };
    if dry_run {
        return may_create(&forge, &asked);
    }
    Ok(code)
}

/// Creates the tag of `next` at the tip. The tag tells whether it worked,
/// not GitLab's answer, which may be lost on its way.
fn create(forge: &dyn Forge, tip: &Tip, next: &Tag) -> Result<()> {
    let message = format!("Release {}", next.version);
    if let Err(err) = forge.create_tag(&next.name, &tip.commit, &message)
        && forge.tag(&next.name)?.as_ref() != Some(&tip.commit)
    {
        return Err(err);
    }
    crate::outln!(
        "Created the tag `{}` there, whose pipeline makes the release: {} is based on {} {}.",
        next.name,
        next.version,
        tip.upstream.name,
        tip.upstream.release.version
    )?;
    Ok(())
}

/// Says whether the bot may create the tag of `tag`.
fn may_create(forge: &dyn Forge, tag: &Tag) -> Result<ExitCode> {
    let what = format!("the tag `{}`", tag.name);
    let mut rights = match TagRights::read(forge)? {
        Ok(rights) => rights,
        Err(why) => {
            eprintln!("error: {why}");
            return Ok(ExitCode::from(1));
        }
    };
    Ok(match rights.may_create(&tag.name, &what) {
        TagRight::Allowed => {
            if let Some(unknown) = &rights.unknown_scope {
                eprintln!("warning: {unknown}");
            }
            crate::outln!("The bot `{}` may create {what}.", rights.bot.username)?;
            ExitCode::SUCCESS
        }
        TagRight::Denied(why) => {
            eprintln!("error: {why}");
            ExitCode::from(1)
        }
        TagRight::Unknown(why) => {
            eprintln!("error: {why}");
            ExitCode::from(2)
        }
    })
}

/// The JSON form of `next`.
#[derive(Serialize)]
struct State<'a> {
    channel: &'a str,
    /// The tip of the default branch.
    tip: &'a str,
    upstream: &'a Upstream,
    base: String,
    /// The tag by which the tip is released or can still be.
    release: Option<&'a str>,
    /// Whether that release is finished; `None` without one, or when GitLab
    /// cannot be asked.
    published: Option<bool>,
    /// The tag that `tag` would create, at a tip without such a release.
    next: Option<String>,
    /// The newest tag of the channel, where `next` is set and the commit it
    /// stands on is not released.
    unfinished: Option<&'a str>,
}

fn next(git: &Git, config: &Config, named: Option<&str>, json: bool) -> Result<ExitCode> {
    let tip = Tip::read(git, &config.default_branch, named)?;
    // Without tags there is nothing to ask GitLab, and without its answer
    // the tip's highest tag stands for its release.
    let forge =
        || Connection::for_reading(&config.gitlab, "channel next").and_then(GitLab::connect);
    let at_tip = |finished: &dyn Fn(&Tag) -> Result<bool>| {
        channel::released(&tip.releases, &tip.commit, finished)
    };
    let (release, published) = match at_tip(&|tag| finished(&forge()?, tag)) {
        Ok(Some(tag)) => (Some(tag), Some(true)),
        Ok(None) => {
            let tag = channel::to_finish(&tip.releases, &tip.commit);
            (tag, tag.map(|_| false))
        }
        Err(err) => {
            eprintln!("warning: {err:#}");
            (at_tip(&|_| Ok(true))?, None)
        }
    };
    let mut unfinished = None;
    let next = if release.is_some() {
        None
    } else {
        let next = match tip.next(git)? {
            Ok(next) => next,
            Err(problems) => return Ok(refuse(&problems)),
        };
        if !tip.releases.is_empty() {
            unfinished = forge()
                .and_then(|forge| tip.unfinished(&forge))
                .unwrap_or_else(|err| {
                    eprintln!("warning: {err:#}");
                    None
                });
        }
        Some(next)
    };
    let state = State {
        channel: tip.channel.name.get_ref(),
        tip: &tip.commit,
        upstream: &tip.upstream,
        base: tip.upstream.base().to_string(),
        release: release.map(|tag| tag.name.as_str()),
        published,
        next: next.map(|tag| tag.name),
        unfinished: unfinished.map(|tag| tag.name.as_str()),
    };
    if json {
        crate::outln!(
            "{}",
            serde_json::to_string_pretty(&state).context("cannot write the state as JSON")?
        )?;
        return Ok(ExitCode::SUCCESS);
    }
    crate::outln!(
        "The tip of `{}` is {}; it contains {} {}, so the base is {}.",
        config.default_branch,
        state.tip,
        state.upstream.name,
        state.upstream.release.version,
        state.base
    )?;
    if let Some(release) = state.release {
        let finished = match state.published {
            Some(true) => "finished",
            Some(false) => "not finished",
            None => "finished or not, which is unknown",
        };
        crate::outln!("It carries the release `{release}`, {finished}.")?;
    }
    if let Some(next) = &state.next {
        crate::outln!("The next release is `{next}`.")?;
    }
    if let Some(unfinished) = state.unfinished {
        crate::outln!("The release before it, `{unfinished}`, is not finished.")?;
    }
    Ok(ExitCode::SUCCESS)
}

fn check(git: &Git, config: &Config, given: Option<&str>) -> Result<ExitCode> {
    let name = required_tag(given)?;
    let (channel, tag) = match read_tag(config, &name) {
        Ok(read) => read,
        Err(why) => {
            eprintln!("error: {why}");
            return Ok(ExitCode::from(1));
        }
    };
    let head = git
        .commit("HEAD")?
        .context("the repository has no commit checked out")?;
    let branch = &config.default_branch;
    let releases = releases(git.project_tags()?, channel);
    let mut problems = Vec::new();
    match releases.iter().find(|release| release.tag == tag) {
        None => problems.push(format!("`origin` has no tag `{name}`")),
        Some(release) if release.commit != head => problems.push(format!(
            "`{name}` points at {}, not at the checked-out commit {head}",
            release.commit
        )),
        Some(_) => {}
    }
    let began = ci::time(PIPELINE_CREATED_VARIABLE)?;
    if tag.day > channel::utc_day(began) {
        problems.push(format!(
            "`{name}` is of a day that had not begun, by UTC, when its pipeline did, at {}",
            began.to_rfc3339_opts(SecondsFormat::Secs, true)
        ));
    }
    let tip = fetch_history(git, &format!("refs/heads/{branch}"))?;
    let line = first_parents(git, &tip)?;
    let mut later = &line[..0];
    match line.iter().position(|commit| *commit == head) {
        None => problems.push(format!(
            "the checked-out commit {head} is not in the first-parent history of `{branch}`"
        )),
        Some(at) => later = &line[..at],
    }
    let upstream = upstream_at(git, channel, &head)?;
    if tag.base() != upstream.base() {
        problems.push(format!(
            "`{name}` has the base {}, but the code contains {} {}, which gives the base {}",
            tag.base(),
            upstream.name,
            upstream.release.version,
            upstream.base()
        ));
    }
    problems.extend(not_contained(git, channel, &upstream, &head)?);
    problems.extend(channel::out_of_order(&tag, later, &releases));
    if problems.is_empty() {
        let forge = GitLab::connect(Connection::for_reading(&config.gitlab, "channel check")?)?;
        match channel::released(&releases, &head, |tag| finished(&forge, tag))? {
            None => {}
            Some(release) if *release == tag => problems.push(format!(
                "`{name}` has its GitLab Release already, and a finished release is not made again"
            )),
            Some(release) => problems.push(format!(
                "its commit is released already, as `{}`",
                release.name
            )),
        }
    }
    if problems.is_empty() {
        crate::outln!(
            "`{name}` may be released: it is the next release of the channel `{}`, based on {} {}.",
            channel.name.get_ref(),
            upstream.name,
            upstream.release.version
        )?;
        return Ok(ExitCode::SUCCESS);
    }
    eprintln!("error: `{name}` cannot be released:");
    for problem in problems {
        eprintln!("  {problem}");
    }
    Ok(ExitCode::from(1))
}

fn version(
    git: &Git,
    config: &Config,
    given: Option<&str>,
    named: Option<&str>,
    dotenv: Option<&std::path::Path>,
) -> Result<ExitCode> {
    let tag = match tag_of(given) {
        Some(name) => Some(read_tag(config, &name).map_err(|why| anyhow!(why))?.1),
        None => None,
    };
    let version = match &tag {
        Some(tag) => tag.version.clone(),
        None => {
            let channel = channel_of(config, named)?;
            let base = upstream_at(git, channel, "HEAD")?.base();
            channel
                .tag
                .rehearsal(
                    &base,
                    channel::utc_day(ci::time(PIPELINE_CREATED_VARIABLE)?),
                )
                .map_err(|why| anyhow!(why))?
        }
    };
    if let Some(file) = dotenv {
        let mut text = format!("CUTWATER_CHANNEL_VERSION={version}\n");
        if let Some(tag) = &tag {
            text.push_str(&format!("CUTWATER_CHANNEL_TAG={}\n", tag.name));
        }
        std::fs::write(file, text).with_context(|| format!("cannot write {}", file.display()))?;
    }
    crate::outln!("{version}")?;
    Ok(ExitCode::SUCCESS)
}

fn notes(git: &Git, config: &Config, given: Option<&str>) -> Result<ExitCode> {
    let name = required_tag(given)?;
    let (channel, tag) = read_tag(config, &name).map_err(|why| anyhow!(why))?;
    let releases = releases(git.project_tags()?, channel);
    let commit = &releases
        .iter()
        .find(|release| release.tag == tag)
        .with_context(|| format!("`origin` has no tag `{name}`"))?
        .commit;
    if git.commit(commit)?.is_none() {
        bail!("this clone lacks the commit {commit} of `{name}`; check the tag out");
    }
    // Which commits are new shows only in the whole history: where it is cut
    // off, those of the upstream or of the previous release would count too.
    if git.is_shallow()? {
        fetch_history(git, &format!("refs/tags/{name}"))?;
    }
    let Some(previous) = previous(git, commit, &tag, &releases)? else {
        crate::outln!(
            "This is the first release of the channel `{}`.",
            channel.name.get_ref()
        )?;
        return Ok(ExitCode::SUCCESS);
    };
    let upstream = upstream_at(git, channel, commit)?;
    if let Some(update) = update(git, channel, &upstream, previous)? {
        crate::outln!("{update}\n")?;
    }
    let upstreams = upstream_commits(git, channel, &upstream, commit, previous)?;
    warn_of_unnamed_update(git, channel, &upstream, commit, previous, &upstreams)?;
    let changes = changes(git, &channel.base, commit, previous, &upstreams)?;
    if changes.is_empty() {
        crate::outln!(
            "The project changed nothing of its own since {}.",
            previous.tag.name
        )?;
        return Ok(ExitCode::SUCCESS);
    }
    crate::outln!("Changes since {}:\n", previous.tag.name)?;
    for subject in changes {
        crate::outln!("- {subject}")?;
    }
    Ok(ExitCode::SUCCESS)
}

/// The release of the channel before `tag`: the highest before it of the
/// nearest commit below `commit` in its first-parent history. Another tag of
/// `commit` itself has the same code, so nothing is new since.
fn previous<'t>(
    git: &Git,
    commit: &str,
    tag: &Tag,
    releases: &'t [Release],
) -> Result<Option<&'t Release>> {
    let line = first_parents(git, commit)?;
    Ok(line.iter().skip(1).find_map(|id| {
        releases
            .iter()
            .filter(|release| release.commit == *id && release.tag.version < tag.version)
            .max_by(|a, b| a.tag.version.cmp(&b.tag.version))
    }))
}

/// The line that names the state of the upstream the code moved to since
/// `previous`; `None` where it did not move. A release of another tool has
/// no base file to compare with.
fn update(
    git: &Git,
    channel: &ChannelSettings,
    upstream: &Upstream,
    previous: &Release,
) -> Result<Option<String>> {
    let (name, state) = (&upstream.name, upstream.state());
    let Some(before) = upstream_of(git, channel, upstream, previous)? else {
        return Ok(Some(format!("Contains {name} `{state}`.")));
    };
    if before.commit() == upstream.commit() {
        return Ok(None);
    }
    let release = &upstream.release;
    let past = if before.release.version != release.version && state != release.tag {
        format!(", past its release {}", release.version)
    } else {
        String::new()
    };
    Ok(Some(format!(
        "Updates {name} from `{}` to `{state}`{past}.",
        before.state()
    )))
}

/// The commits of the upstream that the base files name of `commit` and of
/// those before it, down to `previous`, as far as the clone holds them. All
/// that they contain is the upstream's: an update that was reverted stays in
/// the history, though the base file no longer names it.
fn upstream_commits(
    git: &Git,
    channel: &ChannelSettings,
    upstream: &Upstream,
    commit: &str,
    previous: &Release,
) -> Result<BTreeSet<String>> {
    let writes = git.run(&[
        "log",
        "--full-history",
        "--no-show-signature",
        "--format=%H",
        commit,
        "--not",
        &previous.commit,
        "--",
        &channel.base,
    ])?;
    let mut states = vec![upstream.clone()];
    for write in writes.lines() {
        let text = git.file_at(write, &channel.base)?;
        states.extend(text.and_then(|text| Upstream::parse(&text).ok()));
    }
    let mut commits = BTreeSet::new();
    for (_, named) in states.iter().flat_map(Upstream::commits) {
        if git.commit(named)?.is_some() {
            commits.insert(named.to_string());
        }
    }
    Ok(commits)
}

/// Warns where `commit` seems to hold an update from the upstream that the
/// base file does not name: commits since `previous` that neither contain a
/// commit of the project nor are among `upstreams`, those the base files
/// name. A branch that the project began at a commit of the upstream looks
/// the same, so this is no reason to stop a release.
fn warn_of_unnamed_update(
    git: &Git,
    channel: &ChannelSettings,
    upstream: &Upstream,
    commit: &str,
    previous: &Release,
    upstreams: &BTreeSet<String>,
) -> Result<()> {
    let mut args = vec![
        "rev-list",
        "--topo-order",
        "--reverse",
        "--parents",
        commit,
        "--not",
        &previous.commit,
    ];
    args.extend(upstreams.iter().map(String::as_str));
    let listed = git.run(&args)?;
    // Whether each commit is the project's or contains one that is, parents
    // before children.
    let mut own: BTreeMap<&str, bool> = BTreeMap::new();
    let mut foreign = 0;
    for line in listed.lines() {
        let mut names = line.split(' ');
        let Some(id) = names.next() else { continue };
        let mut any = false;
        for parent in names {
            any |= match own.get(parent) {
                Some(known) => *known,
                None => {
                    let mut known = true;
                    for named in upstreams {
                        known &= !git.is_ancestor(parent, named)?;
                    }
                    own.insert(parent, known);
                    known
                }
            };
        }
        own.insert(id, any);
        foreign += usize::from(!any);
    }
    if foreign > 0 {
        eprintln!(
            "warning: {foreign} of the commits since `{}` contain no commit of the project, as \
             those of an update from {} do that {} does not name; if they are one, name it there, \
             as the release notes list them as the project's",
            previous.tag.name, upstream.name, channel.base
        );
    }
    Ok(())
}

/// The subjects of the project's own commits that `commit` has and
/// `previous` does not, newest first, without those that `upstreams`
/// contain. A merge says nothing that the commits it brings in do not say,
/// and a commit that changes the base file `base` alone nothing that the line
/// of the update does not.
fn changes(
    git: &Git,
    base: &str,
    commit: &str,
    previous: &Release,
    upstreams: &BTreeSet<String>,
) -> Result<Vec<String>> {
    let log = |format: &str, paths: &[&str]| {
        let mut args = vec![
            "log",
            "--no-merges",
            "--full-history",
            "--topo-order",
            "--no-show-signature",
            format,
            commit,
            "--not",
            &previous.commit,
        ];
        args.extend(upstreams.iter().map(String::as_str));
        args.push("--");
        args.extend(paths);
        git.run(&args)
    };
    let write = log("--format=%H", &[&format!(":(top,literal){base}")])?;
    let mut write: BTreeSet<&str> = write.lines().collect();
    let others = log(
        "--format=%H",
        &[":(top)", &format!(":(top,exclude,literal){base}")],
    )?;
    for other in others.lines() {
        write.remove(other);
    }
    Ok(log("--format=%H %s", &[])?
        .lines()
        .filter_map(|line| line.split_once(' '))
        .filter(|(id, _)| !write.contains(id))
        .map(|(_, subject)| subject.to_string())
        .collect())
}
