//! A mock of GitLab's API for `publish`: project 7, whose bot is user 1.

use std::sync::{Arc, Mutex};

use mockito::{Matcher, Mock, Server, ServerGuard};
use serde_json::Value;

pub const TOKEN: &str = "glpat-integration-test-token";

#[derive(Clone, Default)]
pub struct Bodies(Arc<Mutex<Vec<Vec<u8>>>>);

impl Bodies {
    pub fn json(&self) -> Vec<Value> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .map(|body| serde_json::from_slice(body).unwrap())
            .collect()
    }

    pub fn raw(&self) -> Vec<Vec<u8>> {
        self.0.lock().unwrap().clone()
    }
}

/// A generic package: its name, its version, and its files, each with its
/// name and content.
pub type Package<'a> = (&'a str, &'a str, &'a [(&'a str, &'a str)]);

/// A mock of project 7 on GitLab whose bot, user 1, is a Developer.
pub struct GitLab {
    server: ServerGuard,
}

impl GitLab {
    pub fn new() -> GitLab {
        GitLab::with(r#"{"id": 1, "username": "release-bot"}"#, 30, "[]")
    }

    /// A mock whose bot is the user `user`, with the access level `level`,
    /// in a project with the protected tags `protected`.
    pub fn with(user: &str, level: u32, protected: &str) -> GitLab {
        let mut server = Server::new();
        server
            .mock("GET", "/api/v4/user")
            .match_query(Matcher::Any)
            .match_header("private-token", TOKEN)
            .with_body(user)
            .create();
        server
            .mock("GET", "/api/v4/projects/7/members/all/1")
            .match_query(Matcher::Any)
            .with_body(format!(r#"{{"id": 1, "access_level": {level}}}"#))
            .create();
        let mut gitlab = GitLab { server };
        gitlab.get("/api/v4/projects/7/protected_tags", protected);
        gitlab.unless_told(
            "/api/v4/personal_access_tokens/self".into(),
            200,
            r#"{"id": 5, "scopes": ["api"]}"#,
        );
        gitlab.unless_told("/api/v4/projects/7/releases".into(), 200, "[]");
        gitlab
    }

    /// An answer that a later mock of the test replaces: mockito prefers a
    /// mock that still expects a request to one that expects none.
    fn unless_told(&mut self, path: Matcher, status: usize, body: &str) {
        self.server
            .mock("GET", path)
            .match_query(Matcher::Any)
            .with_status(status)
            .with_body(body)
            .expect(0)
            .create();
    }

    /// The bot's token has the scopes `scopes`, a JSON list.
    pub fn scopes(&mut self, scopes: &str) -> Mock {
        self.get(
            "/api/v4/personal_access_tokens/self",
            &format!(r#"{{"id": 5, "scopes": {scopes}}}"#),
        )
    }

    /// GitLab fails to answer a request for `path`.
    pub fn broken(&mut self, path: &str) -> Mock {
        self.server
            .mock("GET", path)
            .match_query(Matcher::Any)
            .with_status(500)
            .with_body(r#"{"message": "500 Internal Server Error"}"#)
            .create()
    }

    pub fn get(&mut self, path: &str, body: &str) -> Mock {
        self.server
            .mock("GET", path)
            .match_query(Matcher::Any)
            .with_body(body)
            .create()
    }

    pub fn missing(&mut self, path: &str) -> Mock {
        self.server
            .mock("GET", path)
            .match_query(Matcher::Any)
            .with_status(404)
            .with_body(r#"{"message": "404 Not Found"}"#)
            .create()
    }

    /// The tag `tag` does not exist.
    pub fn no_tag(&mut self, tag: &str) -> Mock {
        self.missing(&format!(
            "/api/v4/projects/7/repository/tags/{}",
            escaped(tag)
        ))
    }

    /// The tag `tag` points at `commit`, with a release or without one.
    pub fn tag(&mut self, tag: &str, commit: &str, release: bool) {
        let path = escaped(tag);
        self.get(
            &format!("/api/v4/projects/7/repository/tags/{path}"),
            &format!(r#"{{"name": "{tag}", "commit": {{"id": "{commit}"}}}}"#),
        );
        if release {
            self.get(
                &format!("/api/v4/projects/7/releases/{path}"),
                &format!(r#"{{"tag_name": "{tag}"}}"#),
            );
        } else {
            self.missing(&format!("/api/v4/projects/7/releases/{path}"));
        }
    }

    /// The tag `tag` points at `commit` and has a release that links the
    /// files `links`, each by its name and address.
    pub fn release_with(&mut self, tag: &str, commit: &str, links: &[(&str, String)]) {
        let path = escaped(tag);
        self.get(
            &format!("/api/v4/projects/7/repository/tags/{path}"),
            &format!(r#"{{"name": "{tag}", "commit": {{"id": "{commit}"}}}}"#),
        );
        let links: Vec<Value> = links
            .iter()
            .map(|(name, url)| serde_json::json!({"name": name, "url": url}))
            .collect();
        self.get(
            &format!("/api/v4/projects/7/releases/{path}"),
            &serde_json::json!({"tag_name": tag, "assets": {"links": links}}).to_string(),
        );
    }

    /// Where the generic package registry serves `file` of a package.
    pub fn file_url(&self, package: &str, version: &str, file: &str) -> String {
        format!(
            "{}/api/v4/projects/7/packages/generic/{package}/{version}/{file}",
            self.url()
        )
    }

    /// The generic packages the registry holds, each by its name and
    /// version with its files and their content.
    pub fn packages(&mut self, packages: &[Package]) {
        let listed: Vec<Value> = packages
            .iter()
            .enumerate()
            .map(|(id, (name, version, _))| {
                serde_json::json!({"id": id + 1, "name": name, "version": version})
            })
            .collect();
        self.get(
            "/api/v4/projects/7/packages",
            &Value::from(listed).to_string(),
        );
        for (id, (_, _, files)) in packages.iter().enumerate() {
            let files: Vec<Value> = files
                .iter()
                .map(|(name, content)| {
                    serde_json::json!({
                        "file_name": name,
                        "file_sha256": cutwater::assets::sha256(content.as_bytes()),
                    })
                })
                .collect();
            self.get(
                &format!("/api/v4/projects/7/packages/{}/package_files", id + 1),
                &Value::from(files).to_string(),
            );
        }
    }

    /// The push pipeline #41 of `commit`, the only one the tool is to ask
    /// for, which has a job.
    pub fn pipeline(&mut self, commit: &str, status: &str) -> Mock {
        self.pipeline_with_jobs(commit, status, r#"[{"id": 411, "name": "publish"}]"#)
    }

    /// [`GitLab::pipeline`] with `jobs` as its jobs, which are none where
    /// GitLab skipped the pipeline or could not read its configuration.
    pub fn pipeline_with_jobs(&mut self, commit: &str, status: &str, jobs: &str) -> Mock {
        self.get("/api/v4/projects/7/pipelines/41/jobs", jobs);
        self.server
            .mock("GET", "/api/v4/projects/7/pipelines")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded("sha".into(), commit.into()),
                Matcher::UrlEncoded("ref".into(), "main".into()),
                Matcher::UrlEncoded("source".into(), "push".into()),
            ]))
            .with_body(format!(
                r#"[{{"id": 41, "status": "{status}", "web_url": "https://gitlab.example/acme/p/-/pipelines/41"}}]"#
            ))
            .create()
    }

    /// GitLab has no push pipeline of `commit`.
    pub fn no_pipeline(&mut self, commit: &str) -> Mock {
        self.server
            .mock("GET", "/api/v4/projects/7/pipelines")
            .match_query(Matcher::AllOf(vec![
                Matcher::UrlEncoded("sha".into(), commit.into()),
                Matcher::UrlEncoded("source".into(), "push".into()),
            ]))
            .with_body("[]")
            .create()
    }

    /// A mock that answers every request of `method` to `path` and keeps
    /// the bodies.
    pub fn capture(&mut self, method: &str, path: &str) -> (Mock, Bodies) {
        self.capture_matching(method, path.into())
    }

    /// A mock that answers every request of `method` to a path that
    /// `path` matches and keeps the bodies.
    pub fn capture_matching(&mut self, method: &str, path: Matcher) -> (Mock, Bodies) {
        let bodies = Bodies::default();
        let kept = bodies.clone();
        let mock = self
            .server
            .mock(method, path)
            .match_query(Matcher::Any)
            .with_status(201)
            .with_body_from_request(move |request| {
                kept.0.lock().unwrap().push(request.body().unwrap().clone());
                b"{}".to_vec()
            })
            .create();
        (mock, bodies)
    }

    pub fn releases(&mut self) -> (Mock, Bodies) {
        self.capture("POST", "/api/v4/projects/7/releases")
    }

    /// Mocks that fail the test when any write reaches GitLab.
    pub fn no_writes(&mut self) -> Vec<Mock> {
        ["POST", "PUT", "DELETE"]
            .into_iter()
            .map(|method| {
                self.server
                    .mock(method, Matcher::Any)
                    .match_query(Matcher::Any)
                    .expect(0)
                    .create()
            })
            .collect()
    }

    /// GitLab knows the CI job token `token`, which it takes in a header of
    /// its own.
    pub fn job_token(&mut self, token: &str) -> Mock {
        self.server
            .mock("GET", "/api/v4/job")
            .match_query(Matcher::Any)
            .match_header("job-token", token)
            .with_body(r#"{"id": 9}"#)
            .create()
    }

    /// The newest pipeline of the tag `tag` has the status `status`.
    pub fn tag_pipeline(&mut self, tag: &str, status: &str) -> Mock {
        self.tag_pipelines(
            tag,
            &format!(
                r#"[{{"id": 41, "status": "{status}", "web_url": "https://gitlab.example/acme/p/-/pipelines/41"}}]"#
            ),
        )
    }

    /// No pipeline ran for the tag `tag`.
    pub fn no_tag_pipeline(&mut self, tag: &str) -> Mock {
        self.tag_pipelines(tag, "[]")
    }

    fn tag_pipelines(&mut self, tag: &str, body: &str) -> Mock {
        self.server
            .mock("GET", "/api/v4/projects/7/pipelines")
            .match_query(Matcher::UrlEncoded("ref".into(), tag.into()))
            .with_body(body)
            .create()
    }

    /// GitLab refuses to create any tag.
    pub fn refuses_tags(&mut self) -> Mock {
        self.server
            .mock("POST", "/api/v4/projects/7/repository/tags")
            .match_query(Matcher::Any)
            .with_status(400)
            .with_body(r#"{"message": "refused"}"#)
            .create()
    }

    /// No tag has a release but those given one from here on.
    pub fn no_releases(&mut self) {
        self.unless_told(
            Matcher::Regex("^/api/v4/projects/7/releases/".into()),
            404,
            r#"{"message": "404 Not Found"}"#,
        );
    }

    pub fn url(&self) -> String {
        self.server.url()
    }
}

/// A tag as one segment of a URL path, as GitLab's API takes it.
fn escaped(tag: &str) -> String {
    tag.replace('%', "%25").replace('/', "%2F")
}
