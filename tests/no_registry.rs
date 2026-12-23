//! Units that no registry takes: a unit without an adapter, whose version
//! the manifest alone holds, and a crate with `publish = false`. Their
//! release is their tag, their GitLab release and their release assets, and
//! the project's tags tell what was released before.

mod common;

use common::publish::{GitLab, Package, TOKEN};
use common::{Registry, Repo, released, released_as};
use predicates::prelude::*;
use predicates::str::contains;
use serde_json::{Value, json};

const MANIFEST: &str = ".cutwater/versions.toml";
const CONFIG: &str = ".cutwater/config.toml";

const KVM: &str = "[[unit]]\nname = \"kvm\"\npath = \"cmd/kvm\"\nadapter = \"none\"\n\
                   assets = [\"dist/kvm-*\"]\n";
const KEENETIC: &str = "[[unit]]\nname = \"keenetic\"\npath = \"cmd/keenetic\"\n\
                        adapter = \"none\"\nassets = [\"dist/keenetic-*\"]\n";

fn changeset(unit: &str, bump: &str, entry: &str) -> String {
    format!("---\n\"{unit}\": {bump}\n---\n\n{entry}\n")
}

/// The entries of the manifest, one per line.
fn entries(repo: &Repo) -> Vec<String> {
    repo.read(MANIFEST)
        .lines()
        .filter(|line| line.contains(" = "))
        .map(str::to_string)
        .collect()
}

fn init(repo: &Repo, args: &[&str]) -> assert_cmd::assert::Assert {
    repo.cutwater().arg("init").args(args).assert()
}

/// A repository whose only unit, `kvm`, was released by hand as `v0.1.0`
/// and `v0.2.0` and is listed, not added yet. It has the directory of a
/// second tool.
fn kvm_listed() -> Repo {
    let repo = Repo::with(
        KVM,
        &[
            ("cmd/kvm/main.go", "package main\n"),
            ("cmd/keenetic/main.go", "package main\n"),
        ],
    );
    repo.git(&["tag", "v0.1.0"]);
    repo.git(&["tag", "v0.2.0"]);
    repo
}

/// [`kvm_listed`] with `kvm` added on `main`.
fn kvm_alone() -> Repo {
    let repo = kvm_listed();
    init(&repo, &["--unit", "kvm"]).success();
    repo.commit("Add kvm");
    repo
}

/// Commits the working tree on a new branch and checks it against `main`,
/// as its merge request's pipeline does.
fn check(repo: &Repo, branch: &str) -> assert_cmd::assert::Assert {
    repo.git(&["checkout", "--quiet", "-b", branch]);
    repo.commit(branch);
    repo.cutwater().args(["check", "--base", "main"]).assert()
}

/// Two command-line tools of one repository, released independently: `kvm`,
/// last released by hand as `kvm-v0.2.0`, and `keenetic`, never released,
/// both added.
fn tools() -> Repo {
    let repo = Repo::with(
        &format!("{KVM}\n{KEENETIC}"),
        &[
            ("cmd/kvm/main.go", "package main\n"),
            ("cmd/keenetic/main.go", "package main\n"),
        ],
    );
    repo.git(&["tag", "kvm-v0.2.0"]);
    init(
        &repo,
        &["--unit", "kvm", "--unit", "keenetic", "--new", "keenetic"],
    )
    .success();
    repo.commit("Add the tools");
    repo
}

/// [`tools`] after `version` applied a changeset for each tool, committed
/// as the release commit, with the files of the release built.
fn released_tools() -> (Repo, String) {
    let repo = tools();
    repo.write(
        ".changeset/a.md",
        &changeset("kvm", "minor", "Add snapshots."),
    );
    repo.write(
        ".changeset/b.md",
        &changeset("keenetic", "minor", "The first release."),
    );
    repo.cutwater().arg("version").assert().success();
    let release = repo.commit("Release");
    repo.write("dist/kvm-linux-amd64", "kvm for linux");
    repo.write("dist/kvm-darwin-arm64", "kvm for macOS");
    repo.write("dist/keenetic-linux-amd64", "keenetic for linux");
    (repo, release)
}

/// The files of the release of [`released_tools`], as the generic package
/// registry holds them once it is published.
const KVM_FILES: [(&str, &str); 2] = [
    ("kvm-darwin-arm64", "kvm for macOS"),
    ("kvm-linux-amd64", "kvm for linux"),
];
const KEENETIC_FILES: [(&str, &str); 1] = [("keenetic-linux-amd64", "keenetic for linux")];

/// `files`, in the order of their names, with the `SHA256SUMS` that
/// `publish` writes over them.
fn listed(files: &[(&'static str, &'static str)]) -> Vec<(&'static str, &'static str)> {
    let sums: String = files
        .iter()
        .map(|(name, content)| {
            format!("{}  {name}\n", cutwater::assets::sha256(content.as_bytes()))
        })
        .collect();
    let mut files = files.to_vec();
    files.push(("SHA256SUMS", sums.leak()));
    files
}

/// The links of a release to `files` of the generic package `package`.
fn links(
    gitlab: &GitLab,
    package: &str,
    version: &str,
    files: &[(&'static str, &str)],
) -> Vec<(&'static str, String)> {
    files
        .iter()
        .map(|(name, _)| (*name, gitlab.file_url(package, version, name)))
        .collect()
}

fn publish(repo: &Repo, gitlab: &GitLab, registry: &Registry) -> assert_cmd::Command {
    let mut command = repo.cutwater();
    command
        .arg("publish")
        .env("PATH", registry.path())
        .envs(repo.push_pipeline())
        .env("CI_SERVER_URL", gitlab.url())
        .env("CI_PROJECT_ID", "7")
        .env("CUTWATER_GITLAB_TOKEN", TOKEN);
    command
}

fn record(output: &[u8]) -> Value {
    serde_json::from_slice(output).unwrap()
}

/// The pairs of `key` and `state` of the record's `list`, in order.
fn states(record: &Value, list: &str, key: &str) -> Vec<(String, String)> {
    let mut states: Vec<(String, String)> = record[list]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| {
            (
                entry[key].as_str().unwrap().to_string(),
                entry["state"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    states.sort();
    states
}

fn pair(a: &str, b: &str) -> (String, String) {
    (a.to_string(), b.to_string())
}

/// `init --unit` records the highest version the project's tags name, as
/// released already, and states the unit's tag template. A second unit is
/// added to the manifest that exists, in a merge request that `check`
/// passes, and does not rename the tags of the first.
#[test]
fn units_are_added_from_the_tags_one_after_another() {
    let repo = kvm_listed();
    repo.git(&["checkout", "--quiet", "-b", "first"]);
    init(&repo, &["--unit", "kvm"]).success().stdout(contains(
        "`kvm` 0.2.0, the highest version the tags `v{version}` name, as released already",
    ));
    assert_eq!(
        entries(&repo),
        ["kvm = { version = \"0.2.0\", seeded = true }"]
    );
    assert_eq!(repo.read(CONFIG), format!("{KVM}tag = \"v{{version}}\"\n"));
    repo.commit("Add kvm");
    repo.cutwater()
        .args(["check", "--base", "main"])
        .assert()
        .success();
    repo.git(&["checkout", "--quiet", "main"]);
    repo.git(&["merge", "--quiet", "--ff-only", "first"]);

    repo.write(CONFIG, &format!("{}\n{KEENETIC}", repo.read(CONFIG)));
    // A template that fits no tag looks like a unit never released, so
    // that is said, not assumed.
    init(&repo, &["--unit", "keenetic"])
        .failure()
        .stderr(contains(
            "unit `keenetic`: no tag of the project has the form `keenetic-v{version}`. Pass \
             `--new keenetic` if it was never released",
        ));
    assert_eq!(entries(&repo).len(), 1);
    init(&repo, &["--unit", "keenetic", "--new", "keenetic"])
        .success()
        .stdout(contains("`keenetic` 0.0.0, as never released"));
    assert_eq!(
        entries(&repo),
        [
            "keenetic = { version = \"0.0.0\", seeded = true }",
            "kvm = { version = \"0.2.0\", seeded = true }"
        ]
    );
    assert_eq!(
        repo.read(CONFIG),
        format!("{KVM}tag = \"v{{version}}\"\n\n{KEENETIC}tag = \"{{unit}}-v{{version}}\"\n")
    );
    check(&repo, "second").success();
    repo.git(&["checkout", "--quiet", "main"]);
    repo.git(&["merge", "--quiet", "--ff-only", "second"]);

    // The first unit's next release keeps the form of its tags.
    repo.write(".changeset/a.md", &changeset("kvm", "minor", "Add."));
    repo.write(".changeset/b.md", &changeset("keenetic", "minor", "First."));
    repo.cutwater().arg("version").assert().success();
    repo.commit("Release");
    repo.cutwater()
        .args(["released", "--json"])
        .assert()
        .success()
        .stdout(contains("\"tag\": \"v0.3.0\""))
        .stdout(contains("\"tag\": \"keenetic-v0.1.0\""));
}

/// What the command is told must agree with what it finds, and it adds only
/// units that no registry takes and that are not added yet.
#[test]
fn adding_refuses_what_contradicts_the_tags() {
    let repo = kvm_listed();
    init(&repo, &["--unit", "kvm", "--new", "kvm"])
        .failure()
        .stderr(contains(
            "unit `kvm`: `--new` says it was never released, but the project's tags \
             `v{version}` name 0.2.0",
        ));
    assert!(!repo.path().join(MANIFEST).exists());
    assert_eq!(repo.read(CONFIG), KVM);
    init(&repo, &["--unit", "kvm", "--new", "keenetic"])
        .failure()
        .stderr(contains(
            "`--new` names `keenetic`, which `--unit` does not",
        ));
    init(&repo, &[]).failure().stderr(contains(
        "`cutwater init --unit <name>` adds a unit that no registry takes",
    ));
    init(&repo, &["--unit", "kvm"]).success();
    init(&repo, &["--unit", "kvm"])
        .failure()
        .stderr(contains("unit `kvm` is added already"));
    init(&repo, &["--unit", "keenetic"])
        .failure()
        .stderr(contains(
            "`--unit` names `keenetic`, which is not a unit of this repository; list it in \
             .cutwater/config.toml first",
        ));

    // A unit with a registry has the registry to tell its releases.
    let repo = Repo::with(
        "[npm]\ndiscover = true\ntag = \"{unit}-v{version}\"\n",
        &[("package.json", r#"{"name": "web", "version": "1.0.0"}"#)],
    );
    init(&repo, &["--unit", "web"])
        .failure()
        .stderr(contains("`--unit` names `web`, which has a registry"));
}

/// The tags asked are those of `origin`, so that a clone without tags, as
/// a pipeline's may be, records the same.
#[test]
fn tags_of_origin_tell_the_releases() {
    let origin = kvm_listed();
    let clone = Repo::clone_of(&origin, &["--no-tags"]);
    assert_eq!(clone.git(&["tag", "--list"]), "");
    init(&clone, &["--unit", "kvm"]).success();
    assert_eq!(
        entries(&clone),
        ["kvm = { version = \"0.2.0\", seeded = true }"]
    );
}

/// A prerelease tag is no release: the command records the highest final
/// version, says which prereleases it left out, and `check` holds the
/// same, so that an abandoned prerelease does not move the next release.
#[test]
fn pre_release_tags_are_not_recorded() {
    let repo = kvm_listed();
    repo.git(&["tag", "v0.3.0-rc.1"]);
    repo.git(&["tag", "v1.0.0-beta.1"]);
    init(&repo, &["--unit", "kvm"]).success().stdout(contains(
        "`kvm` 0.2.0, the highest final version the tags `v{version}` name, as released \
         already; the tags also name the prereleases 0.3.0-rc.1, 1.0.0-beta.1, which are not \
         recorded: no release followed them, and the next one is counted from the recorded \
         version",
    ));
    assert_eq!(
        entries(&repo),
        ["kvm = { version = \"0.2.0\", seeded = true }"]
    );
    check(&repo, "added").success();
    // The next release follows the last one, not the prerelease.
    repo.write(".changeset/a.md", &changeset("kvm", "patch", "Fix."));
    repo.cutwater()
        .args(["version", "--dry-run"])
        .assert()
        .success()
        .stdout(contains("kvm 0.2.0 (seeded) -> 0.2.1"));

    // The entry of a prerelease, written by hand, is not what the command
    // writes.
    let repo = kvm_listed();
    repo.git(&["tag", "v0.3.0-rc.1"]);
    repo.write(CONFIG, &format!("{KVM}tag = \"v{{version}}\"\n"));
    repo.write(
        MANIFEST,
        "[units]\nkvm = { version = \"0.3.0-rc.1\", seeded = true }\n",
    );
    check(&repo, "by-hand").code(1).stderr(contains(
        "kvm: it records 0.3.0-rc.1 as released before, but the project's tags `v{version}` \
         name 0.2.0 as its last release; a prerelease is not recorded, as no release followed \
         it",
    ));

    // Tags that name prereleases alone name no release: that is said, not
    // assumed.
    let repo = Repo::with(KVM, &[("cmd/kvm/main.go", "package main\n")]);
    repo.git(&["tag", "v0.1.0-rc.1"]);
    init(&repo, &["--unit", "kvm"]).failure().stderr(contains(
        "unit `kvm`: the project's tags `v{version}` name no release, only the prerelease \
         0.1.0-rc.1. Pass `--new kvm` if no release of it was made",
    ));
    init(&repo, &["--unit", "kvm", "--new", "kvm"])
        .success()
        .stdout(contains(
            "`kvm` 0.0.0, as never released: no tag of the form `v{version}` names a release",
        ))
        .stdout(contains(
            "the tags also name the prerelease 0.1.0-rc.1, which is not recorded",
        ));
    check(&repo, "added").success();
}

/// An entry written by hand passes `check` only where it is what the
/// command writes: an entry that is not marked as released before, one
/// below the last tag and one that starts from nothing beside tags are
/// refused in the merge request that brings them.
#[test]
fn hand_written_first_entry_is_refused() {
    for (entry, refusal) in [
        (
            "kvm = { version = \"0.2.0\", tag = \"v0.2.0\" }",
            "kvm: it records 0.2.0 as a release to publish, but the project's tags `v{version}` \
             name 0.2.0 as its last release",
        ),
        (
            "kvm = { version = \"0.1.0\", seeded = true }",
            "kvm: it records 0.1.0 as released before, but the project's tags `v{version}` name \
             0.2.0 as its last release",
        ),
        (
            "kvm = { version = \"0.0.0\", seeded = true }",
            "kvm: it records 0.0.0 as released before, but the project's tags `v{version}` name \
             0.2.0 as its last release",
        ),
    ] {
        let repo = kvm_listed();
        repo.write(CONFIG, &format!("{KVM}tag = \"v{{version}}\"\n"));
        repo.write(MANIFEST, &format!("[units]\n{entry}\n"));
        check(&repo, "by-hand")
            .code(1)
            .stderr(contains(refusal))
            .stderr(contains("run `cutwater init --unit <unit>`"));
    }
}

/// In a repository whose manifest exists, a second unit's entry is accepted
/// from the command alone; a unit that is only listed, or whose changeset
/// comes without the entry, fails `check` with the command to run; and an
/// existing entry still changes in the release merge request alone.
#[test]
fn second_unit_is_added_by_the_command_alone() {
    let repo = kvm_alone();
    let listed = format!(
        "{}\n{KEENETIC}tag = \"{{unit}}-v{{version}}\"\n",
        repo.read(CONFIG)
    );

    // Listed, with a changeset, and not added.
    repo.write(CONFIG, &listed);
    repo.write(".changeset/a.md", &changeset("keenetic", "minor", "First."));
    check(&repo, "listed")
        .code(1)
        .stderr(contains(
            "keenetic: .cutwater/versions.toml has no entry for it, and its files hold no version",
        ))
        .stderr(contains("Run `cutwater init --unit keenetic`"));
    repo.cutwater()
        .arg("version")
        .assert()
        .failure()
        .stderr(contains("Run `cutwater init --unit keenetic`"));

    // An entry by hand that the tags do not bear out.
    repo.git(&["checkout", "--quiet", "main"]);
    repo.write(CONFIG, &listed);
    repo.write(
        MANIFEST,
        &format!(
            "{}keenetic = {{ version = \"0.1.0\", tag = \"keenetic-v0.1.0\" }}\n",
            repo.read(MANIFEST)
        ),
    );
    check(&repo, "by-hand").code(1).stderr(contains(
        "keenetic: it records 0.1.0 as a release to publish, but no tag of the form \
         `keenetic-v{version}` names a release, so nothing was released: a unit that was never \
         released starts from 0.0.0",
    ));

    // The entry of a unit that has one.
    repo.git(&["checkout", "--quiet", "main"]);
    repo.write(MANIFEST, &released(&[("kvm", "0.9.0")]));
    check(&repo, "edited").code(1).stderr(contains(
        "this merge request changes .cutwater/versions.toml, but only `cutwater version` writes it",
    ));
}

/// The release merge request's check refuses a release whose tag the
/// project has already, before it can merge.
#[test]
fn goal_refuses_a_release_whose_tag_exists() {
    let repo = kvm_alone();
    repo.write(".changeset/a.md", &changeset("kvm", "minor", "Add."));
    repo.commit("Describe it");
    repo.git(&["checkout", "--quiet", "-b", "cutwater/release"]);
    repo.cutwater().arg("version").assert().success();
    repo.commit("Release");
    repo.cutwater()
        .args(["goal", "--base", "main"])
        .assert()
        .success()
        .stdout(contains(
            "This merge request releases:\n  kvm 0.2.0 -> 0.3.0\n",
        ))
        .stdout(contains("none").not());

    let tagged = repo.git(&["rev-parse", "main"]);
    repo.git(&["tag", "v0.3.0", "main"]);
    repo.cutwater()
        .args(["goal", "--base", "main"])
        .assert()
        .code(1)
        .stderr(contains(format!(
            "the release of `kvm` would be tagged `v0.3.0`, but the project has that tag \
             already, on the commit {tagged}"
        )));
}

/// A release must be above every release the project's tags name: a
/// manifest that is behind the tags, as in a mirror that lacks the newest
/// tag, would release a version that comes after a later one. A prerelease
/// above it holds no release back.
#[test]
fn goal_refuses_a_release_below_a_tag() {
    let repo = kvm_alone();
    repo.write(".changeset/a.md", &changeset("kvm", "patch", "Fix."));
    repo.commit("Describe it");
    repo.git(&["checkout", "--quiet", "-b", "cutwater/release"]);
    repo.cutwater().arg("version").assert().success();
    repo.commit("Release");
    let goal = || repo.cutwater().args(["goal", "--base", "main"]).assert();
    repo.git(&["tag", "v1.0.0-beta.1", "main"]);
    goal().success().stdout(contains("kvm 0.2.0 -> 0.2.1"));

    repo.git(&["tag", "v0.5.0", "main"]);
    goal().code(1).stderr(contains(
        "the release of `kvm` would be tagged `v0.2.1`, but the project's tags `v{version}` \
         name 0.5.0 already, a later version: the release would come after it and be taken for \
         the latest, and .cutwater/versions.toml is behind the tags. Delete the tags above the \
         released version on GitLab if they are wrong, or add a changeset that leads to a version \
         above 0.5.0",
    ));
}

/// The version of a unit without an adapter is the manifest's alone:
/// `version` bumps it there and writes the unit's changelog, as any unit's.
#[test]
fn version_lives_in_the_manifest_alone() {
    let (repo, _) = released_tools();
    assert_eq!(
        entries(&repo),
        [
            "keenetic = { version = \"0.1.0\", tag = \"keenetic-v0.1.0\" }",
            "kvm = { version = \"0.3.0\", tag = \"kvm-v0.3.0\" }"
        ]
    );
    assert!(
        repo.read("cmd/kvm/CHANGELOG.md")
            .starts_with("# kvm\n\n## 0.3.0\n\n### Minor Changes\n\n- Add snapshots.\n"),
        "{}",
        repo.read("cmd/kvm/CHANGELOG.md")
    );
    assert_eq!(repo.list(".changeset"), Vec::<String>::new());
    // Independent units of one repository are told apart by their tags.
    repo.cutwater()
        .args(["released", "--json"])
        .assert()
        .success()
        .stdout(contains("\"tag\": \"kvm-v0.3.0\""))
        .stdout(contains("\"tag\": \"keenetic-v0.1.0\""))
        .stdout(contains("\"adapter\": \"none\""));
    repo.cutwater().arg("status").assert().success();
}

/// A change to a tool's files needs a changeset for the tool, as for any
/// unit.
#[test]
fn changes_need_a_changeset() {
    let repo = tools();
    repo.git(&["checkout", "--quiet", "-b", "feature"]);
    repo.write("cmd/kvm/main.go", "package main\n\nfunc main() {}\n");
    repo.commit("Change kvm");
    repo.cutwater()
        .args(["check", "--base", "main"])
        .assert()
        .code(1)
        .stderr(contains("kvm"));
    repo.write(".changeset/a.md", &changeset("kvm", "patch", "Fix."));
    repo.commit("Describe it");
    repo.cutwater()
        .args(["check", "--base", "main"])
        .assert()
        .success();
}

/// The pipeline of the release commit asks no registry and publishes
/// nothing: it uploads each unit's files, tags the commit for each unit and
/// creates the releases, which link the files.
#[test]
fn release_is_the_tag_the_release_and_the_files() {
    let (repo, release) = released_tools();
    let registry = Registry::new(&[]);
    let mut gitlab = GitLab::new();
    gitlab.no_tag("kvm-v0.3.0");
    gitlab.no_tag("keenetic-v0.1.0");
    gitlab.packages(&[]);
    let generic = "/api/v4/projects/7/packages/generic";
    let (kvm_linux, _) = gitlab.capture("PUT", &format!("{generic}/kvm/0.3.0/kvm-linux-amd64"));
    let (kvm_darwin, _) = gitlab.capture("PUT", &format!("{generic}/kvm/0.3.0/kvm-darwin-arm64"));
    let (keenetic, _) = gitlab.capture(
        "PUT",
        &format!("{generic}/keenetic/0.1.0/keenetic-linux-amd64"),
    );
    for package in ["kvm/0.3.0", "keenetic/0.1.0"] {
        gitlab.capture("PUT", &format!("{generic}/{package}/SHA256SUMS"));
    }
    let (create, releases) = gitlab.releases();
    let assert = publish(&repo, &gitlab, &registry)
        .arg("--json")
        .assert()
        .success()
        .stderr(contains(format!(
            "Tagged {release} as `kvm-v0.3.0` and created its release."
        )));
    for upload in [kvm_linux, kvm_darwin, keenetic] {
        upload.expect(1).assert();
    }
    create.expect(2).assert();
    let record = record(&assert.get_output().stdout);
    assert_eq!(
        states(&record, "units", "unit"),
        [pair("keenetic", "no-registry"), pair("kvm", "no-registry")]
    );
    assert!(record["units"][0]["registry"].is_null());
    assert_eq!(
        states(&record, "tags", "tag"),
        [
            pair("keenetic-v0.1.0", "created"),
            pair("kvm-v0.3.0", "created")
        ]
    );
    let created = releases.json();
    let kvm = created
        .iter()
        .find(|release| release["tag_name"] == "kvm-v0.3.0")
        .unwrap();
    assert_eq!(kvm["ref"], json!(release));
    assert_eq!(
        kvm["description"],
        json!("### Minor Changes\n\n- Add snapshots.")
    );
    let linked: Vec<&str> = kvm["assets"]["links"]
        .as_array()
        .unwrap()
        .iter()
        .map(|link| link["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        linked,
        ["kvm-darwin-arm64", "kvm-linux-amd64", "SHA256SUMS"]
    );
    assert_eq!(registry.queries(), "");
}

/// A run that stopped half-way is completed by the next: a file the
/// package registry holds is kept, the missing one is uploaded, a tag left
/// without its release gets it, and a unit whose tag and release exist,
/// with its files, is done.
#[test]
fn half_published_release_is_completed() {
    let (repo, release) = released_tools();
    let registry = Registry::new(&[]);
    let mut gitlab = GitLab::new();
    gitlab.release_with(
        "keenetic-v0.1.0",
        &release,
        &links(&gitlab, "keenetic", "0.1.0", &listed(&KEENETIC_FILES)),
    );
    gitlab.tag("kvm-v0.3.0", &release, false);
    gitlab.packages(&[
        ("kvm", "0.3.0", &KVM_FILES[1..]),
        ("keenetic", "0.1.0", &listed(&KEENETIC_FILES)),
    ]);
    let (upload, uploads) = gitlab.capture(
        "PUT",
        "/api/v4/projects/7/packages/generic/kvm/0.3.0/kvm-darwin-arm64",
    );
    let (sums, _) = gitlab.capture(
        "PUT",
        "/api/v4/projects/7/packages/generic/kvm/0.3.0/SHA256SUMS",
    );
    let (create, releases) = gitlab.releases();
    let assert = publish(&repo, &gitlab, &registry)
        .arg("--json")
        .assert()
        .success()
        .stderr(contains(
            "Created the release of the existing tag `kvm-v0.3.0`.",
        ));
    upload.expect(1).assert();
    sums.expect(1).assert();
    assert_eq!(uploads.raw(), [b"kvm for macOS".to_vec()]);
    create.expect(1).assert();
    assert_eq!(releases.json()[0]["tag_name"], json!("kvm-v0.3.0"));
    let record = record(&assert.get_output().stdout);
    assert_eq!(
        states(&record, "assets", "file"),
        [
            pair("SHA256SUMS", "uploaded"),
            pair("kvm-darwin-arm64", "uploaded"),
            pair("kvm-linux-amd64", "present")
        ]
    );
    assert_eq!(
        states(&record, "tags", "tag"),
        [
            pair("keenetic-v0.1.0", "present"),
            pair("kvm-v0.3.0", "release-created")
        ]
    );
}

/// The mock of the release of [`released_tools`] published in full.
fn published(release: &str) -> GitLab {
    let gitlab = GitLab::new();
    let files = listed(&KVM_FILES);
    let linked = links(&gitlab, "kvm", "0.3.0", &files);
    published_with(gitlab, release, &linked, &files)
}

/// The mock of the release of [`released_tools`] with `keenetic` published
/// in full, and `kvm` with a release that links `linked` and a generic
/// package that holds `held`.
fn published_with(
    mut gitlab: GitLab,
    release: &str,
    linked: &[(&str, String)],
    held: &[(&str, &str)],
) -> GitLab {
    gitlab.release_with("kvm-v0.3.0", release, linked);
    gitlab.release_with(
        "keenetic-v0.1.0",
        release,
        &links(&gitlab, "keenetic", "0.1.0", &listed(&KEENETIC_FILES)),
    );
    gitlab.packages(&[
        ("kvm", "0.3.0", held),
        ("keenetic", "0.1.0", &listed(&KEENETIC_FILES)),
    ]);
    gitlab
}

/// Once the tags, the releases and the files exist, a run writes nothing:
/// in the pipeline that built the files, in one of the release commit that
/// built none, and in the pipeline of a later commit.
#[test]
fn published_release_is_left_alone() {
    let (repo, release) = released_tools();
    let registry = Registry::new(&[]);
    let run = |repo: &Repo| {
        let mut gitlab = published(&release);
        let writes = gitlab.no_writes();
        let assert = publish(repo, &gitlab, &registry)
            .arg("--json")
            .assert()
            .success();
        for mock in writes {
            mock.assert();
        }
        let record = record(&assert.get_output().stdout);
        assert_eq!(
            states(&record, "units", "unit"),
            [pair("keenetic", "present"), pair("kvm", "present")]
        );
    };
    run(&repo);
    std::fs::remove_dir_all(repo.path().join("dist")).unwrap();
    run(&repo);
    repo.write("README.md", "later\n");
    repo.commit("A later merge request");
    run(&repo);
}

/// A tag with a release is not the whole release of such a unit: a release
/// made by hand, or by a tag job of the project's own, that links none of
/// the unit's files is completed with them, not reported as done.
#[test]
fn release_without_the_files_is_completed() {
    let (repo, release) = released_tools();
    let registry = Registry::new(&[]);
    let mut gitlab = GitLab::new();
    gitlab.release_with(
        "keenetic-v0.1.0",
        &release,
        &links(&gitlab, "keenetic", "0.1.0", &listed(&KEENETIC_FILES)),
    );
    // The release of `kvm` exists and links one of its two files.
    gitlab.release_with(
        "kvm-v0.3.0",
        &release,
        &links(&gitlab, "kvm", "0.3.0", &KVM_FILES[1..]),
    );
    gitlab.packages(&[
        ("kvm", "0.3.0", &KVM_FILES[1..]),
        ("keenetic", "0.1.0", &listed(&KEENETIC_FILES)),
    ]);
    let (upload, _) = gitlab.capture(
        "PUT",
        "/api/v4/projects/7/packages/generic/kvm/0.3.0/kvm-darwin-arm64",
    );
    let (sums, _) = gitlab.capture(
        "PUT",
        "/api/v4/projects/7/packages/generic/kvm/0.3.0/SHA256SUMS",
    );
    let (link, linked) = gitlab.capture(
        "POST",
        "/api/v4/projects/7/releases/kvm-v0.3.0/assets/links",
    );
    let create = gitlab.releases().0.expect(0);
    let assert = publish(&repo, &gitlab, &registry)
        .arg("--json")
        .assert()
        .success()
        .stderr(contains(
            "Added the files that the release of `kvm-v0.3.0` lacked: `kvm-darwin-arm64`, \
             `SHA256SUMS`.",
        ));
    upload.expect(1).assert();
    sums.expect(1).assert();
    link.expect(2).assert();
    create.assert();
    let sent = String::from_utf8(linked.raw().remove(0)).unwrap();
    assert!(sent.contains("name=kvm-darwin-arm64"), "{sent}");
    assert!(
        sent.contains("direct_asset_path=%2Fkvm-darwin-arm64"),
        "{sent}"
    );
    let record = record(&assert.get_output().stdout);
    assert_eq!(
        states(&record, "tags", "tag"),
        [
            pair("keenetic-v0.1.0", "present"),
            pair("kvm-v0.3.0", "release-completed")
        ]
    );
    assert_eq!(
        states(&record, "units", "unit"),
        [pair("keenetic", "present"), pair("kvm", "no-registry")]
    );
}

/// A release that links a file of a declared name from elsewhere is
/// refused, and so is one that lacks a file while the package registry
/// holds another under a declared name; nothing is written.
#[test]
fn release_with_other_files_is_refused() {
    let (repo, release) = released_tools();
    let registry = Registry::new(&[]);

    let gitlab = GitLab::new();
    let foreign = [
        (
            "kvm-darwin-arm64",
            "https://files.example/kvm-darwin-arm64".to_string(),
        ),
        (
            "kvm-linux-amd64",
            gitlab.file_url("kvm", "0.3.0", "kvm-linux-amd64"),
        ),
    ];
    let mut gitlab = published_with(gitlab, &release, &foreign, &KVM_FILES);
    let writes = gitlab.no_writes();
    publish(&repo, &gitlab, &registry)
        .assert()
        .code(1)
        .stderr(contains(
            "the release `kvm-v0.3.0` links `kvm-darwin-arm64` to \
             https://files.example/kvm-darwin-arm64, not to the file of the generic package \
             registry that `kvm` 0.3.0 publishes",
        ))
        .stdout(contains("Nothing was published, uploaded or tagged."));
    for mock in writes {
        mock.assert();
    }

    // The release lacks `kvm-linux-amd64`, and what the package holds as
    // `kvm-darwin-arm64` is not what was built.
    let gitlab = GitLab::new();
    let linked = links(&gitlab, "kvm", "0.3.0", &KVM_FILES[..1]);
    let mut gitlab = published_with(
        gitlab,
        &release,
        &linked,
        &[("kvm-darwin-arm64", "another build")],
    );
    let writes = gitlab.no_writes();
    publish(&repo, &gitlab, &registry)
        .assert()
        .code(1)
        .stderr(contains(
            "the generic package `kvm` 0.3.0 holds `kvm-darwin-arm64` with the checksum",
        ));
    for mock in writes {
        mock.assert();
    }
}

/// A release that is complete stays complete when its job runs again and
/// builds the files to other bytes: nothing is missing and nothing is
/// replaced, so the run says that the files differ and passes.
#[test]
fn complete_release_with_files_built_again_passes() {
    let (repo, release) = released_tools();
    let registry = Registry::new(&[]);
    let gitlab = GitLab::new();
    let rebuilt = listed(&[
        ("kvm-darwin-arm64", "another build"),
        ("kvm-linux-amd64", "kvm for linux"),
    ]);
    let linked = links(&gitlab, "kvm", "0.3.0", &rebuilt);
    let mut gitlab = published_with(gitlab, &release, &linked, &rebuilt);
    let writes = gitlab.no_writes();
    let assert = publish(&repo, &gitlab, &registry)
        .arg("--json")
        .assert()
        .success()
        .stderr(contains(
            "warning: the release `kvm-v0.3.0` is complete: its tag, its release and every file \
             of it are published. The files built now differ from the published ones \
             (dist/kvm-darwin-arm64); a published file is never replaced, so the release stays \
             as it is",
        ));
    for mock in writes {
        mock.assert();
    }
    let record = record(&assert.get_output().stdout);
    assert_eq!(
        states(&record, "units", "unit"),
        [pair("keenetic", "present"), pair("kvm", "present")]
    );
    assert_eq!(
        states(&record, "tags", "tag"),
        [
            pair("keenetic-v0.1.0", "present"),
            pair("kvm-v0.3.0", "present")
        ]
    );
}

/// A pipeline that built no files releases nothing, and the pipeline of a
/// later commit says that the release is missing, as nothing else holds
/// it: without its tag, and with a tag whose release links no file.
#[test]
fn release_without_its_files_or_its_tag_is_reported() {
    let (repo, release) = released_tools();
    std::fs::remove_dir_all(repo.path().join("dist")).unwrap();
    let registry = Registry::new(&[]);
    let mut gitlab = GitLab::new();
    gitlab.no_tag("kvm-v0.3.0");
    gitlab.no_tag("keenetic-v0.1.0");
    let writes = gitlab.no_writes();
    publish(&repo, &gitlab, &registry)
        .assert()
        .code(1)
        .stderr(contains(
            "the asset pattern `dist/kvm-*` of unit `kvm` matches no file",
        ));
    for mock in writes {
        mock.assert();
    }

    repo.write("README.md", "later\n");
    repo.commit("A later merge request");
    let later = |kvm: &dyn Fn(&mut GitLab), packages: &[Package], status: &str| {
        let mut gitlab = GitLab::new();
        gitlab.release_with(
            "keenetic-v0.1.0",
            &release,
            &links(&gitlab, "keenetic", "0.1.0", &KEENETIC_FILES),
        );
        gitlab.packages(packages);
        kvm(&mut gitlab);
        gitlab.pipeline(&release, status);
        let writes = gitlab.no_writes();
        let assert = publish(&repo, &gitlab, &registry).arg("--json").assert();
        for mock in writes {
            mock.assert();
        }
        assert
    };
    let missing = format!(
        "`kvm` 0.3.0 has no registry, and the tag `kvm-v0.3.0` with a release that links its \
         files is missing, although the push pipeline of its release commit {release} finished; retry \
         the `publish` job of pipeline #41"
    );
    let keenetic: Package = ("keenetic", "0.1.0", &KEENETIC_FILES);
    let assert = later(
        &|gitlab| {
            gitlab.no_tag("kvm-v0.3.0");
        },
        &[keenetic],
        "failed",
    )
    .code(1)
    .stderr(contains(missing.as_str()));
    assert_eq!(
        states(&record(&assert.get_output().stdout), "units", "unit"),
        [pair("keenetic", "present"), pair("kvm", "missing")]
    );
    // A release made for the tag by other means links none of the files,
    // and the package registry holds none.
    later(
        &|gitlab| gitlab.tag("kvm-v0.3.0", &release, true),
        &[keenetic],
        "failed",
    )
    .code(1)
    .stderr(contains(format!(
        "`kvm` 0.3.0 has no registry, and its release `kvm-v0.3.0` is incomplete: the generic \
         package `kvm` 0.3.0 holds no file for `dist/kvm-*`, although the push pipeline of its \
         release commit {release} finished"
    )));
    later(
        &|gitlab| {
            gitlab.no_tag("kvm-v0.3.0");
        },
        &[keenetic],
        "running",
    )
    .success()
    .stderr(contains(
        "is not there yet; the push pipeline of its release commit",
    ));

    // A release that links one of the two files its package holds is not
    // the whole release, although the one pattern has a linked file.
    let assert = later(
        &|gitlab| {
            let linked = links(gitlab, "kvm", "0.3.0", &KVM_FILES[..1]);
            gitlab.release_with("kvm-v0.3.0", &release, &linked);
        },
        &[keenetic, ("kvm", "0.3.0", &KVM_FILES)],
        "failed",
    )
    .code(1)
    .stderr(contains(format!(
        "`kvm` 0.3.0 has no registry, and its release `kvm-v0.3.0` is incomplete: it does not \
         link `kvm-linux-amd64`, which the generic package `kvm` 0.3.0 holds, although the \
         push pipeline of its release commit {release} finished; retry the `publish` job of pipeline \
         #41"
    )));
    assert_eq!(
        states(&record(&assert.get_output().stdout), "units", "unit"),
        [pair("keenetic", "present"), pair("kvm", "missing")]
    );
}

/// A unit without a registry and without release assets has nothing that a
/// run could find missing before it tags, so the rule alone keeps a nightly
/// pipeline of the release commit from announcing a release that the push
/// pipeline did not make. A release commit without a push pipeline is left
/// behind by the unit's next release.
#[test]
fn unit_without_files_is_released_by_the_push_pipeline_alone() {
    let repo = Repo::with(
        "[[unit]]\nname = \"kvm\"\npath = \"cmd/kvm\"\nadapter = \"none\"\n",
        &[("cmd/kvm/main.go", "package main\n")],
    );
    init(&repo, &["--unit", "kvm", "--new", "kvm"]).success();
    repo.commit("Add kvm");
    let release = |entry: &str| {
        repo.write(".changeset/a.md", &changeset("kvm", "minor", entry));
        repo.cutwater().arg("version").assert().success();
        repo.commit("Release")
    };
    let first = release("The first release.");
    let registry = Registry::new(&[]);

    let mut gitlab = GitLab::new();
    gitlab.no_tag("v0.1.0");
    gitlab.pipeline(&first, "failed");
    let writes = gitlab.no_writes();
    let assert = publish(&repo, &gitlab, &registry)
        .arg("--json")
        .env("CI_PIPELINE_SOURCE", "schedule")
        .assert()
        .code(1)
        .stderr(contains(format!(
            "is missing, although the push pipeline of its release commit {first} finished; retry \
             the `publish` job of pipeline #41"
        )));
    for mock in writes {
        mock.assert();
    }
    assert_eq!(
        states(&record(&assert.get_output().stdout), "units", "unit"),
        [pair("kvm", "missing")]
    );

    // GitLab has a pipeline started by hand, and none of the push.
    let mut gitlab = GitLab::new();
    gitlab.no_tag("v0.1.0");
    gitlab.no_pipeline(&first);
    let writes = gitlab.no_writes();
    publish(&repo, &gitlab, &registry)
        .env("CI_PIPELINE_SOURCE", "web")
        .assert()
        .code(1)
        .stderr(contains(
            "publishes it; GitLab has no push pipeline with a job of that commit; add a changeset \
             for `kvm` and for every unpublished unit released since that depends on it",
        ))
        .stderr(contains("finished").not());
    for mock in writes {
        mock.assert();
    }

    let second = release("Released again.");
    let mut gitlab = GitLab::new();
    gitlab.no_tag("v0.2.0");
    let (create, releases) = gitlab.releases();
    publish(&repo, &gitlab, &registry).assert().success();
    create.expect(1).assert();
    assert_eq!(releases.json()[0]["tag_name"], "v0.2.0");
    assert_eq!(releases.json()[0]["ref"], second);
}

/// `publish --json` in a pipeline later than the release commit's, whose
/// own pipeline failed, against `gitlab`; it writes nothing.
fn publish_later(repo: &Repo, gitlab: &mut GitLab, release: &str) -> assert_cmd::assert::Assert {
    gitlab.pipeline(release, "failed");
    let writes = gitlab.no_writes();
    let assert = publish(repo, gitlab, &Registry::new(&[]))
        .arg("--json")
        .assert();
    for mock in writes {
        mock.assert();
    }
    assert
}

/// A finished release is judged by the configuration it was made with:
/// patterns added since, and another name of the generic package, are the
/// next release's.
#[test]
fn finished_release_is_judged_by_its_own_configuration() {
    let (repo, release) = released_tools();
    std::fs::remove_dir_all(repo.path().join("dist")).unwrap();
    let config = repo.read(CONFIG);
    for changed in [
        config.replace(
            "assets = [\"dist/kvm-*\"]",
            "assets = [\"dist/kvm-*\", \"dist/kvm.sbom\"]",
        ),
        config.replace(
            "assets = [\"dist/kvm-*\"]",
            "assets = [\"dist/kvm-*\"]\nregistry-name = \"router-tool\"",
        ),
    ] {
        assert_ne!(changed, config);
        repo.write(CONFIG, &changed);
        repo.commit("Change the assets");
        let mut gitlab = published(&release);
        let assert = publish_later(&repo, &mut gitlab, &release).success();
        assert_eq!(
            states(&record(&assert.get_output().stdout), "units", "unit"),
            [pair("keenetic", "present"), pair("kvm", "present")]
        );
    }

    // What the release's own configuration names is still asked for.
    let gitlab = GitLab::new();
    let linked = links(&gitlab, "kvm", "0.3.0", &KVM_FILES[..1]);
    let mut gitlab = published_with(gitlab, &release, &linked, &KVM_FILES);
    publish_later(&repo, &mut gitlab, &release)
        .code(1)
        .stderr(contains("it does not link `kvm-linux-amd64`"));
}

/// The configuration of a release commit that this version cannot read
/// cannot be mended, so its files are not judged: the tag and the release
/// stand for the release, and the run says so.
#[test]
fn finished_release_whose_configuration_cannot_be_read() {
    let repo = tools();
    let config = repo.read(CONFIG);
    repo.write(CONFIG, &format!("made-up = true\n{config}"));
    repo.write(
        MANIFEST,
        "[units]\nkeenetic = { version = \"0.0.0\", seeded = true }\nkvm = { version = \"0.3.0\", tag = \"kvm-v0.3.0\" }\n",
    );
    let release = repo.commit("Release");
    repo.write(CONFIG, &config);
    repo.commit("Mend the configuration");
    let mut gitlab = GitLab::new();
    gitlab.release_with("kvm-v0.3.0", &release, &[]);
    gitlab.packages(&[]);
    publish_later(&repo, &mut gitlab, &release)
        .success()
        .stderr(contains(format!(
            "warning: the files of `kvm` 0.3.0 are not compared with its release `kvm-v0.3.0`, \
             because the configuration of its release commit {release} cannot be read"
        )));
}

/// A file of the generic package that none of the unit's patterns names,
/// such as one another job put there, is no part of the release: the
/// release commit's pipeline links its own files and says nothing of it,
/// again as well, and later pipelines pass.
#[test]
fn foreign_file_in_the_package_is_ignored() {
    let (repo, release) = released_tools();
    let registry = Registry::new(&[]);
    let sbom = ("kvm.sbom", "from another job");
    let mut gitlab = GitLab::new();
    gitlab.release_with(
        "keenetic-v0.1.0",
        &release,
        &links(&gitlab, "keenetic", "0.1.0", &listed(&KEENETIC_FILES)),
    );
    gitlab.no_tag("kvm-v0.3.0");
    gitlab.packages(&[
        ("kvm", "0.3.0", &[sbom]),
        ("keenetic", "0.1.0", &listed(&KEENETIC_FILES)),
    ]);
    let (upload, _) = gitlab.capture_matching(
        "PUT",
        mockito::Matcher::Regex("^/api/v4/projects/7/packages/generic/kvm/".to_string()),
    );
    let (_, releases) = gitlab.releases();
    let assert = publish(&repo, &gitlab, &registry)
        .arg("--json")
        .assert()
        .success();
    upload.expect(3).assert();
    assert!(!releases.json()[0].to_string().contains("sbom"));
    assert!(!String::from_utf8_lossy(&assert.get_output().stdout).contains("sbom"));

    let files = listed(&KVM_FILES);
    let mut held = files.clone();
    held.push(sbom);
    let complete = || {
        let gitlab = GitLab::new();
        let linked = links(&gitlab, "kvm", "0.3.0", &files);
        published_with(gitlab, &release, &linked, &held)
    };
    // The job runs again: nothing is missing, and nothing is claimed.
    let mut gitlab = complete();
    let writes = gitlab.no_writes();
    let assert = publish(&repo, &gitlab, &registry)
        .arg("--json")
        .assert()
        .success()
        .stderr(contains("Added").not());
    for mock in writes {
        mock.assert();
    }
    assert_eq!(
        states(&record(&assert.get_output().stdout), "tags", "tag"),
        [
            pair("keenetic-v0.1.0", "present"),
            pair("kvm-v0.3.0", "present")
        ]
    );
    std::fs::remove_dir_all(repo.path().join("dist")).unwrap();
    repo.write("README.md", "later\n");
    repo.commit("A later merge request");
    publish_later(&repo, &mut complete(), &release).success();

    // A file of the unit's patterns that is not linked still lacks.
    let gitlab = GitLab::new();
    let linked = links(&gitlab, "kvm", "0.3.0", &KVM_FILES[..1]);
    let mut gitlab = published_with(gitlab, &release, &linked, &held);
    publish_later(&repo, &mut gitlab, &release)
        .code(1)
        .stderr(contains("it does not link `kvm-linux-amd64`, which"))
        .stderr(contains("sbom").not());
}

/// A file that an interrupted run uploaded and this one does not build is
/// one of the release's files all the same, so the release links it, as later
/// pipelines would miss it, and its checksums name it. Nothing built now
/// accounts for it, so a warning says so, before anything is written as well.
#[test]
fn file_of_an_interrupted_run_is_linked_and_named() {
    let (repo, release) = released_tools();
    std::fs::remove_file(repo.path().join("dist/kvm-darwin-arm64")).unwrap();
    let mut gitlab = GitLab::new();
    gitlab.release_with(
        "keenetic-v0.1.0",
        &release,
        &links(&gitlab, "keenetic", "0.1.0", &listed(&KEENETIC_FILES)),
    );
    gitlab.no_tag("kvm-v0.3.0");
    gitlab.packages(&[
        ("kvm", "0.3.0", &KVM_FILES),
        ("keenetic", "0.1.0", &listed(&KEENETIC_FILES)),
    ]);
    let (_, sums) = gitlab.capture(
        "PUT",
        "/api/v4/projects/7/packages/generic/kvm/0.3.0/SHA256SUMS",
    );
    let (_, releases) = gitlab.releases();
    let left = "`kvm-darwin-arm64`, which an earlier run uploaded for `kvm` 0.3.0 and this one did \
                not build";
    publish(&repo, &gitlab, &Registry::new(&[]))
        .arg("--dry-run")
        .assert()
        .success()
        .stderr(contains(format!(
            "warning: the release `kvm-v0.3.0` would link {left}"
        )));
    let assert = publish(&repo, &gitlab, &Registry::new(&[]))
        .arg("--json")
        .assert()
        .success()
        .stderr(contains(format!(
            "warning: the release `kvm-v0.3.0` links {left}"
        )));
    let mut linked: Vec<String> = releases.json()[0]["assets"]["links"]
        .as_array()
        .unwrap()
        .iter()
        .map(|link| link["name"].as_str().unwrap().to_string())
        .collect();
    linked.sort();
    assert_eq!(
        linked,
        ["SHA256SUMS", "kvm-darwin-arm64", "kvm-linux-amd64"]
    );
    assert_eq!(sums.raw(), [listed(&KVM_FILES)[2].1.as_bytes().to_vec()]);
    assert_eq!(
        states(&record(&assert.get_output().stdout), "assets", "file"),
        [
            pair("SHA256SUMS", "uploaded"),
            pair("kvm-darwin-arm64", "present"),
            pair("kvm-linux-amd64", "present")
        ]
    );
}

/// A pattern whose braces hold a `/` gives the names of its files, so a
/// release that links them is complete.
#[test]
fn pattern_with_directories_in_braces_is_satisfied() {
    let config = KVM.replace("dist/kvm-*", "dist/{l/kvm-linux,m/kvm-mac}");
    assert_ne!(config, KVM);
    let repo = Repo::with(
        &format!("{config}tag = \"v{{version}}\"\n"),
        &[
            ("cmd/kvm/main.go", "package main\n"),
            (MANIFEST, &released_as("v{version}", &[("kvm", "0.3.0")])),
        ],
    );
    let release = repo.git(&["rev-parse", "HEAD"]);
    repo.write("README.md", "later\n");
    repo.commit("A later merge request");
    let files = [("kvm-linux", "linux"), ("kvm-mac", "mac")];
    let mut gitlab = GitLab::new();
    gitlab.release_with("v0.3.0", &release, &links(&gitlab, "kvm", "0.3.0", &files));
    gitlab.packages(&[("kvm", "0.3.0", &files)]);
    publish_later(&repo, &mut gitlab, &release).success();
}

/// An interrupted release whose files are then built to other bytes cannot
/// be completed: the refusal names the package to delete by hand.
#[test]
fn interrupted_release_built_to_other_bytes_names_the_package_to_delete() {
    let (repo, release) = released_tools();
    let mut gitlab = GitLab::new();
    gitlab.release_with(
        "keenetic-v0.1.0",
        &release,
        &links(&gitlab, "keenetic", "0.1.0", &listed(&KEENETIC_FILES)),
    );
    gitlab.no_tag("kvm-v0.3.0");
    gitlab.packages(&[
        ("kvm", "0.3.0", &[("kvm-darwin-arm64", "another build")]),
        ("keenetic", "0.1.0", &listed(&KEENETIC_FILES)),
    ]);
    let writes = gitlab.no_writes();
    publish(&repo, &gitlab, &Registry::new(&[]))
        .assert()
        .code(1)
        .stderr(contains(
            "The release `kvm-v0.3.0` does not exist yet: to release the files built now, delete \
             the generic package `kvm` 0.3.0 by hand, in the project's package registry on \
             GitLab, and run the job again",
        ));
    for mock in writes {
        mock.assert();
    }
}

/// A release that is out keeps its files, whatever it lacks: where the
/// files are built to other bytes, the refusal names the ways that replace
/// nothing, and never the deletion of the package.
#[test]
fn incomplete_release_built_to_other_bytes_keeps_its_files() {
    let (repo, release) = released_tools();
    let gitlab = GitLab::new();
    let linked = links(&gitlab, "kvm", "0.3.0", &KVM_FILES[..1]);
    let held = [("kvm-darwin-arm64", "another build"), KVM_FILES[1]];
    let mut gitlab = published_with(gitlab, &release, &linked, &held);
    let writes = gitlab.no_writes();
    publish(&repo, &gitlab, &Registry::new(&[]))
        .assert()
        .code(1)
        .stderr(contains(
            "a published file is never replaced. The release `kvm-v0.3.0` is out, so leave its \
             files as they are. To complete it (it does not link `kvm-linux-amd64`, which the \
             generic package `kvm` 0.3.0 holds; the generic package `kvm` 0.3.0 holds no \
             `SHA256SUMS`), run the job again with the files it was built from, over which \
             `publish` writes `SHA256SUMS`; where those cannot be built again, release a new \
             version",
        ))
        .stderr(contains("by hand").not());
    for mock in writes {
        mock.assert();
    }
}

/// Two tools built from shared code and released together: a fixed group
/// under one tag `v<version>`, which the tags of earlier releases name, with
/// one checksum file over the files of both. A unit added later leaves
/// the group's tags as they are.
#[test]
fn fixed_group_of_tools_under_one_tag() {
    let config = "[[unit]]\nname = \"kvm\"\npath = \"cmd/kvm\"\nadapter = \"none\"\n\
                  shipped = [\"!*_test.go\", \"!testdata/\", \"!*.md\"]\n\
                  built-from = [\"/internal/\", \"/go.mod\", \"/go.sum\", \"!*_test.go\", \
                  \"!testdata/\", \"!*.md\"]\n\
                  assets = [\"dist/kvm-*\"]\n\n\
                  [[unit]]\nname = \"keenetic\"\npath = \"cmd/keenetic\"\nadapter = \"none\"\n\
                  shipped = [\"!*_test.go\", \"!testdata/\", \"!*.md\"]\n\
                  built-from = [\"/internal/\", \"/go.mod\", \"/go.sum\", \"!*_test.go\", \
                  \"!testdata/\", \"!*.md\"]\n\
                  assets = [\"dist/keenetic-*\"]\n\n\
                  [[group]]\nname = \"tools\"\nunits = [\"kvm\", \"keenetic\"]\n";
    let repo = Repo::with(
        config,
        &[
            ("cmd/kvm/main.go", "package main\n"),
            ("cmd/keenetic/main.go", "package main\n"),
            ("cmd/probe/main.go", "package main\n"),
            ("internal/router/router.go", "package router\n"),
            ("go.mod", "module example.com/tools\n"),
        ],
    );
    repo.git(&["tag", "v0.4.0"]);
    repo.git(&["tag", "v0.5.0"]);
    init(&repo, &["--unit", "kvm", "--unit", "keenetic"]).success();
    assert_eq!(
        entries(&repo),
        [
            "keenetic = { version = \"0.5.0\", seeded = true }",
            "kvm = { version = \"0.5.0\", seeded = true }"
        ]
    );
    assert_eq!(
        repo.read(CONFIG),
        format!("{config}tag = \"v{{version}}\"\n")
    );
    repo.commit("Add the tools");

    // A third tool, released by itself, leaves the group's tags alone.
    repo.write(
        CONFIG,
        &format!(
            "{}\n[[unit]]\nname = \"probe\"\npath = \"cmd/probe\"\nadapter = \"none\"\n",
            repo.read(CONFIG)
        ),
    );
    init(&repo, &["--unit", "probe", "--new", "probe"]).success();
    check(&repo, "third").success();
    repo.git(&["checkout", "--quiet", "main"]);
    repo.git(&["merge", "--quiet", "--ff-only", "third"]);

    // Tests and Markdown, of a tool or of the shared code, change neither.
    repo.git(&["checkout", "--quiet", "-b", "tests"]);
    for file in [
        "cmd/kvm/main_test.go",
        "cmd/kvm/README.md",
        "internal/router/router_test.go",
        "internal/router/testdata/reply.txt",
    ] {
        repo.write(file, "test\n");
    }
    repo.commit("Test the tools");
    repo.cutwater()
        .args(["check", "--base", "main"])
        .assert()
        .success()
        .stdout(contains("No unit's files changed."));
    repo.git(&["checkout", "--quiet", "main"]);

    // A change to the shared code changes both tools.
    repo.git(&["checkout", "--quiet", "-b", "shared"]);
    repo.write("internal/router/router.go", "package router\n\nvar X = 1\n");
    repo.commit("Change the shared code");
    repo.cutwater()
        .args(["check", "--base", "main"])
        .assert()
        .code(1)
        .stderr(contains("kvm (cmd/kvm)"))
        .stderr(contains("keenetic (cmd/keenetic)"));
    repo.write(".changeset/a.md", &changeset("kvm", "minor", "Add."));
    repo.commit("Describe it");
    repo.cutwater()
        .args(["check", "--base", "main"])
        .assert()
        .success();
    repo.git(&["checkout", "--quiet", "main"]);
    repo.git(&["merge", "--quiet", "--ff-only", "shared"]);
    repo.cutwater().arg("version").assert().success();
    let release = repo.commit("Release");
    assert_eq!(
        entries(&repo),
        [
            "keenetic = { version = \"0.6.0\", tag = \"v0.6.0\" }",
            "kvm = { version = \"0.6.0\", tag = \"v0.6.0\" }",
            "probe = { version = \"0.0.0\", seeded = true }"
        ]
    );
    let dotenv = repo.path().join("released.env");
    repo.cutwater()
        .args(["released", "--dotenv", dotenv.to_str().unwrap()])
        .assert()
        .success();
    assert_eq!(
        std::fs::read_to_string(&dotenv).unwrap(),
        "CUTWATER_RELEASED=true\nCUTWATER_RELEASED_VERSION=0.6.0\nCUTWATER_RELEASED_TAG=v0.6.0\n"
    );
    std::fs::remove_file(dotenv).unwrap();

    repo.write("dist/kvm-linux-amd64", "kvm");
    repo.write("dist/keenetic-linux-amd64", "keenetic");
    let registry = Registry::new(&[]);
    let mut gitlab = GitLab::new();
    gitlab.no_tag("v0.6.0");
    gitlab.packages(&[]);
    let (upload, _) = gitlab.capture_matching(
        "PUT",
        mockito::Matcher::Regex("^/api/v4/projects/7/packages/generic/".to_string()),
    );
    let (create, releases) = gitlab.releases();
    publish(&repo, &gitlab, &registry).assert().success();
    upload.expect(3).assert();
    create.expect(1).assert();
    let created = &releases.json()[0];
    assert_eq!(created["tag_name"], json!("v0.6.0"));
    assert_eq!(created["ref"], json!(release));
    let mut linked: Vec<&str> = created["assets"]["links"]
        .as_array()
        .unwrap()
        .iter()
        .map(|link| link["url"].as_str().unwrap())
        .map(|url| url.split_once("/packages/generic/").unwrap().1)
        .collect();
    linked.sort();
    assert_eq!(
        linked,
        [
            "keenetic/0.6.0/keenetic-linux-amd64",
            "kvm/0.6.0/SHA256SUMS",
            "kvm/0.6.0/kvm-linux-amd64"
        ]
    );
}

/// Where the release of a fixed group lacks a file of one member, a later
/// pipeline reports that member alone: the tag and the release stand, and
/// the others have their files.
#[test]
fn incomplete_group_release_names_the_member_that_lacks_files() {
    let repo = Repo::with(
        &format!(
            "{KVM}\n{KEENETIC}\n[[group]]\nname = \"tools\"\nunits = [\"kvm\", \"keenetic\"]\n\
             tag = \"v{{version}}\"\n"
        ),
        &[
            ("cmd/kvm/main.go", "package main\n"),
            ("cmd/keenetic/main.go", "package main\n"),
            (
                MANIFEST,
                &released_as("v{version}", &[("keenetic", "0.3.0"), ("kvm", "0.3.0")]),
            ),
        ],
    );
    let release = repo.git(&["rev-parse", "HEAD"]);
    repo.write("README.md", "later\n");
    repo.commit("A later merge request");
    let registry = Registry::new(&[]);
    let mut gitlab = GitLab::new();
    let mut linked = links(&gitlab, "kvm", "0.3.0", &KVM_FILES[..1]);
    linked.extend(links(&gitlab, "keenetic", "0.3.0", &KEENETIC_FILES));
    gitlab.release_with("v0.3.0", &release, &linked);
    gitlab.packages(&[
        ("keenetic", "0.3.0", &KEENETIC_FILES),
        ("kvm", "0.3.0", &KVM_FILES),
    ]);
    gitlab.pipeline(&release, "failed");
    let assert = publish(&repo, &gitlab, &registry)
        .arg("--json")
        .assert()
        .code(1)
        .stderr(contains(
            "`kvm` 0.3.0 has no registry, and its release `v0.3.0` is incomplete: it does not \
             link `kvm-linux-amd64`",
        ))
        .stderr(contains("`keenetic`").not());
    assert_eq!(
        states(&record(&assert.get_output().stdout), "units", "unit"),
        [pair("keenetic", "present"), pair("kvm", "missing")]
    );
}

/// A unit without an adapter in one fixed group with an npm package: one
/// version, one tag and one release, created once the registry lists the
/// package, with the tool's files.
#[test]
fn fixed_group_with_a_registry_unit() {
    let package = |version: &str| {
        format!(
            "{{\n  \"name\": \"@acme/sdk\",\n  \"version\": \"{version}\",\n  \"dependencies\": {{}}\n}}\n"
        )
    };
    let repo = Repo::with(
        "[npm]\ndiscover = true\ntag = \"{unit}-v{version}\"\n\n\
         [[unit]]\nname = \"acme\"\npath = \"cmd/acme\"\nadapter = \"none\"\nassets = [\"dist/acme-{version}-*\"]\n\n\
         [[group]]\nname = \"acme\"\nunits = [\"acme\", \"@acme/sdk\"]\ntag = \"v{version}\"\n",
        &[
            (
                "package.json",
                "{\n  \"name\": \"root\",\n  \"private\": true,\n  \"workspaces\": [\"sdk\"]\n}\n",
            ),
            ("sdk/package.json", &package("1.4.0")),
            ("cmd/acme/main.go", "package main\n"),
            (
                ".cutwater/versions.toml",
                "[units]\n\"@acme/sdk\" = { version = \"1.4.0\", seeded = true }\n",
            ),
        ],
    );
    // The tool joins the group at the version the group's tags name.
    repo.git(&["tag", "v1.4.0"]);
    init(&repo, &["--unit", "acme"]).success();
    assert_eq!(
        entries(&repo),
        [
            "\"@acme/sdk\" = { version = \"1.4.0\", seeded = true }",
            "acme = { version = \"1.4.0\", seeded = true }"
        ]
    );
    repo.commit("Add the tool");
    repo.write(
        ".changeset/a.md",
        &changeset("acme", "minor", "Add export."),
    );
    repo.cutwater().arg("version").assert().success();
    assert_eq!(repo.read("sdk/package.json"), package("1.5.0"));
    assert!(
        repo.read(MANIFEST)
            .contains("acme = { version = \"1.5.0\", tag = \"v1.5.0\" }")
    );
    let release = repo.commit("Release");
    repo.write("dist/acme-1.5.0-linux-amd64", "acme");

    // The registry refuses the package: the group gets no tag, and the
    // tool's files stay where they are.
    let registry = Registry::new(&[("@acme/sdk", &["1.4.0"])]);
    registry.fail("@acme/sdk", "npm error code E500");
    let mut gitlab = GitLab::new();
    gitlab.no_tag("v1.5.0");
    gitlab.packages(&[]);
    let writes = gitlab.no_writes();
    publish(&repo, &gitlab, &registry)
        .assert()
        .code(2)
        .stdout(contains(
            "`v1.5.0` is not created, because not every unit of it is in its registry.",
        ));
    for mock in writes {
        mock.assert();
    }

    registry.recover("@acme/sdk");
    let mut gitlab = GitLab::new();
    gitlab.no_tag("v1.5.0");
    gitlab.packages(&[]);
    let (upload, _) = gitlab.capture(
        "PUT",
        "/api/v4/projects/7/packages/generic/acme/1.5.0/acme-1.5.0-linux-amd64",
    );
    let (sums, _) = gitlab.capture(
        "PUT",
        "/api/v4/projects/7/packages/generic/acme/1.5.0/SHA256SUMS",
    );
    let (create, releases) = gitlab.releases();
    let assert = publish(&repo, &gitlab, &registry)
        .arg("--json")
        .assert()
        .success();
    upload.expect(1).assert();
    sums.expect(1).assert();
    create.expect(1).assert();
    assert_eq!(releases.json()[0]["tag_name"], json!("v1.5.0"));
    assert_eq!(releases.json()[0]["ref"], json!(release));
    let record = record(&assert.get_output().stdout);
    assert_eq!(
        states(&record, "units", "unit"),
        [pair("@acme/sdk", "published"), pair("acme", "no-registry")]
    );
    assert_eq!(registry.queries().matches("npm publish").count(), 2);
}

/// A crate with `publish = false`, listed by hand and added, is versioned
/// in its `Cargo.toml` and `Cargo.lock` as any crate, beside a crate that
/// is published; cargo is asked about and publishes the other alone.
#[test]
fn crate_that_is_not_published() {
    let manifest = |name: &str, version: &str, more: &str| {
        format!("[package]\nname = \"{name}\"\nversion = \"{version}\"\nedition = \"2021\"\n{more}")
    };
    let server = "[[unit]]\nname = \"server\"\npath = \"server\"\nadapter = \"cargo\"\n\
                  assets = [\"dist/server-{version}.tar.gz\"]\n";
    let config = format!("[cargo]\ndiscover = true\ntag = \"{{unit}}-v{{version}}\"\n\n{server}");
    let repo = Repo::with(
        &config,
        &[
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"lib\", \"server\"]\nresolver = \"2\"\n",
            ),
            ("lib/Cargo.toml", &manifest("lib", "0.2.0", "")),
            ("lib/src/lib.rs", ""),
            (
                "server/Cargo.toml",
                &manifest("server", "0.1.0", "publish = false\n"),
            ),
            ("server/src/main.rs", "fn main() {}\n"),
            (
                ".cutwater/versions.toml",
                "[units]\nlib = { version = \"0.2.0\", seeded = true }\n",
            ),
        ],
    );
    repo.run("cargo", &["generate-lockfile", "--offline"]);
    repo.commit("lockfile");
    init(&repo, &["--unit", "server"])
        .failure()
        .stderr(contains(
            "no tag of the project has the form `server-v{version}`",
        ));
    // A crate that was never released is first released at the version its
    // files declare, as any new unit.
    init(&repo, &["--unit", "server", "--new", "server"])
        .success()
        .stdout(contains("`server` without a manifest entry"));
    // The adapter states the template already.
    assert_eq!(repo.read(CONFIG), config);
    assert_eq!(
        entries(&repo),
        ["lib = { version = \"0.2.0\", seeded = true }"]
    );
    repo.commit("Add the server");
    repo.write(
        ".changeset/a.md",
        &changeset("server", "minor", "The first release."),
    );
    repo.write(".changeset/b.md", &changeset("lib", "patch", "Fix."));
    repo.cutwater().arg("version").assert().success();
    assert!(
        repo.read("server/Cargo.toml")
            .contains("version = \"0.1.0\"")
    );
    assert!(repo.read("lib/Cargo.toml").contains("version = \"0.2.1\""));
    assert!(
        repo.read(MANIFEST)
            .contains("server = { version = \"0.1.0\", tag = \"server-v0.1.0\" }")
    );
    let release = repo.commit("Release");
    repo.write("dist/server-0.1.0.tar.gz", "server");

    let registry = Registry::new(&[("lib", &["0.2.0"])]);
    let mut gitlab = GitLab::new();
    gitlab.no_tag("lib-v0.2.1");
    gitlab.no_tag("server-v0.1.0");
    gitlab.packages(&[]);
    let (upload, _) = gitlab.capture(
        "PUT",
        "/api/v4/projects/7/packages/generic/server/0.1.0/server-0.1.0.tar.gz",
    );
    gitlab.capture(
        "PUT",
        "/api/v4/projects/7/packages/generic/server/0.1.0/SHA256SUMS",
    );
    let (create, releases) = gitlab.releases();
    let assert = publish(&repo, &gitlab, &registry)
        .arg("--json")
        .env("CARGO_REGISTRY_TOKEN", "cio-crates-io")
        .assert()
        .success();
    upload.expect(1).assert();
    create.expect(2).assert();
    assert!(
        releases
            .json()
            .iter()
            .any(|created| created["tag_name"] == "server-v0.1.0"
                && created["ref"] == json!(release))
    );
    let record = record(&assert.get_output().stdout);
    assert_eq!(
        states(&record, "units", "unit"),
        [pair("lib", "published"), pair("server", "no-registry")]
    );
    let queries = registry.queries();
    assert!(queries.contains("cargo publish lib@0.2.1"), "{queries}");
    assert!(!queries.contains("server"), "{queries}");

    // Its next release raises the version in its files.
    repo.write(".changeset/c.md", &changeset("server", "minor", "Add."));
    repo.cutwater().arg("version").assert().success();
    assert!(
        repo.read("server/Cargo.toml")
            .contains("version = \"0.2.0\"")
    );
    assert!(
        repo.read("Cargo.lock")
            .contains("name = \"server\"\nversion = \"0.2.0\""),
        "{}",
        repo.read("Cargo.lock")
    );
}

/// A crate with `publish = false` that was released by hand is recorded at
/// the version its files declare, which its tag names; files that declare a
/// version below a tag are refused.
#[test]
fn unpublished_crate_released_before() {
    let repo = Repo::with(
        "[[unit]]\nname = \"server\"\npath = \".\"\nadapter = \"cargo\"\n",
        &[
            (
                "Cargo.toml",
                "[package]\nname = \"server\"\nversion = \"0.3.0\"\nedition = \"2021\"\n\
                 publish = false\n",
            ),
            ("src/main.rs", "fn main() {}\n"),
        ],
    );
    repo.git(&["tag", "v0.3.0"]);
    repo.git(&["tag", "v0.4.0"]);
    init(&repo, &["--unit", "server"])
        .failure()
        .stderr(contains(
            "unit `server`: the project's tags `v{version}` name 0.4.0 as released, but Cargo.toml \
         `package.version` declares 0.3.0; set it to 0.4.0",
        ));
    repo.git(&["tag", "--delete", "v0.4.0"]);
    init(&repo, &["--unit", "server"]).success();
    assert_eq!(
        entries(&repo),
        ["server = { version = \"0.3.0\", seeded = true }"]
    );
    check(&repo, "added").success();
}
