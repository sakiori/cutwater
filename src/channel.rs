//! Channels: releases that a schedule makes of whatever the default branch
//! holds, without a changeset. A release of a channel is its tag,
//! `<prefix><base>-<label>.<YYYYMMDD>.<n>`, and nothing in the repository
//! records it. Its version is the tag without the prefix: a prerelease of
//! the patch after the newest upstream release the code contains, so that it
//! sorts after that release and before the upstream's next one.

use std::fmt;
use std::str::FromStr;

use bstr::BStr;
use chrono::{DateTime, Datelike, NaiveDate, Utc};
use schemars::JsonSchema;
use semver::{Prerelease, Version};
use serde::{Deserialize, Serialize};

/// The highest number a release of one day takes, so that
/// [`Tag::build`] keeps two digits for it.
pub const MAX_PER_DAY: u32 = 99;

/// The template of a channel's tags,
/// `<prefix>{base}-<label>.{date}.{n}`. The version from `{base}` on has no
/// other form: semantic versioning then compares the base, the day and the
/// number, in this order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Template {
    prefix: String,
    label: String,
}

impl FromStr for Template {
    type Err = String;

    fn from_str(template: &str) -> Result<Self, String> {
        let form = || {
            format!(
                "`{template}` is not of the form `<prefix>{{base}}-<label>.{{date}}.{{n}}`, such \
                 as `v{{base}}-nightly.{{date}}.{{n}}`, whose versions sort by the base, the day \
                 and the number"
            )
        };
        let (prefix, rest) = template.split_once("{base}-").ok_or_else(form)?;
        let label = rest.strip_suffix(".{date}.{n}").ok_or_else(form)?;
        if prefix.contains(['{', '}']) {
            return Err(form());
        }
        if !label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
            || !label.contains(|c: char| !c.is_ascii_digit())
        {
            return Err(format!(
                "`{template}` has the label `{label}`; a label is of ASCII letters, digits and \
                 `-`, and not of digits alone"
            ));
        }
        // `v1{base}` would give `v11.2.3`, which reads as the base 11.2.3.
        if prefix.ends_with(|c: char| c.is_ascii_digit()) {
            return Err(format!(
                "`{template}` has a digit before `{{base}}`, which would read as part of it"
            ));
        }
        let template = Template {
            prefix: prefix.to_string(),
            label: label.to_string(),
        };
        let sample = template.tag(&Version::new(1, 2, 3), 20260131, 1)?.name;
        gix_validate::reference::name(BStr::new(&format!("refs/tags/{sample}"))).map_err(
            |err| {
                format!(
                    "`{template}` makes tags like `{sample}`, which git refuses as a name: {err}"
                )
            },
        )?;
        Ok(template)
    }
}

impl TryFrom<String> for Template {
    type Error = String;

    fn try_from(template: String) -> Result<Self, String> {
        template.parse()
    }
}

impl From<Template> for String {
    fn from(template: Template) -> String {
        template.to_string()
    }
}

impl fmt::Display for Template {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}{{base}}-{}.{{date}}.{{n}}", self.prefix, self.label)
    }
}

impl Template {
    /// The tag of `base` with the day `day`, as `YYYYMMDD`, and the number
    /// `number`.
    fn tag(&self, base: &Version, day: u32, number: u32) -> Result<Tag, String> {
        let pre = format!("{}.{day}.{number}", self.label);
        let mut version = Version::new(base.major, base.minor, base.patch);
        version.pre = Prerelease::new(&pre)
            .map_err(|err| format!("`{pre}` is no prerelease of a version: {err}"))?;
        Ok(Tag {
            name: format!("{}{version}", self.prefix),
            version,
            day,
            number,
        })
    }

    /// The release that the tag `name` names; `None` for any other tag, a
    /// rehearsal's version among them.
    pub fn read(&self, name: &str) -> Option<Tag> {
        let version = Version::parse(name.strip_prefix(&self.prefix)?).ok()?;
        let rest = version.pre.as_str().strip_prefix(&self.label)?;
        let (date, number) = rest.strip_prefix('.')?.split_once('.')?;
        let day: u32 = date.parse().ok().filter(|_| date.len() == 8)?;
        NaiveDate::from_ymd_opt(
            i32::try_from(day / 10_000).ok()?,
            day / 100 % 100,
            day % 100,
        )?;
        let number = number.parse().ok()?;
        if !(1..=MAX_PER_DAY).contains(&number) {
            return None;
        }
        // The same name again leaves out build metadata and signs.
        self.tag(&version, day, number)
            .ok()
            .filter(|tag| tag.name == name)
    }

    /// The version of a build of `base` on `day` that is no release: the
    /// number 0, which no tag has.
    pub fn rehearsal(&self, base: &Version, day: u32) -> Result<Version, String> {
        Ok(self.tag(base, day, 0)?.version)
    }
}

/// A release of a channel, as its tag names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tag {
    pub name: String,
    pub version: Version,
    /// The UTC day it was tagged on, as `YYYYMMDD`.
    pub day: u32,
    /// Its number among the releases of that day, from 1.
    pub number: u32,
}

impl Tag {
    pub fn base(&self) -> Version {
        Version::new(self.version.major, self.version.minor, self.version.patch)
    }

    /// The day and the number as one, for platforms that order builds by an
    /// integer: Android's version code stays below its limit of 2100000000
    /// through the year 2099.
    pub fn build(&self) -> u64 {
        u64::from(self.day) * 100 + u64::from(self.number)
    }
}

/// A release of a channel and the commit its tag points at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub tag: Tag,
    pub commit: String,
}

/// The one of `others` that `tag` would not come after, by its version or
/// by [`Tag::build`], and why.
pub fn not_after<'r>(
    tag: &Tag,
    others: impl Iterator<Item = &'r Release> + Clone,
) -> Option<String> {
    let highest = others
        .clone()
        .max_by(|a, b| a.tag.version.cmp(&b.tag.version))?;
    if highest.tag.version >= tag.version {
        return Some(format!(
            "`{}` does not sort after `{}`, a release of the channel at {}",
            tag.name, highest.tag.name, highest.commit
        ));
    }
    let latest = others.max_by_key(|other| other.tag.build())?;
    (latest.tag.build() >= tag.build()).then(|| {
        format!(
            "`{}` has the build number {}, which is not above {}, that of `{}`, a release of the \
             channel at {}",
            tag.name,
            tag.build(),
            latest.tag.build(),
            latest.tag.name,
            latest.commit
        )
    })
}

/// Why the place of `tag` among `releases`, those of the channel, forbids
/// its release: another one sorts after it, or an earlier one stands on a
/// commit of `later`, those of the default branch after the tag's own.
pub fn out_of_order(tag: &Tag, later: &[String], releases: &[Release]) -> Vec<String> {
    let others = releases.iter().filter(|release| release.tag != *tag);
    // Whoever has that release would lose the changes since.
    let above = others
        .clone()
        .find(|release| release.tag.version < tag.version && later.contains(&release.commit));
    above
        .map(|above| {
            format!(
                "`{}`, an earlier release, is of {}, a later commit of the default branch, so \
                 `{}` would take changes back",
                above.tag.name, above.commit, tag.name
            )
        })
        .into_iter()
        .chain(not_after(tag, others))
        .collect()
}

/// The tags of `commit`, the highest first.
fn tags_of<'r>(releases: &'r [Release], commit: &str) -> Vec<&'r Tag> {
    let mut tags: Vec<&Tag> = releases
        .iter()
        .filter(|release| release.commit == commit)
        .map(|release| &release.tag)
        .collect();
    tags.sort_by(|a, b| b.version.cmp(&a.version));
    tags
}

/// The tag by which `commit` is released, the highest that `finished` says
/// has its GitLab Release.
pub fn released<'r, E>(
    releases: &'r [Release],
    commit: &str,
    mut finished: impl FnMut(&Tag) -> Result<bool, E>,
) -> Result<Option<&'r Tag>, E> {
    for tag in tags_of(releases, commit) {
        if finished(tag)? {
            return Ok(Some(tag));
        }
    }
    Ok(None)
}

/// The tag of `commit`, which is not released, whose release can still be
/// finished: its highest, unless another of the channel has overtaken it.
pub fn to_finish<'r>(releases: &'r [Release], commit: &str) -> Option<&'r Tag> {
    let tag = *tags_of(releases, commit).first()?;
    let others = releases.iter().filter(|release| release.tag != *tag);
    not_after(tag, others).is_none().then_some(tag)
}

/// The release that follows `earlier`, all releases of the channel, on
/// `day` with `base`. Its number is the day's next one whatever the base, so
/// that [`Tag::build`] grows. This is the only place that decides a
/// channel's version.
pub fn next(
    template: &Template,
    base: &Version,
    day: u32,
    earlier: &[Release],
) -> Result<Tag, String> {
    let number = earlier
        .iter()
        .filter(|release| release.tag.day == day)
        .map(|release| release.tag.number)
        .max()
        .map_or(1, |number| number + 1);
    if number > MAX_PER_DAY {
        return Err(format!(
            "the channel has a release numbered {MAX_PER_DAY} on {day}, the most a day takes; \
             the next one can be tagged on the next day, by UTC"
        ));
    }
    let tag = template.tag(base, day, number)?;
    match not_after(&tag, earlier.iter()) {
        Some(why) => Err(why),
        None => Ok(tag),
    }
}

/// The UTC day of `at`, as `YYYYMMDD`.
pub fn utc_day(at: DateTime<Utc>) -> u32 {
    let date = at.date_naive();
    date.year_ce().1 * 10_000 + date.month() * 100 + date.day()
}

/// What the code contains of its upstream, in the file a channel names as its
/// `base`. Whoever takes a newer state of the upstream into the code, a
/// person or a tool, writes the file in the same change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(title = "cutwater upstream")]
pub struct Upstream {
    /// The upstream's name, as release notes show it.
    pub name: String,
    /// The newest release of the upstream that the code contains.
    pub release: UpstreamRelease,
    /// How far the code was taken from the upstream, where that is beyond
    /// the release: a later commit, such as a build between two releases.
    /// Without it, the code was taken up to the release.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub taken: Option<Taken>,
}

/// A release of the upstream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpstreamRelease {
    /// Its version, `<major>.<minor>.<patch>`. The channel's releases are
    /// prereleases of the patch after it.
    #[schemars(with = "String")]
    pub version: Version,
    /// Its tag in the upstream's repository.
    pub tag: String,
    /// The full name of the commit that the tag points at, which the code
    /// contains.
    pub commit: String,
}

/// The state of the upstream that the code was taken from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Taken {
    /// The full name of the newest commit of the upstream that the code
    /// contains. Release notes leave out this commit, that of the release,
    /// and those before them.
    pub commit: String,
    /// The tag that names the commit, where the upstream gave it one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
}

impl Upstream {
    pub fn parse(text: &str) -> Result<Upstream, String> {
        let upstream: Upstream = toml::from_str(text).map_err(|err| err.to_string())?;
        let release = &upstream.release;
        let taken = upstream.taken.as_ref();
        for (key, value) in [
            ("name", Some(&upstream.name)),
            ("release.tag", Some(&release.tag)),
            ("taken.tag", taken.and_then(|taken| taken.tag.as_ref())),
        ] {
            if value.is_some_and(|v| v.trim().is_empty() || v.contains(char::is_control)) {
                return Err(format!("`{key}` is empty or not one line of text"));
            }
        }
        let version = &release.version;
        if !version.pre.is_empty() || !version.build.is_empty() {
            return Err(format!(
                "`release.version` is {version}, but the base comes from a release \
                 `<major>.<minor>.<patch>`, without a prerelease or build metadata; name a later \
                 build under `[taken]`"
            ));
        }
        if version.patch == u64::MAX {
            return Err(format!(
                "`release.version` is {version}, whose patch number cannot be raised by one"
            ));
        }
        if let Some(named) = version_in(&release.tag)
            && named != *version
        {
            return Err(format!(
                "`release.version` is {version}, but `release.tag` is `{}`, the tag of {named}",
                release.tag
            ));
        }
        for (key, commit) in upstream.commits() {
            if !crate::git::is_full_name(commit) {
                return Err(format!(
                    "`{key}` is `{commit}`, not the full name of a commit"
                ));
            }
        }
        Ok(upstream)
    }

    /// The base of the releases of this code: the patch after the upstream's
    /// release, which [`Self::parse`] has checked to exist.
    pub fn base(&self) -> Version {
        let version = &self.release.version;
        Version::new(version.major, version.minor, version.patch + 1)
    }

    /// The commits of the upstream that the file names, each with its key.
    pub fn commits(&self) -> impl Iterator<Item = (&'static str, &str)> {
        let taken = self.taken.as_ref();
        std::iter::once(("release.commit", self.release.commit.as_str()))
            .chain(taken.map(|taken| ("taken.commit", taken.commit.as_str())))
    }

    /// The newest commit of the upstream that the code contains.
    pub fn commit(&self) -> &str {
        self.taken
            .as_ref()
            .map_or(&self.release.commit, |taken| &taken.commit)
    }

    /// The upstream's name for [`Self::commit`]: its tag, or else the
    /// commit, abbreviated.
    pub fn state(&self) -> &str {
        match &self.taken {
            None => &self.release.tag,
            Some(taken) => taken.tag.as_deref().unwrap_or(&taken.commit[..12]),
        }
    }
}

/// The version `<major>.<minor>.<patch>` that the tag `tag` spells out, as
/// `v2.4.0` and `atlas-2.4.0` do; `None` for a tag of another form, such as
/// `REL_17_2`.
fn version_in(tag: &str) -> Option<Version> {
    let mut found = tag
        .split(|c: char| !c.is_ascii_digit() && c != '.')
        .filter_map(|part| Version::parse(part).ok());
    found.next().filter(|_| found.next().is_none())
}

/// The JSON Schema of the base file, as the repository publishes it.
#[expect(
    clippy::expect_used,
    reason = "a schemars schema is a JSON value, which always serializes"
)]
pub fn json_schema() -> String {
    let schema = schemars::schema_for!(Upstream);
    let mut text = serde_json::to_string_pretty(&schema).expect("a schema serializes to JSON");
    text.push('\n');
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nightly() -> Template {
        "v{base}-nightly.{date}.{n}".parse().unwrap()
    }

    /// The releases with the tags `names`, each of a commit of its own.
    fn releases(names: &[&str]) -> Vec<Release> {
        names
            .iter()
            .map(|name| Release {
                tag: nightly().read(name).unwrap(),
                commit: format!("commit-of-{name}"),
            })
            .collect()
    }

    /// Two runs that overlap, as around midnight, make the tags `low` and
    /// `high`, and the pipeline of each checks its tag, checks it again and
    /// finishes its release. In every order of these steps, no release is
    /// finished after a higher one, and a run that follows any step finds
    /// the tip released, a release that `check` lets finish, or a next one.
    #[test]
    fn no_order_of_two_runs_releases_a_lower_version_later() {
        let [low, high] = ["v2.4.1-nightly.20260130.1", "v2.4.1-nightly.20260131.1"]
            .map(|name| nightly().read(name).unwrap());
        // The default branch, its tip first.
        let line = ["tip", "older"].map(str::to_string);
        let passes = |tag: &Tag, commit: &str, releases: &[Release], done: &[Tag]| {
            let at = line.iter().position(|id| id == commit).unwrap();
            let finished = |tag: &Tag| Ok::<_, ()>(done.contains(tag));
            out_of_order(tag, &line[..at], releases).is_empty()
                && released(releases, commit, finished).unwrap().is_none()
        };
        let mut outcomes: Vec<String> = Vec::new();
        for (position, commits) in [
            ("same commit", ["tip", "tip"]),
            ("low older", ["older", "tip"]),
            ("low newer", ["tip", "older"]),
        ] {
            let mut counts = std::collections::BTreeMap::new();
            // Each bit is the run that takes the next of the eight steps.
            for order in (0_u32..256).filter(|order| order.count_ones() == 4) {
                let runs: Vec<usize> = (0..8).map(|at| (order >> at & 1) as usize).collect();
                let mut steps = [0; 2];
                let mut may = [true; 2];
                let (mut releases, mut done) = (Vec::new(), Vec::new());
                // The second check and the end are one job of a resource
                // group, which runs one job at a time.
                let apart = |run: usize| {
                    let at: Vec<usize> = (0..8).filter(|at| runs[*at] == run).collect();
                    (at[2], at[3])
                };
                let (a, b) = (apart(0), apart(1));
                if a.0 < b.1 && b.0 < a.1 {
                    continue;
                }
                for run in runs {
                    let (tag, commit) = ([&low, &high][run], commits[run]);
                    match steps[run] {
                        0 => releases.push(Release {
                            tag: tag.clone(),
                            commit: commit.to_string(),
                        }),
                        1 | 2 => may[run] &= passes(tag, commit, &releases, &done),
                        _ if may[run] => {
                            assert!(!done.contains(&high), "{position} {order:08b}");
                            done.push(tag.clone());
                        }
                        _ => {}
                    }
                    steps[run] += 1;

                    let finished = |tag: &Tag| Ok::<_, ()>(done.contains(tag));
                    if released(&releases, "tip", finished).unwrap().is_some() {
                        continue;
                    }
                    let mut then = releases.clone();
                    let way = to_finish(&releases, "tip").cloned().unwrap_or_else(|| {
                        let tag = next(&nightly(), &low.base(), 20260201, &releases).unwrap();
                        then.push(Release {
                            tag: tag.clone(),
                            commit: "tip".to_string(),
                        });
                        tag
                    });
                    assert!(
                        passes(&way, "tip", &then, &done),
                        "{position} {order:08b} {}",
                        way.name
                    );
                }
                let names: Vec<&str> = done
                    .iter()
                    .map(|tag| if *tag == low { "low" } else { "high" })
                    .collect();
                *counts.entry(names.join(", ")).or_insert(0) += 1;
            }
            outcomes.push(format!("{position}: {counts:?}"));
        }
        // Which releases are finished, in which order, and in how many orders
        // of the steps.
        assert_eq!(
            outcomes,
            [
                r#"same commit: {"high": 27, "low": 3}"#,
                r#"low older: {"high": 27, "low, high": 3}"#,
                r#"low newer: {"": 24, "high": 3, "low": 3}"#,
            ]
        );
    }

    #[test]
    fn templates_have_one_form() {
        for template in [
            "v{base}-nightly.{date}.{n}",
            "{base}-nightly.{date}.{n}",
            "app/v{base}-pre-2.{date}.{n}",
        ] {
            let parsed: Template = template.parse().unwrap();
            assert_eq!(parsed.to_string(), template);
        }
        for (template, problem) in [
            ("v{version}", "is not of the form"),
            ("v{base}.{date}.{n}", "is not of the form"),
            ("v{base}-nightly.{n}.{date}", "is not of the form"),
            ("v{base}-nightly.{date}.{n}-x", "is not of the form"),
            ("{unit}-v{base}-nightly.{date}.{n}", "is not of the form"),
            ("v{base}-.{date}.{n}", "the label ``"),
            ("v{base}-a.b.{date}.{n}", "the label `a.b`"),
            ("v{base}-2026.{date}.{n}", "the label `2026`"),
            ("v1{base}-nightly.{date}.{n}", "a digit before"),
            ("v {base}-nightly.{date}.{n}", "git refuses"),
        ] {
            let message = template.parse::<Template>().unwrap_err();
            assert!(message.contains(problem), "{message}");
        }
    }

    #[test]
    fn tags_are_read_strictly() {
        let tag = nightly().read("v0.11.1-nightly.20261101.2").unwrap();
        assert_eq!(tag.base(), Version::new(0, 11, 1));
        assert_eq!((tag.day, tag.number), (20261101, 2));
        assert_eq!(tag.version.to_string(), "0.11.1-nightly.20261101.2");
        assert_eq!(tag.build(), 2026110102);
        for other in [
            "0.11.1-nightly.20261101.2",
            "v0.11.1-nightly.20260230.1",
            "v0.11.1-nightly.2026111.1",
            "v0.11.1-nightly.20261101.0",
            "v0.11.1-nightly.20261101.100",
            "v0.11.1-nightly.20261101.01",
            "v0.11.1-nightly.20261101",
            "v0.11.1-nightly.20261101.1.1",
            "v0.11.1-nightly.20261101.1+build",
            "v0.11.1-nightly2.20261101.1",
            "v0.11.1-other.20261101.1",
            "v00.11.1-nightly.20261101.1",
            "v0.11-nightly.20261101.1",
            "v0.11.1",
        ] {
            assert_eq!(nightly().read(other), None, "{other}");
        }
    }

    #[test]
    fn next_release_numbers_the_day() {
        let next = |day, earlier: &[&str]| {
            next(&nightly(), &Version::new(0, 11, 1), day, &releases(earlier)).map(|tag| tag.name)
        };
        let name = |name: &str| Ok(name.to_string());
        assert_eq!(next(20261101, &[]), name("v0.11.1-nightly.20261101.1"));
        let earlier = ["v0.11.1-nightly.20261101.1"];
        assert_eq!(next(20261101, &earlier), name("v0.11.1-nightly.20261101.2"));
        assert_eq!(next(20261102, &earlier), name("v0.11.1-nightly.20261102.1"));
        // Another base's release of the day counts, and 10 follows 9.
        assert_eq!(
            next(20261101, &["v0.11.0-nightly.20261101.9"]),
            name("v0.11.1-nightly.20261101.10")
        );
        let full = next(20261101, &["v0.11.1-nightly.20261101.99"]).unwrap_err();
        assert!(full.contains("numbered 99 on 20261101"), "{full}");
    }

    #[test]
    fn next_release_keeps_both_orders() {
        let refused = |base, earlier: &[&str]| {
            next(&nightly(), &base, 20261101, &releases(earlier)).unwrap_err()
        };
        // The base fell, on a later day.
        let message = refused(
            Version::new(0, 11, 1),
            &["v0.12.1-nightly.20261031.1", "v0.11.1-nightly.20261030.1"],
        );
        assert!(
            message.contains("does not sort after `v0.12.1-nightly.20261031.1`")
                && message.contains("commit-of-v0.12.1-nightly.20261031.1"),
            "{message}"
        );
        // The base rose, on an earlier day.
        let message = refused(Version::new(0, 1, 7), &["v0.1.6-nightly.20261105.1"]);
        assert!(
            message.contains("2026110101")
                && message.contains("2026110501")
                && message.contains("commit-of-v0.1.6-nightly.20261105.1"),
            "{message}"
        );
    }

    #[test]
    fn days_are_utc() {
        let at = DateTime::parse_from_rfc3339("2026-10-31T23:30:00-02:00").unwrap();
        assert_eq!(utc_day(at.to_utc()), 20261101);
    }

    #[test]
    fn a_tag_spells_out_its_version_or_does_not() {
        for (tag, version) in [
            ("v2.4.0", Some("2.4.0")),
            ("atlas-2.4.0", Some("2.4.0")),
            ("@acme/atlas@2.4.0", Some("2.4.0")),
            ("REL_17_2", None),
            ("v2.4", None),
            ("2026-10-release", None),
            ("atlas-2.4.0-node-24.1.0", None),
        ] {
            let found = version_in(tag).map(|version| version.to_string());
            assert_eq!(found.as_deref(), version, "{tag}");
        }
    }

    #[test]
    fn base_files_name_a_final_release_and_what_was_taken() {
        let commit = "0123456789abcdef0123456789abcdef01234567";
        let file = format!(
            "name = \"atlas\"\n[release]\nversion = \"0.1.13\"\ntag = \"v0.1.13\"\n\
             commit = \"{commit}\"\n"
        );
        let upstream = Upstream::parse(&file).unwrap();
        assert_eq!(upstream.base(), Version::new(0, 1, 14));
        assert_eq!((upstream.commit(), upstream.state()), (commit, "v0.1.13"));
        let later = commit.replace('0', "f");
        let taken = format!("{file}[taken]\ncommit = \"{later}\"\n");
        let upstream = Upstream::parse(&taken).unwrap();
        assert_eq!(upstream.base(), Version::new(0, 1, 14));
        assert_eq!(
            (upstream.commit(), upstream.state()),
            (later.as_str(), "f123456789ab")
        );
        let tagged = format!("{taken}tag = \"v0.1.14-pre.1\"\n");
        assert_eq!(Upstream::parse(&tagged).unwrap().state(), "v0.1.14-pre.1");
        for (text, problem) in [
            (file.replace("\"0.1.13\"", "\"0.1.13-rc.1\""), "0.1.13-rc.1"),
            (file.replace("\"0.1.13\"", "\"0.1.13+1\""), "0.1.13+1"),
            // The base could never fall again.
            (
                file.replace("\"0.1.13\"", "\"10.1.13\""),
                "10.1.13, but `release.tag` is `v0.1.13`",
            ),
            (
                file.replace("0.1.13", "0.1.18446744073709551615"),
                "cannot be raised by one",
            ),
            (
                file.replace(commit, "0123456"),
                "`release.commit` is `0123456`",
            ),
            (taken.replace(&later, "f12"), "`taken.commit` is `f12`"),
            (file.replace("atlas", " "), "`name`"),
            (file.replace("tag", "tags"), "tags"),
            (tagged.replace("v0.1.14-pre.1", ""), "`taken.tag`"),
        ] {
            let message = Upstream::parse(&text).unwrap_err();
            assert!(message.contains(problem), "{message}");
        }
    }
}
