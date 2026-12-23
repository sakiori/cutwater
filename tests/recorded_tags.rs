//! The version manifest records the tag of each unit's release, so the
//! settings that name tags may change at any time: the released version
//! stays released under the tag it has, and the next release gets the new
//! name. A manifest that this version of the tool cannot read stops neither
//! where a merge request restored it; a release that lies before one needs
//! the unit's next release.

mod common;

use common::publish::{GitLab, TOKEN};
use common::{Registry, Repo};
use predicates::prelude::*;
use predicates::str::contains;

const MANIFEST: &str = ".cutwater/versions.toml";
const CONFIG: &str = ".cutwater/config.toml";
const OWN: &str = "{unit}-v{version}";
const PLAIN: &str = "v{version}";

/// Settings of units without an adapter: `own` with the tag template of
/// each, and `groups` with their members and tag template.
fn settings(own: &[(&str, &str)], groups: &[(&str, &[&str], &str)]) -> String {
    let unit = |name: &str| {
        format!("[[unit]]\nname = \"{name}\"\npath = \"{name}\"\nadapter = \"none\"\n")
    };
    let mut text = String::new();
    for (name, tag) in own {
        text.push_str(&format!("{}tag = \"{tag}\"\n", unit(name)));
    }
    for (name, members, tag) in groups {
        text.extend(members.iter().map(|member| unit(member)));
        text.push_str(&format!(
            "[[group]]\nname = \"{name}\"\nunits = {members:?}\ntag = \"{tag}\"\n"
        ));
    }
    text
}

/// The manifest with each unit released at 1.0.0 under its tag.
fn manifest(released: &[(&str, &str)]) -> String {
    let mut text = String::from("[units]\n");
    for (unit, tag) in released {
        text.push_str(&format!(
            "{unit} = {{ version = \"1.0.0\", tag = \"{tag}\" }}\n"
        ));
    }
    text
}

/// A repository with the directories of the units `a` to `d`, and with
/// `config` and `manifest` in its first commit.
fn repository(config: &str, manifest: &str) -> Repo {
    Repo::with(
        config,
        &[
            ("a/main.go", "package main\n"),
            ("b/main.go", "package main\n"),
            ("c/main.go", "package main\n"),
            ("d/main.go", "package main\n"),
            (MANIFEST, manifest),
        ],
    )
}

/// The tags the manifest records, one per unit in their order; `seeded` for
/// a unit without one.
fn tags(repo: &Repo) -> Vec<String> {
    repo.read(MANIFEST)
        .lines()
        .filter(|line| line.contains("version = "))
        .map(|line| match line.split_once("tag = \"") {
            Some((_, tag)) => tag.trim_end_matches("\" }").to_string(),
            None => "seeded".to_string(),
        })
        .collect()
}

/// Commits the working tree on a branch, checks it as a merge request into
/// `main`, and merges it.
fn land(repo: &Repo) -> assert_cmd::assert::Assert {
    repo.git(&["checkout", "--quiet", "-b", "change"]);
    repo.commit("Change the settings");
    let assert = repo.cutwater().args(["check", "--base", "main"]).assert();
    repo.git(&["checkout", "--quiet", "main"]);
    repo.git(&["merge", "--quiet", "--ff-only", "change"]);
    repo.git(&["branch", "--quiet", "--delete", "change"]);
    assert
}

fn publish(repo: &Repo, gitlab: &GitLab) -> assert_cmd::assert::Assert {
    repo.cutwater()
        .arg("publish")
        .env("PATH", Registry::new(&[]).path())
        .envs(repo.push_pipeline())
        .env("CI_SERVER_URL", gitlab.url())
        .env("CI_PROJECT_ID", "7")
        .env("CUTWATER_GITLAB_TOKEN", TOKEN)
        .assert()
}

/// `publish` finds the releases under `tags`, all on `commit`, and writes
/// nothing.
fn published(repo: &Repo, commit: &str, tags: &[&str]) {
    let mut gitlab = GitLab::new();
    for tag in tags {
        gitlab.tag(tag, commit, true);
    }
    let writes = gitlab.no_writes();
    let assert = publish(repo, &gitlab).success();
    let stderr = String::from_utf8_lossy(&assert.get_output().stderr).into_owned();
    assert_eq!(stderr, "", "{tags:?}");
    for write in writes {
        write.assert();
    }
}

/// Releases `unit` with a changeset, and says under which tags `publish`
/// released what the commit releases.
fn release(repo: &Repo, unit: &str) -> Vec<String> {
    repo.write(
        ".changeset/next.md",
        &format!("---\n\"{unit}\": minor\n---\n\nAdd.\n"),
    );
    repo.commit("Describe the change");
    repo.git(&["checkout", "--quiet", "-b", "cutwater/release"]);
    repo.cutwater().arg("version").assert().success();
    repo.commit("Release");
    repo.cutwater()
        .args(["goal", "--base", "main"])
        .assert()
        .success();
    repo.git(&["checkout", "--quiet", "main"]);
    repo.git(&["merge", "--quiet", "--ff-only", "cutwater/release"]);
    let head = repo.git(&["rev-parse", "HEAD"]);
    let mut gitlab = GitLab::new();
    for tag in tags(repo) {
        if tag.contains("1.0.0") {
            gitlab.tag(
                &tag,
                &repo.git(&["rev-list", "--max-parents=0", "HEAD"]),
                true,
            );
        } else {
            gitlab.no_tag(&tag);
        }
    }
    gitlab.packages(&[]);
    let (_, releases) = gitlab.releases();
    publish(repo, &gitlab).success();
    releases
        .json()
        .iter()
        .map(|release| {
            assert_eq!(release["ref"], head.as_str());
            release["tag_name"].as_str().unwrap().to_string()
        })
        .collect()
}

/// The settings and the released tags before a change, the settings after
/// it, and the tag that the next release of `a` gets.
type Change<'a> = (&'a str, String, &'a [(&'a str, &'a str)], String, &'a str);

/// Whatever becomes of the settings that name tags, `check` says nothing of
/// it, the released versions count as released under the tags they have,
/// and the next release gets the new name.
#[test]
fn settings_that_name_tags_change_freely() {
    let own = |name| (name, OWN);
    let changes: [Change; 7] = [
        (
            "a second unit is added",
            settings(&[("a", PLAIN)], &[]),
            &[("a", "v1.0.0")],
            settings(&[own("a"), own("b")], &[]),
            "a-v1.1.0",
        ),
        (
            "a template changes",
            settings(&[("a", PLAIN)], &[]),
            &[("a", "v1.0.0")],
            settings(&[("a", "{unit}/{version}")], &[]),
            "a/1.1.0",
        ),
        (
            "a unit joins a group",
            settings(&[own("a")], &[("g", &["b", "c"], PLAIN)]),
            &[("a", "a-v1.0.0"), ("b", "v1.0.0"), ("c", "v1.0.0")],
            settings(&[], &[("g", &["a", "b", "c"], PLAIN)]),
            "v1.1.0",
        ),
        (
            "a unit leaves a group",
            settings(&[], &[("g", &["a", "b", "c"], PLAIN)]),
            &[("a", "v1.0.0"), ("b", "v1.0.0"), ("c", "v1.0.0")],
            settings(&[own("a")], &[("g", &["b", "c"], PLAIN)]),
            "a-v1.1.0",
        ),
        (
            "a unit changes its group",
            settings(&[own("d")], &[("g", &["a", "b", "c"], PLAIN)]),
            &[
                ("a", "v1.0.0"),
                ("b", "v1.0.0"),
                ("c", "v1.0.0"),
                ("d", "d-v1.0.0"),
            ],
            settings(
                &[],
                &[("g", &["b", "c"], PLAIN), ("h", &["a", "d"], "h-{version}")],
            ),
            "h-1.1.0",
        ),
        (
            "a group is renamed",
            settings(&[], &[("g", &["a", "b"], "{group}-v{version}")]),
            &[("a", "g-v1.0.0"), ("b", "g-v1.0.0")],
            settings(&[], &[("tools", &["a", "b"], "{group}-v{version}")]),
            "tools-v1.1.0",
        ),
        (
            "two released units form a group",
            settings(&[own("a"), own("b")], &[]),
            &[("a", "a-v1.0.0"), ("b", "b-v1.0.0")],
            settings(&[], &[("g", &["a", "b"], PLAIN)]),
            "v1.1.0",
        ),
    ];
    for (change, before, released, after, next) in changes {
        let repo = repository(&before, &manifest(released));
        let commit = repo.git(&["rev-parse", "HEAD"]);
        let mut old: Vec<&str> = released.iter().map(|(_, tag)| *tag).collect();
        old.dedup();
        for tag in &old {
            repo.git(&["tag", tag]);
        }
        repo.write(CONFIG, &after);
        if change == "a second unit is added" {
            repo.cutwater()
                .args(["init", "--unit", "b", "--new", "b"])
                .assert()
                .success();
        }
        land(&repo).success().stderr("");
        published(&repo, &commit, &old);
        assert_eq!(release(&repo, "a"), [next], "{change}");
    }
}

/// The releases that an earlier version of the tool wrote into a manifest
/// that this one cannot read have no commit that tells them: the commit that
/// rewrites the entries changes them all and is none of their releases. The
/// next releases of the units have one.
#[test]
fn release_before_a_manifest_that_cannot_be_read_needs_the_next_release() {
    let settings = settings(&[("a", OWN), ("b", OWN)], &[]);
    let repo = repository(&settings, "[units]\na = \"0.9.0\"\nb = \"0.9.0\"\n");
    repo.write(MANIFEST, "[units]\na = \"1.0.0\"\nb = \"1.0.0\"\n");
    let earlier = repo.commit("Release");
    repo.git(&["tag", "a-v1.0.0", &earlier]);
    repo.git(&["tag", "b-v1.0.0", &earlier]);
    repo.write(MANIFEST, &manifest(&[("a", "a-v1.0.0"), ("b", "b-v1.0.0")]));
    let rewritten = repo.commit("Rewrite the manifest");
    repo.write("README.md", "later\n");
    repo.commit("Later work");

    let untold = format!(
        "cannot tell the release commit of a, b: the release lies before the commit {rewritten}, \
         where this version of cutwater cannot read .cutwater/versions.toml; add one changeset \
         that names each of these units, and every unit released since that commit whose release \
         is not finished"
    );
    let shallow = Repo::clone_of(&repo, &["--depth=1", "--branch=main"]);
    for clone in [&repo, &shallow] {
        let mut gitlab = GitLab::new();
        let writes = gitlab.no_writes();
        clone
            .cutwater()
            .arg("released")
            .assert()
            .code(2)
            .stdout("")
            .stderr(contains(untold.as_str()));
        publish(clone, &gitlab)
            .code(2)
            .stderr(contains(untold.as_str()));
        for write in writes {
            write.assert();
        }
    }

    repo.write(
        ".changeset/next.md",
        "---\n\"a\": patch\n\"b\": patch\n---\n\nRelease again.\n",
    );
    repo.cutwater().arg("version").assert().success();
    repo.commit("Release");
    repo.cutwater()
        .arg("released")
        .assert()
        .success()
        .stdout("a 1.0.1 none\nb 1.0.1 none\n");
}

/// Such a unit also stops the release of another one that was released after
/// the manifest was rewritten. Its pipeline cannot finish that release, and
/// one changeset for both brings the releases of both.
#[test]
fn unit_without_a_release_commit_stops_the_release_of_another_until_both_are_released() {
    let settings = settings(&[("a", OWN), ("b", OWN)], &[]);
    let repo = repository(&settings, "[units]\na = \"1.0.0\"\nb = \"1.0.0\"\n");
    repo.write(MANIFEST, &manifest(&[("a", "a-v1.0.0"), ("b", "b-v1.0.0")]));
    repo.commit("Rewrite the manifest");
    let release = |units: &str| {
        repo.write(
            ".changeset/next.md",
            &format!("---\n{units}---\n\nA change.\n"),
        );
        repo.cutwater().arg("version").assert().success();
        repo.commit("Release");
        repo.cutwater().arg("released").assert()
    };
    release("\"a\": minor\n")
        .code(2)
        .stdout("")
        .stderr(contains("cannot tell the release commit of b:"));
    let both = release("\"a\": patch\n\"b\": patch\n").success();
    let named = String::from_utf8(both.get_output().stdout.clone()).unwrap();
    assert!(
        named.contains("1.1.1") && named.contains("1.0.1"),
        "{named}"
    );
}

/// Merge requests that break the manifest in one commit and restore it in
/// the next leave its entries as they were, so `check` says nothing. The
/// release commit lies before them and stays the release commit, also in a
/// shallow clone, whose history is deepened as far as it takes: a tag
/// anywhere else is not taken for the release.
#[test]
fn broken_and_restored_manifest_keeps_the_guard_against_a_misplaced_tag() {
    let repo = repository(
        &settings(&[("a", PLAIN)], &[]),
        "[units]\na = { version = \"0.9.0\", tag = \"v0.9.0\" }\n",
    );
    let initial = repo.git(&["rev-parse", "HEAD"]);
    repo.write("README.md", "before the release\n");
    let earlier = repo.commit("Work before the release");
    // The release lands with a merge commit; the bot's own commit is not
    // the release commit.
    repo.git(&["checkout", "--quiet", "-b", "cutwater/release"]);
    repo.write(MANIFEST, &manifest(&[("a", "v1.0.0")]));
    let bot = repo.commit("Release");
    repo.git(&["checkout", "--quiet", "main"]);
    repo.git(&[
        "merge",
        "--quiet",
        "--no-ff",
        "--no-edit",
        "cutwater/release",
    ]);
    let release = repo.git(&["rev-parse", "HEAD"]);
    repo.write("README.md", "after the release\n");
    let later = repo.commit("Work after the release");
    repo.git(&["checkout", "--quiet", "-b", "change"]);
    repo.write(MANIFEST, "<<<<<<< HEAD\n");
    repo.commit("Break the manifest");
    repo.write(MANIFEST, &manifest(&[("a", "v1.0.0")]));
    let restored = repo.commit("Restore the manifest");
    repo.cutwater()
        .args(["check", "--base", "main"])
        .assert()
        .success()
        .stderr("");
    repo.git(&["checkout", "--quiet", "main"]);
    repo.git(&["merge", "--quiet", "--ff-only", "change"]);

    published(&repo, &release, &["v1.0.0"]);
    let shallow = || Repo::clone_of(&repo, &["--depth=1", "--branch=main"]);
    repo.git(&["tag", "v1.0.0", &release]);
    published(&shallow(), &release, &["v1.0.0"]);

    for tagged in [&initial, &earlier, &bot, &later, &restored] {
        repo.git(&["tag", "--force", "v1.0.0", tagged]);
        for clone in [None, Some(shallow())] {
            let mut gitlab = GitLab::new();
            gitlab.tag("v1.0.0", tagged, true);
            gitlab.pipeline(&release, "success");
            let writes = gitlab.no_writes();
            publish(clone.as_ref().unwrap_or(&repo), &gitlab)
                .code(1)
                .stderr(contains(format!(
                    "the tag `v1.0.0` points at {tagged}, but the release commit of `a` is \
                     {release}"
                )));
            for write in writes {
                write.assert();
            }
        }
    }
}

/// A base whose manifest cannot be read has nothing to compare with, so the
/// merge request that mends it passes, whatever is wrong with the base; the
/// project's tags judge its entries.
#[test]
fn base_with_an_unreadable_manifest_can_be_mended() {
    for broken in ["[units]\na = \"1.0.0\"\n", "<<<<<<< HEAD\n"] {
        let repo = repository(&settings(&[("a", PLAIN)], &[]), broken);
        repo.git(&["tag", "v1.0.0"]);
        repo.git(&["checkout", "--quiet", "-b", "mend"]);
        let run = |step: &str| {
            let run = repo.cutwater().args([step, "--base", "main"]).assert();
            run.stderr(contains(
                "warning: this version of cutwater cannot read .cutwater/versions.toml in the \
                 base commit",
            ))
        };
        repo.write(MANIFEST, &manifest(&[("a", "v1.0.0")]));
        repo.commit("Mend the manifest");
        run("check").success();
        run("goal")
            .success()
            .stdout(contains("This merge request releases no unit."));

        // A tag that the project lacks would leave `publish` without the
        // release.
        repo.write(MANIFEST, &manifest(&[("a", "a-v1.0.0")]));
        repo.commit("Record another tag");
        for step in ["check", "goal"] {
            run(step).code(1).stderr(contains(
                "error: the project does not have the tags that .cutwater/versions.toml \
                 records:\n  a: `a-v1.0.0`\n",
            ));
        }
    }
}

/// `goal` passes the first release under a new template, and refuses one
/// written before the template changed.
#[test]
fn goal_refuses_a_release_written_before_the_template_changed() {
    let repo = repository(
        &settings(&[("a", "a-{version}")], &[]),
        &manifest(&[("a", "v1.0.0")]),
    );
    repo.git(&["tag", "v1.0.0"]);
    repo.git(&["checkout", "--quiet", "-b", "cutwater/release"]);
    let goal = |tag: &str| {
        repo.write(
            MANIFEST,
            &format!("[units]\na = {{ version = \"1.1.0\", tag = \"{tag}\" }}\n"),
        );
        repo.commit("Release");
        repo.cutwater().args(["goal", "--base", "main"]).assert()
    };
    goal("a-1.1.0").success();
    goal("v1.1.0").code(1).stderr(contains(
        "records the tag `v1.1.0` for the release of `a`, but its tag template gives `a-1.1.0`",
    ));
}

/// A unit under another name is a new one: its entry goes with the next
/// release, and `init --unit` adds the new name from the tags it is given.
#[test]
fn renamed_unit_is_a_new_one() {
    let repo = repository(
        &settings(&[("a", PLAIN), ("c", OWN)], &[]),
        &manifest(&[("a", "v1.0.0")]),
    );
    repo.git(&["tag", "v1.0.0"]);
    let manifest = repo.read(MANIFEST);
    repo.write(
        MANIFEST,
        &format!("{manifest}c = {{ version = \"0.0.0\", seeded = true }}\n"),
    );
    repo.commit("Add c");
    repo.write(CONFIG, &settings(&[("b", PLAIN), ("c", OWN)], &[]));
    repo.cutwater()
        .args(["init", "--unit", "b"])
        .assert()
        .success()
        .stdout(contains("`b` 1.0.0, the highest version the tags"));
    land(&repo)
        .success()
        .stderr(contains("error").or(contains("warning")).not());
    assert_eq!(release(&repo, "b"), ["v1.1.0"]);
    assert!(!repo.read(MANIFEST).contains("\na = "));
}

/// A tag names one release. A template may give a unit's next release the
/// tag that another unit's last release has; `check` says so in the merge
/// request, before the default branch can plan no release.
#[test]
fn next_tag_that_another_release_has_is_refused_by_check() {
    let released = "[units]\na = { version = \"1.1.0\", tag = \"v1.1.0\" }\n\
                    b = { version = \"1.0.0\", tag = \"b-v1.0.0\" }\n";
    let repo = repository(&settings(&[("a", PLAIN), ("b", OWN)], &[]), released);
    repo.write(".changeset/next.md", "---\n\"b\": minor\n---\n\nAdd.\n");
    repo.commit("Describe the change");
    repo.git(&["checkout", "--quiet", "-b", "change"]);
    let check = |settings: &str| {
        repo.write(CONFIG, settings);
        repo.commit("Change the settings");
        repo.cutwater().args(["check", "--base", "main"]).assert()
    };
    check(&settings(&[("a", OWN), ("b", PLAIN)], &[]))
        .code(1)
        .stderr(contains(
            "unit `b` would be released at 1.1.0 under the tag `v1.1.0`, which is that of `a` \
             1.1.0; a tag names one release",
        ))
        .stderr(contains(
            "the first release of a unit takes the version its files declare",
        ));
    check(&settings(&[("a", OWN), ("b", "b/{version}")], &[]))
        .success()
        .stderr("");
}
