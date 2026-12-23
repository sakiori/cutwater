//! Whether the bot may create a tag: its role in the project and the
//! project's protected tags, as GitLab decides it.

use std::collections::BTreeMap;

use anyhow::Result;

use super::{Bot, CreateAccess, Forge, GroupShare, ProtectedTag};

/// The access level that creating tags and releases needs.
const DEVELOPER: u32 = 30;
/// The highest role of a member, which a group share or a group membership
/// can give.
const OWNER: u32 = 50;
/// The access level of a protected tag rule for the instance's
/// administrators.
const ADMINISTRATOR: u32 = 60;

/// The scope GitLab gives for a fine-grained personal access token, whose
/// permissions stand elsewhere.
const FINE_GRAINED: &str = "granular";

/// What the bot may tag in the project.
pub struct TagRights<'f> {
    forge: &'f dyn Forge,
    pub bot: Bot,
    level: u32,
    protected: Vec<ProtectedTag>,
    grants: GroupGrants,
    /// Why the token's scope is not known to allow a tag, where it is not.
    pub unknown_scope: Option<String>,
}

/// Whether the bot may create a tag, with the message where it may not or
/// GitLab does not tell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TagRight {
    Allowed,
    Denied(String),
    Unknown(String),
}

impl<'f> TagRights<'f> {
    /// Asks for the token's scopes, the bot's role and the project's
    /// protected tags. The inner error says why the bot may create no tag at
    /// all.
    pub fn read(forge: &'f dyn Forge) -> Result<Result<TagRights<'f>, String>> {
        let bot = forge.bot()?;
        let unknown_scope = match forge.token_scopes()? {
            Some(scopes) if scopes.iter().any(|scope| scope == "api") => None,
            Some(scopes) if scopes.iter().any(|scope| scope == FINE_GRAINED) => Some(format!(
                "the token of the bot `{}` is a fine-grained one, whose permissions are not \
                 checked here; creating a tag needs that to create tags",
                bot.username
            )),
            Some(scopes) => {
                return Ok(Err(format!(
                    "the token of the bot `{}` has the scopes {}, but creating tags, releases and \
                     packages needs the scope `api`",
                    bot.username,
                    if scopes.is_empty() {
                        "none".to_string()
                    } else {
                        scopes.join(", ")
                    }
                )));
            }
            None => Some(format!(
                "GitLab does not tell the scopes of the token of the bot `{}`; creating a tag \
                 needs the scope `api`",
                bot.username
            )),
        };
        let level = forge.access_level(bot.id)?;
        if level < DEVELOPER && !bot.admin {
            return Ok(Err(format!(
                "the bot `{}` has the access level {} ({}) in the project, but creating tags, \
                 releases and packages needs Developer (30) or higher",
                bot.username,
                level,
                level_name(level)
            )));
        }
        Ok(Ok(TagRights {
            forge,
            bot,
            level,
            protected: forge.protected_tags()?,
            grants: GroupGrants::default(),
            unknown_scope,
        }))
    }

    /// Whether the bot may create the tag `tag`, which the messages call
    /// `what`.
    pub fn may_create(&mut self, tag: &str, what: &str) -> TagRight {
        let (bot, level) = (&self.bot, self.level);
        let rules: Vec<_> = self
            .protected
            .iter()
            .filter(|rule| wildcard_match(&rule.pattern, tag))
            .collect();
        if rules.is_empty() {
            return TagRight::Allowed;
        }
        let mut allowed = false;
        let mut unknown = Vec::new();
        for access in rules.iter().flat_map(|rule| &rule.create) {
            allowed |= match *access {
                CreateAccess::Level(0) | CreateAccess::DeployKey(_) => false,
                CreateAccess::Level(ADMINISTRATOR) => bot.admin,
                CreateAccess::Level(required) => level >= required,
                // GitLab also requires a user named by a rule to be a project member.
                CreateAccess::User(user) => user == bot.id && level > 0,
                CreateAccess::Group(group) => match self.grants.grant(self.forge, group, bot.id) {
                    Grant::Allowed => true,
                    Grant::Denied => false,
                    Grant::Unknown(why) => {
                        unknown.push(format!("group {group}: {why}"));
                        false
                    }
                },
            };
        }
        if allowed {
            return TagRight::Allowed;
        }
        if !unknown.is_empty() {
            return TagRight::Unknown(format!(
                "cannot tell whether the bot `{}` may create {what}, which a protected tag \
                 allows members of a group to create: {}",
                bot.username,
                unknown.join("; ")
            ));
        }
        let patterns: Vec<String> = rules
            .iter()
            .map(|rule| format!("`{}` ({})", rule.pattern, describe_rule(&rule.create)))
            .collect();
        TagRight::Denied(format!(
            "the bot `{}`, with the access level {} ({}), may not create {what}, which the \
             protected tag {} covers; allow it to create these tags, or raise its role",
            bot.username,
            level,
            level_name(level),
            patterns.join(" and ")
        ))
    }
}

/// Whether a protected tag rule that names a group lets the bot create the
/// tag. As GitLab decides it, the project must be shared with exactly that
/// group with the Developer role or higher, a share with a group above it
/// or the group owning the project does not count, and the bot must be a
/// member of the group itself, not through a group above it, with the
/// Developer role or higher.
#[derive(Default)]
struct GroupGrants {
    shares: Option<Result<Vec<GroupShare>, String>>,
    grants: BTreeMap<u64, Grant>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Grant {
    Allowed,
    Denied,
    /// GitLab's answers do not tell, for the reason given.
    Unknown(String),
}

impl GroupGrants {
    fn grant(&mut self, forge: &dyn Forge, group: u64, bot: u64) -> Grant {
        if let Some(grant) = self.grants.get(&group) {
            return grant.clone();
        }
        let shares = self
            .shares
            .get_or_insert_with(|| match forge.shared_groups() {
                Ok(Some(shares)) => Ok(shares),
                Ok(None) => Err(
                    "GitLab does not list the groups the project is shared with to \
                             the bot"
                        .to_string(),
                ),
                Err(err) => Err(format!("{err:#}")),
            });
        let grant = match shares {
            Err(why) => Grant::Unknown(why.clone()),
            Ok(shares) => {
                let shared = shares.iter().any(|share| {
                    share.group == group && (DEVELOPER..=OWNER).contains(&share.access)
                });
                if !shared {
                    Grant::Denied
                } else {
                    match forge.direct_group_member(group, bot) {
                        Ok(Some(level)) if (DEVELOPER..=OWNER).contains(&level) => Grant::Allowed,
                        Ok(_) => Grant::Denied,
                        Err(err) => Grant::Unknown(format!("{err:#}")),
                    }
                }
            }
        };
        self.grants.insert(group, grant.clone());
        grant
    }
}

/// Whether a protected tag's name or wildcard, in which `*` stands for any
/// text, matches `tag`.
fn wildcard_match(pattern: &str, tag: &str) -> bool {
    let mut parts = pattern.split('*');
    let first = parts.next().unwrap_or_default();
    let Some(mut rest) = tag.strip_prefix(first) else {
        return false;
    };
    let parts: Vec<&str> = parts.collect();
    let Some((last, middle)) = parts.split_last() else {
        return rest.is_empty();
    };
    for part in middle {
        match rest.find(part) {
            Some(at) => rest = &rest[at + part.len()..],
            None => return false,
        }
    }
    rest.ends_with(last)
}

fn level_name(level: u32) -> &'static str {
    match level {
        0 => "no member",
        1..=9 => "minimal access",
        10..=14 => "Guest",
        15..=19 => "Planner",
        20..=24 => "Reporter",
        25..=29 => "Security Manager",
        30..=39 => "Developer",
        40..=49 => "Maintainer",
        50..=59 => "Owner",
        _ => "administrator",
    }
}

fn describe_rule(create: &[CreateAccess]) -> String {
    let rules: Vec<String> = create
        .iter()
        .map(|access| match access {
            CreateAccess::Level(0) => "no one".to_string(),
            CreateAccess::Level(ADMINISTRATOR) => "administrators".to_string(),
            CreateAccess::Level(level) => format!("{} or higher", level_name(*level)),
            CreateAccess::User(user) => format!("user {user}"),
            CreateAccess::Group(group) => format!(
                "Developers and above of group {group}, where the project is shared with it"
            ),
            CreateAccess::DeployKey(key) => format!("deploy key {key}"),
        })
        .collect();
    if rules.is_empty() {
        "no one may create".to_string()
    } else {
        format!("may be created by {}", rules.join(", "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protected_tag_wildcards() {
        let cases = [
            ("*", "api-v1.0.0", true),
            ("api-v*", "api-v1.0.0", true),
            ("*-v*", "@acme/core-v1.0.0", true),
            ("v*", "api-v1.0.0", false),
            ("api-v1.0.0", "api-v1.0.0", true),
            ("api-v1.0.0", "api-v1.0.01", false),
            ("*@*.*.*", "@acme/core@1.2.3", true),
            ("*@*.*.*", "@acme/core@1.2", false),
            ("*.*.*", "1.2.3", true),
            ("*.*.*", "1.2.3-rc.1", true),
            ("*.*.*", "v1.2", false),
        ];
        for (pattern, tag, matches) in cases {
            assert_eq!(wildcard_match(pattern, tag), matches, "{pattern} {tag}");
        }
    }
}
