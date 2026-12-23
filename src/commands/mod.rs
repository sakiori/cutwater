//! The subcommands.

pub mod add;
mod base;
pub mod channel;
pub mod check;
pub mod goal;
pub mod init;
pub mod mr;
pub mod pre;
pub mod publish;
pub mod released;
pub mod status;
pub mod version;

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result};
use semver::Version;

use crate::adapter::{
    AcceptsRequest, AdapterKind, Edge, InspectRequest, PackageProblem, Publishing, UnitRef,
    UnitVersion, VersionWrite,
};
use crate::changeset::{self, Changeset};
use crate::checks::{self, PlanInput, UnitInput};
use crate::config::{CheckStep, Config};
use crate::git::Git;
use crate::manifest::Manifest;
use crate::plan::{self, Plan};
use crate::prerelease::PreState;
use crate::units::Units;

/// `names` as a list, each in backquotes.
fn quoted<T: AsRef<str>>(names: impl IntoIterator<Item = T>) -> String {
    names
        .into_iter()
        .map(|name| format!("`{}`", name.as_ref()))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The value of an environment variable that is set and not empty.
fn variable(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

/// What GitLab CI says of the pipeline this run is in.
struct CiPipeline {
    /// What started the pipeline; a job that is run again keeps it.
    source: Option<String>,
    /// The branch of a branch pipeline.
    branch: Option<String>,
    /// The commit the pipeline is of, whatever its jobs check out.
    commit: Option<String>,
}

impl CiPipeline {
    /// `None` outside GitLab CI.
    fn current() -> Option<CiPipeline> {
        variable("GITLAB_CI")?;
        Some(CiPipeline {
            source: variable("CI_PIPELINE_SOURCE"),
            branch: variable("CI_COMMIT_BRANCH"),
            commit: variable("CI_COMMIT_SHA"),
        })
    }
}

/// Refuses to run `command` in a GitLab CI pipeline of anything but the
/// default branch.
pub fn check_pipeline(command: &str, default_branch: &str) -> Result<()> {
    let Some(pipeline) = CiPipeline::current() else {
        return Ok(());
    };
    match pipeline.branch {
        Some(branch) if branch == default_branch => Ok(()),
        Some(branch) => anyhow::bail!(
            "`{command}` runs in pipelines of the default branch `{default_branch}`, but this \
             pipeline is of `{branch}`"
        ),
        None => anyhow::bail!(
            "`{command}` runs in pipelines of the default branch `{default_branch}`, but this \
             pipeline is not a branch pipeline"
        ),
    }
}

/// Why this run does not release `head`, the commit at HEAD, also where it
/// is a release commit; `None` where it does. The one rule of `released` and
/// `publish`: in GitLab CI a commit is released by its own push pipeline of
/// the default branch alone, as the project's jobs build the files of a
/// release only there. Outside GitLab CI whoever runs the command decides.
fn why_not_releasing(default_branch: &str, head: &str) -> Option<String> {
    let CiPipeline {
        source,
        branch,
        commit,
    } = CiPipeline::current()?;
    let push = source.as_deref() == Some("push") && branch.as_deref() == Some(default_branch);
    let pipeline = match (source, branch, commit) {
        (_, _, Some(commit)) if push && commit == head => return None,
        (_, _, Some(commit)) if push => {
            format!("this is the push pipeline of {commit}, while {head} is checked out")
        }
        (_, _, None) if push => {
            "CI_COMMIT_SHA does not say which commit this pipeline is of".to_string()
        }
        (Some(source), Some(branch), _) => format!("this is a `{source}` pipeline of `{branch}`"),
        (Some(source), None, _) => format!("this is a `{source}` pipeline"),
        (None, _, _) => "CI_PIPELINE_SOURCE does not say what this pipeline is".to_string(),
    };
    Some(format!(
        "only the push pipeline of a commit of `{default_branch}` releases it, and {pipeline}"
    ))
}

/// The release branch that the CI component's rules assume, from its
/// `release-branch` input.
const COMPONENT_RELEASE_BRANCH_VARIABLE: &str = "CUTWATER_RELEASE_BRANCH";

/// Refuses a CI component whose `release-branch` input names another branch
/// than the configuration: its rules would run `check` instead of `goal` in
/// the release merge request's pipeline.
fn check_component_release_branch(config: &Config) -> Result<()> {
    let assumed = std::env::var(COMPONENT_RELEASE_BRANCH_VARIABLE).unwrap_or_default();
    if assumed.is_empty() || assumed == config.release_branch {
        return Ok(());
    }
    anyhow::bail!(
        "the CI component's `release-branch` input is `{assumed}` \
         ({COMPONENT_RELEASE_BRANCH_VARIABLE}), but {} sets `release-branch` to `{}`, so the \
         component would check the release merge request as any other; set both to the same \
         branch",
        crate::config::CONFIG_FILE,
        config.release_branch
    )
}

/// The repository the tool runs in, with its configuration and units.
pub struct Repository {
    pub git: Git,
    pub config: Config,
    pub units: Units,
}

/// What the adapters read from the units' files.
pub struct Inspected {
    /// The version each unit's files declare, by unit.
    pub declared: BTreeMap<String, UnitVersion>,
    /// The references to units.
    pub edges: Vec<Edge>,
    /// What the units' files break of their adapters' rules.
    pub problems: Vec<PackageProblem>,
    /// The units that no registry takes: their release is their tag, their
    /// GitLab release and their release assets.
    pub no_registry: BTreeSet<String>,
}

impl Inspected {
    /// The version the files of `unit` declare; `None` also for a unit
    /// whose files hold none, whose version the manifest alone holds.
    pub fn declared_in_files(&self, unit: &str) -> Option<&UnitVersion> {
        self.declared
            .get(unit)
            .filter(|declared| declared.location.file != crate::manifest::MANIFEST_FILE)
    }

    /// Prints what the units' files break of their adapters' rules; `true`
    /// when they break none.
    pub fn print_problems(&self) -> bool {
        if self.problems.is_empty() {
            return true;
        }
        eprintln!("error: these units' files break the rules of their adapters:");
        for problem in &self.problems {
            eprintln!("  {problem}");
        }
        false
    }
}

/// The plan of the working tree and what it rests on.
pub struct Planned {
    pub plan: Plan,
    pub changesets: Vec<Changeset>,
    /// The package name of each unit, by unit.
    pub packages: BTreeMap<String, String>,
    pub pre: Option<PreState>,
    pub manifest: Manifest,
}

impl Repository {
    /// The repository around the current directory.
    pub fn open() -> Result<Repository> {
        let cwd = std::env::current_dir().context("cannot read the current directory")?;
        Self::open_with(Git::discover(&cwd)?)
    }

    /// The repository of the working tree `git` is bound to.
    pub fn open_with(git: Git) -> Result<Repository> {
        let config = Config::load(git.root())?;
        Self::with(git, config)
    }

    /// The repository of the working tree `git` is bound to, with `config`
    /// in place of the settings it holds.
    pub fn with(git: Git, config: Config) -> Result<Repository> {
        check_component_release_branch(&config)?;
        let units = Units::resolve(git.root(), &config)?;
        Ok(Repository { git, config, units })
    }

    /// The units of one adapter, as its requests name them.
    pub fn unit_refs(&self, kind: AdapterKind) -> Vec<UnitRef> {
        self.units
            .iter()
            .filter(|unit| unit.adapter == kind)
            .map(|unit| UnitRef {
                name: unit.name.clone(),
                path: unit.path.clone(),
            })
            .collect()
    }

    /// What the configuration says of publishing one adapter's units.
    pub fn publishing(&self, kind: AdapterKind) -> Publishing {
        Publishing {
            token_variable: match kind {
                AdapterKind::Npm => self.config.npm.token_variable.clone(),
                AdapterKind::Cargo | AdapterKind::Maven | AdapterKind::None => None,
            },
            required_files: self
                .units
                .iter()
                .filter(|unit| unit.adapter == kind && !unit.required_files.is_empty())
                .map(|unit| (unit.name.clone(), unit.required_files.clone()))
                .collect(),
        }
    }

    /// The units' versions and the references to them, from every adapter
    /// that has units.
    pub fn inspect(&self) -> Result<Inspected> {
        let mut declared = BTreeMap::new();
        let mut edges = Vec::new();
        let mut problems = Vec::new();
        let mut no_registry = BTreeSet::new();
        let released: Vec<VersionWrite> = Manifest::load(self.git.root())?
            .units
            .iter()
            .map(|(unit, entry)| VersionWrite {
                unit: unit.clone(),
                version: entry.version.to_string(),
            })
            .collect();
        for kind in AdapterKind::ALL {
            let units = self.unit_refs(kind);
            if units.is_empty() {
                continue;
            }
            let inspection = kind.adapter().inspect(&InspectRequest {
                root: self.git.root().to_path_buf(),
                units,
                released: released.clone(),
            })?;
            for unit in inspection.units {
                declared.insert(unit.name.clone(), unit);
            }
            edges.extend(inspection.edges);
            problems.extend(inspection.problems);
            no_registry.extend(inspection.no_registry);
        }
        Ok(Inspected {
            declared,
            edges,
            problems,
            no_registry,
        })
    }

    /// The plan of the pending changesets of the working tree.
    pub fn plan(&self) -> Result<Planned> {
        let changesets = changeset::pending_in(self.git.root())?;
        changeset::validate(&changesets, &self.units)?;
        let inspected = self.inspect()?;
        self.plan_from(changesets, &inspected)
    }

    /// The plan of `changesets`, valid for the units, from the manifest and
    /// prerelease state of the working tree and what the adapters read.
    pub fn plan_from(&self, changesets: Vec<Changeset>, inspected: &Inspected) -> Result<Planned> {
        let root = self.git.root();
        let manifest = Manifest::load(root)?;
        let pre = PreState::load(root)?;
        let accepts =
            |kind: AdapterKind, range: &str, file: &str, version: &Version| -> Result<bool> {
                Ok(kind.adapter().accepts(&AcceptsRequest {
                    range: range.to_string(),
                    version: version.to_string(),
                    file: file.to_string(),
                })?)
            };
        let plan = plan::plan(
            &plan::Input {
                units: &self.units,
                manifest: &manifest,
                pre: pre.as_ref(),
                changesets: &changesets,
                declared: &inspected.declared,
                edges: &inspected.edges,
            },
            &accepts,
        )?;
        Ok(Planned {
            plan,
            changesets,
            packages: inspected
                .declared
                .iter()
                .map(|(unit, declared)| (unit.clone(), declared.package.clone()))
                .collect(),
            pre,
            manifest,
        })
    }

    /// Runs the repository checks the configuration names for `step` with
    /// the units and `plan` as their input; `true` when all passed, or none
    /// is configured.
    pub fn repository_checks(
        &self,
        step: CheckStep,
        manifest: &Manifest,
        inspected: &Inspected,
        plan: PlanInput,
    ) -> Result<bool> {
        let checks = checks::for_step(&self.config.checks, step);
        if checks.is_empty() {
            return Ok(true);
        }
        let units = self
            .units
            .iter()
            .map(|unit| UnitInput {
                name: unit.name.clone(),
                path: unit.path.clone(),
                adapter: unit.adapter,
                group: self
                    .units
                    .group_of(&unit.name)
                    .map(|group| group.name.clone()),
                released: manifest
                    .get(&unit.name)
                    .map(|entry| entry.version.to_string()),
                declared: inspected
                    .declared
                    .get(&unit.name)
                    .map(|declared| declared.version.clone()),
            })
            .collect();
        checks::run(
            self.git.root(),
            &checks,
            &checks::Input { step, units, plan },
        )
    }
}
