//! `goal` in the release merge request's pipeline. These tests run pnpm,
//! npm and cargo, which must be on the `PATH`.

mod common;

use common::{Registry, Repo, released};
use predicates::prelude::*;
use predicates::str::contains;

fn changeset(releases: &[(&str, &str)], entry: &str) -> String {
    let mut text = String::from("---\n");
    for (unit, bump) in releases {
        text.push_str(&format!("\"{unit}\": {bump}\n"));
    }
    text.push_str(&format!("---\n\n{entry}\n"));
    text
}

/// The branch `cutwater/release` of an installed pnpm workspace whose
/// `main` has a major changeset for `@acme/core`, which `@acme/api` depends
/// on through `workspace:^`, holding the applied release; `@acme/web` is not
/// released.
fn pnpm_release(config: &str) -> Repo {
    let repo = Repo::with(
        &format!("[npm]\ndiscover = true\ntag = \"{{unit}}-v{{version}}\"\n{config}"),
        &[
            (".gitignore", "node_modules/\n"),
            (
                ".cutwater/versions.toml",
                &released(&[
                    ("@acme/api", "1.4.2"),
                    ("@acme/core", "1.2.0"),
                    ("@acme/web", "0.3.0"),
                ]),
            ),
            ("package.json", r#"{"name": "acme", "private": true}"#),
            ("pnpm-workspace.yaml", "packages:\n  - packages/*\n"),
            (
                "packages/core/package.json",
                r#"{"name": "@acme/core", "version": "1.2.0"}"#,
            ),
            (
                "packages/api/package.json",
                r#"{"name": "@acme/api", "version": "1.4.2", "dependencies": {"@acme/core": "workspace:^"}}"#,
            ),
            (
                "packages/web/package.json",
                r#"{"name": "@acme/web", "version": "0.3.0"}"#,
            ),
            (
                ".changeset/brave-lions-dance.md",
                &changeset(&[("@acme/core", "major")], "Drop the old API."),
            ),
        ],
    );
    repo.run("pnpm", &["install", "--offline"]);
    repo.commit("install");
    repo.git(&["checkout", "--quiet", "-b", "cutwater/release"]);
    repo.cutwater().arg("version").assert().success();
    repo.commit("Release");
    repo
}

#[test]
fn release_merge_request_passes() {
    let repo = pnpm_release("");
    repo.cutwater()
        .args(["goal", "--base", "main"])
        .assert()
        .success()
        .stdout(contains(
            "This merge request releases:\n  @acme/core 1.2.0 -> 2.0.0\n  \
             @acme/api 1.4.2 -> 1.4.3\n",
        ))
        .stdout(contains(
            "The npm packages of the release pass the npm adapter's checks.",
        ));
}

/// A tag that exists stands on another commit than the one the merge
/// request lands as, and tags are never moved, so `publish` could not
/// release the version: the merge request's pipeline says so first.
#[test]
fn release_whose_tag_exists_fails() {
    let repo = pnpm_release("");
    repo.git(&["tag", "@acme/core-v1.2.0", "main"]);
    repo.cutwater()
        .args(["goal", "--base", "main"])
        .assert()
        .success();
    let tagged = repo.git(&["rev-parse", "main"]);
    repo.git(&["tag", "@acme/core-v2.0.0", "main"]);
    repo.cutwater()
        .args(["goal", "--base", "main"])
        .assert()
        .code(1)
        .stderr(contains(format!(
            "the release of `@acme/core` would be tagged `@acme/core-v2.0.0`, but the project \
             has that tag already, on the commit {tagged}"
        )))
        .stderr(contains("@acme/api-v").not());
}

#[test]
fn pending_changeset_for_a_released_unit_fails() {
    let repo = pnpm_release("");
    repo.write(
        ".changeset/quiet-owls-rest.md",
        &changeset(&[("@acme/web", "minor")], "Add a page."),
    );
    repo.commit("a changeset for another unit");
    repo.cutwater()
        .args(["goal", "--base", "main"])
        .assert()
        .success();

    repo.write(
        ".changeset/tidy-cats-nap.md",
        &changeset(
            &[("@acme/api", "patch"), ("@acme/web", "patch")],
            "Fix the export.",
        ),
    );
    repo.write(
        ".changeset/calm-dogs-sit.md",
        &changeset(&[("@acme/core", "none")], "Only tests."),
    );
    repo.commit("a changeset for a released unit");
    repo.cutwater()
        .args(["goal", "--base", "main"])
        .assert()
        .code(1)
        .stderr(contains(
            "these pending changesets name units this merge request releases",
        ))
        .stderr(contains("  .changeset/tidy-cats-nap.md: @acme/api\n"))
        .stderr(contains("quiet-owls-rest").not())
        .stderr(contains("calm-dogs-sit").not());
}

#[test]
fn manifest_and_files_must_agree() {
    let repo = pnpm_release("");
    repo.write(
        "packages/web/package.json",
        r#"{"name": "@acme/web", "version": "0.4.0"}"#,
    );
    repo.commit("a manual version");
    repo.cutwater()
        .args(["goal", "--base", "main"])
        .assert()
        .code(1)
        .stderr(contains(
            "  @acme/web: .cutwater/versions.toml has 0.3.0, packages/web/package.json `version` \
             has 0.4.0",
        ));
}

#[test]
fn packed_references_are_checked() {
    let repo = Repo::with(
        "[npm]\ndiscover = true\ntag = \"{unit}-v{version}\"\n",
        &[
            (
                ".cutwater/versions.toml",
                &released(&[("api", "1.4.3"), ("core", "2.0.0")]),
            ),
            (
                "package.json",
                r#"{"name": "acme", "private": true, "workspaces": ["packages/*"]}"#,
            ),
            (
                "packages/core/package.json",
                r#"{"name": "core", "version": "2.0.0"}"#,
            ),
            (
                "packages/api/package.json",
                r#"{"name": "api", "version": "1.4.3", "dependencies": {"core": "^1.2.0"}, "peerDependencies": {"core": "workspace:^"}}"#,
            ),
        ],
    );
    let base = repo.git(&["rev-parse", "HEAD"]);
    repo.write(
        ".cutwater/versions.toml",
        &released(&[("api", "1.4.4"), ("core", "2.0.0")]),
    );
    repo.write(
        "packages/api/package.json",
        r#"{"name": "api", "version": "1.4.4", "dependencies": {"core": "^1.2.0"}, "peerDependencies": {"core": "workspace:^"}}"#,
    );
    repo.commit("Release");
    repo.cutwater()
        .args(["goal", "--base", &base])
        .assert()
        .code(1)
        .stderr(contains(
            "what the npm adapter would publish fails its checks:",
        ))
        .stderr(contains(
            "  api: the packed package.json has `dependencies.core` as `^1.2.0`, which does \
             not accept 2.0.0, the released version of `core`",
        ))
        .stderr(contains(
            "  api: the packed package.json still has `peerDependencies.core` as \
             `workspace:^`, which only the workspace resolves",
        ));
}

/// A Cargo workspace whose `engine` released 2.0.0 and whose `api`, which
/// depends on it, released 1.0.1, committed on top of the release's target.
fn cargo_release(api_lib: &str) -> (Repo, String) {
    let api = |version: &str, requirement: &str| {
        format!(
            "[package]\nname = \"api\"\nversion = \"{version}\"\nedition = \"2024\"\n\
             include = [\"src/**\", \"Cargo.toml\"]\n\n[dependencies]\n\
             engine = {{ path = \"../engine\", version = \"{requirement}\" }}\n"
        )
    };
    let engine = |version: &str| {
        format!("[package]\nname = \"engine\"\nversion = \"{version}\"\nedition = \"2024\"\n")
    };
    let repo = Repo::with(
        "[cargo]\ndiscover = true\ntag = \"{unit}-v{version}\"\n",
        &[
            (".gitignore", "target/\n"),
            (
                ".cutwater/versions.toml",
                &released(&[("api", "1.0.0"), ("engine", "1.2.0")]),
            ),
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"3\"\n",
            ),
            ("crates/engine/Cargo.toml", &engine("1.2.0")),
            ("crates/engine/src/lib.rs", "pub fn engine() {}\n"),
            ("crates/api/Cargo.toml", &api("1.0.0", "1.2.0")),
            ("crates/api/src/lib.rs", api_lib),
            ("crates/api/data.txt", "data\n"),
        ],
    );
    repo.run("cargo", &["generate-lockfile", "--offline"]);
    let base = repo.commit("lockfile");
    repo.write(
        ".cutwater/versions.toml",
        &released(&[("api", "1.0.1"), ("engine", "2.0.0")]),
    );
    repo.write("crates/engine/Cargo.toml", &engine("2.0.0"));
    repo.write("crates/api/Cargo.toml", &api("1.0.1", "2.0.0"));
    repo.run("cargo", &["update", "--workspace", "--offline"]);
    repo.commit("Release");
    (repo, base)
}

#[test]
fn cargo_packages_the_released_crates_together() {
    let (repo, base) = cargo_release("pub use engine::engine;\n");
    repo.cutwater()
        .args(["goal", "--base", &base])
        .assert()
        .success()
        .stdout(contains(
            "This merge request releases:\n  engine 1.2.0 -> 2.0.0\n  api 1.0.0 -> 1.0.1\n",
        ))
        .stdout(contains(
            "The cargo packages of the release pass the cargo adapter's checks.",
        ));
}

#[test]
fn cargo_package_failure_fails() {
    let (repo, base) = cargo_release("pub const DATA: &str = include_str!(\"../data.txt\");\n");
    repo.cutwater()
        .args(["goal", "--base", &base])
        .assert()
        .code(1)
        .stderr(contains(
            "what the cargo adapter would publish fails its checks:",
        ))
        .stderr(contains("engine, api: `cargo package` failed:"))
        .stderr(contains("data.txt"));
}

#[test]
fn repository_checks_run_after_the_adapters() {
    let input = tempfile::tempdir().unwrap();
    let input_file = input.path().join("input.json");
    let config = format!(
        "\n[[check]]\nname = \"exports\"\ncommand = [\"sh\", \"-c\", \"cat > \\\"$0\\\"; echo 'api exports the removed module ./legacy'; exit 3\", \"{}\"]\nsteps = [\"goal\"]\n\n[[check]]\nname = \"only-in-check\"\ncommand = [\"false\"]\nsteps = [\"check\"]\n",
        input_file.display()
    );
    let repo = pnpm_release(&config);
    repo.cutwater()
        .args(["goal", "--base", "main"])
        .assert()
        .code(1)
        .stdout(contains(
            "Repository check `exports`:\napi exports the removed module ./legacy\n",
        ))
        .stdout(contains("only-in-check").not())
        .stderr(contains(
            "error: repository check `exports` failed (exit status 3)",
        ));
    let input: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&input_file).unwrap()).unwrap();
    assert_eq!(input["step"], "goal");
    assert_eq!(
        input["plan"]["releases"],
        serde_json::json!([
            {"unit": "@acme/core", "adapter": "npm", "current": "1.2.0", "next": "2.0.0"},
            {"unit": "@acme/api", "adapter": "npm", "current": "1.4.2", "next": "1.4.3"},
        ])
    );
    assert_eq!(
        input["units"][2],
        serde_json::json!({
            "name": "@acme/web", "path": "packages/web", "adapter": "npm", "group": null,
            "released": "0.3.0", "declared": "0.3.0",
        })
    );
}

/// A repository whose one package, `solo` of the ecosystem `adapter`, was
/// released at 1.0.0 as the unit `solo` and is listed as the unit `core`
/// now, with a changeset for it, and `file`, which declares its version.
struct Renamed {
    repo: Repo,
    file: &'static str,
}

impl Renamed {
    fn new(adapter: &str) -> Renamed {
        let (file, source, ignored) = match adapter {
            "npm" => ("package.json", "index.js", "node_modules/\n"),
            _ => ("Cargo.toml", "src/lib.rs", "target/\n"),
        };
        let repo = Repo::with(
            &format!(
                "[[unit]]\nname = \"core\"\npath = \".\"\nadapter = \"{adapter}\"\n\
                 tag = \"{{unit}}-v{{version}}\"\n"
            ),
            &[
                (".gitignore", ignored),
                (".cutwater/versions.toml", &released(&[("solo", "1.0.0")])),
                (source, ""),
                (
                    ".changeset/brave-lions-dance.md",
                    &changeset(&[("core", "minor")], "Important fix."),
                ),
            ],
        );
        let renamed = Renamed { repo, file };
        renamed.declare("1.0.0");
        renamed
    }

    /// Declares `version` in the package's files, on `main`.
    fn declare(&self, version: &str) {
        let repo = &self.repo;
        if self.file == "package.json" {
            repo.write(
                self.file,
                &format!("{{\n  \"name\": \"solo\",\n  \"version\": \"{version}\"\n}}\n"),
            );
        } else {
            repo.write(
                self.file,
                &format!(
                    "[package]\nname = \"solo\"\nversion = \"{version}\"\nedition = \"2024\"\n\
                     description = \"One\"\nlicense = \"MIT\"\n"
                ),
            );
            repo.run("cargo", &["update", "--workspace", "--offline"]);
        }
        repo.commit("Declare the version");
    }

    /// `goal` on the branch that `version` writes the release of `main` to.
    fn goal(&self, registry: &Registry) -> assert_cmd::assert::Assert {
        let repo = &self.repo;
        repo.git(&["checkout", "--quiet", "-B", "cutwater/release", "main"]);
        repo.cutwater().arg("version").assert().success();
        repo.commit("Release");
        let assert = repo
            .cutwater()
            .args(["goal", "--base", "main"])
            .env("PATH", registry.path())
            .assert();
        repo.git(&["checkout", "--quiet", "main"]);
        assert
    }
}

/// A unit under another name is new, and its first release is the version
/// its files declare. Where the package was released at that version under
/// the old name, `publish` would find it in the registry, publish nothing
/// and announce changes that no package holds, so `goal` refuses it. The
/// version in the files is what moves a first release.
#[test]
fn first_release_at_a_version_the_registry_holds_fails() {
    for (adapter, registry, location) in [
        (
            "npm",
            "the npm registry the environment configures",
            "package.json `version`",
        ),
        (
            "cargo",
            "the default Cargo registry",
            "Cargo.toml `package.version`",
        ),
    ] {
        let renamed = Renamed::new(adapter);
        let held = Registry::new(&[("solo", &["1.0.0"])]);
        renamed
            .goal(&held)
            .code(1)
            .stderr(contains(format!(
                "error: `core` would be released at 1.0.0, but {registry} holds that version"
            )))
            .stderr(contains(format!(
                "raise the version that {location} has on the default branch above 1.0.0: the \
                 first release of a unit is the version its files declare, whatever its \
                 changesets say"
            )));

        renamed.declare("1.1.0");
        renamed.goal(&held).success().stdout(contains(
            "This merge request releases:\n  core new -> 1.1.0\n",
        ));
    }
}

/// Only the registry tells whether a new unit's version is free, so without
/// its answer `goal` does not pass.
#[test]
fn first_release_needs_the_registry_s_answer() {
    let renamed = Renamed::new("cargo");
    let registry = Registry::new(&[]);
    registry.unanswered("solo", "error: the network is down\n");
    renamed.goal(&registry).code(1).stderr(contains(
        "error: cannot tell whether the default Cargo registry holds `core` 1.0.0, its first \
         release: `cargo info solo@1.0.0`: error: the network is down\n  give this job the \
         credentials that read the registry, or run it again once the registry answers",
    ));
}

/// A changeset does not move a unit's first release, so where its tag is
/// taken, or tags name a later version, `goal` says what does.
#[test]
fn first_release_whose_tag_is_taken_is_told_to_raise_its_files() {
    let renamed = Renamed::new("cargo");
    let registry = Registry::new(&[]);
    let raise = "raise the version that Cargo.toml `package.version` has on the default branch";
    renamed.repo.git(&["tag", "core-v1.0.0"]);
    renamed
        .goal(&registry)
        .code(1)
        .stderr(contains(
            "the release of `core` would be tagged `core-v1.0.0`",
        ))
        .stderr(contains("; Cargo.lock has to follow"))
        .stderr(contains(raise))
        .stderr(contains("changeset that leads").not());
    renamed.repo.git(&["tag", "--delete", "core-v1.0.0"]);
    renamed.repo.git(&["tag", "core-v1.2.0"]);
    renamed
        .goal(&registry)
        .code(1)
        .stderr(contains("name 1.2.0 already, a later version"))
        .stderr(contains(raise))
        .stderr(contains("changeset that leads").not());
}

/// A new member of a fixed group that was released takes the group's next
/// version, which changesets move and its own files do not.
#[test]
fn first_release_in_a_released_group_is_told_to_add_a_changeset() {
    let package = |name: &str, version: &str| {
        format!("{{\n  \"name\": \"{name}\",\n  \"version\": \"{version}\"\n}}\n")
    };
    let repo = Repo::with(
        "[npm]\ndiscover = true\ntag = \"{unit}-v{version}\"\n\n[[group]]\nname = \"kit\"\n\
         units = [\"ui\", \"web\"]\ntag = \"v{version}\"\n",
        &[
            (
                "package.json",
                "{\n  \"name\": \"root\",\n  \"private\": true,\n  \"workspaces\": [\"ui\", \"web\"]\n}\n",
            ),
            (
                ".cutwater/versions.toml",
                "[units]\nui = { version = \"1.0.0\", tag = \"v1.0.0\" }\n",
            ),
            ("ui/package.json", &package("ui", "1.0.0")),
            ("web/package.json", &package("web", "0.1.0")),
            (
                ".changeset/brave-lions-dance.md",
                &changeset(&[("web", "minor")], "Add."),
            ),
        ],
    );
    repo.git(&["checkout", "--quiet", "-b", "cutwater/release"]);
    repo.cutwater().arg("version").assert().success();
    repo.commit("Release");
    let registry = Registry::new(&[("ui", &["1.0.0"]), ("web", &["1.1.0"])]);
    repo.cutwater()
        .args(["goal", "--base", "main"])
        .env("PATH", registry.path())
        .assert()
        .code(1)
        .stderr(contains(
            "error: `web` would be released at 1.1.0, but the npm registry the environment configures \
             holds that version",
        ))
        .stderr(contains("add a changeset that leads to a version above 1.1.0"))
        .stderr(contains("raise the version").not());
}
