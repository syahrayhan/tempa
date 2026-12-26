//! API keys in pasted text, found as T3 Code finds them: whole lines with a
//! documented prefix and length, alone or as `NAME=value`. A false hit would
//! interrupt an ordinary paste, so unlisted shapes are left alone.

/// A key taken out of a paste. Holds the value: keep it in memory only.
#[derive(Clone, PartialEq, Eq)]
pub struct PastedKey {
    /// The paste's own name, or one guessed from the key's shape.
    pub name: String,
    pub value: String,
    /// The line as pasted, for "Paste as is".
    pub line: String,
}

impl std::fmt::Debug for PastedKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}=<sensitive>", self.name)
    }
}

/// Build tools ship variables with these prefixes to the browser, so their
/// values are already public.
const PUBLIC_PREFIXES: [&str; 9] = [
    "NEXT_PUBLIC_",
    "NUXT_PUBLIC_",
    "EXPO_PUBLIC_",
    "PUBLIC_",
    "VITE_",
    "REACT_APP_",
    "VUE_APP_",
    "GATSBY_",
    "STORYBOOK_",
];
const LINE_LIMIT: usize = 512;
const NAME_LIMIT: usize = 64;

fn alnum(b: u8) -> bool {
    b.is_ascii_alphanumeric()
}

fn url_safe(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

fn run(text: &str, lengths: std::ops::RangeInclusive<usize>, ok: fn(u8) -> bool) -> bool {
    lengths.contains(&text.len()) && text.bytes().all(ok)
}

/// Both cases with two capitals in a row, and a digit where the alphabet has
/// digits: camelCase names and slugs almost never do.
fn looks_random(body: &str, letters_only: bool) -> bool {
    body.bytes().any(|b| b.is_ascii_lowercase())
        && body
            .as_bytes()
            .windows(2)
            .any(|w| w.iter().all(u8::is_ascii_uppercase))
        && (letters_only || body.bytes().any(|b| b.is_ascii_digit()))
}

/// The name of the key `value` is shaped like.
fn key_name(value: &str) -> Option<&'static str> {
    let after = |prefix: &str| value.strip_prefix(prefix);
    let random = |name, body: &str| looks_random(body, false).then_some(name);
    let exact = |name, body: &str, length: usize, ok: fn(u8) -> bool| {
        run(body, length..=length, ok)
            .then(|| random(name, body))
            .flatten()
    };
    if let Some(body) = after("sk-or-v1-") {
        let hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
        return run(body, 64..=64, hex).then_some("OPENROUTER_API_KEY");
    }
    if let Some(rest) = after("sk-ant-api03-").or_else(|| after("sk-ant-admin01-")) {
        let body = rest.strip_suffix("AA")?;
        return exact("ANTHROPIC_API_KEY", body, 93, url_safe);
    }
    if let Some(body) = after("sk-ant-oat01-") {
        return run(body, 80..=120, url_safe)
            .then(|| random("CLAUDE_CODE_OAUTH_TOKEN", body))
            .flatten();
    }
    if let Some(body) = ["sk-proj-", "sk-svcacct-", "sk-admin-"]
        .into_iter()
        .find_map(after)
    {
        let halves = body.match_indices("T3BlbkFJ").any(|(at, mark)| {
            [&body[..at], &body[at + mark.len()..]]
                .iter()
                .all(|half| [58, 74].contains(&half.len()) && half.bytes().all(url_safe))
        });
        return halves.then(|| random("OPENAI_API_KEY", body)).flatten();
    }
    if let Some(body) = after("sk-") {
        let marked =
            body.len() == 48 && body.bytes().all(alnum) && body.get(20..28) == Some("T3BlbkFJ");
        return marked.then(|| random("OPENAI_API_KEY", body)).flatten();
    }
    if let Some(body) = ["ghp_", "gho_", "ghu_", "ghs_", "ghr_"]
        .into_iter()
        .find_map(after)
    {
        return exact("GITHUB_TOKEN", body, 36, alnum);
    }
    if let Some(body) = after("github_pat_") {
        let (id, secret) = body.split_once('_')?;
        return (run(id, 22..=22, alnum) && run(secret, 59..=59, alnum))
            .then(|| random("GITHUB_TOKEN", body))
            .flatten();
    }
    if let Some(body) = after("AIza") {
        return exact("GOOGLE_API_KEY", body, 35, url_safe);
    }
    if let Some(body) = after("gsk_") {
        return exact("GROQ_API_KEY", body, 52, alnum);
    }
    if let Some(body) = after("xai-") {
        return exact("XAI_API_KEY", body, 80, alnum);
    }
    if let Some(body) = after("hf_") {
        return (run(body, 34..=34, |b| b.is_ascii_alphabetic()) && looks_random(body, true))
            .then_some("HF_TOKEN");
    }
    if let Some(body) = after("pplx-") {
        return exact("PERPLEXITY_API_KEY", body, 48, alnum);
    }
    if let Some(body) = after("r8_") {
        return exact("REPLICATE_API_TOKEN", body, 37, alnum);
    }
    if let Some(body) = ["sk_live_", "sk_test_", "rk_live_", "rk_test_"]
        .into_iter()
        .find_map(after)
    {
        return run(body, 24..=247, alnum)
            .then(|| random("STRIPE_SECRET_KEY", body))
            .flatten();
    }
    if let Some(body) = after("npm_") {
        return exact("NPM_TOKEN", body, 36, alnum);
    }
    if let Some(body) = after("lin_api_") {
        return exact("LINEAR_API_KEY", body, 40, alnum);
    }
    if let Some(body) = after("SG.") {
        let (id, secret) = body.split_once('.')?;
        return (run(id, 22..=22, url_safe) && run(secret, 43..=43, url_safe))
            .then(|| random("SENDGRID_API_KEY", body))
            .flatten();
    }
    if let Some(body) = after("xoxb-").or_else(|| after("xoxp-")) {
        let parts: Vec<&str> = body.split('-').collect();
        let (last, ids) = parts.split_last()?;
        let digits = |part: &&str| run(part, 6..=LINE_LIMIT, |b| b.is_ascii_digit());
        return ((2..=3).contains(&ids.len())
            && ids.iter().all(digits)
            && run(last, 24..=64, alnum))
        .then_some("SLACK_TOKEN");
    }
    None
}

fn is_name(name: &str) -> bool {
    name.len() <= NAME_LIMIT
        && name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// `[export ]NAME=value`, the value quoted or not, a comment after it or not.
fn assignment(line: &str) -> Option<(&str, &str)> {
    let line = line.strip_prefix("export ").map_or(line, str::trim_start);
    let (name, rest) = line.split_once('=')?;
    let (name, rest) = (name.trim_end(), rest.trim_start());
    if !is_name(name) {
        return None;
    }
    let (value, rest) = match rest.chars().next()? {
        quote @ ('"' | '\'') => rest[1..].split_once(quote)?,
        _ => rest.split_at(rest.find([' ', '\t', '#']).unwrap_or(rest.len())),
    };
    let rest = rest.trim_start();
    (!value.is_empty() && (rest.is_empty() || rest.starts_with('#'))).then_some((name, value))
}

/// The key of one line, when the line is nothing but it.
fn key_of(line: &str) -> Option<PastedKey> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.len() > LINE_LIMIT {
        return None;
    }
    let assigned = assignment(trimmed);
    if let Some((name, _)) = assigned
        && PUBLIC_PREFIXES
            .iter()
            .any(|prefix| name.to_ascii_uppercase().starts_with(prefix))
    {
        return None;
    }
    let value = assigned.map_or(trimmed, |(_, value)| value);
    let shape = key_name(value)?;
    Some(PastedKey {
        name: assigned.map_or(shape, |(name, _)| name).to_owned(),
        value: value.to_owned(),
        line: line.to_owned(),
    })
}

/// The keys in `text` and the lines that are none, or `None` without a key.
pub fn pasted_keys(text: &str) -> Option<(Vec<PastedKey>, String)> {
    let mut keys = Vec::new();
    let mut rest = String::new();
    for line in text.split_inclusive(['\n', '\r']) {
        match key_of(line.trim_end_matches(['\n', '\r'])) {
            Some(key) => keys.push(key),
            None => rest.push_str(line),
        }
    }
    if rest.trim().is_empty() {
        rest.clear();
    }
    (!keys.is_empty()).then_some((keys, rest))
}

/// Why a key may not be called `name`: it has to work as an environment
/// variable, not be a key itself and not be taken.
pub fn key_name_problem(name: &str, taken: &[&str]) -> Option<&'static str> {
    if !is_name(name) || key_of(name).is_some() {
        Some("Use letters, digits and _ only.")
    } else if taken.contains(&name) {
        Some("Another key has this name.")
    } else {
        None
    }
}

/// What the message holds in place of a secured key.
pub fn pasted_key_reference(name: &str, file: &std::path::Path) -> String {
    format!(
        "{name} (saved in `{}`; read it inside commands and never print it)",
        file.display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A made-up body with the marks of a random one.
    fn body(length: usize) -> String {
        "aZQ7".chars().cycle().take(length).collect()
    }

    #[test]
    fn whole_lines_shaped_like_keys_are_taken_out_and_nothing_else() {
        let github = format!("ghp_{}", body(36));
        let openai = format!("sk-proj-{}T3BlbkFJ{}", body(58), body(74));
        let (keys, rest) = pasted_keys(&format!(
            "see\nexport MY_TOKEN='{github}' # ci\n{openai}\nbye"
        ))
        .unwrap();
        assert_eq!(rest, "see\nbye");
        assert_eq!(
            keys.iter()
                .map(|k| (k.name.as_str(), k.value.as_str()))
                .collect::<Vec<_>>(),
            [
                ("MY_TOKEN", github.as_str()),
                ("OPENAI_API_KEY", openai.as_str())
            ]
        );
        assert!(!format!("{keys:?}").contains(&github));
        for (value, name) in [
            (
                format!("sk-or-v1-{}", "0a".repeat(32)),
                "OPENROUTER_API_KEY",
            ),
            (format!("sk-ant-api03-{}AA", body(93)), "ANTHROPIC_API_KEY"),
            (
                format!("sk-ant-oat01-{}", body(90)),
                "CLAUDE_CODE_OAUTH_TOKEN",
            ),
            (
                format!("sk-{}T3BlbkFJ{}", body(20), body(20)),
                "OPENAI_API_KEY",
            ),
            (
                format!("github_pat_{}_{}", body(22), body(59)),
                "GITHUB_TOKEN",
            ),
            (format!("AIza{}", body(35)), "GOOGLE_API_KEY"),
            (format!("sk_live_{}", body(30)), "STRIPE_SECRET_KEY"),
            (format!("SG.{}.{}", body(22), body(43)), "SENDGRID_API_KEY"),
            (format!("xoxb-123456-1234567-{}", body(30)), "SLACK_TOKEN"),
        ] {
            assert_eq!(pasted_keys(&value).unwrap().0[0].name, name, "{value}");
        }
        for plain in [
            "a sentence about ghp_ tokens".to_owned(),
            format!("the key is {github}"),
            format!("VITE_KEY={github}"),
            format!("ghp_{}", "a".repeat(36)),
            format!("ghp_{}", body(35)),
            "npm_config_registry".to_owned(),
        ] {
            assert_eq!(pasted_keys(&plain), None, "{plain}");
        }
    }

    #[test]
    fn a_key_name_works_as_a_variable_and_is_not_a_key() {
        assert_eq!(key_name_problem("API_KEY_2", &["API_KEY"]), None);
        assert!(key_name_problem("API_KEY", &["API_KEY"]).is_some());
        assert!(key_name_problem("2KEY", &[]).is_some());
        assert!(key_name_problem(&format!("ghp_{}", body(36)), &[]).is_some());
    }
}
