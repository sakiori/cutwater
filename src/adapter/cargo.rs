//! The Cargo adapter. Cargo itself, through `cargo metadata`, says which
//! packages a workspace has and where they may be published; the adapter
//! reads and writes their manifests with `toml_edit`, which keeps their
//! formatting.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use cargo_metadata::{Metadata, MetadataCommand};
use semver::{Op, Version, VersionReq};
use toml_edit::{DocumentMut, Item, TableLike, Value};

use super::{
    AcceptsRequest, Adapter, AdapterError, Adoption, DiscoverRequest, DiscoveredUnit, Discovery,
    Edge, EdgeKind, FileWrite, InspectRequest, Inspection, Location, LockfileRequest, Lockfiles,
    PLAIN_OUTPUT, PackageProblem, PrepareRequest, Prepared, Publication, Publications,
    PublishOutcome, PublishRequest, Published, PublishedRequest, Tools, ToolsRequest, UnitRef,
    UnitVersion, VersionQuery, WriteRequest, Writes, id_token_expiry, join, nearest_lockfiles,
    resolve_dir, run_tool,
};

pub struct Cargo;

/// The dependency tables of a manifest and the kind of their edges; Cargo
/// still reads the old spellings with underscores.
const DEPENDENCY_TABLES: [(&str, EdgeKind); 5] = [
    ("dependencies", EdgeKind::Runtime),
    ("build-dependencies", EdgeKind::Build),
    ("build_dependencies", EdgeKind::Build),
    ("dev-dependencies", EdgeKind::Development),
    ("dev_dependencies", EdgeKind::Development),
];

/// `cargo update --workspace` updates the lockfile's entries of the
/// workspace's own packages, as after a change of their versions, and
/// resolves other packages only when the lockfile lacks them.
const LOCKFILES: [(&str, &[&str]); 1] = [("Cargo.lock", &["cargo", "update", "--workspace"])];

impl Adapter for Cargo {
    fn discover(&self, request: &DiscoverRequest) -> Result<Discovery, AdapterError> {
        discover(&request.root, None)
    }

    fn inspect(&self, request: &InspectRequest) -> Result<Inspection, AdapterError> {
        let root = canonical(&request.root)?;
        let mut workspaces: Vec<Workspace> = Vec::new();
        if root.join("Cargo.toml").is_file() && !request.units.is_empty() {
            workspaces.push(Workspace::load(&root, "Cargo.toml", None)?);
        }
        for unit in &request.units {
            let covered = workspaces
                .iter()
                .any(|workspace| workspace.members.contains(&unit.path));
            if !covered {
                let manifest = join(&unit.path, "Cargo.toml");
                workspaces.push(Workspace::load(&root, &manifest, None)?);
            }
        }

        let mut units = Vec::new();
        let mut no_registry = Vec::new();
        for unit in &request.units {
            let workspace = workspaces
                .iter()
                .find(|workspace| workspace.members.contains(&unit.path))
                .ok_or_else(|| {
                    AdapterError::new(
                        join(&unit.path, "Cargo.toml"),
                        format!("unit `{}` is not a package of a Cargo workspace", unit.name),
                    )
                })?;
            if workspace.unpublished.contains(&unit.path) {
                no_registry.push(unit.name.clone());
            }
            let file = join(&unit.path, "Cargo.toml");
            let manifest = workspace.manifest(&file)?;
            let missing = || {
                AdapterError::new(
                    &file,
                    format!("unit `{}` needs a `package.version`", unit.name),
                )
            };
            let declared = manifest
                .get("package")
                .and_then(Item::as_table_like)
                .and_then(|package| package.get("version"))
                .ok_or_else(missing)?;
            let (version, location) = if inherits(declared) {
                let file = workspace.root_manifest.clone();
                let keys = ["workspace", "package", "version"];
                let version = string_at(workspace.manifest(&file)?, &keys).ok_or_else(|| {
                    AdapterError::new(
                        &file,
                        format!(
                            "unit `{}` inherits `workspace.package.version`, which is missing",
                            unit.name
                        ),
                    )
                })?;
                (version, Location::new(file, &keys))
            } else {
                let version = declared.as_str().ok_or_else(missing)?.to_string();
                (
                    version,
                    Location::new(file.clone(), &["package", "version"]),
                )
            };
            Version::parse(&version).map_err(|err| {
                AdapterError::new(
                    &location.file,
                    format!("`{version}` is not a semantic version: {err}"),
                )
            })?;
            let package = string_at(manifest, &["package", "name"]).ok_or_else(|| {
                AdapterError::new(
                    &file,
                    format!("unit `{}` needs a `package.name`", unit.name),
                )
            })?;
            units.push(UnitVersion {
                name: unit.name.clone(),
                package,
                holds_release: true,
                version,
                location,
            });
        }

        let unit_at: HashMap<&str, &str> = request
            .units
            .iter()
            .map(|unit| (unit.path.as_str(), unit.name.as_str()))
            .collect();
        let mut edges = Vec::new();
        for workspace in &workspaces {
            for member in &workspace.members {
                let file = join(member, "Cargo.toml");
                let manifest = workspace.manifest(&file)?;
                for (keys, kind, table) in dependency_tables(manifest) {
                    for (key, entry) in table.iter() {
                        let Some(dependency) =
                            workspace.dependency(member, &file, &keys, key, entry)?
                        else {
                            continue;
                        };
                        let Some(unit) = unit_at.get(dependency.dir.as_str()) else {
                            continue;
                        };
                        if dependency.dir == *member {
                            continue;
                        }
                        let kind = if kind == EdgeKind::Runtime && dependency.optional {
                            EdgeKind::Optional
                        } else {
                            kind
                        };
                        edges.push(Edge {
                            dependent_path: member.clone(),
                            dependent_unit: unit_at
                                .get(member.as_str())
                                .map(|name| name.to_string()),
                            dependency: unit.to_string(),
                            kind,
                            reference: dependency
                                .requirement
                                .clone()
                                .unwrap_or_else(|| format!("path {}", dependency.path)),
                            published_first: dependency.requirement.is_some(),
                            range: dependency.requirement,
                            follows: false,
                            location: dependency.location,
                        });
                    }
                }
            }
        }
        Ok(Inspection {
            units,
            edges,
            problems: Vec::new(),
            no_registry,
        })
    }

    fn accepts(&self, request: &AcceptsRequest) -> Result<bool, AdapterError> {
        let requirement = VersionReq::parse(&request.range).map_err(|err| {
            AdapterError::new(
                &request.file,
                format!(
                    "`{}` is not a Cargo version requirement: {err}",
                    request.range
                ),
            )
        })?;
        let version = Version::parse(&request.version).map_err(|err| {
            AdapterError::new(
                &request.file,
                format!("`{}` is not a version: {err}", request.version),
            )
        })?;
        Ok(requirement.matches(&version))
    }

    fn write(&self, request: &WriteRequest) -> Result<Writes, AdapterError> {
        let root = &request.root;
        let mut values: BTreeMap<Location, (String, Vec<&str>)> = BTreeMap::new();
        if !request.versions.is_empty() {
            let inspection = self.inspect(&InspectRequest {
                root: root.clone(),
                units: request.units.clone(),
                released: Vec::new(),
            })?;
            for write in &request.versions {
                let unit = inspection
                    .units
                    .iter()
                    .find(|unit| unit.name == write.unit)
                    .ok_or_else(|| {
                        AdapterError::new("Cargo.toml", format!("unknown unit `{}`", write.unit))
                    })?;
                let entry = values
                    .entry(unit.location.clone())
                    .or_insert_with(|| (write.version.clone(), Vec::new()));
                if entry.0 != write.version {
                    return Err(AdapterError::new(
                        &unit.location.file,
                        format!(
                            "units {} and `{}` share their version through {}, so they cannot \
                             take the versions {} and {}; make them a fixed group",
                            entry
                                .1
                                .iter()
                                .map(|name| format!("`{name}`"))
                                .collect::<Vec<_>>()
                                .join(", "),
                            write.unit,
                            unit.location,
                            entry.0,
                            write.version
                        ),
                    ));
                }
                entry.1.push(&write.unit);
            }
        }
        for write in &request.references {
            let range = write.edge.range.as_deref().unwrap_or_default();
            values.insert(
                write.edge.location.clone(),
                (rewrite_requirement(range, &write.version), Vec::new()),
            );
        }

        let mut by_file: BTreeMap<&str, Vec<(&[String], &str)>> = BTreeMap::new();
        for (location, (value, _)) in &values {
            by_file
                .entry(&location.file)
                .or_default()
                .push((&location.keys, value));
        }
        let mut files = Vec::new();
        for (file, edits) in by_file {
            let text = std::fs::read_to_string(root.join(file))
                .map_err(|err| AdapterError::new(file, format!("cannot read it: {err}")))?;
            let mut document: DocumentMut = text
                .parse()
                .map_err(|err: toml_edit::TomlError| AdapterError::new(file, err.to_string()))?;
            for (keys, value) in edits {
                set_string(&mut document, keys, value).ok_or_else(|| {
                    AdapterError::new(file, format!("has no string `{}`", keys.join(".")))
                })?;
            }
            let content = document.to_string();
            if content != text {
                files.push(FileWrite {
                    path: file.to_string(),
                    content,
                });
            }
        }
        Ok(Writes { files })
    }

    fn lockfiles(&self, request: &LockfileRequest) -> Result<Lockfiles, AdapterError> {
        Ok(nearest_lockfiles(request, &LOCKFILES))
    }

    fn adopt(&self, _request: &InspectRequest) -> Result<Adoption, AdapterError> {
        Ok(Adoption::default())
    }

    /// Asks with `cargo info`, from a throwaway package that is its own
    /// workspace, in a temporary directory under the repository root: cargo
    /// then reads the repository's configuration with its own precedence,
    /// credential providers and source replacement, without joining the
    /// repository's workspace or describing a package of it.
    fn published(&self, request: &PublishedRequest) -> Result<Publications, AdapterError> {
        let root = &request.root;
        let mut packages = Vec::new();
        for query in &request.queries {
            let file = join(&query.unit.path, "Cargo.toml");
            let package = package_of(root, &query.unit)?;
            let registry = registry_of(&package, &file)?;
            packages.push((query, file, package.name.to_string(), registry));
        }

        // Dropping the directory removes it, with the lockfile cargo
        // writes there, also when a query fails.
        let scratch = throwaway_package(root)?;
        let mut units = Vec::new();
        for (query, file, name, registry) in packages {
            let described = describe_registry(registry.as_deref());
            let info = |spec: &str| -> Result<Answer, AdapterError> {
                let mut command = std::process::Command::new("cargo");
                command.arg("info").arg(spec).current_dir(scratch.path());
                if let Some(registry) = &registry {
                    command.args(["--registry", registry]);
                }
                let output = run_tool(&mut command, "cargo", &file, "asking the registry")?;
                let stderr = String::from_utf8_lossy(&output.stderr);
                Ok(if output.status.success() {
                    Answer::Listed(String::from_utf8_lossy(&output.stdout).into_owned())
                } else if stderr.contains(&format!("could not find `{spec}`")) {
                    Answer::NotListed
                } else {
                    Answer::Unknown(format!("`cargo info {spec}`: {}", cargo_errors(&stderr)))
                })
            };
            let mut answer = Publication {
                unit: query.unit.name.clone(),
                registry: described,
                published: false,
                highest: None,
                problem: None,
                unbuilt: false,
            };
            match info(&format!("{name}@{}", query.version))? {
                Answer::Listed(_) => answer.published = true,
                Answer::Unknown(problem) => answer.problem = Some(problem),
                Answer::NotListed => match info(&name)? {
                    Answer::Listed(output) => {
                        answer.highest = output.lines().find_map(|line| {
                            line.strip_prefix("version: ")
                                .and_then(|rest| rest.split_whitespace().next())
                                .map(str::to_string)
                        });
                    }
                    Answer::NotListed => {}
                    Answer::Unknown(problem) => answer.problem = Some(problem),
                },
            }
            units.push(answer);
        }
        scratch.close().map_err(|err| {
            AdapterError::new(
                "Cargo.toml",
                format!("cannot remove the throwaway package of the registry queries: {err}"),
            )
        })?;
        Ok(Publications { units })
    }

    /// Packages the crates together with `cargo package`, which verifies
    /// each packaged crate by building it, so that crates of the release
    /// that depend on each other resolve the versions packaged with them.
    /// A crate with `publish = false` is never packaged, so only its
    /// version is checked.
    fn prepare(&self, request: &PrepareRequest) -> Result<Prepared, AdapterError> {
        if request.packages.is_empty() {
            return Ok(Prepared::default());
        }
        let root = &request.root;
        let edges = self
            .inspect(&InspectRequest {
                root: root.clone(),
                units: request.units.clone(),
                released: Vec::new(),
            })?
            .edges;
        if let Some(edge) = released_reference(&request.packages, &edges) {
            let mut version = std::process::Command::new("cargo");
            version.arg("--version").current_dir(root);
            let output = run_tool(&mut version, "cargo", "Cargo.toml", "packaging crates")?;
            if !output.status.success() {
                return Err(AdapterError::new(
                    "Cargo.toml",
                    format!("`cargo --version` failed: {}", super::tool_message(&output)),
                ));
            }
            let found = cargo_version(&String::from_utf8_lossy(&output.stdout))
                .map_err(|problem| AdapterError::new("Cargo.toml", problem))?;
            if !packages_together(&found) {
                return Err(AdapterError::new(
                    &edge.location.file,
                    format!(
                        "`{}` refers to `{}` with a version, and the release publishes both, \
                         which needs cargo {WORKSPACE_PACKAGING} or newer to package them \
                         against each other's new versions, but this is cargo {found}; use a \
                         newer toolchain",
                        edge.dependent_unit
                            .as_deref()
                            .unwrap_or(&edge.dependent_path),
                        edge.dependency
                    ),
                ));
            }
        }
        let mut command = std::process::Command::new("cargo");
        command.args(["package", "--locked"]).current_dir(root);
        let mut problems = Vec::new();
        let mut packaged = Vec::new();
        for query in &request.packages {
            let package = package_of(root, &query.unit)?;
            if package.version.to_string() != query.version {
                problems.push(PackageProblem {
                    units: vec![query.unit.name.clone()],
                    message: format!(
                        "{} declares the version {}, but the release is {}",
                        join(&query.unit.path, "Cargo.toml"),
                        package.version,
                        query.version
                    ),
                });
            }
            if !unpublished(&package) {
                command.args(["--package", &package.name]);
                packaged.push(query.unit.name.clone());
            }
        }
        if !problems.is_empty() || packaged.is_empty() {
            return Ok(Prepared { problems });
        }
        let output = run_tool(&mut command, "cargo", "Cargo.toml", "packaging crates")?;
        if output.status.success() {
            return Ok(Prepared::default());
        }
        Ok(Prepared {
            problems: vec![PackageProblem {
                units: packaged,
                message: format!(
                    "`cargo package` failed: {}",
                    cargo_errors(&super::tool_message(&output))
                ),
            }],
        })
    }

    fn publishing_tools(&self, _request: &ToolsRequest) -> Result<Tools, AdapterError> {
        Ok(Tools {
            tools: vec!["cargo".to_string()],
        })
    }

    /// Publishes one crate with `cargo publish`, which verifies the
    /// packaged crate by building it against the registry's versions of its
    /// dependencies and waits until the registry's index lists it.
    /// `--locked` publishes the dependency versions of the reviewed
    /// `Cargo.lock` and fails where it would need a change.
    fn publish(&self, request: &PublishRequest) -> Result<Published, AdapterError> {
        let root = &request.root;
        let unit = &request.package.unit;
        let file = join(&unit.path, "Cargo.toml");
        let package = package_of(root, unit)?;
        let registry = registry_of(&package, &file)?;
        let published = |outcome| Published {
            unit: unit.name.clone(),
            registry: describe_registry(registry.as_deref()),
            outcome,
            dist_tag: None,
        };
        if package.version.to_string() != request.package.version {
            return Ok(published(PublishOutcome::Failed {
                message: format!(
                    "{file} declares the version {}, but the release is {}",
                    package.version, request.package.version
                ),
            }));
        }
        let mut command = std::process::Command::new("cargo");
        command
            .args(["publish", "--locked", "--package", &package.name])
            .current_dir(root);
        if let Some(registry) = &registry {
            command.args(["--registry", registry]);
        }
        // crates.io under its own name is the default registry, and cargo
        // takes the same token for both.
        let crates_io = registry.as_deref().is_none_or(|name| name == "crates-io");
        if crates_io {
            match crates_io::token() {
                Ok(Some(token)) => {
                    command.env("CARGO_REGISTRY_TOKEN", token);
                }
                Ok(None) => {}
                Err(message) => return Ok(published(PublishOutcome::Failed { message })),
            }
        }
        let output = run_tool(&mut command, "cargo", &file, "publishing it")?;
        Ok(published(if output.status.success() {
            PublishOutcome::Published
        } else {
            let message = cargo_errors(&super::tool_message(&output));
            if already_published(&message) {
                PublishOutcome::AlreadyPresent { message }
            } else {
                // crates.io answers an expired token only with a refusal.
                let expiry = crates_io
                    .then(crates_io::expiry)
                    .flatten()
                    .map(|expiry| format!("{expiry}; "))
                    .unwrap_or_default();
                PublishOutcome::Failed {
                    message: format!("{expiry}`cargo publish` failed: {message}"),
                }
            }
        }))
    }

    fn needs_listed_dependencies(&self) -> bool {
        true
    }

    fn finish_publishing(&self) -> Vec<String> {
        crates_io::revoke().into_iter().collect()
    }
}

/// crates.io's trusted publishing: the job's ID token, `CRATES_IO_ID_TOKEN`,
/// is exchanged for a crates.io token that publishes the crates of the run
/// and is revoked after the last of them. crates.io exchanges an ID token
/// once and its token lives 30 minutes, so the exchange waits for the first
/// crate that is published, and the run keeps the token until [`revoke`].
mod crates_io {
    use std::sync::{Mutex, MutexGuard, PoisonError};
    use std::time::{Duration, Instant};

    use super::super::CRATES_IO_ID_TOKEN as ID_TOKEN;
    use super::id_token_expiry;

    /// The variable that names another endpoint than crates.io's.
    const ENDPOINT: &str = "CUTWATER_CRATES_IO_TOKENS";
    const CRATES_IO: &str = "https://crates.io/api/v1/trusted_publishing/tokens";
    const USER_AGENT: &str = concat!(
        "cutwater/",
        env!("CARGO_PKG_VERSION"),
        " (https://gitlab.com/sakiori-oss/cutwater)"
    );
    /// How long crates.io accepts a token it exchanged.
    const LIFETIME: Duration = Duration::from_secs(30 * 60);

    /// What the run knows of its crates.io token.
    #[derive(Debug)]
    pub(super) enum Session {
        /// No crate was published yet.
        Unasked,
        /// `CARGO_REGISTRY_TOKEN` is set, so cargo takes that.
        RegistryToken,
        Exchanged {
            token: String,
            at: Instant,
        },
        /// The exchange failed, for this reason. crates.io may have spent
        /// the ID token all the same, so it is not tried again.
        Refused(String),
        /// The token was revoked, or expired and needs no revocation.
        Ended,
    }

    impl Session {
        /// The token for the next `cargo publish`, exchanged by `exchange`
        /// when it is the first; `None` with a `CARGO_REGISTRY_TOKEN`,
        /// which `registry_token` warns of once.
        pub(super) fn token(
            &mut self,
            now: Instant,
            registry_token: impl FnOnce() -> bool,
            exchange: impl FnOnce() -> Result<String, String>,
        ) -> Result<Option<String>, String> {
            if matches!(self, Session::Unasked) {
                *self = if registry_token() {
                    Session::RegistryToken
                } else {
                    match exchange() {
                        Ok(token) => Session::Exchanged { token, at: now },
                        Err(reason) => Session::Refused(reason),
                    }
                };
            }
            if let Some(expiry) = self.expiry(now) {
                return Err(expiry);
            }
            match self {
                Session::RegistryToken => Ok(None),
                Session::Exchanged { token, .. } => Ok(Some(token.clone())),
                Session::Refused(reason) => Err(reason.clone()),
                Session::Unasked | Session::Ended => Err(
                    "this run gave back its crates.io token, and crates.io exchanges a job's ID \
                     token once"
                        .to_string(),
                ),
            }
        }

        /// Why crates.io refuses the run's token, once it has outlived its
        /// lifetime.
        pub(super) fn expiry(&self, now: Instant) -> Option<String> {
            let Session::Exchanged { at, .. } = self else {
                return None;
            };
            let age = now.saturating_duration_since(*at);
            (age >= LIFETIME).then(|| {
                format!(
                    "the crates.io token that this run exchanged for the job's ID token expired \
                     {} seconds ago: it lives {} minutes, and crates.io exchanges an ID token \
                     once, so this run publishes no further crate; run the job again, which \
                     publishes what is still missing",
                    (age - LIFETIME).as_secs(),
                    LIFETIME.as_secs() / 60
                )
            })
        }

        /// Ends the session; the token to revoke, unless it has expired.
        pub(super) fn end(&mut self, now: Instant) -> Option<String> {
            let expired = self.expiry(now).is_some();
            match std::mem::replace(self, Session::Ended) {
                Session::Exchanged { token, .. } if !expired => Some(token),
                // A run that published no crate may still do so.
                Session::Unasked => {
                    *self = Session::Unasked;
                    None
                }
                _ => None,
            }
        }
    }

    static SESSION: Mutex<Session> = Mutex::new(Session::Unasked);

    /// The session, also after a panic while it was held: the token it
    /// holds is still to be revoked.
    fn session() -> MutexGuard<'static, Session> {
        SESSION.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn set(name: &str) -> Option<String> {
        std::env::var(name).ok().filter(|value| !value.is_empty())
    }

    fn endpoint() -> String {
        set(ENDPOINT).unwrap_or_else(|| CRATES_IO.to_string())
    }

    fn client() -> Result<reqwest::blocking::Client, String> {
        reqwest::blocking::Client::builder()
            .user_agent(USER_AGENT)
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|err| format!("cannot prepare the request to crates.io: {err}"))
    }

    /// The token cargo publishes to crates.io with: `None` where the job has
    /// no ID token for crates.io, or has a `CARGO_REGISTRY_TOKEN`, which a
    /// crate's first publication needs and cargo then takes from the
    /// environment. The error says why the run has no usable token; it
    /// never holds a token.
    pub fn token() -> Result<Option<String>, String> {
        let Some(id_token) = set(ID_TOKEN) else {
            return Ok(None);
        };
        let registry_token = || {
            let set = set("CARGO_REGISTRY_TOKEN").is_some();
            if set {
                say(
                    "warning: CARGO_REGISTRY_TOKEN is set, so cargo publishes with it instead of \
                     crates.io's trusted publishing; delete the variable once crates.io trusts \
                     this project's pipeline",
                );
            }
            set
        };
        let mut asked = false;
        let token = session().token(Instant::now(), registry_token, || {
            asked = true;
            exchange(&id_token)
        });
        // Said once the session holds the token, so that it is revoked
        // however the run ends from here.
        if asked && token.is_ok() {
            say("Exchanged the job's ID token for a crates.io token.");
        }
        token
    }

    /// Writes a line to standard error, which may be closed: a run that
    /// holds a token goes on, and revokes it.
    fn say(line: &str) {
        use std::io::Write;
        let _ = writeln!(std::io::stderr(), "{line}");
    }

    /// Why crates.io refused the run's token, when it has expired.
    pub fn expiry() -> Option<String> {
        session().expiry(Instant::now())
    }

    /// Exchanges the job's ID token for a crates.io token.
    fn exchange(id_token: &str) -> Result<String, String> {
        let endpoint = endpoint();
        let refused = |reason: String| {
            let expiry = id_token_expiry(ID_TOKEN)
                .map(|expiry| format!("{expiry}; "))
                .unwrap_or_default();
            format!("{expiry}{reason}")
        };
        let response = client()?
            .post(&endpoint)
            .json(&serde_json::json!({ "jwt": id_token }))
            .send()
            .map_err(|err| {
                refused(format!(
                    "cannot reach {endpoint} to exchange the job's ID token: {}",
                    err.without_url()
                ))
            })?;
        let status = response.status();
        let body = response.text().map_err(|err| {
            refused(format!(
                "cannot read the answer of {endpoint} to the exchange of the job's ID token: {}",
                err.without_url()
            ))
        })?;
        if !status.is_success() {
            let answer: String = body.chars().take(2000).collect();
            return Err(refused(format!(
                "crates.io did not exchange the job's ID token (HTTP {}): {answer}",
                status.as_u16()
            )));
        }
        let exchanged = serde_json::from_str::<serde_json::Value>(&body)
            .ok()
            .and_then(|answer| answer.get("token")?.as_str().map(str::to_string))
            .filter(|token| !token.is_empty())
            .ok_or("crates.io answered the exchange of the job's ID token without a token")?;
        Ok(exchanged)
    }

    /// Revokes the run's token, if it holds one; the warning when crates.io
    /// does not revoke it.
    pub fn revoke() -> Option<String> {
        let token = session().end(Instant::now())?;
        let revoked = client().and_then(|client| {
            client
                .delete(endpoint())
                .bearer_auth(token)
                .send()
                .map_err(|err| err.without_url().to_string())
        });
        let problem = match revoked {
            Ok(response) if response.status().is_success() => {
                say("Revoked the crates.io token.");
                return None;
            }
            Ok(response) => format!("HTTP {}", response.status().as_u16()),
            Err(problem) => problem,
        };
        Some(format!(
            "crates.io did not revoke the token it exchanged for the job's ID token \
             ({problem}); the token expires {} minutes after the exchange",
            LIFETIME.as_secs() / 60
        ))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn exchanged(at: Instant) -> Session {
            let mut session = Session::Unasked;
            let token = session.token(at, || false, || Ok("cio".to_string()));
            assert_eq!(token, Ok(Some("cio".to_string())));
            session
        }

        #[test]
        fn one_exchange_serves_the_crates_of_its_lifetime() {
            let start = Instant::now();
            let mut session = exchanged(start);
            let later = start + LIFETIME - Duration::from_secs(1);
            let token = session.token(later, || false, || Err("exchanged again".to_string()));
            assert_eq!(token, Ok(Some("cio".to_string())));
            assert_eq!(session.expiry(later), None);
            assert_eq!(session.end(later), Some("cio".to_string()));
        }

        #[test]
        fn expired_token_publishes_no_further_crate_and_is_not_exchanged_again() {
            let start = Instant::now();
            let mut session = exchanged(start);
            let later = start + LIFETIME + Duration::from_secs(90);
            let refused = session
                .token(later, || false, || Ok("another".to_string()))
                .unwrap_err();
            assert!(
                refused.starts_with(
                    "the crates.io token that this run exchanged for the job's ID token expired \
                     90 seconds ago: it lives 30 minutes, and crates.io exchanges an ID token once"
                ),
                "{refused}"
            );
            assert!(refused.contains("run the job again"), "{refused}");
            // What a refused `cargo publish` is explained with.
            assert_eq!(session.expiry(later), Some(refused));
            // Nothing is left to revoke.
            assert_eq!(session.end(later), None);
        }

        #[test]
        fn failed_exchange_is_reported_to_every_crate_without_another_exchange() {
            let now = Instant::now();
            let mut session = Session::Unasked;
            let first = session.token(now, || false, || Err("the answer was lost".to_string()));
            assert_eq!(first, Err("the answer was lost".to_string()));
            let second = session.token(now, || false, || Err("JWT has already been used".into()));
            assert_eq!(second, Err("the answer was lost".to_string()));
            assert_eq!(session.end(now), None);
        }

        #[test]
        fn registry_token_is_asked_about_once() {
            let now = Instant::now();
            let mut session = Session::Unasked;
            let mut asked = 0;
            for _ in 0..2 {
                let token = session.token(
                    now,
                    || {
                        asked += 1;
                        true
                    },
                    || Err("exchanged".to_string()),
                );
                assert_eq!(token, Ok(None));
            }
            assert_eq!(asked, 1);
        }

        #[test]
        fn ended_session_gives_no_token() {
            let now = Instant::now();
            let mut session = exchanged(now);
            assert_eq!(session.end(now), Some("cio".to_string()));
            assert_eq!(session.end(now), None);
            let token = session.token(now, || false, || Ok("another".to_string()));
            assert!(token.is_err(), "{token:?}");
        }
    }
}

/// Whether the crate says `publish = false`, which cargo reports as an
/// empty list of registries: no registry takes it, and a unit of it is
/// released by its tag, its GitLab release and its release assets alone.
fn unpublished(package: &cargo_metadata::Package) -> bool {
    package
        .publish
        .as_ref()
        .is_some_and(|registries| registries.is_empty())
}

/// The registry a crate is published to: the only one `publish` names, as
/// `cargo publish` takes it, or `None` for the default one.
fn registry_of(
    package: &cargo_metadata::Package,
    file: &str,
) -> Result<Option<String>, AdapterError> {
    match package.publish.as_deref() {
        None => Ok(None),
        Some([registry]) => Ok(Some(registry.clone())),
        Some(registries) => Err(AdapterError::new(
            file,
            format!(
                "crate `{}` names the registries {} in `publish`, so it is unclear which one \
                 releases it; name one",
                package.name,
                registries
                    .iter()
                    .map(|registry| format!("`{registry}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        )),
    }
}

fn describe_registry(registry: Option<&str>) -> String {
    match registry {
        Some(registry) => format!("the Cargo registry `{registry}`"),
        None => "the default Cargo registry".to_string(),
    }
}

/// Whether cargo's message says the registry holds the version already.
fn already_published(message: &str) -> bool {
    message.contains("already exists") || message.contains("already uploaded")
}

/// The first cargo that packages the selected crates of a workspace
/// together, each against the new versions of the others.
const WORKSPACE_PACKAGING: Version = Version::new(1, 90, 0);

/// A reference from one crate the release publishes to another that names
/// a version, which packaging must resolve against the other's new
/// version. A development dependency without a version is dropped from the
/// package and needs nothing.
fn released_reference<'a>(packages: &[VersionQuery], edges: &'a [Edge]) -> Option<&'a Edge> {
    let released = |unit: &str| packages.iter().any(|query| query.unit.name == unit);
    edges.iter().find(|edge| {
        edge.range.is_some()
            && edge.dependent_unit.as_deref().is_some_and(released)
            && released(&edge.dependency)
    })
}

/// The version `cargo --version` reports.
fn cargo_version(output: &str) -> Result<Version, String> {
    output
        .split_whitespace()
        .nth(1)
        .and_then(|version| Version::parse(version).ok())
        .ok_or_else(|| {
            format!(
                "cannot tell the version of cargo from `cargo --version`: {}",
                output.trim()
            )
        })
}

/// Whether a cargo packages the selected crates together: from
/// [`WORKSPACE_PACKAGING`] on, its betas included, but not the nightlies of
/// that release, which partly predate the feature.
fn packages_together(found: &Version) -> bool {
    let release = Version::new(found.major, found.minor, found.patch);
    if found.pre.is_empty() || found.pre.as_str().starts_with("beta") {
        release >= WORKSPACE_PACKAGING
    } else {
        release > WORKSPACE_PACKAGING
    }
}

/// What a failed cargo said, `message`, from its first error on, without
/// the warnings and the status lines before it: its progress, and the
/// `Blocking waiting for file lock on …` it prints while another cargo holds
/// a lock it needs.
pub(super) fn cargo_errors(message: &str) -> String {
    let message = message.trim();
    match message
        .match_indices("error")
        .find(|(at, _)| *at == 0 || message[..*at].ends_with('\n'))
    {
        Some((at, _)) => message[at..].to_string(),
        None => message.to_string(),
    }
}

/// What `cargo info` says about a crate or a version of it.
enum Answer {
    Listed(String),
    NotListed,
    /// Cargo could not tell, as when it is offline or denied access.
    Unknown(String),
}

/// A temporary directory under the repository root with a package that is
/// its own workspace, for cargo to run in.
fn throwaway_package(root: &Path) -> Result<tempfile::TempDir, AdapterError> {
    let error = |err: std::io::Error| {
        AdapterError::new(
            "Cargo.toml",
            format!("cannot create a throwaway package for the registry queries: {err}"),
        )
    };
    let scratch = tempfile::Builder::new()
        .prefix(".cutwater-registry-")
        .tempdir_in(root)
        .map_err(error)?;
    std::fs::create_dir(scratch.path().join("src")).map_err(error)?;
    std::fs::write(scratch.path().join("src/lib.rs"), "").map_err(error)?;
    std::fs::write(
        scratch.path().join("Cargo.toml"),
        "[package]\nname = \"cutwater-registry-query\"\nversion = \"0.0.0\"\n\
         edition = \"2021\"\npublish = false\n\n[workspace]\n",
    )
    .map_err(error)?;
    Ok(scratch)
}

impl Location {
    fn new(file: String, keys: &[&str]) -> Location {
        Location {
            file,
            keys: keys.iter().map(ToString::to_string).collect(),
        }
    }
}

/// A Cargo workspace: its root manifest and its members, with their
/// manifests parsed.
struct Workspace {
    /// The root manifest relative to the repository root.
    root_manifest: String,
    /// The members' directories relative to the repository root.
    members: Vec<String>,
    /// The directories of the members with `publish = false`.
    unpublished: Vec<String>,
    manifests: HashMap<String, DocumentMut>,
}

/// A path dependency's target and requirement.
struct PathDependency {
    path: String,
    /// The directory the path names, relative to the repository root.
    dir: String,
    requirement: Option<String>,
    optional: bool,
    location: Location,
}

impl Workspace {
    /// The workspace of the manifest `manifest`, relative to `root`, as
    /// `cargo metadata`, or the cargo at `cargo`, reports it.
    fn load(root: &Path, manifest: &str, cargo: Option<&Path>) -> Result<Workspace, AdapterError> {
        let metadata = metadata(root, &root.join(manifest), cargo)?;
        let root_manifest = relative(
            root,
            &metadata.workspace_root.as_std_path().join("Cargo.toml"),
            manifest,
        )?;
        let mut members = Vec::new();
        let mut unpublished_members = Vec::new();
        for package in metadata.workspace_packages() {
            let dir = package
                .manifest_path
                .parent()
                .map(|dir| dir.as_std_path().to_path_buf())
                .unwrap_or_default();
            let dir = relative(root, &dir, manifest)?;
            if unpublished(package) {
                unpublished_members.push(dir.clone());
            }
            members.push(dir);
        }
        let mut manifests = HashMap::new();
        for file in members
            .iter()
            .map(|member| join(member, "Cargo.toml"))
            .chain([root_manifest.clone()])
        {
            if manifests.contains_key(&file) {
                continue;
            }
            let text = std::fs::read_to_string(root.join(&file))
                .map_err(|err| AdapterError::new(&file, format!("cannot read it: {err}")))?;
            let document: DocumentMut = text
                .parse()
                .map_err(|err: toml_edit::TomlError| AdapterError::new(&file, err.to_string()))?;
            manifests.insert(file, document);
        }
        Ok(Workspace {
            root_manifest,
            members,
            unpublished: unpublished_members,
            manifests,
        })
    }

    fn manifest(&self, file: &str) -> Result<&DocumentMut, AdapterError> {
        self.manifests
            .get(file)
            .ok_or_else(|| AdapterError::new(file, "is not a manifest of the workspace"))
    }

    /// The entry `key` of the dependency table at `keys` of the member at
    /// `member`, when it is a path dependency, inherited from the
    /// workspace or not.
    fn dependency(
        &self,
        member: &str,
        file: &str,
        keys: &[String],
        key: &str,
        entry: &Item,
    ) -> Result<Option<PathDependency>, AdapterError> {
        let Some(table) = entry.as_table_like() else {
            return Ok(None);
        };
        let optional = table
            .get("optional")
            .and_then(Item::as_bool)
            .unwrap_or_default();
        let (table, base, file, mut keys) = if table.get("workspace").and_then(Item::as_bool)
            == Some(true)
        {
            let inherited = string_keys(&["workspace", "dependencies", key]);
            let Some(table) = item_at(self.manifest(&self.root_manifest)?.as_item(), &inherited)
                .and_then(Item::as_table_like)
            else {
                return Ok(None);
            };
            let base = self
                .root_manifest
                .rsplit_once('/')
                .map_or(".", |(dir, _)| dir);
            (table, base, self.root_manifest.as_str(), inherited)
        } else {
            let mut keys = keys.to_vec();
            keys.push(key.to_string());
            (table, member, file, keys)
        };
        let Some(path) = table.get("path").and_then(Item::as_str) else {
            return Ok(None);
        };
        let Some(dir) = resolve_dir(base, path) else {
            return Ok(None);
        };
        let requirement = table
            .get("version")
            .and_then(Item::as_str)
            .map(str::to_string);
        if let Some(requirement) = &requirement {
            VersionReq::parse(requirement).map_err(|err| {
                AdapterError::new(
                    file,
                    format!(
                        "`{}.version` `{requirement}` is not a version requirement: {err}",
                        keys.join(".")
                    ),
                )
            })?;
        }
        keys.push("version".to_string());
        Ok(Some(PathDependency {
            path: path.to_string(),
            dir,
            requirement,
            optional,
            location: Location {
                file: file.to_string(),
                keys,
            },
        }))
    }
}

/// The dependency tables of a manifest, top-level and target-specific, with
/// their keys and the kind of their edges.
fn dependency_tables(manifest: &DocumentMut) -> Vec<(Vec<String>, EdgeKind, &dyn TableLike)> {
    fn add<'a>(
        tables: &mut Vec<(Vec<String>, EdgeKind, &'a dyn TableLike)>,
        prefix: &[String],
        parent: &'a dyn TableLike,
    ) {
        for (name, kind) in DEPENDENCY_TABLES {
            if let Some(table) = parent.get(name).and_then(Item::as_table_like) {
                let mut keys = prefix.to_vec();
                keys.push(name.to_string());
                tables.push((keys, kind, table));
            }
        }
    }
    let mut tables = Vec::new();
    add(&mut tables, &[], manifest.as_table());
    if let Some(targets) = manifest.get("target").and_then(Item::as_table_like) {
        for (cfg, target) in targets.iter() {
            if let Some(target) = target.as_table_like() {
                add(
                    &mut tables,
                    &["target".to_string(), cfg.to_string()],
                    target,
                );
            }
        }
    }
    tables
}

/// Whether a manifest value is `{ workspace = true }`.
fn inherits(item: &Item) -> bool {
    item.as_table_like()
        .and_then(|table| table.get("workspace"))
        .and_then(Item::as_bool)
        == Some(true)
}

fn string_keys(keys: &[&str]) -> Vec<String> {
    keys.iter().map(ToString::to_string).collect()
}

fn item_at<'a>(item: &'a Item, keys: &[String]) -> Option<&'a Item> {
    keys.iter()
        .try_fold(item, |item, key| item.as_table_like()?.get(key))
}

fn string_at(document: &DocumentMut, keys: &[&str]) -> Option<String> {
    item_at(document.as_item(), &string_keys(keys))?
        .as_str()
        .map(str::to_string)
}

/// Replaces the string at `keys` with `value`, keeping its surroundings;
/// `None` when there is no string there.
fn set_string(document: &mut DocumentMut, keys: &[String], value: &str) -> Option<()> {
    let item = keys.iter().try_fold(document.as_item_mut(), |item, key| {
        item.as_table_like_mut()?.get_mut(key)
    })?;
    let old = item.as_value_mut()?;
    old.as_str()?;
    let decor = old.decor().clone();
    let mut new = Value::from(value);
    *new.decor_mut() = decor;
    *old = new;
    Some(())
}

/// A requirement like `requirement` that matches `version`, keeping its
/// operator: `^`, `~`, `=`, `>`, `>=` and a bare requirement stay, one
/// bounded below and above becomes `>=<version>, <next major>`, and any
/// other becomes the bare version.
fn rewrite_requirement(requirement: &str, version: &str) -> String {
    let comparators = VersionReq::parse(requirement)
        .map(|requirement| requirement.comparators)
        .unwrap_or_default();
    let candidate = match comparators.as_slice() {
        [single] if single.op != Op::Wildcard => {
            let operator: String = requirement
                .trim()
                .chars()
                .take_while(|c| "^~=<>".contains(*c))
                .collect();
            format!("{operator}{version}")
        }
        [low, high]
            if matches!(low.op, Op::Greater | Op::GreaterEq)
                && matches!(high.op, Op::Less | Op::LessEq) =>
        {
            let next_major = Version::parse(version)
                .map(|version| version.major + 1)
                .unwrap_or_default();
            format!(">={version}, <{next_major}.0.0")
        }
        _ => version.to_string(),
    };
    let matches = VersionReq::parse(&candidate)
        .ok()
        .zip(Version::parse(version).ok())
        .is_some_and(|(requirement, version)| requirement.matches(&version));
    if matches {
        candidate
    } else {
        version.to_string()
    }
}

/// The publishable members of the workspace at `root`, asking `cargo`, or
/// the cargo `CARGO` names, when `cargo` is `None`.
fn discover(root: &Path, cargo: Option<&Path>) -> Result<Discovery, AdapterError> {
    let manifest = root.join("Cargo.toml");
    if !manifest.is_file() {
        return Ok(Discovery::default());
    }
    let metadata = metadata(root, &manifest, cargo)?;
    let mut units = Vec::new();
    for package in metadata.workspace_packages() {
        // Such a crate is a unit only when it is listed by hand.
        if unpublished(package) {
            continue;
        }
        let dir = package
            .manifest_path
            .parent()
            .map(|dir| dir.as_std_path().to_path_buf())
            .unwrap_or_default();
        units.push(DiscoveredUnit {
            name: package.name.to_string(),
            path: relative(root, &dir, "Cargo.toml")?,
        });
    }
    units.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.name.cmp(&b.name)));
    Ok(Discovery { units })
}

/// The package of a unit, as `cargo metadata` describes it.
fn package_of(root: &Path, unit: &UnitRef) -> Result<cargo_metadata::Package, AdapterError> {
    let file = join(&unit.path, "Cargo.toml");
    metadata(root, &root.join(&file), None)?
        .workspace_packages()
        .into_iter()
        .find(|package| {
            package
                .manifest_path
                .parent()
                .and_then(|dir| relative(root, dir.as_std_path(), &file).ok())
                .is_some_and(|dir| dir == unit.path)
        })
        .cloned()
        .ok_or_else(|| AdapterError::new(&file, format!("is not the package of `{}`", unit.name)))
}

/// `cargo metadata` of the workspace of `manifest`, run in `root`.
fn metadata(root: &Path, manifest: &Path, cargo: Option<&Path>) -> Result<Metadata, AdapterError> {
    let file = manifest
        .strip_prefix(root)
        .map(|file| file.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| "Cargo.toml".to_string());
    let mut command = MetadataCommand::new();
    command
        .manifest_path(manifest)
        .current_dir(root)
        .no_deps()
        // Reading manifests never needs the network.
        .other_options(vec!["--offline".to_string()]);
    for (key, value) in PLAIN_OUTPUT {
        command.env(key, value);
    }
    for name in super::job_credentials() {
        command.env_remove(name);
    }
    if let Some(cargo) = cargo {
        command.cargo_path(cargo);
    }
    command.exec().map_err(|err| match err {
        cargo_metadata::Error::Io(err) if err.kind() == std::io::ErrorKind::NotFound => {
            AdapterError::new(
                file,
                "Cargo units need `cargo metadata`, but cargo is not on the PATH; install cargo \
                 or turn Cargo discovery off",
            )
        }
        cargo_metadata::Error::CargoMetadata { stderr } => AdapterError::new(
            file,
            format!("`cargo metadata` failed: {}", cargo_errors(&stderr)),
        ),
        err => AdapterError::new(file, format!("`cargo metadata` failed: {err}")),
    })
}

/// `path` relative to `root`, with `/` separators; `.` for the root.
fn relative(root: &Path, path: &Path, file: &str) -> Result<String, AdapterError> {
    let root = canonical(root)?;
    let path = canonical(path)?;
    let Ok(relative) = path.strip_prefix(&root) else {
        return Err(AdapterError::new(
            file,
            format!(
                "the workspace reaches {}, outside the repository",
                path.display()
            ),
        ));
    };
    let parts: Vec<_> = relative
        .components()
        .map(|part| part.as_os_str().to_string_lossy())
        .collect();
    Ok(if parts.is_empty() {
        ".".to_string()
    } else {
        parts.join("/")
    })
}

fn canonical(path: &Path) -> Result<PathBuf, AdapterError> {
    std::fs::canonicalize(path).map_err(|err| {
        AdapterError::new(
            "Cargo.toml",
            format!("cannot resolve {}: {err}", path.display()),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::adapter::{ReferenceWrite, UnitRef, VersionWrite};

    fn write(root: &Path, file: &str, content: &str) {
        let path = root.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    /// A crate in `dir` with the extra manifest lines `extra`.
    fn package(root: &Path, dir: &str, name: &str, extra: &str) {
        let prefix = if dir == "." {
            String::new()
        } else {
            format!("{dir}/")
        };
        write(
            root,
            &format!("{prefix}Cargo.toml"),
            &format!(
                "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n{extra}"
            ),
        );
        write(root, &format!("{prefix}src/lib.rs"), "");
    }

    fn discover(root: &Path) -> Vec<(String, String)> {
        super::discover(root, None)
            .unwrap()
            .units
            .into_iter()
            .map(|unit| (unit.name, unit.path))
            .collect()
    }

    fn units(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(name, path)| (name.to_string(), path.to_string()))
            .collect()
    }

    #[test]
    fn cargo_versions_that_package_workspace_crates_together() {
        let version = |output: &str| cargo_version(output).unwrap();
        for (output, together) in [
            ("cargo 1.89.0 (c24e10642 2025-06-23)", false),
            ("cargo 1.90.0-nightly (930b4f62c 2025-06-28)", false),
            ("cargo 1.90.0-beta.5 (840b83a10 2025-07-30)", true),
            ("cargo 1.90.0 (840b83a10 2025-07-30)", true),
            ("cargo 1.91.0-nightly (623d53683 2025-08-22)", true),
            ("cargo 1.99.1 (5f94df478 2026-08-27)\n", true),
        ] {
            assert_eq!(packages_together(&version(output)), together, "{output}");
        }
        assert!(
            cargo_version("not cargo")
                .unwrap_err()
                .contains("cannot tell the version of cargo")
        );
    }

    #[test]
    fn only_versioned_references_between_released_crates_need_packaging_together() {
        let unit = |name: &str| VersionQuery {
            unit: UnitRef {
                name: name.to_string(),
                path: format!("crates/{name}"),
            },
            version: "2.0.0".to_string(),
        };
        let edge = |dependent: &str, dependency: &str, kind, range: Option<&str>| Edge {
            dependent_path: format!("crates/{dependent}"),
            dependent_unit: Some(dependent.to_string()),
            dependency: dependency.to_string(),
            kind,
            reference: String::new(),
            range: range.map(str::to_string),
            follows: false,
            published_first: range.is_some(),
            location: Location::new(format!("crates/{dependent}/Cargo.toml"), &["dependencies"]),
        };
        let both = [unit("a"), unit("b")];
        for kind in [
            EdgeKind::Runtime,
            EdgeKind::Optional,
            EdgeKind::Build,
            EdgeKind::Development,
        ] {
            let edges = [edge("b", "a", kind, Some("2.0.0"))];
            assert!(released_reference(&both, &edges).is_some(), "{kind}");
            assert!(released_reference(&both[..1], &edges).is_none(), "{kind}");
        }
        let unversioned = [edge("b", "a", EdgeKind::Development, None)];
        assert!(released_reference(&both, &unversioned).is_none());
    }

    #[test]
    fn workspace_members_except_unpublished_ones() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        write(
            root,
            "Cargo.toml",
            "[workspace]\nmembers = [\"crates/*\", \"tools/xtask\"]\nexclude = [\"crates/scratch\"]\n\
             [workspace.package]\npublish = false\n",
        );
        package(root, "crates/core", "core", "");
        package(
            root,
            "crates/billing",
            "billing",
            "publish = [\"internal\"]\n",
        );
        package(
            root,
            "crates/inherits",
            "inherits",
            "publish.workspace = true\n",
        );
        package(root, "crates/scratch", "scratch", "[workspace]\n");
        write(root, "crates/README.md", "not a crate");
        package(root, "tools/xtask", "xtask", "publish = false\n");
        assert_eq!(
            discover(root),
            units(&[("billing", "crates/billing"), ("core", "crates/core")])
        );
    }

    #[test]
    fn root_package_and_its_path_dependencies_are_members() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        package(
            root,
            ".",
            "app",
            "[dependencies]\ncore = { path = \"libs/core\" }\n[workspace]\n",
        );
        package(root, "libs/core", "core", "");
        assert_eq!(
            discover(root),
            units(&[("app", "."), ("core", "libs/core")])
        );
    }

    #[test]
    fn single_crate() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        package(root, ".", "billing", "");
        package(root, "examples/demo", "demo", "");
        assert_eq!(discover(root), units(&[("billing", ".")]));
    }

    #[test]
    fn cargo_errors_name_the_manifest() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        write(root, "Cargo.toml", "[workspace]\nmembers = [\"core\"]\n");
        let err = super::discover(root, None).unwrap_err();
        assert_eq!(err.file, "Cargo.toml");
        assert!(
            err.message.contains("`cargo metadata` failed"),
            "{}",
            err.message
        );
    }

    #[test]
    fn cargo_errors_leave_out_what_comes_before_them() {
        assert_eq!(
            cargo_errors(
                "    Blocking waiting for file lock on package cache\n    Updating crates.io \
                 index\nwarning: unused manifest key: package.extra\nerror: failed to select a \
                 version\n\nCaused by:\n  no matching package\n"
            ),
            "error: failed to select a version\n\nCaused by:\n  no matching package"
        );
    }

    #[test]
    fn missing_cargo_is_named() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        package(root, ".", "billing", "");
        let err = super::discover(root, Some(&root.join("no-cargo-here"))).unwrap_err();
        assert!(
            err.message.contains("cargo is not on the PATH"),
            "{}",
            err.message
        );
    }

    fn unit(name: &str, path: &str) -> UnitRef {
        UnitRef {
            name: name.to_string(),
            path: path.to_string(),
        }
    }

    /// A workspace whose crates inherit its version, and whose `api` uses
    /// `core` in every way.
    fn workspace(root: &Path) -> Vec<UnitRef> {
        write(
            root,
            "Cargo.toml",
            "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"3\"\n\n[workspace.package]\n\
             version = \"1.2.0\" # shared\nedition = \"2024\"\n\n[workspace.dependencies]\n\
             core = { path = \"crates/core\", version = \"1.2\" }\n",
        );
        package(root, "crates/core", "core", "");
        write(
            root,
            "crates/core/Cargo.toml",
            "[package]\nname = \"core\"\nversion.workspace = true\nedition.workspace = true\n",
        );
        write(
            root,
            "crates/api/Cargo.toml",
            "[package]\nname = \"api\"\nversion = \"0.3.0\"\nedition = \"2024\"\n\n\
             [dependencies]\ncore = { workspace = true, optional = true }\n\n\
             [build-dependencies]\nbuild-core = { package = \"core\", path = \"../core\", version = \"^1.2.0\" }\n\n\
             [target.'cfg(unix)'.dependencies.core]\npath = \"../core\"\nversion = \">=1.0, <2.0\"\n\n\
             [dev-dependencies]\ncore = { path = \"../core\" }\n",
        );
        write(root, "crates/api/src/lib.rs", "");
        package(
            root,
            "crates/tool",
            "tool",
            "publish = false\n[dependencies]\ncore = { path = \"../core\", version = \"~1.2\" }\n",
        );
        vec![unit("api", "crates/api"), unit("core", "crates/core")]
    }

    fn inspect(root: &Path, units: Vec<UnitRef>) -> Inspection {
        Cargo
            .inspect(&InspectRequest {
                root: root.to_path_buf(),
                units,
                released: Vec::new(),
            })
            .unwrap()
    }

    #[test]
    fn versions_and_edges() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let inspection = inspect(root, workspace(root));
        let versions: Vec<String> = inspection
            .units
            .iter()
            .map(|unit| format!("{} {} at {}", unit.name, unit.version, unit.location))
            .collect();
        assert_eq!(
            versions,
            [
                "api 0.3.0 at crates/api/Cargo.toml `package.version`",
                "core 1.2.0 at Cargo.toml `workspace.package.version`",
            ]
        );
        let edges: Vec<String> = inspection
            .edges
            .iter()
            .map(|edge| {
                format!(
                    "{} ({:?}) -> {} {}: {:?}{} at {}",
                    edge.dependent_path,
                    edge.dependent_unit,
                    edge.dependency,
                    edge.kind,
                    edge.range,
                    if edge.published_first {
                        ", published first"
                    } else {
                        ""
                    },
                    edge.location
                )
            })
            .collect();
        expect_test::expect![[r#"
            [
                "crates/api (Some(\"api\")) -> core optional: Some(\"1.2\"), published first at Cargo.toml `workspace.dependencies.core.version`",
                "crates/api (Some(\"api\")) -> core build: Some(\"^1.2.0\"), published first at crates/api/Cargo.toml `build-dependencies.build-core.version`",
                "crates/api (Some(\"api\")) -> core development: None at crates/api/Cargo.toml `dev-dependencies.core.version`",
                "crates/api (Some(\"api\")) -> core runtime: Some(\">=1.0, <2.0\"), published first at crates/api/Cargo.toml `target.cfg(unix).dependencies.core.version`",
                "crates/tool (None) -> core runtime: Some(\"~1.2\"), published first at crates/tool/Cargo.toml `dependencies.core.version`",
            ]
        "#]].assert_debug_eq(&edges);
    }

    #[test]
    fn writes_keep_the_manifests() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let units = workspace(root);
        let inspection = inspect(root, units.clone());
        let references = inspection
            .edges
            .into_iter()
            .filter(|edge| edge.range.is_some())
            .map(|edge| ReferenceWrite {
                edge,
                version: "2.0.0".to_string(),
            })
            .collect();
        let writes = Cargo
            .write(&WriteRequest {
                root: root.to_path_buf(),
                units,
                versions: vec![
                    VersionWrite {
                        unit: "core".to_string(),
                        version: "2.0.0".to_string(),
                    },
                    VersionWrite {
                        unit: "api".to_string(),
                        version: "0.3.1".to_string(),
                    },
                ],
                references,
            })
            .unwrap();
        let text: String = writes
            .files
            .iter()
            .map(|file| format!("--- {}\n{}", file.path, file.content))
            .collect();
        expect_test::expect![[r#"
            --- Cargo.toml
            [workspace]
            members = ["crates/*"]
            resolver = "3"

            [workspace.package]
            version = "2.0.0" # shared
            edition = "2024"

            [workspace.dependencies]
            core = { path = "crates/core", version = "2.0.0" }
            --- crates/api/Cargo.toml
            [package]
            name = "api"
            version = "0.3.1"
            edition = "2024"

            [dependencies]
            core = { workspace = true, optional = true }

            [build-dependencies]
            build-core = { package = "core", path = "../core", version = "^2.0.0" }

            [target.'cfg(unix)'.dependencies.core]
            path = "../core"
            version = ">=2.0.0, <3.0.0"

            [dev-dependencies]
            core = { path = "../core" }
            --- crates/tool/Cargo.toml
            [package]
            name = "tool"
            version = "0.1.0"
            edition = "2024"
            publish = false
            [dependencies]
            core = { path = "../core", version = "~2.0.0" }
        "#]]
        .assert_eq(&text);
    }

    #[test]
    fn units_sharing_a_version_need_the_same_one() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        workspace(root);
        write(
            root,
            "crates/api/Cargo.toml",
            "[package]\nname = \"api\"\nversion.workspace = true\nedition = \"2024\"\n",
        );
        let err = Cargo
            .write(&WriteRequest {
                root: root.to_path_buf(),
                units: vec![unit("api", "crates/api"), unit("core", "crates/core")],
                versions: vec![
                    VersionWrite {
                        unit: "core".to_string(),
                        version: "2.0.0".to_string(),
                    },
                    VersionWrite {
                        unit: "api".to_string(),
                        version: "1.2.1".to_string(),
                    },
                ],
                references: Vec::new(),
            })
            .unwrap_err();
        assert!(
            err.message
                .contains("share their version through Cargo.toml `workspace.package.version`"),
            "{}",
            err.message
        );
    }

    #[test]
    fn requirements() {
        let accepts = |range: &str, version: &str| {
            Cargo
                .accepts(&AcceptsRequest {
                    range: range.to_string(),
                    version: version.to_string(),
                    file: "Cargo.toml".to_string(),
                })
                .unwrap()
        };
        assert!(accepts("1.2", "1.9.0"));
        assert!(!accepts("1.2", "2.0.0"));
        assert!(!accepts("1.2", "1.5.0-beta.0"));
        assert!(accepts("^1.5.0-beta.0", "1.5.0-beta.1"));
        for (requirement, rewritten) in [
            ("1.2", "2.0.0"),
            ("^1.2", "^2.0.0"),
            ("~1.2", "~2.0.0"),
            ("=1.2.0", "=2.0.0"),
            (">=1.0, <2.0", ">=2.0.0, <3.0.0"),
            ("1.*", "2.0.0"),
            ("<2.0", "2.0.0"),
        ] {
            assert_eq!(
                rewrite_requirement(requirement, "2.0.0"),
                rewritten,
                "{requirement}"
            );
        }
    }
}
