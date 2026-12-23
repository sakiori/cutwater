//! `publish` against a mock of GitLab's API and stand-in registries: what
//! it publishes, in which order, what it tags, and what later pipelines
//! say about earlier releases.

mod common;

use common::publish::{GitLab, TOKEN};
use common::{Registry, Repo, released, released_as};
use predicates::prelude::*;
use predicates::str::contains;
use serde_json::{Value, json};

const CONFIG: &str = "[npm]\ndiscover = true\ntag = \"{unit}-v{version}\"\n";

fn package_json(name: &str, version: &str, dependencies: &str) -> String {
    format!(
        "{{\n  \"name\": \"{name}\",\n  \"version\": \"{version}\",\n  \"dependencies\": {{{dependencies}}}\n}}\n"
    )
}

/// An npm workspace with `core` and `api`, which depends on `core`, released
/// once as `core` 1.0.0 and `api` 1.4.2, and then, by the commit at HEAD,
/// as `core` 2.0.0 and `api` 1.4.3. Returns the repository and the two
/// release commits.
fn workspace() -> (Repo, String, String) {
    workspace_with(CONFIG)
}

/// [`workspace`] with `config` as the configuration.
fn workspace_with(config: &str) -> (Repo, String, String) {
    let repo = Repo::with(
        config,
        &[
            (
                "package.json",
                "{\n  \"name\": \"root\",\n  \"private\": true,\n  \"workspaces\": [\"packages/*\"]\n}\n",
            ),
            (
                ".cutwater/versions.toml",
                &released(&[("api", "1.4.2"), ("core", "1.0.0")]),
            ),
            (
                "packages/core/package.json",
                &package_json("core", "1.0.0", ""),
            ),
            (
                "packages/api/package.json",
                &package_json("api", "1.4.2", "\"core\": \"^1.0.0\""),
            ),
        ],
    );
    let first = repo.git(&["rev-parse", "HEAD"]);
    repo.write(
        ".cutwater/versions.toml",
        &released(&[("api", "1.4.3"), ("core", "2.0.0")]),
    );
    repo.write(
        "packages/core/package.json",
        &package_json("core", "2.0.0", ""),
    );
    repo.write(
        "packages/api/package.json",
        &package_json("api", "1.4.3", "\"core\": \"^2.0.0\""),
    );
    repo.write(
        "packages/core/CHANGELOG.md",
        "# core\n\n## 2.0.0\n\n### Major Changes\n\n- Drop the old API.\n\n## 1.0.0\n\n- First.\n",
    );
    repo.write(
        "packages/api/CHANGELOG.md",
        "# api\n\n## 1.4.3\n\n### Patch Changes\n\n- Updated dependencies\n  - core@2.0.0\n",
    );
    let release = repo.commit("Release");
    (repo, first, release)
}

/// `publish` in the repository, against the mock and the registries, with
/// the bot token, in a pipeline of `main`.
fn publish(repo: &Repo, gitlab: &GitLab, registry: &Registry) -> assert_cmd::Command {
    assert_cmd::Command::from_std(publish_process(repo, gitlab, registry))
}

/// [`publish`] as a process to spawn.
fn publish_process(repo: &Repo, gitlab: &GitLab, registry: &Registry) -> std::process::Command {
    let mut command = repo.cutwater_process(repo.path());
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

fn states(record: &Value) -> Vec<(String, String)> {
    record["units"]
        .as_array()
        .unwrap()
        .iter()
        .map(|unit| {
            (
                unit["unit"].as_str().unwrap().to_string(),
                unit["state"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

fn pair(a: &str, b: &str) -> (String, String) {
    (a.to_string(), b.to_string())
}

#[test]
fn release_commit_publishes_in_order_and_then_tags() {
    let (repo, _, release) = workspace();
    let registry = Registry::new(&[("core", &["1.0.0"]), ("api", &["1.4.2"])]);
    let mut gitlab = GitLab::new();
    gitlab.no_tag("core-v2.0.0");
    gitlab.no_tag("api-v1.4.3");
    let (create, releases) = gitlab.releases();

    let assert = publish(&repo, &gitlab, &registry)
        .arg("--json")
        .env("CARGO_REGISTRY_TOKEN", "cio-crates-io")
        .env("CARGO_REGISTRIES_ACME_TOKEN", "acme-registry")
        .assert()
        .success()
        .stderr(contains("Published `core` 2.0.0"))
        .stderr(contains(TOKEN).not());
    create.expect(2).assert();
    // npm, and the lifecycle scripts of packing, receive no Cargo token.
    assert_eq!(registry.token_sightings(), "");
    let output = assert.get_output();
    assert!(!String::from_utf8_lossy(&output.stdout).contains(TOKEN));

    let queries = registry.queries();
    let publications: Vec<&str> = queries
        .lines()
        .filter(|line| line.starts_with("npm publish"))
        .collect();
    assert_eq!(
        publications,
        [
            "npm publish core@2.0.0 --tag latest",
            "npm publish api@1.4.3 --tag latest"
        ]
    );
    assert_eq!(
        releases.json(),
        [
            json!({
                "tag_name": "core-v2.0.0",
                "ref": release,
                "name": "core-v2.0.0",
                "description": "### Major Changes\n\n- Drop the old API."
            }),
            json!({
                "tag_name": "api-v1.4.3",
                "ref": release,
                "name": "api-v1.4.3",
                "description": "### Patch Changes\n\n- Updated dependencies\n  - core@2.0.0"
            }),
        ]
    );
    let record = record(&output.stdout);
    assert_eq!(
        states(&record),
        [pair("core", "published"), pair("api", "published")]
    );
    assert_eq!(record["commit"], json!(release));
    assert_eq!(record["units"][1]["tag"], json!("api-v1.4.3"));
    assert_eq!(record["units"][1]["dist_tag"], json!("latest"));
    assert_eq!(
        record["units"][1]["registry"],
        json!("the npm registry the environment configures")
    );
    assert_eq!(record["tags"][1]["tag"], json!("api-v1.4.3"));
    assert_eq!(record["tags"][1]["state"], json!("created"));
}

/// `released` names the units whose release commit is HEAD, which its
/// pipeline publishes, without GitLab or a registry; a later commit
/// releases none.
#[test]
fn released_names_the_units_of_the_release_commit() {
    let (repo, _, release) = workspace();
    repo.cutwater()
        .arg("released")
        .assert()
        .success()
        .stdout("core 2.0.0 npm\napi 1.4.3 npm\n");
    let assert = repo
        .cutwater()
        .args(["released", "--json"])
        .assert()
        .success();
    assert_eq!(
        record(&assert.get_output().stdout),
        json!({
            "commit": release,
            "units": [
                {"name": "core", "version": "2.0.0", "adapter": "npm", "tag": "core-v2.0.0"},
                {"name": "api", "version": "1.4.3", "adapter": "npm", "tag": "api-v1.4.3"}
            ]
        })
    );
    repo.write("README.md", "# acme\n");
    let later = repo.commit("Document");
    repo.cutwater()
        .arg("released")
        .assert()
        .success()
        .stdout("");
    let assert = repo
        .cutwater()
        .args(["released", "--json"])
        .assert()
        .success();
    assert_eq!(
        record(&assert.get_output().stdout),
        json!({"commit": later, "units": []})
    );
}

/// `released --dotenv` writes the answer for CI beside what it prints: with
/// units under several tags the first variable alone, and none of the
/// release's when a later commit releases nothing.
#[test]
fn released_writes_whether_the_commit_releases_as_dotenv() {
    let (repo, _, _) = workspace();
    repo.cutwater()
        .args(["released", "--dotenv", "released.env"])
        .assert()
        .success()
        .stdout("core 2.0.0 npm\napi 1.4.3 npm\n");
    assert_eq!(repo.read("released.env"), "CUTWATER_RELEASED=true\n");
    repo.remove("released.env");
    repo.write("README.md", "# acme\n");
    repo.commit("Document");
    repo.cutwater()
        .args(["released", "--dotenv", "released.env"])
        .assert()
        .success()
        .stdout("");
    assert_eq!(repo.read("released.env"), "CUTWATER_RELEASED=false\n");
}

/// A commit that releases one tag, here a fixed group's, names its version
/// and tag too.
#[test]
fn released_names_the_version_and_tag_of_a_single_release_as_dotenv() {
    let (repo, _) = fixed_group();
    repo.cutwater()
        .args(["released", "--dotenv", "released.env"])
        .assert()
        .success()
        .stdout("ui 2.2.0 npm\nweb 2.2.0 npm\n");
    assert_eq!(
        repo.read("released.env"),
        "CUTWATER_RELEASED=true\nCUTWATER_RELEASED_VERSION=2.2.0\nCUTWATER_RELEASED_TAG=v2.2.0\n"
    );
}

/// The registry holds the version of an interrupted first release, as
/// `goal` refuses one it held before: the next run tags what was published.
#[test]
fn interrupted_first_release_is_tagged_by_the_next_run() {
    let repo = Repo::with(
        CONFIG,
        &[
            ("package.json", &package_json("core", "1.0.0", "")),
            ("CHANGELOG.md", "# core\n\n## 1.0.0\n\n- First.\n"),
        ],
    );
    repo.write(".cutwater/versions.toml", &released(&[("core", "1.0.0")]));
    let release = repo.commit("Release");
    let registry = Registry::new(&[("core", &["1.0.0"])]);
    let mut gitlab = GitLab::new();
    gitlab.no_tag("core-v1.0.0");
    let (create, releases) = gitlab.releases();
    publish(&repo, &gitlab, &registry).assert().success();
    create.expect(1).assert();
    assert_eq!(releases.json()[0]["tag_name"], json!("core-v1.0.0"));
    assert_eq!(releases.json()[0]["ref"], json!(release));
}

#[test]
fn retry_publishes_only_what_is_missing() {
    let (repo, _, release) = workspace();
    let registry = Registry::new(&[("core", &["1.0.0"]), ("api", &["1.4.2"])]);
    registry.fail(
        "api",
        "npm error code E500\nnpm error 500 Internal Server Error",
    );
    let mut gitlab = GitLab::new();
    gitlab.no_tag("core-v2.0.0");
    gitlab.no_tag("api-v1.4.3");
    let (create, releases) = gitlab.releases();

    publish(&repo, &gitlab, &registry)
        .assert()
        .code(2)
        .stdout(contains("Published `core` 2.0.0"))
        .stderr(contains("cannot publish `api` 1.4.3"))
        .stderr(contains("500 Internal Server Error"));
    create.expect(1).assert();
    assert_eq!(releases.json()[0]["tag_name"], json!("core-v2.0.0"));
    assert_eq!(registry.versions("core"), ["1.0.0", "2.0.0"]);

    registry.recover("api");
    let mut gitlab = GitLab::new();
    gitlab.tag("core-v2.0.0", &release, true);
    gitlab.no_tag("api-v1.4.3");
    let (create, releases) = gitlab.releases();
    publish(&repo, &gitlab, &registry)
        .assert()
        .success()
        .stdout(contains("Published `api` 1.4.3"));
    create.expect(1).assert();
    assert_eq!(releases.json()[0]["tag_name"], json!("api-v1.4.3"));
    assert_eq!(registry.versions("core"), ["1.0.0", "2.0.0"]);
    assert_eq!(registry.versions("api"), ["1.4.2", "1.4.3"]);
}

#[test]
fn dependent_of_a_failed_unit_waits() {
    let (repo, _, _) = workspace();
    let registry = Registry::new(&[("core", &["1.0.0"]), ("api", &["1.4.2"])]);
    registry.fail("core", "npm error code E500");
    let mut gitlab = GitLab::new();
    gitlab.no_tag("core-v2.0.0");
    gitlab.no_tag("api-v1.4.3");
    let writes = gitlab.no_writes();

    let assert = publish(&repo, &gitlab, &registry)
        .arg("--json")
        .assert()
        .code(2)
        .stderr(contains(
            "`api` is not published, because `core`, which it depends on, is not published",
        ));
    for mock in writes {
        mock.assert();
    }
    assert_eq!(registry.versions("api"), ["1.4.2"]);
    let record = record(&assert.get_output().stdout);
    assert_eq!(
        states(&record),
        [pair("core", "failed"), pair("api", "blocked")]
    );
    assert_eq!(record["tags"][0]["state"], json!("incomplete"));
}

/// An npm workspace whose `ui` and `web` form the fixed group `ui-kit`,
/// released as 2.1.0 and then, by the commit at HEAD, as 2.2.0 under the one
/// tag `v2.2.0`. Returns the repository and the release commit.
fn fixed_group() -> (Repo, String) {
    let repo = Repo::with(
        "[npm]\ndiscover = true\ntag = \"{unit}-v{version}\"\n\n[[group]]\nname = \"ui-kit\"\nunits = [\"ui\", \"web\"]\ntag = \"v{version}\"\n",
        &[
            (
                "package.json",
                "{\n  \"name\": \"root\",\n  \"private\": true,\n  \"workspaces\": [\"ui\", \"web\"]\n}\n",
            ),
            (
                ".cutwater/versions.toml",
                &released_as("v{version}", &[("ui", "2.1.0"), ("web", "2.1.0")]),
            ),
            ("ui/package.json", &package_json("ui", "2.1.0", "")),
            ("web/package.json", &package_json("web", "2.1.0", "")),
        ],
    );
    repo.write(
        ".cutwater/versions.toml",
        &released_as("v{version}", &[("ui", "2.2.0"), ("web", "2.2.0")]),
    );
    repo.write("ui/package.json", &package_json("ui", "2.2.0", ""));
    repo.write("web/package.json", &package_json("web", "2.2.0", ""));
    repo.write(
        "ui/CHANGELOG.md",
        "# ui\n\n## 2.2.0\n\n### Minor Changes\n\n- Add.\n",
    );
    repo.write(
        "web/CHANGELOG.md",
        "# web\n\n## 2.2.0\n\nNo changes in this release.\n",
    );
    let release = repo.commit("Release");
    (repo, release)
}

#[test]
fn fixed_group_is_tagged_once_complete() {
    let (repo, release) = fixed_group();
    let registry = Registry::new(&[("ui", &["2.1.0"]), ("web", &["2.1.0"])]);
    registry.fail("web", "npm error code E500");
    let mut gitlab = GitLab::new();
    gitlab.no_tag("v2.2.0");
    let writes = gitlab.no_writes();
    publish(&repo, &gitlab, &registry)
        .assert()
        .code(2)
        .stdout(contains("`v2.2.0` is not created"));
    for mock in writes {
        mock.assert();
    }
    assert_eq!(registry.versions("ui"), ["2.1.0", "2.2.0"]);

    registry.recover("web");
    let mut gitlab = GitLab::new();
    gitlab.no_tag("v2.2.0");
    let (create, releases) = gitlab.releases();
    publish(&repo, &gitlab, &registry)
        .assert()
        .success()
        .stdout(contains("`ui` 2.2.0 is in"));
    create.expect(1).assert();
    assert_eq!(
        releases.json(),
        [json!({
            "tag_name": "v2.2.0",
            "ref": release,
            "name": "v2.2.0",
            "description": "## ui\n\n### Minor Changes\n\n- Add.\n\n## web\n\nNo changes in this release."
        })]
    );
    assert_eq!(registry.versions("ui"), ["2.1.0", "2.2.0"]);
}

/// A merge request that edits the entry of one member and restores it in
/// the next commit leaves the manifest as it was, so `check` says nothing,
/// and the member's release commit is then the restoring one. That commit's
/// pipeline does not publish the other members, whose release commit is
/// another: their files here may be later than the release.
#[test]
fn member_of_another_release_commit_is_not_published() {
    let (repo, release) = fixed_group();
    let manifest = repo.read(".cutwater/versions.toml");
    repo.write(
        ".cutwater/versions.toml",
        &manifest.replace(
            "\"web\" = { version = \"2.2.0\", tag = \"v2.2.0\" }",
            "\"web\" = { version = \"2.2.0\", seeded = true }",
        ),
    );
    assert_ne!(repo.read(".cutwater/versions.toml"), manifest);
    repo.commit("Edit the entry");
    repo.write(".cutwater/versions.toml", &manifest);
    repo.commit("Restore the entry");
    repo.cutwater()
        .args(["check", "--base", &release])
        .assert()
        .success();

    let registry = Registry::new(&[("ui", &["2.1.0"]), ("web", &["2.1.0", "2.2.0"])]);
    let mut gitlab = GitLab::new();
    gitlab.no_tag("v2.2.0");
    let writes = gitlab.no_writes();
    publish(&repo, &gitlab, &registry)
        .assert()
        .code(1)
        .stderr(contains(format!(
            "`ui` 2.2.0 is missing from the npm registry the environment configures, but only the \
             push pipeline of its release commit {release} publishes it"
        )));
    for write in writes {
        write.assert();
    }
    assert_eq!(registry.versions("ui"), ["2.1.0"]);
}

/// A fixed group's release notes give members with the same entry one
/// section under all their names, and the others their own.
#[test]
fn fixed_group_notes_share_identical_entries() {
    let repo = Repo::with(
        "[npm]\ndiscover = true\ntag = \"{unit}-v{version}\"\n\n[[group]]\nname = \"ui-kit\"\nunits = [\"docs\", \"ui\", \"web\"]\ntag = \"v{version}\"\n",
        &[
            (
                "package.json",
                "{\n  \"name\": \"root\",\n  \"private\": true,\n  \"workspaces\": [\"docs\", \"ui\", \"web\"]\n}\n",
            ),
            (
                ".cutwater/versions.toml",
                &released_as(
                    "v{version}",
                    &[("docs", "2.1.0"), ("ui", "2.1.0"), ("web", "2.1.0")],
                ),
            ),
            ("docs/package.json", &package_json("docs", "2.1.0", "")),
            ("ui/package.json", &package_json("ui", "2.1.0", "")),
            ("web/package.json", &package_json("web", "2.1.0", "")),
        ],
    );
    repo.write(
        ".cutwater/versions.toml",
        &released_as(
            "v{version}",
            &[("docs", "2.2.0"), ("ui", "2.2.0"), ("web", "2.2.0")],
        ),
    );
    for (unit, entry) in [
        ("docs", "Document the dark theme."),
        ("ui", "Add the dark theme."),
        ("web", "Add the dark theme."),
    ] {
        repo.write(
            &format!("{unit}/package.json"),
            &package_json(unit, "2.2.0", ""),
        );
        repo.write(
            &format!("{unit}/CHANGELOG.md"),
            &format!("# {unit}\n\n## 2.2.0\n\n### Minor Changes\n\n- {entry}\n"),
        );
    }
    repo.commit("Release");
    let registry = Registry::new(&[
        ("docs", &["2.1.0"]),
        ("ui", &["2.1.0"]),
        ("web", &["2.1.0"]),
    ]);
    let mut gitlab = GitLab::new();
    gitlab.no_tag("v2.2.0");
    let (create, releases) = gitlab.releases();
    publish(&repo, &gitlab, &registry).assert().success();
    create.expect(1).assert();
    assert_eq!(
        releases.json()[0]["description"],
        json!(
            "## docs\n\n### Minor Changes\n\n- Document the dark theme.\n\n\
             ## ui, web\n\n### Minor Changes\n\n- Add the dark theme."
        )
    );
}

/// A release links each asset under its file name, so the members of a
/// fixed group may not have assets of the same name.
#[test]
fn group_assets_of_the_same_name_are_refused() {
    let repo = Repo::with(
        "[npm]\ndiscover = true\ntag = \"{unit}-v{version}\"\n\n\
         [[unit]]\nname = \"ui\"\nassets = [\"ui/dist/*.tar.gz\"]\n\n\
         [[unit]]\nname = \"web\"\nassets = [\"web/dist/*.tar.gz\"]\n\n\
         [[group]]\nname = \"kit\"\nunits = [\"ui\", \"web\"]\ntag = \"v{version}\"\n",
        &[
            (
                "package.json",
                "{\n  \"name\": \"root\",\n  \"private\": true,\n  \"workspaces\": [\"ui\", \"web\"]\n}\n",
            ),
            (
                ".cutwater/versions.toml",
                &released_as("v{version}", &[("ui", "1.0.0"), ("web", "1.0.0")]),
            ),
            ("ui/package.json", &package_json("ui", "1.0.0", "")),
            ("web/package.json", &package_json("web", "1.0.0", "")),
            ("ui/CHANGELOG.md", "# ui\n\n## 1.0.0\n\n- First.\n"),
            ("web/CHANGELOG.md", "# web\n\n## 1.0.0\n\n- First.\n"),
        ],
    );
    repo.write("ui/dist/tool.tar.gz", "ui");
    repo.write("web/dist/tool.tar.gz", "web");
    let registry = Registry::new(&[]);
    let mut gitlab = GitLab::new();
    gitlab.no_tag("v1.0.0");
    gitlab.get("/api/v4/projects/7/packages", "[]");
    let writes = gitlab.no_writes();
    publish(&repo, &gitlab, &registry)
        .assert()
        .code(1)
        .stderr(contains(
            "the release assets of `ui` and `web` are both named `tool.tar.gz`",
        ));
    for mock in writes {
        mock.assert();
    }
    assert_eq!(registry.versions("ui"), Vec::<String>::new());
}

#[test]
fn existing_tags() {
    let (repo, first, release) = workspace();
    let registry = Registry::new(&[("core", &["1.0.0", "2.0.0"]), ("api", &["1.4.2", "1.4.3"])]);
    // A tag left without its release gets it.
    let mut gitlab = GitLab::new();
    gitlab.tag("core-v2.0.0", &release, true);
    gitlab.tag("api-v1.4.3", &release, false);
    let (create, releases) = gitlab.releases();
    let assert = publish(&repo, &gitlab, &registry)
        .arg("--json")
        .assert()
        .success()
        .stderr(contains(
            "Created the release of the existing tag `api-v1.4.3`.",
        ));
    create.expect(1).assert();
    assert_eq!(
        releases.json()[0]["description"],
        json!("### Patch Changes\n\n- Updated dependencies\n  - core@2.0.0")
    );
    let record = record(&assert.get_output().stdout);
    assert_eq!(
        states(&record),
        [pair("core", "present"), pair("api", "present")]
    );
    assert!(!registry.queries().contains("npm publish"));

    // A tag on another commit is never moved.
    let mut gitlab = GitLab::new();
    gitlab.tag("core-v2.0.0", &first, false);
    gitlab.no_tag("api-v1.4.3");
    let writes = gitlab.no_writes();
    let registry = Registry::new(&[("core", &["1.0.0"]), ("api", &["1.4.2"])]);
    publish(&repo, &gitlab, &registry)
        .assert()
        .code(1)
        .stderr(contains(format!(
            "the tag `core-v2.0.0` points at {first}, but the release commit of `core` is \
             {release}"
        )));
    for mock in writes {
        mock.assert();
    }
    assert!(!registry.queries().contains("npm publish"));
}

#[test]
fn protected_tags_the_bot_may_not_create() {
    let (repo, _, release) = workspace();
    let registry = Registry::new(&[("core", &["1.0.0"]), ("api", &["1.4.2"])]);
    let bot = r#"{"id": 1, "username": "release-bot"}"#;
    let mut gitlab = GitLab::with(
        bot,
        30,
        r#"[{"name": "*-v*", "create_access_levels": [{"id": 1, "access_level": 40}]}]"#,
    );
    gitlab.no_tag("core-v2.0.0");
    gitlab.no_tag("api-v1.4.3");
    let writes = gitlab.no_writes();
    publish(&repo, &gitlab, &registry)
        .assert()
        .code(1)
        .stderr(contains(
            "the bot `release-bot`, with the access level 30 (Developer), may not create the \
             tag `core-v2.0.0`, which the protected tag `*-v*` (may be created by Maintainer or \
             higher) covers",
        ))
        .stdout(contains("Nothing was published"));
    for mock in writes {
        mock.assert();
    }
    assert!(!registry.queries().contains("npm publish"));

    // The release of an existing protected tag needs the same right.
    let mut gitlab = GitLab::with(
        bot,
        30,
        r#"[{"name": "*-v*", "create_access_levels": [{"id": 1, "access_level": 40}]}]"#,
    );
    gitlab.tag("core-v2.0.0", &release, true);
    gitlab.tag("api-v1.4.3", &release, false);
    let writes = gitlab.no_writes();
    publish(&repo, &gitlab, &registry)
        .assert()
        .code(1)
        .stderr(contains(
            "may not create the release of the tag `api-v1.4.3`, which the protected tag `*-v*`",
        ));
    for mock in writes {
        mock.assert();
    }

    // A rule naming the bot allows it.
    let mut gitlab = GitLab::with(
        bot,
        30,
        r#"[{"name": "*-v*", "create_access_levels": [{"id": 1, "access_level": 40}, {"id": 2, "access_level": 40, "user_id": 1}]}]"#,
    );
    gitlab.no_tag("core-v2.0.0");
    gitlab.no_tag("api-v1.4.3");
    let (create, _) = gitlab.releases();
    publish(&repo, &gitlab, &registry).assert().success();
    create.expect(2).assert();

    // A rule by role alone, as every tier can write, allows a bot of that
    // role.
    let mut gitlab = GitLab::with(
        bot,
        40,
        r#"[{"name": "*-v*", "create_access_levels": [{"id": 1, "access_level": 40}]}]"#,
    );
    gitlab.tag("core-v2.0.0", &release, true);
    gitlab.no_tag("api-v1.4.3");
    let (create, _) = gitlab.releases();
    publish(&repo, &gitlab, &registry).assert().success();
    create.expect(1).assert();

    // A rule naming the bot needs it to be a project member, even as an
    // instance administrator.
    let mut gitlab = GitLab::with(
        r#"{"id": 1, "username": "release-bot", "is_admin": true}"#,
        0,
        r#"[{"name": "*-v*", "create_access_levels": [{"id": 2, "access_level": 40, "user_id": 1}]}]"#,
    );
    gitlab.no_tag("core-v2.0.0");
    gitlab.no_tag("api-v1.4.3");
    let writes = gitlab.no_writes();
    publish(&repo, &gitlab, &registry)
        .assert()
        .code(1)
        .stderr(contains("may not create the tag `core-v2.0.0`"));
    for mock in writes {
        mock.assert();
    }
}

#[test]
fn bot_below_developer_publishes_nothing() {
    let (repo, _, _) = workspace();
    let registry = Registry::new(&[("core", &["1.0.0"]), ("api", &["1.4.2"])]);
    let mut gitlab = GitLab::with(r#"{"id": 1, "username": "release-bot"}"#, 20, "[]");
    gitlab.no_tag("core-v2.0.0");
    gitlab.no_tag("api-v1.4.3");
    let writes = gitlab.no_writes();
    publish(&repo, &gitlab, &registry)
        .assert()
        .code(1)
        .stderr(contains("has the access level 20 (Reporter)"));
    for mock in writes {
        mock.assert();
    }
}

#[test]
fn later_pipelines_publish_nothing() {
    let (repo, _, release) = workspace();
    repo.write("README.md", "later\n");
    repo.commit("A later merge request");

    // The release pipeline failed to publish `api`.
    let registry = Registry::new(&[("core", &["1.0.0", "2.0.0"]), ("api", &["1.4.2"])]);
    let mut gitlab = GitLab::new();
    gitlab.tag("core-v2.0.0", &release, true);
    gitlab.no_tag("api-v1.4.3");
    gitlab.pipeline(&release, "failed");
    let writes = gitlab.no_writes();
    publish(&repo, &gitlab, &registry)
        .assert()
        .code(1)
        .stderr(contains(format!(
            "`api` 1.4.3 is missing from the npm registry the environment configures, although \
             the push pipeline of its release commit {release} finished; retry the `publish` job of \
             pipeline #41 of that commit: https://gitlab.example/acme/p/-/pipelines/41"
        )));
    for mock in writes {
        mock.assert();
    }
    let queries = registry.queries();
    assert!(!queries.contains("npm publish"), "{queries}");
    // The tag and its release prove `core`.
    assert!(!queries.contains("npm view core"), "{queries}");

    // The release pipeline still runs.
    let mut gitlab = GitLab::new();
    gitlab.tag("core-v2.0.0", &release, true);
    gitlab.no_tag("api-v1.4.3");
    gitlab.pipeline(&release, "running");
    publish(&repo, &gitlab, &registry)
        .assert()
        .success()
        .stderr(contains(format!(
            "warning: `api` 1.4.3 is not yet in the npm registry the environment configures; \
             the push pipeline of its release commit {release} still runs"
        )));

    // Published, but not tagged.
    let registry = Registry::new(&[("core", &["1.0.0", "2.0.0"]), ("api", &["1.4.2", "1.4.3"])]);
    let mut gitlab = GitLab::new();
    gitlab.tag("core-v2.0.0", &release, true);
    gitlab.no_tag("api-v1.4.3");
    gitlab.pipeline(&release, "failed");
    let writes = gitlab.no_writes();
    publish(&repo, &gitlab, &registry)
        .assert()
        .success()
        .stderr(contains(format!(
            "warning: `api` 1.4.3 is published, but its release commit {release} has no tag \
             `api-v1.4.3` with a release yet; retry the `publish` job of pipeline #41"
        )));
    for mock in writes {
        mock.assert();
    }
}

/// A pipeline of the release commit other than its push pipeline, as a
/// nightly one or one started by hand, does what a later commit's does: it
/// publishes, uploads and tags nothing, and says which pipeline to repair.
#[test]
fn other_pipelines_of_the_release_commit_publish_nothing() {
    let (repo, _, release) = workspace();
    for source in ["schedule", "web", "api", "trigger", "parent_pipeline"] {
        // The push pipeline failed before it published anything.
        let registry = Registry::new(&[("core", &["1.0.0"]), ("api", &["1.4.2"])]);
        let mut gitlab = GitLab::new();
        gitlab.no_tag("core-v2.0.0");
        gitlab.no_tag("api-v1.4.3");
        gitlab.pipeline(&release, "failed");
        let writes = gitlab.no_writes();
        let assert = publish(&repo, &gitlab, &registry)
            .arg("--json")
            .env("CI_PIPELINE_SOURCE", source)
            .assert()
            .code(1)
            .stderr(contains(format!("this is a `{source}` pipeline of `main`")))
            .stderr(contains(format!(
                "`api` 1.4.3 is missing from the npm registry the environment configures, \
                 although the push pipeline of its release commit {release} finished; retry the \
                 `publish` job of pipeline #41 of that commit: \
                 https://gitlab.example/acme/p/-/pipelines/41"
            )));
        for mock in writes {
            mock.assert();
        }
        assert_eq!(
            states(&record(&assert.get_output().stdout)),
            [pair("core", "missing"), pair("api", "missing")]
        );
        let queries = registry.queries();
        assert!(!queries.contains("npm publish"), "{source}: {queries}");
    }

    // The push pipeline still runs, and publishes the rest.
    let registry = Registry::new(&[("core", &["1.0.0", "2.0.0"]), ("api", &["1.4.2"])]);
    let mut gitlab = GitLab::new();
    gitlab.tag("core-v2.0.0", &release, true);
    gitlab.no_tag("api-v1.4.3");
    gitlab.pipeline(&release, "running");
    let writes = gitlab.no_writes();
    publish(&repo, &gitlab, &registry)
        .env("CI_PIPELINE_SOURCE", "schedule")
        .assert()
        .success()
        .stderr(contains(format!(
            "the push pipeline of its release commit {release} still runs and publishes it"
        )));
    for mock in writes {
        mock.assert();
    }
    assert!(!registry.queries().contains("npm publish"));

    // The push pipeline released everything.
    let mut gitlab = GitLab::new();
    gitlab.tag("core-v2.0.0", &release, true);
    gitlab.tag("api-v1.4.3", &release, true);
    let writes = gitlab.no_writes();
    publish(&repo, &gitlab, &registry)
        .env("CI_PIPELINE_SOURCE", "schedule")
        .assert()
        .success();
    for mock in writes {
        mock.assert();
    }
}

/// `released` follows the rule of `publish`: in GitLab CI it names the
/// units in the push pipeline of the default branch alone.
#[test]
fn released_names_nothing_in_a_pipeline_that_publishes_nothing() {
    let (repo, _, release) = workspace();
    let released = |source: &str, branch: Option<&str>| {
        let mut command = repo.cutwater();
        command
            .args(["released", "--json", "--dotenv", "released.env"])
            .envs(repo.push_pipeline())
            .env("CI_PIPELINE_SOURCE", source);
        match branch {
            Some(branch) => command.env("CI_COMMIT_BRANCH", branch),
            None => command.env_remove("CI_COMMIT_BRANCH"),
        };
        let assert = command.assert().success();
        let output = assert.get_output();
        (
            record(&output.stdout),
            repo.read("released.env"),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    };
    let (record, dotenv, stderr) = released("push", Some("main"));
    assert_eq!(record["units"].as_array().unwrap().len(), 2);
    assert_eq!(dotenv, "CUTWATER_RELEASED=true\n");
    assert_eq!(stderr, "");
    for (source, branch, pipeline) in [
        ("schedule", Some("main"), "a `schedule` pipeline of `main`"),
        ("web", Some("main"), "a `web` pipeline of `main`"),
        ("push", Some("feature"), "a `push` pipeline of `feature`"),
        (
            "merge_request_event",
            None,
            "a `merge_request_event` pipeline",
        ),
    ] {
        let (record, dotenv, stderr) = released(source, branch);
        assert_eq!(record, json!({"commit": release, "units": []}), "{source}");
        assert_eq!(dotenv, "CUTWATER_RELEASED=false\n", "{source}");
        assert!(stderr.contains(&format!("this is {pipeline}")), "{stderr}");
    }
}

/// What a message says to do where no pipeline can publish `unit`.
fn next_releases(unit: &str) -> String {
    format!(
        "add a changeset for `{unit}` and for every unpublished unit released since that depends \
         on it, directly or not, whose next releases take the place of these"
    )
}

/// GitLab keeps a push pipeline without jobs where it skipped the commit's
/// pipeline, as after `[skip ci]`, or could not read its configuration:
/// there is no job to run again, so only a next release helps.
#[test]
fn push_pipeline_without_jobs_is_not_the_one_to_repair() {
    let (repo, _, release) = workspace();
    repo.write("README.md", "later\n");
    repo.commit("A later merge request");
    let registry = Registry::new(&[("core", &["1.0.0"]), ("api", &["1.4.2"])]);
    for status in ["skipped", "failed"] {
        let mut gitlab = GitLab::new();
        gitlab.no_tag("core-v2.0.0");
        gitlab.no_tag("api-v1.4.3");
        gitlab.pipeline_with_jobs(&release, status, "[]");
        publish(&repo, &gitlab, &registry)
            .assert()
            .code(1)
            .stderr(contains(format!(
                "`api` 1.4.3 is missing from the npm registry the environment configures, and only \
                 the push pipeline of its release commit {release} publishes it; GitLab has no \
                 push pipeline with a job of that commit; {}",
                next_releases("api")
            )))
            .stderr(contains("retry the `publish` job").not())
            .stderr(contains("finished").not());
    }

    // GitLab calls a pipeline skipped also where all its jobs wait to be
    // started by hand.
    let mut gitlab = GitLab::new();
    gitlab.no_tag("core-v2.0.0");
    gitlab.no_tag("api-v1.4.3");
    gitlab.pipeline(&release, "skipped");
    publish(&repo, &gitlab, &registry)
        .assert()
        .code(1)
        .stderr(contains("retry the `publish` job of pipeline #41"));
}

/// `core` was released by a commit without a push pipeline, and `api`, which
/// depends on it, by a later commit, whose pipeline waits for that `core` for
/// ever: the messages say to release both again, and doing so ends in a
/// pipeline that passes.
#[test]
fn units_that_wait_for_a_release_no_pipeline_makes_need_a_release_too() {
    let (repo, _, _) = workspace();
    let release = |core: &str, api: &str| {
        repo.write(
            ".cutwater/versions.toml",
            &released(&[("api", api), ("core", core)]),
        );
        for (unit, version, dependency) in
            [("core", core, ""), ("api", api, "\"core\": \"^2.0.0\"")]
        {
            repo.write(
                &format!("packages/{unit}/package.json"),
                &package_json(unit, version, dependency),
            );
            repo.write(
                &format!("packages/{unit}/CHANGELOG.md"),
                &format!("# {unit}\n\n## {version}\n\n- Changed.\n"),
            );
        }
        repo.commit("Release")
    };
    let core_release = release("2.1.0", "1.4.3");
    let api_release = release("2.1.0", "1.4.4");
    let registry = Registry::new(&[("core", &["2.0.0"]), ("api", &["1.4.3"])]);
    let core_message = format!(
        "`core` 2.1.0 is missing from the npm registry the environment configures, and only the \
         push pipeline of its release commit {core_release} publishes it; GitLab has no push \
         pipeline with a job of that commit; {}",
        next_releases("core")
    );

    // The pipeline that released `api`.
    let mut gitlab = GitLab::new();
    gitlab.no_tag("core-v2.1.0");
    gitlab.no_tag("api-v1.4.4");
    gitlab.no_pipeline(&core_release);
    let assert = publish(&repo, &gitlab, &registry)
        .arg("--json")
        .assert()
        .code(2)
        .stderr(contains(core_message.as_str()))
        .stderr(contains(format!(
            "`api` is not published, because `core` 2.1.0, which it depends on, is missing from \
             its registry; retry this job once the push pipeline of its release commit \
             {core_release} published it, or, where that pipeline cannot, {}",
            next_releases("core")
        )));
    assert_eq!(
        states(&record(&assert.get_output().stdout)),
        [pair("core", "missing"), pair("api", "blocked")]
    );

    // A later commit's pipeline.
    repo.write("README.md", "later\n");
    repo.commit("A later merge request");
    let mut gitlab = GitLab::new();
    gitlab.no_tag("core-v2.1.0");
    gitlab.no_tag("api-v1.4.4");
    gitlab.no_pipeline(&core_release);
    gitlab.pipeline(&api_release, "failed");
    publish(&repo, &gitlab, &registry)
        .assert()
        .code(1)
        .stderr(contains(core_message.as_str()));

    // Both were released again.
    let last = release("2.2.0", "1.5.0");
    let mut gitlab = GitLab::new();
    gitlab.no_tag("core-v2.2.0");
    gitlab.no_tag("api-v1.5.0");
    let (create, releases) = gitlab.releases();
    publish(&repo, &gitlab, &registry).assert().success();
    create.expect(2).assert();
    for created in releases.json() {
        assert_eq!(created["ref"], json!(last));
    }
}

/// A fixed group is tagged once every member is published, so where the
/// release commit of a missing one has no push pipeline, that of another,
/// which a later edit of its entry made, completes nothing either.
#[test]
fn group_with_a_member_no_pipeline_can_publish_needs_a_release() {
    let (repo, ui_release) = fixed_group();
    let manifest = repo.read(".cutwater/versions.toml");
    let edited = manifest.replace(
        "\"web\" = { version = \"2.2.0\", tag = \"v2.2.0\" }",
        "\"web\" = { version = \"2.2.0\", seeded = true }",
    );
    assert_ne!(edited, manifest);
    repo.write(".cutwater/versions.toml", &edited);
    repo.commit("Edit the entry");
    repo.write(".cutwater/versions.toml", &manifest);
    let web_release = repo.commit("Restore the entry");
    repo.write("README.md", "later\n");
    repo.commit("A later merge request");

    let registry = Registry::new(&[("ui", &["2.1.0"]), ("web", &["2.1.0", "2.2.0"])]);
    let mut gitlab = GitLab::new();
    gitlab.no_tag("v2.2.0");
    gitlab.no_pipeline(&ui_release);
    gitlab.pipeline(&web_release, "failed");
    publish(&repo, &gitlab, &registry)
        .assert()
        .code(1)
        .stderr(contains(format!(
            "`web` 2.2.0 is published, but its release commit {web_release} has no tag `v2.2.0` \
             with a release yet; no pipeline can complete the release `v2.2.0`; {}",
            next_releases("ui")
        )))
        .stderr(contains(format!(
            "only the push pipeline of its release commit {ui_release} publishes it; GitLab has \
             no push pipeline with a job of that commit; {}",
            next_releases("ui")
        )))
        .stderr(contains("retry the `publish` job").not());
}

/// A job that checks out a release commit in the push pipeline of another
/// commit does not release it: that pipeline built none of its files.
#[test]
fn push_pipeline_of_another_commit_does_not_release_the_checked_out_one() {
    let (repo, _, release) = workspace();
    let other = "0123456789abcdef0123456789abcdef01234567";
    let registry = Registry::new(&[("core", &["1.0.0"]), ("api", &["1.4.2"])]);
    let mut gitlab = GitLab::new();
    gitlab.no_tag("core-v2.0.0");
    gitlab.no_tag("api-v1.4.3");
    gitlab.pipeline(&release, "failed");
    let writes = gitlab.no_writes();
    publish(&repo, &gitlab, &registry)
        .env("CI_COMMIT_SHA", other)
        .assert()
        .code(1)
        .stdout(contains(format!(
            "this is the push pipeline of {other}, while {release} is checked out"
        )))
        .stderr(contains("retry the `publish` job of pipeline #41"));
    for mock in writes {
        mock.assert();
    }
    assert!(!registry.queries().contains("npm publish"));

    repo.cutwater()
        .arg("released")
        .envs(repo.push_pipeline())
        .env("CI_COMMIT_SHA", other)
        .assert()
        .success()
        .stdout("")
        .stderr(contains(format!("the push pipeline of {other}")));
}

#[test]
fn seeded_versions_need_neither_registry_nor_gitlab() {
    let repo = Repo::with(
        CONFIG,
        &[
            ("package.json", &package_json("api", "1.4.2", "")),
            (
                ".cutwater/versions.toml",
                "[units]\napi = { version = \"1.4.2\", seeded = true }\n",
            ),
        ],
    );
    let registry = Registry::new(&[]);
    repo.cutwater()
        .arg("publish")
        .env("PATH", registry.path())
        .assert()
        .success()
        .stdout(contains("No unit has a released version to publish."));
    assert_eq!(registry.queries(), "");
}

#[test]
fn dry_run_writes_nothing() {
    let (repo, _, release) = workspace();
    let registry = Registry::new(&[("core", &["1.0.0"]), ("api", &["1.4.2"])]);
    let mut gitlab = GitLab::new();
    gitlab.no_tag("core-v2.0.0");
    gitlab.no_tag("api-v1.4.3");
    let writes = gitlab.no_writes();
    let assert = publish(&repo, &gitlab, &registry)
        .args(["--dry-run", "--json"])
        .assert()
        .success()
        .stderr(contains("Would publish `core` 2.0.0"))
        .stderr(contains("Would publish `api` 1.4.3"))
        .stderr(contains(format!(
            "Would tag {release} as `api-v1.4.3` and create its release."
        )));
    for mock in writes {
        mock.assert();
    }
    assert!(!registry.queries().contains("npm publish"));
    let record = record(&assert.get_output().stdout);
    assert_eq!(record["dry_run"], json!(true));
    assert_eq!(
        states(&record),
        [pair("core", "would-publish"), pair("api", "would-publish")]
    );
    assert_eq!(record["tags"][0]["state"], json!("would-create"));
}

#[test]
fn maintenance_release_is_superseded_and_prerelease_takes_its_label() {
    let (repo, _, _) = workspace();
    repo.write(
        ".cutwater/versions.toml",
        &released(&[("api", "1.4.4"), ("core", "2.0.0-beta.0")]),
    );
    repo.write(
        "packages/core/package.json",
        &package_json("core", "2.0.0-beta.0", ""),
    );
    repo.write(
        "packages/api/package.json",
        &package_json("api", "1.4.4", "\"core\": \"^2.0.0-beta.0\""),
    );
    repo.write(
        "packages/api/CHANGELOG.md",
        "# api\n\n## 1.4.4\n\n### Patch Changes\n\n- Fix.\n",
    );
    repo.write(
        "packages/core/CHANGELOG.md",
        "# core\n\n## 2.0.0-beta.0\n\n### Major Changes\n\n- Drop the old API.\n",
    );
    repo.commit("Prerelease");
    let registry = Registry::new(&[("core", &["1.0.0"]), ("api", &["1.4.2", "2.0.0"])]);
    registry.latest("api", "2.0.0");
    let mut gitlab = GitLab::new();
    gitlab.no_tag("core-v2.0.0-beta.0");
    gitlab.no_tag("api-v1.4.4");
    let (create, _) = gitlab.releases();
    publish(&repo, &gitlab, &registry).assert().success();
    create.expect(2).assert();
    let queries = registry.queries();
    let publications: Vec<&str> = queries
        .lines()
        .filter(|line| line.starts_with("npm publish"))
        .collect();
    assert_eq!(
        publications,
        [
            "npm publish core@2.0.0-beta.0 --tag beta",
            "npm publish api@1.4.4 --tag superseded"
        ]
    );
}

/// A push pipeline of the release commit that has no assets, as when their
/// artifacts expired before its jobs ran again, publishes nothing while the
/// release is unpublished, and passes once its tag and Release prove it
/// published.
#[test]
fn release_assets_missing_from_a_pipeline() {
    let repo = Repo::with(
        "[npm]\ndiscover = true\ntag = \"v{version}\"\n\n[[unit]]\nname = \"@acme/cli\"\nassets = [\"dist/*.tar.gz\"]\n",
        &[
            ("package.json", &package_json("@acme/cli", "1.0.0", "")),
            (
                ".cutwater/versions.toml",
                &released_as("v{version}", &[("@acme/cli", "1.0.0")]),
            ),
            (
                "CHANGELOG.md",
                "# @acme/cli\n\n## 1.0.0\n\n### Major Changes\n\n- First.\n",
            ),
        ],
    );
    let release = repo.git(&["rev-parse", "HEAD"]);
    let registry = Registry::new(&[]);
    let mut gitlab = GitLab::new();
    gitlab.no_tag("v1.0.0");
    let writes = gitlab.no_writes();
    publish(&repo, &gitlab, &registry)
        .assert()
        .code(1)
        .stderr(contains(
            "the asset pattern `dist/*.tar.gz` of unit `@acme/cli` matches no file",
        ));
    for mock in writes {
        mock.assert();
    }
    assert_eq!(registry.versions("@acme/cli"), Vec::<String>::new());

    // The tag with its Release is proof enough: neither the registry nor
    // the missing files are asked for.
    let queries = registry.queries();
    let mut gitlab = GitLab::new();
    gitlab.tag("v1.0.0", &release, true);
    let writes = gitlab.no_writes();
    publish(&repo, &gitlab, &registry).assert().success();
    for mock in writes {
        mock.assert();
    }
    assert_eq!(registry.queries(), queries);
}

#[test]
fn release_assets() {
    let repo = Repo::with(
        "[npm]\ndiscover = true\ntag = \"v{version}\"\n\n[[unit]]\nname = \"@acme/cli\"\nassets = [\"dist/*.tar.gz\"]\n",
        &[
            ("package.json", &package_json("@acme/cli", "1.0.0", "")),
            (
                ".cutwater/versions.toml",
                &released_as("v{version}", &[("@acme/cli", "1.0.0")]),
            ),
            (
                "CHANGELOG.md",
                "# @acme/cli\n\n## 1.0.0\n\n### Major Changes\n\n- First.\n",
            ),
        ],
    );
    let release = repo.git(&["rev-parse", "HEAD"]);
    repo.write("dist/cli-linux.tar.gz", "linux");
    repo.write("dist/cli-macos.tar.gz", "macos");
    repo.write("dist/notes.txt", "not an asset");
    let registry = Registry::new(&[("@acme/cli", &["1.0.0"])]);
    let packages = "/api/v4/projects/7/packages";

    // A file of the same name with another checksum.
    let mut gitlab = GitLab::new();
    gitlab.no_tag("v1.0.0");
    gitlab.get(
        packages,
        r#"[{"id": 3, "name": "-acme-cli", "version": "1.0.0"}]"#,
    );
    gitlab.get(
        "/api/v4/projects/7/packages/3/package_files",
        r#"[{"file_name": "cli-linux.tar.gz", "file_sha256": "0000"}]"#,
    );
    let writes = gitlab.no_writes();
    publish(&repo, &gitlab, &registry)
        .assert()
        .code(1)
        .stderr(contains(
            "the generic package `-acme-cli` 1.0.0 holds `cli-linux.tar.gz` with the checksum \
             0000, but dist/cli-linux.tar.gz has",
        ));
    for mock in writes {
        mock.assert();
    }

    // One file uploaded before, with the same checksum.
    let linux = cutwater::assets::sha256(b"linux");
    let mut gitlab = GitLab::new();
    gitlab.no_tag("v1.0.0");
    gitlab.get(
        packages,
        r#"[{"id": 3, "name": "-acme-cli", "version": "1.0.0"}]"#,
    );
    gitlab.get(
        "/api/v4/projects/7/packages/3/package_files",
        &format!(r#"[{{"file_name": "cli-linux.tar.gz", "file_sha256": "{linux}"}}]"#),
    );
    let (upload, uploads) = gitlab.capture(
        "PUT",
        "/api/v4/projects/7/packages/generic/-acme-cli/1.0.0/cli-macos.tar.gz",
    );
    let (_, sums) = gitlab.capture(
        "PUT",
        "/api/v4/projects/7/packages/generic/-acme-cli/1.0.0/SHA256SUMS",
    );
    let (create, releases) = gitlab.releases();
    let assert = publish(&repo, &gitlab, &registry)
        .arg("--json")
        .assert()
        .success();
    upload.expect(1).assert();
    assert_eq!(uploads.raw(), [b"macos".to_vec()]);
    let macos = cutwater::assets::sha256(b"macos");
    assert_eq!(
        sums.raw(),
        [format!("{linux}  cli-linux.tar.gz\n{macos}  cli-macos.tar.gz\n").into_bytes()]
    );
    create.expect(1).assert();
    let url = |file: &str| {
        format!(
            "{}/api/v4/projects/7/packages/generic/-acme-cli/1.0.0/{file}",
            gitlab.url()
        )
    };
    assert_eq!(
        releases.json()[0]["assets"],
        json!({"links": [
            {"name": "cli-linux.tar.gz", "url": url("cli-linux.tar.gz"),
             "direct_asset_path": "/cli-linux.tar.gz", "link_type": "package"},
            {"name": "cli-macos.tar.gz", "url": url("cli-macos.tar.gz"),
             "direct_asset_path": "/cli-macos.tar.gz", "link_type": "package"},
            {"name": "SHA256SUMS", "url": url("SHA256SUMS"),
             "direct_asset_path": "/SHA256SUMS", "link_type": "package"},
        ]})
    );
    assert_eq!(releases.json()[0]["ref"], json!(release));
    let record = record(&assert.get_output().stdout);
    let assets: Vec<(String, String)> = record["assets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|asset| {
            (
                asset["file"].as_str().unwrap().to_string(),
                asset["state"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    assert_eq!(
        assets,
        [
            pair("cli-linux.tar.gz", "present"),
            pair("cli-macos.tar.gz", "uploaded"),
            pair("SHA256SUMS", "uploaded")
        ]
    );
    assert_eq!(states(&record), [pair("@acme/cli", "present")]);
}

#[test]
fn cargo_crate() {
    let repo = Repo::with(
        "[cargo]\ndiscover = true\ntag = \"v{version}\"\n",
        &[
            (
                "Cargo.toml",
                "[package]\nname = \"tool\"\nversion = \"0.2.0\"\nedition = \"2021\"\n",
            ),
            ("src/lib.rs", ""),
            (
                ".cutwater/versions.toml",
                &released_as("v{version}", &[("tool", "0.2.0")]),
            ),
            (
                "CHANGELOG.md",
                "# tool\n\n## 0.2.0\n\n### Minor Changes\n\n- Add.\n",
            ),
        ],
    );
    repo.run("cargo", &["generate-lockfile", "--offline"]);
    repo.git(&["add", "Cargo.lock"]);
    repo.git(&["commit", "--quiet", "--amend", "--no-edit"]);
    let registry = Registry::new(&[("tool", &["0.1.0"])]);
    let mut gitlab = GitLab::new();
    gitlab.no_tag("v0.2.0");
    let (create, _) = gitlab.releases();
    publish(&repo, &gitlab, &registry)
        .env("CARGO_REGISTRY_TOKEN", "cio-crates-io")
        .env("CARGO_REGISTRIES_ACME_TOKEN", "acme-registry")
        .assert()
        .success()
        .stdout(contains(
            "Published `tool` 0.2.0 to the default Cargo registry.",
        ));
    create.expect(1).assert();
    let sightings = registry.token_sightings();
    for token in ["CARGO_REGISTRY_TOKEN", "CARGO_REGISTRIES_ACME_TOKEN"] {
        assert!(
            sightings.contains(&format!("cargo publish {token}")),
            "{sightings}"
        );
    }
    assert!(
        registry
            .queries()
            .contains("cargo publish tool@0.2.0 --locked --package tool"),
        "{}",
        registry.queries()
    );
}

#[test]
fn missing_tool_is_named_before_anything_is_published() {
    let (repo, _, _) = workspace();
    repo.write("pnpm-workspace.yaml", "packages:\n  - packages/*\n");
    repo.git(&["add", "pnpm-workspace.yaml"]);
    repo.git(&["commit", "--quiet", "--amend", "--no-edit"]);
    let registry = Registry::new(&[("core", &["1.0.0"]), ("api", &["1.4.2"])]);
    let mut gitlab = GitLab::new();
    gitlab.no_tag("core-v2.0.0");
    gitlab.no_tag("api-v1.4.3");
    let writes = gitlab.no_writes();
    // The stand-ins, git and the system's tools, but no pnpm.
    let git = which::which("git").unwrap();
    let path = std::env::join_paths(
        std::env::split_paths(&registry.path())
            .take(1)
            .chain([git.parent().unwrap().to_path_buf()])
            .chain(["/usr/bin".into(), "/bin".into()]),
    )
    .unwrap();
    assert!(which::which_in("pnpm", Some(&path), ".").is_err());
    publish(&repo, &gitlab, &registry)
        .env("PATH", path)
        .assert()
        .code(2)
        .stderr(contains(
            "publishing the npm units needs pnpm, which is not on the PATH",
        ));
    for mock in writes {
        mock.assert();
    }
}

#[test]
fn own_release_goes_ahead_of_an_earlier_missing_one() {
    let (repo, _, first_release) = workspace();
    repo.write(
        ".cutwater/versions.toml",
        &released(&[("api", "1.4.3"), ("core", "2.0.1")]),
    );
    repo.write(
        "packages/core/package.json",
        &package_json("core", "2.0.1", ""),
    );
    repo.write(
        "packages/core/CHANGELOG.md",
        "# core\n\n## 2.0.1\n\n### Patch Changes\n\n- Fix.\n\n## 2.0.0\n\n- Drop.\n",
    );
    let release = repo.commit("Release core");
    let registry = Registry::new(&[("core", &["1.0.0", "2.0.0"]), ("api", &["1.4.2"])]);
    let mut gitlab = GitLab::new();
    gitlab.no_tag("core-v2.0.1");
    gitlab.no_tag("api-v1.4.3");
    gitlab.pipeline(&first_release, "failed");
    let (create, releases) = gitlab.releases();
    let assert = publish(&repo, &gitlab, &registry)
        .arg("--json")
        .assert()
        .code(1)
        .stderr(contains("`api` 1.4.3 is missing"));
    create.expect(1).assert();
    assert_eq!(releases.json()[0]["tag_name"], json!("core-v2.0.1"));
    assert_eq!(releases.json()[0]["ref"], json!(release));
    let record = record(&assert.get_output().stdout);
    assert_eq!(
        states(&record),
        [pair("core", "published"), pair("api", "missing")]
    );
}

#[test]
fn scoped_tags_with_their_release_prove_publication() {
    let repo = Repo::with(
        "[npm]\ndiscover = true\ntag = \"{unit}@{version}\"\n",
        &[
            ("package.json", &package_json("@acme/core", "2.0.0", "")),
            (
                ".cutwater/versions.toml",
                &released_as("{unit}@{version}", &[("@acme/core", "2.0.0")]),
            ),
            ("CHANGELOG.md", "# @acme/core\n\n## 2.0.0\n\n- Core.\n"),
        ],
    );
    let release = repo.git(&["rev-parse", "HEAD"]);
    let registry = Registry::new(&[]);

    // A retry in the release commit's pipeline after the run that tagged it.
    let mut gitlab = GitLab::new();
    gitlab.tag("@acme/core@2.0.0", &release, true);
    let writes = gitlab.no_writes();
    publish(&repo, &gitlab, &registry)
        .assert()
        .success()
        .stdout(contains(
            "Everything this commit releases is published and tagged.",
        ));
    for mock in writes {
        mock.assert();
    }

    // A later pipeline asks no registry.
    repo.write("README.md", "later\n");
    repo.commit("A later merge request");
    let mut gitlab = GitLab::new();
    gitlab.tag("@acme/core@2.0.0", &release, true);
    let writes = gitlab.no_writes();
    publish(&repo, &gitlab, &registry)
        .assert()
        .success()
        .stderr(contains("warning").not());
    for mock in writes {
        mock.assert();
    }
    assert_eq!(registry.queries(), "");
}

#[test]
fn dependent_waits_for_a_missing_earlier_release() {
    let (repo, _, first_release) = workspace();
    repo.write(
        ".cutwater/versions.toml",
        &released(&[("api", "1.4.4"), ("core", "2.0.0")]),
    );
    repo.write(
        "packages/api/package.json",
        &package_json("api", "1.4.4", "\"core\": \"^2.0.0\""),
    );
    repo.write(
        "packages/api/CHANGELOG.md",
        "# api\n\n## 1.4.4\n\n### Patch Changes\n\n- Fix.\n",
    );
    repo.commit("Release api");
    let registry = Registry::new(&[("core", &["1.0.0"]), ("api", &["1.4.2", "1.4.3"])]);
    for (status, dry_run) in [("failed", false), ("running", false), ("running", true)] {
        let mut gitlab = GitLab::new();
        gitlab.no_tag("core-v2.0.0");
        gitlab.no_tag("api-v1.4.4");
        gitlab.pipeline(&first_release, status);
        let writes = gitlab.no_writes();
        let mut command = publish(&repo, &gitlab, &registry);
        if dry_run {
            command.arg("--dry-run");
        }
        let assert = command
            .arg("--json")
            .assert()
            .code(2)
            .stderr(contains("Would publish `api`").not())
            .stderr(contains(format!(
                "`api` is not published, because `core` 2.0.0, which it depends on, is missing \
                 from its registry; retry this job once the push pipeline of its release commit \
                 {first_release} published it, or, where that pipeline cannot, {}",
                next_releases("core")
            )))
            // Running this job again alone does not complete the release.
            .stderr(contains(format!(
                "the release of this commit is incomplete, and `api-v1.4.4` got no tag and no \
                 release: `api` 1.4.4 was not published, as it waits for the earlier release \
                 `core` 2.0.0, which only the push pipeline of its release commit {first_release} \
                 publishes; once the pipelines of those release commits published the earlier \
                 releases, run the job again"
            )));
        for mock in writes {
            mock.assert();
        }
        assert!(!registry.queries().contains("npm publish"), "{status}");
        let record = record(&assert.get_output().stdout);
        assert_eq!(
            states(&record),
            [pair("core", "missing"), pair("api", "blocked")],
            "{status}"
        );
        assert_eq!(record["tags"][0]["state"], json!("incomplete"), "{status}");
    }
}

#[test]
fn adapter_failure_fails_only_its_unit() {
    let (repo, _, _) = workspace();
    let registry = Registry::new(&[("core", &["1.0.0"]), ("api", &["1.4.2"])]);
    // Publishing `api` cannot even read its package once `core` is out.
    registry.after_publishing("core", "rm packages/api/package.json");
    let mut gitlab = GitLab::new();
    gitlab.no_tag("core-v2.0.0");
    gitlab.no_tag("api-v1.4.3");
    let (create, releases) = gitlab.releases();
    let assert = publish(&repo, &gitlab, &registry)
        .arg("--json")
        .assert()
        .code(2)
        .stderr(contains(
            "cannot publish `api` 1.4.3: packages/api/package.json",
        ));
    create.expect(1).assert();
    assert_eq!(releases.json()[0]["tag_name"], json!("core-v2.0.0"));
    let record = record(&assert.get_output().stdout);
    assert_eq!(
        states(&record),
        [pair("core", "published"), pair("api", "failed")]
    );
    assert_eq!(record["tags"][0]["state"], json!("created"));
    assert_eq!(record["tags"][1]["state"], json!("incomplete"));
}

/// The registries would take the packages, and GitLab no tag.
#[test]
fn a_token_that_only_reads_publishes_nothing() {
    let (repo, _, _) = workspace();
    let registry = Registry::new(&[("core", &["1.0.0"]), ("api", &["1.4.2"])]);
    let mut gitlab = GitLab::new();
    gitlab.no_tag("core-v2.0.0");
    gitlab.no_tag("api-v1.4.3");
    gitlab.scopes(r#"["read_api"]"#);
    let writes = gitlab.no_writes();
    publish(&repo, &gitlab, &registry)
        .assert()
        .code(1)
        .stderr(contains("read_api").and(contains("needs the scope `api`")));
    for mock in writes {
        mock.assert();
    }
    assert!(!registry.queries().contains("npm publish"));
}

#[test]
fn group_rules_need_a_project_shared_with_the_group() {
    let (repo, _, _) = workspace();
    let bot = r#"{"id": 1, "username": "release-bot"}"#;
    let protected = r#"[{"name": "*-v*", "create_access_levels": [
        {"id": 1, "access_level": 40}, {"id": 2, "access_level": 40, "group_id": 40}]}]"#;
    let shares = |groups: &str| format!(r#"{{"id": 7, "shared_with_groups": [{groups}]}}"#);
    let shared = r#"{"group_id": 40, "group_name": "Release", "group_full_path": "acme/release", "group_access_level": 30}"#;
    let member = r#"{"id": 1, "username": "release-bot", "access_level": 30}"#;
    let cases = [
        // The bot is a member of the group, but the project is not shared
        // with it, as with the group that owns the project.
        (
            shares(""),
            Some(member),
            1,
            "may not create the tag `core-v2.0.0`",
        ),
        // Shared, but the bot is a member only through a group above it.
        (
            shares(shared),
            None,
            1,
            "may not create the tag `core-v2.0.0`",
        ),
        // GitLab does not say which groups the project is shared with.
        (
            r#"{"id": 7}"#.to_string(),
            Some(member),
            2,
            "cannot tell whether the bot `release-bot` may create the tag `core-v2.0.0`, which \
             a protected tag allows members of a group to create: group 40: GitLab does not list \
             the groups the project is shared with to the bot",
        ),
    ];
    for (project, membership, code, message) in cases {
        let registry = Registry::new(&[("core", &["1.0.0"]), ("api", &["1.4.2"])]);
        let mut gitlab = GitLab::with(bot, 30, protected);
        gitlab.no_tag("core-v2.0.0");
        gitlab.no_tag("api-v1.4.3");
        gitlab.get("/api/v4/projects/7", &project);
        match membership {
            Some(member) => gitlab.get("/api/v4/groups/40/members/1", member),
            None => gitlab.missing("/api/v4/groups/40/members/1"),
        };
        let writes = gitlab.no_writes();
        publish(&repo, &gitlab, &registry)
            .assert()
            .code(code)
            .stderr(contains(message));
        for mock in writes {
            mock.assert();
        }
        assert!(!registry.queries().contains("npm publish"), "{message}");
    }

    // Shared with the group, and the bot is a Developer of it.
    let registry = Registry::new(&[("core", &["1.0.0"]), ("api", &["1.4.2"])]);
    let mut gitlab = GitLab::with(bot, 30, protected);
    gitlab.no_tag("core-v2.0.0");
    gitlab.no_tag("api-v1.4.3");
    gitlab.get("/api/v4/projects/7", &shares(shared));
    gitlab.get("/api/v4/groups/40/members/1", member);
    let (create, _) = gitlab.releases();
    publish(&repo, &gitlab, &registry).assert().success();
    create.expect(2).assert();
}

#[test]
fn missing_maven_is_named_before_anything_is_published() {
    let repo = Repo::with(
        "[maven]\ndiscover = true\ntag = \"{unit}-v{version}\"\n",
        &[(
            ".cutwater/versions.toml",
            "[units]\nbilling = { version = \"1.3.0\", seeded = true }\n\
             ledger = { version = \"2.1.0\", seeded = true }\n\
             orders = { version = \"0.4.0\", seeded = true }\n",
        )],
    );
    common::maven::Units::default().write(&repo);
    repo.commit("maven units");
    repo.write(
        ".cutwater/versions.toml",
        "[units]\nbilling = { version = \"1.4.0\", tag = \"billing-v1.4.0\" }\nledger = { version = \"2.1.0\", seeded = true }\n\
         orders = { version = \"0.4.0\", seeded = true }\n",
    );
    common::maven::Units {
        billing: "1.4.1-SNAPSHOT",
        billing_property: "1.4.1-SNAPSHOT",
        ..common::maven::Units::default()
    }
    .write(&repo);
    repo.write(
        "billing/CHANGELOG.md",
        "# com.acme:billing\n\n## 1.4.0\n\n### Minor Changes\n\n- Add invoices.\n",
    );
    repo.commit("Release");
    let registry = Registry::new(&[]);
    let mut gitlab = GitLab::new();
    gitlab.no_tag("billing-v1.4.0");
    let writes = gitlab.no_writes();
    // git and the system's tools, but no Maven.
    let git = which::which("git").unwrap();
    let path = std::env::join_paths(
        [git.parent().unwrap().to_path_buf()]
            .into_iter()
            .chain(["/usr/bin".into(), "/bin".into()]),
    )
    .unwrap();
    assert!(which::which_in("mvn", Some(&path), ".").is_err());
    publish(&repo, &gitlab, &registry)
        .env("PATH", path)
        .assert()
        .code(2)
        .stderr(contains(
            "publishing the maven units needs mvn, which is not on the PATH",
        ));
    for mock in writes {
        mock.assert();
    }
}

/// The registry timeout the tests of the wait run with.
const SHORT_WAIT: &str =
    "[npm]\ndiscover = true\ntag = \"{unit}-v{version}\"\n\n[publish]\nregistry-timeout = 1\n";

/// A registry that lists a version only after a later unit is published
/// holds up nothing: every unit is published first, and one wait for all of
/// them follows.
#[test]
fn every_unit_is_published_before_the_one_wait_for_the_registries() {
    let (repo, _, _) = workspace_with(SHORT_WAIT);
    let registry = Registry::new(&[("core", &["1.0.0"]), ("api", &["1.4.2"])]);
    registry.unlisted("core");
    registry.after_publishing("api", &registry.listing("core"));
    let mut gitlab = GitLab::new();
    gitlab.no_tag("core-v2.0.0");
    gitlab.no_tag("api-v1.4.3");
    let (create, _) = gitlab.releases();

    publish(&repo, &gitlab, &registry).assert().success();
    create.expect(2).assert();
    let queries = registry.queries();
    let position = |line: &str| {
        queries
            .lines()
            .position(|query| query == line)
            .unwrap_or_else(|| panic!("no `{line}` in:\n{queries}"))
    };
    let core = position("npm publish core@2.0.0 --tag latest");
    let api = position("npm publish api@1.4.3 --tag latest");
    assert!(core < api, "{queries}");
    // Nothing asks whether `core` is listed between the two publications.
    let between: Vec<&str> = queries
        .lines()
        .skip(core + 1)
        .take(api - core - 1)
        .collect();
    assert!(
        !between.contains(&"npm view core versions --json"),
        "{queries}"
    );
    // Afterwards one question about each settles the wait.
    let after: Vec<&str> = queries.lines().skip(api + 1).collect();
    assert_eq!(
        after,
        [
            "npm view core versions --json",
            "npm view api versions --json"
        ]
    );
}

/// Every unit is published before the wait, so a run that gives up waiting
/// for a unit has published the units that depend on it too. Each unit is
/// tagged on its own listing: the run tags the dependent, which its
/// registry lists, leaves the unit that is not listed without a tag, and
/// fails. The next run, once the registry lists the version, publishes
/// nothing again and creates the tag that is missing.
#[test]
fn run_that_gave_up_waiting_is_completed_by_the_next() {
    let (repo, _, release) = workspace_with(SHORT_WAIT);
    let registry = Registry::new(&[("core", &["1.0.0"]), ("api", &["1.4.2"])]);
    registry.unlisted("core");
    let mut gitlab = GitLab::new();
    gitlab.no_tag("core-v2.0.0");
    gitlab.no_tag("api-v1.4.3");
    let (create, releases) = gitlab.releases();

    let assert = publish(&repo, &gitlab, &registry)
        .arg("--json")
        .assert()
        .code(2)
        .stderr(contains(
            "the npm registry the environment configures does not list `core` 2.0.0 1 seconds \
             after this run's last successful publication; run the job again once the registry \
             lists it, or raise `publish.registry-timeout`",
        ))
        .stderr(contains(
            "the release of this commit is incomplete, and `core-v2.0.0` got no tag and no \
             release: the npm registry the environment configures does not list `core` 2.0.0; \
             run the job again, which publishes only what is still missing and creates these \
             tags and releases",
        ));
    // `api` is listed, so it is released, although `core`, which it
    // depends on, is not.
    create.expect(1).assert();
    assert_eq!(releases.json()[0]["tag_name"], json!("api-v1.4.3"));
    let first = record(&assert.get_output().stdout);
    assert_eq!(
        states(&first),
        [pair("core", "failed"), pair("api", "published")]
    );
    let tags: Vec<(&str, &str)> = first["tags"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tag| (tag["tag"].as_str().unwrap(), tag["state"].as_str().unwrap()))
        .collect();
    assert_eq!(
        tags,
        [("core-v2.0.0", "incomplete"), ("api-v1.4.3", "created")]
    );
    let published = registry.queries().matches("npm publish").count();
    assert_eq!(published, 2);
    assert_eq!(registry.versions("api"), ["1.4.2", "1.4.3"]);

    registry.list("core");
    let mut gitlab = GitLab::new();
    gitlab.no_tag("core-v2.0.0");
    gitlab.tag("api-v1.4.3", &release, true);
    let (create, releases) = gitlab.releases();
    let assert = publish(&repo, &gitlab, &registry)
        .arg("--json")
        .assert()
        .success();
    create.expect(1).assert();
    assert_eq!(releases.json()[0]["tag_name"], json!("core-v2.0.0"));
    assert_eq!(
        states(&record(&assert.get_output().stdout)),
        [pair("core", "present"), pair("api", "present")]
    );
    assert_eq!(registry.queries().matches("npm publish").count(), published);
    assert_eq!(registry.versions("core"), ["1.0.0", "2.0.0"]);
}

/// A unit that an earlier run published, and that its registry lists, but
/// that has no tag, as after a run that ended between the two, is tagged by
/// a run that publishes nothing: the tag follows from the registry's
/// answer, not from a publication of the run.
#[test]
fn published_unit_without_a_tag_is_tagged_by_a_run_that_publishes_nothing() {
    let (repo, _, release) = workspace();
    let registry = Registry::new(&[("core", &["1.0.0", "2.0.0"]), ("api", &["1.4.2", "1.4.3"])]);
    let mut gitlab = GitLab::new();
    gitlab.tag("core-v2.0.0", &release, true);
    gitlab.no_tag("api-v1.4.3");
    let (create, releases) = gitlab.releases();

    let assert = publish(&repo, &gitlab, &registry)
        .arg("--json")
        .assert()
        .success()
        .stderr(contains("`api` 1.4.3 is in"))
        .stderr(contains("Published").not());
    create.expect(1).assert();
    assert_eq!(releases.json()[0]["tag_name"], json!("api-v1.4.3"));
    assert_eq!(releases.json()[0]["ref"], json!(release));
    assert!(!registry.queries().contains("npm publish"));
    let record = record(&assert.get_output().stdout);
    assert_eq!(
        states(&record),
        [pair("core", "present"), pair("api", "present")]
    );
    let tags: Vec<(&str, &str)> = record["tags"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tag| (tag["tag"].as_str().unwrap(), tag["state"].as_str().unwrap()))
        .collect();
    assert_eq!(
        tags,
        [("core-v2.0.0", "present"), ("api-v1.4.3", "created")]
    );
}

/// The job's start as GitLab writes it `ahead` seconds ago, in UTC or with
/// the offset of an instance one hour ahead of it.
fn job_started(ago: u64, offset: bool) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let (zone, format) = if offset {
        ("Etc/GMT-1", "+%Y-%m-%dT%H:%M:%S+01:00")
    } else {
        ("UTC", "+%Y-%m-%dT%H:%M:%SZ")
    };
    let seconds = (now - ago).to_string();
    // BSD date takes the seconds with `-r`, GNU date with `-d @`.
    for arguments in [vec!["-r", &seconds], vec!["-d", &format!("@{seconds}")]] {
        let date = std::process::Command::new("date")
            .args(&arguments)
            .arg(format)
            .env("TZ", zone)
            .output()
            .unwrap();
        if date.status.success() {
            return String::from_utf8(date.stdout).unwrap().trim().to_string();
        }
    }
    panic!("no date that formats a time given in seconds");
}

/// The wait for the registries ends five minutes before the job's timeout,
/// whatever `publish.registry-timeout` allows.
#[test]
fn wait_for_the_registries_ends_before_the_job_s_timeout() {
    wait_ends_before_the_job_s_timeout(false);
}

/// So it does on an instance that writes the job's start with its time
/// zone's offset.
#[test]
fn wait_for_the_registries_ends_before_the_timeout_of_a_start_with_an_offset() {
    wait_ends_before_the_job_s_timeout(true);
}

fn wait_ends_before_the_job_s_timeout(offset: bool) {
    let (repo, _, _) = workspace_with(
        "[npm]\ndiscover = true\ntag = \"{unit}-v{version}\"\n\n[publish]\nregistry-timeout = 600\n",
    );
    let registry = Registry::new(&[("core", &["1.0.0"]), ("api", &["1.4.2"])]);
    registry.unlisted("core");
    let mut gitlab = GitLab::new();
    gitlab.no_tag("core-v2.0.0");
    gitlab.no_tag("api-v1.4.3");
    gitlab.releases();

    // Of the job's timeout, five minutes and fifteen seconds are left: the
    // fifteen are what a busy machine has to begin the publication in.
    publish(&repo, &gitlab, &registry)
        .env("CI_JOB_STARTED_AT", job_started(3285, offset))
        .env("CI_JOB_TIMEOUT", "3600")
        .timeout(std::time::Duration::from_secs(120))
        .assert()
        .code(2)
        .stdout(contains("Published `core` 2.0.0"))
        .stderr(contains(
            "does not list `core` 2.0.0 five minutes before the job's timeout, where the \
             wait ends to leave time for the tags; run the job again once the registry \
             lists it, or raise the job's timeout, the component's input `publish-timeout`",
        ));
}

/// No publication begins in the last five minutes of the job's timeout,
/// which are left to the tags: the unit is left to the next run.
#[test]
fn nothing_is_published_in_the_job_s_last_five_minutes() {
    let (repo, _, _) = workspace();
    let registry = Registry::new(&[("core", &["1.0.0"]), ("api", &["1.4.2"])]);
    let mut gitlab = GitLab::new();
    gitlab.no_tag("core-v2.0.0");
    gitlab.no_tag("api-v1.4.3");
    let writes = gitlab.no_writes();

    publish(&repo, &gitlab, &registry)
        .env("CI_JOB_STARTED_AT", job_started(0, true))
        .env("CI_JOB_TIMEOUT", "240")
        .assert()
        .code(2)
        .stderr(contains(
            "`core` 2.0.0 is not published, because the job's timeout is less than five \
             minutes away, which are left to the tags; run the job again, or raise the job's \
             timeout, the component's input `publish-timeout`",
        ))
        .stderr(contains(
            "`api` is not published, because `core`, which it depends on, is not published",
        ));
    for mock in writes {
        mock.assert();
    }
    assert!(!registry.queries().contains("npm publish"));
}

/// The tests run in a job, whose start and timeout are not those of the
/// runs they start.
#[test]
fn runs_of_the_tests_do_not_inherit_their_job_s_timeout() {
    let repo = Repo::new();
    let command = repo.cutwater_process(repo.path());
    for variable in ["CI_JOB_STARTED_AT", "CI_JOB_TIMEOUT"] {
        assert!(
            command
                .get_envs()
                .any(|(name, value)| name == variable && value.is_none()),
            "{variable} reaches the tool"
        );
    }
}

/// A package manager, and with it a package's lifecycle scripts, never
/// receives the job's ID token for crates.io, which only `publish` itself
/// exchanges.
#[test]
fn npm_never_receives_the_id_token_for_crates_io() {
    let (repo, _, _) = workspace();
    let registry = Registry::new(&[("core", &["1.0.0"]), ("api", &["1.4.2"])]);
    let mut gitlab = GitLab::new();
    gitlab.no_tag("core-v2.0.0");
    gitlab.no_tag("api-v1.4.3");
    gitlab.releases();

    publish(&repo, &gitlab, &registry)
        .env("CRATES_IO_ID_TOKEN", ID_TOKEN)
        .assert()
        .success();
    assert_eq!(registry.queries().matches("npm publish").count(), 2);
    assert_eq!(registry.token_sightings(), "");
}

/// npm answers an expired ID token only with its lack of authentication;
/// the failure names the expiry first.
#[test]
fn expired_id_token_is_named_when_npm_refuses() {
    let (repo, _, _) = workspace();
    let registry = Registry::new(&[("core", &["1.0.0"]), ("api", &["1.4.2"])]);
    registry.fail("core", "npm error code ENEEDAUTH");
    let mut gitlab = GitLab::new();
    gitlab.no_tag("core-v2.0.0");
    gitlab.no_tag("api-v1.4.3");
    publish(&repo, &gitlab, &registry)
        .env("NPM_ID_TOKEN", EXPIRED_ID_TOKEN)
        .assert()
        .code(2)
        .stderr(contains(
            "cannot publish `core` 2.0.0 to the npm registry the environment configures: the \
             job's ID token NPM_ID_TOKEN expired ",
        ))
        .stderr(contains("5 minutes when the job sets none"))
        .stderr(contains("`npm publish` failed: npm error code ENEEDAUTH"));

    publish(&repo, &gitlab, &registry)
        .env("NPM_ID_TOKEN", ID_TOKEN)
        .assert()
        .code(2)
        .stderr(contains("ID token").not());
}

/// GitLab ID tokens as crates.io and npm receive them: the first expires in
/// 2286, the second expired in 1970.
const ID_TOKEN: &str = "eyJhbGciOiJSUzI1NiJ9.eyJleHAiOjk5OTk5OTk5OTl9.c2lnbmF0dXJl";
const EXPIRED_ID_TOKEN: &str = "eyJhbGciOiJSUzI1NiJ9.eyJleHAiOjF9.c2lnbmF0dXJl";
const CRATES_IO_TOKEN: &str = "cioAbCdEf0123456789";
const TOKENS: &str = "/api/v1/trusted_publishing/tokens";

/// A Cargo workspace whose commit at HEAD releases `lib` 0.2.0 and `tool`
/// 0.2.0, which depends on `lib`.
fn crates() -> Repo {
    crates_with("")
}

/// [`crates`] with the lines `package` in each crate's `[package]`.
fn crates_with(package: &str) -> Repo {
    crate_workspace(package, &[("lib", &[]), ("tool", &["lib"])])
}

/// [`crates`] with a third crate, `zed`, which depends on neither and is
/// published last.
fn three_crates() -> Repo {
    crate_workspace("", &[("lib", &[]), ("tool", &["lib"]), ("zed", &[])])
}

/// A Cargo workspace whose commit at HEAD releases the crates named, each
/// at 0.2.0, with the lines `package` in its `[package]` and a dependency
/// on each of the crates named with it.
fn crate_workspace(package: &str, crates: &[(&str, &[&str])]) -> Repo {
    let manifest = |name: &str, dependencies: &str| {
        format!(
            "[package]\nname = \"{name}\"\nversion = \"0.2.0\"\nedition = \"2021\"\n{package}\n\
             [dependencies]\n{dependencies}"
        )
    };
    let mut files = Vec::new();
    let mut versions = Vec::new();
    for (name, depends) in crates {
        let dependencies: String = depends
            .iter()
            .map(|on| format!("{on} = {{ path = \"../{on}\", version = \"0.2.0\" }}\n"))
            .collect();
        files.push((format!("{name}/Cargo.toml"), manifest(name, &dependencies)));
        files.push((format!("{name}/src/lib.rs"), String::new()));
        files.push((
            format!("{name}/CHANGELOG.md"),
            format!("# {name}\n\n## 0.2.0\n\n### Minor Changes\n\n- Add.\n"),
        ));
        versions.push((*name, "0.2.0"));
    }
    let members: Vec<String> = crates
        .iter()
        .map(|(name, _)| format!("\"{name}\""))
        .collect();
    files.push((
        "Cargo.toml".to_string(),
        format!(
            "[workspace]\nmembers = [{}]\nresolver = \"2\"\n",
            members.join(", ")
        ),
    ));
    files.push((".cutwater/versions.toml".to_string(), released(&versions)));
    let files: Vec<(&str, &str)> = files
        .iter()
        .map(|(path, content)| (path.as_str(), content.as_str()))
        .collect();
    let repo = Repo::with(
        "[cargo]\ndiscover = true\ntag = \"{unit}-v{version}\"\n\n[publish]\nregistry-timeout = 1\n",
        &files,
    );
    repo.run("cargo", &["generate-lockfile", "--offline"]);
    repo.git(&["add", "Cargo.lock"]);
    repo.git(&["commit", "--quiet", "--amend", "--no-edit"]);
    repo
}

/// A stand-in for crates.io's endpoint of trusted publishing tokens.
struct CratesIo {
    server: mockito::ServerGuard,
}

impl CratesIo {
    fn new() -> CratesIo {
        CratesIo {
            server: mockito::Server::new(),
        }
    }

    /// The exchange of `ID_TOKEN`, answered with `status` and `body`.
    fn exchange(&mut self, status: usize, body: &str) -> mockito::Mock {
        self.server
            .mock("POST", TOKENS)
            .match_header("content-type", "application/json")
            .match_header(
                "user-agent",
                mockito::Matcher::Regex("^cutwater/".to_string()),
            )
            .match_body(mockito::Matcher::Json(json!({ "jwt": ID_TOKEN })))
            .with_status(status)
            .with_body(body)
            .create()
    }

    fn exchanged(&mut self) -> mockito::Mock {
        self.exchange(200, &format!(r#"{{"token":"{CRATES_IO_TOKEN}"}}"#))
    }

    /// The revocation of `CRATES_IO_TOKEN`, answered with `status`.
    fn revocation(&mut self, status: usize) -> mockito::Mock {
        self.server
            .mock("DELETE", TOKENS)
            .match_header(
                "authorization",
                format!("Bearer {CRATES_IO_TOKEN}").as_str(),
            )
            .with_status(status)
            .create()
    }

    fn url(&self) -> String {
        format!("{}{TOKENS}", self.server.url())
    }
}

/// `publish` as a job with an ID token for crates.io runs it.
fn publish_trusted(
    repo: &Repo,
    gitlab: &GitLab,
    registry: &Registry,
    crates_io: &CratesIo,
) -> assert_cmd::Command {
    assert_cmd::Command::from_std(publish_trusted_process(repo, gitlab, registry, crates_io))
}

/// [`publish_trusted`] as a process to spawn.
fn publish_trusted_process(
    repo: &Repo,
    gitlab: &GitLab,
    registry: &Registry,
    crates_io: &CratesIo,
) -> std::process::Command {
    let mut command = publish_process(repo, gitlab, registry);
    command
        .env("CRATES_IO_ID_TOKEN", ID_TOKEN)
        .env("CUTWATER_CRATES_IO_TOKENS", crates_io.url())
        .env_remove("CARGO_REGISTRY_TOKEN");
    command
}

fn no_crate_tags(gitlab: &mut GitLab) {
    gitlab.no_tag("lib-v0.2.0");
    gitlab.no_tag("tool-v0.2.0");
}

/// crates.io exchanges an ID token once, so one exchange serves every crate
/// of the run, and its token is revoked when the run ends.
#[test]
fn crates_io_token_is_exchanged_once_for_the_crates_and_revoked() {
    let repo = crates();
    let registry = Registry::new(&[("lib", &["0.1.0"]), ("tool", &["0.1.0"])]);
    let mut crates_io = CratesIo::new();
    let exchanged = crates_io.exchanged();
    let revoked = crates_io.revocation(204);
    let mut gitlab = GitLab::new();
    no_crate_tags(&mut gitlab);
    let (create, _) = gitlab.releases();

    let assert = publish_trusted(&repo, &gitlab, &registry, &crates_io)
        .assert()
        .success()
        .stderr(contains(
            "Exchanged the job's ID token for a crates.io token.",
        ))
        .stderr(contains("Revoked the crates.io token."));
    exchanged.expect(1).assert();
    revoked.expect(1).assert();
    create.expect(2).assert();
    assert_eq!(registry.crates_io_token(), CRATES_IO_TOKEN);
    // Only the two publications receive the token, in dependency order,
    // and no cargo receives the ID token.
    assert_eq!(
        registry.token_sightings(),
        "cargo publish CARGO_REGISTRY_TOKEN\ncargo publish CARGO_REGISTRY_TOKEN\n"
    );
    let queries = registry.queries();
    let publications: Vec<&str> = queries
        .lines()
        .filter(|line| line.starts_with("cargo publish"))
        .collect();
    assert_eq!(
        publications,
        [
            "cargo publish lib@0.2.0 --locked --package lib",
            "cargo publish tool@0.2.0 --locked --package tool"
        ]
    );
    let output = assert.get_output();
    for text in [&output.stdout, &output.stderr] {
        let text = String::from_utf8_lossy(text);
        assert!(
            !text.contains(CRATES_IO_TOKEN) && !text.contains(ID_TOKEN),
            "{text}"
        );
    }
}

/// A run that publishes no crate exchanges nothing, so a crates.io outage
/// cannot fail it; nor does one that has a registry token, as a crate's
/// first publication needs.
#[test]
fn crates_io_token_is_exchanged_only_for_a_publication_without_a_registry_token() {
    let repo = crates();
    let mut crates_io = CratesIo::new();
    let exchanged = crates_io.exchanged().expect(0);
    let mut gitlab = GitLab::new();
    no_crate_tags(&mut gitlab);
    let (create, _) = gitlab.releases();

    let registry = Registry::new(&[("lib", &["0.2.0"]), ("tool", &["0.2.0"])]);
    publish_trusted(&repo, &gitlab, &registry, &crates_io)
        .assert()
        .success();

    let registry = Registry::new(&[("lib", &["0.1.0"]), ("tool", &["0.1.0"])]);
    publish_trusted(&repo, &gitlab, &registry, &crates_io)
        .env("CARGO_REGISTRY_TOKEN", "cio-first-publication")
        .assert()
        .success()
        // Once, though two crates are published.
        .stderr(contains("warning: CARGO_REGISTRY_TOKEN is set").count(1));
    assert_eq!(registry.queries().matches("cargo publish").count(), 2);
    assert_eq!(registry.crates_io_token(), "cio-first-publication");
    exchanged.assert();
    create.expect(4).assert();
}

/// A refused exchange runs no `cargo publish`; an expired ID token is named
/// as its reason.
#[test]
fn refused_crates_io_exchange_publishes_no_crate() {
    let repo = crates();
    let registry = Registry::new(&[("lib", &["0.1.0"]), ("tool", &["0.1.0"])]);
    let mut crates_io = CratesIo::new();
    crates_io
        .server
        .mock("POST", TOKENS)
        .with_status(400)
        .with_body(r#"{"errors":[{"detail":"No matching Trusted Publishing config found"}]}"#)
        .create();
    let revoked = crates_io.revocation(204).expect(0);
    let mut gitlab = GitLab::new();
    no_crate_tags(&mut gitlab);
    let writes = gitlab.no_writes();

    publish_trusted(&repo, &gitlab, &registry, &crates_io)
        .env("CRATES_IO_ID_TOKEN", EXPIRED_ID_TOKEN)
        .assert()
        .code(2)
        .stderr(contains(
            "cannot publish `lib` 0.2.0 to the default Cargo registry: the job's ID token \
             CRATES_IO_ID_TOKEN expired ",
        ))
        .stderr(contains(
            "crates.io did not exchange the job's ID token (HTTP 400): {\"errors\":[{\"detail\":\"No matching",
        ))
        .stderr(contains(
            "`tool` is not published, because `lib`, which it depends on, is not published",
        ));
    revoked.assert();
    for mock in writes {
        mock.assert();
    }
    assert!(!registry.queries().contains("cargo publish"));
}

/// The token is revoked after a failed publication too, and a failed
/// revocation only warns.
#[test]
fn crates_io_token_is_revoked_after_a_failed_publication() {
    let repo = crates();
    let registry = Registry::new(&[("lib", &["0.1.0"]), ("tool", &["0.1.0"])]);
    registry.fail("lib", "error: failed to publish to registry");
    let mut crates_io = CratesIo::new();
    crates_io.exchanged();
    let revoked = crates_io.revocation(500);
    let mut gitlab = GitLab::new();
    no_crate_tags(&mut gitlab);

    publish_trusted(&repo, &gitlab, &registry, &crates_io)
        .assert()
        .code(2)
        .stderr(contains("cannot publish `lib` 0.2.0"))
        .stderr(contains(
            "warning: crates.io did not revoke the token it exchanged for the job's ID token \
             (HTTP 500); the token expires 30 minutes after the exchange",
        ));
    revoked.expect(1).assert();
}

/// cargo resolves a crate's dependencies from the registry, so a crate
/// waits until the registry lists the crates it depends on.
#[test]
fn crate_waits_for_the_registry_to_list_its_dependencies() {
    let repo = crates();
    let registry = Registry::new(&[("lib", &["0.1.0"]), ("tool", &["0.1.0"])]);
    registry.unlisted("lib");
    let mut gitlab = GitLab::new();
    no_crate_tags(&mut gitlab);
    let writes = gitlab.no_writes();

    let assert = publish(&repo, &gitlab, &registry)
        .arg("--json")
        .env("CARGO_REGISTRY_TOKEN", "cio-crates-io")
        .assert()
        .code(2)
        .stderr(contains(
            "the default Cargo registry does not list `lib` 0.2.0 1 seconds after this run's last \
             successful publication",
        ));
    for mock in writes {
        mock.assert();
    }
    assert!(!registry.queries().contains("cargo publish tool"));
    assert_eq!(
        states(&record(&assert.get_output().stdout)),
        [pair("lib", "failed"), pair("tool", "blocked")]
    );
}

/// A crate that names crates.io as its only registry is published through
/// trusted publishing like one that names none.
#[test]
fn crate_that_names_crates_io_is_published_with_the_exchanged_token() {
    let repo = crates_with("publish = [\"crates-io\"]\n");
    let registry = Registry::new(&[("lib", &["0.1.0"]), ("tool", &["0.1.0"])]);
    let mut crates_io = CratesIo::new();
    let exchanged = crates_io.exchanged();
    let revoked = crates_io.revocation(204);
    let mut gitlab = GitLab::new();
    no_crate_tags(&mut gitlab);
    let (create, _) = gitlab.releases();

    publish_trusted(&repo, &gitlab, &registry, &crates_io)
        .assert()
        .success();
    exchanged.expect(1).assert();
    revoked.expect(1).assert();
    create.expect(2).assert();
    assert_eq!(registry.crates_io_token(), CRATES_IO_TOKEN);
    assert_eq!(
        registry.token_sightings(),
        "cargo publish CARGO_REGISTRY_TOKEN\ncargo publish CARGO_REGISTRY_TOKEN\n"
    );
    assert!(
        registry
            .queries()
            .contains("cargo publish tool@0.2.0 --locked --package tool --registry crates-io"),
        "{}",
        registry.queries()
    );
}

/// The wait counts from the run's latest publication: a crate that was
/// published after waiting for the crate it depends on, when the time of
/// that wait is up, is waited for as long, not asked about once.
#[test]
fn unit_published_late_is_waited_for_as_long_as_the_first() {
    let repo = crates();
    let registry = Registry::new(&[("lib", &["0.1.0"]), ("tool", &["0.1.0"])]);
    // Each crate is listed the second time the run asks about it, which is
    // the end of a wait of one second; each time takes two questions.
    for name in ["lib", "tool"] {
        registry.unlisted(name);
        registry.listed_at_question(name, 3);
    }
    let mut gitlab = GitLab::new();
    no_crate_tags(&mut gitlab);
    let (create, _) = gitlab.releases();

    let assert = publish(&repo, &gitlab, &registry)
        .arg("--json")
        .env("CARGO_REGISTRY_TOKEN", "cio-crates-io")
        .assert()
        .success()
        .stderr(contains(
            "Waiting for at most 1 seconds until the registries list `lib` 0.2.0.",
        ))
        .stderr(contains(
            "Waiting for at most 1 seconds until the registries list `tool` 0.2.0.",
        ));
    assert_eq!(
        states(&record(&assert.get_output().stdout)),
        [pair("lib", "published"), pair("tool", "published")]
    );
    create.expect(2).assert();
}

/// A run whose standard error is closed, as when the reader of its pipe is
/// gone, still revokes the token it exchanged, and goes on.
#[test]
fn crates_io_token_is_revoked_when_standard_error_is_closed() {
    let repo = crates();
    let registry = Registry::new(&[("lib", &["0.1.0"]), ("tool", &["0.1.0"])]);
    let mut crates_io = CratesIo::new();
    let exchanged = crates_io.exchanged();
    let revoked = crates_io.revocation(204);
    let mut gitlab = GitLab::new();
    no_crate_tags(&mut gitlab);
    let (create, _) = gitlab.releases();

    let mut child = publish_trusted_process(&repo, &gitlab, &registry, &crates_io)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stderr.take());
    assert_eq!(child.wait().unwrap().code(), Some(0));

    exchanged.expect(1).assert();
    revoked.expect(1).assert();
    create.expect(2).assert();
    assert_eq!(registry.versions("tool"), ["0.1.0", "0.2.0"]);
}

/// A run that ends at closed standard output, as under `| head -n 1`,
/// still revokes the token it exchanged.
#[test]
fn crates_io_token_is_revoked_when_standard_output_is_closed() {
    use std::io::BufRead;
    let repo = crates();
    let registry = Registry::new(&[("lib", &["0.1.0"]), ("tool", &["0.1.0"])]);
    let mut crates_io = CratesIo::new();
    let exchanged = crates_io.exchanged();
    let revoked = crates_io.revocation(204);
    let mut gitlab = GitLab::new();
    no_crate_tags(&mut gitlab);
    let writes = gitlab.no_writes();

    let mut child = publish_trusted_process(&repo, &gitlab, &registry, &crates_io)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut stdout = std::io::BufReader::new(child.stdout.take().unwrap());
    let mut first = String::new();
    stdout.read_line(&mut first).unwrap();
    assert!(first.starts_with("Publishing from "), "{first}");
    drop(stdout);
    assert_eq!(child.wait().unwrap().code(), Some(2));

    // The run stopped at its next line, after it published `lib`.
    let queries = registry.queries();
    assert!(queries.contains("cargo publish lib@0.2.0"), "{queries}");
    assert!(!queries.contains("cargo publish tool"), "{queries}");
    exchanged.expect(1).assert();
    revoked.expect(1).assert();
    for mock in writes {
        mock.assert();
    }
}

/// The token is revoked once the last crate is published, before the wait
/// for the registries, not after it.
#[test]
fn crates_io_token_is_revoked_before_the_wait_for_the_registries() {
    let repo = crates();
    let registry = Registry::new(&[("lib", &["0.1.0"]), ("tool", &["0.1.0"])]);
    registry.unlisted("tool");
    let mut crates_io = CratesIo::new();
    crates_io.exchanged();
    let revoked = crates_io.revocation(204);
    let mut gitlab = GitLab::new();
    no_crate_tags(&mut gitlab);
    gitlab.releases();

    let assert = publish_trusted(&repo, &gitlab, &registry, &crates_io)
        .arg("--json")
        .assert()
        .code(2);
    revoked.expect(1).assert();
    let stderr = String::from_utf8_lossy(&assert.get_output().stderr).into_owned();
    let revoked = stderr.find("Revoked the crates.io token.");
    let waiting = stderr.find("Waiting for at most 1 seconds until the registries list `tool`");
    assert!(
        revoked.is_some() && waiting.is_some() && revoked < waiting,
        "{stderr}"
    );
}

fn tags(record: &Value) -> Vec<(String, String)> {
    record["tags"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tag| pair(tag["tag"].as_str().unwrap(), tag["state"].as_str().unwrap()))
        .collect()
}

fn no_three_crate_tags(gitlab: &mut GitLab) {
    no_crate_tags(gitlab);
    gitlab.no_tag("zed-v0.2.0");
}

/// A later publication moves the end of the wait, so the last wait asks
/// again about a crate that the wait before its dependent gave up on: the
/// registry lists `lib` only after `zed` is published, and `lib` gets its
/// tag in the same run, which fails for `tool` alone.
#[test]
fn unit_an_earlier_wait_gave_up_on_is_tagged_once_its_registry_lists_it() {
    let repo = three_crates();
    let registry = Registry::new(&[
        ("lib", &["0.1.0"]),
        ("tool", &["0.1.0"]),
        ("zed", &["0.1.0"]),
    ]);
    registry.unlisted("lib");
    // The wait before `tool` asks about `lib` twice, each time with two
    // questions; the wait after `zed` asks the fifth.
    registry.listed_at_question("lib", 5);
    let mut gitlab = GitLab::new();
    no_three_crate_tags(&mut gitlab);
    let (create, releases) = gitlab.releases();

    let assert = publish(&repo, &gitlab, &registry)
        .arg("--json")
        .env("CARGO_REGISTRY_TOKEN", "cio-crates-io")
        .assert()
        .code(2)
        .stderr(contains(
            "`tool` is not published, because it depends on `lib`, and the default Cargo \
             registry does not list `lib` 0.2.0 1 seconds after this run's last successful \
             publication",
        ))
        .stderr(contains(
            "the release of this commit is incomplete, and `tool-v0.2.0` got no tag and no \
             release: `tool` 0.2.0 was not published, as `lib` was not listed in time for it to \
             be published in this run; run the job again",
        ))
        // `lib` is released, so nothing waits for it.
        .stderr(contains("waits for `lib`").not())
        // Nothing says at the end that the registry does not list `lib`.
        .stderr(contains("error: the default Cargo registry does not list `lib`").not());
    let queries = registry.queries();
    assert!(!queries.contains("cargo publish tool"), "{queries}");
    assert!(queries.contains("cargo publish zed@0.2.0"), "{queries}");
    let record = record(&assert.get_output().stdout);
    assert_eq!(
        states(&record),
        [
            pair("lib", "published"),
            pair("tool", "blocked"),
            pair("zed", "published")
        ]
    );
    assert_eq!(
        tags(&record),
        [
            pair("lib-v0.2.0", "created"),
            pair("tool-v0.2.0", "incomplete"),
            pair("zed-v0.2.0", "created")
        ]
    );
    create.expect(2).assert();
    assert_eq!(releases.json()[0]["tag_name"], json!("lib-v0.2.0"));
}

/// A registry may hold a version although the command that published it
/// failed. The registry is asked, and a unit it lists is published: the
/// units that depend on it follow, it is tagged, and the failure is a
/// warning.
#[test]
fn unit_its_registry_lists_after_a_failed_publication_is_released() {
    let (repo, _, _) = workspace();
    let registry = Registry::new(&[("core", &["1.0.0"]), ("api", &["1.4.2"])]);
    registry.fail_after_accepting("core", "npm error code E500");
    let mut gitlab = GitLab::new();
    gitlab.no_tag("core-v2.0.0");
    gitlab.no_tag("api-v1.4.3");
    let (create, _) = gitlab.releases();

    let assert = publish(&repo, &gitlab, &registry)
        .arg("--json")
        .assert()
        .success()
        .stderr(contains("warning: cannot publish `core` 2.0.0 to"))
        .stderr(contains(
            "the npm registry the environment configures lists the version all the same, so it \
             is released",
        ))
        .stderr(contains("error:").not());
    let record = record(&assert.get_output().stdout);
    assert_eq!(
        states(&record),
        [pair("core", "published"), pair("api", "published")]
    );
    assert_eq!(
        tags(&record),
        [
            pair("core-v2.0.0", "created"),
            pair("api-v1.4.3", "created")
        ]
    );
    create.expect(2).assert();
    assert_eq!(registry.versions("api"), ["1.4.2", "1.4.3"]);
}

/// The registry is asked again in the last wait about a unit whose
/// publication failed, without waiting for it: `lib`, which its registry
/// lists only after `zed` is published, is tagged, and the run fails for
/// `tool`, which was not published in the meantime.
#[test]
fn unit_listed_later_after_a_failed_publication_is_tagged() {
    let repo = three_crates();
    let registry = Registry::new(&[
        ("lib", &["0.1.0"]),
        ("tool", &["0.1.0"]),
        ("zed", &["0.1.0"]),
    ]);
    registry.unlisted("lib");
    registry.fail_after_accepting("lib", "error: failed to publish to registry");
    // The question after the failed publication takes two; the wait after
    // `zed` asks the third.
    registry.listed_at_question("lib", 3);
    let mut gitlab = GitLab::new();
    no_three_crate_tags(&mut gitlab);
    let (create, _) = gitlab.releases();

    let assert = publish(&repo, &gitlab, &registry)
        .arg("--json")
        .env("CARGO_REGISTRY_TOKEN", "cio-crates-io")
        .assert()
        .code(2)
        .stderr(contains("warning: cannot publish `lib` 0.2.0 to"))
        .stderr(contains("error: cannot publish `lib`").not())
        // `lib` is released in the end, so no error says that it is not
        // published or that `tool` waits for it.
        .stderr(contains(
            "`tool` is not published, because `lib`, which it depends on, was not listed in \
             time for it to be published in this run",
        ))
        .stderr(contains(
            "`tool` 0.2.0 was not published, as `lib` was not listed in time for it to be \
             published in this run; run the job again",
        ))
        .stderr(contains("`lib`, which it depends on, is not published").not())
        .stderr(contains("waits for `lib`").not());
    let record = record(&assert.get_output().stdout);
    assert_eq!(
        states(&record),
        [
            pair("lib", "published"),
            pair("tool", "blocked"),
            pair("zed", "published")
        ]
    );
    assert_eq!(
        tags(&record),
        [
            pair("lib-v0.2.0", "created"),
            pair("tool-v0.2.0", "incomplete"),
            pair("zed-v0.2.0", "created")
        ]
    );
    create.expect(2).assert();
}

/// A publication that failed and that the registry does not list still
/// fails the run, with its failure ahead of the units that waited for it.
#[test]
fn failed_publication_the_registry_does_not_list_fails_the_run() {
    let (repo, _, _) = workspace();
    let registry = Registry::new(&[("core", &["1.0.0"]), ("api", &["1.4.2"])]);
    registry.fail("core", "npm error code E500");
    let mut gitlab = GitLab::new();
    gitlab.no_tag("core-v2.0.0");
    gitlab.no_tag("api-v1.4.3");
    let writes = gitlab.no_writes();

    let assert = publish(&repo, &gitlab, &registry)
        .arg("--json")
        .assert()
        .code(2)
        .stderr(contains(
            "the release of this commit is incomplete, and `core-v2.0.0`, `api-v1.4.3` got no \
             tag and no release: `core` 2.0.0 could not be published; `api` 1.4.3 was not \
             published, as it waits for `core`; run the job again",
        ));
    for mock in writes {
        mock.assert();
    }
    let errors: Vec<String> = record(&assert.get_output().stdout)["errors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|error| error.as_str().unwrap().to_string())
        .collect();
    assert!(
        errors[0].starts_with("cannot publish `core` 2.0.0 to"),
        "{errors:?}"
    );
    assert!(
        errors[1].starts_with("`api` is not published"),
        "{errors:?}"
    );
    // The registry was asked after the failure.
    let queries = registry.queries();
    let failed = queries.find("npm publish core@2.0.0").unwrap();
    assert!(
        queries[failed..].contains("npm view core versions --json"),
        "{queries}"
    );
}

/// A registry that cannot answer before anything is published stops the
/// run: nothing is published or tagged, a unit that is listed included, and
/// the run says to run the job again.
#[test]
fn registry_that_cannot_answer_before_any_publication_stops_the_run() {
    let repo = crates();
    let registry = Registry::new(&[("lib", &["0.1.0"]), ("tool", &["0.1.0", "0.2.0"])]);
    registry.unanswered(
        "lib",
        "error: failed to query replaced source registry `crates-io`",
    );
    let mut gitlab = GitLab::new();
    no_crate_tags(&mut gitlab);
    let writes = gitlab.no_writes();

    publish(&repo, &gitlab, &registry)
        .env("CARGO_REGISTRY_TOKEN", "cio-crates-io")
        .assert()
        .code(2)
        .stdout(contains("`tool` 0.2.0 is in"))
        .stdout(contains(
            "Nothing was published, uploaded or tagged; run the job again once the registries \
             answer.",
        ))
        .stderr(contains(
            "cannot tell whether the default Cargo registry holds `lib` 0.2.0",
        ));
    for mock in writes {
        mock.assert();
    }
    assert!(!registry.queries().contains("cargo publish"));
}

/// The run's last error says of each unit what is true of it: of a unit
/// whose registry could not answer, not that the registry does not list it.
#[test]
fn unit_whose_registry_cannot_answer_after_its_publication_is_named_so() {
    let repo = crates();
    let registry = Registry::new(&[("lib", &["0.1.0"]), ("tool", &["0.1.0"])]);
    registry.unlisted("lib");
    registry.unanswered_after_publishing("lib", "error: failed to query the registry");
    let mut gitlab = GitLab::new();
    no_crate_tags(&mut gitlab);
    let writes = gitlab.no_writes();

    publish(&repo, &gitlab, &registry)
        .env("CARGO_REGISTRY_TOKEN", "cio-crates-io")
        .assert()
        .code(2)
        .stderr(contains(
            "the release of this commit is incomplete, and `lib-v0.2.0`, `tool-v0.2.0` got no \
             tag and no release: the default Cargo registry could not say whether it lists \
             `lib` 0.2.0; `tool` 0.2.0 was not published, as it waits for `lib`; run the job \
             again",
        ))
        // The error about `lib` itself says the same.
        .stderr(contains(
            "error: the default Cargo registry could not say whether it lists `lib` 0.2.0 1 \
             seconds after this run's last successful publication: `cargo info lib@0.2.0`: ",
        ))
        .stderr(contains("does not list `lib`").not())
        .stderr(contains("its last answer").not());
    for mock in writes {
        mock.assert();
    }
}

/// A job's start that cannot be read leaves the run without the limit by
/// the job's timeout, which a warning says, naming the variable.
#[test]
fn unreadable_job_start_is_warned_about() {
    let (repo, _, _) = workspace();
    let registry = Registry::new(&[("core", &["1.0.0"]), ("api", &["1.4.2"])]);
    let mut gitlab = GitLab::new();
    gitlab.no_tag("core-v2.0.0");
    gitlab.no_tag("api-v1.4.3");
    let (create, _) = gitlab.releases();

    // With a start that could be read, this timeout would publish nothing.
    publish(&repo, &gitlab, &registry)
        .env("CI_JOB_STARTED_AT", "31 January 2026, 16:47")
        .env("CI_JOB_TIMEOUT", "240")
        .assert()
        .success()
        .stderr(contains(
            "warning: `CI_JOB_STARTED_AT` is `31 January 2026, 16:47`, which is not a time as \
             GitLab writes it, so the job's timeout does not limit this run",
        ));
    create.expect(2).assert();
}

/// `lib` 0.2.0 and `tool` 0.2.0 released by an earlier commit, and `tool`
/// 0.3.0, which depends on `lib`, by the commit at HEAD. Returns the
/// repository and the earlier release commit.
fn tool_released_after_lib() -> (Repo, String) {
    let repo = crates();
    let first = repo.git(&["rev-parse", "HEAD"]);
    repo.write(
        "tool/Cargo.toml",
        &repo.read("tool/Cargo.toml").replace(
            "version = \"0.2.0\"\nedition",
            "version = \"0.3.0\"\nedition",
        ),
    );
    repo.write(
        ".cutwater/versions.toml",
        &released(&[("lib", "0.2.0"), ("tool", "0.3.0")]),
    );
    repo.write(
        "tool/CHANGELOG.md",
        "# tool\n\n## 0.3.0\n\n### Minor Changes\n\n- More.\n\n## 0.2.0\n\n- Add.\n",
    );
    repo.run("cargo", &["generate-lockfile", "--offline"]);
    repo.commit("Release tool");
    (repo, first)
}

/// A registry that cannot answer about an earlier release is not one that
/// lacks it: the release may be published, so the run says that the
/// registry could not answer and to run the job again, and does not send
/// the reader to the earlier release's pipeline.
#[test]
fn dependent_of_an_earlier_release_its_registry_cannot_answer_about_is_told_to_run_again() {
    let (repo, first) = tool_released_after_lib();
    let registry = Registry::new(&[("lib", &["0.1.0", "0.2.0"]), ("tool", &["0.1.0", "0.2.0"])]);
    registry.unanswered("lib", "error: failed to get a 200 OK response, got 503");
    let mut gitlab = GitLab::new();
    gitlab.no_tag("lib-v0.2.0");
    gitlab.no_tag("tool-v0.3.0");
    gitlab.pipeline(&first, "success");
    let writes = gitlab.no_writes();

    let assert = publish(&repo, &gitlab, &registry)
        .arg("--json")
        .env("CARGO_REGISTRY_TOKEN", "cio-crates-io")
        .assert()
        .code(2)
        .stderr(contains(
            "cannot tell whether the default Cargo registry holds `lib` 0.2.0",
        ))
        .stderr(contains(
            "`tool` is not published, because the default Cargo registry could not say whether \
             it holds `lib` 0.2.0, which it depends on; run the job again",
        ))
        .stderr(contains(
            "the release of this commit is incomplete, and `tool-v0.3.0` got no tag and no \
             release: `tool` 0.3.0 was not published, as the default Cargo registry could not \
             say whether it holds the earlier release `lib` 0.2.0; run the job again, which \
             publishes only what is still missing",
        ))
        .stderr(contains("is missing from its registry").not())
        .stderr(contains("once the pipeline").not());
    for mock in writes {
        mock.assert();
    }
    assert!(!registry.queries().contains("cargo publish"));
    assert_eq!(
        states(&record(&assert.get_output().stdout)),
        [pair("lib", "unknown"), pair("tool", "blocked")]
    );
}

/// How often `text` occurs in `output`.
fn count(output: &[u8], text: &str) -> usize {
    String::from_utf8_lossy(output).matches(text).count()
}

/// A crate that one dependency holds back whatever the registries list is
/// not made to wait for another: `zz` depends on `lib`, which is not listed
/// in time, and on `tool`, which was therefore not published. The run waits
/// for `lib` before `tool` and in the last wait, and not before `zz`.
#[test]
fn crate_that_another_dependency_holds_back_waits_for_none() {
    let repo = crate_workspace(
        "",
        &[
            ("lib", &[]),
            ("tool", &["lib"]),
            ("zed", &[]),
            ("zz", &["lib", "tool"]),
        ],
    );
    let registry = Registry::new(&[
        ("lib", &["0.1.0"]),
        ("tool", &["0.1.0"]),
        ("zed", &["0.1.0"]),
        ("zz", &["0.1.0"]),
    ]);
    registry.unlisted("lib");
    registry.unlisted("zed");
    let mut gitlab = GitLab::new();
    no_three_crate_tags(&mut gitlab);
    gitlab.no_tag("zz-v0.2.0");
    let writes = gitlab.no_writes();

    let assert = publish(&repo, &gitlab, &registry)
        .env("CARGO_REGISTRY_TOKEN", "cio-crates-io")
        .assert()
        .code(2)
        // The last wait has its whole time, counted from `zed`: a wait
        // before `zz` would have used it up.
        .stdout(contains(
            "Waiting for at most 1 seconds until the registries list `lib` 0.2.0, `zed` 0.2.0.",
        ))
        .stderr(contains(
            "`zz` is not published, because `tool`, which it depends on, is not published",
        ));
    // The wait for `lib` alone is the one before `tool`.
    assert_eq!(
        count(
            &assert.get_output().stdout,
            "until the registries list `lib` 0.2.0."
        ),
        1
    );
    for mock in writes {
        mock.assert();
    }
    let queries = registry.queries();
    assert!(queries.contains("cargo publish zed@0.2.0"), "{queries}");
    assert!(!queries.contains("cargo publish tool"), "{queries}");
    assert!(!queries.contains("cargo publish zz"), "{queries}");
}

/// A publication that failed does not move the end of the wait: after
/// `zed` is refused, the run asks once more about `lib`, which the wait
/// before `tool` gave up on, and does not wait for it a second time. The
/// error counts the time from the last publication that succeeded.
#[test]
fn failed_publication_does_not_prolong_the_wait() {
    let repo = three_crates();
    let registry = Registry::new(&[
        ("lib", &["0.1.0"]),
        ("tool", &["0.1.0"]),
        ("zed", &["0.1.0"]),
    ]);
    registry.unlisted("lib");
    registry.fail("zed", "error: failed to publish to registry");
    let mut gitlab = GitLab::new();
    no_three_crate_tags(&mut gitlab);
    let writes = gitlab.no_writes();

    let assert = publish(&repo, &gitlab, &registry)
        .env("CARGO_REGISTRY_TOKEN", "cio-crates-io")
        .assert()
        .code(2)
        .stderr(contains("cannot publish `zed` 0.2.0"))
        .stderr(contains(
            "error: the default Cargo registry does not list `lib` 0.2.0 1 seconds after this \
             run's last successful publication; run the job again once the registry lists it",
        ));
    // The one wait is the one before `tool`.
    assert_eq!(count(&assert.get_output().stdout, "Waiting for at most"), 1);
    for mock in writes {
        mock.assert();
    }
    // The last wait still asked about `lib` after `zed` was refused.
    let queries = registry.queries();
    let refused = queries.find("cargo publish zed@0.2.0").unwrap();
    assert!(
        queries[refused..].contains("cargo info lib@0.2.0"),
        "{queries}"
    );
}

/// [`CONFIG`] with the npm token named by its variable.
const TOKEN_CONFIG: &str = "[npm]\ndiscover = true\ntag = \"{unit}-v{version}\"\ntoken-variable = \"CUTWATER_TEST_NPM_TOKEN\"\n";
const NPM_TOKEN_VALUE: &str = "npm_Zx8Qv1sEcReTtOkEnVaLuE0123456789abcd";
/// The one line npm's temporary user configuration may hold.
const NPMRC_LINE: &str = "//registry.npmjs.org/:_authToken=${CUTWATER_TEST_NPM_TOKEN}";

/// The files below `dir` whose content holds `text`.
fn files_holding(dir: &std::path::Path, text: &str) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() && !path.is_symlink() {
            found.extend(files_holding(&path, text));
        } else if let Ok(content) = std::fs::read(&path)
            && content
                .windows(text.len())
                .any(|window| window == text.as_bytes())
        {
            found.push(path);
        }
    }
    found
}

/// The names of what `dir`, the temporary directory of a run, holds
/// after it, but for the compile cache Node.js keeps there.
fn left_in(dir: &std::path::Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name != "node-compile-cache")
        .collect()
}

/// The user configurations the stand-in npm was given: the commands they
/// were given to, the files, and the distinct lines the files held.
fn userconfigs(registry: &Registry) -> (Vec<String>, Vec<std::path::PathBuf>, Vec<String>) {
    let (mut commands, mut files, mut lines) = (Vec::new(), Vec::new(), Vec::new());
    for line in registry.userconfigs().lines() {
        match line.strip_prefix("npm ") {
            Some(invocation) => {
                let (command, file) = invocation.split_once(' ').unwrap();
                commands.push(command.to_string());
                files.push(std::path::PathBuf::from(file));
            }
            None => lines.push(line.to_string()),
        }
    }
    lines.sort();
    lines.dedup();
    (commands, files, lines)
}

/// The token reaches npm only as the name of its variable: in a user
/// configuration that exists while npm runs, for npm's questions and its
/// publications and never for packing. Its value is in no file, no
/// argument and no output.
#[test]
fn npm_token_is_named_to_npm_and_written_nowhere() {
    let (repo, _, _) = workspace_with(TOKEN_CONFIG);
    let registry = Registry::new(&[("core", &["1.0.0"]), ("api", &["1.4.2"])]);
    let mut gitlab = GitLab::new();
    gitlab.no_tag("core-v2.0.0");
    gitlab.no_tag("api-v1.4.3");
    gitlab.releases();
    let temporary = tempfile::tempdir().unwrap();

    let assert = publish(&repo, &gitlab, &registry)
        .arg("--json")
        .env(common::NPM_TOKEN, NPM_TOKEN_VALUE)
        .env("TMPDIR", temporary.path())
        .assert()
        .success();
    let output = assert.get_output();
    assert_eq!(
        states(&record(&output.stdout)),
        [pair("core", "published"), pair("api", "published")]
    );

    let (commands, files, lines) = userconfigs(&registry);
    assert_eq!(lines, [NPMRC_LINE]);
    // Each unit: asked about, its `latest` asked for, published, and asked
    // about again until listed.
    assert_eq!(commands.iter().filter(|c| *c == "publish").count(), 2);
    assert!(commands.iter().filter(|c| *c == "view").count() >= 6);
    assert_eq!(
        registry.queries().matches("--userconfig=").count(),
        commands.len(),
        "every question and publication is given the configuration"
    );
    for file in &files {
        assert!(file.starts_with(temporary.path()), "{}", file.display());
        assert!(!file.exists(), "{} is left behind", file.display());
    }
    // Only `view` and `publish` saw the variable: packing, which runs the
    // packages' lifecycle scripts, did not.
    let sightings = registry.token_sightings();
    assert!(sightings.contains("npm view CUTWATER_TEST_NPM_TOKEN"));
    assert!(sightings.contains("npm publish CUTWATER_TEST_NPM_TOKEN"));
    assert!(!sightings.contains("npm pack"), "{sightings}");

    for text in [
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
        registry.queries().into(),
        registry.userconfigs().into(),
    ] {
        assert!(!text.contains(NPM_TOKEN_VALUE), "{text}");
    }
    for dir in [repo.path(), temporary.path()] {
        assert_eq!(
            files_holding(dir, NPM_TOKEN_VALUE),
            Vec::<std::path::PathBuf>::new()
        );
    }
    assert_eq!(left_in(temporary.path()), Vec::<String>::new());
}

/// A failed publication removes the configuration as well, and a registry
/// that repeats the token in its answer does not get it into the output.
#[test]
fn npm_token_stays_out_of_a_failure() {
    let (repo, _, _) = workspace_with(TOKEN_CONFIG);
    let registry = Registry::new(&[("core", &["1.0.0"]), ("api", &["1.4.2"])]);
    registry.fail(
        "core",
        &format!("npm error code E401\nnpm error 401 Unauthorized - bearer {NPM_TOKEN_VALUE}"),
    );
    let mut gitlab = GitLab::new();
    gitlab.no_tag("core-v2.0.0");
    gitlab.no_tag("api-v1.4.3");
    let temporary = tempfile::tempdir().unwrap();

    let assert = publish(&repo, &gitlab, &registry)
        .arg("--json")
        .env(common::NPM_TOKEN, NPM_TOKEN_VALUE)
        .env("TMPDIR", temporary.path())
        .assert()
        .code(2)
        .stderr(contains(
            "`npm publish` failed: npm error code E401\nnpm error 401 Unauthorized - bearer (the \
             value of CUTWATER_TEST_NPM_TOKEN)",
        ));
    let output = assert.get_output();
    assert!(!String::from_utf8_lossy(&output.stdout).contains(NPM_TOKEN_VALUE));
    assert!(!String::from_utf8_lossy(&output.stderr).contains(NPM_TOKEN_VALUE));
    let (commands, files, lines) = userconfigs(&registry);
    assert_eq!(lines, [NPMRC_LINE]);
    assert!(commands.iter().any(|command| command == "publish"));
    for file in &files {
        assert!(!file.exists(), "{} is left behind", file.display());
    }
    assert_eq!(left_in(temporary.path()), Vec::<String>::new());
    assert_eq!(
        files_holding(repo.path(), NPM_TOKEN_VALUE),
        Vec::<std::path::PathBuf>::new()
    );
}

/// A token variable that the job does not hold fails the run before
/// anything is published, unless the job has an ID token for npm's trusted
/// publishing, which then publishes as it does without the setting.
#[test]
fn unset_npm_token_variable_publishes_nothing() {
    let (repo, _, _) = workspace_with(TOKEN_CONFIG);
    let registry = Registry::new(&[("core", &["1.0.0"]), ("api", &["1.4.2"])]);
    let mut gitlab = GitLab::new();
    gitlab.no_tag("core-v2.0.0");
    gitlab.no_tag("api-v1.4.3");
    let writes = gitlab.no_writes();
    for value in [None, Some("")] {
        let mut command = publish(&repo, &gitlab, &registry);
        if let Some(value) = value {
            command.env(common::NPM_TOKEN, value);
        }
        command
            .assert()
            .code(2)
            .stderr(contains(
                "core, api: `npm.token-variable` names CUTWATER_TEST_NPM_TOKEN, which is not set \
                 in this job, and the job has no ID token NPM_ID_TOKEN for npm's trusted \
                 publishing either",
            ))
            .stdout(contains("Nothing was published, uploaded or tagged."));
    }
    for mock in writes {
        mock.assert();
    }
    assert!(!registry.queries().contains("npm publish"));
    assert_eq!(registry.userconfigs(), "");

    let mut gitlab = GitLab::new();
    gitlab.no_tag("core-v2.0.0");
    gitlab.no_tag("api-v1.4.3");
    gitlab.releases();
    publish(&repo, &gitlab, &registry)
        .env("NPM_ID_TOKEN", ID_TOKEN)
        .assert()
        .success();
    assert_eq!(registry.queries().matches("npm publish").count(), 2);
    assert_eq!(registry.userconfigs(), "");
}

/// A file a unit requires that its packed archive lacks fails the run
/// before anything is published, naming the files; once they are there, the
/// archive that was checked is the one published.
#[test]
fn required_files_missing_from_the_packed_archive() {
    let (repo, _, _) = workspace_with(
        "[npm]\ndiscover = true\ntag = \"{unit}-v{version}\"\n\n[[unit]]\nname = \"api\"\n\
         required-files = [\"package.json\", \"dist/index.js\", \"prebuilds/linux-x64/api.node\"]\n",
    );
    // What a pipeline builds is not committed.
    repo.write(
        "packages/api/package.json",
        "{\n  \"name\": \"api\",\n  \"version\": \"1.4.3\",\n  \"dependencies\": {\"core\": \
         \"^2.0.0\"},\n  \"scripts\": {\"prepack\": \"echo packed >> ../../packed\"}\n}\n",
    );
    repo.write("packages/api/dist/index.d.ts", "export {};\n");
    let registry = Registry::new(&[("core", &["1.0.0"]), ("api", &["1.4.2"])]);
    let mut gitlab = GitLab::new();
    gitlab.no_tag("core-v2.0.0");
    gitlab.no_tag("api-v1.4.3");
    let writes = gitlab.no_writes();
    publish(&repo, &gitlab, &registry)
        .assert()
        .code(2)
        .stderr(contains(
            "api: the packed archive lacks `dist/index.js`, `prebuilds/linux-x64/api.node`, \
             which `required-files` names; build or stage them before `publish`",
        ))
        .stdout(contains("Nothing was published, uploaded or tagged."));
    for mock in writes {
        mock.assert();
    }
    // `core`, which comes first and requires nothing, is not published
    // either.
    assert!(!registry.queries().contains("npm publish"));

    repo.write("packages/api/dist/index.js", "export {};\n");
    repo.write("packages/api/prebuilds/linux-x64/api.node", "binary");
    std::fs::remove_file(repo.path().join("packed")).unwrap();
    let mut gitlab = GitLab::new();
    gitlab.no_tag("core-v2.0.0");
    gitlab.no_tag("api-v1.4.3");
    gitlab.releases();
    publish(&repo, &gitlab, &registry).assert().success();
    assert_eq!(registry.versions("api"), ["1.4.2", "1.4.3"]);
    assert_eq!(
        std::fs::read_to_string(repo.path().join("packed")).unwrap(),
        "packed\n",
        "the package is packed once, for the check and the publication"
    );
}

/// `{version}` in an asset pattern names the file of the release: a file of
/// another version beside it is no asset, and a release whose file is
/// missing says which file it looked for.
#[test]
fn release_assets_named_with_the_version() {
    let repo = Repo::with(
        "[npm]\ndiscover = true\ntag = \"v{version}\"\n\n[[unit]]\nname = \"@acme/cli\"\n\
         assets = [\"dist/cli-{version}-linux.tar.gz\", \"dist/{version}/notes.txt\"]\n",
        &[
            ("package.json", &package_json("@acme/cli", "1.0.0", "")),
            (
                ".cutwater/versions.toml",
                &released_as("v{version}", &[("@acme/cli", "1.0.0")]),
            ),
            (
                "CHANGELOG.md",
                "# @acme/cli\n\n## 1.0.0\n\n### Major Changes\n\n- First.\n",
            ),
        ],
    );
    repo.write("dist/cli-0.9.0-linux.tar.gz", "old");
    repo.write("dist/cli-1.0.0-linux.tar.gz", "linux");
    let registry = Registry::new(&[("@acme/cli", &["1.0.0"])]);
    let mut gitlab = GitLab::new();
    gitlab.no_tag("v1.0.0");
    let writes = gitlab.no_writes();
    publish(&repo, &gitlab, &registry)
        .assert()
        .code(1)
        .stderr(contains(
            "the asset pattern `dist/{version}/notes.txt`, `dist/1.0.0/notes.txt` for this \
             release, of unit `@acme/cli` matches no file",
        ));
    for mock in writes {
        mock.assert();
    }

    repo.write("dist/1.0.0/notes.txt", "notes");
    let mut gitlab = GitLab::new();
    gitlab.no_tag("v1.0.0");
    gitlab.get("/api/v4/projects/7/packages", "[]");
    let generic = "/api/v4/projects/7/packages/generic/-acme-cli/1.0.0";
    let (archive, _) = gitlab.capture("PUT", &format!("{generic}/cli-1.0.0-linux.tar.gz"));
    let (notes, _) = gitlab.capture("PUT", &format!("{generic}/notes.txt"));
    gitlab.capture("PUT", &format!("{generic}/SHA256SUMS"));
    gitlab.releases();
    let assert = publish(&repo, &gitlab, &registry)
        .arg("--json")
        .assert()
        .success();
    archive.expect(1).assert();
    notes.expect(1).assert();
    let record = record(&assert.get_output().stdout);
    let assets: Vec<&str> = record["assets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|asset| asset["file"].as_str().unwrap())
        .collect();
    assert_eq!(
        assets,
        ["cli-1.0.0-linux.tar.gz", "notes.txt", "SHA256SUMS"]
    );
}

/// A project that kept its registry in `~/.npmrc` and names no registry in
/// its packages: with the token variable set npm would no longer read that
/// file, and would take the package, and the token, to the public registry.
/// The run stops as the mistake of the configuration it is, before any
/// request that carries the token.
#[test]
fn token_is_not_taken_to_the_public_registry_for_a_package_of_another() {
    let (repo, _, _) = workspace_with(TOKEN_CONFIG);
    let registry = Registry::new(&[("core", &["1.0.0"]), ("api", &["1.4.2"])]);
    let mut gitlab = GitLab::new();
    gitlab.no_tag("core-v2.0.0");
    gitlab.no_tag("api-v1.4.3");
    let writes = gitlab.no_writes();
    let home = tempfile::tempdir().unwrap();
    let npmrc = home.path().join("npmrc");
    std::fs::write(&npmrc, "registry=https://npm.private.example/\n").unwrap();

    publish(&repo, &gitlab, &registry)
        .env(common::NPM_TOKEN, NPM_TOKEN_VALUE)
        .env("npm_config_userconfig", &npmrc)
        .assert()
        .code(2)
        .stderr(contains(
            "packages/core/package.json: `npm.token-variable` names CUTWATER_TEST_NPM_TOKEN, and \
             the package names no registry, but npm's configuration sends it to \
             `https://npm.private.example/`, not to https://registry.npmjs.org/.",
        ))
        .stderr(contains(
            "set `publishConfig.registry` in packages/core/package.json",
        ))
        .stderr(contains("once the registries answer").not())
        .stdout(contains("once the registries answer").not());
    for mock in writes {
        mock.assert();
    }
    // npm was asked for its configuration alone, without the token.
    assert_eq!(registry.queries(), "");
    assert_eq!(registry.userconfigs(), "");
    assert_eq!(registry.token_sightings(), "");

    // The public registry in that file is the one the token is bound to.
    std::fs::write(&npmrc, "registry=https://registry.npmjs.org\n").unwrap();
    let mut gitlab = GitLab::new();
    gitlab.no_tag("core-v2.0.0");
    gitlab.no_tag("api-v1.4.3");
    gitlab.releases();
    publish(&repo, &gitlab, &registry)
        .env(common::NPM_TOKEN, NPM_TOKEN_VALUE)
        .env("npm_config_userconfig", &npmrc)
        .assert()
        .success();
    assert_eq!(registry.queries().matches("npm publish").count(), 2);
}

/// The commonest way a project names a private registry: for its scope, in
/// the user's npmrc. npm sends a scoped package to its scope's registry
/// before the default one, so the scope's setting decides where the token
/// may go, whichever registry `registry` names.
#[test]
fn token_follows_a_scoped_package_only_to_the_registry_of_its_scope() {
    let repo = Repo::with(
        TOKEN_CONFIG,
        &[
            (
                ".cutwater/versions.toml",
                &released_as("v{version}", &[("@acme/api", "1.0.0")]),
            ),
            ("package.json", &package_json("@acme/api", "1.0.0", "")),
        ],
    );
    repo.write(
        ".cutwater/versions.toml",
        &released_as("v{version}", &[("@acme/api", "1.1.0")]),
    );
    repo.write("package.json", &package_json("@acme/api", "1.1.0", ""));
    repo.write(
        "CHANGELOG.md",
        "# @acme/api\n\n## 1.1.0\n\n### Minor Changes\n\n- Add the export endpoint.\n",
    );
    repo.commit("Release");
    let registry = Registry::new(&[("@acme/api", &["1.0.0"])]);
    let mut gitlab = GitLab::new();
    gitlab.no_tag("v1.1.0");
    let writes = gitlab.no_writes();
    let home = tempfile::tempdir().unwrap();
    let npmrc = home.path().join("npmrc");
    std::fs::write(&npmrc, "@acme:registry=https://npm.private.example/\n").unwrap();

    publish(&repo, &gitlab, &registry)
        .env(common::NPM_TOKEN, NPM_TOKEN_VALUE)
        .env("npm_config_userconfig", &npmrc)
        .assert()
        .code(2)
        .stderr(contains(
            "package.json: `npm.token-variable` names CUTWATER_TEST_NPM_TOKEN, and the package \
             names no registry, but npm's configuration sends it to \
             `https://npm.private.example/`, not to https://registry.npmjs.org/.",
        ))
        .stderr(contains("once the registries answer").not())
        .stdout(contains("once the registries answer").not());
    for mock in writes {
        mock.assert();
    }
    assert_eq!(registry.queries(), "");
    assert_eq!(registry.userconfigs(), "");
    assert_eq!(registry.token_sightings(), "");

    // The scope's registry outranks the default one: a scope sent to the
    // public registry takes the token there, whatever `registry` names.
    std::fs::write(
        &npmrc,
        "registry=https://npm.private.example/\n@acme:registry=https://registry.npmjs.org/\n",
    )
    .unwrap();
    let mut gitlab = GitLab::new();
    gitlab.no_tag("v1.1.0");
    gitlab.releases();
    publish(&repo, &gitlab, &registry)
        .env(common::NPM_TOKEN, NPM_TOKEN_VALUE)
        .env("npm_config_userconfig", &npmrc)
        .assert()
        .success();
    assert_eq!(registry.queries().matches("npm publish").count(), 1);
    let (_, _, lines) = userconfigs(&registry);
    assert_eq!(lines, [NPMRC_LINE]);
}

/// A `registry` that npm's configuration sets to nothing, as a project's
/// `.npmrc` with a bare `registry=` does, leaves npm without a registry.
/// That is a mistake of the configuration, said before any request, not a
/// registry that did not answer.
#[test]
fn empty_registry_in_npm_s_configuration_is_a_configuration_error() {
    let (repo, _, _) = workspace_with(TOKEN_CONFIG);
    repo.write(".npmrc", "registry=\n");
    let registry = Registry::new(&[("core", &["1.0.0"]), ("api", &["1.4.2"])]);
    let mut gitlab = GitLab::new();
    gitlab.no_tag("core-v2.0.0");
    gitlab.no_tag("api-v1.4.3");
    let writes = gitlab.no_writes();

    publish(&repo, &gitlab, &registry)
        .env(common::NPM_TOKEN, NPM_TOKEN_VALUE)
        .assert()
        .code(2)
        .stderr(contains(
            "packages/core/package.json: `npm.token-variable` names CUTWATER_TEST_NPM_TOKEN, and \
             the package names no registry, but npm's configuration sets `registry` to nothing, \
             so npm has no registry to send it to",
        ))
        .stderr(contains("once the registries answer").not())
        .stdout(contains("once the registries answer").not());
    for mock in writes {
        mock.assert();
    }
    assert_eq!(registry.queries(), "");
    assert_eq!(registry.userconfigs(), "");
    assert_eq!(registry.token_sightings(), "");
}

/// Each of the job's credentials for npm reaches only the command that
/// uses it: the token npm's questions and publications, the ID tokens for
/// trusted publishing and provenance the publications. Packing, which runs
/// a package's lifecycle scripts, and npm's reading of its configuration
/// receive none. With both the token and the ID token, the run says which
/// npm tries first.
#[test]
fn npm_s_credentials_reach_only_the_commands_that_use_them() {
    let (repo, _, _) = workspace_with(TOKEN_CONFIG);
    let registry = Registry::new(&[("core", &["1.0.0"]), ("api", &["1.4.2"])]);
    let mut gitlab = GitLab::new();
    gitlab.no_tag("core-v2.0.0");
    gitlab.no_tag("api-v1.4.3");
    gitlab.releases();
    publish(&repo, &gitlab, &registry)
        .env(common::NPM_TOKEN, NPM_TOKEN_VALUE)
        .env("NPM_ID_TOKEN", ID_TOKEN)
        .env("SIGSTORE_ID_TOKEN", ID_TOKEN)
        .assert()
        .success()
        .stderr(contains(
            "warning: the job holds both CUTWATER_TEST_NPM_TOKEN and NPM_ID_TOKEN: npm tries \
             trusted publishing first",
        ));
    let mut sightings: Vec<String> = registry
        .token_sightings()
        .lines()
        .map(str::to_string)
        .collect();
    sightings.sort();
    sightings.dedup();
    assert_eq!(
        sightings,
        [
            "npm publish CUTWATER_TEST_NPM_TOKEN",
            "npm publish NPM_ID_TOKEN",
            "npm publish SIGSTORE_ID_TOKEN",
            "npm view CUTWATER_TEST_NPM_TOKEN",
        ]
    );
}

/// cargo, and with it the build scripts of the crates it builds, receives
/// none of npm's credentials.
#[test]
fn cargo_receives_no_credentials_of_npm() {
    let repo = Repo::with(
        "[cargo]\ndiscover = true\ntag = \"v{version}\"\n\n[npm]\ntoken-variable = \"CUTWATER_TEST_NPM_TOKEN\"\n",
        &[
            (
                "Cargo.toml",
                "[package]\nname = \"tool\"\nversion = \"0.2.0\"\nedition = \"2021\"\n",
            ),
            ("src/lib.rs", ""),
            (
                ".cutwater/versions.toml",
                &released_as("v{version}", &[("tool", "0.2.0")]),
            ),
            ("CHANGELOG.md", "# tool\n\n## 0.2.0\n\n- Add.\n"),
        ],
    );
    repo.run("cargo", &["generate-lockfile", "--offline"]);
    repo.git(&["add", "Cargo.lock"]);
    repo.git(&["commit", "--quiet", "--amend", "--no-edit"]);
    let registry = Registry::new(&[("tool", &["0.1.0"])]);
    let mut gitlab = GitLab::new();
    gitlab.no_tag("v0.2.0");
    gitlab.releases();
    publish(&repo, &gitlab, &registry)
        .env(common::NPM_TOKEN, NPM_TOKEN_VALUE)
        .env("NPM_ID_TOKEN", ID_TOKEN)
        .env("SIGSTORE_ID_TOKEN", ID_TOKEN)
        .env("CARGO_REGISTRY_TOKEN", "cio-crates-io")
        .assert()
        .success();
    let sightings = registry.token_sightings();
    assert!(
        sightings.contains("cargo publish CARGO_REGISTRY_TOKEN"),
        "{sightings}"
    );
    for name in [
        "CUTWATER_TEST_NPM_TOKEN",
        "NPM_ID_TOKEN",
        "SIGSTORE_ID_TOKEN",
    ] {
        assert!(!sightings.contains(name), "{sightings}");
    }
}

/// A run that has failed before the check of the packages publishes
/// nothing, so it packs nothing either.
#[test]
fn run_that_already_failed_packs_nothing() {
    let (repo, _, _) = workspace_with(
        "[npm]\ndiscover = true\ntag = \"{unit}-v{version}\"\n\n[[unit]]\nname = \"api\"\nassets = [\"out/*.tgz\"]\n",
    );
    repo.write(
        "packages/api/package.json",
        "{\n  \"name\": \"api\",\n  \"version\": \"1.4.3\",\n  \"dependencies\": {\"core\": \
         \"^2.0.0\"},\n  \"scripts\": {\"prepack\": \"echo packed >> ../../packed\"}\n}\n",
    );
    let registry = Registry::new(&[("core", &["1.0.0"]), ("api", &["1.4.2"])]);
    let mut gitlab = GitLab::new();
    gitlab.no_tag("core-v2.0.0");
    gitlab.no_tag("api-v1.4.3");
    publish(&repo, &gitlab, &registry)
        .assert()
        .code(1)
        .stderr(contains(
            "the asset pattern `out/*.tgz` of unit `api` matches no file",
        ));
    assert!(!repo.path().join("packed").exists());
}

/// Every package is packed once, at the check before the publications, and
/// a package whose archive holds another version than the release stops
/// the run before anything is published.
#[test]
fn every_package_is_packed_and_checked_before_the_first_publication() {
    let (repo, _, _) = workspace();
    repo.write(
        "packages/core/package.json",
        "{\n  \"name\": \"core\",\n  \"version\": \"2.0.0\",\n  \"dependencies\": {},\n  \
         \"scripts\": {\"prepack\": \"echo core >> ../../packed\"}\n}\n",
    );
    repo.write(
        "packages/api/package.json",
        "{\n  \"name\": \"api\",\n  \"version\": \"1.4.3\",\n  \"dependencies\": {\"core\": \
         \"^2.0.0\"},\n  \"scripts\": {\"prepack\": \"npm pkg set version=9.9.9\"}\n}\n",
    );
    let registry = Registry::new(&[("core", &["1.0.0"]), ("api", &["1.4.2"])]);
    let mut gitlab = GitLab::new();
    gitlab.no_tag("core-v2.0.0");
    gitlab.no_tag("api-v1.4.3");
    let writes = gitlab.no_writes();
    publish(&repo, &gitlab, &registry)
        .assert()
        .code(2)
        .stderr(contains(
            "api: the packed package.json has the version 9.9.9, but the release is 1.4.3",
        ));
    for mock in writes {
        mock.assert();
    }
    // `core`, whose turn comes first, was packed and not published.
    assert!(!registry.queries().contains("npm publish"));
    assert_eq!(repo.read("packed"), "core\n");
}

/// The tools under test get no credential of the machine's user, and their
/// cargo goes through a proxy that nothing listens on, as their npm does:
/// cargo's offline mode is one variable, which a test of a registry on the
/// machine turns off.
#[test]
fn tools_under_test_get_no_credentials_and_a_dead_proxy() {
    let repo = Repo::new();
    let cargo = repo.tool("cargo");
    let set: std::collections::BTreeMap<_, _> = cargo.get_envs().collect();
    let value = |name: &str| set.get(std::ffi::OsStr::new(name)).copied();
    let proxy = std::ffi::OsStr::new("http://127.0.0.1:9/");
    assert_eq!(value("CARGO_HTTP_PROXY"), Some(Some(proxy)));
    for local in ["NO_PROXY", "no_proxy"] {
        assert_eq!(
            value(local),
            Some(Some(std::ffi::OsStr::new("127.0.0.1,localhost,::1"))),
            "{local}"
        );
    }
    // Removed from what the process inherits.
    for credential in ["CARGO_REGISTRY_TOKEN", "CARGO_REGISTRY_CREDENTIAL_PROVIDER"] {
        assert_eq!(value(credential), Some(None), "{credential}");
    }
}

/// A crate that no fixture keeps from crates.io, with cargo's offline mode
/// off and a token, still cannot be published from a test: cargo does not
/// get past the proxy.
#[test]
fn cargo_under_test_cannot_reach_crates_io() {
    let repo = Repo::with(
        "",
        &[
            (
                "Cargo.toml",
                "[package]\nname = \"cutwater-test-unpublishable\"\nversion = \"0.1.0\"\n\
                 edition = \"2021\"\ndescription = \"A test crate.\"\nlicense = \"MIT\"\n",
            ),
            ("src/lib.rs", ""),
        ],
    );
    let home = tempfile::tempdir().unwrap();
    let out = repo
        .tool("cargo")
        .args(["publish", "--no-verify", "--allow-dirty"])
        .env("CARGO_HOME", home.path())
        .env("CARGO_NET_OFFLINE", "false")
        .env("CARGO_NET_RETRY", "0")
        .env("CARGO_REGISTRY_TOKEN", "not-a-token")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{stderr}");
    assert!(
        stderr.contains("failed to update registry `crates-io`") && stderr.contains("127.0.0.1"),
        "{stderr}"
    );
}
