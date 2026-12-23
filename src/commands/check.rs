//! `check`: the merge request rule. A change to a unit's shipped files, or
//! files it is built from, needs a changeset that the merge request adds or
//! edits and that names the unit or a member of its fixed group, or an empty
//! changeset the merge request adds. Edits and deletions of other merge
//! requests' pending changesets are listed for the reviewers.

use std::collections::{BTreeMap, BTreeSet};
use std::process::ExitCode;

use anyhow::Result;

use super::base::{self, Base};
use super::init::{TagHistory, unit_tags};
use super::{Inspected, Planned, Repository};
use crate::adapter::UnitVersion;
use crate::changes::{self, ChangedFile, Status};
use crate::changeset::{self, Changeset};
use crate::checks::{self, PlanInput};
use crate::cli::CheckArgs;
use crate::config::CheckStep;
use crate::manifest::{MANIFEST_FILE, Manifest};
use crate::plan;
use crate::units::Units;

pub fn run(args: &CheckArgs) -> Result<ExitCode> {
    let repo = Repository::open()?;
    let pending = changeset::pending_at(&repo.git, "HEAD")?;
    changeset::validate(&pending, &repo.units)?;
    let manifest = Manifest::load(repo.git.root())?;
    let inspected = repo.inspect()?;
    let disagreements = disagreements(&manifest, &inspected.declared);
    let mut sound = print_disagreements(&disagreements);
    sound &= inspected.print_problems();
    let added = units_are_added(&repo, &manifest, &inspected);
    sound &= added;
    // A tree that cannot be planned would stop every later release, and
    // changesets that lead to none, as to a tag that another release has,
    // the next one.
    let planned = repo.plan_from(pending.clone(), &inspected);
    if let Err(err) = plan::plannable(&repo.units, &inspected.declared, &inspected.edges) {
        eprintln!("error: this tree cannot be planned: {err:#}");
        sound = false;
    } else if added && let Err(err) = &planned {
        eprintln!("error: the pending changesets cannot be released: {err:#}");
        sound = false;
    }

    if let Some(release) = ReleaseMergeRequest::detect(&repo.config.release_branch) {
        crate::outln!(
            "This is the release merge request, from the branch `{}` of this project: it needs \
             no changeset.",
            release.branch
        )?;
        let checked = repository_checks(&repo, &planned, &manifest, &inspected)?;
        return Ok(exit_code(sound && checked));
    }

    let base = Base::resolve(&repo.git, args.base.as_deref())?;
    let changed = changes::between(&repo.git, &base.commit, "HEAD")?;
    let before = changed
        .iter()
        .filter(|file| file.status != Status::Added && changeset::is_changeset_path(&file.path))
        .map(|file| {
            let changeset = match repo.git.file_at(&base.commit, &file.path) {
                Ok(Some(text)) => {
                    Changeset::parse(&file.path, &text).map_err(|err| err.to_string())
                }
                Ok(None) => Err(format!("{}: missing in the base", file.path)),
                Err(err) => Err(format!("{err:#}")),
            };
            (file.path.clone(), changeset)
        })
        .collect();
    let mut report = evaluate(&repo.units, &changed, &pending, &before);
    let base_manifest = base.manifest(&repo.git)?;
    let additions = match &base_manifest {
        Some(base) => Additions::of(&repo, &inspected, base, &manifest)?,
        None => Additions {
            only: true,
            problems: Vec::new(),
        },
    };
    // What `cutwater init --unit` writes is no edit by hand, and a manifest
    // that cannot be read is mended by hand.
    if additions.only && report.manifest_change == Some(Status::Modified) {
        report.manifest_change = None;
    }

    crate::outln!("Comparing HEAD with {} ({}).", base.commit, base.origin)?;
    print(&report)?;
    sound &= additions.print();
    if base_manifest.is_none() {
        sound &= base::tags_exist(&repo, &manifest)?;
    }
    let checked = repository_checks(&repo, &planned, &manifest, &inspected)?;
    Ok(exit_code(sound && report.passed() && checked))
}

/// Runs the repository checks of `check` with `planned`, the plan of the
/// pending changesets; `false` when one fails or the plan cannot be made.
fn repository_checks(
    repo: &Repository,
    planned: &Result<Planned>,
    manifest: &Manifest,
    inspected: &Inspected,
) -> Result<bool> {
    if checks::for_step(&repo.config.checks, CheckStep::Check).is_empty() {
        return Ok(true);
    }
    let Ok(planned) = planned else {
        eprintln!("error: the repository checks did not run, as they need the plan");
        return Ok(false);
    };
    repo.repository_checks(
        CheckStep::Check,
        manifest,
        inspected,
        PlanInput::of(&planned.plan),
    )
}

fn exit_code(passed: bool) -> ExitCode {
    if passed {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

/// A unit whose files declare another version than the manifest holds, or
/// whose files lead to a next release that is not above it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Disagreement {
    pub unit: String,
    pub manifest: String,
    pub declared: String,
    pub location: String,
    /// Whether the files lead to the next release, as a snapshot does,
    /// rather than hold the released version.
    pub leads: bool,
}

/// The units whose files declare another version than the manifest holds,
/// and those whose files lead to a next release, as a Maven snapshot does,
/// whose version without its prerelease part is not above the released one;
/// a unit without a manifest entry is new and declares its first release.
pub fn disagreements(
    manifest: &Manifest,
    declared: &BTreeMap<String, UnitVersion>,
) -> Vec<Disagreement> {
    declared
        .iter()
        .filter_map(|(unit, declared)| {
            let entry = manifest.get(unit)?;
            let version = semver::Version::parse(&declared.version).ok();
            let agrees = match &version {
                Some(version) if declared.holds_release => *version == entry.version,
                Some(version) => {
                    semver::Version::new(version.major, version.minor, version.patch)
                        > entry.version
                }
                None => false,
            };
            (!agrees).then(|| Disagreement {
                unit: unit.clone(),
                manifest: entry.version.to_string(),
                declared: declared.version.clone(),
                location: declared.location.to_string(),
                leads: !declared.holds_release,
            })
        })
        .collect()
}

/// Prints the disagreements; `true` when there is none.
pub(super) fn print_disagreements(disagreements: &[Disagreement]) -> bool {
    let (leading, holding): (Vec<&Disagreement>, Vec<&Disagreement>) = disagreements
        .iter()
        .partition(|disagreement| disagreement.leads);
    if !holding.is_empty() {
        eprintln!("error: these units' files do not hold the version {MANIFEST_FILE} records:");
        for disagreement in holding {
            eprintln!(
                "  {}: {MANIFEST_FILE} has {}, {} has {}",
                disagreement.unit,
                disagreement.manifest,
                disagreement.location,
                disagreement.declared
            );
        }
        eprintln!(
            "Only `cutwater version` changes released versions; restore the files' versions and \
             add a changeset for the release instead."
        );
    }
    if !leading.is_empty() {
        eprintln!(
            "error: these units' files do not lead to a version above the one {MANIFEST_FILE} \
             records:"
        );
        for disagreement in leading {
            eprintln!(
                "  {}: {MANIFEST_FILE} has {}, {} has {}",
                disagreement.unit,
                disagreement.manifest,
                disagreement.location,
                disagreement.declared
            );
        }
        eprintln!(
            "A snapshot leads to the release of its version without `-SNAPSHOT`, which must be \
             above the released one; `cutwater version` writes the next one after each release."
        );
    }
    disagreements.is_empty()
}

/// Fails for each unit that `cutwater init --unit` has not added: no
/// registry takes it, and its files hold no version, so without a manifest
/// entry nothing tells what it released. `true` when there is none.
fn units_are_added(repo: &Repository, manifest: &Manifest, inspected: &Inspected) -> bool {
    let absent: Vec<&String> = repo
        .units
        .iter()
        .map(|unit| &unit.name)
        .filter(|name| inspected.no_registry.contains(*name))
        .filter(|name| manifest.get(name).is_none() && !inspected.declared.contains_key(*name))
        .collect();
    if absent.is_empty() {
        return true;
    }
    eprintln!("error: no registry takes these units, and they are not added yet:");
    for unit in &absent {
        eprintln!("  {unit}: {MANIFEST_FILE} has no entry for it, and its files hold no version");
    }
    eprintln!(
        "Their tags are all that tells their releases. Run `cutwater init{}`, which records in \
         {MANIFEST_FILE} what the project's tags say was released; add `--new <unit>` for one \
         that was never released.",
        absent
            .iter()
            .map(|unit| format!(" --unit {unit}"))
            .collect::<String>()
    );
    false
}

/// The manifest entries a merge request adds for units that no registry
/// takes, which `cutwater init --unit` writes from the project's tags.
struct Additions {
    /// Whether the merge request changes nothing else in the manifest.
    only: bool,
    /// The added entries that are not what the command writes.
    problems: Vec<String>,
}

impl Additions {
    fn of(
        repo: &Repository,
        inspected: &Inspected,
        base: &Manifest,
        head: &Manifest,
    ) -> Result<Additions> {
        let mut only = base.units.keys().all(|unit| head.get(unit).is_some());
        let mut added = Vec::new();
        for (name, entry) in &head.units {
            match base.get(name) {
                Some(before) => only &= before == entry,
                None if inspected.no_registry.contains(name) => added.push((name, entry)),
                None => only = false,
            }
        }
        let mut problems = Vec::new();
        if added.is_empty() {
            return Ok(Additions { only, problems });
        }
        let existing = unit_tags(repo)?;
        for (name, entry) in added {
            let Some(history) = TagHistory::of(&repo.units, name, &existing) else {
                continue;
            };
            let recorded = if entry.tag.is_none() {
                format!("{} as released before", entry.version)
            } else {
                format!("{} as a release to publish", entry.version)
            };
            let tags = &history.tags;
            match history.first_entry(name, inspected.declared_in_files(name)) {
                Ok(Some(version)) if entry.tag.is_none() && entry.version == version => {}
                Ok(Some(version)) => {
                    let left_out = if history.prereleases.contains(&entry.version) {
                        "; a prerelease is not recorded, as no release followed it"
                    } else {
                        ""
                    };
                    problems.push(if history.highest.is_none() && version.pre.is_empty() {
                        format!(
                            "{name}: it records {recorded}, but no tag of the form `{tags}` \
                             names a release, so nothing was released: a unit that was never \
                             released starts from {version}{left_out}"
                        )
                    } else {
                        format!(
                            "{name}: it records {recorded}, but the project's tags `{tags}` \
                             name {version} as its last release{left_out}"
                        )
                    });
                }
                Ok(None) => problems.push(format!(
                    "{name}: it records {recorded}, but no tag of the form `{tags}` names that \
                     version: the unit is new, and its first release is the version its files \
                     declare, without an entry"
                )),
                Err(problem) => problems.push(problem),
            }
        }
        Ok(Additions { only, problems })
    }

    /// Prints the entries that are not what the command writes; `true`
    /// when there is none.
    fn print(&self) -> bool {
        if self.problems.is_empty() {
            return true;
        }
        eprintln!(
            "error: this merge request adds entries to {MANIFEST_FILE} that the project's tags \
             do not bear out:"
        );
        for problem in &self.problems {
            eprintln!("  {problem}");
        }
        eprintln!(
            "Do not write the entry of a unit by hand: remove it and run `cutwater init --unit \
             <unit>`, which records what the tags say."
        );
        false
    }
}

/// The verdict of `check` and what it rests on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    /// The merge request's edits and deletions of changesets pending in the
    /// base.
    pub corrections: Vec<Correction>,
    /// The units whose shipped files, or files they are built from, changed,
    /// by name.
    pub units: Vec<ChangedUnit>,
    /// How the merge request changes the existing version manifest, which
    /// only `version` writes; `None` when it does not, or creates it.
    pub manifest_change: Option<Status>,
}

impl Report {
    pub fn covered(&self) -> bool {
        self.units.iter().all(|unit| unit.covered_by.is_some())
    }

    pub fn passed(&self) -> bool {
        self.covered() && self.manifest_change.is_none()
    }
}

/// A changeset pending in the base that the merge request edits or deletes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Correction {
    pub file: String,
    /// The changeset in the base, or why it cannot be read.
    pub before: Result<BTreeMap<String, String>, String>,
    /// The changeset in HEAD; `None` when the merge request deletes it.
    pub after: Option<BTreeMap<String, String>>,
}

/// A unit whose shipped files, or files it is built from, changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedUnit {
    pub name: String,
    pub path: String,
    pub files: Vec<String>,
    pub covered_by: Option<Coverage>,
}

/// The changeset that covers a changed unit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Coverage {
    pub file: String,
    /// Whether it is an empty changeset, which covers every unit.
    pub empty: bool,
}

/// Judges the files changed since the base. `pending` holds the changesets
/// of HEAD and `before` the base's version of every changed changeset file
/// the base has.
pub fn evaluate(
    units: &Units,
    changed: &[ChangedFile],
    pending: &[Changeset],
    before: &BTreeMap<String, Result<Changeset, String>>,
) -> Report {
    let in_head = |path: &str| pending.iter().find(|changeset| changeset.file == path);
    let corrections = changed
        .iter()
        .filter_map(|file| {
            let before = before.get(&file.path)?;
            Some(Correction {
                file: file.path.clone(),
                before: before.clone().map(|changeset| changeset.releases),
                after: in_head(&file.path).map(|changeset| changeset.releases.clone()),
            })
        })
        .collect();

    let own: Vec<&Changeset> = changed
        .iter()
        .filter(|file| file.status != Status::Deleted)
        .filter_map(|file| in_head(&file.path))
        .collect();
    let added_empty = changed
        .iter()
        .filter(|file| file.status == Status::Added)
        .filter_map(|file| in_head(&file.path))
        .find(|changeset| changeset.is_empty());

    let units = units
        .iter()
        .filter_map(|unit| {
            let files: Vec<String> = changed
                .iter()
                .filter(|file| unit.changed_by(&file.path))
                .map(|file| file.path.clone())
                .collect();
            if files.is_empty() {
                return None;
            }
            let mut names = BTreeSet::from([unit.name.as_str()]);
            if let Some(group) = units.group_of(&unit.name) {
                names.extend(group.members.iter().map(String::as_str));
            }
            let covered_by = own
                .iter()
                .find(|changeset| names.iter().any(|name| changeset.names(name)))
                .map(|changeset| Coverage {
                    file: changeset.file.clone(),
                    empty: false,
                })
                .or_else(|| {
                    added_empty.map(|changeset| Coverage {
                        file: changeset.file.clone(),
                        empty: true,
                    })
                });
            Some(ChangedUnit {
                name: unit.name.clone(),
                path: unit.path.clone(),
                files,
                covered_by,
            })
        })
        .collect();
    let manifest_change = changed
        .iter()
        .find(|file| file.path == MANIFEST_FILE && file.status != Status::Added)
        .map(|file| file.status);
    Report {
        corrections,
        units,
        manifest_change,
    }
}

fn print(report: &Report) -> std::io::Result<()> {
    if !report.corrections.is_empty() {
        crate::outln!(
            "This merge request edits or deletes pending changesets of other merge requests:"
        )?;
        for correction in &report.corrections {
            crate::outln!("  {}", describe(correction))?;
        }
    }
    let covered: Vec<&ChangedUnit> = report
        .units
        .iter()
        .filter(|unit| unit.covered_by.is_some())
        .collect();
    if !covered.is_empty() {
        crate::outln!("Changed units with a changeset:")?;
        for unit in covered {
            if let Some(coverage) = &unit.covered_by {
                let empty = if coverage.empty { " (empty)" } else { "" };
                crate::outln!("  {}: {}{empty}", unit.name, coverage.file)?;
            }
        }
    }
    if report.units.is_empty() {
        crate::outln!("No unit's files changed.")?;
    }
    if let Some(status) = report.manifest_change {
        let what = if status == Status::Deleted {
            "deletes"
        } else {
            "changes"
        };
        eprintln!(
            "error: this merge request {what} {MANIFEST_FILE}, but only `cutwater version` \
             writes it, in the release merge request; restore it, and add a changeset for a \
             release instead"
        );
    }
    if report.covered() {
        return Ok(());
    }
    eprintln!(
        "error: these units' files changed, but no changeset of this merge request \
         names them:"
    );
    for unit in report.units.iter().filter(|unit| unit.covered_by.is_none()) {
        eprintln!("  {} ({}):", unit.name, unit.path);
        for file in &unit.files {
            eprintln!("    {file}");
        }
    }
    eprintln!(
        "Add a changeset with `cutwater add`, or with `cutwater add --empty` when the change \
         releases nothing."
    );
    Ok(())
}

fn describe(correction: &Correction) -> String {
    let file = &correction.file;
    let before = match &correction.before {
        Ok(before) => before,
        Err(problem) => {
            let what = if correction.after.is_some() {
                "edited"
            } else {
                "deleted"
            };
            return format!("{file}: {what}; its pending version cannot be read: {problem}");
        }
    };
    let Some(after) = &correction.after else {
        return format!("{file}: deleted, {}", bumps(before));
    };
    let units: BTreeSet<&String> = before.keys().chain(after.keys()).collect();
    let changes: Vec<String> = units
        .into_iter()
        .filter(|unit| before.get(*unit) != after.get(*unit))
        .map(|unit| {
            let old = before.get(unit).map_or("(not named)", String::as_str);
            let new = after.get(unit).map_or("(not named)", String::as_str);
            format!("{unit} {old} -> {new}")
        })
        .collect();
    if changes.is_empty() {
        format!("{file}: edited, same bumps ({})", bumps(before))
    } else {
        format!("{file}: edited, {}", changes.join(", "))
    }
}

fn bumps(releases: &BTreeMap<String, String>) -> String {
    if releases.is_empty() {
        return "empty".to_string();
    }
    releases
        .iter()
        .map(|(unit, bump)| format!("{unit} {bump}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The merge request whose pipeline this is, when it is the release merge
/// request: from the release branch, of the project the pipeline runs in,
/// into the same project. A fork's branch of the same name is not.
struct ReleaseMergeRequest {
    branch: String,
}

impl ReleaseMergeRequest {
    fn detect(release_branch: &str) -> Option<ReleaseMergeRequest> {
        let var = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
        let branch = var("CI_MERGE_REQUEST_SOURCE_BRANCH_NAME")?;
        let source_project = var("CI_MERGE_REQUEST_SOURCE_PROJECT_ID")?;
        let target_project = var("CI_MERGE_REQUEST_PROJECT_ID")?;
        let project = var("CI_PROJECT_ID")?;
        (branch == release_branch && source_project == target_project && target_project == project)
            .then_some(ReleaseMergeRequest { branch })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapter::Location;

    #[test]
    fn disagreements_only_where_files_hold_the_release() {
        let manifest = Manifest::parse(
            "[units]\napi = { version = \"1.4.2\", tag = \"api-v1.4.2\" }\n\
             billing = { version = \"1.3.0\", tag = \"billing-v1.3.0\" }\n",
        )
        .unwrap();
        let declared = |name: &str, version: &str, holds_release: bool| {
            (
                name.to_string(),
                UnitVersion {
                    name: name.to_string(),
                    package: name.to_string(),
                    version: version.to_string(),
                    holds_release,
                    location: Location {
                        file: format!("{name}/file"),
                        keys: vec!["version".to_string()],
                    },
                },
            )
        };
        let found = disagreements(
            &manifest,
            &BTreeMap::from([
                declared("api", "1.5.0", true),
                declared("billing", "1.3.1-SNAPSHOT", false),
            ]),
        );
        assert_eq!(
            found,
            [Disagreement {
                unit: "api".to_string(),
                manifest: "1.4.2".to_string(),
                declared: "1.5.0".to_string(),
                location: "api/file `version`".to_string(),
                leads: false,
            }]
        );
    }

    #[test]
    fn snapshots_lead_above_the_released_version() {
        let manifest = Manifest::parse(
            "[units]\nbilling = { version = \"1.3.0\", tag = \"billing-v1.3.0\" }\n\
             ledger = { version = \"2.1.0\", tag = \"ledger-v2.1.0\" }\n\
             orders = { version = \"1.5.0-beta.0\", tag = \"orders-v1.5.0-beta.0\" }\n\
             audit = { version = \"0.9.0\", seeded = true }\n",
        )
        .unwrap();
        let snapshot = |name: &str, version: &str| {
            (
                name.to_string(),
                UnitVersion {
                    name: name.to_string(),
                    package: name.to_string(),
                    version: version.to_string(),
                    holds_release: false,
                    location: Location {
                        file: format!("{name}/pom.xml"),
                        keys: vec!["properties".to_string(), "revision".to_string()],
                    },
                },
            )
        };
        let found = disagreements(
            &manifest,
            &BTreeMap::from([
                snapshot("billing", "1.4.0-SNAPSHOT"),
                snapshot("ledger", "2.1.0-SNAPSHOT"),
                snapshot("orders", "1.5.0-SNAPSHOT"),
                snapshot("audit", "0.8.1-SNAPSHOT"),
                snapshot("new", "0.1.0-SNAPSHOT"),
            ]),
        );
        let found: Vec<(&str, bool)> = found
            .iter()
            .map(|disagreement| (disagreement.unit.as_str(), disagreement.leads))
            .collect();
        assert_eq!(found, [("audit", true), ("ledger", true)]);
    }
}
