//! `init`: adopt cutwater. It creates `.cutwater/config.toml`, turning on
//! the discovery of every ecosystem it finds and importing the settings of
//! Changesets, and seeds the version manifest with each unit's version
//! that its registry holds. In a repository that is set up, `--unit` adds
//! units that no registry takes, whose releases the project's tags tell.

use std::collections::BTreeMap;
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use serde::Deserialize;

use crate::adapter::{
    AdapterKind, DiscoverRequest, InspectRequest, PublishedRequest, UnitRef, UnitVersion,
    VersionQuery,
};
use crate::changeset::CHANGESET_DIR;
use crate::cli::InitArgs;
use crate::commands::{Repository, quoted};
use crate::config::{CONFIG_FILE, Config};
use crate::git::Git;
use crate::manifest::{self, MANIFEST_FILE, Manifest};
use crate::units::{self, TagPlace, Units, Unstated};

const CHANGESETS_CONFIG: &str = ".changeset/config.json";

/// The settings of `.changeset/config.json` that `init` imports or refuses.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChangesetsConfig {
    #[serde(default)]
    fixed: Vec<Vec<String>>,
    #[serde(default)]
    linked: Vec<Vec<String>>,
    #[serde(default)]
    ignore: Vec<String>,
    base_branch: Option<String>,
    /// The settings `init` does not carry over, by name.
    #[serde(skip)]
    others: Vec<String>,
}

/// The settings of `.changeset/config.json` that `init` reads; any other
/// but the schema reference is named as not carried over.
const CHANGESETS_IMPORTED: [&str; 5] = ["fixed", "linked", "ignore", "baseBranch", "$schema"];

/// What `init` writes into the configuration.
struct Settings<'a> {
    default_branch: Option<&'a str>,
    discovered: &'a BTreeMap<AdapterKind, Vec<String>>,
    excluded: &'a [String],
    /// The tag template of each adapter's units.
    adapter_tags: &'a BTreeMap<AdapterKind, &'static str>,
    /// The units tagged `v<version>`, with that template of their own.
    unit_tags: &'a [(String, &'static str)],
    groups: &'a [(String, Vec<String>, String)],
}

pub fn run(args: &InitArgs) -> Result<ExitCode> {
    let cwd = std::env::current_dir().context("cannot read the current directory")?;
    let git = Git::discover(&cwd)?;
    let root = git.root().to_path_buf();
    if root.join(CONFIG_FILE).exists() {
        if args.units.is_empty() {
            bail!(
                "{CONFIG_FILE} already exists, so this repository is set up for cutwater \
                 already; `cutwater init --unit <name>` adds a unit that no registry takes"
            );
        }
        return add(git, args);
    }
    if let Some(name) = args.units.first() {
        bail!(
            "`--unit {name}` adds a unit to a repository that is set up, but {CONFIG_FILE} is \
             missing; list the unit there first, or run `cutwater init` without `--unit`"
        );
    }
    let changesets = read_changesets_config(&root)?;

    let mut discovered: BTreeMap<AdapterKind, Vec<String>> = BTreeMap::new();
    for kind in AdapterKind::ALL {
        let discovery = kind
            .adapter()
            .discover(&DiscoverRequest { root: root.clone() })?;
        if !discovery.units.is_empty() {
            discovered.insert(
                kind,
                discovery.units.into_iter().map(|unit| unit.name).collect(),
            );
        }
    }
    if discovered.is_empty() {
        bail!(
            "found no publishable npm package, Cargo crate or Maven unit; list the repository's \
             units in {CONFIG_FILE} by hand, and add those that no registry takes with \
             `cutwater init --unit <name>`"
        );
    }

    let mut notes = Vec::new();
    let mut excluded = Vec::new();
    let mut groups: Vec<(String, Vec<String>, String)> = Vec::new();
    if let Some(changesets) = &changesets {
        let npm = discovered
            .get(&AdapterKind::Npm)
            .cloned()
            .unwrap_or_default();
        let ignore = glob_set(&changesets.ignore)?;
        excluded = npm
            .iter()
            .filter(|name| ignore.is_match(name.as_str()))
            .cloned()
            .collect();
        for patterns in &changesets.fixed {
            // The members in the order of the group's patterns; the first
            // names the group.
            let mut members: Vec<String> = Vec::new();
            for pattern in patterns {
                let set = glob_set(std::slice::from_ref(pattern))?;
                let mut matched: Vec<&String> = npm
                    .iter()
                    .filter(|name| set.is_match(name.as_str()) && !excluded.contains(name))
                    .filter(|name| !members.contains(name))
                    .collect();
                matched.sort();
                members.extend(matched.into_iter().cloned());
            }
            if members.len() < 2 {
                notes.push(format!(
                    "The fixed group [{}] of {CHANGESETS_CONFIG} has fewer than two publishable \
                     packages, so it is not imported.",
                    patterns.join(", ")
                ));
                continue;
            }
            groups.push((members[0].clone(), members, "{group}@{version}".to_string()));
        }
    }
    let imported_groups = groups.len();
    let count = discovered.values().map(Vec::len).sum::<usize>() - excluded.len();
    // Each adapter's units are tagged as several units are, by the tool's
    // template or, for the npm units of a repository on Changesets, by
    // its `<name>@<version>`. A unit tagged `v<version>`, as the
    // repository's only unit or as the package of a repository on
    // Changesets without workspaces, gets that tag of its own, so that a
    // unit added later does not change it.
    let mut adapter_tags = BTreeMap::new();
    for kind in discovered.keys() {
        let tag = match (kind, &changesets) {
            (AdapterKind::Npm, Some(_)) => "{unit}@{version}",
            _ => units::unit_template(false),
        };
        adapter_tags.insert(*kind, tag);
    }
    let single_package = changesets.is_some() && !is_npm_workspace(&root)?;
    let unit_tags: Vec<(String, &str)> = discovered
        .iter()
        .flat_map(|(kind, names)| names.iter().map(move |name| (*kind, name)))
        .filter(|(_, name)| !excluded.contains(name))
        .filter(|(kind, _)| match (kind, &changesets) {
            (AdapterKind::Npm, Some(_)) => single_package,
            _ => count == 1,
        })
        .map(|(_, name)| (name.clone(), units::unit_template(true)))
        .collect();
    let default_branch = changesets
        .as_ref()
        .and_then(|changesets| changesets.base_branch.as_deref());
    let mut settings = Settings {
        default_branch,
        discovered: &discovered,
        excluded: &excluded,
        adapter_tags: &adapter_tags,
        unit_tags: &unit_tags,
        groups: &[],
    };

    // Units that share the place their version is written in, such as
    // crates inheriting `workspace.package.version`, become a fixed group.
    let text = render_config(&settings);
    let config = Config::parse(&text)?;
    let units = Units::resolve(&root, &config)?;
    let repo = Repository {
        git: git.clone(),
        config,
        units,
    };
    let inspected = repo.inspect()?;
    let mut sharing: BTreeMap<_, Vec<String>> = BTreeMap::new();
    for (name, declared) in &inspected.declared {
        sharing
            .entry(declared.location.clone())
            .or_default()
            .push(name.clone());
    }
    for (location, members) in sharing {
        if members.len() < 2 {
            continue;
        }
        let name = if groups.iter().any(|(group, _, _)| group == "workspace") {
            members[0].clone()
        } else {
            "workspace".to_string()
        };
        notes.push(format!(
            "Units {} share their version, written in {location}, so they form the fixed group \
             `{name}`.",
            quoted(&members)
        ));
        let tag = units::group_template(members.len() == count);
        groups.push((name, members, tag.to_string()));
    }

    settings.groups = &groups;
    let text = render_config(&settings);
    let config = Config::parse(&text)?;
    let units = Units::resolve(&root, &config)?;
    let names = quoted(units.iter().map(|unit| &unit.name));
    for (option, named) in [("--new", &args.new), ("--published", &args.published)] {
        if let Some(name) = named.iter().find(|name| units.get(name).is_none()) {
            bail!(
                "`{option}` names `{name}`, which is not a unit of this repository; its units \
                 are {names}"
            );
        }
    }
    if let Some(name) = args.new.iter().find(|name| args.published.contains(name)) {
        bail!("`--new` and `--published` both name `{name}`; a unit is one or the other");
    }
    // Units whose files lead to their next release, as a Maven snapshot
    // does, hold no released version to vouch for.
    if let Some(name) = args
        .published
        .iter()
        .find(|name| !inspected.declared[name.as_str()].holds_release)
    {
        let declared = &inspected.declared[name.as_str()];
        bail!(
            "`--published` names `{name}`, whose files hold no released version: {} has {}, \
             which leads to the next release; `init` takes its released version from its \
             registry",
            declared.location,
            declared.version
        );
    }

    // What adoption changes in the units' files, such as Maven producer
    // properties, and what it refuses.
    let mut adoption = Vec::new();
    let mut refused = Vec::new();
    for kind in AdapterKind::ALL {
        let refs = repo.unit_refs(kind);
        if refs.is_empty() {
            continue;
        }
        let adopted = kind.adapter().adopt(&InspectRequest {
            root: root.clone(),
            units: refs,
            released: Vec::new(),
        })?;
        adoption.extend(adopted.files);
        refused.extend(
            adopted
                .problems
                .into_iter()
                .map(|problem| problem.to_string()),
        );
    }
    if !refused.is_empty() {
        bail!(
            "these units' files break the rules of their adapters, which `init` cannot fix:\n  {}",
            refused.join("\n  ")
        );
    }

    let seed = |manifest: &mut Manifest, unit: &str, version: semver::Version| {
        manifest
            .units
            .insert(unit.to_string(), manifest::Entry::seeded(version));
    };
    let declared_version = |unit: &str| -> Result<semver::Version> {
        let declared = &inspected.declared[unit];
        semver::Version::parse(&declared.version).with_context(|| {
            format!(
                "{}: the version of unit `{unit}`, `{}`",
                declared.location, declared.version
            )
        })
    };
    // A unit is seeded only with a version its registry lists, or that
    // `--published` vouches for: an unreachable, replaced or denying
    // registry looks like one without the package.
    let mut manifest = Manifest::default();
    for unit in &args.published {
        seed(&mut manifest, unit, declared_version(unit)?);
    }
    let mut problems = Vec::new();
    for kind in AdapterKind::ALL {
        let mut queries = Vec::new();
        for unit in units.iter().filter(|unit| {
            unit.adapter == kind
                && !args.new.contains(&unit.name)
                && !args.published.contains(&unit.name)
        }) {
            let declared = declared_version(&unit.name)?;
            // A snapshot asks whether its release exists already.
            let version = if inspected.declared[&unit.name].holds_release {
                declared
            } else {
                semver::Version::new(declared.major, declared.minor, declared.patch)
            };
            queries.push(VersionQuery {
                unit: UnitRef {
                    name: unit.name.clone(),
                    path: unit.path.clone(),
                },
                version: version.to_string(),
            });
        }
        if queries.is_empty() {
            continue;
        }
        let publications = kind.adapter().published(&PublishedRequest {
            root: root.clone(),
            units: repo.unit_refs(kind),
            queries,
            publishing: repo.publishing(kind),
            released: Vec::new(),
            work: None,
        })?;
        for publication in publications.units {
            let unit = &publication.unit;
            let declared = &inspected.declared[unit];
            let registry = &publication.registry;
            let version = &declared.version;
            if !declared.holds_release {
                let next = declared_version(unit)?;
                let next = semver::Version::new(next.major, next.minor, next.patch);
                let highest = publication
                    .highest
                    .as_deref()
                    .and_then(|highest| semver::Version::parse(highest).ok());
                match (&publication.problem, publication.published, highest) {
                    (Some(problem), _, _) => problems.push(format!(
                        "unit `{unit}`: {registry} could not be asked: {problem}\n  Fix the tool, \
                         the network or the configuration and run `cutwater init` again; if no \
                         version of it was ever released, `--new {unit}` declares it new."
                    )),
                    (None, true, _) => problems.push(format!(
                        "unit `{unit}`: {registry} holds {next}, the release that {version} in {} \
                         leads to; set it to the snapshot of a later version, such as {}, and \
                         run `cutwater init` again.",
                        declared.location,
                        snapshot_after(&next)
                    )),
                    (None, false, Some(highest)) if highest >= next => problems.push(format!(
                        "unit `{unit}`: {registry} holds {highest}, which is not below {next}, \
                         the release that {version} in {} leads to; set it to the snapshot of a \
                         later version, such as {}, and run `cutwater init` again.",
                        declared.location,
                        snapshot_after(&highest)
                    )),
                    (None, false, Some(highest)) => seed(&mut manifest, unit, highest),
                    // An unreachable, replaced or denying repository looks
                    // like one without the unit.
                    (None, false, None) => problems.push(format!(
                        "unit `{unit}`: {registry} holds no final version of it. Pass `--new \
                         {unit}` if it was never released."
                    )),
                }
                continue;
            }
            if publication.published {
                seed(&mut manifest, unit, declared_version(unit)?);
                continue;
            }
            let unlisted = if kind == AdapterKind::Cargo {
                "not listed, as a yanked version is"
            } else {
                "not listed"
            };
            problems.push(match (&publication.problem, &publication.highest) {
                // The tool did not answer, so nothing says whether the unit
                // was published.
                (Some(problem), _) => format!(
                    "unit `{unit}`: {registry} could not be asked: {problem}\n  Fix the tool, \
                     the network or the configuration and run `cutwater init` again; if \
                     {version} is published, `--published {unit}` seeds it without asking."
                ),
                (None, Some(highest)) => format!(
                    "unit `{unit}`: {registry} does not list {version}, the version it declares \
                     in {}; the highest version it lists is {highest}. Pass `--published \
                     {unit}` if {version} is published but {unlisted}.",
                    declared.location
                ),
                (None, None) => format!(
                    "unit `{unit}`: {registry} lists no version of it. Pass `--new {unit}` if it \
                     was never published, or `--published {unit}` if {version} is published but \
                     {unlisted}."
                ),
            });
        }
    }
    if !problems.is_empty() {
        bail!("{}", problems.join("\n"));
    }

    std::fs::create_dir_all(root.join(".cutwater")).context("cannot create .cutwater/")?;
    std::fs::write(root.join(CONFIG_FILE), &text)
        .with_context(|| format!("cannot write {CONFIG_FILE}"))?;
    std::fs::write(root.join(MANIFEST_FILE), manifest.render())
        .with_context(|| format!("cannot write {MANIFEST_FILE}"))?;
    for file in &adoption {
        std::fs::write(root.join(&file.path), &file.content)
            .with_context(|| format!("cannot write {}", file.path))?;
    }

    if manifest.units.is_empty() {
        crate::outln!("Created {CONFIG_FILE} and {MANIFEST_FILE}.")?;
    } else {
        crate::outln!(
            "Created {CONFIG_FILE} and {MANIFEST_FILE}, with the released versions as seeded:"
        )?;
        for (name, entry) in &manifest.units {
            crate::outln!("  {name} {}", entry.version)?;
        }
    }
    if !args.new.is_empty() {
        crate::outln!(
            "New, without a release yet: {}. Their first release is the version their files \
             declare.",
            args.new.join(", ")
        )?;
    }
    if !adoption.is_empty() {
        crate::outln!(
            "Set the version properties of dependents to their producers' revisions in: {}.",
            adoption
                .iter()
                .map(|file| file.path.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )?;
    }
    if let Some(changesets) = &changesets {
        let mut imported = Vec::new();
        if imported_groups > 0 {
            let names = groups[..imported_groups].iter().map(|(name, _, _)| name);
            imported.push(format!("the fixed groups {}", quoted(names)));
        }
        if !excluded.is_empty() {
            imported.push(format!("the ignored packages {}", quoted(&excluded)));
        }
        if let Some(branch) = default_branch {
            imported.push(format!("the base branch `{branch}`"));
        }
        if imported.is_empty() {
            crate::outln!("{CHANGESETS_CONFIG} sets nothing cutwater imports.")?;
        } else {
            crate::outln!(
                "Imported from {CHANGESETS_CONFIG}: {}.",
                imported.join(", ")
            )?;
        }
        if let Some(tag) = adapter_tags.get(&AdapterKind::Npm) {
            match unit_tags
                .iter()
                .find(|(name, _)| discovered[&AdapterKind::Npm].contains(name))
            {
                Some((name, own)) if single_package => crate::outln!(
                    "Kept the tag format of Changesets: `{own}` for `{name}`, and `{tag}` for \
                     npm units added later."
                )?,
                _ => {
                    crate::outln!("Kept the tag format of Changesets for the npm units, `{tag}`.")?
                }
            }
        }
        crate::outln!("Pending changesets stay in {CHANGESET_DIR}/.")?;
        if !changesets.others.is_empty() {
            eprintln!(
                "warning: {CHANGESETS_CONFIG}: {} not carried over; cutwater has no such \
                 settings",
                quoted(&changesets.others)
                    + if changesets.others.len() == 1 {
                        " is"
                    } else {
                        " are"
                    }
            );
        }
    }
    for note in notes {
        crate::outln!("{note}")?;
    }
    Ok(ExitCode::SUCCESS)
}

/// The project's tags that may be a unit's: all but the channels', which
/// a unit's tag template may match as prereleases.
pub fn unit_tags(repo: &Repository) -> Result<BTreeMap<String, String>> {
    let mut tags = repo.git.project_tags()?;
    tags.retain(|tag, _| !repo.config.is_channel_tag(tag));
    Ok(tags)
}

/// What the project's tags say of the releases of a unit that no registry
/// takes: they are its registry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagHistory {
    /// How the unit's tags look, as `kvm-v{version}`.
    pub tags: String,
    /// The highest version a tag of that form names as released: a final
    /// version, as a prerelease leads to a release that may never have
    /// come.
    pub highest: Option<semver::Version>,
    /// The prereleases above it that tags of that form name, in order.
    pub prereleases: Vec<semver::Version>,
}

impl TagHistory {
    /// The history of `unit` among the tags `existing`, by the template of
    /// its releases; `None` for a unit that is not configured.
    pub fn of(units: &Units, unit: &str, existing: &BTreeMap<String, String>) -> Option<Self> {
        let (template, owner) = units.tag_of(unit)?;
        let mut versions: Vec<semver::Version> = existing
            .keys()
            .filter_map(|tag| template.version_of(owner, tag))
            .collect();
        versions.sort();
        let highest = versions
            .iter()
            .rev()
            .find(|version| version.pre.is_empty())
            .cloned();
        let prereleases = versions
            .into_iter()
            .filter(|version| !version.pre.is_empty() && Some(version) > highest.as_ref())
            .collect();
        Some(TagHistory {
            tags: template.resolve(owner),
            highest,
            prereleases,
        })
    }

    /// The prereleases the tags name above the highest release, as a
    /// list, with what follows from leaving them out; empty without any.
    pub fn left_out(&self) -> String {
        if self.prereleases.is_empty() {
            return String::new();
        }
        let named: Vec<String> = self.prereleases.iter().map(ToString::to_string).collect();
        let (plural, is, it) = if named.len() == 1 {
            ("", "is", "it")
        } else {
            ("s", "are", "them")
        };
        format!(
            "; the tags also name the prerelease{plural} {}, which {is} not recorded: no \
             release followed {it}, and the next one is counted from the recorded version",
            named.join(", ")
        )
    }

    /// The version to record for the unit as released already, when it is
    /// added: the highest final version its tags name. A unit whose files
    /// hold no version, which `declared` then lacks, starts from 0.0.0
    /// where no tag names one; a unit whose files declare a version above
    /// every tagged release is new and gets no entry, as its first release
    /// is that version.
    /// Refuses files that declare a version below a tag.
    pub fn first_entry(
        &self,
        unit: &str,
        declared: Option<&UnitVersion>,
    ) -> Result<Option<semver::Version>, String> {
        let Some(declared) = declared else {
            let highest = self.highest.clone();
            return Ok(Some(highest.unwrap_or(semver::Version::new(0, 0, 0))));
        };
        let version = semver::Version::parse(&declared.version).map_err(|err| {
            format!(
                "{}: the version of unit `{unit}`, `{}`: {err}",
                declared.location, declared.version
            )
        })?;
        match &self.highest {
            Some(highest) if *highest > version => Err(format!(
                "unit `{unit}`: the project's tags `{}` name {highest} as released, but {} \
                 declares {version}; set it to {highest}, from which a changeset leads to the \
                 next release",
                self.tags, declared.location
            )),
            Some(highest) if *highest == version => Ok(Some(version)),
            // The files hold the released version, a prerelease too.
            _ if self.prereleases.contains(&version) => Ok(Some(version)),
            _ => Ok(None),
        }
    }
}

/// Adds the units `--unit` names to a repository that is set up. No
/// registry takes them, so the project's tags tell what was released: each
/// unit's tag template is written into the configuration, unless one is
/// stated, and the manifest gets the highest version the tags name, as
/// released already.
fn add(git: Git, args: &InitArgs) -> Result<ExitCode> {
    let config = Config::load(git.root())?;
    let text = std::fs::read_to_string(git.root().join(CONFIG_FILE))
        .with_context(|| format!("cannot read {CONFIG_FILE}"))?;
    let mut stated: toml_edit::DocumentMut = text
        .parse()
        .map_err(|err| anyhow::anyhow!("{CONFIG_FILE}: {err}"))?;
    for unstated in Units::unstated(git.root(), &config)? {
        state_tag(&mut stated, &unstated, &config, &args.units)?;
    }
    let stated = stated.to_string();
    let repo = Repository::with(git, Config::parse(&stated)?)?;
    let root = repo.git.root();
    let inspected = repo.inspect()?;
    let mut manifest = Manifest::load(root)?;
    if let Some(name) = args.published.first() {
        bail!(
            "`--published {name}` vouches for a version a registry does not list, but `--unit` \
             adds units that no registry takes: the project's tags tell their releases"
        );
    }
    if let Some(name) = args.new.iter().find(|name| !args.units.contains(name)) {
        bail!("`--new` names `{name}`, which `--unit` does not; name it with `--unit {name}` too");
    }
    for name in &args.units {
        if repo.units.get(name).is_none() {
            bail!(
                "`--unit` names `{name}`, which is not a unit of this repository; list it in \
                 {CONFIG_FILE} first, with its `path` and `adapter`. Its units are {}",
                quoted(repo.units.iter().map(|unit| &unit.name))
            );
        }
        if !inspected.no_registry.contains(name) {
            bail!(
                "`--unit` names `{name}`, which has a registry: its registry tells what was \
                 released, so it needs no adding, and its first release is the version its \
                 files declare"
            );
        }
        if let Some(entry) = manifest.get(name) {
            bail!(
                "unit `{name}` is added already: {MANIFEST_FILE} records it at {}",
                entry.version
            );
        }
    }

    let existing = unit_tags(&repo)?;
    let mut problems = Vec::new();
    let mut said = Vec::new();
    for name in &args.units {
        let history = TagHistory::of(&repo.units, name, &existing)
            .with_context(|| format!("the unit {name} has no tag template"))?;
        let tags = &history.tags;
        let new = args.new.contains(name);
        let recorded = history.first_entry(name, inspected.declared_in_files(name));
        // A prerelease counts as released only where the unit's files
        // declare it.
        let released = match &recorded {
            Ok(Some(version)) if !version.pre.is_empty() => Some(version),
            _ => history.highest.as_ref(),
        };
        match (released, new, &recorded) {
            (None, false, Err(problem)) => {
                problems.push(problem.clone());
                continue;
            }
            (None, false, _) if !history.prereleases.is_empty() => {
                problems.push(format!(
                    "unit `{name}`: the project's tags `{tags}` name no release, only the \
                     prerelease{} {}. Pass `--new {name}` if no release of it was made: its \
                     first release is then counted without {}",
                    if history.prereleases.len() == 1 {
                        ""
                    } else {
                        "s"
                    },
                    history
                        .prereleases
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(", "),
                    if history.prereleases.len() == 1 {
                        "it"
                    } else {
                        "them"
                    },
                ));
                continue;
            }
            // A template that fits none of the unit's tags looks like a
            // unit that was never released.
            (None, false, _) => {
                problems.push(format!(
                    "unit `{name}`: no tag of the project has the form `{tags}`. Pass `--new \
                     {name}` if it was never released; if it was, state the form of its tags \
                     as `tag` in {CONFIG_FILE}, such as `tag = \"v{{version}}\"`"
                ));
                continue;
            }
            (Some(highest), true, _) => {
                problems.push(format!(
                    "unit `{name}`: `--new` says it was never released, but the project's tags \
                     `{tags}` name {highest}; leave `--new {name}` out to record that version, \
                     or state the form of its own tags as `tag` in {CONFIG_FILE}"
                ));
                continue;
            }
            _ => {}
        }
        let recorded = match recorded {
            Ok(recorded) => recorded,
            Err(problem) => {
                problems.push(problem);
                continue;
            }
        };
        let left_out = history.left_out();
        said.push(match &recorded {
            Some(version) if !version.pre.is_empty() => format!(
                "`{name}` {version}, the prerelease its files declare, which a tag `{tags}` \
                 names, as released already"
            ),
            Some(version) if history.highest.is_some() => format!(
                "`{name}` {version}, the highest {}version the tags `{tags}` name, as released \
                 already{left_out}",
                if left_out.is_empty() { "" } else { "final " }
            ),
            Some(version) => format!(
                "`{name}` {version}, as never released: no tag of the form `{tags}` names a \
                 release, and its first release is what its changesets lead to from \
                 there{left_out}"
            ),
            None => format!(
                "`{name}` without a manifest entry: no tag of the form `{tags}` names the \
                 version its files declare, which is its first release{left_out}"
            ),
        });
        if let Some(version) = recorded {
            manifest
                .units
                .insert(name.clone(), manifest::Entry::seeded(version));
        }
    }
    if !problems.is_empty() {
        bail!("{}", problems.join("\n"));
    }

    if stated != text {
        std::fs::write(root.join(CONFIG_FILE), stated)
            .with_context(|| format!("cannot write {CONFIG_FILE}"))?;
    }
    if args.units.iter().any(|name| manifest.get(name).is_some()) {
        std::fs::write(root.join(MANIFEST_FILE), manifest.render())
            .with_context(|| format!("cannot write {MANIFEST_FILE}"))?;
    }
    crate::outln!("Added:")?;
    for line in said {
        crate::outln!("  {line}")?;
    }
    Ok(ExitCode::SUCCESS)
}

/// Writes the tag template `unstated` into the `[[unit]]` or `[[group]]`
/// entry of the configuration where it belongs, keeping the rest of the
/// file as it is, when it names the tags of one of `units`.
fn state_tag(
    stated: &mut toml_edit::DocumentMut,
    unstated: &Unstated,
    config: &Config,
    units: &[String],
) -> Result<()> {
    let (tables, name) = match &unstated.place {
        TagPlace::Unit(unit) if units.contains(unit) => ("unit", unit),
        TagPlace::Group(group)
            if config.groups.iter().any(|settings| {
                settings.name.get_ref() == group
                    && settings.units.iter().any(|member| units.contains(member))
            }) =>
        {
            ("group", group)
        }
        _ => return Ok(()),
    };
    let entry = stated
        .get_mut(tables)
        .and_then(toml_edit::Item::as_array_of_tables_mut)
        .and_then(|entries| {
            entries
                .iter_mut()
                .find(|entry| entry.get("name").and_then(toml_edit::Item::as_str) == Some(name))
        })
        .with_context(|| {
            format!(
                "{CONFIG_FILE} has no `[[{tables}]]` entry named `{name}` to write the tag \
                 template into; add `tag = \"{}\"` to the entry of `{name}`",
                unstated.template
            )
        })?;
    entry.insert("tag", toml_edit::value(unstated.template));
    Ok(())
}

/// The snapshot of the patch release after `version`.
fn snapshot_after(version: &semver::Version) -> String {
    format!(
        "{}.{}.{}-SNAPSHOT",
        version.major,
        version.minor,
        version.patch + 1
    )
}

/// The Changesets configuration, `None` without one. Refuses what
/// cutwater cannot take over: prerelease mode and linked groups.
fn read_changesets_config(root: &std::path::Path) -> Result<Option<ChangesetsConfig>> {
    for path in [".changeset/pre.json", ".changeset/pre"] {
        if root.join(path).exists() {
            bail!(
                "{path} exists: Changesets is in prerelease mode. Leave it first, with \
                 `changeset pre exit` and `changeset version`, and run `cutwater init` once \
                 that has landed"
            );
        }
    }
    let path = root.join(CHANGESETS_CONFIG);
    if !path.is_file() {
        return Ok(None);
    }
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("cannot read {CHANGESETS_CONFIG}"))?;
    let invalid = || format!("{CHANGESETS_CONFIG} is not a Changesets configuration");
    let value: serde_json::Value = serde_json::from_str(&text).with_context(invalid)?;
    let others: Vec<String> = value
        .as_object()
        .map(|object| {
            object
                .keys()
                .filter(|key| !CHANGESETS_IMPORTED.contains(&key.as_str()))
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    let mut config: ChangesetsConfig = serde_json::from_value(value).with_context(invalid)?;
    config.others = others;
    if config.linked.iter().any(|group| !group.is_empty()) {
        bail!(
            "{CHANGESETS_CONFIG} declares `linked` groups, which cutwater does not support; \
             remove them, or turn them into `fixed` groups, before running `cutwater init`"
        );
    }
    Ok(Some(config))
}

/// Package names and patterns, as Changesets matches them: `*` stays
/// within a scope.
fn glob_set(patterns: &[String]) -> Result<GlobSet> {
    let mut set = GlobSetBuilder::new();
    for pattern in patterns {
        set.add(
            GlobBuilder::new(pattern)
                .literal_separator(true)
                .build()
                .with_context(|| format!("{CHANGESETS_CONFIG}: invalid pattern `{pattern}`"))?,
        );
    }
    set.build()
        .with_context(|| format!("{CHANGESETS_CONFIG}: invalid patterns"))
}

/// Whether the repository's npm packages form a workspace, as Changesets
/// tells: a pnpm workspace, or `workspaces` in the root `package.json`.
fn is_npm_workspace(root: &std::path::Path) -> Result<bool> {
    if root.join("pnpm-workspace.yaml").is_file() {
        return Ok(true);
    }
    let text =
        std::fs::read_to_string(root.join("package.json")).context("cannot read package.json")?;
    let manifest: serde_json::Value =
        serde_json::from_str(&text).context("package.json is not JSON")?;
    Ok(manifest.get("workspaces").is_some())
}

fn render_config(settings: &Settings) -> String {
    let Settings {
        default_branch,
        discovered,
        excluded,
        adapter_tags,
        unit_tags,
        groups,
    } = settings;
    let value = |text: &str| toml_edit::Value::from(text).to_string();
    let list = |items: &[String]| {
        let items: Vec<String> = items.iter().map(|item| value(item)).collect();
        format!("[{}]", items.join(", "))
    };
    let mut text = String::from(
        "# The settings of cutwater. Its JSON Schema, schema/config.schema.json in the\n\
         # cutwater repository, describes them.\n",
    );
    if let Some(branch) = default_branch {
        text.push_str(&format!("default-branch = {}\n", value(branch)));
    }
    for kind in discovered.keys() {
        text.push_str(&format!("\n[{kind}]\ndiscover = true\n"));
        if *kind == AdapterKind::Npm && !excluded.is_empty() {
            text.push_str(&format!("exclude = {}\n", list(excluded)));
        }
        if let Some(tag) = adapter_tags.get(kind) {
            text.push_str(&format!("tag = {}\n", value(tag)));
        }
    }
    for (name, tag) in unit_tags.iter() {
        text.push_str(&format!(
            "\n[[unit]]\nname = {}\ntag = {}\n",
            value(name),
            value(tag)
        ));
    }
    for (name, members, tag) in groups.iter() {
        text.push_str(&format!(
            "\n[[group]]\nname = {}\nunits = {}\n",
            value(name),
            list(members)
        ));
        text.push_str(&format!("tag = {}\n", value(tag)));
    }
    text
}
