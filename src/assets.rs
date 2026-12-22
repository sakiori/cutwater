//! Release assets: the files a unit's asset patterns match, which CI built
//! before `publish`, with the names and checksums under which they go to
//! the project's generic package registry.

use std::path::Path;

use anyhow::{Context, Result, bail};
use globset::{Glob, GlobBuilder, GlobMatcher, GlobSet, GlobSetBuilder};
use sha2::{Digest, Sha256};

use crate::forge::Release;
use crate::units::Unit;

/// A file of a unit's release assets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asset {
    /// The file relative to the repository root, with `/` separators.
    pub path: String,
    /// The file's name, under which it is uploaded.
    pub name: String,
    /// The SHA-256 checksum of its content, in lowercase hex.
    pub sha256: String,
}

/// The file that `publish` writes over the files of a release, one line for
/// each as `sha256sum --check` reads it.
pub const CHECKSUMS: &str = "SHA256SUMS";

/// The Sigstore bundle that signs [`CHECKSUMS`], where a project asks for
/// one.
pub const SIGNATURE: &str = "SHA256SUMS.sigstore.json";

/// Whether `publish` writes the file `name` of a release itself.
pub fn is_written(name: &str) -> bool {
    name == CHECKSUMS || name == SIGNATURE
}

/// The file that `publish` writes itself and that the asset pattern
/// `written` asks for by its name; `None` for a pattern that only happens to
/// match it, as `dist/*` does, which takes the project's other files.
pub fn names_a_written_file(written: &str) -> Option<&'static str> {
    if !written.contains(CHECKSUMS) {
        return None;
    }
    let pattern = AssetPattern::new(written, "0.0.0").ok()?;
    [CHECKSUMS, SIGNATURE]
        .into_iter()
        .find(|name| pattern.names(name))
}

/// The content of [`CHECKSUMS`] over `files`, each with its name and its
/// SHA-256 checksum: the same bytes for the same files.
pub fn checksums<'a>(files: impl IntoIterator<Item = (&'a str, &'a str)>) -> Vec<u8> {
    let sorted: std::collections::BTreeMap<&str, &str> = files.into_iter().collect();
    sorted
        .into_iter()
        .map(|(name, sha256)| format!("{sha256}  {name}\n"))
        .collect::<String>()
        .into_bytes()
}

/// The placeholder of an asset pattern for the version the unit releases.
const VERSION: &str = "{version}";

/// `pattern` with `version` in place of `{version}`. A version holds no
/// character that a glob reads as anything but itself.
pub fn for_version(pattern: &str, version: &str) -> String {
    pattern.replace(VERSION, version)
}

/// An asset pattern for one version.
///
/// The generic package registry and a release know a file by its name
/// alone, so the pattern has to tell which names it gives, too. A file is
/// one of its assets where the path matches the pattern and the name one of
/// those, so that whatever is uploaded for a pattern is recognised by it
/// afterwards.
pub struct AssetPattern {
    path: GlobMatcher,
    names: GlobSet,
    /// Where the matches lie.
    directory: String,
}

impl AssetPattern {
    /// `written`, as the configuration states it, for `version`; an error
    /// says what is wrong with it.
    pub fn new(written: &str, version: &str) -> Result<AssetPattern, String> {
        let pattern = for_version(written, version);
        let glob = |pattern: &str| -> Result<Glob, String> {
            GlobBuilder::new(pattern)
                .literal_separator(true)
                .build()
                .map_err(|err| err.to_string())
        };
        let path = glob(&pattern)?.compile_matcher();
        let mut named = Vec::new();
        collect_names(&pattern, &mut named)?;
        if named.is_empty() {
            return Err(format!(
                "it names a directory; name the files in it, as `{written}*` does"
            ));
        }
        let mut names = GlobSetBuilder::new();
        for name in &named {
            names.add(glob(name)?);
        }
        Ok(AssetPattern {
            path,
            names: names.build().map_err(|err| err.to_string())?,
            directory: literal_prefix(&pattern),
        })
    }

    /// Whether the pattern can give a file named `name`.
    pub fn names(&self, name: &str) -> bool {
        self.names.is_match(name)
    }

    /// Whether the file `name` at `path`, relative to the repository root,
    /// is one of the pattern's assets.
    fn matches(&self, path: &str, name: &str) -> bool {
        self.path.is_match(path) && self.names(name)
    }
}

/// The characters of a glob that structure its path, each with its place:
/// `/`, and `{`, `,` and `}` of its alternatives. A backslash takes the
/// meaning from the character after it, except from a `/`; a character class
/// stands for one character of a name, so one that lists `/` alone or among
/// others is refused, unless it excludes it.
fn structure(pattern: &str) -> Result<Vec<(usize, char)>, String> {
    let mut found = Vec::new();
    let mut depth = 0usize;
    let mut chars = pattern.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        match c {
            '\\' => {
                if let Some((at, '/')) = chars.next() {
                    found.push((at, '/'));
                }
            }
            '[' => {
                let excludes = chars.next_if(|(_, c)| matches!(c, '!' | '^')).is_some();
                // A `]` that comes first is a character of the class.
                let mut first = true;
                for (_, c) in chars.by_ref() {
                    if c == ']' && !first {
                        break;
                    }
                    if c == '/' && !excludes {
                        return Err(
                            "`/` in a character class: a class stands for one character of a \
                             name; write the paths as alternatives, as `{a/b,a-b}`"
                                .to_string(),
                        );
                    }
                    first = false;
                }
            }
            '{' => {
                depth += 1;
                found.push((at, c));
            }
            '}' => {
                depth = depth.saturating_sub(1);
                found.push((at, c));
            }
            ',' if depth > 0 => found.push((at, c)),
            '/' => found.push((at, c)),
            _ => {}
        }
    }
    Ok(found)
}

/// Adds to `names` the patterns of the file names that the valid glob
/// `pattern` gives: what follows its last `/`, for each of its alternatives
/// where that `/` lies in one, as `dist/{l/kvm-linux,m/kvm-mac}` gives
/// `kvm-linux` and `kvm-mac`.
fn collect_names(pattern: &str, names: &mut Vec<String>) -> Result<(), String> {
    let structure = structure(pattern)?;
    let mut depth = 0usize;
    let mut start = 0;
    for &(at, c) in &structure {
        match c {
            '{' => depth += 1,
            '}' => depth -= 1,
            '/' if depth == 0 => start = at + 1,
            _ => {}
        }
    }
    // The ends of the alternatives of the group that is being read, and
    // whether one of them holds a `/`.
    let mut ends: Vec<usize> = Vec::new();
    let mut divided = false;
    for &(at, c) in structure.iter().filter(|(at, _)| *at >= start) {
        match c {
            '{' => {
                depth += 1;
                if depth == 1 {
                    ends = vec![at];
                    divided = false;
                }
            }
            ',' if depth == 1 => ends.push(at),
            '/' => divided = true,
            '}' => {
                depth -= 1;
                if depth > 0 || !divided {
                    continue;
                }
                let (before, after) = (&pattern[start..ends[0]], &pattern[at + 1..]);
                ends.push(at);
                for pair in ends.windows(2) {
                    let alternative = &pattern[pair[0] + 1..pair[1]];
                    // An empty alternative matches nothing.
                    if !alternative.is_empty() {
                        collect_names(&format!("{before}{alternative}{after}"), names)?;
                    }
                }
                return Ok(());
            }
            _ => {}
        }
    }
    if start < pattern.len() {
        names.push(pattern[start..].to_string());
    }
    Ok(())
}

/// The files of the repository at `root` that the unit's asset patterns
/// match for the release of `version`. Every pattern must match a file,
/// every file must have a name the generic package registry accepts, and no
/// two files may share a name.
pub fn resolve(root: &Path, unit: &Unit, version: &str) -> Result<Vec<Asset>> {
    let mut assets: Vec<Asset> = Vec::new();
    for written in &unit.assets {
        let pattern = &for_version(written, version);
        let matcher = AssetPattern::new(written, version).map_err(|problem| {
            anyhow::anyhow!(
                "the asset pattern `{written}` of unit `{}`: {problem}",
                unit.name
            )
        })?;
        let mut matched = false;
        let start = root.join(&matcher.directory);
        if start.exists() {
            for entry in walkdir::WalkDir::new(&start).sort_by_file_name() {
                let entry = entry.with_context(|| format!("cannot list {}", start.display()))?;
                if !entry.file_type().is_file() {
                    continue;
                }
                let relative = entry
                    .path()
                    .strip_prefix(root)
                    .with_context(|| {
                        format!("{} is outside {}", entry.path().display(), root.display())
                    })?
                    .components()
                    .map(|part| part.as_os_str().to_string_lossy())
                    .collect::<Vec<_>>()
                    .join("/");
                let name = entry.file_name().to_string_lossy().into_owned();
                if !matcher.matches(&relative, &name) {
                    continue;
                }
                if is_written(&name) {
                    bail!(
                        "the asset pattern `{written}` of unit `{}` matches {relative}, but \
                         `publish` writes {CHECKSUMS} over the release's files, and its \
                         signature, itself; delete the file before `publish`, or narrow the \
                         pattern",
                        unit.name
                    );
                }
                matched = true;
                if assets.iter().any(|asset| asset.path == relative) {
                    continue;
                }
                if !is_file_name(&name) {
                    bail!(
                        "the release asset {relative} of unit `{}` has a name the generic package \
                         registry refuses: it accepts letters, digits, `.`, `_`, `-`, `+`, `~` and \
                         `@`, with no `~` or `@` at either end",
                        unit.name
                    );
                }
                if let Some(other) = assets.iter().find(|asset| asset.name == name) {
                    bail!(
                        "the release assets {} and {relative} of unit `{}` have the same name, \
                         which the generic package registry keeps only once",
                        other.path,
                        unit.name
                    );
                }
                let content = std::fs::read(entry.path())
                    .with_context(|| format!("cannot read the release asset {relative}"))?;
                assets.push(Asset {
                    path: relative,
                    name,
                    sha256: sha256(&content),
                });
            }
        }
        if !matched {
            let named = if written == pattern {
                String::new()
            } else {
                format!(", `{pattern}` for this release,")
            };
            bail!(
                "the asset pattern `{written}`{named} of unit `{}` matches no file; build the \
                 release assets before `publish`",
                unit.name
            );
        }
    }
    Ok(assets)
}

/// What a release lacks of a unit's files.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Lacking {
    /// The files of the release that the unit's generic package holds and
    /// the release does not link, by name.
    pub unlinked: Vec<String>,
    /// The asset patterns, as written, for which the package holds no file.
    pub unmatched: Vec<String>,
}

impl Lacking {
    pub fn is_empty(&self) -> bool {
        self.unlinked.is_empty() && self.unmatched.is_empty()
    }
}

/// What `release` lacks of the files of a unit released at `version` with
/// the asset `patterns`. The files of the release are those of the unit's
/// generic package that a pattern names, as its release commit's pipeline
/// uploads every file it built there before it links any; any other file
/// `held` there is none of the release's. So the release must link each of
/// them, given by name and address, and the package must hold one for each
/// pattern. This needs none of the files, so it holds in a checkout where
/// they are not built. An error says what is wrong with a pattern.
pub fn lacking(
    patterns: &[String],
    version: &str,
    release: &Release,
    held: &[(String, String)],
) -> Result<Lacking, String> {
    let mut lacking = Lacking::default();
    let mut belongs = vec![false; held.len()];
    for written in patterns {
        let pattern = AssetPattern::new(written, version)
            .map_err(|problem| format!("the asset pattern `{written}`: {problem}"))?;
        let mut matched = false;
        for ((name, _), belongs) in held.iter().zip(&mut belongs) {
            if pattern.names(name) {
                matched = true;
                *belongs = true;
            }
        }
        if !matched {
            lacking.unmatched.push(written.clone());
        }
    }
    for ((name, url), _) in held.iter().zip(belongs).filter(|(_, belongs)| *belongs) {
        let linked = release
            .links
            .iter()
            .any(|link| link.name == *name && link.url == *url);
        if !linked && !lacking.unlinked.contains(name) {
            lacking.unlinked.push(name.clone());
        }
    }
    Ok(lacking)
}

/// The SHA-256 checksum of `content`, in lowercase hex.
pub fn sha256(content: &[u8]) -> String {
    Sha256::digest(content)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The directories of a pattern before its first component with a glob
/// character, where its matches lie.
fn literal_prefix(pattern: &str) -> String {
    let parts: Vec<&str> = pattern.split('/').collect();
    let literal: Vec<&str> = parts[..parts.len() - 1]
        .iter()
        .take_while(|part| !part.contains(['*', '?', '[', '{', '\\']))
        .copied()
        .collect();
    literal.join("/")
}

/// Whether the generic package registry accepts `name` as a file name.
fn is_file_name(name: &str) -> bool {
    let allowed =
        |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '+' | '~' | '@');
    let edge = |c: Option<char>| c.is_some_and(|c| c != '~' && c != '@');
    name.chars().all(allowed) && edge(name.chars().next()) && edge(name.chars().last())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_names_the_registry_accepts() {
        for name in ["cli-1.0.0-x86_64.tar.gz", "a+b~c@d", "x"] {
            assert!(is_file_name(name), "{name}");
        }
        for name in ["", "~a", "a@", "with space", "ü.tar"] {
            assert!(!is_file_name(name), "{name}");
        }
    }

    #[test]
    fn literal_prefixes() {
        assert_eq!(literal_prefix("dist/*.tar.gz"), "dist");
        assert_eq!(literal_prefix("target/dist/**/*.zip"), "target/dist");
        assert_eq!(literal_prefix("*.zip"), "");
        assert_eq!(literal_prefix("out/{a,b}/x.zip"), "out");
    }

    #[test]
    fn version_in_a_pattern() {
        assert_eq!(
            for_version("dist/cli-{version}-*.tar.gz", "1.2.0-rc.1+build.5"),
            "dist/cli-1.2.0-rc.1+build.5-*.tar.gz"
        );
        assert_eq!(for_version("dist/*", "1.2.0"), "dist/*");
        // The version's directory is where the files are looked for.
        assert_eq!(
            literal_prefix(&for_version("out/{version}/cli.zip", "1.2.0")),
            "out/1.2.0"
        );
    }

    #[test]
    fn release_links_every_file_of_its_patterns() {
        let url = |name: &str| format!("https://gitlab.example/{name}");
        let release = |names: &[&str]| Release {
            links: names
                .iter()
                .map(|name| crate::forge::LinkedAsset {
                    name: name.to_string(),
                    url: url(name),
                })
                .collect(),
        };
        let held = |names: &[&str]| -> Vec<(String, String)> {
            names
                .iter()
                .map(|name| (name.to_string(), url(name)))
                .collect()
        };
        let lacking = |patterns: &[String], release: &Release, held: &[(String, String)]| {
            super::lacking(patterns, "1.2.0", release, held).unwrap()
        };
        let patterns = [
            "dist/kvm-*".to_string(),
            "dist/{version}/SHA256SUMS".to_string(),
        ];
        let all = ["kvm-darwin-arm64", "kvm-linux-amd64", "SHA256SUMS"];
        assert!(lacking(&patterns, &release(&all), &held(&all)).is_empty());
        // A file of the package that the release does not link, although
        // its pattern has a linked file.
        assert_eq!(
            lacking(
                &patterns,
                &release(&["kvm-darwin-arm64", "SHA256SUMS"]),
                &held(&all)
            ),
            Lacking {
                unlinked: vec!["kvm-linux-amd64".to_string()],
                unmatched: Vec::new(),
            }
        );
        // A file that no pattern names is none of the release's.
        let with_other = held(&[
            "kvm-darwin-arm64",
            "kvm-linux-amd64",
            "SHA256SUMS",
            "kvm.sbom",
        ]);
        assert!(lacking(&patterns, &release(&all), &with_other).is_empty());
        // A link from elsewhere is not the package's file.
        let elsewhere = Release {
            links: vec![crate::forge::LinkedAsset {
                name: "kvm-linux-amd64".to_string(),
                url: "https://files.example/kvm-linux-amd64".to_string(),
            }],
        };
        assert_eq!(
            lacking(&patterns[..1], &elsewhere, &held(&["kvm-linux-amd64"])).unlinked,
            ["kvm-linux-amd64"]
        );
        // A pattern without a file in the package, whatever the release
        // links.
        assert_eq!(
            lacking(&patterns, &release(&all), &held(&["SHA256SUMS"])),
            Lacking {
                unlinked: Vec::new(),
                unmatched: vec!["dist/kvm-*".to_string()],
            }
        );
        assert!(lacking(&[], &release(&[]), &[]).is_empty());
        let versioned = ["dist/cli-{version}.tar.gz".to_string()];
        assert!(
            lacking(
                &versioned,
                &release(&["cli-1.2.0.tar.gz"]),
                &held(&["cli-1.2.0.tar.gz"])
            )
            .is_empty()
        );
        assert_eq!(
            lacking(
                &versioned,
                &release(&["cli-1.1.0.tar.gz"]),
                &held(&["cli-1.1.0.tar.gz"])
            )
            .unmatched,
            ["dist/cli-{version}.tar.gz"]
        );
    }

    #[test]
    fn names_of_a_pattern() {
        for (pattern, names) in [
            ("kvm", &["kvm"][..]),
            ("dist/kvm-*", &["kvm-*"]),
            ("dist/**", &["**"]),
            ("dist/**/*.zip", &["*.zip"]),
            ("dist/{a,b}.zip", &["{a,b}.zip"]),
            ("{dist,out}/kvm", &["kvm"]),
            ("dist/{l/kvm-linux,m/kvm-mac}", &["kvm-linux", "kvm-mac"]),
            ("{dist/a,out/b}.zip", &["a.zip", "b.zip"]),
            (
                "dist/kvm{/x,-{y,z/w}}.zip",
                &["x.zip", "kvm-y.zip", "w.zip"],
            ),
            ("dist/{a/{b,c},d}", &["{b,c}", "d"]),
            ("dist/{a/b,}", &["b"]),
            ("dist/[!/]*", &["[!/]*"]),
            ("dist/[]{]{a/b,c}", &["b", "[]{]c"]),
            ("dist/a\\{b/c", &["c"]),
            ("dist\\/kvm", &["kvm"]),
            ("dist/a,b", &["a,b"]),
        ] {
            let mut found = Vec::new();
            collect_names(pattern, &mut found).unwrap();
            assert_eq!(found, names, "{pattern}");
            assert!(AssetPattern::new(pattern, "1.2.0").is_ok(), "{pattern}");
        }
        // The pattern named instead is written as the configuration has it.
        let problem = AssetPattern::new("dist/{version}/", "0.0.0").err().unwrap();
        assert!(problem.contains("as `dist/{version}/*` does"), "{problem}");
        for pattern in [
            "dist/",
            "dist/{a/,b/}",
            "dist[/]kvm",
            "dist/[a/]",
            "dist/{a",
        ] {
            assert!(AssetPattern::new(pattern, "1.2.0").is_err(), "{pattern}");
        }
    }

    /// Whatever file a pattern takes, it names, and it takes none whose
    /// name it would not know again.
    #[test]
    fn pattern_names_the_files_it_takes() {
        for (pattern, taken, left) in [
            (
                "dist/{l/kvm-linux,m/kvm-mac}",
                &["dist/l/kvm-linux", "dist/m/kvm-mac"][..],
                &["dist/kvm-linux", "dist/l/kvm-mac"][..],
            ),
            ("dist/**", &["dist/a", "dist/b/c"], &["a"]),
            (
                "dist/kvm[!a]x",
                &["dist/kvm-x"],
                &["dist/kvm/x", "dist/kvmax"],
            ),
            ("**/{a,b/*}.zip", &["a.zip", "x/b/c.zip"], &["x/b.zip"]),
        ] {
            let pattern = AssetPattern::new(pattern, "1.2.0").unwrap();
            let name = |path: &str| path.rsplit('/').next().unwrap().to_string();
            for path in taken {
                assert!(pattern.matches(path, &name(path)), "{path}");
                assert!(pattern.names(&name(path)), "{path}");
            }
            for path in left {
                assert!(!pattern.matches(path, &name(path)), "{path}");
            }
        }
    }

    #[test]
    fn checksum() {
        assert_eq!(
            sha256(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
