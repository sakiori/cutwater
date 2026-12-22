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

/// Where the releases of units lie.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Releases {
    /// The release commit of each unit.
    pub commits: BTreeMap<String, String>,
    /// The units released before the history becomes readable, each with
    /// the commit that brought the manifest into a form this version of the
    /// tool reads. That commit changes every entry and releases nothing, as
    /// `version` writes a release only upon a manifest it can read; the tag
    /// the entry records is what tells the release commit.
    pub older: BTreeMap<String, String>,
}

/// The release commit of each of `units`, all of which have an entry in the
/// manifest of HEAD, whose first-parent history is that of the default
/// branch `branch`.
pub fn find(git: &Git, branch: &str, units: &[String]) -> Result<Releases> {
    let mut deepening = Deepening::of(git, branch);
    loop {
        let walk = walk(git, units)?;
        if walk.unresolved.is_empty() {
            return Ok(walk.found);
        }
        if !walk.reached_boundary {
            bail!(
                "the first-parent history of HEAD never adds the {MANIFEST_FILE} entries of {}",
                walk.unresolved.join(", ")
            );
        }
        let sought = format!("the release commits of {}", walk.unresolved.join(", "));
        if !deepening.reach_back(&sought)? {
            bail!(
                "this shallow clone does not reach {sought}, and deepening it did not reach \
                 further back"
            );
        }
    }
}

/// The deepening of a shallow clone from the default branch on `origin`,
/// step by step.
struct Deepening<'a> {
    git: &'a Git,
    branch: &'a str,
    /// How many commits the next step fetches.
    commits: usize,
}

impl<'a> Deepening<'a> {
    fn of(git: &'a Git, branch: &'a str) -> Deepening<'a> {
        Deepening {
            git,
            branch,
            commits: FIRST_DEEPENING,
        }
    }

    /// Takes a step, to reach what `sought` names; `false` when the branch
    /// has no history further back.
    fn reach_back(&mut self, sought: &str) -> Result<bool> {
        let Deepening {
            git,
            branch,
            commits,
        } = *self;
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
                "this shallow clone does not reach {sought}, and deepening it from `{branch}` on \
                 `origin` failed"
            )
        })?;
        self.commits = commits.saturating_mul(2);
        if shallow_commits(git)? != boundary {
            return Ok(true);
        }
        if !git.is_ancestor("HEAD", "FETCH_HEAD")? {
            bail!(
                "this shallow clone does not reach {sought}, and HEAD is no longer in the history \
                 of `{branch}` on `origin`, so deepening from that branch cannot reach HEAD's \
                 history; the branch was rewritten since this pipeline started"
            );
        }
        Ok(false)
    }
}

/// What the commit that a tag points at is to a release of
/// [`Releases::older`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Told {
    /// Its release commit.
    Release,
    /// The commit before which the release lies, or a later one.
    Later,
    /// A commit whose manifest can be read and says that it did not bring
    /// the release to the default branch.
    Other,
}

/// Judges the commit `tagged`, at which the tag `tag` of the release of
/// `units` points, when [`find`] says no more of it than that it lies
/// before the commit `before`. Where that commit's own manifest cannot be
/// read, the tag is all that tells the release. Where it can, as when a
/// merge request broke the manifest and restored it, the commit must have
/// brought the units' entries to the first-parent history of the default
/// branch `branch`, as every release commit does.
pub fn judge(
    git: &Git,
    branch: &str,
    before: &str,
    tag: &str,
    tagged: &str,
    units: &[String],
) -> Result<Told> {
    if git.commit(tagged)?.is_none() {
        fetch_tagged(git, tag, tagged)?;
    }
    if git.is_ancestor(before, tagged)? {
        return Ok(Told::Later);
    }
    let Ok(brought) = Manifest::at(git, tagged)? else {
        return Ok(Told::Release);
    };
    if !on_default_branch(git, branch, tagged)? {
        return Ok(Told::Other);
    }
    let earlier = match git.commit(&format!("{tagged}^1"))? {
        Some(parent) => Manifest::at(git, &parent)?,
        None => Ok(Manifest::default()),
    };
    // The entries stayed as they are from `before` on.
    let (Ok(earlier), Ok(released)) = (earlier, Manifest::at(git, before)?) else {
        return Ok(Told::Other);
    };
    // The version alone tells the release: who mends a manifest may write
    // another of the release's tags.
    let version =
        |manifest: &Manifest, unit: &str| manifest.get(unit).map(|entry| entry.version.clone());
    let is_release = units.iter().all(|unit| {
        let brings = version(&brought, unit);
        brings == version(&released, unit) && brings != version(&earlier, unit)
    });
    Ok(if is_release {
        Told::Release
    } else {
        Told::Other
    })
}

/// Fetches the commit `tagged`, which the clone lacks, by its tag; in a
/// shallow clone without the history behind it.
fn fetch_tagged(git: &Git, tag: &str, tagged: &str) -> Result<()> {
    let reference = format!("refs/tags/{tag}");
    let mut fetch = vec!["fetch", "--no-tags", "--quiet"];
    if git.is_shallow()? {
        fetch.push("--depth=1");
    }
    fetch.extend(["origin", &reference]);
    git.run(&fetch).with_context(|| {
        format!(
            "this clone lacks the commit {tagged}, at which the tag `{tag}` points, and fetching \
             that tag from `origin` failed"
        )
    })?;
    if git.commit(tagged)?.is_none() {
        bail!(
            "GitLab says that the tag `{tag}` points at {tagged}, but `origin` has it on another \
             commit"
        );
    }
    Ok(())
}

/// Whether `commit` is on the first-parent history of HEAD, that of the
/// default branch `branch`. A shallow clone is deepened until it holds the
/// commit there with its parent, or the whole history.
fn on_default_branch(git: &Git, branch: &str, commit: &str) -> Result<bool> {
    let mut deepening = Deepening::of(git, branch);
    loop {
        let boundary = shallow_commits(git)?;
        let history = git.run(&["rev-list", "--first-parent", "HEAD"])?;
        let found = history.lines().any(|listed| listed == commit);
        if found && !boundary.iter().any(|shallow| shallow == commit) {
            return Ok(true);
        }
        if boundary.is_empty()
            || !deepening
                .reach_back(&format!("the commit {commit}, which a release's tag names"))?
        {
            return Ok(false);
        }
    }
}

struct Walk {
    found: Releases,
    unresolved: Vec<String>,
    /// Whether the walk stopped at the boundary of a shallow clone.
    reached_boundary: bool,
}

/// Walks the commits of HEAD's first-parent history that change the
/// manifest, newest first, until every unit's release commit is found, the
/// manifest before one cannot be read, or the clone's history ends.
fn walk(git: &Git, units: &[String]) -> Result<Walk> {
    let shallow = shallow_commits(git)?;
    // With `--first-parent`, git compares a merge with its first parent
    // only, so a merge that brought the manifest in from its second parent
    // is listed.
    let listing = git.run(&[
        "log",
        "--first-parent",
        "--format=%H %P",
        "HEAD",
        "--",
        MANIFEST_FILE,
    ])?;
    let mut found = Releases::default();
    let mut unresolved: Vec<String> = units.to_vec();
    let mut reached_boundary = false;
    for line in listing.lines() {
        let mut ids = line.split_whitespace();
        let Some(commit) = ids.next() else {
            continue;
        };
        if shallow.iter().any(|boundary| boundary == commit) {
            reached_boundary = true;
            break;
        }
        let after = Manifest::at(git, commit)?;
        let before = match ids.next() {
            Some(parent) => Manifest::at(git, parent)?,
            None => Ok(Manifest::default()),
        };
        let (Ok(after), Ok(before)) = (after, before) else {
            for unit in unresolved.drain(..) {
                found.older.insert(unit, commit.to_string());
            }
            break;
        };
        unresolved.retain(|unit| {
            let changed = after.get(unit) != before.get(unit);
            if changed {
                found.commits.insert(unit.clone(), commit.to_string());
            }
            !changed
        });
        if unresolved.is_empty() {
            break;
        }
    }
    Ok(Walk {
        found,
        unresolved,
        reached_boundary,
    })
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
