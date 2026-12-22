//! The npm adapter.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use jsonc_parser::ParseOptions;
use jsonc_parser::cst::CstRootNode;
use nodejs_semver::{Range, Version};
use serde::Deserialize;
use serde_json::Value;

use super::pnpm::{PNPM_WORKSPACE, PnpmWorkspace, set_catalog_entry};
use super::walk::{PNPM_MANIFESTS, npm_dirs, pnpm_dirs};
use super::{
    AcceptsRequest, Adapter, AdapterError, Adoption, DiscoverRequest, DiscoveredUnit, Discovery,
    Edge, EdgeKind, FileWrite, InspectRequest, Inspection, Location, LockfileRequest, Lockfiles,
    NPM_ID_TOKEN, PackageProblem, PrepareRequest, Prepared, Publication, Publications,
    PublishCheckRequest, PublishOutcome, PublishRequest, Published, PublishedRequest, Publishing,
    SIGSTORE_ID_TOKEN, Tools, ToolsRequest, UnitRef, UnitVersion, WriteRequest, Writes,
    id_token_expiry, join, nearest_lockfiles, publication, run_tool, run_tool_with,
};

pub struct Npm;

#[derive(Deserialize)]
struct PackageJson {
    name: Option<String>,
    #[serde(default)]
    private: Value,
    workspaces: Option<Value>,
}

/// The dependency tables of a `package.json` and the kind of their edges.
const DEPENDENCY_TABLES: [(&str, EdgeKind); 4] = [
    ("dependencies", EdgeKind::Runtime),
    ("peerDependencies", EdgeKind::Peer),
    ("optionalDependencies", EdgeKind::Optional),
    ("devDependencies", EdgeKind::Development),
];

/// The lockfiles of npm and pnpm, with the commands that refresh them
/// without installing anything or running scripts. In CI pnpm would refuse
/// to change its lockfile without `--no-frozen-lockfile`.
const LOCKFILES: [(&str, &[&str]); 3] = [
    (
        "pnpm-lock.yaml",
        &[
            "pnpm",
            "install",
            "--lockfile-only",
            "--no-frozen-lockfile",
            "--ignore-scripts",
        ],
    ),
    (
        "package-lock.json",
        &[
            "npm",
            "install",
            "--package-lock-only",
            "--ignore-scripts",
            "--no-audit",
            "--no-fund",
        ],
    ),
    (
        "npm-shrinkwrap.json",
        &[
            "npm",
            "install",
            "--package-lock-only",
            "--ignore-scripts",
            "--no-audit",
            "--no-fund",
        ],
    ),
];

impl Adapter for Npm {
    fn discover(&self, request: &DiscoverRequest) -> Result<Discovery, AdapterError> {
        let root = &request.root;
        let mut units = Vec::new();
        for dir in workspace_dirs(root)? {
            let manifest = package_json(root, &dir)?;
            // npm publishes neither a private package nor one without a name.
            if truthy(&manifest.private) {
                continue;
            }
            if let Some(name) = manifest.name {
                units.push(DiscoveredUnit { name, path: dir });
            }
        }
        Ok(Discovery { units })
    }

    fn inspect(&self, request: &InspectRequest) -> Result<Inspection, AdapterError> {
        let root = &request.root;
        let mut dirs = workspace_dirs(root)?;
        dirs.extend(request.units.iter().map(|unit| unit.path.clone()));
        let mut manifests = BTreeMap::new();
        for dir in dirs {
            let file = join(&dir, "package.json");
            let manifest: Value = serde_json::from_str(&read(root, &file)?)
                .map_err(|err| AdapterError::new(&file, err.to_string()))?;
            manifests.insert(dir, manifest);
        }

        let mut units = Vec::new();
        // The units by package name, with their versions.
        let mut by_package: HashMap<&str, (&str, &str, Version)> = HashMap::new();
        for unit in &request.units {
            let file = join(&unit.path, "package.json");
            let manifest = &manifests[&unit.path];
            let field = |key: &str| {
                manifest.get(key).and_then(Value::as_str).ok_or_else(|| {
                    AdapterError::new(
                        &file,
                        format!(
                            "unit `{}` needs a `{key}` string in its package.json",
                            unit.name
                        ),
                    )
                })
            };
            let package = field("name")?;
            let version = field("version")?;
            let parsed = strict_version(version).ok_or_else(|| {
                AdapterError::new(
                    &file,
                    format!("`version` `{version}` is not a semantic version"),
                )
            })?;
            if let Some((other, _, _)) =
                by_package.insert(package, (&unit.name, &unit.path, parsed))
            {
                return Err(AdapterError::new(
                    &file,
                    format!(
                        "units `{other}` and `{}` are both the package `{package}`",
                        unit.name
                    ),
                ));
            }
            units.push(UnitVersion {
                name: unit.name.clone(),
                package: package.to_string(),
                holds_release: true,
                version: version.to_string(),
                location: Location {
                    file,
                    keys: vec!["version".to_string()],
                },
            });
        }

        let catalogs = PnpmWorkspace::load(root)?;
        let unit_at: HashMap<&str, &str> = request
            .units
            .iter()
            .map(|unit| (unit.path.as_str(), unit.name.as_str()))
            .collect();
        let mut edges = Vec::new();
        for (dir, manifest) in &manifests {
            let file = join(dir, "package.json");
            for (table, kind) in DEPENDENCY_TABLES {
                let Some(dependencies) = manifest.get(table).and_then(Value::as_object) else {
                    continue;
                };
                for (package, reference) in dependencies {
                    let Some((unit, unit_dir, version)) = by_package.get(package.as_str()) else {
                        continue;
                    };
                    let Some(reference) = reference.as_str() else {
                        return Err(AdapterError::new(
                            &file,
                            format!("`{table}.{package}` is not a string"),
                        ));
                    };
                    if unit_dir == dir {
                        continue;
                    }
                    let location = Location {
                        file: file.clone(),
                        keys: vec![table.to_string(), package.clone()],
                    };
                    let Some(resolved) =
                        resolve(reference, version, location, package, catalogs.as_ref()).map_err(
                            |problem| {
                                AdapterError::new(&file, format!("`{table}.{package}`: {problem}"))
                            },
                        )?
                    else {
                        continue;
                    };
                    edges.push(Edge {
                        dependent_path: dir.clone(),
                        dependent_unit: unit_at.get(dir.as_str()).map(|name| name.to_string()),
                        dependency: unit.to_string(),
                        kind,
                        reference: reference.to_string(),
                        range: Some(resolved.range),
                        follows: resolved.follows,
                        published_first: false,
                        location: resolved.location,
                    });
                }
            }
        }
        Ok(Inspection {
            units,
            edges,
            problems: Vec::new(),
            no_registry: Vec::new(),
        })
    }

    fn accepts(&self, request: &AcceptsRequest) -> Result<bool, AdapterError> {
        let range = Range::parse(&request.range).map_err(|err| {
            AdapterError::new(
                "",
                format!("`{}` is not an npm range: {err}", request.range),
            )
        })?;
        let version = Version::parse(&request.version).map_err(|err| {
            AdapterError::new(
                &request.file,
                format!("`{}` is not a version: {err}", request.version),
            )
        })?;
        Ok(range.satisfies(&version))
    }

    fn write(&self, request: &WriteRequest) -> Result<Writes, AdapterError> {
        let root = &request.root;
        // The new value of each location, by file.
        let mut edits: BTreeMap<String, BTreeMap<Vec<String>, String>> = BTreeMap::new();
        for write in &request.versions {
            let unit = request
                .units
                .iter()
                .find(|unit| unit.name == write.unit)
                .ok_or_else(|| {
                    AdapterError::new("package.json", format!("unknown unit `{}`", write.unit))
                })?;
            edits
                .entry(join(&unit.path, "package.json"))
                .or_default()
                .insert(vec!["version".to_string()], write.version.clone());
        }
        for write in &request.references {
            let edge = &write.edge;
            let range = edge.range.as_deref().unwrap_or_default();
            let new_range = rewrite_range(range, &write.version);
            // A catalog entry holds the range itself; a package.json entry
            // the reference, which may carry the `workspace:` protocol.
            let value = if edge.location.file == PNPM_WORKSPACE {
                new_range
            } else if edge.reference.starts_with("workspace:") {
                format!("workspace:{new_range}")
            } else {
                new_range
            };
            edits
                .entry(edge.location.file.clone())
                .or_default()
                .insert(edge.location.keys.clone(), value);
        }

        let mut files = Vec::new();
        for (file, values) in edits {
            let text = read(root, &file)?;
            let content = if file == PNPM_WORKSPACE {
                let mut content = text.clone();
                for (keys, value) in &values {
                    content = set_catalog_entry(&content, keys, value)?;
                }
                content
            } else {
                set_json_strings(&file, &text, &values)?
            };
            if content != text {
                files.push(FileWrite {
                    path: file,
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

    fn published(&self, request: &PublishedRequest) -> Result<Publications, AdapterError> {
        let root = &request.root;
        let token = Token::named(&request.publishing);
        let mut units = Vec::new();
        for query in &request.queries {
            let target = Target::of(root, &query.unit)?;
            let registry = target.describe();
            let unanswered = |problem: String| Publication {
                problem: Some(problem),
                ..publication(&query.unit.name, &query.version, target.describe(), &[])
            };
            // A registry the token cannot be bound to is a mistake of the
            // configuration, not a registry that did not answer.
            let credentials = Credentials::of(token.as_ref(), root, &target)
                .map_err(|problem| AdapterError::new(&target.file, problem))?;
            let mut command = std::process::Command::new("npm");
            command
                .args(["view", &target.name, "versions", "--json"])
                .args(target.registry_args())
                .args(credentials.args())
                .current_dir(root);
            let output = run_tool_with(
                &mut command,
                "npm",
                &target.file,
                "asking the registry",
                &credentials.variables(&[]),
            )?;
            units.push(match npm_versions(&output) {
                Ok(versions) => publication(&query.unit.name, &query.version, registry, &versions),
                Err(problem) => unanswered(format!(
                    "`npm view {} versions`: {}",
                    target.name,
                    credentials.redact(&problem)
                )),
            });
        }
        Ok(Publications { units })
    }

    /// Packs each package with the workspace's package manager, running the
    /// lifecycle scripts packing runs, and reads the packed `package.json`.
    /// pnpm resolves `workspace:` references from the installed workspace,
    /// so the workspace must be installed.
    fn prepare(&self, request: &PrepareRequest) -> Result<Prepared, AdapterError> {
        let root = &request.root;
        let mut units_by_package = HashMap::new();
        for unit in &request.units {
            let name = package_json(root, &unit.path)?.name.ok_or_else(|| {
                AdapterError::new(join(&unit.path, "package.json"), "has no `name` string")
            })?;
            units_by_package.insert(name, unit.name.clone());
        }
        let released: HashMap<&str, &str> = request
            .released
            .iter()
            .map(|write| (write.unit.as_str(), write.version.as_str()))
            .collect();
        let tool = package_manager(root);
        let mut problems = Vec::new();
        for package in &request.packages {
            let file = join(&package.unit.path, "package.json");
            let problem = |message: String| PackageProblem {
                units: vec![package.unit.name.clone()],
                message,
            };
            let packed = match pack(root, &package.unit, tool, None)? {
                Ok(packed) => packed,
                Err(message) => {
                    problems.push(problem(message));
                    continue;
                }
            };
            let packed = read_packed(&packed.archive)
                .map_err(|message| AdapterError::new(&file, message))?
                .manifest;
            problems.extend(
                check_packed(&packed, &package.version, &units_by_package, &released)
                    .into_iter()
                    .map(problem),
            );
        }
        Ok(Prepared { problems })
    }

    fn publishing_tools(&self, request: &ToolsRequest) -> Result<Tools, AdapterError> {
        let mut tools = vec![package_manager(&request.root).to_string()];
        if !tools.iter().any(|tool| tool == "npm") {
            tools.push("npm".to_string());
        }
        Ok(Tools { tools })
    }

    /// Fails where the configuration names a token variable that is not
    /// set and the job has no ID token for npm's trusted publishing either.
    /// Then, where the run still publishes, packs every package with the
    /// workspace's package manager, as `prepare` does, and fails where an
    /// archive holds another version than the release or lacks a file its
    /// unit requires. The archives stay in the run's directory, and
    /// `publish` publishes them: what was checked is what is published.
    fn check_publishing(&self, request: &PublishCheckRequest) -> Result<Prepared, AdapterError> {
        let root = &request.root;
        let mut problems = Vec::new();
        if request.packages.is_empty() {
            return Ok(Prepared { problems });
        }
        if let Some(variable) = &request.publishing.token_variable {
            match (set(variable), set(NPM_ID_TOKEN)) {
                (None, None) => problems.push(PackageProblem {
                    units: request
                        .packages
                        .iter()
                        .map(|package| package.unit.name.clone())
                        .collect(),
                    message: format!(
                        "`npm.token-variable` names {variable}, which is not set in this job, \
                         and the job has no ID token {NPM_ID_TOKEN} for npm's trusted publishing \
                         either, so npm would publish without credentials; give the job \
                         {variable}"
                    ),
                }),
                // npm says which of the two it used only in its verbose
                // log.
                (Some(_), Some(_)) => say(&format!(
                    "warning: the job holds both {variable} and {NPM_ID_TOKEN}: npm tries trusted \
                     publishing first and publishes with the token in {variable} where the \
                     registry trusts this pipeline for no such package, without saying which it \
                     used; delete {variable} once every package has its trusted publisher"
                )),
                _ => {}
            }
        }
        if !request.packing {
            return Ok(Prepared { problems });
        }
        let tool = package_manager(root);
        for package in &request.packages {
            let unit = &package.unit;
            let file = join(&unit.path, "package.json");
            let mut problem = |message: String| {
                problems.push(PackageProblem {
                    units: vec![unit.name.clone()],
                    message,
                });
            };
            let dir = kept_archive_dir(&request.work, unit);
            let packed = match pack(root, unit, tool, Some(&dir))? {
                Ok(packed) => packed,
                Err(message) => {
                    problem(message);
                    continue;
                }
            };
            let packed = read_packed(&packed.archive)
                .map_err(|message| AdapterError::new(&file, message))?;
            let packed_version = packed.manifest.get("version").and_then(Value::as_str);
            if packed_version != Some(package.version.as_str()) {
                problem(format!(
                    "the packed package.json has the version {}, but the release is {}",
                    packed_version.unwrap_or("(none)"),
                    package.version
                ));
            }
            let missing: Vec<&String> = request
                .publishing
                .required_files
                .get(&unit.name)
                .into_iter()
                .flatten()
                .filter(|file| !packed.files.contains(file.as_str()))
                .collect();
            if !missing.is_empty() {
                let them = if missing.len() == 1 { "it" } else { "them" };
                problem(format!(
                    "the packed archive lacks {}, which `required-files` names; build or stage \
                     {them} before `publish`, and see that the package's `files` and \
                     `.npmignore` let npm pack {them}",
                    missing
                        .iter()
                        .map(|file| format!("`{file}`"))
                        .collect::<Vec<_>>()
                        .join(", "),
                ));
            }
        }
        Ok(Prepared { problems })
    }

    /// Publishes, with `npm publish`, the archive that `check_publishing`
    /// packed and checked, and nothing else: without that archive it fails.
    /// Where the configuration names a token variable that is set, npm
    /// takes the registry's token from it; otherwise npm handles tokens as
    /// the environment configures them. Trusted publishing and provenance
    /// are npm's either way, and only this command receives the job's ID
    /// tokens for them. The distribution tag follows [`dist_tag`].
    fn publish(&self, request: &PublishRequest) -> Result<Published, AdapterError> {
        let root = &request.root;
        let unit = &request.package.unit;
        let target = Target::of(root, unit)?;
        let archive = kept_archive(&kept_archive_dir(&request.work, unit)).ok_or_else(|| {
            AdapterError::new(
                &target.file,
                "the check before the publications left no archive of the package in the run's \
                 directory, and a package is published only as the archive that was checked",
            )
        })?;
        let published = |outcome: PublishOutcome, dist_tag: Option<String>| Published {
            unit: unit.name.clone(),
            registry: target.describe(),
            outcome,
            dist_tag,
        };
        let failed = |message: String| published(PublishOutcome::Failed { message }, None);
        let token = Token::named(&request.publishing);
        let credentials = Credentials::of(token.as_ref(), root, &target)
            .map_err(|problem| AdapterError::new(&target.file, problem))?;
        let version = match semver::Version::parse(&request.package.version) {
            Ok(version) => version,
            Err(err) => {
                return Ok(failed(format!(
                    "`{}` is not a semantic version: {err}",
                    request.package.version
                )));
            }
        };
        let latest = if version.pre.is_empty() {
            let mut command = std::process::Command::new("npm");
            command
                .args(["view", &target.name, "dist-tags", "--json"])
                .args(target.registry_args())
                .args(credentials.args())
                .current_dir(root);
            let output = run_tool_with(
                &mut command,
                "npm",
                &target.file,
                "asking the registry",
                &credentials.variables(&[]),
            )?;
            match npm_latest(&output) {
                Ok(latest) => latest,
                Err(problem) => {
                    return Ok(failed(format!(
                        "`npm view {} dist-tags`: {}",
                        target.name,
                        credentials.redact(&problem)
                    )));
                }
            }
        } else {
            None
        };
        let dist_tag = match dist_tag(&version, latest.as_ref()) {
            Ok(tag) => tag,
            Err(problem) => return Ok(failed(problem)),
        };
        let mut command = std::process::Command::new("npm");
        command
            .arg("publish")
            .arg(&archive)
            .args(["--tag", &dist_tag])
            .args(target.registry_args())
            .args(credentials.args())
            .current_dir(root);
        let output = run_tool_with(
            &mut command,
            "npm",
            &target.file,
            "publishing it",
            &credentials.variables(&[NPM_ID_TOKEN, SIGSTORE_ID_TOKEN]),
        )?;
        let outcome = if output.status.success() {
            PublishOutcome::Published
        } else {
            let message = credentials.redact(&super::tool_message(&output));
            if already_published(&message) {
                PublishOutcome::AlreadyPresent { message }
            } else {
                // npm's trusted publishing exchanges NPM_ID_TOKEN as it
                // publishes each package, and signs the provenance with
                // SIGSTORE_ID_TOKEN; with an expired one npm reports only
                // that it lacks authentication.
                let expiry = [NPM_ID_TOKEN, SIGSTORE_ID_TOKEN]
                    .into_iter()
                    .find_map(id_token_expiry)
                    .map(|expiry| format!("{expiry}; "))
                    .unwrap_or_default();
                PublishOutcome::Failed {
                    message: format!("{expiry}`npm publish` failed: {message}"),
                }
            }
        };
        Ok(published(outcome, Some(dist_tag)))
    }
}

/// npm's public registry, where npm publishes a package that names none.
const DEFAULT_REGISTRY: &str = "https://registry.npmjs.org/";

/// Writes a line to standard error, which may be closed.
fn say(line: &str) {
    use std::io::Write;
    let _ = writeln!(std::io::stderr(), "{line}");
}

/// The value of the environment variable `name`; `None` for one that is
/// unset or empty, as GitLab leaves a variable it does not give the job.
fn set(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

/// The registry token the configuration names by its variable, while the
/// variable is set. Its value stays in this process: it reaches npm only
/// through the environment npm inherits, and nothing this adapter writes.
struct Token {
    variable: String,
    value: String,
}

impl Token {
    fn named(publishing: &Publishing) -> Option<Token> {
        let variable = publishing.token_variable.as_ref()?;
        Some(Token {
            value: set(variable)?,
            variable: variable.clone(),
        })
    }
}

/// npm's user configuration for one command, which names the token's
/// variable for the target's registry. The file exists from before the
/// command until this value is dropped, on every way out.
struct Credentials<'t> {
    token: Option<&'t Token>,
    file: Option<tempfile::NamedTempFile>,
}

impl<'t> Credentials<'t> {
    /// Without a token, npm reads the configuration of its environment.
    /// With one, the token is bound to the registry the package names, or,
    /// for a package that names none, to npm's public registry, and then
    /// only where npm's own configuration sends the package there as well:
    /// the file takes the place of `~/.npmrc`, so a registry that only
    /// that file names would otherwise be left for the public one, with
    /// this token. Every failure is a mistake of the configuration.
    fn of(
        token: Option<&'t Token>,
        root: &Path,
        target: &Target,
    ) -> Result<Credentials<'t>, String> {
        let Some(token) = token else {
            return Ok(Credentials {
                token: None,
                file: None,
            });
        };
        let registry = match &target.registry {
            Some(registry) => registry.as_str(),
            None => {
                let found = registry_in_effect(root, target)?;
                if found.is_empty() {
                    return Err(format!(
                        "`npm.token-variable` names {}, and the package names no registry, but \
                         npm's configuration sets `registry` to nothing, so npm has no registry \
                         to send it to: give `registry` a URL or remove it where npm's \
                         configuration sets it, such as the project's `.npmrc`, or set \
                         `publishConfig.registry` in {}",
                        token.variable, target.file
                    ));
                }
                if with_slash(&found) != DEFAULT_REGISTRY {
                    // A URL npm's configuration holds may carry
                    // credentials, and is repeated only when it has none.
                    let named = match credentials_key(&found) {
                        Ok(_) => format!("`{found}`"),
                        Err(_) => "a registry of its own".to_string(),
                    };
                    return Err(format!(
                        "`npm.token-variable` names {}, and the package names no registry, but \
                         npm's configuration sends it to {named}, not to {DEFAULT_REGISTRY}. \
                         With the variable set, npm no longer reads `~/.npmrc`, so the registry \
                         belongs in the package: set `publishConfig.registry` in {}",
                        token.variable, target.file
                    ));
                }
                DEFAULT_REGISTRY
            }
        };
        let key = credentials_key(registry).map_err(|problem| {
            format!(
                "`npm.token-variable` names {} for the registry of {}, but {problem}",
                token.variable, target.file
            )
        })?;
        let cannot_write =
            |err: std::io::Error| format!("cannot write npm's temporary user configuration: {err}");
        // Readable by this user alone, and removed when dropped. npm
        // replaces `${NAME}` with the variable's value as it reads the file.
        let mut file = tempfile::Builder::new()
            .prefix("cutwater-npmrc-")
            .tempfile()
            .map_err(cannot_write)?;
        std::io::Write::write_all(
            &mut file,
            format!("{key}:_authToken=${{{}}}\n", token.variable).as_bytes(),
        )
        .map_err(cannot_write)?;
        std::io::Write::flush(&mut file).map_err(cannot_write)?;
        Ok(Credentials {
            token: Some(token),
            file: Some(file),
        })
    }

    /// The option that makes npm read the file in place of `~/.npmrc`: an
    /// option outranks a `userconfig` of npm's environment.
    fn args(&self) -> Vec<std::ffi::OsString> {
        self.file
            .iter()
            .map(|file| {
                let mut arg = std::ffi::OsString::from("--userconfig=");
                arg.push(file.path());
                arg
            })
            .collect()
    }

    /// The variables of the job's credentials that the command receives:
    /// the token's, and `more`.
    fn variables<'a>(&'a self, more: &[&'a str]) -> Vec<&'a str> {
        let mut variables: Vec<&str> = self
            .token
            .iter()
            .map(|token| token.variable.as_str())
            .collect();
        variables.extend(more);
        variables
    }

    /// `text`, which npm or the registry wrote, without the token's value,
    /// should either have repeated it. A value shorter than any registry's
    /// token is left: replacing it would take a message apart.
    fn redact(&self, text: &str) -> String {
        match self.token {
            Some(token) if token.value.len() >= SHORTEST_TOKEN => {
                text.replace(&token.value, &format!("(the value of {})", token.variable))
            }
            _ => text.to_string(),
        }
    }
}

/// The length below which a value is no registry's token.
const SHORTEST_TOKEN: usize = 8;

/// `url` ending in `/`.
fn with_slash(url: &str) -> String {
    format!("{}/", url.trim_end_matches('/'))
}

/// The registry npm's own configuration, without the temporary user
/// configuration, sends the package of `target` to from the repository's
/// root, where its questions and publications run: its scope's registry,
/// or the `registry` setting, which is empty where the configuration sets it
/// to nothing. npm is asked once for each scope of a run.
fn registry_in_effect(root: &Path, target: &Target) -> Result<String, String> {
    /// The answers by the repository's root and the scope's setting.
    type Answers = BTreeMap<(PathBuf, Option<String>), Result<String, String>>;
    static ASKED: std::sync::Mutex<Answers> = std::sync::Mutex::new(BTreeMap::new());
    let get = |key: &str| -> Result<Option<String>, String> {
        let mut command = std::process::Command::new("npm");
        // Inside a workspace npm refuses the command without the option.
        command
            .args(["config", "get", key, "--no-workspaces"])
            .current_dir(root);
        let output = run_tool(
            &mut command,
            "npm",
            &target.file,
            "reading npm's configuration",
        )
        .map_err(|err| err.message)?;
        if !output.status.success() {
            return Err(format!(
                "`npm config get {key}` failed: {}",
                super::tool_message(&output)
            ));
        }
        // npm answers `undefined` for a setting that is not set, and
        // nothing for one that is set to nothing.
        let value = String::from_utf8_lossy(&output.stdout).trim().to_string();
        Ok((value != "undefined").then_some(value))
    };
    let scope = target
        .name
        .split_once('/')
        .filter(|_| target.name.starts_with('@'))
        .map(|(scope, _)| format!("{scope}:registry"));
    let mut asked = ASKED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let asked_for = (root.to_path_buf(), scope.clone());
    if let Some(answer) = asked.get(&asked_for) {
        return answer.clone();
    }
    let answer = (|| {
        // npm passes over a scope's registry that is set to nothing.
        if let Some(key) = &scope
            && let Some(registry) = get(key)?.filter(|registry| !registry.is_empty())
        {
            return Ok(registry);
        }
        Ok(get("registry")?.unwrap_or_else(|| DEFAULT_REGISTRY.to_string()))
    })();
    asked.insert(asked_for, answer.clone());
    answer
}

/// The key under which npm's configuration holds the credentials of the
/// registry at `registry`, as npm derives it: the URL without its scheme,
/// up to the last `/` of its path.
fn credentials_key(registry: &str) -> Result<String, String> {
    // A URL that is refused may hold credentials, and is not repeated.
    let url = reqwest::Url::parse(registry)
        .map_err(|err| format!("`publishConfig.registry` is not a URL: {err}"))?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(
            "`publishConfig.registry` holds credentials of its own; name the registry alone"
                .to_string(),
        );
    }
    let named = format!("`publishConfig.registry`, `{registry}`,");
    let loopback = url.host_str().is_some_and(|host| {
        host == "localhost"
            || host
                .trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|address| address.is_loopback())
    });
    match url.scheme() {
        "https" => {}
        "http" if loopback => {}
        "http" => {
            return Err(format!(
                "{named} is an http URL, which would carry the token unencrypted; only a \
                 registry on this machine may be reached over http"
            ));
        }
        _ => return Err(format!("{named} is not an http or https URL")),
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(format!("{named} has a query or a fragment"));
    }
    let Some(host) = url.host_str() else {
        return Err(format!("{named} names no host"));
    };
    let port = url
        .port()
        .map(|port| format!(":{port}"))
        .unwrap_or_default();
    let path = url.path();
    let dir = &path[..path.rfind('/').map_or(0, |at| at + 1)];
    let key = format!("//{host}{port}{dir}");
    // The key is the start of a line of an ini file, which ends a key at
    // `=`, a comment's sign or a space; `$` would start a replacement.
    let plain = |c: char| {
        c.is_ascii_alphanumeric()
            || matches!(
                c,
                '/' | '.' | '-' | '_' | '~' | '%' | ':' | '@' | '+' | '[' | ']'
            )
    };
    if !key.chars().all(plain) {
        return Err(format!(
            "{named} has a path that npm's configuration cannot name"
        ));
    }
    Ok(key)
}

/// A package's name and the registry its `publishConfig` names, which
/// queries and publication go to.
struct Target {
    file: String,
    name: String,
    registry: Option<String>,
}

impl Target {
    fn of(root: &Path, unit: &UnitRef) -> Result<Target, AdapterError> {
        let file = join(&unit.path, "package.json");
        let manifest: Value = serde_json::from_str(&read(root, &file)?)
            .map_err(|err| AdapterError::new(&file, err.to_string()))?;
        let name = manifest
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| AdapterError::new(&file, "has no `name` string"))?
            .to_string();
        let registry = manifest
            .pointer("/publishConfig/registry")
            .and_then(Value::as_str)
            .map(str::to_string);
        Ok(Target {
            file,
            name,
            registry,
        })
    }

    /// The options that send npm to the registry `publishConfig` names.
    fn registry_args(&self) -> Vec<String> {
        let Some(registry) = &self.registry else {
            return Vec::new();
        };
        let mut args = vec![format!("--registry={registry}")];
        // npm takes a scoped package's registry from the scope's setting,
        // which outranks `--registry`.
        if let Some((scope, _)) = self
            .name
            .split_once('/')
            .filter(|_| self.name.starts_with('@'))
        {
            args.push(format!("--{scope}:registry={registry}"));
        }
        args
    }

    fn describe(&self) -> String {
        match &self.registry {
            Some(registry) => format!("the npm registry {registry}"),
            None => "the npm registry the environment configures".to_string(),
        }
    }
}

/// The distribution tag of a version, given the registry's `latest`: a
/// prerelease's label, `latest` for a final version above the registry's
/// `latest` or when there is none, and `superseded` for a lower final
/// version, so that a maintenance release never moves `latest` back.
fn dist_tag(version: &semver::Version, latest: Option<&semver::Version>) -> Result<String, String> {
    if !version.pre.is_empty() {
        let label = version.pre.as_str().split('.').next().unwrap_or_default();
        // npm refuses a tag that it would read as a version range.
        if label.is_empty() || Range::parse(label).is_ok() {
            return Err(format!(
                "the prerelease {version} has no label that npm accepts as a distribution tag"
            ));
        }
        return Ok(label.to_string());
    }
    Ok(match latest {
        Some(latest) if version <= latest => "superseded".to_string(),
        _ => "latest".to_string(),
    })
}

/// Whether npm's message says the registry holds the version already.
fn already_published(message: &str) -> bool {
    [
        "EPUBLISHCONFLICT",
        "E409",
        "cannot publish over the previously published versions",
        "cannot publish over existing version",
        "previously published version",
    ]
    .iter()
    .any(|sign| message.contains(sign))
}

/// The `latest` tag `npm view <name> dist-tags --json` reports; none when
/// the registry does not hold the package.
fn npm_latest(output: &std::process::Output) -> Result<Option<semver::Version>, String> {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let value: Option<Value> = serde_json::from_str(stdout.trim()).ok();
    if !output.status.success() {
        return match npm_error(output, value.as_ref()) {
            None => Ok(None),
            Some(problem) => Err(problem),
        };
    }
    let Some(latest) = value.as_ref().and_then(|tags| tags.get("latest")) else {
        return match value {
            Some(Value::Object(_)) => Ok(None),
            None if stdout.trim().is_empty() => Ok(None),
            _ => Err(format!("unexpected output: {}", stdout.trim())),
        };
    };
    let latest = latest.as_str().unwrap_or_default();
    semver::Version::parse(latest)
        .map(Some)
        .map_err(|err| format!("the `latest` tag names `{latest}`, not a version: {err}"))
}

/// The package manager of the workspace at `root`: pnpm where it has a
/// pnpm workspace or lockfile, npm otherwise.
fn package_manager(root: &Path) -> &'static str {
    if root.join(PNPM_WORKSPACE).is_file() || root.join("pnpm-lock.yaml").is_file() {
        "pnpm"
    } else {
        "npm"
    }
}

/// A packed package: in a temporary directory of its own, removed with
/// it, or in the run's directory.
struct Packed {
    archive: PathBuf,
    _dir: Option<tempfile::TempDir>,
}

/// Where in the run's directory `work` the archive of `unit` is kept
/// between the check before the publications and its own publication: a
/// directory named after the unit, with every character that could make one
/// unit's directory lie in another's written as its code.
fn kept_archive_dir(work: &Path, unit: &UnitRef) -> PathBuf {
    let name: String = unit
        .name
        .bytes()
        .map(|byte| match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' => char::from(byte).to_string(),
            byte => format!("%{byte:02x}"),
        })
        .collect();
    work.join("npm-packed").join(name)
}

/// The archive that the check before the publications kept in `dir`.
fn kept_archive(dir: &Path) -> Option<PathBuf> {
    let mut archives = archives_in(dir).ok()?;
    let archive = archives.pop()?;
    archives.is_empty().then_some(archive)
}

/// The packed archives in `dir`.
fn archives_in(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    Ok(std::fs::read_dir(dir)?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "tgz"))
        .collect())
}

/// Packs a unit with the workspace's package manager `tool`, running the
/// lifecycle scripts packing runs, into `keep`, or into a temporary
/// directory without one; the tool's failure in its words. Packing asks no
/// registry, and the tool, with the lifecycle scripts it runs, receives none
/// of the job's credentials for one.
fn pack(
    root: &Path,
    unit: &UnitRef,
    tool: &str,
    keep: Option<&Path>,
) -> Result<Result<Packed, String>, AdapterError> {
    let file = join(&unit.path, "package.json");
    let no_dir = |err: std::io::Error| {
        AdapterError::new(
            &file,
            format!("cannot create a directory to pack into: {err}"),
        )
    };
    let (dir, temporary) = match keep {
        Some(dir) => {
            // An archive of an earlier attempt is not this one's.
            if dir.exists() {
                std::fs::remove_dir_all(dir).map_err(no_dir)?;
            }
            std::fs::create_dir_all(dir).map_err(no_dir)?;
            (dir.to_path_buf(), None)
        }
        None => {
            let dir = tempfile::tempdir().map_err(no_dir)?;
            (dir.path().to_path_buf(), Some(dir))
        }
    };
    let mut command = std::process::Command::new(tool);
    command
        .arg("pack")
        .arg("--pack-destination")
        .arg(&dir)
        .current_dir(root.join(&unit.path));
    let output = run_tool(&mut command, tool, &file, "packing it")?;
    if !output.status.success() {
        return Ok(Err(format!(
            "`{tool} pack` failed: {}",
            super::tool_message(&output)
        )));
    }
    let archives = archives_in(&dir).map_err(|err| {
        AdapterError::new(&file, format!("cannot list the packed archive: {err}"))
    })?;
    let [archive] = archives.as_slice() else {
        return Ok(Err(format!(
            "packing it left {} archives instead of one",
            archives.len()
        )));
    };
    Ok(Ok(Packed {
        archive: archive.clone(),
        _dir: temporary,
    }))
}

/// What a packed archive holds: its `package.json`, and the paths of its
/// files below the package's root, with `/` separators.
struct PackedContent {
    manifest: Value,
    files: BTreeSet<String>,
}

/// Reads a packed archive, once.
fn read_packed(archive: &Path) -> Result<PackedContent, String> {
    let unreadable = |err: std::io::Error| format!("cannot read the packed archive: {err}");
    let file = std::fs::File::open(archive).map_err(unreadable)?;
    let mut tarball = tar::Archive::new(flate2::read::GzDecoder::new(file));
    let mut manifest = None;
    let mut files = BTreeSet::new();
    for entry in tarball.entries().map_err(unreadable)? {
        let mut entry = entry.map_err(unreadable)?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        // npm packs a package's files under `package/`.
        let Ok(path) = entry
            .path()
            .map_err(unreadable)?
            .strip_prefix("package")
            .map(|path| path.to_string_lossy().replace('\\', "/"))
        else {
            continue;
        };
        if path == "package.json" {
            let mut text = String::new();
            std::io::Read::read_to_string(&mut entry, &mut text).map_err(unreadable)?;
            manifest = Some(
                serde_json::from_str(&text)
                    .map_err(|err| format!("the packed package.json is not JSON: {err}"))?,
            );
        }
        files.insert(path);
    }
    Ok(PackedContent {
        manifest: manifest.ok_or("the packed archive holds no package/package.json")?,
        files,
    })
}

/// What is wrong with a packed `package.json` that should release
/// `version`: another version, references only the workspace resolves, and
/// references to units that do not accept their released versions.
fn check_packed(
    packed: &Value,
    version: &str,
    units_by_package: &HashMap<String, String>,
    released: &HashMap<&str, &str>,
) -> Vec<String> {
    let mut problems = Vec::new();
    let packed_version = packed.get("version").and_then(Value::as_str);
    if packed_version != Some(version) {
        problems.push(format!(
            "the packed package.json has the version {}, but the release is {version}",
            packed_version.map_or_else(|| "(none)".to_string(), |v| format!("`{v}`"))
        ));
    }
    for (table, kind) in DEPENDENCY_TABLES {
        let Some(dependencies) = packed.get(table).and_then(Value::as_object) else {
            continue;
        };
        for (package, reference) in dependencies {
            let Some(reference) = reference.as_str() else {
                continue;
            };
            if ["workspace:", "catalog:"]
                .iter()
                .any(|protocol| reference.starts_with(protocol))
            {
                problems.push(format!(
                    "the packed package.json still has `{table}.{package}` as `{reference}`, \
                     which only the workspace resolves"
                ));
                continue;
            }
            if kind == EdgeKind::Development {
                continue;
            }
            let Some(unit) = units_by_package.get(package) else {
                continue;
            };
            let Some(dependency_version) = released.get(unit.as_str()) else {
                continue;
            };
            let accepted = Range::parse(reference).ok().map(|range| {
                Version::parse(dependency_version).is_ok_and(|version| range.satisfies(&version))
            });
            match accepted {
                Some(true) => {}
                Some(false) => problems.push(format!(
                    "the packed package.json has `{table}.{package}` as `{reference}`, which \
                     does not accept {dependency_version}, the released version of `{unit}`"
                )),
                None => problems.push(format!(
                    "the packed package.json has `{table}.{package}` as `{reference}`, which is \
                     not a version range of `{unit}`"
                )),
            }
        }
    }
    problems
}

/// The versions `npm view <name> versions --json` reports: a list, or a
/// single version as a string; none when npm answers E404, as it does for
/// a package the registry does not hold.
fn npm_versions(output: &std::process::Output) -> Result<Vec<String>, String> {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let value: Option<Value> = serde_json::from_str(stdout.trim()).ok();
    if !output.status.success() {
        return match npm_error(output, value.as_ref()) {
            None => Ok(Vec::new()),
            Some(problem) => Err(problem),
        };
    }
    match value {
        Some(Value::Array(versions)) => Ok(versions
            .into_iter()
            .filter_map(|version| version.as_str().map(str::to_string))
            .collect()),
        Some(Value::String(version)) => Ok(vec![version]),
        // npm prints nothing for a package without versions.
        None if stdout.trim().is_empty() => Ok(Vec::new()),
        _ => Err(format!("unexpected output: {}", stdout.trim())),
    }
}

/// The problem a failed `npm view` reports, `None` for E404, which npm
/// answers for a package the registry does not hold.
fn npm_error(output: &std::process::Output, value: Option<&Value>) -> Option<String> {
    let code = value
        .and_then(|value| value.pointer("/error/code"))
        .and_then(Value::as_str);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if code == Some("E404") || stderr.contains("code E404") {
        return None;
    }
    Some(
        value
            .and_then(|value| value.pointer("/error/summary"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| stderr.trim().to_string()),
    )
}

/// A reference resolved to the range the dependent's last release accepts.
struct Resolved {
    range: String,
    follows: bool,
    location: Location,
}

/// The range that `reference`, a dependent's reference to `package`, whose
/// current version is `version`, gives the published dependent: pnpm turns
/// `workspace:*` into the exact version and `workspace:^` and `workspace:~`
/// into a caret or tilde range of it, and takes `catalog:` ranges from
/// `pnpm-workspace.yaml`. `None` for a reference that is no range, such as
/// a tag, an alias, a path or a URL.
fn resolve(
    reference: &str,
    version: &Version,
    location: Location,
    package: &str,
    catalogs: Option<&PnpmWorkspace>,
) -> Result<Option<Resolved>, String> {
    if let Some(rest) = reference.strip_prefix("workspace:") {
        let (range, follows) = match rest {
            "*" => (version.to_string(), true),
            "^" | "~" => (format!("{rest}{version}"), true),
            range if Range::parse(range).is_ok() => (range.to_string(), false),
            // A relative path to the package or an alias: pnpm publishes
            // the exact version.
            _ => (version.to_string(), true),
        };
        return Ok(Some(Resolved {
            range,
            follows,
            location,
        }));
    }
    if let Some(name) = reference.strip_prefix("catalog:") {
        let Some(workspace) = catalogs else {
            return Err(format!(
                "`{reference}` refers to a pnpm catalog, but there is no {PNPM_WORKSPACE}"
            ));
        };
        let entry = workspace.catalog_entry(name.trim(), package)?;
        if Range::parse(&entry.range).is_err() {
            return Err(format!(
                "the catalog range `{}` of `{package}` is not an npm range",
                entry.range
            ));
        }
        return Ok(Some(Resolved {
            range: entry.range,
            follows: false,
            location: Location {
                file: PNPM_WORKSPACE.to_string(),
                keys: entry.keys,
            },
        }));
    }
    Ok(Range::parse(reference).is_ok().then(|| Resolved {
        range: reference.to_string(),
        follows: false,
        location,
    }))
}

/// A range like `range` that accepts `version`, keeping its operator as
/// Changesets does: `^`, `~`, `>=`, `<=` and `>` stay, a range bounded
/// below and above becomes `>=<version> <next major>`, and any other range
/// becomes the exact version.
fn rewrite_range(range: &str, version: &str) -> String {
    let range = range.trim();
    let tokens: Vec<&str> = range.split_whitespace().collect();
    let bounded = matches!(tokens.as_slice(), [low, high]
        if low.starts_with('>') && high.starts_with('<') && Range::parse(range).is_ok());
    let candidate = if bounded {
        let parsed = Version::parse(version).ok();
        let next_major = parsed
            .map(|version| version.major() + 1)
            .unwrap_or_default();
        format!(">={version} <{next_major}.0.0")
    } else {
        let operator = ["^", "~", ">=", "<=", ">"]
            .into_iter()
            .find(|operator| range.starts_with(operator))
            .unwrap_or_default();
        format!("{operator}{version}")
    };
    let accepted = Range::parse(&candidate)
        .ok()
        .zip(Version::parse(version).ok())
        .is_some_and(|(range, version)| range.satisfies(&version));
    if accepted {
        candidate
    } else {
        version.to_string()
    }
}

/// A version as npm accepts it in `package.json`'s `version`, which is
/// strict semantic versioning.
fn strict_version(version: &str) -> Option<Version> {
    semver::Version::parse(version).ok()?;
    Version::parse(version).ok()
}

/// `text`, a `package.json`, with the string values at each path of keys
/// replaced, keeping everything else.
fn set_json_strings(
    file: &str,
    text: &str,
    values: &BTreeMap<Vec<String>, String>,
) -> Result<String, AdapterError> {
    let options = ParseOptions {
        allow_comments: false,
        allow_loose_object_property_names: false,
        allow_trailing_commas: false,
        ..ParseOptions::default()
    };
    let root = CstRootNode::parse(text, &options)
        .map_err(|err| AdapterError::new(file, err.to_string()))?;
    for (keys, value) in values {
        let missing = || AdapterError::new(file, format!("has no string `{}`", keys.join(".")));
        let (last, parents) = keys.split_last().ok_or_else(missing)?;
        let mut object = root.object_value().ok_or_else(missing)?;
        for key in parents {
            object = object.object_value(key).ok_or_else(missing)?;
        }
        let literal = object
            .get(last)
            .and_then(|property| property.value())
            .and_then(|value| value.as_string_lit())
            .ok_or_else(missing)?;
        literal.set_raw_value(super::json_string(value));
    }
    Ok(root.to_string())
}

/// The directories of the packages of the repository's workspace: a pnpm
/// workspace, an npm workspace or a single package at the root.
fn workspace_dirs(root: &Path) -> Result<BTreeSet<String>, AdapterError> {
    for (lockfile, manager) in [
        ("yarn.lock", "Yarn"),
        ("bun.lock", "Bun"),
        ("bun.lockb", "Bun"),
    ] {
        if root.join(lockfile).is_file() {
            return Err(AdapterError::new(
                lockfile,
                format!(
                    "the workspace is managed with {manager}, which cutwater does not support; \
                     it supports npm and pnpm"
                ),
            ));
        }
    }
    let mut dirs = BTreeSet::new();
    if let Some(workspace) = PnpmWorkspace::load(root)? {
        // Without `packages`, pnpm takes every package below the root.
        let patterns = workspace
            .packages
            .unwrap_or_else(|| vec![".".to_string(), "**".to_string()]);
        // Older pnpm reads the setting from .npmrc only; newer pnpm prefers
        // pnpm-workspace.yaml.
        let modules_dir = match workspace.modules_dir {
            Some(dir) => Some(dir),
            None => npmrc_modules_dir(root)?,
        };
        let mut found = pnpm_dirs(root, &patterns, modules_dir.as_deref(), PNPM_WORKSPACE)?;
        // pnpm always counts the root's package as a workspace project.
        if let Some(manifest) = PNPM_MANIFESTS
            .into_iter()
            .find(|manifest| root.join(manifest).is_file())
        {
            found.insert(".".to_string(), manifest);
        }
        for (dir, manifest) in found {
            if manifest != "package.json" {
                return Err(AdapterError::new(
                    join(&dir, manifest),
                    format!(
                        "pnpm reads this package's manifest from {manifest}, but cutwater \
                         reads only package.json; convert it to package.json or exclude the \
                         package from the workspace"
                    ),
                ));
            }
            dirs.insert(dir);
        }
    } else if root.join("package.json").is_file() {
        let manifest = package_json(root, ".")?;
        if let Some(workspaces) = manifest.workspaces {
            dirs = npm_dirs(root, &workspace_patterns(workspaces)?, "package.json")?;
        }
        dirs.insert(".".to_string());
    }
    Ok(dirs)
}

/// The `modules-dir` setting of the root `.npmrc`.
fn npmrc_modules_dir(root: &Path) -> Result<Option<String>, AdapterError> {
    const NPMRC: &str = ".npmrc";
    if !root.join(NPMRC).is_file() {
        return Ok(None);
    }
    let text = read(root, NPMRC)?;
    let mut ini = configparser::ini::Ini::new_cs();
    // Settings before any section belong to npm's top level.
    ini.set_default_section("");
    ini.read(text)
        .map_err(|err| AdapterError::new(NPMRC, err))?;
    // npm's ini reader unquotes a quoted value.
    Ok(ini.get("", "modules-dir").map(|value| {
        let unquoted = ['"', '\''].into_iter().find_map(|quote| {
            value
                .strip_prefix(quote)
                .and_then(|rest| rest.strip_suffix(quote))
        });
        unquoted.unwrap_or(&value).to_string()
    }))
}

fn read(root: &Path, file: &str) -> Result<String, AdapterError> {
    std::fs::read_to_string(root.join(file))
        .map_err(|err| AdapterError::new(file, format!("cannot read it: {err}")))
}

fn package_json(root: &Path, dir: &str) -> Result<PackageJson, AdapterError> {
    let file = join(dir, "package.json");
    let text = read(root, &file)?;
    serde_json::from_str(&text).map_err(|err| AdapterError::new(file, err.to_string()))
}

/// npm's `workspaces`: a list of patterns, or Yarn's form, an object whose
/// `packages` holds them.
fn workspace_patterns(workspaces: Value) -> Result<Vec<String>, AdapterError> {
    let list = match workspaces {
        Value::Object(mut object) => object.remove("packages").unwrap_or(Value::Null),
        list => list,
    };
    serde_json::from_value(list).map_err(|_| {
        AdapterError::new(
            "package.json",
            "`workspaces` must be a list of patterns, or an object whose `packages` is one",
        )
    })
}

/// JavaScript's truthiness, which npm applies to `private`.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(number) => number.as_f64().is_some_and(|n| n != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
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

    fn discover(root: &Path) -> Vec<(String, String)> {
        Npm.discover(&DiscoverRequest {
            root: root.to_path_buf(),
        })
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
    fn pnpm_workspace_publishable_packages() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        write(
            root,
            "package.json",
            r#"{"name": "monorepo", "private": true}"#,
        );
        write(
            root,
            "pnpm-workspace.yaml",
            "packages:\n  - 'packages/*'\ncatalog:\n  react: ^19.0.0\n",
        );
        write(
            root,
            "packages/web/package.json",
            r#"{"name": "@acme/web"}"#,
        );
        write(
            root,
            "packages/api/package.json",
            r#"{"name": "@acme/api"}"#,
        );
        write(
            root,
            "packages/core/package.json",
            r#"{"name": "@acme/core"}"#,
        );
        write(
            root,
            "packages/scripts/package.json",
            r#"{"name": "@acme/scripts", "private": true}"#,
        );
        assert_eq!(
            discover(root),
            units(&[
                ("@acme/api", "packages/api"),
                ("@acme/core", "packages/core"),
                ("@acme/web", "packages/web"),
            ])
        );
    }

    #[test]
    fn pnpm_workspace_without_packages_takes_every_package() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        write(root, "package.json", r#"{"name": "tool"}"#);
        write(root, "pnpm-workspace.yaml", "");
        write(root, "libs/a/package.json", r#"{"name": "a"}"#);
        write(
            root,
            "libs/a/node_modules/dep/package.json",
            r#"{"name": "dep"}"#,
        );
        assert_eq!(discover(root), units(&[("tool", "."), ("a", "libs/a")]));
    }

    #[test]
    fn npm_workspaces() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        write(
            root,
            "package.json",
            r#"{"name": "root", "private": true, "workspaces": ["packages/*", "tools/cli"]}"#,
        );
        write(root, "packages/core/package.json", r#"{"name": "core"}"#);
        write(
            root,
            "packages/unnamed/package.json",
            r#"{"version": "1.0.0"}"#,
        );
        write(root, "tools/cli/package.json", r#"{"name": "cli"}"#);
        write(root, "tools/other/package.json", r#"{"name": "other"}"#);
        assert_eq!(
            discover(root),
            units(&[("core", "packages/core"), ("cli", "tools/cli")])
        );
    }

    #[test]
    fn yarn_style_workspaces_object() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        write(
            root,
            "package.json",
            r#"{"private": true, "workspaces": {"packages": ["packages/*"]}}"#,
        );
        write(root, "packages/core/package.json", r#"{"name": "core"}"#);
        assert_eq!(discover(root), units(&[("core", "packages/core")]));
    }

    #[test]
    fn single_package() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        write(
            root,
            "package.json",
            r#"{"name": "billing", "version": "1.0.0"}"#,
        );
        write(root, "examples/demo/package.json", r#"{"name": "demo"}"#);
        assert_eq!(discover(root), units(&[("billing", ".")]));
    }

    #[test]
    fn pnpm_manifest_other_than_package_json_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        write(root, "package.json", r#"{"private": true}"#);
        write(root, "pnpm-workspace.yaml", "packages: ['packages/**']\n");
        write(root, ".npmrc", "; settings\nmodules-dir = \"deps\"\n");
        write(root, "packages/core/package.json", r#"{"name": "core"}"#);
        write(root, "packages/core/deps/dep/package.yaml", "name: dep\n");
        write(root, "packages/ui/package.yaml", "name: ui\n");
        let err = Npm
            .discover(&DiscoverRequest {
                root: root.to_path_buf(),
            })
            .unwrap_err();
        assert_eq!(err.file, "packages/ui/package.yaml");
        assert!(
            err.message.contains("reads only package.json"),
            "{}",
            err.message
        );
    }

    #[test]
    fn npm_view_output() {
        use std::os::unix::process::ExitStatusExt;
        let output = |code: i32, stdout: &str, stderr: &str| std::process::Output {
            status: std::process::ExitStatus::from_raw(code << 8),
            stdout: stdout.as_bytes().to_vec(),
            stderr: stderr.as_bytes().to_vec(),
        };
        assert_eq!(
            npm_versions(&output(0, "[\"1.0.0\", \"1.1.0\"]\n", "")),
            Ok(vec!["1.0.0".to_string(), "1.1.0".to_string()])
        );
        assert_eq!(
            npm_versions(&output(0, "\"1.0.0\"\n", "")),
            Ok(vec!["1.0.0".to_string()])
        );
        let not_found = "{\"error\": {\"code\": \"E404\", \"summary\": \"Not Found\"}}";
        assert_eq!(
            npm_versions(&output(1, not_found, "npm error code E404\n")),
            Ok(Vec::new())
        );
        let denied = "{\"error\": {\"code\": \"E401\", \"summary\": \"Unable to authenticate\"}}";
        assert_eq!(
            npm_versions(&output(1, denied, "")),
            Err("Unable to authenticate".to_string())
        );
        let version = |text: &str| semver::Version::parse(text).unwrap();
        assert_eq!(
            npm_latest(&output(
                0,
                "{\"latest\": \"2.1.0\", \"beta\": \"3.0.0-beta.0\"}\n",
                ""
            )),
            Ok(Some(version("2.1.0")))
        );
        assert_eq!(npm_latest(&output(0, "{}\n", "")), Ok(None));
        assert_eq!(npm_latest(&output(1, not_found, "")), Ok(None));
        assert_eq!(
            npm_latest(&output(1, denied, "")),
            Err("Unable to authenticate".to_string())
        );
    }

    #[test]
    fn credentials_are_keyed_as_npm_keys_them() {
        for (registry, key) in [
            ("https://registry.npmjs.org/", "//registry.npmjs.org/"),
            ("https://registry.npmjs.org", "//registry.npmjs.org/"),
            (
                "https://gitlab.example/api/v4/projects/7/packages/npm/",
                "//gitlab.example/api/v4/projects/7/packages/npm/",
            ),
            // npm keys a registry by the directory of its URL.
            (
                "https://gitlab.example/api/v4/projects/7/packages/npm",
                "//gitlab.example/api/v4/projects/7/packages/",
            ),
            ("http://127.0.0.1:4873/", "//127.0.0.1:4873/"),
            ("http://localhost:4873/", "//localhost:4873/"),
            (
                "https://Registry.Example:443/a%20b/",
                "//registry.example/a%20b/",
            ),
            ("http://[::1]:4873/", "//[::1]:4873/"),
        ] {
            assert_eq!(credentials_key(registry).as_deref(), Ok(key), "{registry}");
        }
        for (registry, problem) in [
            ("registry.npmjs.org", "not a URL"),
            ("file:///srv/registry/", "not an http or https URL"),
            // Over http the token would travel unencrypted.
            (
                "http://registry.example/",
                "would carry the token unencrypted",
            ),
            (
                "http://127.0.0.1.example/",
                "would carry the token unencrypted",
            ),
            ("http://10.0.0.5:4873/", "would carry the token unencrypted"),
            (
                "https://user:secret@registry.example/",
                "credentials of its own",
            ),
            (
                "https://registry.example/?token=secret",
                "a query or a fragment",
            ),
            ("https://registry.example/a=b/", "cannot name"),
            ("https://registry.example/${HOME}/", "cannot name"),
            ("https://registry.example/a;b/", "cannot name"),
        ] {
            let err = credentials_key(registry).unwrap_err();
            assert!(err.contains(problem), "{registry}: {err}");
        }
        // A URL's own credentials are not repeated in the refusal.
        for registry in [
            "ftp://user:secret@registry.example/",
            "https://user:secret@registry.example/",
            "https://user:secret@/",
        ] {
            let err = credentials_key(registry).unwrap_err();
            assert!(!err.contains("secret"), "{err}");
        }
    }

    #[test]
    fn user_configuration_names_the_variable_and_goes_with_its_value() {
        let target = Target {
            file: "package.json".to_string(),
            name: "@acme/api".to_string(),
            registry: Some("https://gitlab.example/api/v4/projects/7/packages/npm/".to_string()),
        };
        let token = Token {
            variable: "REGISTRY_TOKEN".to_string(),
            value: "glpat-secret-value".to_string(),
        };
        let root = Path::new(".");
        let credentials = Credentials::of(Some(&token), root, &target).unwrap();
        let path = credentials.file.as_ref().unwrap().path().to_path_buf();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "//gitlab.example/api/v4/projects/7/packages/npm/:_authToken=${REGISTRY_TOKEN}\n"
        );
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0, "only its owner reads the file");
        }
        let args = credentials.args();
        assert_eq!(args.len(), 1);
        assert!(!args[0].to_string_lossy().contains("glpat-secret-value"));
        assert_eq!(
            credentials.redact("401 for Bearer glpat-secret-value"),
            "401 for Bearer (the value of REGISTRY_TOKEN)"
        );
        assert_eq!(
            credentials.variables(&["NPM_ID_TOKEN"]),
            ["REGISTRY_TOKEN", "NPM_ID_TOKEN"]
        );
        drop(credentials);
        assert!(!path.exists());

        // Without a token npm is given nothing.
        let none = Credentials::of(None, root, &target).unwrap();
        assert!(none.args().is_empty() && none.file.is_none());
        assert_eq!(none.variables(&["NPM_ID_TOKEN"]), ["NPM_ID_TOKEN"]);

        // A value too short to be a token is not cut out of a message,
        // which it would take apart.
        let short = Token {
            variable: "REGISTRY_TOKEN".to_string(),
            value: "1".to_string(),
        };
        let credentials = Credentials::of(Some(&short), root, &target).unwrap();
        assert_eq!(
            credentials.redact("npm error code E401"),
            "npm error code E401"
        );

        // A registry the configuration cannot name gets no file.
        let odd = Target {
            registry: Some("https://user:pass@registry.example/".to_string()),
            ..target
        };
        let err = Credentials::of(Some(&token), root, &odd).err().unwrap();
        assert!(
            err.starts_with(
                "`npm.token-variable` names REGISTRY_TOKEN for the registry of package.json, but"
            ),
            "{err}"
        );
        assert!(!err.contains("glpat-secret-value"));
    }

    #[test]
    fn kept_archives_of_two_units_never_share_a_directory() {
        let work = Path::new("/work");
        let dirs: Vec<PathBuf> = [
            ("a", "a"),
            ("a/archive", "a/archive"),
            ("@a/b", "."),
            ("..", "x"),
        ]
        .into_iter()
        .map(|(name, path)| kept_archive_dir(work, &unit(name, path)))
        .collect();
        for dir in &dirs {
            assert_eq!(dir.parent(), Some(Path::new("/work/npm-packed")), "{dir:?}");
            assert_eq!(dirs.iter().filter(|other| *other == dir).count(), 1);
        }
        assert_eq!(dirs[2], Path::new("/work/npm-packed/%40a%2fb"));
    }

    /// Without the archive the check packed, nothing is published: the
    /// package is not packed again, unchecked, and no registry is asked.
    /// The package names a registry on this machine that nothing listens
    /// on, so that a publication that went on all the same would reach no
    /// real registry.
    #[test]
    fn publication_without_the_checked_archive_fails() {
        let root = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        write(
            root.path(),
            "package.json",
            r#"{"name": "tool", "version": "1.0.0", "scripts": {"prepack": "touch packed"},
                "publishConfig": {"registry": "http://127.0.0.1:9/"}}"#,
        );
        let err = Npm
            .publish(&PublishRequest {
                root: root.path().to_path_buf(),
                units: vec![unit("tool", ".")],
                package: crate::adapter::VersionQuery {
                    unit: unit("tool", "."),
                    version: "1.0.0".to_string(),
                },
                publishing: Publishing::default(),
                released: Vec::new(),
                work: work.path().to_path_buf(),
            })
            .unwrap_err();
        assert!(
            err.message.contains("left no archive of the package"),
            "{}",
            err.message
        );
        assert!(!root.path().join("packed").exists());
    }

    /// The archive of a publication is the one the check kept, and only
    /// where the unit's directory holds exactly that one: no directory, an
    /// empty one and one with a second archive all leave it without.
    #[test]
    fn kept_archive_is_the_one_archive_of_its_directory() {
        let work = tempfile::tempdir().unwrap();
        let dir = kept_archive_dir(work.path(), &unit("tool", "."));
        assert_eq!(kept_archive(&dir), None);
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(kept_archive(&dir), None);
        std::fs::write(dir.join("notes.txt"), "").unwrap();
        assert_eq!(kept_archive(&dir), None);
        std::fs::write(dir.join("tool-1.0.0.tgz"), "").unwrap();
        assert_eq!(kept_archive(&dir), Some(dir.join("tool-1.0.0.tgz")));
        std::fs::write(dir.join("tool-0.9.0.tgz"), "").unwrap();
        assert_eq!(kept_archive(&dir), None);
    }

    #[test]
    fn content_of_a_packed_archive() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("api-1.0.0.tgz");
        let mut builder = tar::Builder::new(flate2::write::GzEncoder::new(
            std::fs::File::create(&archive).unwrap(),
            flate2::Compression::default(),
        ));
        for file in [
            "package/package.json",
            "package/dist/index.js",
            "other/NOTICE",
        ] {
            let mut header = tar::Header::new_gnu();
            header.set_size(2);
            header.set_mode(0o644);
            header.set_cksum();
            builder.append_data(&mut header, file, &b"{}"[..]).unwrap();
        }
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Directory);
        header.set_size(0);
        header.set_mode(0o755);
        header.set_cksum();
        builder
            .append_data(&mut header, "package/prebuilds/", &b""[..])
            .unwrap();
        builder.into_inner().unwrap().finish().unwrap();
        let packed = read_packed(&archive).unwrap();
        assert_eq!(
            packed.files.iter().collect::<Vec<_>>(),
            ["dist/index.js", "package.json"]
        );
        assert_eq!(packed.manifest, serde_json::json!({}));
    }

    #[test]
    fn distribution_tags() {
        let version = |text: &str| semver::Version::parse(text).unwrap();
        let cases = [
            ("1.5.0-beta.0", Some("2.1.0"), Ok("beta")),
            ("3.0.0-rc.2", None, Ok("rc")),
            ("2.2.0", Some("2.1.0"), Ok("latest")),
            ("1.0.0", None, Ok("latest")),
            ("1.9.4", Some("2.1.0"), Ok("superseded")),
            ("2.0.0", Some("2.1.0-beta.0"), Ok("superseded")),
            ("2.1.0", Some("2.1.0-beta.0"), Ok("latest")),
            ("1.0.0-1", None, Err(())),
        ];
        for (published, latest, expected) in cases {
            let latest = latest.map(version);
            let tag = dist_tag(&version(published), latest.as_ref());
            assert_eq!(
                tag.as_deref().map_err(|_| ()),
                expected,
                "{published} with latest {latest:?}"
            );
        }
    }

    #[test]
    fn answers_that_the_version_exists() {
        assert!(already_published(
            "npm error code E403\nnpm error 403 Forbidden - PUT https://registry.npmjs.org/api - \
             You cannot publish over the previously published versions: 1.4.3."
        ));
        assert!(already_published(
            "npm error code E409\nnpm error 409 Conflict - PUT http://localhost/api - this \
             package is already present"
        ));
        assert!(!already_published(
            "npm error code ENEEDAUTH\nnpm error need auth This command requires you to be \
             logged in"
        ));
    }

    #[test]
    fn other_package_managers_are_refused() {
        for lockfile in ["yarn.lock", "bun.lock", "bun.lockb"] {
            let root = tempfile::tempdir().unwrap();
            let root = root.path();
            write(
                root,
                "package.json",
                r#"{"name": "tool", "version": "1.0.0"}"#,
            );
            write(root, lockfile, "");
            let err = Npm
                .discover(&DiscoverRequest {
                    root: root.to_path_buf(),
                })
                .unwrap_err();
            assert_eq!(err.file, lockfile);
            assert!(err.message.contains("does not support"), "{}", err.message);
        }
    }

    #[test]
    fn invalid_manifest_names_the_file() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        write(root, "package.json", r#"{"workspaces": ["packages/*"]}"#);
        write(root, "packages/core/package.json", "{");
        let err = Npm
            .discover(&DiscoverRequest {
                root: root.to_path_buf(),
            })
            .unwrap_err();
        assert_eq!(err.file, "packages/core/package.json");
    }

    fn unit(name: &str, path: &str) -> UnitRef {
        UnitRef {
            name: name.to_string(),
            path: path.to_string(),
        }
    }

    /// A pnpm workspace whose `api` uses `core` in every way.
    fn workspace(root: &Path) -> Vec<UnitRef> {
        write(
            root,
            "package.json",
            r#"{"name": "monorepo", "private": true, "devDependencies": {"core": "workspace:*"}}"#,
        );
        write(
            root,
            "pnpm-workspace.yaml",
            "packages:\n  - packages/*\ncatalog:\n  core: ^1.0.0\ncatalogs:\n  next:\n    core: '>=1.2.0 <2.0.0'\n",
        );
        write(
            root,
            "packages/core/package.json",
            r#"{"name": "core", "version": "1.2.0"}"#,
        );
        write(
            root,
            "packages/api/package.json",
            "{\n\t\"name\": \"api\",\n\t\"version\": \"0.3.0\",\n\t\"dependencies\": {\"core\": \"workspace:^\", \"left-pad\": \"^1.0.0\"},\n\t\"peerDependencies\": {\"core\": \"^1.0.0\"},\n\t\"optionalDependencies\": {\"core\": \"catalog:\"},\n\t\"devDependencies\": {\"core\": \"catalog:next\"}\n}\n",
        );
        write(
            root,
            "packages/app/package.json",
            r#"{"name": "app", "private": true, "dependencies": {"core": "workspace:~1.2.0", "api": "link:../api"}}"#,
        );
        vec![unit("api", "packages/api"), unit("core", "packages/core")]
    }

    fn inspect(root: &Path, units: Vec<UnitRef>) -> Inspection {
        Npm.inspect(&InspectRequest {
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
                "api 0.3.0 at packages/api/package.json `version`",
                "core 1.2.0 at packages/core/package.json `version`",
            ]
        );
        let edges: Vec<String> = inspection
            .edges
            .iter()
            .map(|edge| {
                format!(
                    "{} ({:?}) -> {} {}: {} = {:?}{} at {}",
                    edge.dependent_path,
                    edge.dependent_unit,
                    edge.dependency,
                    edge.kind,
                    edge.reference,
                    edge.range,
                    if edge.follows { ", follows" } else { "" },
                    edge.location
                )
            })
            .collect();
        expect_test::expect![[r#"
            [
                ". (None) -> core development: workspace:* = Some(\"1.2.0\"), follows at package.json `devDependencies.core`",
                "packages/api (Some(\"api\")) -> core runtime: workspace:^ = Some(\"^1.2.0\"), follows at packages/api/package.json `dependencies.core`",
                "packages/api (Some(\"api\")) -> core peer: ^1.0.0 = Some(\"^1.0.0\") at packages/api/package.json `peerDependencies.core`",
                "packages/api (Some(\"api\")) -> core optional: catalog: = Some(\"^1.0.0\") at pnpm-workspace.yaml `catalog.core`",
                "packages/api (Some(\"api\")) -> core development: catalog:next = Some(\">=1.2.0 <2.0.0\") at pnpm-workspace.yaml `catalogs.next.core`",
                "packages/app (None) -> core runtime: workspace:~1.2.0 = Some(\"~1.2.0\") at packages/app/package.json `dependencies.core`",
            ]
        "#]].assert_debug_eq(&edges);
    }

    #[test]
    fn unknown_catalog_entry_names_the_file() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let units = workspace(root);
        write(
            root,
            "packages/app/package.json",
            r#"{"name": "app", "private": true, "dependencies": {"core": "catalog:old"}}"#,
        );
        let err = Npm
            .inspect(&InspectRequest {
                root: root.to_path_buf(),
                units,
                released: Vec::new(),
            })
            .unwrap_err();
        assert_eq!(err.file, "packages/app/package.json");
        assert!(
            err.message.contains("`dependencies.core`") && err.message.contains("`old`"),
            "{}",
            err.message
        );
    }

    #[test]
    fn unit_without_a_version() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        write(root, "package.json", r#"{"name": "tool"}"#);
        let err = Npm
            .inspect(&InspectRequest {
                root: root.to_path_buf(),
                units: vec![unit("tool", ".")],
                released: Vec::new(),
            })
            .unwrap_err();
        assert!(
            err.message.contains("needs a `version` string"),
            "{}",
            err.message
        );
    }

    #[test]
    fn writes_keep_the_files() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let units = workspace(root);
        let inspection = inspect(root, units.clone());
        let references = inspection
            .edges
            .into_iter()
            .filter(|edge| !edge.follows)
            .map(|edge| ReferenceWrite {
                edge,
                version: "2.0.0".to_string(),
            })
            .collect();
        let writes = Npm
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
            .map(|file| format!("--- {}\n{}\n", file.path, file.content.trim_end()))
            .collect();
        expect_test::expect![[r#"
            --- packages/api/package.json
            {
            	"name": "api",
            	"version": "0.3.1",
            	"dependencies": {"core": "workspace:^", "left-pad": "^1.0.0"},
            	"peerDependencies": {"core": "^2.0.0"},
            	"optionalDependencies": {"core": "catalog:"},
            	"devDependencies": {"core": "catalog:next"}
            }
            --- packages/app/package.json
            {"name": "app", "private": true, "dependencies": {"core": "workspace:~2.0.0", "api": "link:../api"}}
            --- packages/core/package.json
            {"name": "core", "version": "2.0.0"}
            --- pnpm-workspace.yaml
            packages:
              - packages/*
            catalog:
              core: ^2.0.0
            catalogs:
              next:
                core: '>=2.0.0 <3.0.0'
        "#]].assert_eq(&text);
    }

    #[test]
    fn ranges() {
        let accepts = |range: &str, version: &str| {
            Npm.accepts(&AcceptsRequest {
                range: range.to_string(),
                version: version.to_string(),
                file: "package.json".to_string(),
            })
            .unwrap()
        };
        assert!(!accepts("^1.2.0", "2.0.0"));
        assert!(accepts("^1.2.0", "1.9.0"));
        // npm accepts a prerelease only where the range names one of the
        // same version.
        assert!(!accepts("^1.2.0", "1.5.0-beta.0"));
        assert!(!accepts("*", "2.0.0-beta.0"));
        assert!(accepts("^1.5.0-beta.0", "1.5.0-beta.1"));
        assert!(!accepts("^1.5.0-beta.0", "1.6.0-beta.0"));
        assert!(accepts("1.x || >=2.5.0-rc.1", "2.5.0-rc.2"));
        for (range, rewritten) in [
            ("^1.2.0", "^2.0.0"),
            ("~1.2.0", "~2.0.0"),
            (">=1.2.0", ">=2.0.0"),
            ("1.2.0", "2.0.0"),
            ("1.x", "2.0.0"),
            ("<2.0.0", "2.0.0"),
            (">=1.0.0 <2.0.0", ">=2.0.0 <3.0.0"),
            ("^1.0.0 || ^0.9.0", "^2.0.0"),
        ] {
            assert_eq!(rewrite_range(range, "2.0.0"), rewritten, "{range}");
        }
        assert_eq!(rewrite_range("*", "2.0.0-beta.0"), "2.0.0-beta.0");
    }

    #[test]
    fn lockfiles_at_the_workspace_root() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let units = workspace(root);
        let lockfiles = |units: Vec<UnitRef>| {
            Npm.lockfiles(&LockfileRequest {
                root: root.to_path_buf(),
                units,
            })
            .unwrap()
            .lockfiles
        };
        assert!(lockfiles(units.clone()).is_empty());
        write(root, "pnpm-lock.yaml", "lockfileVersion: '9.0'\n");
        write(root, "packages/api/package-lock.json", "{}");
        let found: Vec<String> = lockfiles(units)
            .iter()
            .map(|lockfile| {
                format!(
                    "{} in {}: {}",
                    lockfile.path, lockfile.dir, lockfile.command[0]
                )
            })
            .collect();
        assert_eq!(
            found,
            [
                "packages/api/package-lock.json in packages/api: npm",
                "pnpm-lock.yaml in .: pnpm"
            ]
        );
    }
}
