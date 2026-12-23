//! The two files that `publish` writes over the files of a release,
//! `SHA256SUMS` and its signature, against a mock of GitLab's API and
//! stand-ins for the registries and cosign.

mod common;

use common::publish::{Bodies, GitLab, Package, TOKEN};
use common::{Registry, Repo, released_as};
use predicates::prelude::*;
use predicates::str::contains;
use serde_json::Value;

const SUMS: &str = "SHA256SUMS";
const BUNDLE: &str = "SHA256SUMS.sigstore.json";
const LINUX: (&str, &str) = ("cli-linux.tar.gz", "linux");
const MACOS: (&str, &str) = ("cli-macos.tar.gz", "macos");
const IDENTITY: &str = "acme/cli//.gitlab-ci.yml@refs/heads/main";

/// An npm package whose release has two files, built, at its release
/// commit, which is returned too.
fn cli() -> (Repo, String) {
    let repo = Repo::with(
        "[npm]\ndiscover = true\ntag = \"v{version}\"\n\n\
         [[unit]]\nname = \"cli\"\nassets = [\"dist/*.tar.gz\"]\n",
        &[
            (
                "package.json",
                "{\n  \"name\": \"cli\",\n  \"version\": \"1.0.0\"\n}\n",
            ),
            (
                ".cutwater/versions.toml",
                &released_as("v{version}", &[("cli", "1.0.0")]),
            ),
            ("CHANGELOG.md", "# cli\n\n## 1.0.0\n\n- First.\n"),
        ],
    );
    built(repo)
}

/// [`cli`] as a tool that goes to no registry.
fn tool() -> (Repo, String) {
    let repo = Repo::with(
        "[[unit]]\nname = \"cli\"\npath = \"cmd\"\nadapter = \"none\"\ntag = \"v{version}\"\n\
         assets = [\"dist/*.tar.gz\"]\n",
        &[
            ("cmd/main.go", "package main\n"),
            (
                ".cutwater/versions.toml",
                &released_as("v{version}", &[("cli", "1.0.0")]),
            ),
            ("cmd/CHANGELOG.md", "# cli\n\n## 1.0.0\n\n- First.\n"),
        ],
    );
    built(repo)
}

fn built(repo: Repo) -> (Repo, String) {
    let release = repo.git(&["rev-parse", "HEAD"]);
    repo.write("dist/cli-macos.tar.gz", MACOS.1);
    repo.write("dist/cli-linux.tar.gz", LINUX.1);
    (repo, release)
}

fn publish(repo: &Repo, gitlab: &GitLab, registry: &Registry) -> assert_cmd::Command {
    let mut command = repo.cutwater();
    command
        .arg("publish")
        .env("PATH", registry.path())
        .env("GITLAB_CI", "true")
        .env("CI_COMMIT_BRANCH", "main")
        .env("CI_SERVER_URL", gitlab.url())
        .env("CI_PROJECT_ID", "7")
        .env("CI_PROJECT_PATH", "acme/cli")
        .env("CI_CONFIG_PATH", ".gitlab-ci.yml")
        .env("CUTWATER_GITLAB_TOKEN", TOKEN)
        .env_remove("SIGSTORE_ID_TOKEN")
        .env_remove("NPM_ID_TOKEN")
        .env_remove("COSIGN_ID_TOKEN");
    command
}

/// [`publish`] that signs with the stand-in for cosign and an ID token.
fn publish_signed(repo: &Repo, gitlab: &GitLab, registry: &Registry) -> assert_cmd::Command {
    let mut command = publish(repo, gitlab, registry);
    command
        .arg("--sign-with")
        .arg(registry.cosign())
        .env("COSIGN_ID_TOKEN", "for-cosign");
    command
}

/// `SHA256SUMS` over `files`, given in the order of their names.
fn sums(files: &[(&str, &str)]) -> String {
    files
        .iter()
        .map(|(name, content)| {
            format!("{}  {name}\n", cutwater::assets::sha256(content.as_bytes()))
        })
        .collect()
}

/// The bundle that the stand-in for cosign makes of `content`.
fn bundle(content: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("content");
    std::fs::write(&file, content).unwrap();
    let sum = std::process::Command::new("cksum")
        .stdin(std::fs::File::open(file).unwrap())
        .output()
        .unwrap();
    format!(
        "signed {}\nsignature of an earlier run\n",
        String::from_utf8(sum.stdout).unwrap().trim_end()
    )
}

/// Everything a run may write of files: uploads, and a release or its links.
struct Writes {
    uploads: Bodies,
    releases: Bodies,
    links: Bodies,
}

fn writes(gitlab: &mut GitLab) -> Writes {
    let uploads = gitlab
        .capture_matching(
            "PUT",
            mockito::Matcher::Regex("^/api/v4/projects/7/packages/generic/".to_string()),
        )
        .1;
    let links = gitlab
        .capture("POST", "/api/v4/projects/7/releases/v1.0.0/assets/links")
        .1;
    Writes {
        uploads,
        releases: gitlab.releases().1,
        links,
    }
}

impl Writes {
    fn uploaded(&self) -> Vec<String> {
        self.uploads
            .raw()
            .into_iter()
            .map(|body| String::from_utf8(body).unwrap())
            .collect()
    }

    /// The names the release links once the run ended: `before`, and those
    /// it added.
    fn linked(&self, before: &[&str]) -> Vec<String> {
        let mut names: Vec<String> = before.iter().map(|name| name.to_string()).collect();
        for release in self.releases.json() {
            for link in release["assets"]["links"].as_array().unwrap() {
                names.push(link["name"].as_str().unwrap().to_string());
            }
        }
        for link in self.links.raw() {
            for (key, value) in form_urlencoded::parse(&link) {
                if key == "name" {
                    names.push(value.into_owned());
                }
            }
        }
        names.sort();
        names
    }
}

fn record(output: &[u8]) -> Value {
    serde_json::from_slice(output).unwrap()
}

fn nothing_written(mocks: Vec<mockito::Mock>) {
    for mock in mocks {
        mock.assert();
    }
}

/// `SHA256SUMS` is a file of every release that has files, over all of
/// them, uploaded after them and linked; nothing signs it unasked.
#[test]
fn checksums_are_written_and_linked() {
    for (repo, _) in [cli(), tool()] {
        let registry = Registry::new(&[]);
        let mut gitlab = GitLab::new();
        gitlab.no_tag("v1.0.0");
        gitlab.packages(&[]);
        let writes = writes(&mut gitlab);
        let assert = publish(&repo, &gitlab, &registry)
            .arg("--json")
            .assert()
            .success();
        let sums = sums(&[LINUX, MACOS]);
        assert_eq!(writes.uploaded(), [LINUX.1, MACOS.1, &sums]);
        assert_eq!(writes.linked(&[]), [SUMS, LINUX.0, MACOS.0]);
        let record = record(&assert.get_output().stdout);
        assert_eq!(record["assets"][2]["file"], SUMS);
        assert_eq!(record["assets"][2]["state"], "uploaded");
        assert_eq!(
            record["assets"][2]["sha256"],
            cutwater::assets::sha256(sums.as_bytes())
        );
        // The checkout, which a package may be packed from, is left alone.
        assert_eq!(repo.list("dist"), [LINUX.0, MACOS.0]);
    }
}

/// A unit without files has nothing to list or to sign.
#[test]
fn release_without_files_has_no_checksums() {
    let (repo, _) = cli();
    repo.write(
        ".cutwater/config.toml",
        "[npm]\ndiscover = true\ntag = \"v{version}\"\n",
    );
    let registry = Registry::new(&[]);
    let mut gitlab = GitLab::new();
    gitlab.no_tag("v1.0.0");
    let writes = writes(&mut gitlab);
    publish_signed(&repo, &gitlab, &registry)
        .env_remove("COSIGN_ID_TOKEN")
        .assert()
        .success();
    assert_eq!(writes.uploaded(), Vec::<String>::new());
    assert!(!registry.queries().contains("cosign"));
}

/// The signature is made and verified before the first publication, as the
/// pipeline of the project, and becomes the last file of the release.
#[test]
fn signature_is_made_before_the_first_publication() {
    let (repo, _) = cli();
    let registry = Registry::new(&[]);
    let mut gitlab = GitLab::new();
    gitlab.no_tag("v1.0.0");
    gitlab.packages(&[]);
    let writes = writes(&mut gitlab);
    publish_signed(&repo, &gitlab, &registry).assert().success();
    let queries = registry.queries();
    let order: Vec<&str> = queries
        .lines()
        .filter(|line| line.starts_with("cosign") || line.starts_with("npm publish"))
        .map(|line| line.split(" --").next().unwrap())
        .collect();
    assert_eq!(
        order,
        [
            "cosign sign-blob",
            "cosign verify-blob",
            "npm publish cli@1.0.0"
        ]
    );
    assert_eq!(
        registry.identities(),
        format!("{0} {0}/{IDENTITY}\n", gitlab.url())
    );
    let uploaded = writes.uploaded();
    assert_eq!(uploaded.len(), 4);
    assert_eq!(uploaded[2], sums(&[LINUX, MACOS]));
    assert!(uploaded[3].ends_with("signature 1\n"), "{}", uploaded[3]);
    assert_eq!(writes.linked(&[]), [SUMS, BUNDLE, LINUX.0, MACOS.0]);
}

/// A signature that cannot be made, for whatever reason, leaves nothing
/// out: no package, no file, no tag.
#[test]
fn failed_signature_publishes_nothing() {
    let (repo, _) = cli();
    let run = |prepare: &dyn Fn(&Registry, &mut assert_cmd::Command), message: &str| {
        let registry = Registry::new(&[]);
        let mut gitlab = GitLab::new();
        gitlab.no_tag("v1.0.0");
        gitlab.packages(&[]);
        let writes = gitlab.no_writes();
        let mut command = publish_signed(&repo, &gitlab, &registry);
        prepare(&registry, &mut command);
        command
            .assert()
            .code(2)
            .stderr(contains(message))
            .stdout(contains("Nothing was published, uploaded or tagged."));
        nothing_written(writes);
        assert_eq!(registry.versions("cli"), Vec::<String>::new());
        registry.queries()
    };
    run(
        &|registry, _| registry.fail_cosign("error signing: no certificate"),
        "cannot sign SHA256SUMS of the release `v1.0.0`: `cosign sign-blob` failed: error \
         signing: no certificate",
    );
    // An expired token is named, as cosign says only that it was refused.
    run(
        &|registry, command| {
            registry.fail_cosign("401");
            command.env(
                "COSIGN_ID_TOKEN",
                "eyJhbGciOiJSUzI1NiJ9.eyJleHAiOjF9.c2lnbmF0dXJl",
            );
        },
        "the job's ID token COSIGN_ID_TOKEN expired",
    );
    let queries = run(
        &|_, command| {
            command.env_remove("COSIGN_ID_TOKEN");
        },
        "signing SHA256SUMS needs the job's ID token COSIGN_ID_TOKEN",
    );
    // Without a token cosign would open a browser.
    assert!(!queries.contains("cosign"), "{queries}");
}

/// The ID token reaches cosign alone, under the name it reads, and cosign
/// receives no credential of a registry: neither npm's ID token for its
/// provenance, which has that very name, nor npm's or cargo's tokens.
#[test]
fn id_token_reaches_cosign_alone() {
    let (repo, _) = cli();
    let registry = Registry::new(&[]);
    let mut gitlab = GitLab::new();
    gitlab.no_tag("v1.0.0");
    gitlab.packages(&[]);
    writes(&mut gitlab);
    publish_signed(&repo, &gitlab, &registry)
        .env("SIGSTORE_ID_TOKEN", "for-npm")
        .env("NPM_ID_TOKEN", "for-npm")
        .env("CRATES_IO_ID_TOKEN", "for-cargo")
        .env("CARGO_REGISTRY_TOKEN", "for-cargo")
        .assert()
        .success();
    let sightings = registry.token_sightings();
    let of = |tool: &str| -> Vec<&str> {
        let mut lines: Vec<&str> = sightings
            .lines()
            .filter(|line| line.starts_with(tool))
            .collect();
        lines.sort();
        lines
    };
    assert_eq!(
        of("cosign"),
        ["cosign sign-blob SIGSTORE_ID_TOKEN for-cosign"]
    );
    assert_eq!(
        of("npm publish"),
        ["npm publish NPM_ID_TOKEN", "npm publish SIGSTORE_ID_TOKEN"]
    );
    assert!(!sightings.contains("COSIGN_ID_TOKEN"), "{sightings}");
}

/// An interrupted release is completed from each state it can be left in:
/// what the package registry holds stays, what it lacks is uploaded, every
/// file is linked, and a signature is made only where none is held, as one
/// made again would have other bytes than the one that is out.
#[test]
fn interrupted_release_of_a_package_is_completed_in_each_state() {
    completed_in_each_state(cli());
}

/// The same for a unit without a registry, whose release may exist and lack
/// files; the tag and the release alone prove that of a package.
#[test]
fn interrupted_release_of_a_tool_is_completed_in_each_state() {
    completed_in_each_state(tool());
}

fn completed_in_each_state((repo, release): (Repo, String)) {
    let checksums = sums(&[LINUX, MACOS]);
    let signature = bundle(&checksums);
    let all = [
        LINUX,
        MACOS,
        (SUMS, checksums.as_str()),
        (BUNDLE, signature.as_str()),
    ];
    // The tag as an interrupted run leaves it, and, with a release that was
    // made by other means or lost links, how many of the files it links.
    enum Tag {
        Missing,
        WithoutRelease,
        Linking(usize),
    }
    let registry_unit = repo.path().join("package.json").exists();
    for held in 0..=all.len() {
        for tag in [
            Tag::Missing,
            Tag::WithoutRelease,
            Tag::Linking(0),
            Tag::Linking(2),
        ] {
            if registry_unit && matches!(tag, Tag::Linking(_)) {
                continue;
            }
            let registry = Registry::new(&[]);
            let mut gitlab = GitLab::new();
            let mut before = Vec::new();
            match tag {
                Tag::Missing => {
                    gitlab.no_tag("v1.0.0");
                }
                Tag::WithoutRelease => gitlab.tag("v1.0.0", &release, false),
                Tag::Linking(count) => {
                    before = all[..count.min(held)].iter().map(|file| file.0).collect();
                    let links: Vec<(&str, String)> = before
                        .iter()
                        .map(|name| (*name, gitlab.file_url("cli", "1.0.0", name)))
                        .collect();
                    gitlab.release_with("v1.0.0", &release, &links);
                }
            }
            let package: Package = ("cli", "1.0.0", &all[..held]);
            gitlab.packages(&[package]);
            gitlab.get(
                &format!("/api/v4/projects/7/packages/generic/cli/1.0.0/{BUNDLE}"),
                &signature,
            );
            let writes = writes(&mut gitlab);
            publish_signed(&repo, &gitlab, &registry).assert().success();
            assert_eq!(
                writes.linked(&before),
                [SUMS, BUNDLE, LINUX.0, MACOS.0],
                "{held} held"
            );
            let uploaded = writes.uploaded();
            assert_eq!(uploaded.len(), all.len() - held, "{uploaded:?}");
            for (content, (name, expected)) in uploaded.iter().zip(&all[held..]) {
                if *name != BUNDLE {
                    assert_eq!(content, expected);
                }
            }
            let queries = registry.queries();
            assert_eq!(
                queries.matches("cosign sign-blob").count(),
                usize::from(held < all.len())
            );
            assert_eq!(queries.matches("cosign verify-blob").count(), 1);
        }
    }
}

/// Once a release has all its files, its job signs nothing when it runs
/// again, with the files, with files built to other bytes or added, and
/// without any; a later pipeline has nothing to say either.
#[test]
fn complete_release_is_left_alone() {
    let (repo, release) = tool();
    let checksums = sums(&[LINUX, MACOS]);
    let signature = bundle(&checksums);
    let all = [
        LINUX,
        MACOS,
        (SUMS, checksums.as_str()),
        (BUNDLE, signature.as_str()),
    ];
    let run = || {
        let registry = Registry::new(&[]);
        let mut gitlab = GitLab::new();
        let links: Vec<(&str, String)> = all
            .iter()
            .map(|(name, _)| (*name, gitlab.file_url("cli", "1.0.0", name)))
            .collect();
        gitlab.release_with("v1.0.0", &release, &links);
        gitlab.packages(&[("cli", "1.0.0", &all)]);
        let writes = gitlab.no_writes();
        let assert = publish_signed(&repo, &gitlab, &registry).assert().success();
        nothing_written(writes);
        assert!(!registry.queries().contains("cosign"));
        String::from_utf8(assert.get_output().stderr.clone()).unwrap()
    };
    assert_eq!(run(), "");
    repo.write("dist/cli-linux.tar.gz", "another build");
    repo.write("dist/cli-windows.tar.gz", "windows");
    let warning = run();
    assert!(
        warning.contains(
            "differ from the published ones (dist/cli-linux.tar.gz, dist/cli-windows.tar.gz)"
        ),
        "{warning}"
    );
    std::fs::remove_dir_all(repo.path().join("dist")).unwrap();
    assert_eq!(run(), "");
    repo.write("README.md", "later\n");
    repo.commit("A later merge request");
    assert_eq!(run(), "");
}

/// The files, their checksums and the signature belong together: a run
/// whose files are not those of the checksums or of the signature that an
/// interrupted run uploaded writes nothing.
#[test]
fn checksums_and_signature_of_other_files_are_refused() {
    let (repo, _) = cli();
    let other = sums(&[(LINUX.0, "another build"), MACOS]);
    let checksums = sums(&[LINUX, MACOS]);
    let foreign = bundle(&other);
    let run = |held: &[(&str, &str)], signed: bool, code: i32, message: &str| {
        let registry = Registry::new(&[]);
        let mut gitlab = GitLab::new();
        gitlab.no_tag("v1.0.0");
        gitlab.packages(&[("cli", "1.0.0", held)]);
        gitlab.get(
            &format!("/api/v4/projects/7/packages/generic/cli/1.0.0/{BUNDLE}"),
            &foreign,
        );
        let writes = gitlab.no_writes();
        let mut command = if signed {
            publish_signed(&repo, &gitlab, &registry)
        } else {
            publish(&repo, &gitlab, &registry)
        };
        command
            .assert()
            .code(code)
            .stderr(contains(message))
            .stdout(contains("Nothing was published, uploaded or tagged."));
        nothing_written(writes);
        assert_eq!(registry.versions("cli"), Vec::<String>::new());
    };
    run(
        &[(SUMS, &other)],
        false,
        1,
        "the generic package `cli` 1.0.0 holds `SHA256SUMS` with the checksum",
    );
    run(
        &[LINUX, MACOS, (SUMS, &checksums), (BUNDLE, &foreign)],
        true,
        2,
        "cosign did not confirm `SHA256SUMS.sigstore.json`, which an earlier run left for the \
         release `v1.0.0`",
    );
    // Without cosign nothing tells whose signature it is.
    run(
        &[LINUX, MACOS, (SUMS, &checksums), (BUNDLE, &foreign)],
        false,
        1,
        "holds `SHA256SUMS.sigstore.json`, which an earlier run made and this one cannot verify",
    );
}

/// A file that an earlier run uploaded and this one did not build is a file
/// of the release, so the checksums name it. A new signature would vouch
/// for a file this pipeline did not make, so it is refused; the one the
/// earlier run made over the same files stands. A unit's registry changes
/// none of this.
#[test]
fn file_of_an_earlier_run_is_listed_and_not_signed_for() {
    for (repo, _) in [cli(), tool()] {
        file_of_an_earlier_run(&repo);
    }
}

fn file_of_an_earlier_run(repo: &Repo) {
    repo.remove("dist/cli-macos.tar.gz");
    let checksums = sums(&[LINUX, MACOS]);
    let signature = bundle(&checksums);
    let gitlab = |held: &[(&str, &str)]| {
        let mut gitlab = GitLab::new();
        gitlab.no_tag("v1.0.0");
        gitlab.packages(&[("cli", "1.0.0", held)]);
        gitlab.get(
            &format!("/api/v4/projects/7/packages/generic/cli/1.0.0/{BUNDLE}"),
            &signature,
        );
        gitlab
    };
    let registry = Registry::new(&[]);
    let mut unsigned = gitlab(&[MACOS]);
    let written = writes(&mut unsigned);
    publish(repo, &unsigned, &registry)
        .assert()
        .success()
        .stderr(contains("one did not build: SHA256SUMS names it"));
    assert_eq!(written.uploaded(), [LINUX.1, &checksums]);
    assert_eq!(written.linked(&[]), [SUMS, LINUX.0, MACOS.0]);

    let registry = Registry::new(&[]);
    let mut refused = gitlab(&[MACOS]);
    let none = refused.no_writes();
    publish_signed(repo, &refused, &registry)
        .assert()
        .code(1)
        .stderr(contains(
            "the release `v1.0.0` is to be signed, but this run did not build `cli-macos.tar.gz`",
        ));
    nothing_written(none);
    assert!(!registry.queries().contains("cosign"));
    assert_eq!(registry.versions("cli"), Vec::<String>::new());

    let mut twice = gitlab(&[MACOS, (MACOS.0, "another build")]);
    let none = twice.no_writes();
    publish(repo, &twice, &registry)
        .assert()
        .code(1)
        .stderr(contains(
            "holds two files `cli-macos.tar.gz` with different checksums",
        ));
    nothing_written(none);

    let mut signed = gitlab(&[LINUX, MACOS, (SUMS, &checksums), (BUNDLE, &signature)]);
    let written = writes(&mut signed);
    publish_signed(repo, &signed, &registry).assert().success();
    assert_eq!(written.uploaded(), Vec::<String>::new());
    assert_eq!(written.linked(&[]), [SUMS, BUNDLE, LINUX.0, MACOS.0]);
}

/// A file that reached the package of a finished release later is none of
/// the release's, as the published checksums do not name it: the way out
/// is to delete it, never to link it beside a list that lacks it. Without
/// it the release is complete.
#[test]
fn file_added_to_a_finished_release_is_not_to_be_linked() {
    let (repo, release) = tool();
    let checksums = sums(&[LINUX, MACOS]);
    let signature = bundle(&checksums);
    let all = [
        LINUX,
        MACOS,
        (SUMS, checksums.as_str()),
        (BUNDLE, signature.as_str()),
    ];
    let run = |held: &[(&str, &str)]| {
        let registry = Registry::new(&[]);
        let mut gitlab = GitLab::new();
        let links: Vec<(&str, String)> = all
            .iter()
            .map(|(name, _)| (*name, gitlab.file_url("cli", "1.0.0", name)))
            .collect();
        gitlab.release_with("v1.0.0", &release, &links);
        gitlab.packages(&[("cli", "1.0.0", held)]);
        let writes = gitlab.no_writes();
        let assert = publish_signed(&repo, &gitlab, &registry).assert();
        nothing_written(writes);
        assert
    };
    let mut held = all.to_vec();
    held.push(("cli-windows.tar.gz", "from elsewhere"));
    run(&held)
        .code(1)
        .stderr(contains(
            "leave its files as they are: those that `SHA256SUMS` in the generic package `cli` \
             1.0.0 names. To complete it (it does not link `cli-windows.tar.gz`, which the \
             generic package `cli` 1.0.0 holds), delete any other file that an asset pattern \
             names from the package that holds it, as it is none of the release's",
        ))
        .stderr(contains(
            "link on GitLab, each under its name, the files that `SHA256SUMS` names, \
             `SHA256SUMS` itself and its signature",
        ));
    run(&all).success();
}

/// cosign fails alike for a signature of something else and for a trust
/// root it cannot reach, so its failure is no verdict on the signature: the
/// job is to run again before anything is deleted, and then the signature
/// alone.
#[test]
fn signature_that_cosign_does_not_confirm_is_not_condemned() {
    let checksums = sums(&[LINUX, MACOS]);
    let signature = bundle(&checksums);
    let held = [
        LINUX,
        MACOS,
        (SUMS, checksums.as_str()),
        (BUNDLE, signature.as_str()),
    ];
    let (repo, release) = tool();
    for released in [false, true] {
        let registry = Registry::new(&[]);
        registry.fail_cosign("getting trusted root from TUF: connection refused");
        let mut gitlab = GitLab::new();
        if released {
            let link = (LINUX.0, gitlab.file_url("cli", "1.0.0", LINUX.0));
            gitlab.release_with("v1.0.0", &release, &[link]);
        } else {
            gitlab.no_tag("v1.0.0");
        }
        gitlab.packages(&[("cli", "1.0.0", &held)]);
        gitlab.get(
            &format!("/api/v4/projects/7/packages/generic/cli/1.0.0/{BUNDLE}"),
            &signature,
        );
        let writes = gitlab.no_writes();
        publish_signed(&repo, &gitlab, &registry)
            .assert()
            .code(2)
            .stderr(contains(
                "getting trusted root from TUF: connection refused",
            ))
            .stderr(contains(
                "Run the job again first, and delete nothing: cosign fails so also when it \
                 cannot reach Sigstore or runs out of time. If it fails again, its message is about the signature, and no release on GitLab links the signature yet, delete `SHA256SUMS.sigstore.json` alone from the generic package `cli` 1.0.0",
            ))
            .stderr(contains("does not belong").not());
        nothing_written(writes);
    }
}

/// A rehearsal signs nothing and needs no ID token, which a person's
/// machine never has; it says what the release would get.
#[test]
fn dry_run_needs_no_token_and_signs_nothing() {
    let (repo, _) = cli();
    let registry = Registry::new(&[]);
    let mut gitlab = GitLab::new();
    gitlab.no_tag("v1.0.0");
    gitlab.packages(&[]);
    let writes = gitlab.no_writes();
    let assert = publish_signed(&repo, &gitlab, &registry)
        .args(["--dry-run", "--json"])
        .env_remove("GITLAB_CI")
        .env_remove("CI_PROJECT_PATH")
        .env_remove("CI_CONFIG_PATH")
        .env_remove("COSIGN_ID_TOKEN")
        .assert()
        .success()
        .stderr(contains(
            "Would sign SHA256SUMS of `v1.0.0` with the job's ID token.",
        ));
    nothing_written(writes);
    assert!(!registry.queries().contains("cosign"));
    let record = record(&assert.get_output().stdout);
    assert_eq!(record["assets"][2]["file"], SUMS);
    assert_eq!(record["assets"][3]["file"], BUNDLE);
    assert_eq!(record["assets"][3]["state"], "would-upload");
    assert!(record["assets"][3]["sha256"].is_null());

    // Without `--json`, the text names every file it would upload.
    let assert = publish_signed(&repo, &gitlab, &registry)
        .arg("--dry-run")
        .assert()
        .success();
    let said = String::from_utf8(assert.get_output().stdout.clone()).unwrap();
    let uploads: Vec<&str> = said
        .lines()
        .filter(|line| line.starts_with("Would upload "))
        .collect();
    assert_eq!(
        uploads,
        [LINUX.0, MACOS.0]
            .map(|name| format!("dist/{name}"))
            .into_iter()
            .chain([SUMS, BUNDLE].map(String::from))
            .map(|what| format!("Would upload {what} to the generic package `cli` 1.0.0."))
            .collect::<Vec<_>>()
    );
    assert!(!said.contains("Uploaded "));

    publish(&repo, &gitlab, &registry)
        .args(["--dry-run", "--sign-with", "no-such-cosign"])
        .assert()
        .code(2)
        .stderr(contains(
            "signing SHA256SUMS needs cosign, and `no-such-cosign` is no program",
        ));
}

/// A fixed group has one release, so one `SHA256SUMS` over the files of
/// every member and one signature. They lie in the generic package of the
/// first member with files, in the order the group lists them.
#[test]
fn fixed_group_has_one_list_of_its_files() {
    let unit = |name: &str, assets: &str| {
        format!(
            "[[unit]]\nname = \"{name}\"\npath = \"cmd/{name}\"\nadapter = \"none\"\n{assets}\n"
        )
    };
    let repo = Repo::with(
        &format!(
            "{}{}{}[[group]]\nname = \"tools\"\nunits = [\"shared\", \"kvm\", \"keenetic\"]\n\
             tag = \"v{{version}}\"\n",
            unit("shared", ""),
            unit("kvm", "assets = [\"dist/kvm-*\"]"),
            unit("keenetic", "assets = [\"dist/keenetic-*\"]")
        ),
        &[
            (
                "cmd/shared/CHANGELOG.md",
                "# shared\n\n## 1.0.0\n\n- First.\n",
            ),
            ("cmd/kvm/CHANGELOG.md", "# kvm\n\n## 1.0.0\n\n- First.\n"),
            (
                "cmd/keenetic/CHANGELOG.md",
                "# keenetic\n\n## 1.0.0\n\n- First.\n",
            ),
            (
                ".cutwater/versions.toml",
                &released_as(
                    "v{version}",
                    &[("keenetic", "1.0.0"), ("kvm", "1.0.0"), ("shared", "1.0.0")],
                ),
            ),
        ],
    );
    let release = repo.git(&["rev-parse", "HEAD"]);
    repo.write("dist/kvm-linux", "kvm");
    repo.write("dist/keenetic-linux", "keenetic");
    let registry = Registry::new(&[]);
    let mut gitlab = GitLab::new();
    gitlab.no_tag("v1.0.0");
    gitlab.packages(&[]);
    let written = writes(&mut gitlab);
    publish_signed(&repo, &gitlab, &registry).assert().success();
    let checksums = sums(&[("keenetic-linux", "keenetic"), ("kvm-linux", "kvm")]);
    let uploaded = written.uploaded();
    assert_eq!(uploaded.len(), 4);
    // The files of every member go up before the list that names them.
    assert_eq!(uploaded[2], checksums);
    let released = written.releases.json();
    let urls: Vec<&str> = released[0]["assets"]["links"]
        .as_array()
        .unwrap()
        .iter()
        .map(|link| link["url"].as_str().unwrap())
        .map(|url| url.split_once("/packages/generic/").unwrap().1)
        .collect();
    assert_eq!(
        urls[2..],
        [format!("kvm/1.0.0/{SUMS}"), format!("kvm/1.0.0/{BUNDLE}")]
    );
    assert_eq!(registry.queries().matches("cosign sign-blob").count(), 1);

    // A later pipeline misses the link to a list that the package holds.
    repo.write("README.md", "later\n");
    repo.commit("A later merge request");
    let mut gitlab = GitLab::new();
    let links = [
        ("kvm-linux", gitlab.file_url("kvm", "1.0.0", "kvm-linux")),
        (
            "keenetic-linux",
            gitlab.file_url("keenetic", "1.0.0", "keenetic-linux"),
        ),
    ];
    gitlab.release_with("v1.0.0", &release, &links);
    gitlab.packages(&[
        ("kvm", "1.0.0", &[("kvm-linux", "kvm"), (SUMS, &checksums)]),
        ("keenetic", "1.0.0", &[("keenetic-linux", "keenetic")]),
    ]);
    gitlab.pipeline(&release, "failed");
    publish(&repo, &gitlab, &registry)
        .assert()
        .code(1)
        .stderr(contains(
            "it does not link `SHA256SUMS`, which the generic package `kvm` 1.0.0 holds",
        ))
        .stderr(contains("`keenetic`").not());
}

/// A project that still makes the file itself is told which line goes. A
/// pattern that merely matches such a file is refused once the file is
/// there, not before.
#[test]
fn checksums_among_the_assets_are_refused() {
    let (repo, _) = cli();
    let config = |assets: &str| {
        format!(
            "[npm]\ndiscover = true\ntag = \"v{{version}}\"\n\n[[unit]]\nname = \"cli\"\n\
             assets = [\n  \"dist/*.tar.gz\",\n  \"{assets}\",\n]\n"
        )
    };
    for listed in [
        "dist/SHA256SUMS",
        "dist/{version}/SHA256SUMS",
        "dist/SHA256SUMS*",
        "dist/{notes,SHA256SUMS}",
        "dist/SHA256SUMS.sigstore.json",
    ] {
        repo.write(".cutwater/config.toml", &config(listed));
        repo.cutwater()
            .arg("status")
            .assert()
            .code(2)
            .stderr(contains(format!(
                ".cutwater/config.toml, line 9: the `assets` of unit `cli` list `{listed}`, but \
                 `publish` writes SHA256SUMS over the release's files itself"
            )))
            .stderr(contains(format!("remove `{listed}` from this line")));
    }
    repo.write(".cutwater/config.toml", &config("dist/S*"));
    repo.write("dist/SHA256SUMS", "sums of the project's own");
    let registry = Registry::new(&[]);
    let mut gitlab = GitLab::new();
    gitlab.no_tag("v1.0.0");
    gitlab.packages(&[]);
    let writes = gitlab.no_writes();
    publish(&repo, &gitlab, &registry)
        .assert()
        .code(1)
        .stderr(contains(
            "the asset pattern `dist/S*` of unit `cli` matches dist/SHA256SUMS, but `publish` \
             writes SHA256SUMS over the release's files",
        ));
    nothing_written(writes);
}
