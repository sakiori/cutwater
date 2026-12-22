//! The shell steps of the CI/CD component, templates/release.yml, run with
//! `sh` and `set -e`, as GitLab's runners run a job's script, against local
//! servers. The tests marked ignored run cosign and shellcheck; CI's
//! `test-component` job runs them with the cosign and shellcheck of the
//! shared CI flow's image, named by `CUTWATER_TEST_COSIGN` and
//! `CUTWATER_TEST_SHELLCHECK`.
//! They verify a bundle of Sigstore's conformance suite against the trusted
//! root it was signed under (tests/fixtures/sigstore), so they reach no
//! Sigstore service.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use mockito::Server;
use serde_json::Value;

const TEMPLATE: &str = include_str!("../templates/release.yml");
/// The release pipeline of cutwater, as GitLab.com's ID tokens name it in
/// the certificates Sigstore issues for them.
const IDENTITY: &str = "https://gitlab.com/sakiori-oss/cutwater//.gitlab-ci.yml@refs/heads/main";
const ISSUER: &str = "https://gitlab.com";
/// The signer of the conformance suite's bundles.
const FIXTURE_IDENTITY: &str = "https://github.com/sigstore-conformance/extremely-dangerous-public-oidc-beacon/.github/workflows/extremely-dangerous-oidc-beacon.yml@refs/heads/main";
const FIXTURE_ISSUER: &str = "https://token.actions.githubusercontent.com";

/// The two items of `.cutwater-tool`'s `before_script` that the component
/// writes itself: the definitions of the steps and the installation.
fn steps() -> (String, String) {
    let jobs = jobs();
    let items = jobs[".cutwater-tool"]["before_script"]
        .as_array()
        .expect("`.cutwater-tool` has a before_script");
    let item = |index: usize| items[index].as_str().expect("a script line").to_string();
    (item(0), item(1))
}

/// The template's document of jobs.
fn jobs() -> Value {
    let documents: Vec<Value> = serde_saphyr::from_multiple(TEMPLATE).expect("the template parses");
    let [_, jobs] = documents.as_slice() else {
        panic!("the template has a spec and a document of jobs");
    };
    jobs.clone()
}

/// A directory to run the steps in, with stand-ins for commands put first
/// on the `PATH`.
struct Job {
    dir: tempfile::TempDir,
}

impl Job {
    fn new() -> Job {
        let job = Job {
            dir: tempfile::tempdir().unwrap(),
        };
        for dir in ["project", "fakes", "tmp"] {
            std::fs::create_dir(job.path(dir)).unwrap();
        }
        std::fs::write(job.path("steps.sh"), steps().0).unwrap();
        job
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// Puts an executable `name` running `script` first on the `PATH`.
    fn fake(&self, name: &str, script: &str) {
        let file = self.path("fakes").join(name);
        std::fs::write(&file, format!("#!/bin/sh\n{script}")).unwrap();
        executable(&file);
    }

    /// Runs `script` in the project directory after the steps' definitions.
    fn run(&self, script: &str, env: &[(&str, &str)]) -> Output {
        let path = format!(
            "{}:{}",
            self.path("fakes").display(),
            std::env::var("PATH").unwrap()
        );
        Command::new("sh")
            .arg("-c")
            .arg(format!("set -e\n. \"$CUTWATER_TEST_STEPS\"\n{script}"))
            .current_dir(self.path("project"))
            .env_remove("CARGO_REGISTRY_TOKEN")
            .env_remove("CUTWATER_HOME")
            .env_remove("CRATES_IO_ID_TOKEN")
            .env("CUTWATER_TEST_STEPS", self.path("steps.sh"))
            .env("TMPDIR", self.path("tmp"))
            .env("PATH", path)
            .envs(env.iter().copied())
            .output()
            .unwrap()
    }
}

fn executable(file: &Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[track_caller]
fn assert_success(output: &Output) {
    assert!(
        output.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        stdout(output),
        stderr(output)
    );
}

#[track_caller]
fn assert_failure(output: &Output, message: &str) {
    assert!(!output.status.success(), "stdout:\n{}", stdout(output));
    assert!(
        stderr(output).contains(message),
        "stderr:\n{}",
        stderr(output)
    );
}

/// A release archive whose `cutwater` reports `reported`.
fn archive(reported: &str) -> Vec<u8> {
    let script = format!("#!/bin/sh\necho '{reported}'\n");
    let mut builder = tar::Builder::new(flate2::write::GzEncoder::new(
        Vec::new(),
        flate2::Compression::default(),
    ));
    let mut header = tar::Header::new_gnu();
    header.set_size(script.len() as u64);
    header.set_mode(0o755);
    header.set_cksum();
    builder
        .append_data(&mut header, "cutwater", script.as_bytes())
        .unwrap();
    builder.into_inner().unwrap().finish().unwrap()
}

fn sha256(content: &[u8]) -> String {
    cutwater::assets::sha256(content)
}

/// The release target of the machine the tests run on, as the component
/// names it.
fn host_target() -> String {
    let output = Job::new().run("cutwater_target", &[]);
    assert_success(&output);
    stdout(&output).trim().to_string()
}

/// The installation line of the template with the component's context and
/// inputs as GitLab interpolates them.
fn installation(inputs: &[(&str, &str)]) -> String {
    let mut line = steps().1;
    for (name, value) in inputs {
        let placeholder = format!("$[[ {name} ]]");
        assert!(line.contains(&placeholder), "{line} lacks {placeholder}");
        line = line.replace(&placeholder, value);
    }
    assert!(!line.contains("$[["), "{line} has an input left");
    line
}

/// A download location holding release 1.4.0 for the host, whose archive
/// `SHA256SUMS` lists with `listed`, or with its own checksum.
fn release(server: &mut Server, listed: Option<&str>) -> Vec<mockito::Mock> {
    let name = format!("cutwater-1.4.0-{}.tar.gz", host_target());
    let content = archive("cutwater 1.4.0");
    let sums = format!(
        "{}  cutwater-1.4.0-x86_64-apple-darwin.tar.gz\n{}  {name}\n",
        sha256(b"another"),
        listed.map_or_else(|| sha256(&content), str::to_string)
    );
    vec![
        server
            .mock("GET", format!("/cutwater/1.4.0/{name}").as_str())
            .with_body(content)
            .create(),
        server
            .mock("GET", "/cutwater/1.4.0/SHA256SUMS")
            .with_body(sums)
            .create(),
        server
            .mock("GET", "/cutwater/1.4.0/SHA256SUMS.sigstore.json")
            .with_body("{}")
            .create(),
    ]
}

/// cosign and its verification as stand-ins that record their arguments.
const STAND_INS: &str = r#"
cutwater_cosign() { echo "cosign $*" >> "$CUTWATER_TEST_LOG"; : > "$3/cosign"; }
cutwater_verify() { echo "verify $4 $5 [$6]" >> "$CUTWATER_TEST_LOG"; return "${CUTWATER_TEST_VERIFY:-0}"; }
"#;

fn install(server: &Server, reference: &str, verified: bool) -> (Job, Output) {
    let job = Job::new();
    let line = installation(&[
        ("inputs.download-url", &format!("{}/cutwater", server.url())),
        ("component.version", ""),
        ("component.reference", reference),
        ("inputs.cosign-url", &format!("{}/cosign", server.url())),
        ("inputs.trusted-root", ""),
        ("inputs.binary", ""),
    ]);
    let log = job.path("log");
    let output = job.run(
        &format!("{STAND_INS}{line}\ncutwater --version\n"),
        &[
            ("CUTWATER_TEST_LOG", log.to_str().unwrap()),
            ("CUTWATER_TEST_VERIFY", if verified { "0" } else { "1" }),
        ],
    );
    (job, output)
}

#[test]
fn target_of_each_runner() {
    let job = Job::new();
    job.fake(
        "uname",
        "case $1 in -s) echo \"$FAKE_SYSTEM\" ;; -m) echo \"$FAKE_MACHINE\" ;; esac\n",
    );
    for (system, machine, target) in [
        ("Linux", "x86_64", "x86_64-unknown-linux-musl"),
        ("Linux", "aarch64", "aarch64-unknown-linux-musl"),
        ("Darwin", "x86_64", "x86_64-apple-darwin"),
        ("Darwin", "arm64", "aarch64-apple-darwin"),
    ] {
        let output = job.run(
            "cutwater_target",
            &[("FAKE_SYSTEM", system), ("FAKE_MACHINE", machine)],
        );
        assert_success(&output);
        assert_eq!(stdout(&output).trim(), target);
    }
    let output = job.run(
        "cutwater_target",
        &[("FAKE_SYSTEM", "Linux"), ("FAKE_MACHINE", "riscv64")],
    );
    assert_failure(&output, "no release for Linux on riscv64");
}

#[test]
fn version_from_the_component_context() {
    let job = Job::new();
    for (version, reference, expected) in [
        ("1.4.0", "~latest", "1.4.0"),
        ("1.4.0", "1.4", "1.4.0"),
        ("", "1.4.0", "1.4.0"),
        ("null", "2.0.0-rc.1", "2.0.0-rc.1"),
    ] {
        let output = job.run(&format!("cutwater_version '{version}' '{reference}'"), &[]);
        assert_success(&output);
        assert_eq!(stdout(&output).trim(), expected, "{version} @{reference}");
    }
    // cutwater's tags carry no `v`, so `v1.4.0` names no release.
    for reference in [
        "main",
        "0d1f2a3b4c5d6e7f8091a2b3c4d5e6f708192a3b",
        "1.4",
        "v1.4.0",
    ] {
        let output = job.run(&format!("cutwater_version '' '{reference}'"), &[]);
        assert_failure(
            &output,
            &format!("included as @{reference}, which names no release"),
        );
    }
}

#[test]
fn installation_verifies_the_signature_then_the_archive() {
    let mut server = Server::new();
    let mocks = release(&mut server, None);
    let (job, output) = install(&server, "1.4.0", true);
    assert_success(&output);
    for mock in mocks {
        mock.assert();
    }
    assert!(stdout(&output).contains("installed cutwater 1.4.0"));
    assert!(stdout(&output).ends_with("cutwater 1.4.0\n"));
    let log = std::fs::read_to_string(job.path("log")).unwrap();
    let cosign = format!("{}/cosign", server.url());
    assert!(
        log.starts_with(&format!("cosign {cosign} {} ", host_target())),
        "{log}"
    );
    assert!(
        log.ends_with(&format!("verify {IDENTITY} {ISSUER} []\n")),
        "{log}"
    );
    // Nothing of the installation lies in the project directory.
    assert_eq!(job.path("project").read_dir().unwrap().count(), 0);
}

#[test]
fn failed_verification_installs_nothing() {
    let mut server = Server::new();
    let _mocks = release(&mut server, None);
    let (_job, output) = install(&server, "1.4.0", false);
    assert!(!output.status.success());
    assert!(
        !stdout(&output).contains("installed"),
        "{}",
        stdout(&output)
    );
}

#[test]
fn archive_with_another_checksum_is_refused() {
    let mut server = Server::new();
    let _mocks = release(&mut server, Some(&sha256(b"what was signed")));
    let (_job, output) = install(&server, "1.4.0", true);
    assert_failure(
        &output,
        "does not have the checksum SHA256SUMS lists for it",
    );
}

#[test]
fn archive_that_sha256sums_does_not_list_is_refused() {
    let job = Job::new();
    std::fs::write(
        job.path("tmp/SHA256SUMS"),
        format!("{}  other.tar.gz\n", sha256(b"x")),
    )
    .unwrap();
    std::fs::write(
        job.path("tmp/cutwater-1.4.0-x.tar.gz"),
        archive("cutwater 1.4.0"),
    )
    .unwrap();
    let output = job.run(
        "cutwater_unpack ../tmp/SHA256SUMS ../tmp/cutwater-1.4.0-x.tar.gz ../tmp",
        &[],
    );
    assert_failure(&output, "SHA256SUMS does not list cutwater-1.4.0-x.tar.gz");
}

#[test]
fn missing_release_is_named() {
    let server = Server::new();
    let (_job, output) = install(&server, "1.4.0", true);
    assert_failure(
        &output,
        &format!("cannot download {}/cutwater/1.4.0/", server.url()),
    );
}

#[test]
fn reference_without_a_release_installs_nothing() {
    let server = Server::new();
    let (_job, output) = install(&server, "main", true);
    assert_failure(&output, "included as @main, which names no release");
}

#[test]
fn cosign_with_another_checksum_is_refused() {
    let mut server = Server::new();
    let target = host_target();
    let file = match target.as_str() {
        "x86_64-unknown-linux-musl" => "cosign-linux-amd64",
        "aarch64-unknown-linux-musl" => "cosign-linux-arm64",
        "x86_64-apple-darwin" => "cosign-darwin-amd64",
        _ => "cosign-darwin-arm64",
    };
    let mock = server
        .mock("GET", format!("/v3.1.4/{file}").as_str())
        .with_body("not cosign")
        .create();
    let job = Job::new();
    let output = job.run(
        &format!("cutwater_cosign '{}' {target} ../tmp", server.url()),
        &[],
    );
    mock.assert();
    assert_failure(&output, "is not cosign 3.1.4");
    assert!(!job.path("tmp/cosign").exists());
}

#[test]
fn binary_input_runs_the_pipeline_s_executable() {
    let server = Server::new();
    let job = Job::new();
    std::fs::create_dir_all(job.path("project/target")).unwrap();
    std::fs::write(
        job.path("project/target/cutwater"),
        "#!/bin/sh\necho 'cutwater 0.1.0'\n",
    )
    .unwrap();
    let line = installation(&[
        ("inputs.download-url", &format!("{}/cutwater", server.url())),
        ("component.version", ""),
        (
            "component.reference",
            "0d1f2a3b4c5d6e7f8091a2b3c4d5e6f708192a3b",
        ),
        ("inputs.cosign-url", &format!("{}/cosign", server.url())),
        ("inputs.trusted-root", ""),
        ("inputs.binary", "target/cutwater"),
    ]);
    let output = job.run(&format!("{line}\ncutwater --version\n"), &[]);
    assert_success(&output);
    assert_eq!(
        stdout(&output),
        "running target/cutwater: cutwater 0.1.0\ncutwater 0.1.0\n"
    );
}

#[test]
fn publish_record_is_kept_when_publish_fails() {
    let job = Job::new();
    job.fake(
        "cutwater",
        "test \"$*\" = 'publish --json' || exit 9\necho '{\"units\":[]}'\nexit 1\n",
    );
    let home = job.path("tmp");
    let output = job.run(
        "cutwater_publish false https://cosign.example",
        &[("CUTWATER_HOME", home.to_str().unwrap())],
    );
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        std::fs::read_to_string(job.path("project/cutwater-publish.json")).unwrap(),
        "{\"units\":[]}\n"
    );
}

/// The publishing step of a job in which `cutwater released` prints
/// `released` and `cutwater publish` exits with `code`, with
/// `sign-checksums` as `sign`; the arguments of `publish`, and what the step
/// downloaded.
fn publishing(sign: &str, released: &str, code: i32) -> (Job, Output, String) {
    let job = Job::new();
    job.fake(
        "cutwater",
        &format!(
            "case $1 in\n  released) printf '{released}' ;;\n  publish) echo \"$*\" >> ../log\n    \
             for last; do :; done\n    [ \"$last\" = --json ] || [ -f \"$last\" ] || exit 9\n    \
             echo '{{}}'; exit {code} ;;\nesac\n"
        ),
    );
    let line = jobs()["cutwater-publish"]["script"][1]
        .as_str()
        .unwrap()
        .replace("$[[ inputs.sign-checksums ]]", sign)
        .replace("$[[ inputs.cosign-url ]]", "https://cosign.example");
    assert!(!line.contains("$[["), "{line}");
    let (home, log) = (job.path("tmp"), job.path("log"));
    let output = job.run(
        &format!("{STAND_INS}{line}"),
        &[
            ("CUTWATER_HOME", home.to_str().unwrap()),
            ("CUTWATER_TEST_LOG", log.to_str().unwrap()),
        ],
    );
    let log = std::fs::read_to_string(log).unwrap_or_default();
    (job, output, log)
}

/// With `sign-checksums` the job hands `cutwater publish` the pinned
/// cosign, which it downloads for a commit that releases something and
/// deletes afterwards; without it, or for any other commit, it downloads
/// nothing.
#[test]
fn publish_signs_with_the_pinned_cosign_when_asked() {
    let (job, output, log) = publishing("true", "cli 1.0.0 npm\\n", 0);
    assert_success(&output);
    let home = job.path("tmp").display().to_string();
    assert_eq!(
        log,
        format!(
            "cosign https://cosign.example {} {home}\npublish --json --sign-with {home}/cosign\n",
            host_target()
        )
    );
    assert!(!job.path("tmp/cosign").exists());
    let (_job, output, _) = publishing("true", "cli 1.0.0 npm\\n", 2);
    assert_eq!(output.status.code(), Some(2));

    for (sign, released) in [("false", "cli 1.0.0 npm\\n"), ("true", "")] {
        let (_job, output, log) = publishing(sign, released, 0);
        assert_success(&output);
        assert_eq!(log, "publish --json\n", "{sign} {released}");
    }
}

/// A cosign that cannot be had stops the job before `cutwater publish`.
#[test]
fn publish_does_not_run_without_the_cosign_it_was_asked_for() {
    let job = Job::new();
    job.fake(
        "cutwater",
        "case $1 in released) echo cli ;; *) echo ran > ../ran ;; esac\n",
    );
    let server = Server::new();
    let home = job.path("tmp");
    let output = job.run(
        &format!("cutwater_publish true '{}'", server.url()),
        &[("CUTWATER_HOME", home.to_str().unwrap())],
    );
    assert_failure(&output, "cannot download");
    assert!(!job.path("ran").exists());
}

/// GitLab gives a job's ID tokens the job's timeout as their lifetime, so
/// `cutwater-publish` has one, long enough for the default wait for the
/// registries and the tags after it, and asks for the ID tokens of the ways
/// to authenticate that the inputs choose.
#[test]
fn publish_job_has_a_timeout_and_the_id_tokens_of_its_authentication() {
    let documents: Vec<Value> = serde_saphyr::from_multiple(TEMPLATE).unwrap();
    let inputs = &documents[0]["spec"]["inputs"];
    assert_eq!(inputs["publish-timeout"]["default"], "1h");
    let jobs = jobs();
    let publish = &jobs["cutwater-publish"];
    assert_eq!(publish["timeout"], "$[[ inputs.publish-timeout ]]");
    assert_eq!(
        publish["extends"],
        serde_json::json!([
            ".cutwater-tool",
            ".cutwater-npm-$[[ inputs.npm-auth ]]",
            ".cutwater-crates-io-$[[ inputs.crates-io-auth ]]",
            ".cutwater-sign-checksums-$[[ inputs.sign-checksums ]]"
        ])
    );
    assert_eq!(
        jobs[".cutwater-npm-trusted-publishing"]["id_tokens"],
        serde_json::json!({
            "NPM_ID_TOKEN": { "aud": "npm:registry.npmjs.org" },
            "SIGSTORE_ID_TOKEN": { "aud": "sigstore" }
        })
    );
    assert_eq!(
        jobs[".cutwater-crates-io-trusted-publishing"]["id_tokens"],
        serde_json::json!({ "CRATES_IO_ID_TOKEN": { "aud": "crates.io" } })
    );
    // cosign's token is not npm's, which npm would read.
    assert_eq!(
        jobs[".cutwater-sign-checksums-true"]["id_tokens"],
        serde_json::json!({ "COSIGN_ID_TOKEN": { "aud": "sigstore" } })
    );
    let sign = &inputs["sign-checksums"];
    assert_eq!(
        (&sign["type"], &sign["default"]),
        (&"boolean".into(), &false.into())
    );
    for token in [
        ".cutwater-npm-token",
        ".cutwater-crates-io-token",
        ".cutwater-sign-checksums-false",
        ".cutwater-tool",
    ] {
        assert_eq!(jobs[token].get("id_tokens"), None, "{token}");
    }
    // No shell step exchanges or revokes a token any more.
    assert_eq!(publish.get("after_script"), None);
    assert!(!TEMPLATE.contains("trusted_publishing/tokens"));
}

/// The one item of a job's `script` in the template.
fn script(job: &str) -> String {
    let jobs = jobs();
    let [item] = jobs[job]["script"]
        .as_array()
        .unwrap_or_else(|| panic!("`{job}` has a script"))
        .as_slice()
    else {
        panic!("the script of `{job}` is one item");
    };
    item.as_str().expect("a script line").to_string()
}

/// A job whose `cutwater` records its arguments and writes `dotenv` to the
/// file `released --dotenv` names.
fn released_job(dotenv: &str) -> Job {
    let job = Job::new();
    job.fake(
        "cutwater",
        &format!(
            "echo \"$*\" >> ../log\n[ \"$1 $2\" = 'released --dotenv' ] || exit 9\nprintf '{dotenv}' > \"$3\"\n"
        ),
    );
    job
}

/// `cutwater-released` reports what `cutwater released --dotenv` writes in a
/// push pipeline of the default branch.
#[test]
fn released_job_reports_the_tool_s_answer_in_a_push_pipeline() {
    let jobs = jobs();
    let released = &jobs["cutwater-released"];
    assert_eq!(released["extends"], ".cutwater-tool");
    assert_eq!(released["stage"], ".pre");
    assert_eq!(
        released["rules"],
        serde_json::json!([{ "if": "$CI_COMMIT_BRANCH == $CI_DEFAULT_BRANCH" }])
    );
    let file = released["artifacts"]["reports"]["dotenv"]
        .as_str()
        .expect("a dotenv report");
    let answer =
        "CUTWATER_RELEASED=true\nCUTWATER_RELEASED_VERSION=1.4.0\nCUTWATER_RELEASED_TAG=v1.4.0\n";
    let job = released_job(&answer.replace('\n', "\\n"));
    let output = job.run(
        &script("cutwater-released"),
        &[("CI_PIPELINE_SOURCE", "push")],
    );
    assert_success(&output);
    assert_eq!(
        std::fs::read_to_string(job.path("project").join(file)).unwrap(),
        answer
    );
    assert_eq!(
        std::fs::read_to_string(job.path("log")).unwrap(),
        format!("released --dotenv {file}\n")
    );
    assert!(stdout(&output).ends_with(answer), "{}", stdout(&output));
}

/// A failure of the tool fails the job: it must not pass with an empty or a
/// stale answer.
#[test]
fn released_job_fails_when_the_tool_fails() {
    let job = Job::new();
    job.fake("cutwater", "exit 2\n");
    let output = job.run(
        &script("cutwater-released"),
        &[("CI_PIPELINE_SOURCE", "push")],
    );
    assert!(!output.status.success(), "{}", stdout(&output));
}

/// A scheduled pipeline, or one started by hand or by the API, releases
/// nothing, even on a release commit: the job does not ask the tool.
#[test]
fn released_job_reports_false_in_a_pipeline_that_is_not_a_push() {
    for source in ["web", "api", "schedule"] {
        let job = released_job("CUTWATER_RELEASED=true\\n");
        let output = job.run(
            &script("cutwater-released"),
            &[("CI_PIPELINE_SOURCE", source)],
        );
        assert_success(&output);
        assert_eq!(
            std::fs::read_to_string(job.path("project/cutwater-released.env")).unwrap(),
            "CUTWATER_RELEASED=false\n",
            "{source}"
        );
        assert!(!job.path("log").exists(), "{source}: cutwater ran");
        assert!(
            stdout(&output).contains(&format!("this is a {source} pipeline")),
            "{}",
            stdout(&output)
        );
    }
}

/// The script of `.cutwater-release`, followed by the work of the job that
/// takes it, in a pipeline of `branch` with CUTWATER_RELEASED as `released`.
fn guarded(branch: Option<&str>, released: Option<&str>) -> Output {
    let mut env = vec![("CI_DEFAULT_BRANCH", "main")];
    env.extend(branch.map(|branch| ("CI_COMMIT_BRANCH", branch)));
    env.extend(released.map(|released| ("CUTWATER_RELEASED", released)));
    let job = Job::new();
    Command::new("sh")
        .arg("-c")
        .arg(format!(
            "set -e\n{}\necho 'the job works'\n",
            script(".cutwater-release")
        ))
        .current_dir(job.path("project"))
        .env_remove("CI_COMMIT_BRANCH")
        .env_remove("CUTWATER_RELEASED")
        .envs(env)
        .output()
        .unwrap()
}

/// On the default branch the guard lets the job of a release commit work,
/// ends the job of any other commit successfully, and fails a job that the
/// report of `cutwater-released` did not reach, naming what it lacks.
#[test]
fn release_guard_decides_on_the_default_branch() {
    let output = guarded(Some("main"), Some("true"));
    assert_success(&output);
    assert_eq!(stdout(&output), "the job works\n");

    let output = guarded(Some("main"), Some("false"));
    assert_success(&output);
    assert_eq!(
        stdout(&output),
        "this commit releases nothing, so this job has nothing to do\n"
    );

    for released in [None, Some("yes")] {
        let output = guarded(Some("main"), released);
        assert_failure(&output, "add needs: cutwater-released");
        assert_eq!(stdout(&output), "", "{released:?}");
    }
}

/// Off the default branch, as in a merge request pipeline, which has no
/// CI_COMMIT_BRANCH, the job works whatever the variable holds.
#[test]
fn release_guard_is_silent_off_the_default_branch() {
    for branch in [None, Some("feature")] {
        for released in [None, Some("false"), Some("true")] {
            let output = guarded(branch, released);
            assert_success(&output);
            assert_eq!(
                stdout(&output),
                "the job works\n",
                "{branch:?} {released:?}"
            );
            assert_eq!(stderr(&output), "", "{branch:?} {released:?}");
        }
    }
}

/// The rule of `.cutwater-release`, and what both projects that use the
/// component set by hand before it did: the jobs that change something
/// outside the pipeline are not run again by GitLab, and the jobs that run
/// the tool on the default branch restore no cache.
#[test]
fn release_rule_and_the_retry_and_cache_of_the_default_branch_jobs() {
    let jobs = jobs();
    assert_eq!(
        jobs[".cutwater-release"]["rules"],
        serde_json::json!([{
            "if": "$CI_COMMIT_BRANCH == $CI_DEFAULT_BRANCH && $CI_PIPELINE_SOURCE == \"push\"",
            "changes": [".cutwater/versions.toml"]
        }])
    );
    for job in ["cutwater-mr", "cutwater-publish"] {
        assert_eq!(jobs[job]["retry"], 0, "{job}");
    }
    for job in ["cutwater-mr", "cutwater-publish", "cutwater-released"] {
        assert_eq!(jobs[job]["cache"], serde_json::json!([]), "{job}");
    }
}

fn cosign() -> PathBuf {
    PathBuf::from(std::env::var_os("CUTWATER_TEST_COSIGN").unwrap_or_else(|| {
        panic!("CUTWATER_TEST_COSIGN names no cosign; see the module's comment")
    }))
}

#[test]
#[ignore = "needs cosign, as CI's test-component job provides"]
fn pinned_cosign_is_the_one_the_ci_image_carries() {
    let mut server = Server::new();
    let target = host_target();
    let file = match target.as_str() {
        "x86_64-unknown-linux-musl" => "cosign-linux-amd64",
        "aarch64-unknown-linux-musl" => "cosign-linux-arm64",
        "x86_64-apple-darwin" => "cosign-darwin-amd64",
        _ => "cosign-darwin-arm64",
    };
    let mock = server
        .mock("GET", format!("/v3.1.4/{file}").as_str())
        .with_body_from_file(cosign())
        .create();
    let job = Job::new();
    let output = job.run(
        &format!("cutwater_cosign '{}' {target} ../tmp", server.url()),
        &[],
    );
    mock.assert();
    assert_success(&output);
    assert!(job.path("tmp/cosign").exists());
}

#[test]
#[ignore = "needs cosign, as CI's test-component job provides"]
fn signature_is_verified_against_the_signer_and_the_trusted_root() {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sigstore");
    let job = Job::new();
    std::fs::copy(fixtures.join("a.txt"), job.path("tmp/signed")).unwrap();
    std::fs::write(job.path("tmp/tampered"), "DO NOT MODIFY ME!\n").unwrap();
    let verify = |file: &str, identity: &str, issuer: &str| {
        job.run(
            &format!(
                "cutwater_verify '{}' ../tmp/{file} '{}' '{identity}' '{issuer}' '{}'",
                cosign().display(),
                fixtures.join("a.txt.sigstore.json").display(),
                fixtures.join("trusted_root.json").display()
            ),
            &[],
        )
    };
    assert_success(&verify("signed", FIXTURE_IDENTITY, FIXTURE_ISSUER));
    assert_failure(
        &verify("tampered", FIXTURE_IDENTITY, FIXTURE_ISSUER),
        "is not that of cutwater's release pipeline",
    );
    assert_failure(
        &verify("signed", IDENTITY, ISSUER),
        &format!("is not that of cutwater's release pipeline, {IDENTITY}"),
    );
    let missing = job.run(
        "cutwater_verify cosign ../tmp/signed bundle identity issuer missing-root.json",
        &[],
    );
    assert_failure(&missing, "the trusted root missing-root.json is not a file");
}

#[test]
#[ignore = "needs shellcheck, as CI's test-component job provides"]
fn steps_pass_shellcheck() {
    let shellcheck = std::env::var_os("CUTWATER_TEST_SHELLCHECK").unwrap_or_else(|| {
        panic!("CUTWATER_TEST_SHELLCHECK names no shellcheck; see the module's comment")
    });
    let job = Job::new();
    for name in ["cutwater-released", ".cutwater-release"] {
        std::fs::write(job.path(name), script(name)).unwrap();
    }
    for file in ["steps.sh", "cutwater-released", ".cutwater-release"] {
        let output = Command::new(&shellcheck)
            .arg("--shell=sh")
            .arg(job.path(file))
            .output()
            .unwrap();
        assert_success(&output);
    }
}
