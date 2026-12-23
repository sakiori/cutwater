//! What GitLab CI tells a job in its environment.

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};

/// The value of an environment variable that is set and not blank.
pub fn variable(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// The time in the variable `name`, which GitLab sets by its own clock, or
/// that of this machine's clock where the variable is not set, as outside a
/// pipeline.
pub fn time(name: &str) -> Result<DateTime<Utc>> {
    let Some(text) = variable(name) else {
        return Ok(Utc::now());
    };
    let at = DateTime::parse_from_rfc3339(&text)
        .with_context(|| format!("{name} is `{text}`, which is not a time as GitLab writes it"))?;
    Ok(at.to_utc())
}
