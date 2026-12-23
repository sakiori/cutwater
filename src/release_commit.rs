//! Release commits: the commit on the default branch's first-parent history
//! whose change from its first parent last changed a unit's entry in the
//! version manifest. In a shallow clone the history is deepened, from the
//! default branch on `origin`, only as far as the units' release commits
//! lie.

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail};

use crate::git::Git;
use crate::manifest::{MANIFEST_FILE, Manifest};

/// How many commits the first deepening of a shallow clone fetches; each
/// further one fetches twice as many as the one before.
const FIRST_DEEPENING: usize = 50;

/// The release commit of each of `units`, all of which have an entry in the
/// manifest of HEAD, whose first-parent history is that of the default
/// branch `branch`. Fails where a release lies before a manifest that this
/// version of the tool cannot read.
pub fn find(git: &Git, branch: &str, units: &[String]) -> Result<BTreeMap<String, String>> {
    let mut commits = FIRST_DEEPENING;
    loop {
        let walk = walk(git, units)?;
        if walk.unresolved.is_empty() {
            return Ok(walk.found);
        }
        let unresolved = walk.unresolved.join(", ");
        if !walk.reached_boundary {
            bail!(
                "the first-parent history of HEAD never adds the {MANIFEST_FILE} entries of \
                 {unresolved}"
            );
        }
        deepen(git, branch, commits, &unresolved)?;
        commits = commits.saturating_mul(2);
    }
}

/// Deepens the shallow clone by `commits` commits from the default branch
/// `branch` on `origin`, to reach the release commits of `unresolved`.
fn deepen(git: &Git, branch: &str, commits: usize, unresolved: &str) -> Result<()> {
    let boundary = shallow_commits(git)?;
    git.run(&[
        "fetch",
        "--no-tags",
        "--quiet",
        &format!("--deepen={commits}"),
        "origin",
        &format!("refs/heads/{branch}"),
    ])
    .with_context(|| {
        format!(
            "this shallow clone does not reach the release commits of {unresolved}, and \
             deepening it from `{branch}` on `origin` failed"
        )
    })?;
    if shallow_commits(git)? != boundary {
        return Ok(());
    }
    if !git.is_ancestor("HEAD", "FETCH_HEAD")? {
        bail!(
            "this shallow clone does not reach the release commits of {unresolved}, and HEAD is \
             no longer in the history of `{branch}` on `origin`, so deepening from that branch \
             cannot reach HEAD's history; the branch was rewritten since this pipeline started"
        );
    }
    bail!(
        "this shallow clone does not reach the release commits of {unresolved}, and deepening it \
         did not reach further back"
    );
}

struct Walk {
    /// The release commit of each unit found.
    found: BTreeMap<String, String>,
    unresolved: Vec<String>,
    /// Whether the walk stopped at the boundary of a shallow clone.
    reached_boundary: bool,
}

/// Walks the commits of HEAD's first-parent history that change the
/// manifest, newest first, until every unit's release commit is found or
/// the clone's history ends. A manifest that cannot be read, as between two
/// commits that break and restore it, is passed over: an entry that is the
/// same on both sides was released before it. Any other was released where
/// no commit tells it, and the walk fails.
fn walk(git: &Git, units: &[String]) -> Result<Walk> {
    let shallow = shallow_commits(git)?;
    // With `--first-parent`, git compares a merge with its first parent
    // only, so a merge that brought the manifest in from its second parent
    // is listed.
    let listing = git.run(&[
        "log",
        "--first-parent",
        "--format=%H",
        "HEAD",
        "--",
        MANIFEST_FILE,
    ])?;
    let mut walk = Walk {
        found: BTreeMap::new(),
        unresolved: units.to_vec(),
        reached_boundary: false,
    };
    // The manifest that the walk read last, and the commit that wrote it.
    let mut later: Option<(&str, Manifest)> = None;
    // Why the manifest before that one cannot be read.
    let mut unreadable: Option<anyhow::Error> = None;
    // The commit before the last one listed has no manifest.
    for commit in listing.lines().map(Some).chain([None]) {
        let manifest = match commit {
            Some(commit) => Manifest::at(git, commit)?,
            None => Ok(Manifest::default()),
        };
        match manifest {
            Ok(manifest) => {
                if let Some((written_by, after)) = &later {
                    let (released, unresolved): (Vec<String>, Vec<String>) = walk
                        .unresolved
                        .into_iter()
                        .partition(|unit| after.get(unit) != manifest.get(unit));
                    if let Some(problem) = unreadable.take()
                        && !released.is_empty()
                    {
                        bail!(untold(&released, written_by, &problem));
                    }
                    walk.unresolved = unresolved;
                    walk.found.extend(
                        released
                            .into_iter()
                            .map(|unit| (unit, (*written_by).to_string())),
                    );
                    if walk.unresolved.is_empty() {
                        break;
                    }
                }
                later = commit.map(|commit| (commit, manifest));
            }
            Err(problem) => {
                unreadable.get_or_insert(problem);
            }
        }
        if commit.is_some_and(|commit| shallow.iter().any(|boundary| boundary == commit)) {
            walk.reached_boundary = true;
            break;
        }
    }
    Ok(walk)
}

/// Why no commit tells the release of `units`, whose entries differ from
/// those before the manifests that cannot be read, which `readable_from`
/// ends.
fn untold(units: &[String], readable_from: &str, problem: &anyhow::Error) -> String {
    format!(
        "cannot tell the release commit of {}: the release lies before the commit \
         {readable_from}, where this version of cutwater cannot read {MANIFEST_FILE}; add one \
         changeset that names each of these units, and every unit released since that commit \
         whose release is not finished: it can tell their next releases. The manifest before that \
         commit: {problem:#}",
        units.join(", ")
    )
}

/// The commits at the boundary of a shallow clone, whose parents the clone
/// lacks.
fn shallow_commits(git: &Git) -> Result<Vec<String>> {
    if !git.is_shallow()? {
        return Ok(Vec::new());
    }
    let path = git.run(&["rev-parse", "--git-path", "shallow"])?;
    let path = git.root().join(path.trim());
    let text = std::fs::read_to_string(&path).with_context(|| {
        format!(
            "cannot read the shallow clone's boundary, {}",
            path.display()
        )
    })?;
    Ok(text.lines().map(str::to_string).collect())
}
