//! `publish`: publication from the release commit. In the push pipeline of
//! a unit's release commit it publishes, in the order of publication, what
//! the unit's registry lacks, waits for the registries to list all of it,
//! uploads the unit's release assets, and then tags the release commit and
//! creates the GitLab release of every unit, or fixed group with all its
//! members, that its registry lists, whether this run published it or an
//! earlier one. A unit that is not listed gets none and fails the run, and
//! a later run completes the release. In every other pipeline, one of
//! another commit or one of the release commit that no push started, it
//! publishes and tags nothing, and checks that the releases were published.

use std::collections::{BTreeMap, BTreeSet};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde::Serialize;

use super::check::disagreements;
use super::{Repository, quoted};
use crate::adapter::{
    AdapterKind, PublishCheckRequest, PublishOutcome, PublishRequest, PublishedRequest,
    ToolsRequest, UnitRef, VersionQuery, VersionWrite,
};
use crate::assets::{self, Asset, AssetPattern, CHECKSUMS, SIGNATURE};
use crate::changelog;
use crate::cli::PublishArgs;
use crate::config::{CONFIG_FILE, Config};
use crate::forge::gitlab::{BotCommand, Connection, GitLab};
use crate::forge::{CreateAccess, Forge, NewRelease, PackageFile, Release, ReleaseLink};
use crate::manifest::{MANIFEST_FILE, Manifest};
use crate::plan;
use crate::release_commit::{self, Told};
use crate::signature::Signer;
use crate::units;

/// The access level that creating tags and releases needs.
const DEVELOPER: u32 = 30;
/// The highest role of a member, which a group share or a group membership
/// can give.
const OWNER: u32 = 50;
/// The access level of a protected tag rule for the instance's
/// administrators.
const ADMINISTRATOR: u32 = 60;

/// How long `publish` waits between two questions to a registry.
const POLL_INTERVAL: Duration = Duration::from_secs(5);

/// The part of the job's timeout that the waits for the registries leave to
/// what follows them: the uploads, the tags, the releases and the record.
const ROOM_FOR_TAGS: Duration = Duration::from_secs(300);

pub fn run(args: &PublishArgs) -> Result<ExitCode> {
    let repo = Repository::open()?;
    super::check_pipeline("publish", &repo.config.default_branch)?;
    let output = Output { json: args.json };
    let mut run = Run::new(&repo, args.dry_run)?;
    run.sign_with = args.sign_with.clone();
    if run.released.is_empty() && run.older.is_empty() {
        output.say("No unit has a released version to publish.")?;
        return run.finish(&output);
    }
    let forge = GitLab::connect(Connection::from_env(
        &repo.config.gitlab,
        BotCommand::Publish,
    )?)?;
    let clock = SystemClock::new();
    let _publishing = Publishing;
    if let Err(err) = run.publish(&forge, &clock, &output) {
        if crate::output::is_broken_pipe(&err) {
            return Err(err);
        }
        run.fail(Severity::Trouble, format!("{err:#}"));
    }
    run.finish_publishing(|_| true);
    run.finish(&output)
}

/// Gives back what the adapters took for the run's publications, such as a
/// registry token, on every way out of the run: an error and a panic too.
/// The run itself does so as soon as an adapter has published its last
/// unit, so this finds something left only where the run was cut short.
struct Publishing;

impl Drop for Publishing {
    fn drop(&mut self) {
        use std::io::Write;
        for kind in AdapterKind::ALL {
            for warning in kind.adapter().finish_publishing() {
                // Standard error may be closed as well.
                let _ = writeln!(std::io::stderr(), "warning: {warning}");
            }
        }
    }
}

/// Where the account of a run goes: standard output, or standard error
/// when standard output carries the JSON record.
struct Output {
    json: bool,
}

impl Output {
    fn say(&self, line: &str) -> Result<()> {
        if self.json {
            eprintln!("{line}");
        } else {
            crate::outln!("{line}")?;
        }
        Ok(())
    }
}

/// A clock that waits.
pub trait Clock {
    /// The time since an arbitrary start.
    fn now(&self) -> Duration;
    fn sleep(&self, duration: Duration);
}

struct SystemClock {
    start: Instant,
}

impl SystemClock {
    fn new() -> SystemClock {
        SystemClock {
            start: Instant::now(),
        }
    }
}

impl Clock for SystemClock {
    fn now(&self) -> Duration {
        self.start.elapsed()
    }

    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

/// When a run stops waiting for the registries: `publish.registry-timeout`
/// after its latest publication that succeeded, so that a unit published
/// late is waited for as long as the first, and never later than the job's
/// timeout allows, which bounds all the waits of the run together.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Deadline {
    timeout: Duration,
    /// When the run began to publish or last published a unit with
    /// success, on its clock.
    since: Duration,
    /// The moment on the run's clock that leaves the job [`ROOM_FOR_TAGS`]
    /// before its timeout; `None` outside a job.
    limit: Option<Duration>,
}

impl Deadline {
    /// The deadline of a run that begins to publish at `start`, in a job
    /// with `left` until its timeout.
    pub fn new(start: Duration, timeout: Duration, left: Option<Duration>) -> Deadline {
        Deadline {
            timeout,
            since: start,
            limit: left.map(|left| start + left.saturating_sub(ROOM_FOR_TAGS)),
        }
    }

    /// Counts the wait from `now`, when a publication ended with success.
    pub fn published(&mut self, now: Duration) {
        self.since = now;
    }

    /// The moment the waits end, on the run's clock.
    pub fn at(&self) -> Duration {
        let at = self.since + self.timeout;
        self.limit.map_or(at, |limit| at.min(limit))
    }

    /// Whether the job's timeout ends the waits, not
    /// `publish.registry-timeout`.
    pub fn for_job(&self) -> bool {
        self.limit
            .is_some_and(|limit| limit < self.since + self.timeout)
    }

    /// Whether the job's timeout leaves no time for another publication
    /// and the wait for it.
    pub fn closed(&self, now: Duration) -> bool {
        self.limit.is_some_and(|limit| now >= limit)
    }
}

/// How long the job may still run: GitLab names its start and its timeout
/// in `CI_JOB_STARTED_AT` and `CI_JOB_TIMEOUT`. `None` outside a job, and
/// the warning to print where the two do not tell.
fn job_time_left() -> Result<Option<Duration>, String> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |now| now.as_secs());
    time_left(
        std::env::var("CI_JOB_STARTED_AT").ok().as_deref(),
        std::env::var("CI_JOB_TIMEOUT").ok().as_deref(),
        now,
    )
}

/// [`job_time_left`] of a job with the two variables' values, `now` seconds
/// after 1970.
fn time_left(
    started: Option<&str>,
    timeout: Option<&str>,
    now: u64,
) -> Result<Option<Duration>, String> {
    let unreadable = |problem: String| {
        format!(
            "{problem}, so the job's timeout does not limit this run: it may begin a publication \
             or wait for the registries until the job ends, which leaves no time for the tags"
        )
    };
    let (started, timeout) = match (started, timeout) {
        (None, None) => return Ok(None),
        (Some(started), Some(timeout)) => (started, timeout),
        (Some(_), None) => {
            return Err(unreadable(
                "`CI_JOB_STARTED_AT` is set without `CI_JOB_TIMEOUT`".to_string(),
            ));
        }
        (None, Some(_)) => {
            return Err(unreadable(
                "`CI_JOB_TIMEOUT` is set without `CI_JOB_STARTED_AT`".to_string(),
            ));
        }
    };
    let end = unix_time(started)
        .ok_or_else(|| {
            unreadable(format!(
                "`CI_JOB_STARTED_AT` is `{started}`, which is not a time as GitLab writes it"
            ))
        })?
        .checked_add(timeout.parse().map_err(|_| {
            unreadable(format!(
                "`CI_JOB_TIMEOUT` is `{timeout}`, which is not a number of seconds"
            ))
        })?)
        .ok_or_else(|| {
            unreadable(format!(
                "`CI_JOB_TIMEOUT` is `{timeout}`, which is no timeout of a job"
            ))
        })?;
    Ok(Some(Duration::from_secs(end.saturating_sub(now))))
}

/// The seconds since 1970 of a time written as GitLab writes it, in UTC,
/// `2026-01-31T16:47:55Z`, or with the offset of the instance's time zone,
/// `2026-01-31T17:47:55+01:00`.
fn unix_time(text: &str) -> Option<u64> {
    let (date, time) = text.split_once('T')?;
    // The seconds the written time is ahead of UTC.
    let (time, ahead) = match time.strip_suffix('Z') {
        Some(time) => (time, 0),
        None => {
            let (time, offset) = time.split_at(time.rfind(['+', '-'])?);
            let (hours, minutes) = offset[1..].split_once(':')?;
            let two_digits = |text: &str| -> Option<i64> {
                (text.len() == 2 && text.bytes().all(|byte| byte.is_ascii_digit()))
                    .then(|| text.parse().ok())?
            };
            let (hours, minutes) = (two_digits(hours)?, two_digits(minutes)?);
            if hours > 23 || minutes > 59 {
                return None;
            }
            let ahead = hours * 3600 + minutes * 60;
            (
                time,
                if offset.starts_with('-') {
                    -ahead
                } else {
                    ahead
                },
            )
        }
    };
    let numbers = |text: &str, separator: char| -> Option<[u64; 3]> {
        let parts: Vec<u64> = text
            .split(separator)
            .map(|part| part.parse().ok())
            .collect::<Option<_>>()?;
        parts.try_into().ok()
    };
    let [year, month, day] = numbers(date, '-')?;
    let [hour, minute, second] = numbers(time, ':')?;
    if year < 1970 || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    if hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    // The days before the date, counting years from March, so that the leap
    // day ends a year.
    let year = if month <= 2 { year - 1 } else { year };
    let months = (month + 9) % 12;
    let days = year * 365 + year / 4 - year / 100 + year / 400 + (months * 153 + 2) / 5 + day - 1;
    // As many days lie before 1970-01-01.
    let days = days.checked_sub(719_468)?;
    (days * 86_400 + hour * 3600 + minute * 60 + second).checked_add_signed(-ahead)
}

/// Asks `listed` until it says yes, every [`POLL_INTERVAL`], until
/// `deadline` on the clock, and once where that has passed; whether it said
/// yes, and its last problem.
pub fn wait_listed(
    clock: &dyn Clock,
    deadline: Duration,
    mut listed: impl FnMut() -> Result<bool, String>,
) -> (bool, Option<String>) {
    loop {
        let problem = match listed() {
            Ok(true) => return (true, None),
            Ok(false) => None,
            Err(err) => Some(err),
        };
        let now = clock.now();
        if now >= deadline {
            return (false, problem);
        }
        clock.sleep(POLL_INTERVAL.min(deadline - now));
    }
}

/// The record of a run, as `--json` prints it.
#[derive(Debug, Default, Serialize)]
pub struct Record {
    /// The commit of the pipeline.
    pub commit: String,
    pub dry_run: bool,
    pub units: Vec<UnitRecord>,
    pub assets: Vec<AssetRecord>,
    pub tags: Vec<TagRecord>,
    pub warnings: Vec<String>,
    pub errors: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct UnitRecord {
    pub unit: String,
    pub adapter: AdapterKind,
    pub version: String,
    pub release_commit: String,
    /// The registry asked or published to; `None` when a tag and its
    /// release proved the publication.
    pub registry: Option<String>,
    /// The tag of the unit, or of its fixed group.
    pub tag: String,
    pub state: UnitState,
    /// The npm distribution tag it was published under.
    pub dist_tag: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum UnitState {
    /// This run published it.
    Published,
    /// It was published before: the registry lists it, or its tag and
    /// release exist, for a unit without a registry with its files.
    Present,
    /// The registry lacks it; a dry run would publish it.
    WouldPublish,
    /// The registry lacks it, or, for a unit without a registry, its tag,
    /// its release or a file of it is missing, and only its release
    /// commit's pipeline publishes it.
    Missing,
    /// Publishing it failed.
    Failed,
    /// Not published: a unit it depends on was not, or the job's timeout
    /// left no time for it.
    Blocked,
    /// Its registry could not say whether it holds it.
    Unknown,
    /// It has no registry, so nothing publishes it: its release is its
    /// tag, its GitLab release and its release assets, which this run
    /// creates or completes.
    NoRegistry,
}

#[derive(Debug, Serialize)]
pub struct AssetRecord {
    pub unit: String,
    pub package: String,
    pub version: String,
    pub file: String,
    /// `None` for a signature that a dry run did not make.
    pub sha256: Option<String>,
    pub url: String,
    pub state: AssetState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum AssetState {
    Uploaded,
    Present,
    WouldUpload,
}

#[derive(Debug, Serialize)]
pub struct TagRecord {
    pub tag: String,
    pub commit: String,
    pub units: Vec<String>,
    pub state: TagState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum TagState {
    /// This run created the tag and its release.
    Created,
    /// The tag existed; this run created its release.
    ReleaseCreated,
    /// The tag existed, and its release lacked files of a unit without a
    /// registry; this run uploaded or linked them.
    ReleaseCompleted,
    /// The tag and its release existed.
    Present,
    /// A dry run would create the tag and its release.
    WouldCreate,
    /// A dry run would create the release of the existing tag.
    WouldCreateRelease,
    /// A dry run would add the files the existing release lacks.
    WouldCompleteRelease,
    /// Not every unit of the tag is in its registry, so it is not created
    /// yet.
    Incomplete,
}

/// A unit whose manifest entry is a released version.
struct Released {
    name: String,
    path: String,
    adapter: AdapterKind,
    version: String,
    release_commit: String,
    owner: usize,
    /// Whether no registry takes the unit, so that its tag, its release
    /// and its files are all there is of its release.
    no_registry: bool,
}

/// What a tag and its release stand for: one unit, or the members of a
/// fixed group.
struct Owner {
    /// The tag that the manifest records for the release of each member.
    tag: String,
    /// The members, in the order of publication.
    members: Vec<usize>,
    release_commit: String,
    /// The commit the tag points at, when it exists.
    tagged: Option<String>,
    /// The release of the tag, when it exists.
    release: Option<Release>,
}

/// What the configuration says of a unit's release assets.
struct Declared {
    patterns: Vec<String>,
    /// The name of the unit's generic package.
    package: String,
}

/// A file of a release, which the release links.
struct ReleaseFile {
    name: String,
    /// `None` for a signature that is not made yet.
    sha256: Option<String>,
    /// Whether the generic package registry holds it already.
    present: bool,
    source: Source,
}

/// Where the content of a release's file comes from.
enum Source {
    /// The file of this checkout at the path, relative to the repository
    /// root.
    Built(String),
    /// An earlier run uploaded it, and this one did not build it.
    Held,
    /// `publish` writes it itself; empty for a signature that is not made
    /// yet or that the package registry holds.
    Written(Vec<u8>),
}

/// The files that `publish` writes over all files of a release: their
/// checksums and, where the run signs, its signature. A release has one tag
/// and one page of files, so a fixed group has them once.
struct Written {
    /// The member whose generic package holds them.
    home: usize,
    files: Vec<ReleaseFile>,
}

/// A unit whose release commit is HEAD.
#[derive(Debug, Serialize)]
pub struct ReleasedHere {
    pub name: String,
    pub version: String,
    pub adapter: AdapterKind,
    /// The tag of the unit's release, or of its fixed group's.
    pub tag: String,
}

/// HEAD and the units whose release commit it is, in the order of
/// publication: the units that `publish` releases in this run, none in a
/// pipeline that does not release HEAD. Versions seeded by `init` have no
/// release commit.
pub fn released_here(repo: &Repository) -> Result<(String, Vec<ReleasedHere>)> {
    let head = repo
        .git
        .commit("HEAD")?
        .context("the repository has no commit at HEAD")?;
    if let Some(reason) = super::why_not_releasing(&repo.config.default_branch, &head) {
        eprintln!("Nothing is released here: {reason}.");
        return Ok((head, Vec::new()));
    }
    let run = Run::new(repo, true)?;
    let units = run
        .released
        .iter()
        .filter(|unit| unit.release_commit == run.head)
        .map(|unit| ReleasedHere {
            name: unit.name.clone(),
            version: unit.version.clone(),
            adapter: unit.adapter,
            tag: run.owners[unit.owner].tag.clone(),
        })
        .collect();
    Ok((run.head.clone(), units))
}

/// How bad a failure is: a broken rule exits with 1, a failure to reach a
/// verdict or to carry it out with 2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Severity {
    Violation,
    Trouble,
}

struct Run<'r> {
    repo: &'r Repository,
    dry_run: bool,
    /// The cosign that signs the checksums of the releases, where the run
    /// was asked to sign.
    sign_with: Option<std::path::PathBuf>,
    head: String,
    /// Why this run does not release HEAD, where it does not: it then
    /// judges the releases of HEAD as those of any earlier commit.
    not_releasing: Option<String>,
    timeout: Duration,
    released: Vec<Released>,
    owners: Vec<Owner>,
    /// The units whose release commit the history does not tell, each with
    /// its tag, which does: the commit held as their release commit is the
    /// one before which it lies, until [`Run::find_older`] asks for the
    /// tags. None of them is released by HEAD.
    older: Vec<(String, Released)>,
    /// The units each unit depends on for publication.
    dependencies: BTreeMap<String, BTreeSet<String>>,
    /// The units of earlier releases whose registries lack their released
    /// version, or could not say, each with which of the two.
    unavailable: BTreeMap<String, Earlier>,
    /// The released version of every unit, as the manifest holds it.
    versions: Vec<VersionWrite>,
    /// The directory the adapters share across the run's publications.
    work: Option<tempfile::TempDir>,
    record: Record,
    severity: Option<Severity>,
    /// What the release of a unit without a registry lacks, where its tag
    /// and release exist, by the unit's index.
    incomplete: BTreeMap<usize, Vec<String>>,
}

impl<'r> Run<'r> {
    fn new(repo: &'r Repository, dry_run: bool) -> Result<Run<'r>> {
        let git = &repo.git;
        let head = git
            .commit("HEAD")?
            .context("the repository has no commit at HEAD")?;
        let manifest = Manifest::load(git.root())?;
        let inspected = repo.inspect()?;
        let order = plan::plannable(&repo.units, &inspected.declared, &inspected.edges)?;
        let mut dependencies: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for edge in &inspected.edges {
            if let Some(dependent) = &edge.dependent_unit
                && edge.orders_publication()
                && *dependent != edge.dependency
            {
                dependencies
                    .entry(dependent.clone())
                    .or_default()
                    .insert(edge.dependency.clone());
            }
        }
        let names: Vec<String> = order
            .iter()
            .filter(|unit| manifest.get(unit).is_some_and(|entry| entry.tag.is_some()))
            .cloned()
            .collect();
        let mut run = Run {
            repo,
            dry_run,
            sign_with: None,
            head: head.clone(),
            not_releasing: super::why_not_releasing(&repo.config.default_branch, &head),
            timeout: Duration::from_secs(repo.config.publish.registry_timeout),
            released: Vec::new(),
            owners: Vec::new(),
            older: Vec::new(),
            dependencies,
            unavailable: BTreeMap::new(),
            versions: manifest
                .units
                .iter()
                .map(|(unit, entry)| VersionWrite {
                    unit: unit.clone(),
                    version: entry.version.to_string(),
                })
                .collect(),
            work: None,
            record: Record {
                commit: head,
                dry_run,
                ..Record::default()
            },
            severity: None,
            incomplete: BTreeMap::new(),
        };
        if names.is_empty() {
            return Ok(run);
        }
        let disagreeing = disagreements(&manifest, &inspected.declared);
        if let Some(disagreement) = disagreeing
            .iter()
            .find(|disagreement| names.contains(&disagreement.unit))
        {
            anyhow::bail!(
                "unit `{}`: {MANIFEST_FILE} has {}, but {} has {}; publish releases only what \
                 `cutwater version` wrote",
                disagreement.unit,
                disagreement.manifest,
                disagreement.location,
                disagreement.declared
            );
        }
        let releases = release_commit::find(git, &repo.config.default_branch, &names)?;
        for name in &names {
            let unit = repo
                .units
                .get(name)
                .with_context(|| format!("the released unit {name} is not configured"))?;
            let entry = manifest
                .get(name)
                .with_context(|| format!("the version manifest has no entry for {name}"))?;
            let tag = entry
                .tag
                .clone()
                .with_context(|| format!("the version manifest has no tag for {name}"))?;
            let (older, commit) = match releases.older.get(name) {
                Some(before) => (true, before),
                None => (false, &releases.commits[name]),
            };
            let released = Released {
                name: name.clone(),
                path: unit.path.clone(),
                adapter: unit.adapter,
                version: entry.version.to_string(),
                release_commit: commit.clone(),
                owner: 0,
                no_registry: inspected.no_registry.contains(name),
            };
            if older {
                run.older.push((tag, released));
            } else {
                run.add(tag, released)?;
            }
        }
        Ok(run)
    }

    /// Adds a unit, with its release commit, to what its tag stands for.
    fn add(&mut self, tag: String, mut unit: Released) -> Result<()> {
        let owner = match self.owners.iter().position(|owner| owner.tag == tag) {
            Some(owner) => owner,
            None => {
                self.owners.push(Owner {
                    tag,
                    members: Vec::new(),
                    release_commit: unit.release_commit.clone(),
                    tagged: None,
                    release: None,
                });
                self.owners.len() - 1
            }
        };
        // The members of a group are released by one commit. Theirs differ
        // where a later merge request edited the entry of one and restored
        // it, in two commits, which `check` does not see.
        let newest = &mut self.owners[owner].release_commit;
        if *newest != unit.release_commit
            && self.repo.git.is_ancestor(newest, &unit.release_commit)?
        {
            *newest = unit.release_commit.clone();
        }
        self.owners[owner].members.push(self.released.len());
        unit.owner = owner;
        self.released.push(unit);
        Ok(())
    }

    /// Adds the units that were released before the manifest's history can
    /// be read, each by the commit its tag points at. Without the tag
    /// nothing tells the release, and a tag on a commit that cannot be the
    /// release's, as [`release_commit::judge`] finds, fails.
    fn find_older(&mut self, forge: &dyn Forge) -> Result<()> {
        let mut tags: BTreeMap<String, Vec<Released>> = BTreeMap::new();
        for (tag, unit) in std::mem::take(&mut self.older) {
            tags.entry(tag).or_default().push(unit);
        }
        for (tag, units) in tags {
            let before = units[0].release_commit.clone();
            let members: Vec<String> = units.iter().map(|unit| unit.name.clone()).collect();
            let names = quoted(&members);
            let lies = format!(
                "the release of {names} lies before the commit {before}, where this version of \
                 cutwater cannot read {MANIFEST_FILE}, so its tag `{tag}` alone tells its commit"
            );
            let Some(tagged) = forge.tag(&tag)? else {
                self.fail(
                    Severity::Violation,
                    format!(
                        "{lies}, but the tag does not exist; retry the `publish` job in the \
                         push pipeline of the release commit, which creates it, or, where that \
                         pipeline cannot, {}",
                        next_releases(&quoted(&members[..1]))
                    ),
                );
                continue;
            };
            let branch = &self.repo.config.default_branch;
            let told =
                release_commit::judge(&self.repo.git, branch, &before, &tag, &tagged, &members)?;
            let problem = match told {
                Told::Release => None,
                Told::Later => Some("comes later".to_string()),
                Told::Other => Some(format!(
                    "is not the commit that brought this release to `{branch}`"
                )),
            };
            if let Some(problem) = problem {
                self.fail(
                    Severity::Violation,
                    format!(
                        "{lies}, but the tag points at {tagged}, which {problem}; tags are \
                         never moved, so delete or rename it on GitLab if it is wrong"
                    ),
                );
                continue;
            }
            for unit in units {
                self.add(
                    tag.clone(),
                    Released {
                        release_commit: tagged.clone(),
                        ..unit
                    },
                )?;
            }
        }
        Ok(())
    }

    /// Whether this run releases what `commit` releases.
    fn releases(&self, commit: &str) -> bool {
        self.not_releasing.is_none() && commit == self.head
    }

    fn fail(&mut self, severity: Severity, message: String) {
        self.record.errors.push(message);
        self.severity = self.severity.max(Some(severity));
    }

    fn warn(&mut self, message: String) {
        self.record.warnings.push(message);
    }

    /// Ends the publications of the adapters that `ended` names, which
    /// revokes a registry token an adapter holds; a second time ends nothing.
    fn finish_publishing(&mut self, ended: impl Fn(AdapterKind) -> bool) {
        for kind in AdapterKind::ALL {
            if ended(kind) {
                for warning in kind.adapter().finish_publishing() {
                    self.warn(warning);
                }
            }
        }
    }

    fn unit_ref(&self, unit: &Released) -> UnitRef {
        UnitRef {
            name: unit.name.clone(),
            path: unit.path.clone(),
        }
    }

    fn unit_refs(&self, kind: AdapterKind) -> Vec<UnitRef> {
        self.repo.unit_refs(kind)
    }

    fn publish(&mut self, forge: &dyn Forge, clock: &dyn Clock, output: &Output) -> Result<()> {
        output.say(&match &self.not_releasing {
            None => format!("Publishing from {}.", self.head),
            Some(reason) => format!(
                "Checking the releases as of {}, and publishing nothing: {reason}.",
                self.head
            ),
        })?;
        self.find_older(forge)?;
        for owner in &mut self.owners {
            owner.tagged = forge.tag(&owner.tag)?;
            owner.release = match owner.tagged {
                Some(_) => forge.release(&owner.tag)?,
                None => None,
            };
        }
        let mut own = Vec::new();
        let mut earlier = Vec::new();
        let mut own_misplaced = false;
        for index in 0..self.owners.len() {
            let owner = &self.owners[index];
            let is_own = self.releases(&owner.release_commit);
            if is_own {
                own.push(index);
            } else {
                earlier.push(index);
            }
            let Some(tagged) = owner.tagged.as_ref() else {
                continue;
            };
            if *tagged == owner.release_commit {
                continue;
            }
            own_misplaced |= is_own;
            let message = format!(
                "the tag `{}` points at {tagged}, but the release commit of {} is {}; tags are \
                 never moved, so delete or rename the tag `{}` on GitLab if it is wrong",
                owner.tag,
                quoted(self.member_names(index)),
                owner.release_commit,
                owner.tag
            );
            self.fail(Severity::Violation, message);
        }
        self.check_earlier(forge, &earlier)?;
        if own_misplaced {
            output.say("Nothing was published, uploaded or tagged.")?;
        } else if self.not_releasing.is_none() {
            self.release(forge, clock, output, &own)?;
        }
        Ok(())
    }

    /// Checks the releases that this run does not make, those of earlier
    /// commits and, in a pipeline that does not release HEAD, HEAD's: their
    /// registries must hold them once their release commits' push pipelines
    /// finished.
    fn check_earlier(&mut self, forge: &dyn Forge, earlier: &[usize]) -> Result<()> {
        let mut asked = Vec::new();
        for &owner in earlier {
            let proven = self.proven(forge, owner)?;
            let members = self.owners[owner].members.clone();
            // Files that a release lacks are those of single members: the
            // tag and the release stand, and prove the others.
            let stands = members
                .iter()
                .any(|member| self.incomplete.contains_key(member));
            for member in members {
                if proven || (stands && !self.incomplete.contains_key(&member)) {
                    self.push_unit(member, None, UnitState::Present, None);
                } else {
                    asked.push(member);
                }
            }
        }
        let answers = self.ask_registries(&asked)?;
        let mut pipelines = BTreeMap::new();
        // The tags that no pipeline creates, as each waits for the member
        // named, whose release commit has no push pipeline.
        let mut unmade = BTreeMap::new();
        for (&member, answer) in asked.iter().zip(&answers) {
            let unit = &self.released[member];
            let commit = &unit.release_commit;
            if !pipelines.contains_key(commit) {
                let found = forge.push_pipeline(commit, &self.repo.config.default_branch)?;
                pipelines.insert(commit.clone(), found);
            }
            if pipelines[commit].is_none()
                && matches!(answer, Answer::Unlisted(_) | Answer::NoRegistry)
            {
                unmade.insert(unit.owner, unit.name.clone());
            }
        }
        for (member, answer) in asked.iter().copied().zip(answers) {
            let unit = &self.released[member];
            let commit = unit.release_commit.clone();
            let pipeline = pipelines[&commit].as_ref();
            let tag = self.owners[unit.owner].tag.clone();
            let retry = match (pipeline, unmade.get(&unit.owner)) {
                (None, _) => format!(
                    "GitLab has no push pipeline with a job of that commit; {}",
                    next_releases(&format!("`{}`", unit.name))
                ),
                (Some(_), Some(member)) => format!(
                    "no pipeline can complete the release `{tag}`; {}",
                    next_releases(&format!("`{member}`"))
                ),
                (Some(pipeline), None) => format!(
                    "retry the `publish` job of pipeline #{} of that commit: {}",
                    pipeline.id, pipeline.url
                ),
            };
            let label = format!("`{}` {}", unit.name, unit.version);
            // What lacks the release: a registry, or, for a unit that has
            // none, GitLab itself.
            let (registry, missing, not_yet) = match answer {
                Answer::NoRegistry => match self.incomplete.get(&member) {
                    Some(lacks) => {
                        let release = format!(
                            "{label} has no registry, and its release `{tag}` is incomplete: {}",
                            lacks.join("; ")
                        );
                        (None, release.clone(), release)
                    }
                    None => {
                        let release = format!(
                            "{label} has no registry, and the tag `{tag}` with a release that \
                             links its files"
                        );
                        (
                            None,
                            format!("{release} is missing"),
                            format!("{release} is not there yet"),
                        )
                    }
                },
                Answer::Listed(registry) => {
                    self.warn(format!(
                        "{label} is published, but its release commit {commit} has no tag `{tag}` \
                         with a release yet; {retry}"
                    ));
                    self.push_unit(member, Some(registry), UnitState::Present, None);
                    continue;
                }
                Answer::Unlisted(registry) => {
                    let missing = format!("{label} is missing from {registry}");
                    let not_yet = format!("{label} is not yet in {registry}");
                    (Some(registry), missing, not_yet)
                }
                Answer::Unknown(registry, problem) | Answer::Unbuilt(registry, problem) => {
                    self.fail(
                        Severity::Trouble,
                        format!("cannot tell whether {registry} holds {label}: {problem}"),
                    );
                    let name = self.released[member].name.clone();
                    self.unavailable
                        .insert(name, Earlier::Unanswered(registry.clone()));
                    self.push_unit(member, Some(registry), UnitState::Unknown, None);
                    continue;
                }
            };
            match pipeline {
                None => self.fail(
                    Severity::Violation,
                    format!(
                        "{missing}, and only the push pipeline of its release commit {commit} \
                         publishes it; {retry}"
                    ),
                ),
                Some(pipeline) if pipeline.finished() => self.fail(
                    Severity::Violation,
                    format!(
                        "{missing}, although the push pipeline of its release commit {commit} \
                         finished; {retry}"
                    ),
                ),
                Some(_) => self.warn(format!(
                    "{not_yet}; the push pipeline of its release commit {commit} still runs and \
                     publishes it. If it fails, {retry}"
                )),
            }
            // A unit of a later release waits for a registry to hold this
            // one; nothing can depend on a unit that has none.
            if registry.is_some() {
                let name = self.released[member].name.clone();
                self.unavailable.insert(name, Earlier::Missing);
            }
            self.push_unit(member, registry, UnitState::Missing, None);
        }
        Ok(())
    }

    /// What the configuration that the owner was released with says of the
    /// release assets of `unit`: a finished release is what the pipeline of
    /// its release commit made of them, whatever a later commit adds to the
    /// patterns or calls the package. A configuration that did not list the
    /// unit declared none. The error says why it cannot be read.
    fn declared(&self, owner: &Owner, unit: &Released) -> Result<Result<Declared, String>> {
        if owner.release_commit == self.head {
            let unit =
                self.repo.units.get(&unit.name).with_context(|| {
                    format!("the released unit {} is not configured", unit.name)
                })?;
            return Ok(Ok(Declared {
                patterns: unit.assets.clone(),
                package: unit.registry_name.clone(),
            }));
        }
        if self.repo.git.commit(&owner.release_commit)?.is_none() {
            return Ok(Err("this clone does not hold the commit".to_string()));
        }
        let Some(text) = self.repo.git.file_at(&owner.release_commit, CONFIG_FILE)? else {
            return Ok(Err(format!("{CONFIG_FILE} is missing there")));
        };
        Ok(Config::parse(&text)
            .map(|config| {
                let listed = config.listed(&unit.name);
                Declared {
                    patterns: listed
                        .map(|listed| listed.asset_patterns())
                        .unwrap_or_default(),
                    package: listed
                        .and_then(|listed| listed.registry_name.clone())
                        .unwrap_or_else(|| units::registry_name(&unit.name)),
                }
            })
            .map_err(|problem| format!("{problem:#}")))
    }

    /// Whether the owner's tag, on its release commit, and the tag's
    /// release prove its publication. For a member that has no registry
    /// they are all there is, so the release must also link every file of
    /// its asset patterns that its generic package holds, which must hold
    /// one for each pattern, and the checksums and the signature the package
    /// holds; what a release lacks of that is kept for the report. A
    /// release that this run makes must have the checksums, and the
    /// signature where the run signs. Whether another one was to be
    /// signed only its own pipeline knew, and that pipeline creates no
    /// release before it uploaded every file.
    ///
    /// Where the configuration of the release commit cannot be read, as by
    /// a version of the tool that dropped a setting it has, its files are
    /// not judged, and a warning says so: no later commit can mend it, so
    /// to fail would fail every pipeline until the unit's next release, and
    /// today's configuration would judge the release by what it never
    /// promised.
    fn proven(&mut self, forge: &dyn Forge, owner: usize) -> Result<bool> {
        let held = &self.owners[owner];
        let Some(release) = &held.release else {
            return Ok(false);
        };
        if held.tagged.as_deref() != Some(held.release_commit.as_str()) {
            return Ok(false);
        }
        let mut incomplete = Vec::new();
        let mut unjudged = Vec::new();
        // The checksums and signatures that the members' packages hold.
        let mut written: Vec<(usize, String, String, String)> = Vec::new();
        let mut has_files = false;
        for &member in &held.members {
            let unit = &self.released[member];
            if !unit.no_registry {
                continue;
            }
            let judged = match self.declared(held, unit)? {
                Ok(declared) if declared.patterns.is_empty() => continue,
                Ok(Declared { patterns, package }) => {
                    has_files = true;
                    let mut files: Vec<(String, String)> = Vec::new();
                    for file in forge.package_files(&package, &unit.version)? {
                        let url = forge.package_file_url(&package, &unit.version, &file.name);
                        if assets::is_written(&file.name) {
                            written.push((member, package.clone(), file.name, url));
                        } else {
                            files.push((file.name, url));
                        }
                    }
                    assets::lacking(&patterns, &unit.version, release, &files)
                        .map(|lacking| (lacking, package))
                }
                Err(problem) => Err(problem),
            };
            let (lacking, package) = match judged {
                Ok(judged) => judged,
                Err(problem) => {
                    unjudged.push(format!(
                        "the files of `{}` {} are not compared with its release `{}`, because the \
                         configuration of its release commit {} cannot be read: {problem}",
                        unit.name, unit.version, held.tag, held.release_commit
                    ));
                    continue;
                }
            };
            if !lacking.unlinked.is_empty() {
                incomplete.push((
                    member,
                    format!(
                        "it does not link {}, which the generic package `{package}` {} holds",
                        quoted(&lacking.unlinked),
                        unit.version
                    ),
                ));
            }
            if !lacking.unmatched.is_empty() {
                incomplete.push((
                    member,
                    format!(
                        "the generic package `{package}` {} holds no file for {}",
                        unit.version,
                        quoted(&lacking.unmatched)
                    ),
                ));
            }
        }
        // The package that this run writes the two files to. That of a
        // release it does not make followed the configuration of its commit,
        // so there each package counts.
        let home = if has_files && self.releases(&held.release_commit) {
            self.home(owner)
        } else {
            None
        };
        if let Some(home) = home
            && !self.released[home].no_registry
        {
            let (package, version) = (
                &self.unit(home)?.registry_name,
                &self.released[home].version,
            );
            for file in forge.package_files(package, version)? {
                if assets::is_written(&file.name) {
                    let url = forge.package_file_url(package, version, &file.name);
                    written.push((home, package.clone(), file.name, url));
                }
            }
        }
        for name in [CHECKSUMS, SIGNATURE] {
            let copies: Vec<_> = written
                .iter()
                .filter(|(member, _, file, _)| {
                    file == name && home.is_none_or(|home| home == *member)
                })
                .collect();
            let linked = copies.iter().any(|(_, _, _, url)| {
                release
                    .links
                    .iter()
                    .any(|link| link.name == name && link.url == *url)
            });
            if linked {
                continue;
            }
            if let Some((member, package, _, _)) = copies.first() {
                incomplete.push((
                    *member,
                    format!(
                        "it does not link `{name}`, which the generic package `{package}` {} holds",
                        self.released[*member].version
                    ),
                ));
            } else if let Some(home) = home
                && (name == CHECKSUMS || self.sign_with.is_some())
            {
                incomplete.push((home, format!("{} holds no `{name}`", self.package(home)?)));
            }
        }
        for warning in unjudged {
            self.warn(warning);
        }
        let proven = incomplete.is_empty();
        for (member, lack) in incomplete {
            self.incomplete.entry(member).or_default().push(lack);
        }
        Ok(proven)
    }

    /// The files that this checkout has for the asset patterns of the
    /// owner's members without a registry and that a release which is
    /// [proven](Self::proven) does not have, or has with other content. A
    /// checkout without the files, as in a pipeline that builds none, shows
    /// nothing more than the release does.
    fn rebuilt(&self, forge: &dyn Forge, owner: usize) -> Result<Vec<String>> {
        let mut differing = Vec::new();
        for &member in &self.owners[owner].members {
            let released = &self.released[member];
            if !released.no_registry {
                continue;
            }
            let Some(unit) = self.repo.units.get(&released.name) else {
                continue;
            };
            let Ok(found) = assets::resolve(self.repo.git.root(), unit, &released.version) else {
                continue;
            };
            if found.is_empty() {
                continue;
            }
            let held = forge.package_files(&unit.registry_name, &released.version)?;
            for asset in found {
                if !held
                    .iter()
                    .any(|file| file.name == asset.name && file.sha256 == asset.sha256)
                {
                    differing.push(asset.path);
                }
            }
        }
        Ok(differing)
    }

    /// The configuration of a member.
    fn unit(&self, member: usize) -> Result<&'r units::Unit> {
        let name = &self.released[member].name;
        self.repo
            .units
            .get(name)
            .with_context(|| format!("the released unit {name} is not configured"))
    }

    /// The member whose generic package holds the checksums of the owner's
    /// release: the unit itself, or the first member with release assets in
    /// the order the fixed group lists them, which a dependency between
    /// them does not change. `None` for a release without files.
    fn home(&self, owner: usize) -> Option<usize> {
        self.owners[owner]
            .members
            .iter()
            .copied()
            .filter(|&member| self.unit(member).is_ok_and(|unit| !unit.assets.is_empty()))
            .min_by_key(|&member| {
                let name = &self.released[member].name;
                self.repo
                    .units
                    .group_of(name)
                    .and_then(|group| group.members.iter().position(|listed| listed == name))
            })
    }

    /// Publishes, uploads and tags the releases of this pipeline's commit.
    fn release(
        &mut self,
        forge: &dyn Forge,
        clock: &dyn Clock,
        output: &Output,
        own: &[usize],
    ) -> Result<()> {
        let mut open = Vec::new();
        for &owner in own {
            // A release that is complete stays as it is, also where the
            // files were built again to other bytes or one was added: its
            // checksums name its files, and a published file is never
            // replaced.
            if self.proven(forge, owner)? {
                let differing = self.rebuilt(forge, owner)?;
                if !differing.is_empty() {
                    self.warn(format!(
                        "the release `{}` is complete: its tag, its release and every file of \
                         it are published. The files built now differ from the published ones \
                         ({}); a published file is never replaced, so the release stays as it \
                         is",
                        self.owners[owner].tag,
                        differing.join(", ")
                    ));
                }
                for member in self.owners[owner].members.clone() {
                    self.push_unit(member, None, UnitState::Present, None);
                }
                self.record.tags.push(TagRecord {
                    tag: self.owners[owner].tag.clone(),
                    commit: self.head.clone(),
                    units: self.member_names(owner),
                    state: TagState::Present,
                });
            } else {
                open.push(owner);
            }
        }
        if open.is_empty() {
            output.say("Everything this commit releases is published and tagged.")?;
            return Ok(());
        }

        let members: Vec<usize> = self
            .released
            .iter()
            .enumerate()
            .filter(|(_, unit)| open.contains(&unit.owner))
            .map(|(index, _)| index)
            .collect();
        let earlier_errors = self.record.errors.len();
        self.check_tools(&members);
        self.check_access(forge, &open)?;
        let mut notes = BTreeMap::new();
        for &owner in &open {
            match self.notes(owner) {
                Ok(text) => {
                    notes.insert(owner, text);
                }
                Err(err) => self.fail(Severity::Violation, format!("{err:#}")),
            }
        }
        let mut uploads: BTreeMap<usize, Vec<ReleaseFile>> = BTreeMap::new();
        for &member in &members {
            match self.check_assets(forge, member) {
                Ok(assets) => {
                    uploads.insert(member, assets);
                }
                Err(err) => self.fail(Severity::Violation, format!("{err:#}")),
            }
        }
        let mut written: BTreeMap<usize, Written> = BTreeMap::new();
        for &owner in &open {
            // Checksums over a part of the files would say nothing.
            if !self.owners[owner]
                .members
                .iter()
                .all(|member| uploads.contains_key(member))
            {
                continue;
            }
            match self.check_written(forge, owner, &uploads) {
                Ok(Some(files)) => {
                    written.insert(owner, files);
                }
                Ok(None) => {}
                Err(err) => self.fail(Severity::Violation, format!("{err:#}")),
            }
        }
        if let Some(cosign) = self.sign_with.clone().filter(|_| !written.is_empty()) {
            let unsigned = written
                .values()
                .flat_map(|written| &written.files)
                .any(|file| file.sha256.is_none());
            if let Err(err) = Signer::program(&cosign) {
                self.fail(Severity::Trouble, format!("{err:#}"));
            }
            // A dry run signs nothing, so a machine without a token can
            // rehearse the release.
            if unsigned
                && !self.dry_run
                && let Err(err) = Signer::check_token()
            {
                self.fail(Severity::Trouble, format!("{err:#}"));
            }
        }
        // A release links each file under its name, which tools such as mise
        // take as the downloaded file's name, so a name serves one file.
        for &owner in &open {
            let mut named: BTreeMap<&str, &str> = BTreeMap::new();
            let mut clashes = Vec::new();
            for &member in &self.owners[owner].members {
                for asset in uploads.get(&member).into_iter().flatten() {
                    let unit = self.released[member].name.as_str();
                    if let Some(other) = named.insert(&asset.name, unit) {
                        clashes.push(format!(
                            "the release assets of `{other}` and `{unit}` are both named `{}`, \
                             but the release `{}` links each file under its name; rename one",
                            asset.name, self.owners[owner].tag
                        ));
                    }
                }
            }
            // A release that exists is completed with the files it lacks;
            // a link of a file's name that leads elsewhere is another file.
            if let Some(release) = &self.owners[owner].release {
                for &member in &self.owners[owner].members {
                    let released = &self.released[member];
                    let Some(unit) = self.repo.units.get(&released.name) else {
                        continue;
                    };
                    let own = written
                        .get(&owner)
                        .filter(|written| written.home == member)
                        .map(|written| &written.files);
                    for asset in uploads.get(&member).into_iter().chain(own).flatten() {
                        let url = forge.package_file_url(
                            &unit.registry_name,
                            &released.version,
                            &asset.name,
                        );
                        if let Some(held) = release
                            .links
                            .iter()
                            .find(|held| held.name == asset.name && held.url != url)
                        {
                            clashes.push(format!(
                                "the release `{}` links `{}` to {}, not to the file of the \
                                 generic package registry that `{}` {} publishes, {url}; a \
                                 published file is never replaced, so delete that link on \
                                 GitLab if it is wrong",
                                self.owners[owner].tag,
                                asset.name,
                                held.url,
                                released.name,
                                released.version
                            ));
                        }
                    }
                }
            }
            for clash in clashes {
                self.fail(Severity::Violation, clash);
            }
        }
        let answers = self.ask_registries(&members)?;
        let mut states: BTreeMap<usize, UnitFate> = BTreeMap::new();
        // Whether a registry did not answer, and whether a release build
        // failed before its registry was asked.
        let (mut unanswered, mut unbuilt) = (false, false);
        for (&member, answer) in members.iter().zip(answers) {
            unanswered |= matches!(answer, Answer::Unknown(..));
            unbuilt |= matches!(answer, Answer::Unbuilt(..));
            let own_commit = self.released[member].release_commit == self.head;
            let unit = &self.released[member];
            let state = match answer {
                Answer::NoRegistry => (UnitState::NoRegistry, None, None),
                Answer::Listed(registry) => (UnitState::Present, Some(registry), None),
                Answer::Unlisted(registry) if own_commit => {
                    (UnitState::WouldPublish, Some(registry), None)
                }
                // A member whose entry stayed as its release wrote it,
                // while HEAD restored that of another: this checkout may
                // hold later work than the release.
                Answer::Unlisted(registry) => {
                    let message = format!(
                        "`{}` {} is missing from {registry}, but only the push pipeline of its \
                         release commit {} publishes it",
                        unit.name, unit.version, unit.release_commit
                    );
                    self.fail(Severity::Violation, message);
                    (UnitState::Missing, Some(registry), None)
                }
                Answer::Unknown(registry, problem) | Answer::Unbuilt(registry, problem) => {
                    let message = format!(
                        "cannot tell whether {registry} holds `{}` {}: {problem}",
                        unit.name, unit.version
                    );
                    self.fail(Severity::Trouble, message);
                    (UnitState::Unknown, Some(registry), None)
                }
            };
            states.insert(member, state);
        }
        for (&member, (state, registry, _)) in &states {
            if *state == UnitState::Present {
                let unit = &self.released[member];
                output.say(&format!(
                    "`{}` {} is in {} already.",
                    unit.name,
                    unit.version,
                    registry.as_deref().unwrap_or_default()
                ))?;
            }
        }
        let packing = self.record.errors.len() == earlier_errors;
        self.check_publishing(&members, &states, packing)?;
        // The last step before anything is published, so that a signature
        // that cannot be made leaves nothing out.
        if self.record.errors.len() == earlier_errors
            && let Err(err) = self.sign(forge, output, &mut written)
        {
            self.fail(Severity::Trouble, format!("{err:#}"));
        }
        if self.record.errors.len() > earlier_errors {
            // A registry that does not answer may answer the next run, and
            // a release build fails again until it is mended; the other
            // failures say themselves what they need.
            output.say(match (unanswered, unbuilt) {
                (true, false) => {
                    "Nothing was published, uploaded or tagged; run the job again once the \
                     registries answer."
                }
                (false, true) => {
                    "Nothing was published, uploaded or tagged; a release build failed, and \
                     running the job again helps only once it succeeds."
                }
                (true, true) => {
                    "Nothing was published, uploaded or tagged; a release build failed, and \
                     running the job again helps only once it succeeds and the registries answer."
                }
                (false, false) => "Nothing was published, uploaded or tagged.",
            })?;
            for (member, (state, registry, dist_tag)) in states {
                self.push_unit(member, registry, state, dist_tag);
            }
            return Ok(());
        }

        // What the registries lack or were not seen to list in time:
        // earlier releases that are missing, and the units of this run that
        // fail or wait for them. A unit is published only after the units it
        // depends on.
        let mut unpublished: BTreeSet<String> = self.unavailable.keys().cloned().collect();
        // What this run published and no registry was seen to list yet.
        let mut unlisted: Vec<usize> = Vec::new();
        // The units whose wait before a dependent crate ran out, each with
        // what its registry then said.
        let mut overdue: BTreeMap<String, String> = BTreeMap::new();
        // The units whose publication failed, each with the failure and its
        // place among the run's errors: the registry has the last word.
        let mut failed: Vec<(usize, usize, String)> = Vec::new();
        // Why a unit is not in its registry when the run tags.
        let mut left: BTreeMap<usize, Left> = BTreeMap::new();
        // The errors that say of a unit that it is not published, each with
        // its place among the run's errors, the unit it holds back and the
        // unit itself: the last wait may find it listed.
        let mut said_unpublished: Vec<(usize, String, String)> = Vec::new();
        let missing: Vec<usize> = members
            .iter()
            .copied()
            .filter(|member| states[member].0 == UnitState::WouldPublish)
            .collect();
        let time_left = match job_time_left() {
            Ok(time_left) => time_left,
            Err(unreadable) => {
                self.warn(unreadable);
                None
            }
        };
        let mut deadline = Deadline::new(clock.now(), self.timeout, time_left);
        for (position, &member) in missing.iter().enumerate() {
            // An adapter that has published its last unit gives back what
            // it holds now, not after the waits that follow.
            let remaining: Vec<AdapterKind> = missing[position..]
                .iter()
                .map(|&member| self.released[member].adapter)
                .collect();
            self.finish_publishing(|kind| !remaining.contains(&kind));
            let registry = states[&member].1.clone();
            let name = self.released[member].name.clone();
            let needed: Vec<usize> = unlisted
                .iter()
                .copied()
                .filter(|&published| {
                    self.dependencies.get(&name).is_some_and(|dependencies| {
                        dependencies.contains(&self.released[published].name)
                    })
                })
                .collect();
            // A dependency that holds the unit back whatever the registries
            // come to list: it was not published, its publication failed, or
            // it is an earlier release that is unavailable.
            let held_back = self.dependencies.get(&name).and_then(|dependencies| {
                dependencies
                    .intersection(&unpublished)
                    .find(|&dependency| {
                        !needed
                            .iter()
                            .any(|&published| self.released[published].name == *dependency)
                    })
                    .cloned()
            });
            // Waiting for the other dependencies would not get such a unit
            // published.
            if held_back.is_none()
                && self.released[member]
                    .adapter
                    .adapter()
                    .needs_listed_dependencies()
            {
                let listing = self.await_listed(clock, output, &needed, &[], deadline)?;
                for published in listing.listed.keys() {
                    let dependency = &self.released[*published].name;
                    unlisted.retain(|unit| unit != published);
                    unpublished.remove(dependency);
                    overdue.remove(dependency);
                }
                // The last wait asks about these again: a later publication
                // that succeeds moves its end.
                for (&published, problem) in &listing.unlisted {
                    let (what, _) =
                        self.not_listed(published, &states, deadline, problem.as_deref());
                    let dependency = self.released[published].name.clone();
                    unpublished.insert(dependency.clone());
                    overdue.insert(dependency, what);
                }
            }
            let blocker = held_back.or_else(|| {
                self.dependencies
                    .get(&name)
                    .and_then(|dependencies| dependencies.intersection(&unpublished).next())
                    .cloned()
            });
            if let Some(blocker) = blocker {
                let reason = if let Some(earlier) = self.unavailable.get(&blocker) {
                    let dependency = self
                        .released
                        .iter()
                        .find(|unit| unit.name == blocker)
                        .with_context(|| {
                            format!("the unavailable unit {blocker} is not released")
                        })?;
                    let label = format!("`{blocker}` {}", dependency.version);
                    match earlier {
                        Earlier::Missing => {
                            let reason = format!(
                                "{label}, which it depends on, is missing from its registry; \
                                 retry this job once the push pipeline of its release commit {} \
                                 published it, or, where that pipeline cannot, {}",
                                dependency.release_commit,
                                next_releases(&format!("`{blocker}`"))
                            );
                            left.insert(
                                member,
                                Left::WaitsForEarlier {
                                    dependency: label,
                                    release_commit: dependency.release_commit.clone(),
                                },
                            );
                            reason
                        }
                        Earlier::Unanswered(registry) => {
                            let reason = format!(
                                "{registry} could not say whether it holds {label}, which it \
                                 depends on; run the job again"
                            );
                            left.insert(
                                member,
                                Left::EarlierUnanswered {
                                    dependency: label,
                                    registry: registry.clone(),
                                },
                            );
                            reason
                        }
                    }
                } else {
                    left.insert(member, Left::WaitsFor(blocker.clone()));
                    match overdue.get(&blocker) {
                        Some(not_listed) => {
                            format!("it depends on `{blocker}`, and {not_listed}")
                        }
                        None => {
                            said_unpublished.push((
                                self.record.errors.len(),
                                name.clone(),
                                blocker.clone(),
                            ));
                            format!("`{blocker}`, which it depends on, is not published")
                        }
                    }
                };
                self.fail(
                    Severity::Trouble,
                    format!("`{name}` is not published, because {reason}"),
                );
                unpublished.insert(name);
                states.insert(member, (UnitState::Blocked, registry, None));
                continue;
            }
            if self.dry_run {
                output.say(&format!(
                    "Would publish `{name}` {} to {}.",
                    self.released[member].version,
                    registry.as_deref().unwrap_or_default()
                ))?;
                continue;
            }
            if deadline.closed(clock.now()) {
                self.fail(
                    Severity::Trouble,
                    format!(
                        "`{name}` {} is not published, because the job's timeout is less than \
                         five minutes away, which are left to the tags; run the job again, or \
                         raise the job's timeout, the component's input `publish-timeout`",
                        self.released[member].version
                    ),
                );
                left.insert(member, Left::NoTime);
                unpublished.insert(name);
                states.insert(member, (UnitState::Blocked, registry, None));
                continue;
            }
            let (mut state, failure) = self.publish_unit(output, member)?;
            // The wait counts from a publication that succeeded: a failed
            // one gives the registries nothing new to list.
            let published = clock.now();
            match failure {
                None => {
                    deadline.published(published);
                    unlisted.push(member);
                }
                // A registry may hold a version although the command that
                // published it failed, so the registry is asked.
                Some(failure) => match self.ask_registries(&[member]).ok().and_then(first) {
                    Some(Answer::Listed(registry)) => {
                        deadline.published(published);
                        self.warn(listed_despite(&failure, &registry));
                        state = (UnitState::Published, Some(registry), state.2);
                    }
                    _ => {
                        failed.push((member, self.record.errors.len(), failure));
                        unpublished.insert(name);
                    }
                },
            }
            states.insert(member, state);
        }
        self.finish_publishing(|_| true);
        // One wait for everything published: the registries list the
        // versions while the others are published and awaited, and no
        // publication, with the short-lived credentials it may need, waits
        // for another's listing. It asks again about the units an earlier
        // wait gave up on, and, without waiting for them, about those whose
        // publication failed.
        let asked_too: Vec<usize> = failed.iter().map(|(member, _, _)| *member).collect();
        let listing = self.await_listed(clock, output, &unlisted, &asked_too, deadline)?;
        for (error, name, blocker) in said_unpublished {
            if listing
                .listed
                .keys()
                .any(|&listed| self.released[listed].name == blocker)
            {
                self.record.errors[error] = format!(
                    "`{name}` is not published, because `{blocker}`, which it depends on, was \
                     not listed in time for it to be published in this run"
                );
            }
        }
        // The failures go where they happened among the errors, before
        // those of the units that waited for the failed ones.
        let mut earlier = 0;
        for (member, position, failure) in failed {
            match listing.listed.get(&member) {
                Some(registry) => {
                    self.warn(listed_despite(&failure, registry));
                    let dist_tag = states.remove(&member).and_then(|state| state.2);
                    states.insert(
                        member,
                        (UnitState::Published, Some(registry.clone()), dist_tag),
                    );
                }
                None => {
                    self.record.errors.insert(position + earlier, failure);
                    self.severity = self.severity.max(Some(Severity::Trouble));
                    earlier += 1;
                    left.insert(member, Left::Failed);
                }
            }
        }
        for &member in &unlisted {
            let Some(problem) = listing.unlisted.get(&member) else {
                continue;
            };
            let (what, advice) = self.not_listed(member, &states, deadline, problem.as_deref());
            let registry = states[&member].1.clone().unwrap_or_default();
            left.insert(
                member,
                match problem {
                    Some(_) => Left::Unanswered(registry),
                    None => Left::Unlisted(registry),
                },
            );
            if let Some(state) = states.get_mut(&member) {
                state.0 = UnitState::Failed;
            }
            self.fail(Severity::Trouble, format!("{what}; {advice}"));
        }
        // A unit that held another back and is listed after all is released
        // by this run: the other missed it, and does not wait for it.
        for reason in left.values_mut() {
            if let Left::WaitsFor(blocker) = reason
                && states.iter().any(|(&member, state)| {
                    self.released[member].name == *blocker && state.0 == UnitState::Published
                })
            {
                *reason = Left::Missed(std::mem::take(blocker));
            }
        }
        for (&member, (state, registry, dist_tag)) in &states {
            self.push_unit(member, registry.clone(), *state, dist_tag.clone());
        }

        // A unit is released once its registry lists it, and a fixed group
        // once it lists every member: whether this run published them or
        // an earlier one, and whatever became of the units they depend on,
        // which decide the order of publication and nothing else.
        let mut lacking = Vec::new();
        let mut untagged = Vec::new();
        let mut waits_for_earlier = false;
        for &owner in &open {
            let missing: Vec<usize> = self.owners[owner]
                .members
                .iter()
                .copied()
                .filter(|member| {
                    !matches!(
                        states[member].0,
                        UnitState::Published
                            | UnitState::Present
                            | UnitState::WouldPublish
                            | UnitState::NoRegistry
                    )
                })
                .collect();
            if missing.is_empty() {
                if let Err(err) = self.tag(
                    forge,
                    output,
                    owner,
                    &notes[&owner],
                    &uploads,
                    written.get(&owner),
                ) {
                    self.fail(Severity::Trouble, format!("{err:#}"));
                }
                continue;
            }
            let tag = self.owners[owner].tag.clone();
            output.say(&format!(
                "`{tag}` is not created, because not every unit of it is in its registry."
            ))?;
            for member in missing {
                let unit = &self.released[member];
                let label = format!("`{}` {}", unit.name, unit.version);
                let reason = left.get(&member);
                waits_for_earlier |= matches!(reason, Some(Left::WaitsForEarlier { .. }));
                lacking.push(match reason {
                    Some(reason) => reason.describe(&label),
                    None => format!("{label} is not in its registry"),
                });
            }
            untagged.push(format!("`{tag}`"));
            self.record.tags.push(TagRecord {
                tag,
                commit: self.head.clone(),
                units: self.member_names(owner),
                state: TagState::Incomplete,
            });
        }
        if !lacking.is_empty() {
            let again = "run the job again, which publishes only what is still missing and creates \
                         these tags and releases";
            let advice = if waits_for_earlier {
                format!(
                    "once the pipelines of those release commits published the earlier releases, \
                     {again}; where one cannot publish its release, {}",
                    next_releases("the unit of that release")
                )
            } else {
                again.to_string()
            };
            self.fail(
                Severity::Trouble,
                format!(
                    "the release of this commit is incomplete, and {} got no tag and no release: \
                     {}; {advice}",
                    untagged.join(", "),
                    lacking.join("; ")
                ),
            );
        }
        Ok(())
    }

    /// Publishes one unit, without waiting for its registry to list it;
    /// its state, and the failure where the publication failed, which the
    /// caller reports once the registry was asked.
    fn publish_unit(
        &mut self,
        output: &Output,
        member: usize,
    ) -> Result<(UnitFate, Option<String>)> {
        let work = self.work_dir()?;
        let unit = &self.released[member];
        let label = format!("`{}` {}", unit.name, unit.version);
        let published = match unit.adapter.adapter().publish(&PublishRequest {
            root: self.repo.git.root().to_path_buf(),
            units: self.unit_refs(unit.adapter),
            package: VersionQuery {
                unit: self.unit_ref(unit),
                version: unit.version.clone(),
            },
            publishing: self.repo.publishing(unit.adapter),
            released: self.versions.clone(),
            work,
        }) {
            Ok(published) => published,
            Err(err) => {
                return Ok((
                    (UnitState::Failed, None, None),
                    Some(format!("cannot publish {label}: {err}")),
                ));
            }
        };
        let registry = published.registry;
        let mut failure = None;
        let state = match published.outcome {
            PublishOutcome::Published => {
                let under = published
                    .dist_tag
                    .as_ref()
                    .map(|tag| format!(" under the distribution tag `{tag}`"))
                    .unwrap_or_default();
                output.say(&format!("Published {label} to {registry}{under}."))?;
                UnitState::Published
            }
            PublishOutcome::AlreadyPresent { message } => {
                output.say(&format!(
                    "{registry} answers that it holds {label} already: {message}"
                ))?;
                UnitState::Present
            }
            PublishOutcome::Failed { message } => {
                failure = Some(format!("cannot publish {label} to {registry}: {message}"));
                UnitState::Failed
            }
        };
        Ok(((state, Some(registry), published.dist_tag), failure))
    }

    /// Asks the registries about `awaited` and `asked_too` together, until
    /// they list every one of `awaited`, which this run published, or until
    /// `deadline`; the units of `asked_too` are asked about as often, and
    /// waited for no longer.
    fn await_listed(
        &mut self,
        clock: &dyn Clock,
        output: &Output,
        awaited: &[usize],
        asked_too: &[usize],
        deadline: Deadline,
    ) -> Result<Listing> {
        let mut listing = Listing::default();
        if awaited.is_empty() && asked_too.is_empty() {
            return Ok(listing);
        }
        let label = |unit: &Released| format!("`{}` {}", unit.name, unit.version);
        let mut waiting = awaited.to_vec();
        let mut others = asked_too.to_vec();
        let mut problems: BTreeMap<usize, String> = BTreeMap::new();
        let mut said = Ok(());
        let mut asked = false;
        let time = deadline.at().saturating_sub(clock.now());
        let (_, unanswered) = wait_listed(clock, deadline.at(), || {
            // A failed question about the units that are not waited for
            // does not prolong the wait.
            for (members, awaited) in [(&mut others, false), (&mut waiting, true)] {
                let answers = match self.ask_registries(members) {
                    Ok(answers) => answers,
                    Err(err) if awaited => return Err(format!("{err:#}")),
                    Err(err) => {
                        for &member in members.iter() {
                            problems.insert(member, format!("{err:#}"));
                        }
                        continue;
                    }
                };
                let mut still = Vec::new();
                for (member, answer) in members.iter().copied().zip(answers) {
                    problems.remove(&member);
                    match answer {
                        Answer::Listed(registry) => {
                            listing.listed.insert(member, registry);
                            continue;
                        }
                        // Nothing lists a unit without a registry, and
                        // nothing published here is one.
                        Answer::NoRegistry => continue,
                        Answer::Unlisted(_) => {}
                        Answer::Unknown(_, problem) | Answer::Unbuilt(_, problem) => {
                            problems.insert(member, problem);
                        }
                    }
                    still.push(member);
                }
                *members = still;
            }
            if !asked && !waiting.is_empty() && !time.is_zero() {
                let names: Vec<String> = waiting
                    .iter()
                    .map(|&member| label(&self.released[member]))
                    .collect();
                said = output.say(&format!(
                    "Waiting for at most {} seconds until the registries list {}.",
                    time.as_secs().max(1),
                    names.join(", ")
                ));
            }
            asked = true;
            Ok(waiting.is_empty())
        });
        said?;
        for member in waiting {
            let problem = problems.remove(&member).or_else(|| unanswered.clone());
            listing.unlisted.insert(member, problem);
        }
        for member in others {
            listing.unlisted.insert(member, problems.remove(&member));
        }
        Ok(listing)
    }

    /// What is true of a published unit that its registry does not list
    /// when a wait ends at `deadline`, with the registry's last `problem`,
    /// and what to do about it.
    fn not_listed(
        &self,
        member: usize,
        states: &BTreeMap<usize, UnitFate>,
        deadline: Deadline,
        problem: Option<&str>,
    ) -> (String, &'static str) {
        let unit = &self.released[member];
        let label = format!("`{}` {}", unit.name, unit.version);
        let registry = states
            .get(&member)
            .and_then(|state| state.1.as_deref())
            .unwrap_or("its registry");
        let when = if deadline.for_job() {
            "five minutes before the job's timeout, where the wait ends to leave time for the tags"
                .to_string()
        } else {
            format!(
                "{} seconds after this run's last successful publication",
                deadline.timeout.as_secs()
            )
        };
        let what = match problem {
            Some(problem) => {
                format!("{registry} could not say whether it lists {label} {when}: {problem}")
            }
            None => format!("{registry} does not list {label} {when}"),
        };
        let advice = if deadline.for_job() {
            "run the job again once the registry lists it, or raise the job's timeout, the \
             component's input `publish-timeout`"
        } else {
            "run the job again once the registry lists it, or raise `publish.registry-timeout`"
        };
        (what, advice)
    }

    /// Uploads the owner's missing assets and creates its tag and release,
    /// or adds to its release the links it lacks.
    fn tag(
        &mut self,
        forge: &dyn Forge,
        output: &Output,
        owner: usize,
        notes: &str,
        uploads: &BTreeMap<usize, Vec<ReleaseFile>>,
        written: Option<&Written>,
    ) -> Result<()> {
        // The checksums go up after every file they name, and the signature
        // after them, so that a package that holds one holds what it
        // stands for.
        let files: Vec<(usize, &ReleaseFile)> = self.owners[owner]
            .members
            .iter()
            .flat_map(|&member| uploads[&member].iter().map(move |file| (member, file)))
            .chain(
                written
                    .into_iter()
                    .flat_map(|written| written.files.iter().map(move |file| (written.home, file))),
            )
            .collect();
        let linked = |name: &str| {
            self.owners[owner]
                .release
                .as_ref()
                .is_some_and(|release| release.links.iter().any(|held| held.name == name))
        };
        // What an existing release lacks: the files to upload or to link.
        let lacks: Vec<String> = files
            .iter()
            .filter(|(_, asset)| !asset.present || !linked(&asset.name))
            .map(|(_, asset)| asset.name.clone())
            .collect();
        let mut leftovers = Vec::new();
        // What an earlier run left behind belongs to the release, but
        // nothing built now accounts for it.
        for &member in &self.owners[owner].members {
            let left: Vec<String> = uploads[&member]
                .iter()
                .filter(|asset| matches!(asset.source, Source::Held) && !linked(&asset.name))
                .map(|asset| asset.name.clone())
                .collect();
            if !left.is_empty() {
                let unit = &self.released[member];
                leftovers.push(format!(
                    "the release `{}` {} {}, which an earlier run uploaded for `{}` {} and this \
                     one did not build: {CHECKSUMS} names it with the checksum that the package \
                     registry gives",
                    self.owners[owner].tag,
                    if self.dry_run { "would link" } else { "links" },
                    quoted(&left),
                    unit.name,
                    unit.version
                ));
            }
        }
        for leftover in leftovers {
            self.warn(leftover);
        }
        let mut links = Vec::new();
        for (member, asset) in files {
            let unit = self.unit(member)?;
            let package = &unit.registry_name;
            let version = self.released[member].version.clone();
            let url = forge.package_file_url(package, &version, &asset.name);
            let into = format!("to the generic package `{package}` {version}");
            let state = if asset.present {
                AssetState::Present
            } else if self.dry_run {
                let what = match &asset.source {
                    Source::Built(path) => path,
                    Source::Written(_) | Source::Held => &asset.name,
                };
                output.say(&format!("Would upload {what} {into}."))?;
                AssetState::WouldUpload
            } else {
                let (what, content) = match &asset.source {
                    Source::Built(path) => {
                        let content = std::fs::read(self.repo.git.root().join(path))
                            .with_context(|| format!("cannot read the release asset {path}"))?;
                        if Some(assets::sha256(&content)) != asset.sha256 {
                            anyhow::bail!("the release asset {path} changed while `publish` ran");
                        }
                        (path, std::borrow::Cow::from(content))
                    }
                    Source::Written(content) => (&asset.name, content.into()),
                    Source::Held => anyhow::bail!(
                        "`{}`, which this run did not build, is not in the package registry",
                        asset.name
                    ),
                };
                forge.upload_package_file(package, &version, &asset.name, &content)?;
                output.say(&format!("Uploaded {what} {into}."))?;
                AssetState::Uploaded
            };
            links.push(ReleaseLink {
                name: asset.name.clone(),
                url: url.clone(),
                path: format!("/{}", asset.name),
            });
            self.record.assets.push(AssetRecord {
                unit: unit.name.clone(),
                package: package.clone(),
                version,
                file: asset.name.clone(),
                sha256: asset.sha256.clone(),
                url,
                state,
            });
        }
        let owner_ref = &self.owners[owner];
        let tag = owner_ref.tag.clone();
        let exists = owner_ref.tagged.is_some();
        let state = match (&owner_ref.release, exists, self.dry_run) {
            (Some(_), ..) if lacks.is_empty() => TagState::Present,
            // The release exists and lacks files: it gets their links.
            (Some(_), _, true) => TagState::WouldCompleteRelease,
            (Some(release), _, false) => {
                for link in &links {
                    if !release.links.iter().any(|held| held.name == link.name) {
                        forge.add_release_link(&tag, link)?;
                    }
                }
                TagState::ReleaseCompleted
            }
            (None, false, true) => TagState::WouldCreate,
            (None, true, true) => TagState::WouldCreateRelease,
            (None, exists, false) => {
                forge.create_release(&NewRelease {
                    tag: &tag,
                    commit: &self.head,
                    name: &tag,
                    notes,
                    links: &links,
                })?;
                if exists {
                    TagState::ReleaseCreated
                } else {
                    TagState::Created
                }
            }
        };
        output.say(&match state {
            TagState::WouldCreate => {
                format!("Would tag {} as `{tag}` and create its release.", self.head)
            }
            TagState::WouldCreateRelease => format!("Would create the release of `{tag}`."),
            TagState::WouldCompleteRelease => format!(
                "Would add the files that the release of `{tag}` lacks: {}.",
                quoted(&lacks)
            ),
            TagState::ReleaseCreated => format!("Created the release of the existing tag `{tag}`."),
            TagState::ReleaseCompleted => format!(
                "Added the files that the release of `{tag}` lacked: {}.",
                quoted(&lacks)
            ),
            TagState::Present => format!("The release of `{tag}` has its files already."),
            _ => format!("Tagged {} as `{tag}` and created its release.", self.head),
        })?;
        self.record.tags.push(TagRecord {
            tag,
            commit: self.head.clone(),
            units: self.member_names(owner),
            state,
        });
        Ok(())
    }

    fn member_names(&self, owner: usize) -> Vec<String> {
        self.owners[owner]
            .members
            .iter()
            .map(|&member| self.released[member].name.clone())
            .collect()
    }

    fn push_unit(
        &mut self,
        member: usize,
        registry: Option<String>,
        state: UnitState,
        dist_tag: Option<String>,
    ) {
        let unit = &self.released[member];
        self.record.units.push(UnitRecord {
            unit: unit.name.clone(),
            adapter: unit.adapter,
            version: unit.version.clone(),
            release_commit: unit.release_commit.clone(),
            registry,
            tag: self.owners[unit.owner].tag.clone(),
            state,
            dist_tag,
        });
    }

    /// The directory the adapters share across the run, created when
    /// first needed.
    fn work_dir(&mut self) -> Result<std::path::PathBuf> {
        let work = match self.work.take() {
            Some(work) => work,
            None => tempfile::Builder::new()
                .prefix("cutwater-publish-")
                .tempdir()
                .context("cannot create the run's working directory")?,
        };
        Ok(self.work.insert(work).path().to_path_buf())
    }

    /// Asks each unit's registry whether it holds the unit's version, but
    /// none about a unit that has no registry; for the units that this run
    /// releases, with the run's directory, in which an adapter may build
    /// what their publication uploads.
    fn ask_registries(&mut self, members: &[usize]) -> Result<Vec<Answer>> {
        let mut answers: BTreeMap<usize, Answer> = members
            .iter()
            .filter(|&&member| self.released[member].no_registry)
            .map(|&member| (member, Answer::NoRegistry))
            .collect();
        for (kind, own) in AdapterKind::ALL
            .into_iter()
            .flat_map(|kind| [(kind, true), (kind, false)])
        {
            let asked: Vec<usize> = members
                .iter()
                .copied()
                .filter(|&member| {
                    let unit = &self.released[member];
                    !unit.no_registry
                        && unit.adapter == kind
                        && self.releases(&unit.release_commit) == own
                })
                .collect();
            if asked.is_empty() {
                continue;
            }
            let work = if own { Some(self.work_dir()?) } else { None };
            let queries = asked
                .iter()
                .map(|&member| VersionQuery {
                    unit: self.unit_ref(&self.released[member]),
                    version: self.released[member].version.clone(),
                })
                .collect();
            let publications = kind.adapter().published(&PublishedRequest {
                root: self.repo.git.root().to_path_buf(),
                units: self.unit_refs(kind),
                queries,
                publishing: self.repo.publishing(kind),
                released: self.versions.clone(),
                work,
            })?;
            for (member, publication) in asked.into_iter().zip(publications.units) {
                let answer = match publication.problem {
                    Some(problem) if publication.unbuilt => {
                        Answer::Unbuilt(publication.registry, problem)
                    }
                    Some(problem) => Answer::Unknown(publication.registry, problem),
                    None if publication.published => Answer::Listed(publication.registry),
                    None => Answer::Unlisted(publication.registry),
                };
                answers.insert(member, answer);
            }
        }
        members
            .iter()
            .map(|member| {
                answers.remove(member).with_context(|| {
                    format!(
                        "no registry was asked about {}",
                        self.released[*member].name
                    )
                })
            })
            .collect()
    }

    /// Fails for each tool that publishing the units runs and the `PATH`
    /// lacks.
    fn check_tools(&mut self, members: &[usize]) {
        for kind in AdapterKind::ALL {
            if !members
                .iter()
                .any(|&member| self.released[member].adapter == kind)
            {
                continue;
            }
            let tools = kind.adapter().publishing_tools(&ToolsRequest {
                root: self.repo.git.root().to_path_buf(),
                units: self.unit_refs(kind),
            });
            match tools {
                Ok(tools) => {
                    for tool in tools.tools {
                        if which::which(&tool).is_err() {
                            self.fail(
                                Severity::Trouble,
                                format!(
                                    "publishing the {kind} units needs {tool}, which is not on \
                                     the PATH"
                                ),
                            );
                        }
                    }
                }
                Err(err) => self.fail(Severity::Trouble, err.to_string()),
            }
        }
    }

    /// Fails for what publishing the units that are not in their registries
    /// lacks beyond the tools, as each adapter finds it: the registry token
    /// the configuration names, and the files it requires in the packages.
    /// With `packing`, the adapters prepare what the units publish; a run
    /// that has failed already prepares nothing.
    fn check_publishing(
        &mut self,
        members: &[usize],
        states: &BTreeMap<usize, UnitFate>,
        packing: bool,
    ) -> Result<()> {
        for kind in AdapterKind::ALL {
            let packages: Vec<VersionQuery> = members
                .iter()
                .map(|&member| (&self.released[member], states[&member].0))
                .filter(|(unit, state)| {
                    unit.adapter == kind
                        && matches!(state, UnitState::WouldPublish | UnitState::Unknown)
                })
                .map(|(unit, _)| VersionQuery {
                    unit: self.unit_ref(unit),
                    version: unit.version.clone(),
                })
                .collect();
            if packages.is_empty() {
                continue;
            }
            let work = self.work_dir()?;
            let checked = kind.adapter().check_publishing(&PublishCheckRequest {
                root: self.repo.git.root().to_path_buf(),
                units: self.unit_refs(kind),
                packages,
                publishing: self.repo.publishing(kind),
                packing,
                work,
            });
            match checked {
                Ok(checked) => {
                    for problem in checked.problems {
                        self.fail(Severity::Trouble, problem.to_string());
                    }
                }
                Err(err) => self.fail(Severity::Trouble, err.to_string()),
            }
        }
        Ok(())
    }

    /// Fails when the bot may not create a tag it is about to create, or
    /// releases at all.
    fn check_access(&mut self, forge: &dyn Forge, open: &[usize]) -> Result<()> {
        let bot = forge.bot()?;
        let level = forge.access_level(bot.id)?;
        if level < DEVELOPER && !bot.admin {
            self.fail(
                Severity::Violation,
                format!(
                    "the bot `{}` has the access level {} ({}) in the project, but creating tags, \
                     releases and packages needs Developer (30) or higher",
                    bot.username,
                    level,
                    level_name(level)
                ),
            );
            return Ok(());
        }
        // A release of a protected tag needs the right to create the tag,
        // also where the tag exists.
        let tags: Vec<(String, bool)> = open
            .iter()
            .map(|&owner| {
                let owner = &self.owners[owner];
                (owner.tag.clone(), owner.tagged.is_some())
            })
            .collect();
        let protected = forge.protected_tags()?;
        let mut grants = GroupGrants::default();
        for (tag, exists) in tags {
            let rules: Vec<_> = protected
                .iter()
                .filter(|rule| wildcard_match(&rule.pattern, &tag))
                .collect();
            if rules.is_empty() {
                continue;
            }
            let mut allowed = false;
            let mut unknown = Vec::new();
            for access in rules.iter().flat_map(|rule| &rule.create) {
                allowed |= match *access {
                    CreateAccess::Level(0) | CreateAccess::DeployKey(_) => false,
                    CreateAccess::Level(ADMINISTRATOR) => bot.admin,
                    CreateAccess::Level(required) => level >= required,
                    // GitLab also requires a user named by a rule to be a project member.
                    CreateAccess::User(user) => user == bot.id && level > 0,
                    CreateAccess::Group(group) => match grants.grant(forge, group, bot.id) {
                        Grant::Allowed => true,
                        Grant::Denied => false,
                        Grant::Unknown(why) => {
                            unknown.push(format!("group {group}: {why}"));
                            false
                        }
                    },
                };
            }
            let what = if exists {
                format!("the release of the tag `{tag}`")
            } else {
                format!("the tag `{tag}`")
            };
            if !allowed && !unknown.is_empty() {
                self.fail(
                    Severity::Trouble,
                    format!(
                        "cannot tell whether the bot `{}` may create {what}, which a protected \
                         tag allows members of a group to create: {}",
                        bot.username,
                        unknown.join("; ")
                    ),
                );
                continue;
            }
            if !allowed {
                let patterns: Vec<String> = rules
                    .iter()
                    .map(|rule| format!("`{}` ({})", rule.pattern, describe_rule(&rule.create)))
                    .collect();
                self.fail(
                    Severity::Violation,
                    format!(
                        "the bot `{}`, with the access level {} ({}), may not create {what}, \
                         which the protected tag {} covers; allow it to create these tags, or \
                         raise its role",
                        bot.username,
                        level,
                        level_name(level),
                        patterns.join(" and ")
                    ),
                );
            }
        }
        Ok(())
    }

    /// The release notes of an owner: the changelog entry of its version;
    /// for a fixed group, each distinct entry once, under the names of the
    /// members that have it.
    fn notes(&self, owner: usize) -> Result<String> {
        let owner = &self.owners[owner];
        let mut entries = Vec::new();
        for &member in &owner.members {
            let unit = &self.released[member];
            let file = if unit.path == "." {
                "CHANGELOG.md".to_string()
            } else {
                format!("{}/CHANGELOG.md", unit.path)
            };
            let text = std::fs::read_to_string(self.repo.git.root().join(&file))
                .with_context(|| format!("cannot read {file}, the changelog of `{}`", unit.name))?;
            let entry = changelog::released_entry(&text, &unit.version).with_context(|| {
                format!(
                    "{file} has no entry for {}, which the release notes of `{}` take",
                    unit.version, owner.tag
                )
            })?;
            entries.push((unit.name.clone(), entry));
        }
        let sections: Vec<String> = changelog::shared(entries)
            .into_iter()
            .map(|(names, entry)| {
                if owner.members.len() > 1 {
                    format!("## {}\n\n{entry}", names.join(", "))
                } else {
                    entry
                }
            })
            .collect();
        Ok(sections.join("\n\n"))
    }

    /// The files of the unit's release: those this checkout has for its
    /// asset patterns, and those of the patterns that an earlier run uploaded
    /// and this one did not build, which would otherwise lie in the package
    /// without a line in the checksums. Fails for a file that the generic
    /// package registry holds with another checksum.
    fn check_assets(&self, forge: &dyn Forge, member: usize) -> Result<Vec<ReleaseFile>> {
        let released = &self.released[member];
        let unit =
            self.repo.units.get(&released.name).with_context(|| {
                format!("the released unit {} is not configured", released.name)
            })?;
        if unit.assets.is_empty() {
            return Ok(Vec::new());
        }
        let found = assets::resolve(self.repo.git.root(), unit, &released.version)?;
        let existing = forge.package_files(&unit.registry_name, &released.version)?;
        let mut checked = Vec::new();
        for Asset { path, name, sha256 } in found {
            let present = self.held(forge, member, &existing, &name, &sha256, &path)?;
            checked.push(ReleaseFile {
                present,
                name,
                sha256: Some(sha256),
                source: Source::Built(path),
            });
        }
        for written in &unit.assets {
            let pattern = AssetPattern::new(written, &released.version)
                .map_err(|problem| anyhow::anyhow!("the asset pattern `{written}`: {problem}"))?;
            for file in existing
                .iter()
                .filter(|file| pattern.names(&file.name) && !assets::is_written(&file.name))
            {
                match checked.iter().find(|known| known.name == file.name) {
                    None => checked.push(ReleaseFile {
                        name: file.name.clone(),
                        sha256: Some(file.sha256.clone()),
                        present: true,
                        source: Source::Held,
                    }),
                    // Uploaded twice, and GitLab gives out only one of them.
                    Some(known) if known.sha256.as_ref() != Some(&file.sha256) => anyhow::bail!(
                        "{} holds two files `{}` with different checksums, and this run built \
                         neither, so it cannot tell which one is the release's; delete the other \
                         one there, or both and run the job again with the file built",
                        self.package(member)?,
                        file.name
                    ),
                    Some(_) => {}
                }
            }
        }
        Ok(checked)
    }

    /// Whether the generic package of `member`, which holds the files
    /// `existing`, holds the file `name` with the checksum `sha256`. Fails
    /// where it holds another under that name than `what` has.
    fn held(
        &self,
        forge: &dyn Forge,
        member: usize,
        existing: &[PackageFile],
        name: &str,
        sha256: &str,
        what: &str,
    ) -> Result<bool> {
        let mut same_name = existing.iter().filter(|file| file.name == name).peekable();
        let present = same_name.peek().is_some();
        let Some(other) = same_name.find(|file| file.sha256 != sha256) else {
            return Ok(present);
        };
        anyhow::bail!(
            "{} holds `{name}` with the checksum {}, but {what} has {sha256}; a published file is \
             never replaced. {}",
            self.package(member)?,
            other.sha256,
            self.way_out(forge, member)?
        )
    }

    /// The generic package of `member`, for a message.
    fn package(&self, member: usize) -> Result<String> {
        Ok(format!(
            "the generic package `{}` {}",
            self.unit(member)?.registry_name,
            self.released[member].version
        ))
    }

    /// What to do where the generic package of `member` holds a file that
    /// is not the one of this run.
    fn way_out(&self, forge: &dyn Forge, member: usize) -> Result<String> {
        let index = self.released[member].owner;
        let owner = &self.owners[index];
        if owner.release.is_none() {
            // Files that no release links are nobody's yet.
            return Ok(format!(
                "The release `{}` does not exist yet: to release the files built now, delete {} \
                 by hand, in the project's package registry on GitLab, and run the job again, \
                 which uploads them",
                owner.tag,
                self.package(member)?
            ));
        }
        let lacks: Vec<&str> = owner
            .members
            .iter()
            .filter_map(|member| self.incomplete.get(member))
            .flatten()
            .map(String::as_str)
            .collect();
        let lacks = if lacks.is_empty() {
            String::new()
        } else {
            format!(" ({})", lacks.join("; "))
        };
        // The published checksums say which files are the release's, so no
        // way out adds one that they do not name.
        let home = self.home(index).unwrap_or(member);
        let listed = forge
            .package_files(
                &self.unit(home)?.registry_name,
                &self.released[home].version,
            )?
            .iter()
            .any(|file| file.name == CHECKSUMS);
        Ok(if listed {
            format!(
                "The release `{}` is out, so leave its files as they are: those that \
                 `{CHECKSUMS}` in {} names. To complete it{lacks}, delete any other file that an \
                 asset pattern names from the package that holds it, as it is none of the \
                 release's, and run the job again with the files the release was built from. \
                 Where those cannot be built again, link on GitLab, each under its name, the \
                 files that `{CHECKSUMS}` names, `{CHECKSUMS}` itself and its signature, if the \
                 package holds one",
                owner.tag,
                self.package(home)?
            )
        } else {
            format!(
                "The release `{}` is out, so leave its files as they are. To complete it{lacks}, \
                 run the job again with the files it was built from, over which `publish` writes \
                 `{CHECKSUMS}`; where those cannot be built again, release a new version",
                owner.tag
            )
        })
    }

    /// The checksums over every file of the owner's release and, where the
    /// run signs, their signature, which [`Run::sign`] makes; `None` for a
    /// release without files. Fails where the package registry holds
    /// checksums of other files, a signature that this run cannot verify,
    /// or a file to sign for that this run did not build.
    fn check_written(
        &self,
        forge: &dyn Forge,
        owner: usize,
        uploads: &BTreeMap<usize, Vec<ReleaseFile>>,
    ) -> Result<Option<Written>> {
        let Some(home) = self.home(owner) else {
            return Ok(None);
        };
        let tag = &self.owners[owner].tag;
        let files: Vec<&ReleaseFile> = self.owners[owner]
            .members
            .iter()
            .flat_map(|member| &uploads[member])
            .collect();
        let content = assets::checksums(files.iter().filter_map(|file| {
            let sha256 = file.sha256.as_deref()?;
            Some((file.name.as_str(), sha256))
        }));
        let existing = forge.package_files(
            &self.unit(home)?.registry_name,
            &self.released[home].version,
        )?;
        let sha256 = assets::sha256(&content);
        let what = format!("the list of the files of `{tag}`");
        let mut written = vec![ReleaseFile {
            present: self.held(forge, home, &existing, CHECKSUMS, &sha256, &what)?,
            name: CHECKSUMS.to_string(),
            sha256: Some(sha256),
            source: Source::Written(content),
        }];
        let signature = existing.iter().find(|file| file.name == SIGNATURE);
        match (signature, &self.sign_with) {
            (None, None) => {}
            (Some(_), None) => anyhow::bail!(
                "{} holds `{SIGNATURE}`, which an earlier run made and this one cannot verify \
                 without cosign; run the job of the release commit's pipeline again, or give \
                 `publish` the option `--sign-with`",
                self.package(home)?
            ),
            // A signature made again has other bytes, so the first stays.
            (Some(held), Some(_)) => written.push(ReleaseFile {
                name: SIGNATURE.to_string(),
                sha256: Some(held.sha256.clone()),
                present: true,
                source: Source::Written(Vec::new()),
            }),
            (None, Some(_)) => {
                let left: Vec<&str> = files
                    .iter()
                    .filter(|file| matches!(file.source, Source::Held))
                    .map(|file| file.name.as_str())
                    .collect();
                // A signature says that this pipeline made the files.
                // Whoever may upload packages can put a file there.
                if !left.is_empty() {
                    anyhow::bail!(
                        "the release `{tag}` is to be signed, but this run did not build {}, \
                         which the package registry holds for it, so it cannot vouch for it; run \
                         the job again with every file built, or delete from the package a file \
                         that is none of the release's",
                        quoted(&left)
                    );
                }
                written.push(ReleaseFile {
                    name: SIGNATURE.to_string(),
                    sha256: None,
                    present: false,
                    source: Source::Written(Vec::new()),
                });
            }
        }
        Ok(Some(Written {
            home,
            files: written,
        }))
    }

    /// Makes the signatures that the releases still need, and verifies those
    /// that the package registry holds from an interrupted run.
    fn sign(
        &mut self,
        forge: &dyn Forge,
        output: &Output,
        written: &mut BTreeMap<usize, Written>,
    ) -> Result<()> {
        let Some(cosign) = self.sign_with.clone().filter(|_| !written.is_empty()) else {
            return Ok(());
        };
        if self.dry_run {
            for (&owner, written) in written.iter() {
                if written.files.iter().any(|file| file.sha256.is_none()) {
                    output.say(&format!(
                        "Would sign {CHECKSUMS} of `{}` with the job's ID token.",
                        self.owners[owner].tag
                    ))?;
                }
            }
            return Ok(());
        }
        let signer = Signer::new(&cosign, &self.repo.config.default_branch)?;
        for (&owner, Written { home, files }) in written.iter_mut() {
            let tag = &self.owners[owner].tag;
            let [checksums, signature] = files.as_mut_slice() else {
                continue;
            };
            let Source::Written(content) = &checksums.source else {
                continue;
            };
            let dir = tempfile::Builder::new()
                .prefix("cutwater-sign-")
                .tempdir()
                .context("cannot create a directory to sign in")?;
            if signature.present {
                let bundle = forge.package_file(
                    &self.unit(*home)?.registry_name,
                    &self.released[*home].version,
                    SIGNATURE,
                )?;
                // cosign exits alike for a signature of something else and
                // for a failure of its own, and only its message tells them
                // apart, so the first advice is to ask it again.
                if let Err(problem) = signer.verify(dir.path(), content, &bundle) {
                    anyhow::bail!(
                        "cosign did not confirm `{SIGNATURE}`, which an earlier run left for the \
                         release `{tag}`: {problem:#}. Run the job again first, and delete \
                         nothing: cosign fails so also when it cannot reach Sigstore or runs out \
                         of time. If it fails again, its message is about the signature, and no \
                         release on GitLab links the signature yet, delete `{SIGNATURE}` alone \
                         from {}, in the project's package registry, and run the job again, which \
                         signs {CHECKSUMS} anew",
                        self.package(*home)?
                    );
                }
                output.say(&format!(
                    "{CHECKSUMS} of `{tag}` is signed already, by {}.",
                    signer.identity
                ))?;
                continue;
            }
            let bundle = signer
                .sign(dir.path(), content)
                .with_context(|| format!("cannot sign {CHECKSUMS} of the release `{tag}`"))?;
            signature.sha256 = Some(assets::sha256(&bundle));
            signature.source = Source::Written(bundle);
            output.say(&format!(
                "Signed {CHECKSUMS} of `{tag}` as {}.",
                signer.identity
            ))?;
        }
        Ok(())
    }

    /// Prints the record and returns the exit status.
    fn finish(mut self, output: &Output) -> Result<ExitCode> {
        for warning in &self.record.warnings {
            eprintln!("warning: {warning}");
        }
        for error in &self.record.errors {
            eprintln!("error: {error}");
        }
        if output.json {
            self.record.units.sort_by_key(|unit| {
                self.released
                    .iter()
                    .position(|released| released.name == unit.unit)
            });
            crate::outln!(
                "{}",
                serde_json::to_string_pretty(&self.record)
                    .context("cannot write the record as JSON")?
            )?;
        }
        Ok(match self.severity {
            None => ExitCode::SUCCESS,
            Some(Severity::Violation) => ExitCode::from(1),
            Some(Severity::Trouble) => ExitCode::from(2),
        })
    }
}

/// Whether a protected tag rule that names a group lets the bot create the
/// tag. As GitLab decides it, the project must be shared with exactly that
/// group with the Developer role or higher, a share with a group above it
/// or the group owning the project does not count, and the bot must be a
/// member of the group itself, not through a group above it, with the
/// Developer role or higher.
#[derive(Default)]
struct GroupGrants {
    shares: Option<Result<Vec<crate::forge::GroupShare>, String>>,
    grants: BTreeMap<u64, Grant>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Grant {
    Allowed,
    Denied,
    /// GitLab's answers do not tell, for the reason given.
    Unknown(String),
}

impl GroupGrants {
    fn grant(&mut self, forge: &dyn Forge, group: u64, bot: u64) -> Grant {
        if let Some(grant) = self.grants.get(&group) {
            return grant.clone();
        }
        let shares = self
            .shares
            .get_or_insert_with(|| match forge.shared_groups() {
                Ok(Some(shares)) => Ok(shares),
                Ok(None) => Err(
                    "GitLab does not list the groups the project is shared with to \
                             the bot"
                        .to_string(),
                ),
                Err(err) => Err(format!("{err:#}")),
            });
        let grant = match shares {
            Err(why) => Grant::Unknown(why.clone()),
            Ok(shares) => {
                let shared = shares.iter().any(|share| {
                    share.group == group && (DEVELOPER..=OWNER).contains(&share.access)
                });
                if !shared {
                    Grant::Denied
                } else {
                    match forge.direct_group_member(group, bot) {
                        Ok(Some(level)) if (DEVELOPER..=OWNER).contains(&level) => Grant::Allowed,
                        Ok(_) => Grant::Denied,
                        Err(err) => Grant::Unknown(format!("{err:#}")),
                    }
                }
            }
        };
        self.grants.insert(group, grant.clone());
        grant
    }
}

/// A registry's answer about a version.
enum Answer {
    Listed(String),
    Unlisted(String),
    /// The registry could not say, with its problem.
    Unknown(String, String),
    /// The registry was not asked, because the unit's release build, which
    /// tells the files to ask for, failed, with the failure.
    Unbuilt(String, String),
    /// The unit has no registry, so none was asked: nothing publishes it.
    NoRegistry,
}

/// Why the earlier release of a unit holds back the units that depend on
/// it.
enum Earlier {
    /// Its registry lacks it.
    Missing,
    /// The registry named could not say whether it holds it.
    Unanswered(String),
}

/// What to do where no pipeline can complete the release of `unit`.
fn next_releases(unit: &str) -> String {
    format!(
        "add a changeset for {unit} and for every unpublished unit released since that depends on \
         it, directly or not, whose next releases take the place of these"
    )
}

fn first(mut answers: Vec<Answer>) -> Option<Answer> {
    answers.pop()
}

/// A unit's state in a run, its registry and its npm distribution tag.
type UnitFate = (UnitState, Option<String>, Option<String>);

/// The registries' answers when a wait ended.
#[derive(Default)]
struct Listing {
    /// The units that are listed, each with its registry.
    listed: BTreeMap<usize, String>,
    /// The units that are not, each with its registry's problem where it
    /// could not answer.
    unlisted: BTreeMap<usize, Option<String>>,
}

/// The warning for a unit whose publication failed with `failure` and that
/// `registry` lists all the same.
fn listed_despite(failure: &str, registry: &str) -> String {
    format!("{failure}; {registry} lists the version all the same, so it is released")
}

/// Why a unit of the pipeline's commit is not in its registry when the run
/// tags.
enum Left {
    /// It was published, and the registry named did not list it when the
    /// wait ended.
    Unlisted(String),
    /// It was published, and the registry named could not say whether it
    /// lists it.
    Unanswered(String),
    /// Its publication failed.
    Failed,
    /// It was not published, because the unit named, of the same commit, was
    /// not published or not listed in time, and is not listed now either.
    WaitsFor(String),
    /// It was not published, because the unit named, of the same commit,
    /// which this run releases, was listed only after its turn.
    Missed(String),
    /// It was not published, because the registry of an earlier release it
    /// depends on lacks that release.
    WaitsForEarlier {
        dependency: String,
        release_commit: String,
    },
    /// It was not published, because the registry named could not say
    /// whether it holds an earlier release it depends on.
    EarlierUnanswered {
        dependency: String,
        registry: String,
    },
    /// The job's timeout left no time to publish it.
    NoTime,
}

impl Left {
    /// What is true of the unit `label`.
    fn describe(&self, label: &str) -> String {
        match self {
            Left::Unlisted(registry) => format!("{registry} does not list {label}"),
            Left::Unanswered(registry) => {
                format!("{registry} could not say whether it lists {label}")
            }
            Left::Failed => format!("{label} could not be published"),
            Left::WaitsFor(blocker) => {
                format!("{label} was not published, as it waits for `{blocker}`")
            }
            Left::Missed(blocker) => format!(
                "{label} was not published, as `{blocker}` was not listed in time for it to be \
                 published in this run"
            ),
            Left::EarlierUnanswered {
                dependency,
                registry,
            } => format!(
                "{label} was not published, as {registry} could not say whether it holds the \
                 earlier release {dependency}"
            ),
            Left::WaitsForEarlier {
                dependency,
                release_commit,
            } => format!(
                "{label} was not published, as it waits for the earlier release {dependency}, \
                 which only the push pipeline of its release commit {release_commit} publishes"
            ),
            Left::NoTime => format!(
                "{label} was not published, as the job's timeout was less than five minutes away"
            ),
        }
    }
}

/// Whether a protected tag's name or wildcard, in which `*` stands for any
/// text, matches `tag`.
fn wildcard_match(pattern: &str, tag: &str) -> bool {
    let mut parts = pattern.split('*');
    let first = parts.next().unwrap_or_default();
    let Some(mut rest) = tag.strip_prefix(first) else {
        return false;
    };
    let parts: Vec<&str> = parts.collect();
    let Some((last, middle)) = parts.split_last() else {
        return rest.is_empty();
    };
    for part in middle {
        match rest.find(part) {
            Some(at) => rest = &rest[at + part.len()..],
            None => return false,
        }
    }
    rest.ends_with(last)
}

fn level_name(level: u32) -> &'static str {
    match level {
        0 => "no member",
        1..=9 => "minimal access",
        10..=14 => "Guest",
        15..=19 => "Planner",
        20..=24 => "Reporter",
        25..=29 => "Security Manager",
        30..=39 => "Developer",
        40..=49 => "Maintainer",
        50..=59 => "Owner",
        _ => "administrator",
    }
}

fn describe_rule(create: &[CreateAccess]) -> String {
    let rules: Vec<String> = create
        .iter()
        .map(|access| match access {
            CreateAccess::Level(0) => "no one".to_string(),
            CreateAccess::Level(ADMINISTRATOR) => "administrators".to_string(),
            CreateAccess::Level(level) => format!("{} or higher", level_name(*level)),
            CreateAccess::User(user) => format!("user {user}"),
            CreateAccess::Group(group) => format!(
                "Developers and above of group {group}, where the project is shared with it"
            ),
            CreateAccess::DeployKey(key) => format!("deploy key {key}"),
        })
        .collect();
    if rules.is_empty() {
        "no one may create".to_string()
    } else {
        format!("may be created by {}", rules.join(", "))
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    struct FakeClock {
        now: Cell<Duration>,
        sleeps: Cell<usize>,
    }

    impl Clock for FakeClock {
        fn now(&self) -> Duration {
            self.now.get()
        }

        fn sleep(&self, duration: Duration) {
            self.now.set(self.now.get() + duration);
            self.sleeps.set(self.sleeps.get() + 1);
        }
    }

    fn clock() -> FakeClock {
        FakeClock {
            now: Cell::new(Duration::from_secs(100)),
            sleeps: Cell::new(0),
        }
    }

    #[test]
    fn waits_until_the_registry_lists_the_version() {
        let clock = clock();
        let mut asked = 0;
        let deadline = clock.now() + Duration::from_secs(60);
        let (listed, problem) = wait_listed(&clock, deadline, || {
            asked += 1;
            match asked {
                1 => Ok(false),
                2 => Err("timeout".to_string()),
                _ => Ok(true),
            }
        });
        assert!(listed);
        assert_eq!(problem, None);
        assert_eq!(asked, 3);
        assert_eq!(clock.sleeps.get(), 2);
    }

    #[test]
    fn gives_up_after_the_timeout() {
        let clock = clock();
        let mut asked = 0;
        let deadline = clock.now() + Duration::from_secs(12);
        let (listed, problem) = wait_listed(&clock, deadline, || {
            asked += 1;
            Err("not yet".to_string())
        });
        assert!(!listed);
        assert_eq!(problem.as_deref(), Some("not yet"));
        // At 0, 5, 10 and 12 seconds: the last wait is cut to the deadline.
        assert_eq!(asked, 4);
        assert_eq!(clock.now.get(), Duration::from_secs(112));
    }

    #[test]
    fn listed_at_once_needs_no_wait() {
        let clock = clock();
        let deadline = clock.now() + Duration::from_secs(1);
        let (listed, _) = wait_listed(&clock, deadline, || Ok(true));
        assert!(listed);
        assert_eq!(clock.sleeps.get(), 0);
    }

    #[test]
    fn wait_counts_from_the_latest_publication() {
        let clock = clock();
        let timeout = Duration::from_secs(12);
        let mut deadline = Deadline::new(clock.now(), timeout, None);
        assert_eq!(deadline.at(), Duration::from_secs(112));
        // A publication ends when a wait counted from the start would be
        // over: its unit is waited for as long as the first, not asked once.
        clock.now.set(Duration::from_secs(130));
        deadline.published(clock.now());
        assert_eq!(deadline.at(), Duration::from_secs(142));
        assert!(!deadline.for_job() && !deadline.closed(clock.now()));
        let mut asked = 0;
        let (listed, _) = wait_listed(&clock, deadline.at(), || {
            asked += 1;
            Ok(asked == 3)
        });
        assert!(listed);
        assert_eq!(clock.now.get(), Duration::from_secs(140));
        // A later wait without a publication between has what is left.
        let (listed, _) = wait_listed(&clock, deadline.at(), || Ok(false));
        assert!(!listed);
        assert_eq!(clock.now.get(), Duration::from_secs(142));
    }

    #[test]
    fn job_s_timeout_bounds_the_waits_and_the_publications() {
        let start = Duration::from_secs(100);
        let timeout = Duration::from_secs(1800);
        let within = Deadline::new(start, timeout, Some(Duration::from_secs(3000)));
        assert_eq!((within.at(), within.for_job()), (start + timeout, false));
        // With 1000 seconds of the job left, 700 are for the waits.
        let limit = start + Duration::from_secs(700);
        let mut cut = Deadline::new(start, timeout, Some(Duration::from_secs(1000)));
        assert_eq!((cut.at(), cut.for_job()), (limit, true));
        // A later publication does not move the limit, and none begins
        // once it has passed.
        cut.published(start + Duration::from_secs(600));
        assert_eq!((cut.at(), cut.for_job()), (limit, true));
        assert!(!cut.closed(limit - Duration::from_secs(1)));
        assert!(cut.closed(limit));
        let none = Deadline::new(start, timeout, Some(Duration::from_secs(60)));
        assert_eq!((none.at(), none.for_job()), (start, true));
        assert!(none.closed(start));
        assert!(!Deadline::new(start, timeout, None).closed(start + timeout * 2));
    }

    #[test]
    fn job_start_as_gitlab_writes_it() {
        assert_eq!(unix_time("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(unix_time("2022-01-31T16:47:55Z"), Some(1_643_647_675));
        assert_eq!(unix_time("2024-02-29T23:59:59Z"), Some(1_709_251_199));
        assert_eq!(unix_time("2024-03-01T00:00:00Z"), Some(1_709_251_200));
        assert_eq!(unix_time("2000-12-31T12:00:00Z"), Some(978_264_000));
        // An instance in another time zone writes its offset.
        for text in [
            "2022-01-31T17:47:55+01:00",
            "2022-01-31T16:47:55+00:00",
            "2022-01-31T11:17:55-05:30",
            "2022-02-01T02:32:55+09:45",
        ] {
            assert_eq!(unix_time(text), Some(1_643_647_675), "{text}");
        }
        for text in [
            "",
            "2022-01-31",
            "2022-01-31T16:47:55",
            "2022-01-31T16:47:55+0100",
            "2022-01-31T16:47:55+24:00",
            "1970-01-01T00:00:00+01:00",
            "2022-13-01T00:00:00Z",
        ] {
            assert_eq!(unix_time(text), None, "{text}");
        }
    }

    #[test]
    fn job_s_time_left_or_why_it_is_unknown() {
        let now = 1_643_647_675 + 600;
        let left = |started, timeout| time_left(started, timeout, now);
        assert_eq!(
            left(Some("2022-01-31T16:47:55Z"), Some("3600")),
            Ok(Some(Duration::from_secs(3000)))
        );
        assert_eq!(
            left(Some("2022-01-31T16:47:55Z"), Some("60")),
            Ok(Some(Duration::ZERO))
        );
        // Outside a job nothing limits the run, and nothing is said.
        assert_eq!(left(None, None), Ok(None));
        for (started, timeout, named) in [
            (
                Some("yesterday"),
                Some("3600"),
                "`CI_JOB_STARTED_AT` is `yesterday`",
            ),
            (
                Some("2022-01-31T16:47:55Z"),
                Some("1h"),
                "`CI_JOB_TIMEOUT` is `1h`",
            ),
            (
                Some("2022-01-31T16:47:55Z"),
                None,
                "without `CI_JOB_TIMEOUT`",
            ),
            (None, Some("3600"), "without `CI_JOB_STARTED_AT`"),
        ] {
            let warning = left(started, timeout).unwrap_err();
            assert!(warning.contains(named), "{warning}");
            assert!(
                warning.contains("the job's timeout does not limit this run"),
                "{warning}"
            );
        }
    }

    #[test]
    fn protected_tag_wildcards() {
        let cases = [
            ("*", "api-v1.0.0", true),
            ("api-v*", "api-v1.0.0", true),
            ("*-v*", "@acme/core-v1.0.0", true),
            ("v*", "api-v1.0.0", false),
            ("api-v1.0.0", "api-v1.0.0", true),
            ("api-v1.0.0", "api-v1.0.01", false),
            ("*@*.*.*", "@acme/core@1.2.3", true),
            ("*@*.*.*", "@acme/core@1.2", false),
            ("*.*.*", "1.2.3", true),
            ("*.*.*", "1.2.3-rc.1", true),
            ("*.*.*", "v1.2", false),
        ];
        for (pattern, tag, matches) in cases {
            assert_eq!(wildcard_match(pattern, tag), matches, "{pattern} {tag}");
        }
    }
}
