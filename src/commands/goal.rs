//! `goal`: the checks of the release merge request's pipeline. The release
//! is what the merge request changes in the version manifest against its
//! target. It fails when a pending changeset names a unit the release
//! publishes, when the manifest and the units' files disagree, when the
//! project's tags or a registry have a version of the release already, or
//! when what the adapters would publish fails their checks, and then runs
//! the repository checks.

use std::collections::BTreeMap;
use std::process::ExitCode;

use anyhow::{Context, Result};

use super::base::{self, Base};
use super::check::{disagreements, print_disagreements};
use super::init::TagHistory;
use super::{Inspected, Repository, quoted};
use crate::adapter::{AdapterKind, PrepareRequest, PublishedRequest, VersionQuery, VersionWrite};
use crate::changeset::{self, Bump, Changeset};
use crate::checks::{PlanInput, ReleaseInput};
use crate::cli::GoalArgs;
use crate::config::CheckStep;
use crate::manifest::{MANIFEST_FILE, Manifest};
use crate::plan;
use crate::units::Units;

pub fn run(args: &GoalArgs) -> Result<ExitCode> {
    let repo = Repository::open()?;
    let base = Base::resolve(&repo.git, args.base.as_deref())?;
    let manifest = Manifest::load(repo.git.root())?;
    let target = base.manifest(&repo.git)?;
    let inspected = repo.inspect()?;
    // `version` writes a release only upon a manifest it can read.
    let mut released = match &target {
        Some(target) => released(&repo.units, target, &manifest),
        None => Vec::new(),
    };
    // A tree with a dependency cycle, which `check` fails, has no order.
    if let Ok(order) = plan::plannable(&repo.units, &inspected.declared, &inspected.edges) {
        released.sort_by_key(|release| order.iter().position(|unit| *unit == release.unit));
    }
    crate::outln!(
        "Comparing {MANIFEST_FILE} with {} ({}).",
        base.commit,
        base.origin
    )?;
    if released.is_empty() {
        crate::outln!("This merge request releases no unit.")?;
    } else {
        crate::outln!("This merge request releases:")?;
        for release in &released {
            let current = release.current.as_deref().unwrap_or("new");
            crate::outln!("  {} {current} -> {}", release.unit, release.next)?;
        }
    }

    let pending = changeset::pending_at(&repo.git, "HEAD")?;
    changeset::validate(&pending, &repo.units)?;
    let stale = stale(&pending, &released);
    let mut sound = stale.is_empty();
    if !stale.is_empty() {
        eprintln!(
            "error: these pending changesets name units this merge request releases, whose \
             published packages would then hold changes that no release accounts for:"
        );
        for (file, units) in &stale {
            eprintln!("  {file}: {}", units.join(", "));
        }
        eprintln!(
            "They go into the next release; the release merge request is updated once the \
             pipeline of the default branch runs `cutwater mr`."
        );
    }

    sound &= print_disagreements(&disagreements(&manifest, &inspected.declared));
    sound &= inspected.print_problems();

    let versions: Vec<VersionWrite> = manifest
        .units
        .iter()
        .map(|(unit, entry)| VersionWrite {
            unit: unit.clone(),
            version: entry.version.to_string(),
        })
        .collect();
    sound &= tags_are_free(&repo, &inspected, &manifest, &released)?;
    sound &= versions_are_free(&repo, &inspected, &versions, &released)?;
    if target.is_none() {
        sound &= base::tags_exist(&repo, &manifest)?;
    }

    for kind in AdapterKind::ALL {
        // A unit without an adapter has no package to check.
        if kind == AdapterKind::None {
            continue;
        }
        let packages = queries(&repo, kind, &released)?;
        if packages.is_empty() {
            continue;
        }
        let prepared = kind.adapter().prepare(&PrepareRequest {
            root: repo.git.root().to_path_buf(),
            units: repo.unit_refs(kind),
            packages,
            released: versions.clone(),
        })?;
        if prepared.problems.is_empty() {
            crate::outln!("The {kind} packages of the release pass the {kind} adapter's checks.")?;
            continue;
        }
        sound = false;
        eprintln!("error: what the {kind} adapter would publish fails its checks:");
        for problem in &prepared.problems {
            eprintln!("  {problem}");
        }
    }

    let checked = repo.repository_checks(
        CheckStep::Goal,
        &manifest,
        &inspected,
        PlanInput { releases: released },
    )?;
    Ok(if sound && checked {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    })
}

/// Fails for each release that the project's tags leave no room for: one
/// whose tag exists, which stands on another commit than the one this merge
/// request lands as, and tags are never moved, so `publish` could not
/// release it; and one below the highest release that tags of its template
/// name, which would come after a later version and be taken for the
/// latest. A recorded tag that the template does not give is refused as
/// well, as the configuration changed since the release was written. `true`
/// when every release has room.
fn tags_are_free(
    repo: &Repository,
    inspected: &Inspected,
    manifest: &Manifest,
    released: &[ReleaseInput],
) -> Result<bool> {
    if released.is_empty() {
        return Ok(true);
    }
    let existing = repo.git.project_tags()?;
    let mut taken: BTreeMap<String, Vec<&ReleaseInput>> = BTreeMap::new();
    let mut behind: BTreeMap<String, (Vec<&ReleaseInput>, String, semver::Version)> =
        BTreeMap::new();
    let mut sound = true;
    for release in released {
        let recorded = manifest
            .get(&release.unit)
            .and_then(|entry| entry.tag.as_ref());
        let (Some((template, name)), Some(recorded)) = (repo.units.tag_of(&release.unit), recorded)
        else {
            continue;
        };
        let tag = template.render(name, &release.next);
        if tag != *recorded {
            sound = false;
            eprintln!(
                "error: {MANIFEST_FILE} records the tag `{recorded}` for the release of `{}`, but \
                 its tag template gives `{tag}`. The release merge request is updated once the \
                 pipeline of the default branch runs `cutwater mr`",
                release.unit
            );
            continue;
        }
        if existing.contains_key(&tag) {
            taken.entry(tag).or_default().push(release);
            continue;
        }
        let highest = TagHistory::of(&repo.units, &release.unit, &existing)
            .and_then(|history| Some((history.tags, history.highest?)));
        let next = semver::Version::parse(&release.next).ok();
        if let (Some((tags, highest)), Some(next)) = (highest, next)
            && next < highest
        {
            behind
                .entry(tag)
                .or_insert_with(|| (Vec::new(), tags, highest))
                .0
                .push(release);
        }
    }
    for (tag, releases) in &taken {
        eprintln!(
            "error: the release of {} would be tagged `{tag}`, but the project has that tag \
             already, on the commit {}: tags are never moved, so `publish` could not release \
             it. Delete the tag on GitLab if it is wrong, or {}",
            quoted(releases.iter().map(|release| &release.unit)),
            existing[tag],
            way_above(
                repo,
                inspected,
                released,
                &releases[0].unit,
                &releases[0].next
            )
        );
    }
    for (tag, (releases, tags, highest)) in &behind {
        eprintln!(
            "error: the release of {} would be tagged `{tag}`, but the project's tags `{tags}` \
             name {highest} already, a later version: the release would come after it and be \
             taken for the latest, and {MANIFEST_FILE} is behind the tags. Delete the tags above \
             the released version on GitLab if they are wrong, or {}",
            quoted(releases.iter().map(|release| &release.unit)),
            way_above(repo, inspected, released, &releases[0].unit, highest)
        );
    }
    Ok(sound && taken.is_empty() && behind.is_empty())
}

/// Fails for each first release of a unit at a version that its registry
/// holds already, as after the unit got another name: `publish` takes a
/// listed version for one that an interrupted run published, so it would
/// publish nothing and announce changes that no package holds. Only a unit
/// without an entry in the target can be in that place, as any other
/// release is above the version released last. A registry that does not
/// answer fails it too. `true` when every version is free.
fn versions_are_free(
    repo: &Repository,
    inspected: &Inspected,
    versions: &[VersionWrite],
    released: &[ReleaseInput],
) -> Result<bool> {
    let mut sound = true;
    for kind in AdapterKind::ALL {
        let first: Vec<ReleaseInput> = released
            .iter()
            .filter(|release| release.adapter == kind && release.current.is_none())
            .filter(|release| !inspected.no_registry.contains(&release.unit))
            .cloned()
            .collect();
        let queries = queries(repo, kind, &first)?;
        if queries.is_empty() {
            continue;
        }
        let publications = kind.adapter().published(&PublishedRequest {
            root: repo.git.root().to_path_buf(),
            units: repo.unit_refs(kind),
            queries,
            publishing: repo.publishing(kind),
            released: versions.to_vec(),
            work: None,
        })?;
        for (release, publication) in first.iter().zip(publications.units) {
            let (unit, version) = (&release.unit, &release.next);
            let registry = &publication.registry;
            if let Some(problem) = &publication.problem {
                sound = false;
                eprintln!(
                    "error: cannot tell whether {registry} holds `{unit}` {version}, its first \
                     release: {problem}\n  give this job the credentials that read the registry, \
                     or run it again once the registry answers"
                );
            } else if publication.published {
                sound = false;
                eprintln!(
                    "error: `{unit}` would be released at {version}, but {registry} holds that \
                     version already, from before this release, as when the unit had another \
                     name: `publish` never replaces a version, so it would announce changes that \
                     the published package does not have. To release them, {}",
                    way_above(repo, inspected, released, unit, version)
                );
            }
        }
    }
    Ok(sound)
}

/// What gives the release of `unit` a version above `version`, as the end
/// of a sentence. A changeset does, but for a first release, whose version
/// is the one its files declare, unless it takes that of its fixed group's
/// released members.
fn way_above(
    repo: &Repository,
    inspected: &Inspected,
    released: &[ReleaseInput],
    unit: &str,
    version: impl std::fmt::Display,
) -> String {
    let group = repo.units.group_of(unit);
    let first = released
        .iter()
        .filter(|release| {
            release.unit == unit || group.is_some_and(|group| group.members.contains(&release.unit))
        })
        .all(|release| release.current.is_none());
    match inspected.declared_in_files(unit).filter(|_| first) {
        Some(declared) => {
            let lock = match repo.units.get(unit).map(|unit| unit.adapter) {
                Some(AdapterKind::Cargo) => "; Cargo.lock has to follow",
                _ => "",
            };
            format!(
                "raise the version that {} has on the default branch above {version}: the first \
                 release of a unit is the version its files declare, whatever its changesets \
                 say{lock}",
                declared.location
            )
        }
        None => format!("add a changeset that leads to a version above {version}"),
    }
}

/// The releases of the units of `kind` among `releases`, as its requests
/// name them.
fn queries(
    repo: &Repository,
    kind: AdapterKind,
    releases: &[ReleaseInput],
) -> Result<Vec<VersionQuery>> {
    let units = repo.unit_refs(kind);
    releases
        .iter()
        .filter(|release| release.adapter == kind)
        .map(|release| {
            let unit = units
                .iter()
                .find(|unit| unit.name == release.unit)
                .with_context(|| format!("the released unit {} is not configured", release.unit))?;
            Ok(VersionQuery {
                unit: unit.clone(),
                version: release.next.clone(),
            })
        })
        .collect()
}

/// The releases a merge request makes: the units whose manifest entry it
/// changes against the target, other than to a seeded one, in the order of
/// the units.
pub fn released(units: &Units, target: &Manifest, head: &Manifest) -> Vec<ReleaseInput> {
    units
        .iter()
        .filter_map(|unit| {
            let entry = head.get(&unit.name).filter(|entry| entry.tag.is_some())?;
            let before = target.get(&unit.name);
            (before != Some(entry)).then(|| ReleaseInput {
                unit: unit.name.clone(),
                adapter: unit.adapter,
                current: before.map(|before| before.version.to_string()),
                next: entry.version.to_string(),
            })
        })
        .collect()
}

/// The pending changesets that name released units with a bump, each with
/// those units.
pub fn stale(pending: &[Changeset], released: &[ReleaseInput]) -> BTreeMap<String, Vec<String>> {
    let mut stale = BTreeMap::new();
    for changeset in pending {
        let units: Vec<String> = changeset
            .releases
            .iter()
            .filter(|(_, bump)| bump.parse::<Bump>() != Ok(Bump::None))
            .filter(|(unit, _)| released.iter().any(|release| &release.unit == *unit))
            .map(|(unit, _)| unit.clone())
            .collect();
        if !units.is_empty() {
            stale.insert(changeset.file.clone(), units);
        }
    }
    stale
}
