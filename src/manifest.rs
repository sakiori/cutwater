//! The version manifest, `.cutwater/versions.toml`: the released version of
//! every unit and the tag of its release. Each unit's entry is one line, so
//! that the commit that last changed it is the unit's release commit.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result, bail};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::git::Git;

/// The manifest file, relative to the repository root.
pub const MANIFEST_FILE: &str = ".cutwater/versions.toml";

/// The released version of a unit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub version: semver::Version,
    /// The tag of the release, the unit's own or its fixed group's, under
    /// which `publish` finds it whatever the configuration says since.
    /// `None` for a seeded version, one that `init` recorded as released
    /// before the tool released the unit, from its registry or, for a unit
    /// that no registry takes, from the project's tags: it counts as
    /// released, and the tool neither publishes nor tags it.
    pub tag: Option<String>,
}

impl Entry {
    pub fn seeded(version: semver::Version) -> Entry {
        Entry { version, tag: None }
    }
}

/// The released versions of the units, by unit name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Manifest {
    pub units: BTreeMap<String, Entry>,
}

/// The file as it is written.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(
    title = "cutwater version manifest",
    description = "The released version of every unit and the tag of its release, in \
                   `.cutwater/versions.toml`. Only `cutwater init` and `cutwater version` write \
                   it."
)]
struct File {
    /// The release of each unit, by unit name.
    #[serde(default)]
    units: BTreeMap<String, FileEntry>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(
    untagged,
    expecting = "the entry of a unit is `{ version = \"<version>\", tag = \"<tag>\" }`, the \
                 unit's last release and its tag, or `{ version = \"<version>\", seeded = true }`, \
                 a version released before cutwater released the unit"
)]
#[schemars(rename = "UnitEntry")]
enum FileEntry {
    /// The unit's last release.
    Released(Released),
    /// A version released before cutwater released the unit, which `init`
    /// recorded: the one its registry lists, or, for a unit that no
    /// registry takes, the highest one the project's tags name, and 0.0.0
    /// where they name none. It counts as released, and cutwater neither
    /// publishes nor tags it; the unit's next release replaces the entry.
    Seeded(Seeded),
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Released {
    /// The version the release published.
    version: String,
    /// The tag of the release, the unit's own or its fixed group's. It
    /// stays as it is when the configuration gives later releases other
    /// tags.
    tag: String,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Seeded {
    /// The version released before.
    version: String,
    #[serde(deserialize_with = "only_true")]
    #[schemars(extend("const" = true))]
    seeded: bool,
}

fn only_true<'de, D: serde::Deserializer<'de>>(value: D) -> Result<bool, D::Error> {
    if bool::deserialize(value)? {
        Ok(true)
    } else {
        Err(serde::de::Error::custom("`seeded` is `true` or left out"))
    }
}

impl Manifest {
    /// The manifest of the repository at `root`; empty when the file does
    /// not exist, as before the first release.
    pub fn load(root: &Path) -> Result<Manifest> {
        let path = root.join(MANIFEST_FILE);
        if !path.exists() {
            return Ok(Manifest::default());
        }
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("cannot read {MANIFEST_FILE}"))?;
        Self::parse(&text)
    }

    /// The manifest of `commit`, empty where the commit has none. The inner
    /// error says why its text is no manifest this version of the tool
    /// reads; whoever compares with an earlier commit goes on without it,
    /// as no later commit can mend that one.
    pub fn at(git: &Git, commit: &str) -> Result<Result<Manifest>> {
        Ok(match git.file_at(commit, MANIFEST_FILE)? {
            Some(text) => Self::parse(&text),
            None => Ok(Manifest::default()),
        })
    }

    pub fn parse(text: &str) -> Result<Manifest> {
        let file: File =
            toml::from_str(text).map_err(|err| anyhow::anyhow!("{MANIFEST_FILE}: {err}"))?;
        let mut units = BTreeMap::new();
        let mut problems = Vec::new();
        for (name, entry) in file.units {
            let (version, tag) = match entry {
                FileEntry::Released(Released { version, tag }) => (version, Some(tag)),
                FileEntry::Seeded(Seeded { version, .. }) => (version, None),
            };
            // Every tag template holds the version.
            if let Some(tag) = tag.as_ref().filter(|tag| !tag.contains(&version)) {
                problems.push(format!(
                    "unit `{name}`: the tag `{tag}` is not that of a release at {version}, which \
                     it does not name"
                ));
                continue;
            }
            match semver::Version::parse(&version) {
                Ok(version) => {
                    units.insert(name, Entry { version, tag });
                }
                Err(err) => problems.push(format!(
                    "unit `{name}`: `{version}` is not a semantic version: {err}"
                )),
            }
        }
        if !problems.is_empty() {
            bail!("{MANIFEST_FILE}:\n  {}", problems.join("\n  "));
        }
        Ok(Manifest { units })
    }

    pub fn get(&self, unit: &str) -> Option<&Entry> {
        self.units.get(unit)
    }

    /// The text of the file: a comment, then the `[units]` table with one
    /// line per unit, ordered by name.
    pub fn render(&self) -> String {
        let mut text = String::from(
            "# The released version of every unit, and the tag of its release. Only `cutwater\n\
             # init` and `cutwater version` write this file.\n\n[units]\n",
        );
        for (name, entry) in &self.units {
            let version = toml_edit::Value::from(entry.version.to_string());
            let release = match &entry.tag {
                Some(tag) => format!("tag = {}", toml_edit::Value::from(tag)),
                None => "seeded = true".to_string(),
            };
            text.push_str(&format!(
                "{} = {{ version = {version}, {release} }}\n",
                key(name)
            ));
        }
        text
    }
}

/// A TOML key for `name`, quoted when it needs quotes.
fn key(name: &str) -> String {
    toml_edit::Key::new(name).display_repr().into_owned()
}

/// The JSON Schema of the manifest file, as the repository publishes it.
#[expect(
    clippy::expect_used,
    reason = "a schemars schema is a JSON value, which always serializes"
)]
pub fn json_schema() -> String {
    let schema = schemars::schema_for!(File);
    let mut text = serde_json::to_string_pretty(&schema).expect("a schema serializes to JSON");
    text.push('\n');
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn version(text: &str) -> semver::Version {
        semver::Version::parse(text).unwrap()
    }

    #[test]
    fn round_trip() {
        let mut manifest = Manifest::default();
        for (name, v, tag) in [
            ("core", "1.4.2", Some("core-v1.4.2")),
            ("@acme/web", "2.0.0-beta.1", Some("web/2.0.0-beta.1")),
            ("odd \"name\"", "0.1.0", None),
            ("api", "1.0.0", None),
        ] {
            manifest.units.insert(
                name.to_string(),
                Entry {
                    version: version(v),
                    tag: tag.map(str::to_string),
                },
            );
        }
        let text = manifest.render();
        expect_test::expect![[r##"
            # The released version of every unit, and the tag of its release. Only `cutwater
            # init` and `cutwater version` write this file.

            [units]
            "@acme/web" = { version = "2.0.0-beta.1", tag = "web/2.0.0-beta.1" }
            api = { version = "1.0.0", seeded = true }
            core = { version = "1.4.2", tag = "core-v1.4.2" }
            'odd "name"' = { version = "0.1.0", seeded = true }
        "##]]
        .assert_eq(&text);
        assert_eq!(Manifest::parse(&text).unwrap(), manifest);
    }

    #[test]
    fn empty_file() {
        assert_eq!(Manifest::parse("").unwrap(), Manifest::default());
        assert_eq!(
            Manifest::parse(&Manifest::default().render()).unwrap(),
            Manifest::default()
        );
    }

    /// A release has its tag and a seeded version has none: no other entry
    /// can be read, and the error says where it is and what one looks like.
    #[test]
    fn problems() {
        let error = |text: &str| format!("{:#}", Manifest::parse(text).unwrap_err());
        let message = error("[units]\napi = { version = \"1.4\", tag = \"v1.4\" }\n");
        assert!(
            message.contains("unit `api`: `1.4` is not a semantic version"),
            "{message}"
        );
        let message = error("[units]\napi = { version = \"1.4.0\", tag = \"v1.3.0\" }\n");
        assert!(
            message.contains("unit `api`: the tag `v1.3.0` is not that of a release at 1.4.0"),
            "{message}"
        );
        for entry in [
            "\"1.0.0\"",
            "{ version = \"1.0.0\" }",
            "{ version = \"1.0.0\", seeded = false }",
            "{ version = \"1.0.0\", tag = \"v1.0.0\", seeded = true }",
            "{ version = \"1.0.0\", tagged = true }",
        ] {
            let message = error(&format!("[units]\napi = {entry}\n"));
            assert!(
                message.contains(MANIFEST_FILE)
                    && message.contains("line 2")
                    && message.contains("the entry of a unit is `{ version = \"<version>\", tag"),
                "{entry}: {message}"
            );
        }
        let message = error("units = 1\n");
        assert!(message.contains("line 1"), "{message}");
    }
}
