//! `channel` against a mock of GitLab's API: the tag a schedule cuts, what
//! the tag's pipeline takes from it, and what stops a release.

mod common;

use chrono::Utc;
use common::Repo;
use common::publish::{Bodies, GitLab, TOKEN};
use mockito::Mock;
use predicates::prelude::*;
use predicates::str::contains;
use serde_json::Value;

const CONFIG: &str = r#"[[channel]]
name = "nightly"
base = ".cutwater/upstream.toml"
tag = "v{base}-nightly.{date}.{n}"
"#;

const JOB_TOKEN: &str = "glcbt-integration-test-job-token";

/// The base file of a project that contains the release `release` of the
/// upstream `atlas`, the commit `commit`.
fn upstream(release: &str, commit: &str) -> String {
    format!(
        "name = \"atlas\"\n\n[release]\nversion = \"{release}\"\ntag = \"v{release}\"\ncommit = \"{commit}\"\n"
    )
}

/// GitLab with a bot of the access level `level` and the protected tags
/// `protected`, where no tag has a GitLab Release yet.
fn gitlab(level: u32, protected: &str) -> GitLab {
    let bot = r#"{"id": 1, "username": "release-bot"}"#;
    let mut gitlab = GitLab::with(bot, level, protected);
    gitlab.no_releases();
    gitlab
}

fn today() -> String {
    Utc::now().format("%Y%m%d").to_string()
}

/// The project on GitLab, whose code contains atlas 0.1.13, and a clone of
/// it as a pipeline of its default branch has it. Its history began as the
/// upstream's, so its first commit is one of atlas.
struct Project {
    origin: Repo,
    clone: Repo,
    gitlab: GitLab,
}

/// The first release of [`Project`], of an earlier day.
const FIRST: &str = "v0.1.14-nightly.20260901.1";

impl Project {
    /// The project after its release [`FIRST`], whose GitLab Release exists.
    fn released() -> Project {
        let origin = Repo::with(CONFIG, &[]);
        let clone = Repo::clone_of(&origin, &[]);
        let mut project = Project {
            origin,
            clone,
            gitlab: gitlab(40, "[]"),
        };
        project.update("0.1.13");
        project.check_out("main", &[]);
        project.tag(FIRST, true);
        project
    }

    /// Tags the tip of the default branch on GitLab, with a GitLab Release
    /// or without one.
    fn tag(&mut self, tag: &str, finished: bool) {
        self.origin.git(&["tag", "-a", "-m", tag, tag]);
        let commit = self.origin.git(&["rev-parse", "HEAD"]);
        self.gitlab.tag(tag, &commit, finished);
    }

    /// Lands a change on the default branch, and returns its commit.
    fn land(&self, subject: &str) -> String {
        self.origin.commit(subject)
    }

    /// The base file for the release `release` of atlas, whose commit is the
    /// first of the history.
    fn base(&self, release: &str) -> String {
        let commit = self.origin.git(&["rev-list", "--max-parents=0", "main"]);
        upstream(release, &commit)
    }

    /// Lands an update to the release `release` of atlas.
    fn update(&self, release: &str) -> String {
        self.origin
            .write(".cutwater/upstream.toml", &self.base(release));
        self.land(&format!("Update atlas to v{release}"))
    }

    /// The clone of a new pipeline, made with the extra `git clone`
    /// arguments, at `revision`.
    fn check_out(&mut self, revision: &str, args: &[&str]) {
        let mut clone = vec!["--branch", revision];
        clone.extend(args);
        self.clone = Repo::clone_of(&self.origin, &clone);
    }

    /// `channel <args>` in a job that has no token but its own.
    fn job(&self, args: &[&str]) -> assert_cmd::Command {
        let mut command = self.clone.cutwater();
        command
            .arg("channel")
            .args(args)
            .env("GITLAB_CI", "true")
            .env("CI_SERVER_URL", self.gitlab.url())
            .env("CI_PROJECT_ID", "7")
            .env("CI_JOB_TOKEN", JOB_TOKEN);
        command
    }

    /// `channel <args>` in the scheduled job of the default branch, which
    /// has the bot's token.
    fn scheduled(&self, args: &[&str]) -> assert_cmd::Command {
        let mut command = self.job(args);
        command
            .env("CI_COMMIT_BRANCH", "main")
            .env("CUTWATER_GITLAB_TOKEN", TOKEN);
        command
    }

    /// `channel <args>` in the pipeline of `tag`, which has no bot token.
    fn tagged(&self, tag: &str, args: &[&str]) -> assert_cmd::Command {
        let mut command = self.job(args);
        command.env("CI_COMMIT_TAG", tag);
        command
    }

    fn creates_tags(&mut self) -> (Mock, Bodies) {
        self.gitlab
            .capture("POST", "/api/v4/projects/7/repository/tags")
    }

    /// GitLab knows the token of [`Project::job`].
    fn takes_job_token(&mut self) {
        self.gitlab.job_token(JOB_TOKEN);
    }

    /// The newest pipeline of `tag`.
    fn pipeline(&mut self, tag: &str, status: &str) {
        self.gitlab.tag_pipeline(tag, status);
    }

    /// Runs `channel tag`, which creates one tag, and returns the fields of
    /// the request.
    fn cut(&mut self) -> Vec<(String, String)> {
        let (create, bodies) = self.creates_tags();
        self.scheduled(&["tag"]).assert().success();
        create.expect(1).assert();
        form_urlencoded::parse(&bodies.raw()[0])
            .into_owned()
            .collect()
    }
}

fn field<'a>(fields: &'a [(String, String)], name: &str) -> &'a str {
    fields
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
        .unwrap()
}

fn json(output: &assert_cmd::assert::Assert) -> Value {
    serde_json::from_slice(&output.get_output().stdout).unwrap()
}

#[test]
fn a_night_with_changes_tags_the_tip() {
    let mut project = Project::released();
    let tip = project.land("feat: search");
    let fields = project.cut();
    let version = format!("0.1.14-nightly.{}.1", today());
    assert_eq!(field(&fields, "tag_name"), format!("v{version}"));
    assert_eq!(field(&fields, "ref"), tip);
    assert_eq!(field(&fields, "message"), format!("Release {version}"));
    // Nothing is written into the repository.
    assert_eq!(project.clone.git(&["status", "--porcelain"]), "");
    assert_eq!(project.clone.git(&["tag", "--list"]), "");
}

#[test]
fn a_night_without_changes_tags_nothing() {
    let mut project = Project::released();
    let writes = project.gitlab.no_writes();
    project
        .scheduled(&["tag"])
        .assert()
        .success()
        .stdout(contains(format!("`{FIRST}`")).and(contains("nothing to tag")));
    for write in writes {
        write.assert();
    }
}

/// A release that is not finished is repaired in its pipeline, and the next
/// run finds it finished.
#[test]
fn an_unfinished_release_at_the_tip_fails_and_names_its_pipeline() {
    let mut project = Project::released();
    project.land("feat: search");
    let tag = "v0.1.14-nightly.20260902.1";
    project.tag(tag, false);
    project.pipeline(tag, "failed");
    let writes = project.gitlab.no_writes();
    project.scheduled(&["tag"]).assert().code(1).stderr(
        contains(format!("`{tag}`"))
            .and(contains("https://gitlab.example/acme/p/-/pipelines/41"))
            .and(contains("run its failed jobs again")),
    );
    project.pipeline(tag, "running");
    project
        .scheduled(&["tag"])
        .assert()
        .code(1)
        .stderr(contains("is `running`"));
    project.gitlab.no_tag_pipeline(tag);
    project
        .scheduled(&["tag"])
        .assert()
        .code(1)
        .stderr(contains("run a pipeline for the tag"));
    for write in writes {
        write.assert();
    }

    let commit = project.origin.git(&["rev-parse", "HEAD"]);
    project.gitlab.tag(tag, &commit, true);
    project.scheduled(&["tag"]).assert().success();
}

#[test]
fn the_second_release_of_a_day_takes_the_next_number() {
    let mut project = Project::released();
    project.land("feat: search");
    let first = format!("v0.1.14-nightly.{}.1", today());
    project.tag(&first, true);
    project.land("fix: search");
    let fields = project.cut();
    assert_eq!(
        field(&fields, "tag_name"),
        format!("v0.1.14-nightly.{}.2", today())
    );
}

#[test]
fn a_new_upstream_release_raises_the_base() {
    let mut project = Project::released();
    let today = today();
    project.land("feat: search");
    project.tag(&format!("v0.1.14-nightly.{today}.1"), true);
    project.update("0.2.0");
    let fields = project.cut();
    // The number is the day's, whatever the base.
    assert_eq!(
        field(&fields, "tag_name"),
        format!("v0.2.1-nightly.{today}.2")
    );
}

/// Whoever has a release installed would never be offered one that sorts
/// before it.
#[test]
fn a_release_that_sorts_before_an_earlier_one_is_refused() {
    let mut project = Project::released();
    let released = project.origin.git(&["rev-parse", "HEAD"]);
    project.update("0.1.12");
    let writes = project.gitlab.no_writes();
    project.scheduled(&["tag"]).assert().code(1).stderr(
        contains(format!("`v0.1.13-nightly.{}.1`", today()))
            .and(contains(format!("does not sort after `{FIRST}`")))
            .and(contains(released)),
    );
    // A tag of a later day, as a clock that was wrong leaves behind.
    project.update("0.1.13");
    project.tag("v0.1.14-nightly.29991231.1", true);
    project.update("0.1.20");
    project
        .scheduled(&["tag"])
        .assert()
        .code(1)
        .stderr(contains("2999123101"));
    for write in writes {
        write.assert();
    }
}

/// A job of an old pipeline that is run again tags the code of today, with
/// the settings of today.
#[test]
fn the_tag_goes_on_the_tip_of_the_default_branch_whatever_the_clone_holds() {
    for args in [&[][..], &["--depth", "1"]] {
        let mut project = Project::released();
        project.check_out("main", args);
        project.land("feat: search");
        let tip = project.update("0.2.0");
        let fields = project.cut();
        assert_eq!(field(&fields, "ref"), tip);
        assert_eq!(
            field(&fields, "tag_name"),
            format!("v0.2.1-nightly.{}.1", today())
        );
    }
}

/// A runner's clock may be wrong, and `check` measures the tag by GitLab's.
#[test]
fn the_day_is_that_of_gitlab_s_clock() {
    let mut project = Project::released();
    project.land("feat: search");
    let writes = project.gitlab.no_writes();
    for started in ["2026-09-05T23:59:58Z", "2026-09-06T00:59:58+01:00"] {
        project
            .scheduled(&["tag", "--dry-run"])
            .env("CI_JOB_STARTED_AT", started)
            .assert()
            .success()
            .stdout(contains("`v0.1.14-nightly.20260905.1`"));
    }
    project
        .scheduled(&["tag"])
        .env("CI_JOB_STARTED_AT", "yesterday")
        .assert()
        .code(2)
        .stderr(contains("CI_JOB_STARTED_AT"));
    for write in writes {
        write.assert();
    }
}

/// Another run lands between this one's two looks at `origin`: the next
/// number never goes to the older commit.
#[test]
fn a_run_that_is_overtaken_does_not_number_an_older_commit() {
    let mut project = Project::released();
    project.land("feat: search");
    let other = format!("v0.1.14-nightly.{}.1", today());
    let bin = Repo::new();
    bin.write(
        "git",
        &format!(
            "#!/bin/sh\nPATH='{path}'\ngit \"$@\"\ncode=$?\n\
             case \"$*\" in *ls-remote*)\n\
             if mkdir '{once}' 2>/dev/null; then\n\
             git -C '{origin}' commit --quiet --allow-empty -m 'fix: search' >&2\n\
             git -C '{origin}' tag {other} >&2\nfi;;\nesac\nexit $code\n",
            path = std::env::var("PATH").unwrap(),
            once = bin.path().join("once").display(),
            origin = project.origin.path().display(),
        ),
    );
    bin.executable("git");
    let (create, bodies) = project.creates_tags();
    project
        .scheduled(&["tag"])
        .env(
            "PATH",
            format!(
                "{}:{}",
                bin.path().display(),
                std::env::var("PATH").unwrap()
            ),
        )
        .assert()
        .success();
    create.expect(1).assert();
    let fields: Vec<(String, String)> = form_urlencoded::parse(&bodies.raw()[0])
        .into_owned()
        .collect();
    // GitLab refuses a name that exists.
    assert_eq!(field(&fields, "tag_name"), other);
    let tip = project.origin.git(&["rev-parse", "main"]);
    assert_eq!(field(&fields, "ref"), tip);
}

/// Only a warning needs GitLab's answers about it.
#[test]
fn an_unfinished_release_below_the_tip_that_gitlab_says_nothing_of_is_a_warning() {
    let mut project = Project::released();
    project.land("feat: search");
    let earlier = "v0.1.14-nightly.20260902.1";
    project.tag(earlier, false);
    project.land("fix: search");
    let (create, _) = project.creates_tags();
    let create = create.expect(2);
    project.gitlab.broken("/api/v4/projects/7/pipelines");
    project.scheduled(&["tag"]).assert().success().stderr(
        contains("warning:")
            .and(contains(format!("`{earlier}` has no GitLab Release")))
            .and(contains("cannot list the pipelines")),
    );
    project
        .gitlab
        .broken(&format!("/api/v4/projects/7/releases/{earlier}"));
    project
        .scheduled(&["tag"])
        .assert()
        .success()
        .stderr(contains("warning:").and(contains(format!(
            "whether the release of `{earlier}` is finished is unknown"
        ))));
    create.assert();
}

/// Its tag was deleted, and `check` would refuse the new one as finished.
#[test]
fn a_gitlab_release_of_the_next_tag_s_name_stops_the_tag() {
    let mut project = Project::released();
    project.land("feat: search");
    let next = format!("v0.1.14-nightly.{}.1", today());
    project.gitlab.get(
        &format!("/api/v4/projects/7/releases/{next}"),
        &format!(r#"{{"tag_name": "{next}"}}"#),
    );
    let writes = project.gitlab.no_writes();
    for args in [&["tag"][..], &["tag", "--dry-run"]] {
        project
            .scheduled(args)
            .assert()
            .code(1)
            .stderr(contains(format!("`{next}`")).and(contains("delete that Release")));
    }
    for write in writes {
        write.assert();
    }
}

#[test]
fn an_unfinished_release_below_the_tip_is_a_warning() {
    let mut project = Project::released();
    project.land("feat: search");
    let earlier = "v0.1.14-nightly.20260902.1";
    project.tag(earlier, false);
    project.pipeline(earlier, "failed");
    project.land("fix: search");
    let (create, _) = project.creates_tags();
    project.scheduled(&["tag"]).assert().success().stderr(
        contains("warning:")
            .and(contains(format!("`{earlier}`")))
            .and(contains("https://gitlab.example/acme/p/-/pipelines/41")),
    );
    create.expect(1).assert();
}

#[test]
fn only_the_bot_in_a_pipeline_of_the_default_branch_tags() {
    let mut project = Project::released();
    project.land("feat: search");
    let writes = project.gitlab.no_writes();
    project
        .scheduled(&["tag"])
        .env("CI_COMMIT_BRANCH", "topic")
        .assert()
        .code(2)
        .stderr(contains("pipelines of the default branch `main`"));
    project
        .scheduled(&["tag"])
        .env("CUTWATER_GITLAB_TOKEN", JOB_TOKEN)
        .assert()
        .code(2)
        .stderr(contains("starts no pipeline").and(contains(JOB_TOKEN).not()));
    for write in writes {
        write.assert();
    }
}

/// Another run was first, or GitLab made the tag and its answer was lost.
#[test]
fn a_refused_creation_is_judged_by_the_tag() {
    let mut project = Project::released();
    let tip = project.land("feat: search");
    let next = format!("v0.1.14-nightly.{}.1", today());
    project.gitlab.refuses_tags();
    project.gitlab.no_tag(&next);
    project
        .scheduled(&["tag"])
        .assert()
        .code(2)
        .stderr(contains(format!("cannot create the tag `{next}`")));
    project.gitlab.tag(&next, &"b".repeat(40), false);
    project
        .scheduled(&["tag"])
        .assert()
        .code(2)
        .stderr(contains(format!("cannot create the tag `{next}`")));
    project.gitlab.tag(&next, &tip, false);
    project
        .scheduled(&["tag"])
        .assert()
        .success()
        .stdout(contains(format!("`{next}`")));
}

#[test]
fn a_dry_run_says_what_it_would_do_and_whether_the_bot_may() {
    let mut project = Project::released();
    let writes = project.gitlab.no_writes();
    // Nothing is due, and the token is checked all the same. A rehearsal
    // runs on any protected branch.
    project
        .scheduled(&["tag", "--dry-run"])
        .env("CI_COMMIT_BRANCH", "topic")
        .assert()
        .success()
        .stdout(contains("nothing to tag").and(contains("`release-bot` may create")));
    project.land("feat: search");
    let next = format!("v0.1.14-nightly.{}.1", today());
    project
        .scheduled(&["tag", "--dry-run"])
        .assert()
        .success()
        .stdout(contains(format!("Would create the tag `{next}`")));
    for write in writes {
        write.assert();
    }

    let rule = |level: u32| {
        format!(r#"[{{"name": "v*", "create_access_levels": [{{"access_level": {level}}}]}}]"#)
    };
    let first = project
        .origin
        .git(&["rev-parse", &format!("{FIRST}^{{commit}}")]);
    project.gitlab = gitlab(30, &rule(40));
    project.gitlab.tag(FIRST, &first, true);
    project
        .scheduled(&["tag", "--dry-run"])
        .assert()
        .code(1)
        .stderr(contains(format!("may not create the tag `{next}`")).and(contains("`v*`")));
    project.gitlab = gitlab(20, "[]");
    project.gitlab.tag(FIRST, &first, true);
    project
        .scheduled(&["tag", "--dry-run"])
        .assert()
        .code(1)
        .stderr(contains("Reporter"));
}

/// A token that only reads would fail the night with a 403.
#[test]
fn a_dry_run_checks_the_scope_of_the_token() {
    let mut project = Project::released();
    project.gitlab.scopes(r#"["read_api", "read_user"]"#);
    project
        .scheduled(&["tag", "--dry-run"])
        .assert()
        .code(1)
        .stdout(contains("may create").not())
        .stderr(contains("read_api, read_user").and(contains("needs the scope `api`")));
    // GitLab keeps the permissions of a fine-grained token apart, and may
    // not let it read itself.
    project.gitlab.scopes(r#"["granular"]"#);
    project
        .scheduled(&["tag", "--dry-run"])
        .assert()
        .success()
        .stderr(contains("warning:").and(contains("fine-grained")));
    project
        .gitlab
        .missing("/api/v4/personal_access_tokens/self");
    project
        .scheduled(&["tag", "--dry-run"])
        .assert()
        .success()
        .stderr(contains("warning:").and(contains("does not tell the scopes")));
}

#[test]
fn next_says_where_the_channel_stands() {
    let mut project = Project::released();
    project.takes_job_token();
    let tip = project.origin.git(&["rev-parse", "HEAD"]);
    let output = project.job(&["next", "--json"]).assert().success();
    let state = json(&output);
    assert_eq!(state["channel"], "nightly");
    assert_eq!(state["tip"], tip.as_str());
    assert_eq!(state["base"], "0.1.14");
    assert_eq!(state["upstream"]["release"]["version"], "0.1.13");
    assert_eq!(state["release"], FIRST);
    assert_eq!(state["published"], true);
    assert_eq!(state["next"], Value::Null);
    // A shell job reads the one line without a JSON parser.
    let text = String::from_utf8_lossy(&output.get_output().stdout).into_owned();
    assert!(text.contains("\n  \"published\": true,\n"), "{text}");

    project.land("feat: search");
    let tag = "v0.1.14-nightly.20260902.1";
    project.tag(tag, false);
    let state = json(&project.job(&["next", "--json"]).assert().success());
    assert_eq!(state["release"], tag);
    assert_eq!(state["published"], false);

    project.land("fix: search");
    let state = json(&project.job(&["next", "--json"]).assert().success());
    assert_eq!(state["release"], Value::Null);
    assert_eq!(state["published"], Value::Null);
    assert_eq!(state["next"], format!("v0.1.14-nightly.{}.1", today()));
    assert_eq!(state["unfinished"], tag);
    project
        .job(&["next"])
        .assert()
        .success()
        .stdout(contains(format!("v0.1.14-nightly.{}.1", today())).and(contains("atlas 0.1.13")));
}

#[test]
fn next_without_gitlab_leaves_open_whether_a_release_is_finished() {
    let project = Project::released();
    let mut command = project.clone.cutwater();
    let output = command
        .args(["channel", "next", "--json"])
        .assert()
        .success()
        .stderr(contains("warning:"));
    let state = json(&output);
    assert_eq!(state["release"], FIRST);
    assert_eq!(state["published"], Value::Null);
}

/// The project with the release `v0.1.14-nightly.20260902.1` of a second
/// change, unfinished, in the clone of the tag's pipeline.
fn in_tag_pipeline(args: &[&str]) -> (Project, &'static str) {
    let mut project = Project::released();
    project.takes_job_token();
    project.land("feat: search");
    let tag = "v0.1.14-nightly.20260902.1";
    project.tag(tag, false);
    project.check_out(tag, args);
    (project, tag)
}

#[test]
fn check_passes_the_tag_of_its_pipeline() {
    for args in [&[][..], &["--depth", "1"]] {
        let (project, tag) = in_tag_pipeline(args);
        // Changes that land meanwhile are the next release's.
        project.land("fix: search");
        project
            .tagged(tag, &["check"])
            .assert()
            .success()
            .stdout(contains(format!("`{tag}` may be released")));
        project.job(&["check", tag]).assert().success();
    }
}

#[test]
fn check_refuses_a_tag_that_is_no_release_of_the_channel() {
    let (project, _) = in_tag_pipeline(&[]);
    for tag in [
        "v0.1.14-nightly.20260902.0",
        "v0.1.14-nightly.20260902.100",
        "v0.1.14-nightly.20260230.1",
        "v0.1.14-beta.20260902.1",
        "v0.1.14",
    ] {
        project
            .tagged(tag, &["check"])
            .assert()
            .code(1)
            .stderr(contains(format!("`{tag}`")).and(contains("v{base}-nightly.{date}.{n}")));
    }
}

#[test]
fn check_names_every_problem_of_a_tag() {
    let (mut project, _) = in_tag_pipeline(&[]);
    // Off the default branch, with another base, below the last release.
    project.origin.git(&["checkout", "--quiet", "-b", "topic"]);
    project.land("wip");
    let stray = "v0.1.13-nightly.20260831.1";
    project.tag(stray, false);
    project.origin.git(&["checkout", "--quiet", "main"]);
    project.check_out(stray, &[]);
    project.tagged(stray, &["check"]).assert().code(1).stderr(
        contains("first-parent history of `main`")
            .and(contains("base 0.1.13"))
            .and(contains("atlas 0.1.13"))
            .and(contains("does not sort after `v0.1.14-nightly.20260902.1`")),
    );
    // A tag that is not on the commit the pipeline checked out, or nowhere.
    project
        .tagged(FIRST, &["check"])
        .assert()
        .code(1)
        .stderr(contains("points at"));
    project
        .tagged("v0.1.14-nightly.20260903.1", &["check"])
        .assert()
        .code(1)
        .stderr(contains("has no tag"));
}

#[test]
fn check_refuses_a_merged_branch_s_commit() {
    let (mut project, _) = in_tag_pipeline(&[]);
    project.origin.git(&["checkout", "--quiet", "-b", "topic"]);
    project.land("wip");
    let tag = "v0.1.14-nightly.20260903.1";
    project.tag(tag, false);
    project.origin.git(&["checkout", "--quiet", "main"]);
    project
        .origin
        .git(&["merge", "--quiet", "--no-ff", "-m", "Merge topic", "topic"]);
    for args in [&[][..], &["--depth", "1"]] {
        project.check_out(tag, args);
        project
            .tagged(tag, &["check"])
            .assert()
            .code(1)
            .stderr(contains("first-parent history of `main`"));
    }
}

/// A finished release is never built again, and one that a later release
/// overtook would reach people after it.
#[test]
fn check_refuses_a_finished_release_and_an_overtaken_one() {
    let (mut project, tag) = in_tag_pipeline(&[]);
    project.land("fix: search");
    project.tag("v0.1.14-nightly.20260903.1", false);
    project
        .tagged(tag, &["check"])
        .assert()
        .code(1)
        .stderr(contains("does not sort after `v0.1.14-nightly.20260903.1`"));

    let mut project = Project::released();
    project.takes_job_token();
    project
        .tagged(FIRST, &["check"])
        .assert()
        .code(1)
        .stderr(contains("has its GitLab Release already"));
}

/// GitLab answers alike for a project whose releases it hides and for a tag
/// without one.
#[test]
fn check_needs_to_see_the_project_s_releases() {
    let (mut project, tag) = in_tag_pipeline(&[]);
    project.gitlab.missing("/api/v4/projects/7/releases");
    project
        .tagged(tag, &["check"])
        .assert()
        .code(2)
        .stderr(contains("does not show the project's releases").and(contains("CI_JOB_TOKEN")));
}

/// A tag of a later day would stop the channel until that day.
#[test]
fn check_refuses_a_day_that_had_not_begun() {
    let mut project = Project::released();
    project.takes_job_token();
    project.land("feat: search");
    let tag = "v0.1.14-nightly.20271222.1";
    project.tag(tag, false);
    project.check_out(tag, &[]);
    for (created, passes) in [
        ("2026-12-22T03:10:25Z", false),
        ("2027-12-21T23:59:59Z", false),
        ("2027-12-22T00:30:00+01:00", false),
        ("2027-12-22T00:00:00Z", true),
        // The pipeline is run again later.
        ("2027-12-25T12:00:00Z", true),
    ] {
        let assert = project
            .tagged(tag, &["check"])
            .env("CI_PIPELINE_CREATED_AT", created)
            .assert();
        if passes {
            assert.success();
        } else {
            assert.code(1).stderr(contains("had not begun"));
        }
    }
}

/// Whoever has the earlier release would lose the changes between the two.
#[test]
fn check_refuses_a_later_release_of_an_older_commit() {
    let mut project = Project::released();
    project.takes_job_token();
    let older = project.land("feat: search");
    let newer = project.land("fix: search");
    project.tag("v0.1.14-nightly.20260902.1", false);
    let tag = "v0.1.14-nightly.20260902.2";
    project.origin.git(&["tag", tag, &older]);
    for args in [&[][..], &["--depth", "1"]] {
        project.check_out(tag, args);
        project.tagged(tag, &["check"]).assert().code(1).stderr(
            contains("`v0.1.14-nightly.20260902.1`")
                .and(contains(newer.as_str()))
                .and(contains("a later commit of the default branch")),
        );
    }
}

/// Of two tags on one commit, as two runs around midnight leave them, the
/// higher is the release, unless the lower one is finished already.
#[test]
fn check_passes_the_highest_release_of_a_commit_once() {
    let (mut project, first) = in_tag_pipeline(&[]);
    let second = "v0.1.14-nightly.20260903.1";
    project.tag(second, false);
    project
        .tagged(first, &["check"])
        .assert()
        .code(1)
        .stderr(contains(format!("does not sort after `{second}`")));
    project.tagged(second, &["check"]).assert().success();
    project.pipeline(second, "running");
    project
        .scheduled(&["tag"])
        .assert()
        .code(1)
        .stderr(contains(format!("`{second}` has no GitLab Release")));

    // The first was finished before the second passed.
    let commit = project.origin.git(&["rev-parse", "HEAD"]);
    project.gitlab.tag(first, &commit, true);
    project
        .tagged(second, &["check"])
        .assert()
        .code(1)
        .stderr(contains(format!(
            "its commit is released already, as `{first}`"
        )));
    project
        .scheduled(&["tag"])
        .assert()
        .success()
        .stdout(contains(format!("finished release `{first}`")));
    let state = json(&project.job(&["next", "--json"]).assert().success());
    assert_eq!(state["release"], first);
    assert_eq!(state["published"], true);
}

/// The second `check`, before the publication, stops a release that passed
/// the first and was overtaken while it was built.
#[test]
fn check_refuses_a_release_that_was_overtaken_while_it_was_built() {
    for same_commit in [true, false] {
        let (mut project, first) = in_tag_pipeline(&[]);
        project.tagged(first, &["check"]).assert().success();
        if !same_commit {
            project.land("fix: search");
        }
        let second = "v0.1.14-nightly.20260903.1";
        project.tag(second, true);
        project
            .tagged(first, &["check"])
            .assert()
            .code(1)
            .stderr(contains(format!("does not sort after `{second}`")));
    }
}

/// The tip's only tag can never be released, as a higher one stands on an
/// older commit: the tip takes the next number, and `check` passes it.
#[test]
fn a_tip_whose_release_was_overtaken_takes_the_next_number() {
    let mut project = Project::released();
    project.takes_job_token();
    let older = project.land("feat: search");
    let tip = project.land("fix: search");
    let (lower, higher) = ("v0.1.14-nightly.20260902.1", "v0.1.14-nightly.20260903.1");
    project.tag(lower, false);
    project.origin.git(&["tag", higher, &older]);
    for tag in [lower, higher] {
        project.check_out(tag, &[]);
        project.tagged(tag, &["check"]).assert().code(1);
    }
    let next = format!("v0.1.14-nightly.{}.1", today());
    let state = json(&project.job(&["next", "--json"]).assert().success());
    assert_eq!(state["release"], Value::Null);
    assert_eq!(state["next"], next);
    assert_eq!(state["unfinished"], higher);
    let fields = project.cut();
    assert_eq!(field(&fields, "tag_name"), next);
    assert_eq!(field(&fields, "ref"), tip);

    project.tag(&next, false);
    project.check_out(&next, &[]);
    project.tagged(&next, &["check"]).assert().success();
    // Its notes begin below its commit, whose other tag released nothing.
    project
        .tagged(&next, &["notes"])
        .assert()
        .success()
        .stdout(format!("Changes since {higher}:\n\n- fix: search\n"));

    // With the lower one finished, there is nothing left to release.
    project.gitlab.tag(lower, &tip, true);
    let state = json(&project.job(&["next", "--json"]).assert().success());
    assert_eq!(state["release"], lower);
}

/// A tag of another base on the same day has the same build number, so the
/// tip's is not above it, though its version is.
#[test]
fn a_tip_whose_build_number_is_taken_takes_the_next_number() {
    let mut project = Project::released();
    project.takes_job_token();
    let day = today();
    let older = project.land("feat: search");
    project.update("0.2.0");
    project.tag(&format!("v0.2.1-nightly.{day}.1"), false);
    project
        .origin
        .git(&["tag", &format!("v0.1.14-nightly.{day}.1"), &older]);
    let state = json(&project.job(&["next", "--json"]).assert().success());
    assert_eq!(state["next"], format!("v0.2.1-nightly.{day}.2"));
}

#[test]
fn version_is_the_tag_s_and_needs_neither_gitlab_nor_origin() {
    let (project, tag) = in_tag_pipeline(&["--depth", "1"]);
    project.clone.git(&["remote", "remove", "origin"]);
    let mut command = project.clone.cutwater();
    command
        .args(["channel", "version", "--dotenv", "version.env"])
        .env("CI_COMMIT_TAG", tag)
        .assert()
        .success()
        .stdout("0.1.14-nightly.20260902.1\n");
    assert_eq!(
        project.clone.read("version.env"),
        "CUTWATER_CHANNEL_VERSION=0.1.14-nightly.20260902.1\n\
         CUTWATER_CHANNEL_TAG=v0.1.14-nightly.20260902.1\n"
    );
    project
        .tagged("v0.1.14", &["version"])
        .assert()
        .code(2)
        .stderr(contains("`v0.1.14`"));
}

/// Every job of a rehearsal computes the version of the day its pipeline
/// began, also after midnight.
#[test]
fn a_rehearsal_has_the_number_0_of_its_day() {
    let project = Project::released();
    let rehearse = |created: Option<&str>| {
        let mut command = project.job(&["version", "--dotenv", "version.env"]);
        if let Some(created) = created {
            command.env("CI_PIPELINE_CREATED_AT", created);
        }
        command
    };
    rehearse(Some("2026-12-22T23:59:58Z"))
        .assert()
        .success()
        .stdout("0.1.14-nightly.20261222.0\n");
    assert_eq!(
        project.clone.read("version.env"),
        "CUTWATER_CHANNEL_VERSION=0.1.14-nightly.20261222.0\n"
    );
    rehearse(Some("2026-12-23T00:30:00+01:00"))
        .assert()
        .success()
        .stdout("0.1.14-nightly.20261222.0\n");
    rehearse(None)
        .assert()
        .success()
        .stdout(format!("0.1.14-nightly.{}.0\n", today()));
    rehearse(Some("yesterday"))
        .assert()
        .code(2)
        .stderr(contains("CI_PIPELINE_CREATED_AT"));
}

/// The project of an upstream whose history it holds: each update merges
/// commits of the branch `atlas`.
struct Fork(Project);

impl Fork {
    /// The project that contains atlas 0.1.13, released as [`FIRST`].
    fn released() -> Fork {
        let origin = Repo::with(CONFIG, &[]);
        origin.git(&["branch", "atlas"]);
        let clone = Repo::clone_of(&origin, &[]);
        let gitlab = gitlab(40, "[]");
        let mut fork = Fork(Project {
            origin,
            clone,
            gitlab,
        });
        let release = fork.upstream_commit("atlas: before the release");
        fork.take(&upstream("0.1.13", &release), "Update atlas to v0.1.13");
        fork.0.tag(FIRST, true);
        fork
    }

    fn git(&self, args: &[&str]) -> String {
        self.0.origin.git(args)
    }

    /// A commit of the upstream's own.
    fn upstream_commit(&self, subject: &str) -> String {
        self.git(&["checkout", "--quiet", "atlas"]);
        let commit = self.0.land(subject);
        self.git(&["checkout", "--quiet", "main"]);
        commit
    }

    /// Takes the tip of `atlas` in on a branch, as a tool does that writes the
    /// base file in a commit of its own, with a fix of the project's own
    /// there, while a change lands on the default branch, and then lands the
    /// branch by a merge of the two.
    fn take(&self, base: &str, subject: &str) {
        self.git(&["checkout", "--quiet", "-b", "update"]);
        self.git(&["merge", "--quiet", "--no-ff", "-m", "Merge atlas", "atlas"]);
        self.0.origin.write(".cutwater/upstream.toml", base);
        self.0.land("sync(atlas): record atlas");
        self.0.origin.write("fix.txt", subject);
        self.0.land(subject);
        self.git(&["checkout", "--quiet", "main"]);
        self.0.land(&format!("feat: beside \"{subject}\""));
        self.git(&[
            "merge",
            "--quiet",
            "--no-ff",
            "-m",
            "catch-up: merge",
            "update",
        ]);
        self.git(&["branch", "--quiet", "--delete", "update"]);
    }

    /// The notes of `tag`, in a full and in a shallow clone of its pipeline.
    fn notes(&mut self, tag: &str) -> String {
        let [full, shallow] = [&[][..], &["--depth", "1"]].map(|args| {
            self.0.check_out(tag, args);
            let assert = self.0.tagged(tag, &["notes"]).assert().success().stderr("");
            String::from_utf8(assert.get_output().stdout.clone()).unwrap()
        });
        assert_eq!(full, shallow);
        full
    }
}

#[test]
fn notes_list_the_project_s_changes_since_the_previous_release() {
    let mut fork = Fork::released();
    fork.0.land("feat: search");
    fork.git(&["checkout", "--quiet", "-b", "topic"]);
    fork.0.land("fix: sort by date");
    fork.git(&["checkout", "--quiet", "main"]);
    fork.git(&["merge", "--quiet", "--no-ff", "-m", "Merge topic", "topic"]);
    let second = "v0.1.14-nightly.20260902.1";
    fork.0.tag(second, false);
    assert_eq!(
        fork.notes(second),
        format!("Changes since {FIRST}:\n\n- fix: sort by date\n- feat: search\n")
    );
    assert_eq!(
        fork.notes(FIRST),
        "This is the first release of the channel `nightly`.\n"
    );
}

/// The upstream's commits are not the project's changes, and what the
/// project did to take them in is, wherever it did it.
#[test]
fn notes_of_an_update_name_it_and_leave_the_upstream_s_commits_out() {
    let mut fork = Fork::released();
    // Beyond the newest release, to a build of the upstream.
    let release = fork.git(&["rev-parse", "atlas"]);
    fork.upstream_commit("atlas: after the release");
    let taken = fork.upstream_commit("atlas: a later change");
    let base = upstream("0.1.13", &release);
    fork.take(
        &format!("{base}\n[taken]\ncommit = \"{taken}\"\ntag = \"v0.1.14-pre.7\"\n"),
        "fix: search follows atlas",
    );
    let second = "v0.1.14-nightly.20260902.1";
    fork.0.tag(second, false);
    assert_eq!(
        fork.notes(second),
        format!(
            "Updates atlas from `v0.1.13` to `v0.1.14-pre.7`.\n\n\
             Changes since {FIRST}:\n\n\
             - fix: search follows atlas\n\
             - feat: beside \"fix: search follows atlas\"\n"
        )
    );

    // To a commit without a tag, past a new release.
    let release = fork.upstream_commit("atlas: 0.2.0");
    let taken = fork.upstream_commit("atlas: after 0.2.0");
    let base = upstream("0.2.0", &release);
    fork.take(
        &format!("{base}\n[taken]\ncommit = \"{taken}\"\n"),
        "fix: more",
    );
    let third = "v0.2.1-nightly.20260903.1";
    fork.0.tag(third, false);
    let notes = fork.notes(third);
    assert!(
        notes.starts_with(&format!(
            "Updates atlas from `v0.1.14-pre.7` to `{}`, past its release 0.2.0.\n\n",
            &taken[..12]
        )),
        "{notes}"
    );
    assert!(!notes.contains("atlas: "), "{notes}");
}

/// A base file that names, as the release or as the state taken, a commit
/// that the code of [`Fork`] does not contain: one of a branch of `origin`,
/// as before an update lands, or one that `origin` does not have. With the
/// tag it would lead to.
fn wrong_bases(fork: &Fork) -> [(String, String, &'static str); 4] {
    let release = fork.git(&["rev-parse", "atlas"]);
    let ahead = fork.upstream_commit("atlas: 0.2.0");
    let nowhere = "b".repeat(40);
    let base = upstream("0.1.13", &release);
    let taken = |commit: &str| format!("{base}\n[taken]\ncommit = \"{commit}\"\n");
    let (next, same) = ("v0.2.1-nightly.20260902.1", "v0.1.14-nightly.20260902.1");
    [
        (upstream("0.2.0", &ahead), ahead.clone(), next),
        (upstream("0.2.0", &nowhere), nowhere.clone(), next),
        (taken(&ahead), ahead.clone(), same),
        (taken(&nowhere), nowhere.clone(), same),
    ]
}

/// The base would follow from a release that the code does not contain, and
/// never fall again.
#[test]
fn a_base_file_that_names_what_the_code_lacks_stops_the_channel_before_a_tag() {
    let mut fork = Fork::released();
    fork.0.takes_job_token();
    let writes = fork.0.gitlab.no_writes();
    for (base, named, _) in wrong_bases(&fork) {
        fork.0.origin.write(".cutwater/upstream.toml", &base);
        fork.0.land("chore: the base file");
        let says = || contains(named.as_str()).and(contains(".cutwater/upstream.toml"));
        fork.0.check_out("main", &[]);
        fork.0.job(&["next"]).assert().code(1).stderr(says());
        fork.0.check_out("main", &["--depth", "1"]);
        fork.0.scheduled(&["tag"]).assert().code(1).stderr(says());
    }
    for write in writes {
        write.assert();
    }
}

/// Whoever made the tag.
#[test]
fn check_refuses_a_base_file_that_names_what_the_code_lacks() {
    let mut fork = Fork::released();
    fork.0.takes_job_token();
    for (base, named, tag) in wrong_bases(&fork) {
        fork.0.origin.write(".cutwater/upstream.toml", &base);
        fork.0.land("chore: the base file");
        fork.git(&["tag", tag]);
        for args in [&[][..], &["--depth", "1"]] {
            fork.0.check_out(tag, args);
            fork.0
                .tagged(tag, &["check"])
                .assert()
                .code(1)
                .stderr(contains(named.as_str()).and(contains(".cutwater/upstream.toml")));
        }
        fork.git(&["tag", "--delete", tag]);
    }
}

/// A squash brings the upstream's code in without its history, so the commit
/// of its release is no part of the project's, whether `origin` has it on
/// another branch or nowhere, and whatever the release before named.
#[test]
fn a_squashed_upstream_stops_the_channel() {
    for elsewhere in [false, true] {
        let mut project = Project::released();
        project.takes_job_token();
        let base = upstream("0.1.13", &"c".repeat(40));
        project.origin.write(".cutwater/upstream.toml", &base);
        project.land("Squash atlas v0.1.13");
        project.tag("v0.1.14-nightly.20260902.1", true);
        let release = if elsewhere {
            project.origin.git(&["checkout", "--quiet", "-b", "atlas"]);
            let release = project.land("atlas: 0.2.0");
            project.origin.git(&["checkout", "--quiet", "main"]);
            release
        } else {
            "b".repeat(40)
        };
        project
            .origin
            .write(".cutwater/upstream.toml", &upstream("0.2.0", &release));
        project.land("Squash atlas v0.2.0");
        let says = || {
            contains(format!(
                "`release.commit` in .cutwater/upstream.toml is {release}"
            ))
            .and(contains("merge atlas with its history"))
            .and(contains("warning:").not())
        };
        let writes = project.gitlab.no_writes();
        project.check_out("main", &["--depth", "1"]);
        for args in [&["tag"][..], &["tag", "--dry-run"], &["next"]] {
            project.scheduled(args).assert().code(1).stderr(says());
        }
        for write in writes {
            write.assert();
        }
        let tag = "v0.2.1-nightly.20260903.1";
        project.tag(tag, false);
        project.check_out(tag, &["--depth", "1"]);
        project
            .tagged(tag, &["check"])
            .assert()
            .code(1)
            .stderr(says());
    }
}

/// Whoever took the update in forgot the file. A branch of the project's own
/// that began at a commit of the upstream looks the same, so the release
/// goes on.
#[test]
fn an_update_that_the_base_file_does_not_name_is_a_warning() {
    let mut fork = Fork::released();
    let base = fork.0.origin.read(".cutwater/upstream.toml");
    fork.upstream_commit("atlas: more");
    fork.upstream_commit("atlas: still more");
    fork.take(&base, "fix: search follows atlas");
    let warning = || {
        contains("warning: 2 of the commits since").and(contains(
            "an update from atlas do that .cutwater/upstream.toml does not name",
        ))
    };
    for args in [&[][..], &["--depth", "1"]] {
        fork.0.check_out("main", args);
        let next = fork.0.scheduled(&["tag", "--dry-run"]).assert();
        next.success().stderr(warning());
    }
    let tag = "v0.1.14-nightly.20260902.1";
    fork.0.tag(tag, false);
    fork.0.check_out(tag, &[]);
    fork.0
        .tagged(tag, &["notes"])
        .assert()
        .success()
        .stdout(contains("- atlas: more"))
        .stderr(warning());
}

/// A commit that writes the base file alone says what the line above the
/// changes says; one that changes something else as well is a change, as
/// is one that changes another file of the same name.
#[test]
fn notes_leave_out_the_commits_of_the_base_file_alone() {
    let mut fork = Fork::released();
    let release = fork.git(&["rev-parse", "atlas"]);
    let base = upstream("0.1.13", &release);
    let file = ".cutwater/upstream.toml";
    fork.0.origin.write(file, &format!("# By hand.\n{base}"));
    fork.0.land("chore: a comment");
    let second = "v0.1.14-nightly.20260902.1";
    fork.0.tag(second, false);
    fork.0.origin.write(file, &base);
    fork.0.origin.write("search.txt", "search\n");
    fork.0.land("feat: search, and no comment");
    fork.0.origin.write("packages/upstream.toml", &base);
    fork.0.land("feat: a file of the same name");
    let third = "v0.1.14-nightly.20260903.1";
    fork.0.tag(third, false);
    assert_eq!(
        fork.notes(second),
        format!("The project changed nothing of its own since {FIRST}.\n")
    );
    assert_eq!(
        fork.notes(third),
        format!(
            "Changes since {second}:\n\n\
             - feat: a file of the same name\n\
             - feat: search, and no comment\n"
        )
    );
}

/// The base file goes back to the state before, and the upstream's commits
/// stay in the history.
#[test]
fn notes_leave_out_an_update_that_was_reverted() {
    let mut fork = Fork::released();
    let release = fork.upstream_commit("atlas: 0.2.0");
    fork.take(&upstream("0.2.0", &release), "fix: search follows atlas");
    fork.git(&["revert", "--mainline", "1", "--no-edit", "HEAD"]);
    let tag = "v0.1.14-nightly.20260902.1";
    fork.0.tag(tag, false);
    assert_eq!(
        fork.notes(tag),
        format!(
            "Changes since {FIRST}:\n\n\
             - Revert \"catch-up: merge\"\n\
             - fix: search follows atlas\n\
             - feat: beside \"fix: search follows atlas\"\n"
        )
    );
}

/// The release before a channel's first base file, as another tool made it,
/// does not say what it contained.
#[test]
fn notes_say_what_a_release_contains_where_the_one_before_does_not() {
    let mut project = Project::released();
    project.origin.remove(".cutwater/upstream.toml");
    project.land("chore: another tool");
    project.tag("v0.1.14-nightly.20260902.1", true);
    project.update("0.1.13");
    let tag = "v0.1.14-nightly.20260903.1";
    project.tag(tag, false);
    project.check_out(tag, &[]);
    project
        .tagged(tag, &["notes"])
        .assert()
        .success()
        .stdout(
            "Contains atlas `v0.1.13`.\n\n\
             The project changed nothing of its own since v0.1.14-nightly.20260902.1.\n",
        )
        .stderr("");
}

/// A release may hold nothing but the upstream's changes.
#[test]
fn notes_without_a_change_of_the_project_say_so() {
    let mut fork = Fork::released();
    fork.upstream_commit("atlas: more");
    fork.git(&["merge", "--quiet", "--no-ff", "--no-commit", "atlas"]);
    let taken = fork.git(&["rev-parse", "atlas"]);
    let base = fork.0.origin.read(".cutwater/upstream.toml");
    fork.0.origin.write(
        ".cutwater/upstream.toml",
        &format!("{base}\n[taken]\ncommit = \"{taken}\"\ntag = \"v0.1.14-pre.1\"\n"),
    );
    fork.git(&["add", "--all"]);
    fork.git(&["commit", "--quiet", "--message", "Merge atlas"]);
    let tag = "v0.1.14-nightly.20260902.1";
    fork.0.tag(tag, false);
    assert_eq!(
        fork.notes(tag),
        format!(
            "Updates atlas from `v0.1.13` to `v0.1.14-pre.1`.\n\n\
             The project changed nothing of its own since {FIRST}.\n"
        )
    );
}

#[test]
fn a_repository_with_several_channels_names_one() {
    let mut project = Project::released();
    project.takes_job_token();
    project.origin.write(
        ".cutwater/config.toml",
        &format!("{CONFIG}\n{}", CONFIG.replace("nightly", "weekly")),
    );
    project.land("ci: a weekly channel");
    project.check_out("main", &[]);
    project
        .job(&["next"])
        .assert()
        .code(2)
        .stderr(contains("--channel").and(contains("`nightly`, `weekly`")));
    let state = json(
        &project
            .job(&["next", "--json", "--channel", "weekly"])
            .assert()
            .success(),
    );
    // The channels number their days apart.
    assert_eq!(state["next"], format!("v0.1.14-weekly.{}.1", today()));
    project
        .job(&["next", "--channel", "hourly"])
        .assert()
        .code(2)
        .stderr(contains("no channel `hourly`"));
    // The tag tells its channel.
    project
        .tagged("v0.1.14-weekly.20260902.1", &["version"])
        .assert()
        .success();
}

#[test]
fn a_channel_needs_its_base_file() {
    let mut project = Project::released();
    project.takes_job_token();
    project.origin.remove(".cutwater/upstream.toml");
    project.land("chore: tidy");
    project
        .job(&["next"])
        .assert()
        .code(2)
        .stderr(contains("has no `.cutwater/upstream.toml`"));
    for (text, problem) in [
        (project.base("0.1.13-rc.1"), "0.1.13-rc.1"),
        (project.base("0.1"), "version"),
        (project.base("0.1.13").replace("name", "nome"), "nome"),
        (upstream("0.1.13", "5f2c8e0"), "commit"),
    ] {
        project.origin.write(".cutwater/upstream.toml", &text);
        project.land("chore: base");
        project
            .job(&["next"])
            .assert()
            .code(2)
            .stderr(contains(".cutwater/upstream.toml").and(contains(problem)));
    }
}

/// A unit's release tags and a channel's may look alike, and neither counts
/// for the other.
#[test]
fn a_channel_leaves_the_units_beside_it_alone() {
    let mut project = Project::released();
    project.takes_job_token();
    project.origin.write(
        ".cutwater/config.toml",
        &format!("{CONFIG}\n[[unit]]\nname = \"cli\"\npath = \"cli\"\nadapter = \"none\"\ntag = \"v{{version}}\"\n"),
    );
    project.origin.write("cli/main.go", "package main\n");
    project.land("feat: a command line");
    project.tag("v0.1.0", true);
    project.tag("v0.1.14-nightly.20260902.1", true);
    project.check_out("main", &[]);
    project
        .clone
        .cutwater()
        .args(["init", "--unit", "cli"])
        .assert()
        .success()
        .stdout(contains("nightly").not())
        .stderr(contains("nightly").not());
    assert!(
        project
            .clone
            .read(".cutwater/versions.toml")
            .contains("0.1.0")
    );
    let state = json(&project.job(&["next", "--json"]).assert().success());
    assert_eq!(state["release"], "v0.1.14-nightly.20260902.1");
}

/// The tags of a fork that has released every day for ten weeks, from the
/// tool that made them before: each is the tag that a channel cuts after
/// those before it.
#[test]
fn a_channel_goes_on_where_another_tool_s_tags_end() {
    use cutwater::channel::{Release, Template, next};
    let template: Template = "v{base}-nightly.{date}.{n}".parse().unwrap();
    let names: Vec<&str> = include_str!("fixtures/nightly-tags.txt").lines().collect();
    let mut earlier: Vec<Release> = Vec::new();
    for name in &names {
        let Some(tag) = template.read(name) else {
            assert!(name.contains("-custom."), "{name}");
            continue;
        };
        assert_eq!(tag.name, *name);
        match next(&template, &tag.base(), tag.day, &earlier) {
            // On the day the label changed, the numbers ran on.
            Ok(cut) if earlier.is_empty() => {
                assert_eq!(cut.name, "v0.0.45-nightly.20261017.1");
                assert_eq!(*name, "v0.0.45-nightly.20261017.2");
            }
            Ok(cut) => assert_eq!(cut.name, *name),
            Err(why) => panic!("{name}: {why}"),
        }
        // What installed apps compare: the version, and Android's code.
        for before in &earlier {
            let before = &before.tag;
            assert!(before.version < tag.version, "{} {name}", before.name);
            assert!(before.build() < tag.build(), "{} {name}", before.name);
        }
        earlier.push(Release {
            tag,
            commit: format!("commit-of-{name}"),
        });
    }
    assert_eq!(earlier.len(), 77);
    let base = semver::Version::new(0, 1, 14);
    for (day, expected) in [
        (20261222, "v0.1.14-nightly.20261222.3"),
        (20261223, "v0.1.14-nightly.20261223.1"),
    ] {
        assert_eq!(
            next(&template, &base, day, &earlier).unwrap().name,
            expected
        );
    }
}

/// The same through the command, in a repository that has all these tags.
#[test]
fn the_next_tag_follows_the_tags_another_tool_made() {
    let mut project = Project::released();
    project.takes_job_token();
    for name in include_str!("fixtures/nightly-tags.txt").lines() {
        project.land("feat: more");
        project.origin.git(&["tag", name]);
    }
    project.land("feat: search");
    let state = json(&project.job(&["next", "--json"]).assert().success());
    let next = state["next"].as_str().unwrap();
    assert_eq!(next, format!("v0.1.14-nightly.{}.1", today()));
    assert_eq!(state["unfinished"], "v0.1.14-nightly.20261222.2");
}
