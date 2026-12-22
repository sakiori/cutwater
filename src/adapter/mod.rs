//! The internal interface of the ecosystem adapters. Every operation takes
//! and returns serializable values, so that a protocol for external adapters
//! can carry them unchanged.

mod cargo;
mod maven;
mod none;
mod npm;
mod pnpm;
mod walk;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The ecosystem adapter a unit belongs to.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum AdapterKind {
    /// npm packages: pnpm and npm workspaces, or a single `package.json`.
    Npm,
    /// Cargo crates: the members of a workspace, or a single crate.
    Cargo,
    /// Maven units: an aggregator POM whose version is `${revision}`, with
    /// the modules that share its version.
    Maven,
    /// No ecosystem: a unit whose files hold no version, such as a Go
    /// command-line tool. Its version lives in the version manifest alone,
    /// nothing publishes it, and its release is its tag, its GitLab release
    /// and its release assets.
    None,
}

impl AdapterKind {
    pub const ALL: [AdapterKind; 4] = [
        AdapterKind::Npm,
        AdapterKind::Cargo,
        AdapterKind::Maven,
        AdapterKind::None,
    ];

    pub fn name(self) -> &'static str {
        match self {
            AdapterKind::Npm => "npm",
            AdapterKind::Cargo => "cargo",
            AdapterKind::Maven => "maven",
            AdapterKind::None => "none",
        }
    }

    pub fn adapter(self) -> &'static dyn Adapter {
        match self {
            AdapterKind::Npm => &npm::Npm,
            AdapterKind::Cargo => &cargo::Cargo,
            AdapterKind::Maven => &maven::Maven,
            AdapterKind::None => &none::NoAdapter,
        }
    }
}

impl std::fmt::Display for AdapterKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

/// The request to find the units of a repository.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoverRequest {
    /// The repository's root directory.
    pub root: PathBuf,
}

/// The units an adapter found.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Discovery {
    pub units: Vec<DiscoveredUnit>,
}

/// A publishable package an adapter found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredUnit {
    /// The package's name in its ecosystem.
    pub name: String,
    /// The package's directory relative to the repository root, with `/`
    /// separators; `.` for the root itself.
    pub path: String,
}

/// An adapter's failure, naming the file it concerns.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("{file}: {message}")]
pub struct AdapterError {
    /// The file the failure concerns, relative to the repository root.
    pub file: String,
    pub message: String,
}

impl AdapterError {
    pub fn new(file: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            file: file.into(),
            message: message.into(),
        }
    }
}

/// A unit of the adapter, as the core knows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnitRef {
    /// The unit's name.
    pub name: String,
    /// The unit's directory relative to the repository root, with `/`
    /// separators; `.` for the root itself.
    pub path: String,
}

/// The request to read the units' versions and the dependencies on them.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InspectRequest {
    pub root: PathBuf,
    /// The adapter's units.
    pub units: Vec<UnitRef>,
    /// The released version of every unit, as the manifest holds it, for
    /// adapters whose files do not hold the version a dependent's last
    /// release names; empty before the first release.
    #[serde(default)]
    pub released: Vec<VersionWrite>,
}

/// The units' versions and the dependencies on them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Inspection {
    /// Each unit's version, in the order of the request.
    pub units: Vec<UnitVersion>,
    /// The references to the units from the packages of the repository,
    /// units or not.
    pub edges: Vec<Edge>,
    /// What the files break of the adapter's rules for the default branch,
    /// such as a Maven producer property out of step with its producer's
    /// `revision`: `check` and `goal` fail on it, and other commands go on.
    #[serde(default)]
    pub problems: Vec<PackageProblem>,
    /// The units that no registry takes, such as a crate with
    /// `publish = false`: nothing publishes them, and their release is
    /// their tag, their GitLab release and their release assets.
    #[serde(default)]
    pub no_registry: Vec<String>,
}

/// The version a unit's files declare: for npm and Cargo, the version it
/// was released at; for Maven, the snapshot that leads to its next release.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnitVersion {
    pub name: String,
    /// The name the ecosystem knows the unit's package by, which titles its
    /// changelog.
    pub package: String,
    pub version: String,
    /// Whether the files hold the released version, which the manifest
    /// must then agree with, rather than one that leads to the next
    /// release, such as a snapshot.
    pub holds_release: bool,
    /// Where the version is written. Units whose versions are written in
    /// the same place share their version.
    pub location: Location,
}

/// A place in a file: the file relative to the repository root and the
/// path of keys to a value in it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Location {
    pub file: String,
    pub keys: Vec<String>,
}

impl std::fmt::Display for Location {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} `{}`", self.file, self.keys.join("."))
    }
}

/// How a dependent uses a dependency.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EdgeKind {
    /// Needed at run time: npm `dependencies`, Cargo `dependencies`.
    Runtime,
    /// Needed to build: Cargo `build-dependencies`.
    Build,
    /// Provided by the dependent's user: npm `peerDependencies`.
    Peer,
    /// Needed at run time where available: npm `optionalDependencies`,
    /// optional Cargo `dependencies`.
    Optional,
    /// Needed only to develop the dependent: npm `devDependencies`, Cargo
    /// `dev-dependencies`.
    Development,
    /// A version the dependent manages for its consumers, as a Maven BOM's
    /// `dependencyManagement` does: its release follows the dependency's,
    /// but nothing needs the dependency to build or publish it.
    Managed,
}

impl EdgeKind {
    /// Whether a release of the dependency outside the dependent's range
    /// releases the dependent.
    pub fn releases_dependent(self) -> bool {
        self != EdgeKind::Development
    }

    /// Whether an edge of this kind orders publication: the dependency is
    /// published before the dependent.
    pub fn orders_publication(self) -> bool {
        matches!(
            self,
            EdgeKind::Runtime | EdgeKind::Build | EdgeKind::Optional
        )
    }

    pub fn name(self) -> &'static str {
        match self {
            EdgeKind::Runtime => "runtime",
            EdgeKind::Build => "build",
            EdgeKind::Peer => "peer",
            EdgeKind::Optional => "optional",
            EdgeKind::Development => "development",
            EdgeKind::Managed => "managed",
        }
    }
}

impl std::fmt::Display for EdgeKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

/// A package's reference to a unit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Edge {
    /// The directory of the dependent package.
    pub dependent_path: String,
    /// The dependent's unit; `None` for a package that is not a unit, whose
    /// references are kept current all the same.
    pub dependent_unit: Option<String>,
    /// The unit depended on.
    pub dependency: String,
    pub kind: EdgeKind,
    /// The reference as written, such as `workspace:^`, `catalog:` or
    /// `^1.2.0`.
    pub reference: String,
    /// The range of the dependency's versions that the dependent's last
    /// release accepts, in the ecosystem's syntax; `None` when the reference
    /// does not constrain the version.
    pub range: Option<String>,
    /// Whether the reference follows the dependency's version by itself,
    /// such as `workspace:^`, so that it never needs rewriting.
    pub follows: bool,
    /// Whether the ecosystem's tool publishes the dependent only once the
    /// registry holds the dependency's version, whatever the edge's kind,
    /// as cargo does for every dependency that names a version.
    pub published_first: bool,
    /// Where the reference's range is written.
    pub location: Location,
}

impl Edge {
    /// Whether the edge orders publication: the dependency is published
    /// before the dependent.
    pub fn orders_publication(&self) -> bool {
        self.kind.orders_publication() || self.published_first
    }
}

/// The request to judge whether a range accepts a version.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AcceptsRequest {
    pub range: String,
    pub version: String,
    /// The file the range is written in, relative to the repository root.
    pub file: String,
}

/// The request to write new versions and references.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WriteRequest {
    pub root: PathBuf,
    pub units: Vec<UnitRef>,
    /// The units' new versions.
    pub versions: Vec<VersionWrite>,
    /// The references to rewrite because their range does not accept the
    /// dependency's new version.
    pub references: Vec<ReferenceWrite>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionWrite {
    pub unit: String,
    pub version: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReferenceWrite {
    pub edge: Edge,
    /// The dependency's new version, which the rewritten range accepts.
    pub version: String,
}

/// The new content of files.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Writes {
    pub files: Vec<FileWrite>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileWrite {
    /// The file relative to the repository root.
    pub path: String,
    pub content: String,
}

/// What adoption changes in the units' files, and what it refuses.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Adoption {
    pub files: Vec<FileWrite>,
    pub problems: Vec<PackageProblem>,
}

/// The request about the lockfiles an adapter owns.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LockfileRequest {
    pub root: PathBuf,
    /// The adapter's units.
    pub units: Vec<UnitRef>,
}

/// The lockfiles of the repository that an adapter refreshes when versions
/// change, with the commands that refresh them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lockfiles {
    pub lockfiles: Vec<Lockfile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lockfile {
    /// The lockfile relative to the repository root.
    pub path: String,
    /// The directory, relative to the repository root, to run the command
    /// in.
    pub dir: String,
    /// The command that refreshes it; its first word is the tool.
    pub command: Vec<String>,
}

/// An ecosystem adapter.
pub trait Adapter: Sync {
    /// Finds the publishable packages of the repository: the units the
    /// adapter discovers when the configuration enables it.
    fn discover(&self, request: &DiscoverRequest) -> Result<Discovery, AdapterError>;

    /// Reads the units' versions and the references to them, with their
    /// kinds and ranges.
    fn inspect(&self, request: &InspectRequest) -> Result<Inspection, AdapterError>;

    /// Judges by the ecosystem's rules whether a range accepts a version.
    fn accepts(&self, request: &AcceptsRequest) -> Result<bool, AdapterError>;

    /// The new content of the files that hold the units' versions and the
    /// references to rewrite, keeping their formatting.
    fn write(&self, request: &WriteRequest) -> Result<Writes, AdapterError>;

    /// The lockfiles to refresh after the adapter's files changed.
    fn lockfiles(&self, request: &LockfileRequest) -> Result<Lockfiles, AdapterError>;

    /// What adopting the tool changes in the units' files so that they follow
    /// the adapter's rules, and what it cannot change and must refuse.
    fn adopt(&self, request: &InspectRequest) -> Result<Adoption, AdapterError>;

    /// Asks each unit's registry, through the ecosystem's tool and the
    /// environment's settings, whether it holds a version of the unit. It
    /// is never asked about a unit that `inspect` names as having no
    /// registry.
    fn published(&self, request: &PublishedRequest) -> Result<Publications, AdapterError>;

    /// Prepares what the units would publish, as publication prepares it,
    /// and checks it: that it carries the released versions and nothing
    /// only the repository can resolve.
    fn prepare(&self, request: &PrepareRequest) -> Result<Prepared, AdapterError>;

    /// The ecosystem tools that publishing the units runs, so that a missing
    /// one is named before anything is published.
    fn publishing_tools(&self, request: &ToolsRequest) -> Result<Tools, AdapterError>;

    /// Publishes a version of a unit to its registry with the ecosystem's
    /// tool and the credentials of the environment, without logging in.
    /// Never replaces or withdraws a version.
    fn publish(&self, request: &PublishRequest) -> Result<Published, AdapterError>;

    /// Checks, before the run publishes anything, what publishing the
    /// packages needs beyond the tools: the credentials the configuration
    /// names and the files it requires in the packages. What it prepares
    /// for that it leaves in the run's directory, and `publish` publishes
    /// it.
    fn check_publishing(&self, _request: &PublishCheckRequest) -> Result<Prepared, AdapterError> {
        Ok(Prepared::default())
    }

    /// Whether publishing a unit needs its registry to list the units it
    /// depends on, as cargo does, which resolves a crate's dependencies
    /// from the registry as it packages the crate.
    fn needs_listed_dependencies(&self) -> bool {
        false
    }

    /// Ends the run's publications, giving back what `publish` took for
    /// them, such as a registry token; what it could not give back, as
    /// warnings.
    fn finish_publishing(&self) -> Vec<String> {
        Vec::new()
    }
}

/// The request for the tools that publishing runs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolsRequest {
    pub root: PathBuf,
    /// The adapter's units.
    pub units: Vec<UnitRef>,
}

/// The names of executables that must be on the `PATH`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tools {
    pub tools: Vec<String>,
}

/// What the configuration says of publishing an adapter's units.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Publishing {
    /// The environment variable that holds the registry's token, which the
    /// adapter names to its tool and never writes anywhere.
    pub token_variable: Option<String>,
    /// The files each unit's published package must hold, relative to the
    /// package's root, by unit; a unit that requires none is absent.
    pub required_files: BTreeMap<String, Vec<String>>,
}

/// The request to check, before anything is published, what publishing
/// units needs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublishCheckRequest {
    pub root: PathBuf,
    /// The adapter's units.
    pub units: Vec<UnitRef>,
    /// The units the run is about to publish, each with its version.
    pub packages: Vec<VersionQuery>,
    pub publishing: Publishing,
    /// Whether the run still publishes, so that what the units publish is
    /// prepared and checked; false where it has failed already, and only
    /// what costs nothing is checked.
    pub packing: bool,
    /// The run's directory, as [`PublishRequest::work`].
    pub work: PathBuf,
}

/// The request to publish a version of a unit.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublishRequest {
    pub root: PathBuf,
    /// The adapter's units.
    pub units: Vec<UnitRef>,
    pub package: VersionQuery,
    pub publishing: Publishing,
    /// The released version of every unit of the repository, which a
    /// release build passes on to the build.
    pub released: Vec<VersionWrite>,
    /// A directory of the whole run, empty at its start, for what one
    /// request leaves to the later ones: the Maven adapter installs what it
    /// built there, for the units that depend on it.
    pub work: PathBuf,
}

/// What publishing a version did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Published {
    pub unit: String,
    /// The registry published to.
    pub registry: String,
    pub outcome: PublishOutcome,
    /// The npm distribution tag the version was published under.
    pub dist_tag: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "kebab-case")]
pub enum PublishOutcome {
    /// The registry accepted the version.
    Published,
    /// The registry answered that it holds the version already.
    AlreadyPresent { message: String },
    /// The tool failed, in its words.
    Failed { message: String },
}

/// The request to prepare and check what units would publish.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrepareRequest {
    pub root: PathBuf,
    /// The adapter's units.
    pub units: Vec<UnitRef>,
    /// The units to prepare, each with the version it releases.
    pub packages: Vec<VersionQuery>,
    /// The released version of every unit of the repository, which the
    /// prepared packages' references to units must accept.
    pub released: Vec<VersionWrite>,
}

/// What is wrong with the prepared packages; nothing when they are fit to
/// publish.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Prepared {
    pub problems: Vec<PackageProblem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageProblem {
    /// The units the problem concerns.
    pub units: Vec<String>,
    pub message: String,
}

impl std::fmt::Display for PackageProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.units.is_empty() {
            f.write_str(&self.message)
        } else {
            write!(f, "{}: {}", self.units.join(", "), self.message)
        }
    }
}

/// The request to ask the units' registries about versions.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublishedRequest {
    pub root: PathBuf,
    /// The adapter's units.
    pub units: Vec<UnitRef>,
    pub queries: Vec<VersionQuery>,
    pub publishing: Publishing,
    /// The released version of every unit of the repository, as the
    /// manifest holds it; empty where none is known yet, as in `init`.
    pub released: Vec<VersionWrite>,
    /// The run's directory, as publication has it, when the working tree is
    /// the release commit of the versions asked about: an adapter may build
    /// them there to tell what their publication uploads.
    pub work: Option<PathBuf>,
}

/// A version of a unit to look for in the unit's registry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionQuery {
    pub unit: UnitRef,
    pub version: String,
}

/// The registries' answers, in the order of the queries.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Publications {
    pub units: Vec<Publication>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Publication {
    pub unit: String,
    /// The registry asked.
    pub registry: String,
    /// Whether the ecosystem's tool lists the version asked for.
    pub published: bool,
    /// The highest version the tool lists, `None` when it lists none.
    pub highest: Option<String>,
    /// Why the tool could not answer, in its words; `None` when it did.
    pub problem: Option<String>,
    /// Whether `problem` is a failure of the unit's own release build, which
    /// comes before the question to the registry: the registry was not
    /// asked, and asking again changes nothing until the build succeeds.
    pub unbuilt: bool,
}

/// The answer about `version` of `unit` from a registry that lists
/// `versions`.
fn publication(unit: &str, version: &str, registry: String, versions: &[String]) -> Publication {
    let parsed = |version: &String| semver::Version::parse(version).ok();
    Publication {
        unit: unit.to_string(),
        registry,
        published: versions.iter().any(|listed| listed == version),
        highest: versions
            .iter()
            .filter_map(parsed)
            .max()
            .map(|v| v.to_string()),
        problem: None,
        unbuilt: false,
    }
}

/// How close to its expiry an ID token no longer counts as usable: an
/// exchange that starts later may end after it.
const ID_TOKEN_MARGIN: u64 = 60;

/// The reason a registry refused the job's ID token in the environment
/// variable `name`, when the token has expired or is about to: GitLab gives
/// a job's ID tokens the job's timeout as their lifetime, and 5 minutes when
/// the job sets none, and never renews them. `None` for a token that is
/// absent, still valid, or not a JSON Web Token with an expiry.
pub fn id_token_expiry(name: &str) -> Option<String> {
    let token = std::env::var(name).ok()?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    describe_expiry(name, expiry_of(&token)?, now)
}

/// The `exp` claim of a JSON Web Token.
fn expiry_of(token: &str) -> Option<u64> {
    use base64::Engine;
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(token.split('.').nth(1)?.trim_end_matches('='))
        .ok()?;
    serde_json::from_slice::<serde_json::Value>(&payload)
        .ok()?
        .get("exp")?
        .as_u64()
}

fn describe_expiry(name: &str, expiry: u64, now: u64) -> Option<String> {
    let state = if expiry <= now {
        format!("expired {} seconds ago", now - expiry)
    } else if expiry <= now + ID_TOKEN_MARGIN {
        format!("expires in {} seconds", expiry - now)
    } else {
        return None;
    };
    Some(format!(
        "the job's ID token {name} {state}; GitLab gives a job's ID tokens the job's timeout as \
         their lifetime, and 5 minutes when the job sets none, so the job needs a `timeout` \
         longer than its publication takes"
    ))
}

/// The variables that turn colour off in the tools whose output an adapter
/// captures, so that their messages reach ours without escape codes even
/// where the environment forces colour, as CI often does.
const PLAIN_OUTPUT: [(&str, &str); 4] = [
    ("CARGO_TERM_COLOR", "never"),
    ("NO_COLOR", "1"),
    ("FORCE_COLOR", "0"),
    ("npm_config_color", "false"),
];

/// Whether the environment variable `name` holds a Cargo registry token:
/// `CARGO_REGISTRY_TOKEN` for crates.io, `CARGO_REGISTRIES_<NAME>_TOKEN` for
/// another registry.
fn is_cargo_token(name: &std::ffi::OsStr) -> bool {
    name.to_str().is_some_and(|name| {
        name == "CARGO_REGISTRY_TOKEN"
            || name
                .strip_prefix("CARGO_REGISTRIES_")
                .is_some_and(|rest| rest.len() > "_TOKEN".len() && rest.ends_with("_TOKEN"))
    })
}

/// Keeps the environment's Cargo registry tokens from `command`, which is
/// not cargo: npm, pnpm, their lifecycle scripts and repository checks never
/// receive them.
pub fn without_cargo_tokens(command: &mut std::process::Command) -> &mut std::process::Command {
    for (name, _) in std::env::vars_os() {
        if is_cargo_token(&name) {
            command.env_remove(name);
        }
    }
    command
}

/// The job's ID token that crates.io's trusted publishing exchanges.
pub const CRATES_IO_ID_TOKEN: &str = "CRATES_IO_ID_TOKEN";

/// The job's ID token that npm's trusted publishing exchanges.
pub const NPM_ID_TOKEN: &str = "NPM_ID_TOKEN";

/// The job's ID token that npm signs a publication's provenance with.
pub const SIGSTORE_ID_TOKEN: &str = "SIGSTORE_ID_TOKEN";

/// The job's ID token that cosign signs a release's checksums with. It is
/// not [`SIGSTORE_ID_TOKEN`], which npm receives.
pub const COSIGN_ID_TOKEN: &str = "COSIGN_ID_TOKEN";

/// The variables that `npm.token-variable` names in the configurations read
/// so far.
static NPM_TOKEN_VARIABLES: std::sync::RwLock<Vec<String>> = std::sync::RwLock::new(Vec::new());

/// Names the variable that holds the npm registry's token, as a
/// configuration names it, so that no process this one starts from now on
/// receives it but npm's questions to the registry and its publications. A
/// variable stays named when another configuration is read after it, as
/// `mr` reads the one of the default branch's tip.
pub fn keep_npm_token_to_npm(variable: &str) {
    let mut variables = NPM_TOKEN_VARIABLES
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !variables.iter().any(|named| named == variable) {
        variables.push(variable.to_string());
    }
}

/// The variables of the job's credentials that one process alone may
/// receive: the ID tokens, each worth a registry token or a signature to
/// whatever reads it, and the variables of the npm token.
fn job_credentials() -> Vec<String> {
    let mut names: Vec<String> = [
        CRATES_IO_ID_TOKEN,
        NPM_ID_TOKEN,
        SIGSTORE_ID_TOKEN,
        COSIGN_ID_TOKEN,
    ]
    .map(str::to_string)
    .into();
    names.extend(
        NPM_TOKEN_VARIABLES
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .cloned(),
    );
    names
}

/// Keeps the job's credentials from `command`: git, a package manager that
/// packs, with the lifecycle scripts it runs, a build and a repository check
/// never receive them. Only this process exchanges the ID token for
/// crates.io, only [`crate::signature`] hands cosign its own, and only
/// [`run_tool_with`] hands on the others, to the one process that uses each.
pub fn without_job_credentials(command: &mut std::process::Command) -> &mut std::process::Command {
    for name in job_credentials() {
        command.env_remove(name);
    }
    command
}

/// The adapter error of a tool that cannot run, naming `file` and what the
/// tool was run for, such as `asking the registry`.
fn tool_error(err: &std::io::Error, tool: &str, file: &str, purpose: &str) -> AdapterError {
    let problem = if err.kind() == std::io::ErrorKind::NotFound {
        format!("{purpose} needs {tool}, which is not on the PATH")
    } else {
        format!("cannot run {tool}: {err}")
    };
    AdapterError::new(file, problem)
}

/// The captured result of an ecosystem tool, or the adapter error of a
/// tool that cannot run, naming `file` and what the tool was run for, such
/// as `asking the registry`.
fn run_tool(
    command: &mut std::process::Command,
    tool: &str,
    file: &str,
    purpose: &str,
) -> Result<std::process::Output, AdapterError> {
    run_tool_with(command, tool, file, purpose, &[])
}

/// [`run_tool`] for the one process that uses the job's credentials in the
/// variables `credentials`, which it receives where the job holds them.
fn run_tool_with(
    command: &mut std::process::Command,
    tool: &str,
    file: &str,
    purpose: &str,
    credentials: &[&str],
) -> Result<std::process::Output, AdapterError> {
    if tool != "cargo" {
        without_cargo_tokens(command);
    }
    without_job_credentials(command);
    for name in credentials {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command
        .envs(PLAIN_OUTPUT)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|err| tool_error(&err, tool, file, purpose))
}

/// The result of an ecosystem tool as [`run_tool`] captures it, while the
/// tool's output also goes to standard error line by line as it runs, so
/// that a long build shows its progress and leaves its log.
fn stream_tool(
    command: &mut std::process::Command,
    tool: &str,
    file: &str,
    purpose: &str,
) -> Result<std::process::Output, AdapterError> {
    use std::io::{BufRead, Write};
    if tool != "cargo" {
        without_cargo_tokens(command);
    }
    let mut child = without_job_credentials(command)
        .envs(PLAIN_OUTPUT)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|err| tool_error(&err, tool, file, purpose))?;
    let echo = |pipe: Box<dyn std::io::Read + Send>| {
        std::thread::spawn(move || {
            let mut kept = Vec::new();
            for line in std::io::BufReader::new(pipe).split(b'\n') {
                let Ok(line) = line else { break };
                let mut stderr = std::io::stderr().lock();
                let _ = stderr.write_all(&line);
                let _ = stderr.write_all(b"\n");
                kept.extend_from_slice(&line);
                kept.push(b'\n');
            }
            kept
        })
    };
    let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(AdapterError::new(
            file,
            format!("{purpose}: cannot read the output of {tool}"),
        ));
    };
    let stdout = echo(Box::new(stdout));
    let stderr = echo(Box::new(stderr));
    let status = child
        .wait()
        .map_err(|err| tool_error(&err, tool, file, purpose))?;
    Ok(std::process::Output {
        status,
        stdout: stdout.join().unwrap_or_default(),
        stderr: stderr.join().unwrap_or_default(),
    })
}

/// `value` as a JSON string literal, in double quotes and escaped.
#[expect(
    clippy::expect_used,
    reason = "serde_json serializes every string, with its escapes"
)]
fn json_string(value: &str) -> String {
    serde_json::to_string(value).expect("a string serializes to JSON")
}

/// What a failed tool said: its standard error, or its standard output when
/// it wrote nothing there.
pub fn tool_message(output: &std::process::Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    if stderr.trim().is_empty() {
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    } else {
        stderr.trim().to_string()
    }
}

/// Runs a lockfile's command in its directory below `root`, failing with
/// the tool's output.
pub fn refresh(root: &Path, lockfile: &Lockfile) -> Result<(), AdapterError> {
    let (tool, args) = lockfile
        .command
        .split_first()
        .ok_or_else(|| AdapterError::new(&lockfile.path, "names no command that refreshes it"))?;
    let mut command = std::process::Command::new(tool);
    if tool != "cargo" {
        without_cargo_tokens(&mut command);
    }
    let output = without_job_credentials(&mut command)
        .args(args)
        .envs(PLAIN_OUTPUT)
        .current_dir(root.join(&lockfile.dir))
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|err| {
            let problem = if err.kind() == std::io::ErrorKind::NotFound {
                format!("refreshing it needs {tool}, which is not on the PATH")
            } else {
                format!("cannot run {tool}: {err}")
            };
            AdapterError::new(&lockfile.path, problem)
        })?;
    if !output.status.success() {
        let mut message = tool_message(&output);
        if tool == "cargo" {
            message = cargo::cargo_errors(&message);
        }
        return Err(AdapterError::new(
            &lockfile.path,
            format!("`{}` failed: {message}", lockfile.command.join(" ")),
        ));
    }
    Ok(())
}

/// The lockfiles of the units' workspaces, each in the nearest directory at
/// or above a unit that holds a file of one of the `kinds`: a lockfile's
/// name and the command that refreshes it.
fn nearest_lockfiles(request: &LockfileRequest, kinds: &[(&str, &[&str])]) -> Lockfiles {
    let mut lockfiles = std::collections::BTreeMap::new();
    for unit in &request.units {
        let found = ancestors(&unit.path).into_iter().find_map(|dir| {
            let present: Vec<Lockfile> = kinds
                .iter()
                .filter(|(name, _)| request.root.join(join(&dir, name)).is_file())
                .map(|(name, command)| Lockfile {
                    path: join(&dir, name),
                    dir: dir.clone(),
                    command: command.iter().map(ToString::to_string).collect(),
                })
                .collect();
            (!present.is_empty()).then_some(present)
        });
        for lockfile in found.into_iter().flatten() {
            lockfiles.insert(lockfile.path.clone(), lockfile);
        }
    }
    Lockfiles {
        lockfiles: lockfiles.into_values().collect(),
    }
}

/// `dir` and the directories above it, up to the root `.`.
fn ancestors(dir: &str) -> Vec<String> {
    let mut dirs = vec![dir.to_string()];
    let mut current = dir;
    while current != "." {
        current = current.rsplit_once('/').map_or(".", |(parent, _)| parent);
        dirs.push(current.to_string());
    }
    dirs
}

/// `dir/file`, or `file` for the root directory `.`.
fn join(dir: &str, file: &str) -> String {
    if dir == "." {
        file.to_string()
    } else {
        format!("{dir}/{file}")
    }
}

/// `path`, relative to the directory `base`, resolved to a directory
/// relative to the repository root; `None` when it leaves the repository.
fn resolve_dir(base: &str, path: &str) -> Option<String> {
    let mut parts: Vec<&str> = if base == "." {
        Vec::new()
    } else {
        base.split('/').collect()
    };
    for part in path.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            part => parts.push(part),
        }
    }
    Some(if parts.is_empty() {
        ".".to_string()
    } else {
        parts.join("/")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn id_token_near_its_expiry_is_named() {
        use base64::Engine;
        let token = |claims: &str| {
            let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims);
            format!("e30.{payload}.c2ln")
        };
        assert_eq!(expiry_of(&token(r#"{"exp":1000}"#)), Some(1000));
        assert_eq!(expiry_of(&token(r#"{"sub":"x"}"#)), None);
        assert_eq!(expiry_of("not a token"), None);
        let expired = describe_expiry("NPM_ID_TOKEN", 1000, 1300).unwrap_or_default();
        assert!(
            expired.starts_with("the job's ID token NPM_ID_TOKEN expired 300 seconds ago;"),
            "{expired}"
        );
        assert!(expired.contains("5 minutes when the job sets none"));
        let expiring = describe_expiry("NPM_ID_TOKEN", 1000, 950).unwrap_or_default();
        assert!(expiring.contains("expires in 50 seconds"), "{expiring}");
        assert_eq!(describe_expiry("NPM_ID_TOKEN", 1000, 900), None);
    }

    #[test]
    fn cargo_tokens_by_name() {
        for name in ["CARGO_REGISTRY_TOKEN", "CARGO_REGISTRIES_ACME_TOKEN"] {
            assert!(is_cargo_token(name.as_ref()), "{name}");
        }
        for name in [
            "CARGO_REGISTRIES_ACME_INDEX",
            "CARGO_REGISTRIES__TOKEN",
            "CARGO_REGISTRY_DEFAULT",
            "CARGO_HOME",
            "NPM_TOKEN",
        ] {
            assert!(!is_cargo_token(name.as_ref()), "{name}");
        }
    }
}
