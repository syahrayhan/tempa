//! What `@` in the composer offers besides files: chats by title, projects by name and
//! models by name, matched and capped as in T3 Code.

use std::path::Path;

use crate::palette_search::{Query, SearchText, ThreadSubject, score_thread};

const CHAT_ROWS: usize = 5;
const PROJECT_ROWS: usize = 5;
const MODEL_ROWS: usize = 8;
const PULL_ROWS: usize = 12;

/// The chats whose title matches `query`, best first, as places in `chats`, each a title
/// and the time it was last active. Nothing for a bare `@`, which stays a file list.
pub fn rank_chats(query: &str, chats: &[(&str, i64)], now_ms: i64) -> Vec<usize> {
    let Some(query) = Query::new(query) else {
        return Vec::new();
    };
    let mut found: Vec<(f32, usize)> = chats
        .iter()
        .enumerate()
        .filter_map(|(ix, (title, activity_at))| {
            let chat = ThreadSubject {
                title: SearchText::new(title),
                activity_at: *activity_at,
                ..ThreadSubject::default()
            };
            Some((score_thread(&query, &chat, now_ms, false)?.score, ix))
        })
        .collect();
    found.sort_by(|a, b| b.0.total_cmp(&a.0));
    found
        .into_iter()
        .take(CHAT_ROWS)
        .map(|(_, ix)| ix)
        .collect()
}

/// The projects whose name or own folder holds `query`, whole names first, as places in
/// `projects`, each a name and a folder.
pub fn rank_projects(query: &str, projects: &[(&str, &str)]) -> Vec<usize> {
    let query = query.to_lowercase();
    if query.is_empty() {
        return Vec::new();
    }
    let (mut whole, mut part) = (Vec::new(), Vec::new());
    for (ix, (name, folder)) in projects.iter().enumerate() {
        // The folders above are shared with every other project.
        let own = Path::new(folder).file_name().unwrap_or_default();
        let names = [name.to_lowercase(), own.to_string_lossy().to_lowercase()];
        if names.contains(&query) {
            whole.push(ix);
        } else if names.iter().any(|name| name.contains(&query)) {
            part.push(ix);
        }
    }
    whole.into_iter().chain(part).take(PROJECT_ROWS).collect()
}

/// The models `query` names, as places in `models`, each a label, an id and the agent that
/// has it. Every word has to start a word of those, so that letters scattered over a name
/// do not push files out of the list. One letter names none.
pub fn rank_models(query: &str, models: &[(&str, &str, &str)]) -> Vec<usize> {
    let spaced = query.to_lowercase().replace([':', '/'], " ");
    let spaced = spaced.trim();
    let unhyphenated = spaced.replace('-', " ");
    if unhyphenated.chars().filter(|c| !c.is_whitespace()).count() < 2 {
        return Vec::new();
    }
    for words in [spaced, unhyphenated.trim()] {
        let mut found: Vec<usize> = (0..models.len())
            .filter(|&ix| {
                let (label, id, agent) = models[ix];
                let all = format!("{label} {id} {agent}").to_lowercase();
                words
                    .split_whitespace()
                    .all(|word| starts_a_word(&all, word))
            })
            .collect();
        if !found.is_empty() {
            found.sort_by_key(|&ix| !models[ix].0.to_lowercase().starts_with(words));
            found.truncate(MODEL_ROWS);
            return found;
        }
    }
    Vec::new()
}

/// The pull requests the `#` word names, as places in `pulls`, each a number, the words it
/// is found by and whether this chat links it. `pulls` come most recently updated first.
/// Digits match numbers and words the rest; the exact number and linked ones lead.
pub fn rank_pulls(query: &str, pulls: &[(u64, &str, bool)]) -> Vec<usize> {
    let digits = query.chars().all(|c| c.is_ascii_digit());
    let exact = query.parse::<u64>().ok();
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    let mut found: Vec<usize> = (0..pulls.len())
        .filter(|&ix| {
            let (number, text, _) = pulls[ix];
            if digits {
                Some(number) == exact || number.to_string().contains(query)
            } else {
                let text = text.to_lowercase();
                words.iter().all(|word| text.contains(word))
            }
        })
        .collect();
    found.sort_by_key(|&ix| (Some(pulls[ix].0) != exact, !pulls[ix].2));
    found.truncate(PULL_ROWS);
    found
}

fn starts_a_word(text: &str, word: &str) -> bool {
    text.match_indices(word).any(|(at, _)| {
        !text[..at]
            .chars()
            .next_back()
            .is_some_and(char::is_alphanumeric)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chats_match_by_title_and_need_a_query() {
        let chats = [("Fix the login page", 1), ("Release notes", 2)];
        assert_eq!(rank_chats("login", &chats, 3), [0]);
        assert!(rank_chats("", &chats, 3).is_empty());
        assert!(rank_chats("zzz", &chats, 3).is_empty());
        let many = vec![("Login", 1); 9];
        assert_eq!(rank_chats("login", &many, 3).len(), 5);
    }

    #[test]
    fn projects_match_their_name_or_own_folder() {
        let projects = [
            ("Site", "/work/site-old"),
            ("Perihelion", "/work/perihelion"),
            ("Docs", "/work/site"),
        ];
        assert_eq!(rank_projects("site", &projects), [0, 2]);
        assert_eq!(rank_projects("docs", &projects), [2]);
        assert!(rank_projects("work", &projects).is_empty());
        assert!(rank_projects("", &projects).is_empty());
    }

    #[test]
    fn pull_requests_match_by_number_or_words_with_linked_ones_first() {
        let pulls = [
            (120, "Cache the login", false),
            (12, "Fix the login", false),
            (7, "Docs", true),
        ];
        assert_eq!(rank_pulls("", &pulls), [2, 0, 1]);
        assert_eq!(rank_pulls("12", &pulls), [1, 0]);
        assert_eq!(rank_pulls("0012", &pulls), [1]);
        assert_eq!(rank_pulls("LOGIN", &pulls), [0, 1]);
        assert!(rank_pulls("zzz", &pulls).is_empty());
        let many = vec![(1, "x", false); 20];
        assert_eq!(rank_pulls("", &many).len(), 12);
    }

    #[test]
    fn models_match_the_starts_of_words() {
        let models = [
            ("GPT-6 Sol", "gpt-6-sol", "Codex"),
            ("Opus 5.5", "claude-opus-5-5", "Claude Code"),
            ("Opus 5.5", "anthropic/opus", "OpenCode"),
        ];
        assert_eq!(rank_models("opus", &models), [1, 2]);
        assert_eq!(rank_models("opus:opencode", &models), [2]);
        assert_eq!(rank_models("gpt-sol", &models), [0]);
        assert!(rank_models("o", &models).is_empty());
        // Letters inside a word name nothing.
        assert!(rank_models("pus", &models).is_empty());
    }
}
