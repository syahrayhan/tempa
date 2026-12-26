//! `perihelion://` links: open a chat, open a project, or a new chat with a
//! prompt filled in. A link is untrusted. It only says what to show: nothing is
//! sent, run or trusted because of one.
//!
//! - `perihelion://new?prompt=…[&project=<absolute folder>]`
//! - `perihelion://new?prompt=…[&repo=owner/name][&provider=…][&model=…]`
//! - `perihelion://chat/<id>[?prompt=…]`
//! - `perihelion://project?path=<absolute folder>`

use std::path::{Path, PathBuf};

use perihelion_core::ThreadId;
use perihelion_git::{RepoId, repo_of_remote};

/// The scheme the app bundle registers.
pub const LINK_SCHEME: &str = "perihelion";
/// Characters a link's prompt may have, as in T3 Code.
pub const LINK_PROMPT_MAX: usize = 8_000;
/// Bytes a whole link may have: an encoded prompt of the longest length fits.
const LINK_MAX: usize = 128 * 1024;

/// A prompt from a link, ready to be shown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkedPrompt {
    pub text: String,
    /// Invisible characters that were taken out; the user is warned of them.
    pub hidden: usize,
}

/// What a new chat's link asks for beside the prompt.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LinkWants {
    pub repo: Option<RepoId>,
    pub provider: Option<String>,
    pub model: Option<String>,
}

/// What a link asks to see.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeepLink {
    NewChat {
        prompt: Option<LinkedPrompt>,
        project: Option<PathBuf>,
        wants: LinkWants,
    },
    Chat {
        thread: ThreadId,
        prompt: Option<LinkedPrompt>,
    },
    Project {
        path: PathBuf,
    },
}

/// Reads a `perihelion://` link; `Err` says in plain words why it is refused.
pub fn parse_deep_link(link: &str) -> Result<DeepLink, String> {
    if link.len() > LINK_MAX {
        return Err("The link is too long.".into());
    }
    let url = url::Url::parse(link).map_err(|_| "The link is not valid.".to_owned())?;
    if url.scheme() != LINK_SCHEME {
        return Err("Not a Perihelion link.".into());
    }
    // The last of a repeated name wins, as with a web form.
    let value = |name: &str| {
        url.query_pairs()
            .filter(|(key, _)| key == name)
            .last()
            .map(|(_, value)| value.into_owned())
    };
    let prompt = value("prompt").map(|raw| linked_prompt(&raw)).transpose()?;
    let prompt = prompt.filter(|prompt| !prompt.text.is_empty());
    let folder = |name: &str| value(name).map(|path| linked_folder(&path)).transpose();
    let rest = url.path().trim_matches('/');
    match (url.host_str().unwrap_or(""), rest) {
        ("new", "") => {
            let named = |name: &str| {
                value(name)
                    .map(|value| value.trim().to_owned())
                    .filter(|value| !value.is_empty() && value.chars().all(|c| !hidden(c)))
            };
            Ok(DeepLink::NewChat {
                prompt,
                project: folder("project")?,
                wants: LinkWants {
                    repo: value("repo").map(|raw| linked_repo(&raw)).transpose()?,
                    provider: named("provider").map(|provider| provider.to_lowercase()),
                    model: named("model"),
                },
            })
        }
        ("chat", id) => {
            let plain = |c: char| c.is_ascii_alphanumeric() || c == '-';
            if id.is_empty() || id.len() > 64 || !id.chars().all(plain) {
                return Err("This link names no chat.".into());
            }
            Ok(DeepLink::Chat {
                thread: ThreadId::from(id.to_owned()),
                prompt,
            })
        }
        ("project", "") => Ok(DeepLink::Project {
            path: folder("path")?.ok_or("This link names no folder.")?,
        }),
        _ => Err("Perihelion does not know this kind of link.".into()),
    }
}

/// A repository named by a link: `owner/name` on GitHub, or its web address.
fn linked_repo(raw: &str) -> Result<RepoId, String> {
    let raw = raw.trim();
    let short = !raw.contains("://") && raw.matches('/').count() == 1 && !raw.contains(':');
    let url = if short {
        format!("https://github.com/{raw}")
    } else {
        raw.replacen("https://www.github.com/", "https://github.com/", 1)
    };
    // Only web addresses: an SSH one would have `ssh` asked about a link's host.
    url.starts_with("https://")
        .then(|| repo_of_remote(&url))
        .flatten()
        .filter(|_| {
            !url.chars()
                .any(|c| c.is_whitespace() || c.is_control() || hidden(c))
        })
        .ok_or_else(|| "This link names a repository Perihelion cannot read.".into())
}

/// How a link or a message names `repo`: with the host, unless it is GitHub.
pub fn repo_link_name(repo: &RepoId) -> String {
    if repo.domain.eq_ignore_ascii_case("github.com") {
        repo.path.clone()
    } else {
        repo.slug()
    }
}

/// A link that opens a new chat with `prompt` filled in, and what else it
/// names. `None` when there is no prompt or it is too long for a link.
pub fn new_chat_link(prompt: &str, wants: &LinkWants) -> Option<String> {
    let prompt = prompt.trim();
    if linked_prompt(prompt).ok()?.text.is_empty() {
        return None;
    }
    let mut url = url::Url::parse(&format!("{LINK_SCHEME}://new")).ok()?;
    {
        let mut query = url.query_pairs_mut();
        query.append_pair("prompt", prompt);
        if let Some(repo) = &wants.repo {
            let name = repo_link_name(repo);
            if name == repo.path {
                query.append_pair("repo", &name);
            } else {
                query.append_pair("repo", &format!("https://{name}"));
            }
        }
        if let Some(provider) = &wants.provider {
            query.append_pair("provider", provider);
            if let Some(model) = &wants.model {
                query.append_pair("model", model);
            }
        }
    }
    Some(url.into())
}

/// Whether nothing in `path` is invisible or makes it look like another.
pub fn reads_as_it_is(path: &Path) -> bool {
    !(path.to_string_lossy().chars()).any(|c| c.is_control() || hidden(c))
}

/// A folder named by a link or a command: a full path without control characters, or ones that
/// make it look like another.
fn linked_folder(path: &str) -> Result<PathBuf, String> {
    let path = PathBuf::from(path);
    if !path.is_absolute() || !reads_as_it_is(&path) {
        return Err("The folder in the link must be a full path.".into());
    }
    Ok(path)
}

/// Takes the invisible characters out of a linked prompt: a model reads them,
/// the person who checks the prompt does not see them.
fn linked_prompt(raw: &str) -> Result<LinkedPrompt, String> {
    if raw.chars().count() > LINK_PROMPT_MAX {
        return Err(format!(
            "This prompt is longer than {LINK_PROMPT_MAX} characters, so Perihelion did not open it."
        ));
    }
    let raw = raw.replace("\r\n", "\n");
    let mut hidden_count = 0;
    let visible: Vec<char> = raw
        .chars()
        .map(|c| {
            if matches!(c, '\r' | '\u{2028}' | '\u{2029}') {
                '\n'
            } else {
                c
            }
        })
        .filter(|&c| {
            let keep = !hidden(c);
            hidden_count += usize::from(!keep);
            keep
        })
        .collect();
    // A joiner stays only inside an emoji.
    let mut text = String::new();
    for (at, &c) in visible.iter().enumerate() {
        let emoji = |other: Option<&char>| {
            other.is_some_and(
                |&c| matches!(c, '\u{1f000}'..='\u{1faff}' | '\u{2190}'..='\u{2bff}' | '\u{fe0f}'),
            )
        };
        let before = at.checked_sub(1).and_then(|at| visible.get(at));
        if c == '\u{200d}' && !(emoji(before) && emoji(visible.get(at + 1))) {
            hidden_count += 1;
            continue;
        }
        text.push(c);
    }
    let text = text.trim().to_owned();
    if text.is_empty() && hidden_count > 0 {
        return Err("This prompt had only hidden characters, so it may be malicious. Perihelion did not open it.".into());
    }
    Ok(LinkedPrompt {
        text,
        hidden: hidden_count,
    })
}

/// The characters T3 Code strips from a linked prompt.
pub(crate) fn hidden(c: char) -> bool {
    matches!(c,
        '\u{0}'..='\u{8}' | '\u{b}' | '\u{c}' | '\u{e}'..='\u{1f}' | '\u{7f}'..='\u{9f}'
        | '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}'
        | '\u{180b}'..='\u{180f}' | '\u{200b}' | '\u{200c}' | '\u{200e}' | '\u{200f}'
        | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{3164}'
        | '\u{fe00}'..='\u{fe0d}' | '\u{feff}' | '\u{ffa0}' | '\u{fff0}'..='\u{fffb}'
        | '\u{1bca0}'..='\u{1bca3}' | '\u{1d173}'..='\u{1d17a}' | '\u{e0000}'..='\u{e0fff}')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prompt(text: &str, hidden: usize) -> Option<LinkedPrompt> {
        Some(LinkedPrompt {
            text: text.to_owned(),
            hidden,
        })
    }

    #[test]
    fn the_three_kinds_of_link_are_read() {
        assert_eq!(
            parse_deep_link("perihelion://new?prompt=Fix%20the%20build&project=%2Fwork%2Fapp"),
            Ok(DeepLink::NewChat {
                prompt: prompt("Fix the build", 0),
                project: Some("/work/app".into()),
                wants: LinkWants::default(),
            })
        );
        assert_eq!(
            parse_deep_link("perihelion://chat/ab-12?prompt=a+b"),
            Ok(DeepLink::Chat {
                thread: ThreadId::from("ab-12".to_owned()),
                prompt: prompt("a b", 0),
            })
        );
        assert_eq!(
            parse_deep_link("perihelion://project?path=/work/app"),
            Ok(DeepLink::Project {
                path: "/work/app".into()
            })
        );
    }

    #[test]
    fn a_link_names_a_repository_a_provider_and_a_model() {
        let wants = LinkWants {
            repo: repo_of_remote("https://github.com/owner/name.git"),
            provider: Some("codex".into()),
            model: Some("gpt-5.5".into()),
        };
        let link = new_chat_link(" Fix it & test ", &wants).unwrap();
        assert_eq!(
            link,
            "perihelion://new?prompt=Fix+it+%26+test&repo=owner%2Fname&provider=codex&model=gpt-5.5"
        );
        let read = |link: &str| match parse_deep_link(link) {
            Ok(DeepLink::NewChat { wants, .. }) => wants,
            other => panic!("{other:?}"),
        };
        assert_eq!(read(&link), wants);
        let lab = read("perihelion://new?prompt=x&repo=https://gitlab.com/a/b/c&provider=Codex");
        assert_eq!(lab.provider.as_deref(), Some("codex"));
        assert_eq!(repo_link_name(&lab.repo.unwrap()), "gitlab.com/a/b/c");
        for bad in [
            "nope",
            "git@github.com:o/n",
            "ssh://x/o/n",
            "https://example.com/o/n",
        ] {
            assert!(
                parse_deep_link(&format!("perihelion://new?prompt=x&repo={bad}")).is_err(),
                "{bad}"
            );
        }
        assert!(new_chat_link("  ", &wants).is_none());
        assert!(new_chat_link(&"a".repeat(LINK_PROMPT_MAX + 1), &wants).is_none());
    }

    #[test]
    fn what_a_link_may_not_say_is_refused() {
        for bad in [
            "https://new?prompt=x",
            "perihelion://run?command=rm",
            "perihelion://new/extra",
            "perihelion://chat/",
            "perihelion://chat/a%20b",
            "perihelion://project",
            "perihelion://project?path=relative",
            "perihelion://new?project=%2Fa%0Ab",
            "perihelion://new?prompt=%E2%80%8B%E2%80%8B",
        ] {
            assert!(parse_deep_link(bad).is_err(), "{bad}");
        }
        let long = format!(
            "perihelion://new?prompt={}",
            "a".repeat(LINK_PROMPT_MAX + 1)
        );
        assert!(parse_deep_link(&long).is_err());
    }

    #[test]
    fn invisible_characters_are_taken_out_and_counted() {
        // A zero-width space, a tag letter and a joiner between letters go; the
        // joiner of an emoji stays.
        let raw = "ok\u{200b}\u{e0041}a\u{200d}b \u{1f469}\u{200d}\u{1f4bb}\r\n";
        assert_eq!(
            linked_prompt(raw),
            Ok(LinkedPrompt {
                text: "okab \u{1f469}\u{200d}\u{1f4bb}".to_owned(),
                hidden: 3,
            })
        );
    }
}
