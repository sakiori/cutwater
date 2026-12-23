//! Changelogs in the layout Changesets writes with its default changelog
//! format, `@changesets/changelog-git`, without commit hashes, so that a
//! repository that adopts cutwater keeps one consistent file.

use crate::changeset::Bump;

/// A changeset's entry for one unit's changelog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub bump: Bump,
    pub text: String,
}

/// The changelog section of one release: the version heading, then the
/// release's [`body`].
pub fn section(
    version: &str,
    dependencies_bump: Bump,
    entries: &[Entry],
    dependencies: &[(String, String)],
) -> String {
    format!(
        "## {version}\n\n{}",
        body(dependencies_bump, entries, dependencies)
    )
}

/// The changes of one release: the entries grouped by bump, major first,
/// with the updated dependencies among the changes of `dependencies_bump`:
/// patch, as in Changesets, or a higher bump a dependency caused.
pub fn body(
    dependencies_bump: Bump,
    entries: &[Entry],
    dependencies: &[(String, String)],
) -> String {
    let mut parts = Vec::new();
    for (bump, title) in [
        (Bump::Major, "Major Changes"),
        (Bump::Minor, "Minor Changes"),
        (Bump::Patch, "Patch Changes"),
    ] {
        let mut lines: Vec<String> = entries
            .iter()
            .filter(|entry| entry.bump == bump)
            .map(|entry| item(&entry.text))
            .collect();
        if bump == dependencies_bump.max(Bump::Patch) && !dependencies.is_empty() {
            let mut item = String::from("- Updated dependencies");
            for (name, version) in dependencies {
                item.push_str(&format!("\n  - {name}@{version}"));
            }
            lines.push(item);
        }
        if !lines.is_empty() {
            parts.push(format!("### {title}\n\n{}", lines.join("\n")));
        }
    }
    if parts.is_empty() {
        parts.push("No changes in this release.".to_string());
    }
    parts.join("\n\n")
}

/// A changeset's entry as a list item: its first line after the bullet, the
/// others indented below it.
fn item(text: &str) -> String {
    let mut lines = text.trim().split('\n').map(str::trim_end);
    let mut item = format!("- {}", lines.next().unwrap_or_default());
    for line in lines {
        item.push('\n');
        if !line.is_empty() {
            item.push_str("  ");
            item.push_str(line);
        }
    }
    item
}

/// Each distinct text of `sections`, in the order of its first unit, with
/// the names of every unit it belongs to: the members of a fixed group often
/// release the same changes, which the notes then give once.
pub fn shared<T: PartialEq>(
    sections: impl IntoIterator<Item = (String, T)>,
) -> Vec<(Vec<String>, T)> {
    let mut shared: Vec<(Vec<String>, T)> = Vec::new();
    for (name, text) in sections {
        match shared.iter_mut().find(|(_, other)| *other == text) {
            Some((names, _)) => names.push(name),
            None => shared.push((vec![name], text)),
        }
    }
    shared
}

/// The changelog `existing`, or a new one titled `# <title>`, with
/// `section` before its first version heading, as Changesets places it.
/// Without one, a changelog with an `Unreleased` heading takes it at the
/// end, above the link definitions, and any other after its first line.
pub fn prepend(existing: Option<&str>, title: &str, section: &str) -> String {
    let template = format!("\n\n{}\n", section.trim());
    let existing = existing.unwrap_or_default();
    if existing.is_empty() {
        return format!("# {title}{template}");
    }
    if let Some(at) = first_version_heading(existing) {
        return format!(
            "{}{}\n{}",
            &existing[..at],
            template.trim_start(),
            &existing[at..]
        );
    }
    if existing.lines().any(is_unreleased_heading) {
        let (text, links) = split_link_definitions(existing);
        let mut prepended = format!("{}{template}", text.trim_end());
        if !links.is_empty() {
            prepended.push('\n');
            prepended.push_str(links);
        }
        return prepended;
    }
    match existing.find('\n') {
        Some(at) => format!("{}{template}{}", &existing[..at], &existing[at + 1..]),
        None => format!("{existing}{template}"),
    }
}

/// The changes the changelog `text` lists for `version`: the text below its
/// version heading up to the next version heading, without the link
/// definitions that end a changelog, `None` when no heading names the
/// version.
pub fn released_entry(text: &str, version: &str) -> Option<String> {
    let mut lines = text.split_inclusive('\n');
    lines
        .by_ref()
        .find(|line| version_heading(line) == Some(version))?;
    let body: String = lines
        .take_while(|line| version_heading(line).is_none())
        .collect();
    Some(split_link_definitions(&body).0.trim().to_string())
}

/// The offset of the first line that is a version heading.
fn first_version_heading(text: &str) -> Option<usize> {
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        if version_heading(line).is_some() {
            return Some(offset);
        }
        offset += line.len();
    }
    None
}

/// The version of a Markdown heading line that starts with one, as
/// Changesets writes it, `## 1.2.3`, or as Keep a Changelog does,
/// `## [1.2.3]`, either followed by anything, such as a link or a date.
fn version_heading(line: &str) -> Option<&str> {
    let text = heading(line)?;
    let version = match text.strip_prefix('[') {
        Some(linked) => linked.split_once(']')?.0,
        None => text.split_whitespace().next()?,
    };
    let digits = version.chars().take_while(char::is_ascii_digit).count();
    let is_version = digits > 0
        && version[digits..].starts_with('.')
        && version[digits + 1..].starts_with(|c: char| c.is_ascii_digit());
    is_version.then_some(version)
}

/// Whether `line` heads the changes that no release holds yet,
/// `## [Unreleased]`.
fn is_unreleased_heading(line: &str) -> bool {
    heading(line).is_some_and(|text| {
        let name = match text.strip_prefix('[') {
            Some(linked) => linked.split_once(']').map_or("", |(name, _)| name),
            None => text,
        };
        name.eq_ignore_ascii_case("unreleased")
    })
}

/// The text of a Markdown heading line.
fn heading(line: &str) -> Option<&str> {
    let hashes = line.chars().take_while(|c| *c == '#').count();
    let rest = &line[hashes..];
    let text = rest.trim_start_matches([' ', '\t']);
    ((1..=6).contains(&hashes) && text.len() < rest.len()).then(|| text.trim_end())
}

/// Whether `line` defines a link reference: a label, then a destination that
/// only a title may follow.
fn is_link_definition(line: &str) -> bool {
    let Some((label, rest)) = line.split_once("]:") else {
        return false;
    };
    let mut words = rest.split_whitespace();
    label.starts_with('[')
        && !label.starts_with("[^")
        && words.next().is_some()
        && words
            .next()
            .is_none_or(|title| title.starts_with(['"', '\'', '(']))
}

/// `text` split before the link reference definitions, `[1.2.3]: <url>`,
/// and blank lines that end it.
fn split_link_definitions(text: &str) -> (&str, &str) {
    let mut end = text.len();
    let mut links = end;
    for line in text.split_inclusive('\n').rev() {
        let definition = is_link_definition(line);
        if !definition && !line.trim().is_empty() {
            break;
        }
        end -= line.len();
        if definition {
            links = end;
        }
    }
    text.split_at(links)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(bump: Bump, text: &str) -> Entry {
        Entry {
            bump,
            text: text.to_string(),
        }
    }

    #[test]
    fn section_in_the_layout_of_changesets() {
        let text = section(
            "1.5.0",
            Bump::Patch,
            &[
                entry(Bump::Patch, "Fix the export of empty tables."),
                entry(
                    Bump::Minor,
                    "Add the export endpoint.\r\n\r\nIt streams CSV:\n\n```sh\ncurl /export\n```  ",
                ),
                entry(Bump::Minor, "Accept filters."),
            ],
            &[
                ("@acme/core".to_string(), "2.0.0".to_string()),
                ("@acme/ui".to_string(), "1.0.1".to_string()),
            ],
        );
        expect_test::expect![[r#"
            ## 1.5.0

            ### Minor Changes

            - Add the export endpoint.

              It streams CSV:

              ```sh
              curl /export
              ```
            - Accept filters.

            ### Patch Changes

            - Fix the export of empty tables.
            - Updated dependencies
              - @acme/core@2.0.0
              - @acme/ui@1.0.1"#]]
        .assert_eq(&text);
        assert_eq!(
            section("2.2.0", Bump::Patch, &[], &[]),
            "## 2.2.0\n\nNo changes in this release."
        );
        // A major release caused by a peer dependency lists it among the
        // major changes.
        assert_eq!(
            section(
                "1.0.0",
                Bump::Major,
                &[entry(Bump::Patch, "Fix.")],
                &[("web".to_string(), "2.0.0".to_string())]
            ),
            "## 1.0.0\n\n### Major Changes\n\n- Updated dependencies\n  - web@2.0.0\n\n\
             ### Patch Changes\n\n- Fix."
        );
    }

    #[test]
    fn prepending() {
        let new = "## 1.5.0\n\n### Minor Changes\n\n- Add the export endpoint.";
        assert_eq!(
            prepend(None, "@acme/api", new),
            "# @acme/api\n\n## 1.5.0\n\n### Minor Changes\n\n- Add the export endpoint.\n"
        );
        assert_eq!(prepend(Some(""), "api", new), prepend(None, "api", new));
        assert_eq!(
            prepend(
                Some("# api\n\nIntro.\n\n## 1.4.2\n\n### Patch Changes\n\n- Fix.\n"),
                "api",
                new
            ),
            "# api\n\nIntro.\n\n## 1.5.0\n\n### Minor Changes\n\n- Add the export endpoint.\n\n## 1.4.2\n\n### Patch Changes\n\n- Fix.\n"
        );
        assert_eq!(
            prepend(Some("# Changelog of api\n\nIntro.\n"), "api", new),
            "# Changelog of api\n\n## 1.5.0\n\n### Minor Changes\n\n- Add the export endpoint.\n\nIntro.\n"
        );
        assert_eq!(
            prepend(Some("# api"), "api", new),
            "# api\n\n## 1.5.0\n\n### Minor Changes\n\n- Add the export endpoint.\n"
        );
    }

    #[test]
    fn entry_of_a_version() {
        let text = "# api\n\n## 1.5.0\n\n### Minor Changes\n\n- Add.\n\n## 1.5.0-beta.0\n\n\
                    - Beta.\n\n## 1.4.2\n\n### Patch Changes\n\n- Fix.\n";
        assert_eq!(
            released_entry(text, "1.5.0").as_deref(),
            Some("### Minor Changes\n\n- Add.")
        );
        assert_eq!(
            released_entry(text, "1.5.0-beta.0").as_deref(),
            Some("- Beta.")
        );
        assert_eq!(
            released_entry(text, "1.4.2").as_deref(),
            Some("### Patch Changes\n\n- Fix.")
        );
        assert_eq!(released_entry(text, "1.4"), None);
        assert_eq!(released_entry(text, "2.0.0"), None);
        let sections = prepend(Some(text), "api", &section("1.6.0", Bump::Patch, &[], &[]));
        assert_eq!(
            released_entry(&sections, "1.6.0").as_deref(),
            Some("No changes in this release.")
        );
    }

    #[test]
    fn keep_a_changelog_headings() {
        let new = "## 1.5.0\n\n- New.";
        for old in [
            "## [1.4.2]",
            "## [1.4.2] - 2026-12-23",
            "## [1.4.2](https://example.com/compare/v1.4.1...v1.4.2) - 2026-12-23",
            "## [1.4.2] - 2026-12-23 [YANKED]",
            "### [1.4.2](https://example.com/compare/v1.4.1...v1.4.2) (2026-12-23)",
            "## 1.4.2 - 2026-12-23",
        ] {
            let top = "# Changelog\n\nIntro.\n\n## [Unreleased]\n\n- Pending.\n\n";
            let existing = format!("{top}{old}\n\n- Old.\n");
            let text = prepend(Some(&existing), "api", new);
            assert_eq!(text, format!("{top}{new}\n\n{old}\n\n- Old.\n"), "{old}");
            assert_eq!(
                released_entry(&text, "1.5.0").as_deref(),
                Some("- New."),
                "{old}"
            );
            assert_eq!(
                released_entry(&text, "1.4.2").as_deref(),
                Some("- Old."),
                "{old}"
            );
        }
        assert_eq!(released_entry("## [1.4.2\n\n- Old.\n", "1.4.2"), None);
    }

    /// A changelog that has no release yet, only the section for the next
    /// one, as release-plz starts it.
    #[test]
    fn first_release_after_unreleased() {
        let new = "## 0.1.0\n\n- New.";
        for heading in [
            "## [Unreleased]",
            "## Unreleased",
            "## [unreleased](https://example.com)",
        ] {
            let top = format!("# Changelog\n\nIntro.\n\n{heading}\n");
            let text = prepend(Some(&top), "api", new);
            assert_eq!(text, format!("{top}\n{new}\n"), "{heading}");
            assert_eq!(released_entry(&text, "0.1.0").as_deref(), Some("- New."));
        }
        let links = "[unreleased]: https://example.com/compare/main\n";
        let text = prepend(
            Some(&format!(
                "# Changelog\n\n## [Unreleased]\n\n- Pending.\n\n{links}"
            )),
            "api",
            new,
        );
        assert_eq!(
            text,
            format!("# Changelog\n\n## [Unreleased]\n\n- Pending.\n\n{new}\n\n{links}")
        );
        assert_eq!(released_entry(&text, "0.1.0").as_deref(), Some("- New."));
    }

    /// A line that only looks like a link definition is part of its entry.
    #[test]
    fn link_definitions_end_no_entry() {
        let text = "## 1.0.0\n\n- Start.\n\n[Note]: read the guide.\n\n\
                    [1.0.0]: https://example.com \"First\"\n";
        assert_eq!(
            released_entry(text, "1.0.0").as_deref(),
            Some("- Start.\n\n[Note]: read the guide.")
        );
    }

    #[test]
    fn version_headings() {
        assert_eq!(first_version_heading("# a\n## 1.0.0\n"), Some(4));
        assert_eq!(first_version_heading("# a\n### v1.0.0\n#2.0\n"), None);
        assert_eq!(first_version_heading("####### 1.0\n#\t0.1.0"), Some(12));
    }
}
