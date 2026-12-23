//! Temporary git repositories and the tool run in them.

#![allow(dead_code)]

pub mod maven;
pub mod publish;

use std::path::Path;
use std::process::Command;

/// The GitLab CI variables and tokens the tool reads, which the tests set
/// themselves.
const CI_VARIABLES: [&str; 20] = [
    "CI_MERGE_REQUEST_DIFF_BASE_SHA",
    "CI_MERGE_REQUEST_TARGET_BRANCH_SHA",
    "CI_MERGE_REQUEST_SOURCE_BRANCH_SHA",
    "CI_MERGE_REQUEST_EVENT_TYPE",
    "CI_MERGE_REQUEST_SOURCE_BRANCH_NAME",
    "CI_MERGE_REQUEST_SOURCE_PROJECT_ID",
    "CI_MERGE_REQUEST_PROJECT_ID",
    "CI_PROJECT_ID",
    "GITLAB_CI",
    "CI_COMMIT_BRANCH",
    "CI_COMMIT_SHA",
    "CI_PIPELINE_SOURCE",
    "CI_SERVER_URL",
    "CI_SERVER_TLS_CA_FILE",
    "CI_JOB_TOKEN",
    "CI_JOB_STARTED_AT",
    "CI_JOB_TIMEOUT",
    "CUTWATER_GITLAB_TOKEN",
    "CI_COMMIT_TAG",
    "CI_PIPELINE_CREATED_AT",
];

/// The proxy settings an HTTP client reads, which would send the tests'
/// requests to a local mock server elsewhere.
const PROXY_VARIABLES: [&str; 6] = [
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
];

/// The address of a proxy that nothing listens on: the discard port of this
/// machine.
const NO_PROXY: &str = "http://127.0.0.1:9/";

/// The version manifest with each unit released at the version given,
/// under the tag `<unit>-v<version>`.
pub fn released(units: &[(&str, &str)]) -> String {
    released_as("{unit}-v{version}", units)
}

/// The version manifest with each unit released at the version given, under
/// the tag that `template` gives.
pub fn released_as(template: &str, units: &[(&str, &str)]) -> String {
    let mut text = String::from("[units]\n");
    for (unit, version) in units {
        let tag = template
            .replace("{unit}", unit)
            .replace("{version}", version);
        text.push_str(&format!(
            "\"{unit}\" = {{ version = \"{version}\", tag = \"{tag}\" }}\n"
        ));
    }
    text
}

/// A git repository in a temporary directory, on the branch `main`, with
/// git's user and system configuration kept out.
pub struct Repo {
    dir: tempfile::TempDir,
}

impl Repo {
    pub fn new() -> Repo {
        let repo = Repo {
            dir: tempfile::tempdir().unwrap(),
        };
        repo.git(&["init", "--quiet"]);
        repo.git(&["symbolic-ref", "HEAD", "refs/heads/main"]);
        repo
    }

    /// A repository with `config` as `.cutwater/config.toml` and the given
    /// files, committed on `main`.
    pub fn with(config: &str, files: &[(&str, &str)]) -> Repo {
        let repo = Repo::new();
        repo.write(".cutwater/config.toml", config);
        for (path, content) in files {
            repo.write(path, content);
        }
        repo.commit("initial");
        repo
    }

    /// A clone of `origin`, made with the extra `git clone` arguments.
    pub fn clone_of(origin: &Repo, args: &[&str]) -> Repo {
        let dir = tempfile::tempdir().unwrap();
        let url = format!("file://{}", origin.path().display());
        let mut clone = vec!["clone", "--quiet"];
        clone.extend_from_slice(args);
        clone.extend([url.as_str(), dir.path().to_str().unwrap()]);
        origin.git(&clone);
        Repo { dir }
    }

    pub fn path(&self) -> &Path {
        self.dir.path()
    }

    pub fn write(&self, path: &str, content: &str) {
        let path = self.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    pub fn executable(&self, path: &str) {
        std::fs::set_permissions(
            self.path().join(path),
            std::os::unix::fs::PermissionsExt::from_mode(0o755),
        )
        .unwrap();
    }

    pub fn read(&self, path: &str) -> String {
        std::fs::read_to_string(self.path().join(path)).unwrap()
    }

    pub fn remove(&self, path: &str) {
        std::fs::remove_file(self.path().join(path)).unwrap();
    }

    /// The files directly in `dir`, by name.
    pub fn list(&self, dir: &str) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.path().join(dir))
            .map(|entries| {
                entries
                    .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }

    pub fn git(&self, args: &[&str]) -> String {
        let out = isolated(Command::new("git"), self.path())
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    /// The variables GitLab CI sets in the push pipeline of HEAD on `main`.
    pub fn push_pipeline(&self) -> [(&'static str, String); 4] {
        [
            ("GITLAB_CI", "true".to_string()),
            ("CI_COMMIT_BRANCH", "main".to_string()),
            ("CI_PIPELINE_SOURCE", "push".to_string()),
            ("CI_COMMIT_SHA", self.git(&["rev-parse", "HEAD"])),
        ]
    }

    /// Commits every change and returns the commit's name.
    pub fn commit(&self, message: &str) -> String {
        self.git(&["add", "--all"]);
        self.git(&["commit", "--quiet", "--allow-empty", "--message", message]);
        self.git(&["rev-parse", "HEAD"])
    }

    /// Makes the shell command `command` the clone's `pre-commit` hook. It
    /// runs with the environment git gives a hook, `GIT_INDEX_FILE`
    /// included, and finds the tool as `$CUTWATER`.
    pub fn pre_commit(&self, command: &str) {
        let hook = self.path().join(".git/hooks/pre-commit");
        std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
        let mut script = String::from("#!/bin/sh\n");
        for variable in CI_VARIABLES {
            script.push_str(&format!("unset {variable}\n"));
        }
        script.push_str(&format!(
            "CUTWATER='{}'\n{command}\n",
            assert_cmd::cargo::cargo_bin!("cutwater").display()
        ));
        std::fs::write(&hook, script).unwrap();
        self.executable(".git/hooks/pre-commit");
    }

    /// The tool, run in the repository with no CI variables set.
    pub fn cutwater(&self) -> assert_cmd::Command {
        self.cutwater_in(self.path())
    }

    pub fn cutwater_in(&self, dir: &Path) -> assert_cmd::Command {
        assert_cmd::Command::from_std(self.cutwater_process(dir))
    }

    /// The tool as a process to spawn, run in `dir` with no CI variables set.
    pub fn cutwater_process(&self, dir: &Path) -> Command {
        let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("cutwater"));
        for variable in CI_VARIABLES.into_iter().chain(PROXY_VARIABLES) {
            cmd.env_remove(variable);
        }
        isolated(cmd, dir)
    }

    /// An ecosystem tool, such as `pnpm` or `cargo`, as a process to spawn
    /// in the repository with the environment the tests give every tool.
    pub fn tool(&self, program: &str) -> Command {
        isolated(Command::new(program), self.path())
    }

    /// Runs an ecosystem tool, such as `pnpm` or `cargo`, in the repository,
    /// as the tool runs it, and fails the test when it fails.
    pub fn run(&self, program: &str, args: &[&str]) {
        let out = self
            .tool(program)
            .args(args)
            .output()
            .unwrap_or_else(|err| panic!("cannot run {program}, which this test needs: {err}"));
        assert!(
            out.status.success(),
            "{program} {}: {}{}",
            args.join(" "),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// Every file of the working tree but git's own, with its content, to
    /// compare states of the tree.
    pub fn snapshot(&self) -> Vec<(String, Vec<u8>)> {
        let mut files: Vec<(String, Vec<u8>)> = walk(self.path())
            .into_iter()
            .map(|path| {
                let relative = path.strip_prefix(self.path()).unwrap();
                (
                    relative.to_string_lossy().into_owned(),
                    std::fs::read(&path).unwrap(),
                )
            })
            .collect();
        files.sort();
        files
    }
}

fn walk(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.file_name().is_some_and(|name| name == ".git") {
            continue;
        }
        if path.is_dir() {
            files.extend(walk(&path));
        } else {
            files.push(path);
        }
    }
    files
}

fn isolated(mut cmd: Command, dir: &Path) -> Command {
    cmd.current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        // npm, pnpm and cargo read no user configuration and stay off the
        // network: the tests' packages depend only on each other.
        .env("npm_config_userconfig", "/dev/null")
        .env("npm_config_offline", "true")
        .env("npm_config_update_notifier", "false")
        .env("CARGO_NET_OFFLINE", "true")
        // npm's offline mode keeps it from reading a registry, not from
        // publishing to one. A proxy that nothing listens on does, for
        // every registry but one on this machine, so that a tool that
        // misbehaves under test can never publish to a real registry.
        .env("npm_config_proxy", NO_PROXY)
        .env("npm_config_https_proxy", NO_PROXY)
        .env("npm_config_noproxy", LOCAL)
        // cargo's offline mode is one variable, which a test of a registry
        // on this machine turns off, and nothing else keeps it from
        // crates.io then. The same proxy does, and no token of the
        // machine's user reaches a tool under test.
        .env("CARGO_HTTP_PROXY", NO_PROXY)
        .env("NO_PROXY", LOCAL)
        .env("no_proxy", LOCAL);
    for (name, _) in std::env::vars_os() {
        if name.to_str().is_some_and(is_registry_credential) {
            cmd.env_remove(name);
        }
    }
    for name in REGISTRY_CREDENTIALS {
        cmd.env_remove(name);
    }
    cmd
}

/// The hosts a tool under test reaches without the proxy: this machine.
const LOCAL: &str = "127.0.0.1,localhost,::1";

/// The variables that hold a credential for crates.io or npm, which a tool
/// under test never gets from the machine's user.
const REGISTRY_CREDENTIALS: [&str; 4] = [
    "CARGO_REGISTRY_TOKEN",
    "CARGO_REGISTRY_CREDENTIAL_PROVIDER",
    "NPM_TOKEN",
    "NODE_AUTH_TOKEN",
];

/// Whether the variable `name` holds a credential of a Cargo registry, as
/// `CARGO_REGISTRIES_<NAME>_TOKEN` does.
fn is_registry_credential(name: &str) -> bool {
    name.starts_with("CARGO_REGISTR")
        && (name.ends_with("_TOKEN") || name.ends_with("_CREDENTIAL_PROVIDER"))
}

/// Registries that hold the given versions, answered by `npm` and `cargo`
/// stand-ins put first on the `PATH`: `npm view <name> versions --json`,
/// `npm view <name> dist-tags --json` and `cargo info <name>[@<version>]`
/// answer as the real tools do, unless a Cargo query is set to fail, and
/// `npm publish <archive>` and `cargo publish --package <name>` add the
/// version they publish, unless the package is set to fail, to accept
/// versions without listing them yet, or to fail after accepting them. Every other command goes to the real tool. Each
/// query and publication is logged, and so is every Cargo registry token,
/// every ID token for crates.io, npm, Sigstore and cosign and every npm token in
/// [`NPM_TOKEN`] that each stand-in receives, and every user configuration that npm is given
/// with `--userconfig`, as it reads when npm runs.
pub struct Registry {
    dir: tempfile::TempDir,
}

/// The variable the tests name as the one that holds the npm token.
pub const NPM_TOKEN: &str = "CUTWATER_TEST_NPM_TOKEN";

impl Registry {
    pub fn new(published: &[(&str, &[&str])]) -> Registry {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        for (name, versions) in published {
            let mut lines = versions.join("\n");
            lines.push('\n');
            std::fs::write(data.join(name.replace('/', "%")), lines).unwrap();
        }
        let data = data.display();
        let log = dir.path().join("queries").display().to_string();
        let tokens = dir.path().join("tokens").display().to_string();
        let sightings = |tool: &str| {
            format!(
                "env | sed -n -e 's/^\\(CARGO_REGISTR[A-Z0-9_]*TOKEN\\)=.*/\\1/p' -e 's/^\\(CRATES_IO_ID_TOKEN\\)=.*/\\1/p' -e 's/^\\({NPM_TOKEN}\\)=.*/\\1/p' -e 's/^\\(NPM_ID_TOKEN\\)=.*/\\1/p' -e 's/^\\(SIGSTORE_ID_TOKEN\\)=.*/\\1/p' -e 's/^\\(COSIGN_ID_TOKEN\\)=.*/\\1/p' | \\\n  while read -r name; do echo \"{tool} $1 $name\" >> '{tokens}'; done\n"
            )
        };
        let real = |tool: &str| which::which(tool).unwrap().display().to_string();
        let npm = format!(
            r#"#!/bin/sh
{npm_tokens}for arg in "$@"; do
  case "$arg" in
    --userconfig=*) {{ echo "npm $1 ${{arg#--userconfig=}}"; cat "${{arg#--userconfig=}}"; }} >> '{userconfigs}' ;;
  esac
done
if [ "$1" = view ]; then
  echo "npm $*" >> '{log}'
  file="{data}/$(printf '%s' "$2" | tr / %)"
  if [ ! -f "$file" ]; then
    printf '{{"error": {{"code": "E404", "summary": "Not Found"}}}}\n'
    echo 'npm error code E404' >&2; exit 1
  fi
  if [ "$3" = dist-tags ]; then
    if [ -f "$file.latest" ]; then latest=$(cat "$file.latest"); else latest=$(tail -n 1 "$file"); fi
    printf '{{"latest": "%s"}}\n' "$latest"; exit 0
  fi
  printf '['; sep=''
  while read -r version; do printf '%s"%s"' "$sep" "$version"; sep=','; done < "$file"
  printf ']\n'; exit 0
fi
if [ "$1" = publish ]; then
  archive=$2; shift 2
  manifest=$(tar -xzOf "$archive" package/package.json)
  name=$(printf '%s' "$manifest" | sed -n 's/^  "name": "\(.*\)",$/\1/p')
  version=$(printf '%s' "$manifest" | sed -n 's/^  "version": "\(.*\)",*$/\1/p')
  echo "npm publish $name@$version $*" >> '{log}'
  file="{data}/$(printf '%s' "$name" | tr / %)"
  if [ -f "$file.fail" ]; then cat "$file.fail" >&2; exit 1; fi
  if [ -f "$file.unlisted" ]; then echo "$version" >> "$file.unlisted"; else echo "$version" >> "$file"; fi
  if [ -f "$file.then" ]; then sh "$file.then"; fi
  if [ -f "$file.accepted" ]; then cat "$file.accepted" >&2; exit 1; fi
  exit 0
fi
exec '{}' "$@"
"#,
            real("npm"),
            npm_tokens = sightings("npm"),
            userconfigs = dir.path().join("userconfigs").display()
        );
        let cargo = format!(
            r#"#!/bin/sh
{cargo_tokens}if [ "$1" = info ]; then
  echo "cargo $*" >> '{log}'
  spec=$2; name=${{spec%%@*}}; version=
  case "$spec" in *@*) version=${{spec#*@}};; esac
  file="{data}/$name"
  if [ -f "$file.asked" ]; then sh "$file.asked"; fi
  if [ -f "$file.unanswered" ]; then cat "$file.unanswered" >&2; exit 101; fi
  missing() {{ echo "error: could not find \`$spec\` in registry \`https://github.com/rust-lang/crates.io-index\`" >&2; exit 101; }}
  [ -f "$file" ] || missing
  if [ -n "$version" ]; then
    grep -qx "$version" "$file" || missing
  else
    version=$(tail -n 1 "$file")
  fi
  printf '%s\nversion: %s\n' "$name" "$version"; exit 0
fi
if [ "$1" = publish ]; then
  shift; name=
  for arg in "$@"; do [ "$previous" = --package ] && name=$arg; previous=$arg; done
  id=$('{cargo}' pkgid --offline --package "$name")
  version=${{id##*[@#]}}
  echo "cargo publish $name@$version $*" >> '{log}'
  file="{data}/$name"
  if [ -f "$file.fail" ]; then cat "$file.fail" >&2; exit 101; fi
  printf '%s' "$CARGO_REGISTRY_TOKEN" > '{crates_io_token}'
  if [ -f "$file.unlisted" ]; then echo "$version" >> "$file.unlisted"; else echo "$version" >> "$file"; fi
  if [ -f "$file.accepted" ]; then cat "$file.accepted" >&2; exit 101; fi
  exit 0
fi
exec '{cargo}' "$@"
"#,
            cargo = real("cargo"),
            cargo_tokens = sightings("cargo"),
            crates_io_token = dir.path().join("crates-io-token").display()
        );
        for (tool, script) in [("npm", npm), ("cargo", cargo)] {
            let path = bin.join(tool);
            std::fs::write(&path, script).unwrap();
            std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o755))
                .unwrap();
        }
        Registry { dir }
    }

    fn file(&self, name: &str) -> std::path::PathBuf {
        self.dir.path().join("data").join(name.replace('/', "%"))
    }

    /// Makes publishing `name` fail with `message` until [`Self::recover`].
    pub fn fail(&self, name: &str, message: &str) {
        let mut path = self.file(name).into_os_string();
        path.push(".fail");
        std::fs::write(path, format!("{message}\n")).unwrap();
    }

    /// Makes publishing `name` fail with `message` after the registry
    /// accepted the version.
    pub fn fail_after_accepting(&self, name: &str, message: &str) {
        let mut path = self.file(name).into_os_string();
        path.push(".accepted");
        std::fs::write(path, format!("{message}\n")).unwrap();
    }

    /// Makes `cargo info` of the crate `name` fail with the standard error
    /// `stderr` once a version of it is published that [`Self::unlisted`]
    /// holds back.
    pub fn unanswered_after_publishing(&self, name: &str, stderr: &str) {
        let file = self.file(name).display().to_string();
        std::fs::write(format!("{file}.problem"), stderr).unwrap();
        std::fs::write(
            format!("{file}.asked"),
            format!(
                "[ -s '{file}.unlisted' ] && cp '{file}.problem' '{file}.unanswered'\nexit 0\n"
            ),
        )
        .unwrap();
    }

    /// Makes `cargo info` of `name` fail with the standard error `stderr`.
    pub fn unanswered(&self, name: &str, stderr: &str) {
        let mut path = self.file(name).into_os_string();
        path.push(".unanswered");
        std::fs::write(path, stderr).unwrap();
    }

    pub fn recover(&self, name: &str) {
        let mut path = self.file(name).into_os_string();
        path.push(".fail");
        std::fs::remove_file(path).unwrap();
    }

    /// Makes the registry accept the versions of `name` that are published
    /// from now on without listing them, until [`Self::list`].
    pub fn unlisted(&self, name: &str) {
        let mut path = self.file(name).into_os_string();
        path.push(".unlisted");
        std::fs::write(path, "").unwrap();
    }

    /// The shell command that lists the versions of `name` that
    /// [`Self::unlisted`] held back.
    pub fn listing(&self, name: &str) -> String {
        let file = self.file(name).display().to_string();
        format!("cat '{file}.unlisted' >> '{file}' && rm '{file}.unlisted'")
    }

    /// Lists the versions of `name` that [`Self::unlisted`] held back.
    pub fn list(&self, name: &str) {
        self.run_shell(&self.listing(name));
    }

    /// Lists the versions of the crate `name` that [`Self::unlisted`] holds
    /// back when `cargo info` asks about the crate for the `question`th
    /// time since their publication.
    pub fn listed_at_question(&self, name: &str, question: usize) {
        let file = self.file(name).display().to_string();
        let listing = self.listing(name);
        std::fs::write(
            format!("{file}.asked"),
            format!(
                "[ -s '{file}.unlisted' ] || exit 0\n\
                 echo asked >> '{file}.questions'\n\
                 if [ \"$(wc -l < '{file}.questions')\" -ge {question} ]; then {listing}; fi\n"
            ),
        )
        .unwrap();
    }

    fn run_shell(&self, command: &str) {
        let status = Command::new("sh").args(["-c", command]).status().unwrap();
        assert!(status.success(), "{command}");
    }

    /// The Cargo registry token the last `cargo publish` received.
    pub fn crates_io_token(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("crates-io-token")).unwrap_or_default()
    }

    /// Runs the shell command `command` after `npm publish` published
    /// `name`.
    pub fn after_publishing(&self, name: &str, command: &str) {
        let mut path = self.file(name).into_os_string();
        path.push(".then");
        std::fs::write(path, command).unwrap();
    }

    /// Sets the npm distribution tag `latest` of `name`.
    pub fn latest(&self, name: &str, version: &str) {
        let mut path = self.file(name).into_os_string();
        path.push(".latest");
        std::fs::write(path, version).unwrap();
    }

    /// The versions the registry holds of `name`.
    pub fn versions(&self, name: &str) -> Vec<String> {
        std::fs::read_to_string(self.file(name))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// The `PATH` with the stand-ins first.
    pub fn path(&self) -> std::ffi::OsString {
        let mut paths = vec![self.dir.path().join("bin")];
        paths.extend(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        ));
        std::env::join_paths(paths).unwrap()
    }

    /// The Cargo registry tokens and ID tokens for crates.io the stand-ins
    /// received, one line per token and invocation: the tool, its first
    /// argument and the variable.
    pub fn token_sightings(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("tokens")).unwrap_or_default()
    }

    /// The user configurations npm was given with `--userconfig`: for each
    /// invocation a line with `npm`, its first argument and the file, and
    /// then the file's lines as they read when npm ran.
    pub fn userconfigs(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("userconfigs")).unwrap_or_default()
    }

    /// A stand-in for cosign, whose signatures and verifications are among
    /// the queries. It signs with the token cosign reads, each time to other
    /// bytes, names the credentials of the tests it received among the token
    /// sightings, and verifies a bundle as its own over the same file.
    pub fn cosign(&self) -> std::path::PathBuf {
        let dir = self.dir.path().display();
        let script = format!(
            r#"#!/bin/sh
for name in COSIGN_ID_TOKEN NPM_ID_TOKEN CRATES_IO_ID_TOKEN CARGO_REGISTRY_TOKEN; do
  if printenv "$name" > /dev/null; then echo "cosign $1 $name" >> '{dir}/tokens'; fi
done
if [ "${{SIGSTORE_ID_TOKEN+set}}" ]; then echo "cosign $1 SIGSTORE_ID_TOKEN $SIGSTORE_ID_TOKEN" >> '{dir}/tokens'; fi
command=$1
echo "cosign $command" >> '{dir}/queries'
if [ -f '{dir}/cosign.fail' ]; then cat '{dir}/cosign.fail' >&2; exit 1; fi
shift
while [ $# -gt 1 ]; do
  case "$1" in
    --bundle) bundle=$2; shift ;;
    --certificate-identity) identity=$2; shift ;;
    --certificate-oidc-issuer) issuer=$2; shift ;;
  esac
  shift
done
signed="signed $(cksum < "$1")"
if [ "$command" = sign-blob ]; then
  [ -n "$SIGSTORE_ID_TOKEN" ] || {{ echo 'no identity token' >&2; exit 1; }}
  echo x >> '{dir}/signatures'
  echo "$signed" > "$bundle"
  echo "signature $(wc -l < '{dir}/signatures' | tr -d ' ')" >> "$bundle"
  exit 0
fi
echo "$issuer $identity" >> '{dir}/identities'
[ "$(head -n 1 "$bundle")" = "$signed" ] || {{ echo 'invalid signature' >&2; exit 1; }}
"#
        );
        let path = self.dir.path().join("cosign");
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        path
    }

    /// Makes cosign fail with `message`.
    pub fn fail_cosign(&self, message: &str) {
        std::fs::write(self.dir.path().join("cosign.fail"), format!("{message}\n")).unwrap();
    }

    /// The issuers and identities cosign was to verify signatures of.
    pub fn identities(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("identities")).unwrap_or_default()
    }

    /// The queries and publications the stand-ins answered, one per line.
    pub fn queries(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("queries")).unwrap_or_default()
    }
}
