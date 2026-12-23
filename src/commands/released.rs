//! `released`: the units whose release commit is HEAD, in a run that
//! releases HEAD as `publish` does, so that CI builds and signs a release
//! only in the pipeline that publishes it.

use std::process::ExitCode;

use anyhow::{Context, Result};
use serde::Serialize;

use super::Repository;
use super::publish::{ReleasedHere, released_here};
use crate::cli::ReleasedArgs;

#[derive(Serialize)]
struct Record {
    commit: String,
    units: Vec<ReleasedHere>,
}

pub fn run(args: &ReleasedArgs) -> Result<ExitCode> {
    let repo = Repository::open()?;
    let (commit, units) = released_here(&repo)?;
    if let Some(file) = &args.dotenv {
        std::fs::write(file, dotenv(&units))
            .with_context(|| format!("cannot write {}", file.display()))?;
    }
    if args.json {
        let text = serde_json::to_string_pretty(&Record { commit, units })?;
        crate::outln!("{text}")?;
    } else {
        for unit in &units {
            crate::outln!("{} {} {}", unit.name, unit.version, unit.adapter)?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// The answer as the variables of a GitLab dotenv report: whether HEAD
/// releases anything, and the version and tag of its release when it has
/// exactly one tag. The units under one tag, a fixed group's, share their
/// version.
fn dotenv(units: &[ReleasedHere]) -> String {
    let mut text = format!("CUTWATER_RELEASED={}\n", !units.is_empty());
    if let [first, rest @ ..] = units
        && rest.iter().all(|unit| unit.tag == first.tag)
    {
        text.push_str(&format!(
            "CUTWATER_RELEASED_VERSION={}\nCUTWATER_RELEASED_TAG={}\n",
            first.version, first.tag
        ));
    }
    text
}
