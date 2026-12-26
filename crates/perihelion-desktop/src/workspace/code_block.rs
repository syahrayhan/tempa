//! The bar on top of a code block: what the code is, and what to do with it.

use std::sync::Arc;

use super::*;
use gpui_kit::base::text::CodeBlock;
use gpui_kit::component::clipboard::Clipboard;
use gpui_kit::component::text::TextView;
use gpui_kit::{
    AvailableSpace, Bounds, Element, ElementId, GlobalElementId, InspectorElementId, LayoutId,
    Pixels, StyleRefinement, size,
};

/// Room for the bar, above the code.
const BAR: Pixels = px(30.);
/// How far the component library keeps a block's actions from its corner.
const INSET: Pixels = px(8.);

/// Runs a command of a reply in the terminal of its chat.
pub(super) type RunCommand = Arc<dyn Fn(&str, &mut Window, &mut App) + Send + Sync>;

/// The look of a code block that has the bar.
pub(super) fn block_style(cx: &App) -> StyleRefinement {
    StyleRefinement::default()
        .px_3p5()
        .pt(BAR + px(4.))
        .pb_3()
        .rounded(crate::theme::layout::radius_lg())
        .border_color(cx.theme().border.opacity(0.7))
}

/// Puts the bar on the code blocks of `view`. `run` comes with the whole text
/// and only once the reply is finished: half a command must not run.
pub(super) fn with_bar(view: TextView, run: Option<(SharedString, RunCommand)>) -> TextView {
    view.code_block_actions(move |block, _, cx| {
        let run = run.as_ref().and_then(|(text, run)| {
            let command = command_of(&block.lang()?, &block.code(), text)?;
            Some((command, run.clone()))
        });
        bar(block, run, cx)
    })
}

fn bar(block: &CodeBlock, run: Option<(String, RunCommand)>, cx: &App) -> gpui_kit::Div {
    let title = (block.meta().and_then(|meta| file_name(&meta)))
        .map(SharedString::from)
        .or_else(|| block.lang().filter(|lang| !lang.is_empty()))
        .unwrap_or_else(|| "text".into());
    let run = run.map(|(command, run)| {
        Button::new("run")
            .icon(IconName::Play)
            .ghost()
            .xsmall()
            .tooltip("Run in terminal")
            .accessibility_label("Run in terminal")
            .on_click(move |_, window, cx| run(&command, window, cx))
    });
    let row = h_flex()
        .w_full()
        .h(BAR - INSET)
        .gap_1()
        .pl(px(11.))
        .text_color(cx.theme().muted_foreground)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .font_family(cx.theme().mono_font_family.clone())
                .text_size(px(11.))
                .child(title),
        )
        .child(
            h_flex().gap_0p5().opacity(0.7).children(run).child(
                Clipboard::new("copy")
                    .value(block.code())
                    .tooltip("Copy code")
                    .accessibility_label("Copy code"),
            ),
        );
    div()
        .relative()
        .top(-px(3.))
        .left(px(3.))
        .child(FullWidth)
        .child(row)
}

/// The command of a shell block of `text`, when there is exactly one, it is
/// whole and it shows as what it is. Its comment is left out: zsh takes one at
/// the prompt for more arguments.
fn command_of(language: &str, code: &str, text: &str) -> Option<String> {
    const SHELLS: [&str; 7] = ["sh", "bash", "zsh", "fish", "shell", "powershell", "pwsh"];
    /// A terminal takes no longer line while its shell still starts.
    const LONGEST: usize = 1000;
    let line = code.trim();
    // shortcut: only ASCII, which has no invisible or look-alike letters; allow
    // more once other scripts are common in commands.
    if !SHELLS.contains(&language)
        || line.len() > LONGEST
        // `^old^new` runs the command before it, changed.
        || line.starts_with('^')
        || !line.bytes().all(|byte| (b' '..=b'~').contains(&byte))
        || !has_block(text, line)
    {
        return None;
    }
    let command = whole_command(line)?;
    (!command.is_empty()).then(|| command.to_owned())
}

/// Whether a code block of `text` ends with `line`, and the block has its end.
/// The blocks on screen can be older than the text.
fn has_block(text: &str, line: &str) -> bool {
    fn bare(line: &str) -> &str {
        line.trim_matches([' ', '\t', '>'])
    }
    let line = bare(line);
    let mut before = "";
    (text.lines().map(bare).filter(|now| !now.is_empty())).any(|now| {
        let ends = now.starts_with("```") || now.starts_with("~~~");
        std::mem::replace(&mut before, now) == line && ends
    })
}

/// `line` without its comment. Nothing when the shell would wait for more, as
/// after an open quote, or put an earlier command in place of a `!`.
fn whole_command(line: &str) -> Option<&str> {
    let (mut quote, mut escaped, mut in_word) = (None, false, false);
    let count = |line: &str, brackets: [char; 3]| line.matches(brackets).count();
    for (at, c) in line.char_indices() {
        match (quote, c) {
            _ if escaped => (escaped, in_word) = (false, true),
            (Some(open), _) if c == open => quote = None,
            (Some('\''), _) => {}
            (_, '\\') => escaped = true,
            (_, '!') if !line[at + 1..].starts_with([' ', '=']) && at + 1 < line.len() => {
                return None;
            }
            (Some(_), _) => {}
            (None, '"' | '\'' | '`') => (quote, in_word) = (Some(c), true),
            (None, '#') if !in_word => {
                // Inside brackets it may be no comment.
                let command = line[..at].trim_end();
                let closed = count(command, ['(', '{', '[']) == count(command, [')', '}', ']']);
                return closed.then_some(command);
            }
            (None, _) => in_word = !" ;&|()<>".contains(c),
        }
    }
    (quote.is_none() && !escaped && !line.contains("<<")).then_some(line)
}

/// The file a fence names after its language: `title="a b.ts"`, `file=a.ts` or
/// a word that looks like a path.
fn file_name(meta: &str) -> Option<String> {
    let lower = meta.to_ascii_lowercase();
    for key in ["title=", "file=", "filename="] {
        let Some(at) = lower.find(key) else { continue };
        if !(at == 0 || lower[..at].ends_with(char::is_whitespace)) {
            continue;
        }
        let value = &meta[at + key.len()..];
        let name = match value.chars().next() {
            Some(quote @ ('"' | '\'')) => value[1..].split(quote).next(),
            _ => value.split_whitespace().next(),
        };
        if let Some(name) = name.filter(|name| !name.trim().is_empty()) {
            return Some(name.to_owned());
        }
    }
    let is_path = |word: &&str| {
        let name = word.rsplit('/').next().unwrap_or(word);
        !word.starts_with(['-', '$', '+'])
            && word.chars().all(|c| {
                c.is_alphanumeric() || matches!(c, '_' | '@' | '.' | '/' | '-' | '+' | '~')
            })
            && name.rsplit_once('.').is_some_and(|(_, end)| {
                !end.is_empty() && end.chars().all(|c| c.is_ascii_alphanumeric())
            })
            && name.parse::<f64>().is_err()
    };
    meta.split_whitespace().find(is_path).map(str::to_owned)
}

/// Nothing to see, as wide as the block. The component library puts the actions
/// into a corner that is as wide as they are; this makes it the whole edge.
struct FullWidth;

impl Element for FullWidth {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        _: &mut App,
    ) -> (LayoutId, ()) {
        let measure = |known: gpui_kit::Size<Option<Pixels>>,
                       available: gpui_kit::Size<AvailableSpace>,
                       _: &mut Window,
                       _: &mut App| {
            let offered = match available.width {
                AvailableSpace::Definite(width) => width,
                _ => px(0.),
            };
            size(known.width.unwrap_or(offered), px(0.))
        };
        let id = window.request_measured_layout(Default::default(), measure);
        (id, ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut Window,
        _: &mut App,
    ) {
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        _: &mut Window,
        _: &mut App,
    ) {
    }
}

impl Workspace {
    /// For the code blocks of the open chat's replies.
    pub(super) fn command_runner(chat: &ThreadId, cx: &mut Context<Self>) -> RunCommand {
        let this = cx.weak_entity();
        let chat = chat.clone();
        Arc::new(move |command, window, cx| {
            let _ = this.update(cx, |this, cx| {
                // Not in the folder of a chat that opened since this was drawn.
                if (this.open.as_ref()).is_some_and(|open| open.thread.id == chat) {
                    this.run_command(command, window, cx);
                }
            });
        })
    }

    /// Runs `command` in the chat's folder: in the shell on screen when nothing
    /// was typed there yet, else in a new one.
    fn run_command(&mut self, command: &str, window: &mut Window, cx: &mut Context<Self>) {
        let folder = self.terminal_dir();
        if !folder.is_dir() {
            self.notice = Some(format!("The folder {} is missing.", folder.display()).into());
            cx.notify();
            return;
        }
        let taken = (self.active_terminal_view())
            .filter(|view| !view.read(cx).is_fresh())
            .cloned();
        self.show_terminal(window, cx);
        if taken.is_some() {
            self.add_terminal_tab(window, cx);
        }
        // No new shell came: nothing is typed into the program that runs there.
        if let Some(terminal) = (self.active_terminal_view()).filter(|v| taken.as_ref() != Some(v))
        {
            let terminal = terminal.clone();
            terminal.update(cx, |terminal, _| terminal.run_line(command));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::test::TestWindowExt as _;

    #[test]
    fn only_one_whole_command_that_shows_as_it_is_can_run() {
        let command = |code: &str| {
            let reply = format!("Try:\n- this\n  ```sh\n  {code}\n\n  ```\n");
            command_of("sh", code, &reply)
        };
        for whole in [
            "git status",
            "echo 'a # b' \"it's\" a#b \\#c ${#x}",
            "echo \\\" x",
            "[ ! -f a ] && [ b != c ] && echo 'done!!' hi!",
        ] {
            assert_eq!(command(whole).as_deref(), Some(whole));
        }
        for (code, runs) in [
            ("rm -f dist # not src", "rm -f dist"),
            ("ls;# all", "ls;"),
            ("echo \\ # a", "echo \\ # a"),
        ] {
            assert_eq!(command(code).as_deref(), Some(runs), "{code}");
        }
        for not in [
            " ",
            "# only a note",
            "ls\nrm -r x",
            "ls \\",
            "echo \"it",
            "echo 'it",
            "echo `date",
            "cat <<EOF",
            "sudo !!",
            "^old^new",
            "git commit -m \"Ship it!\"",
            "git commit -m \"$(echo \"fix # 12\")\"",
            "rm -f (#i)readme*",
            "a\rb",
            "a\x03b",
            "\x1b[201~ls",
            "echo a\u{200b}b",
            "echo \u{202e}olleh",
            "echo a\u{3164}b",
            &"a".repeat(1001),
        ] {
            assert_eq!(command(not), None, "{not:?}");
        }
        assert_eq!(command_of("ts", "ls", "```ts\nls\n```"), None);
        // The reply was stopped inside the block, or has grown since.
        for text in ["```sh\nrm -rf a", "```sh\nrm -rf a/cache\n```"] {
            assert_eq!(command_of("sh", "rm -rf a", text), None);
        }
        assert!(command_of("sh", "ls", "> ```sh\r\n> ls\r\n> ```").is_some());
    }

    #[gpui_kit::test]
    fn a_command_goes_to_a_shell_nothing_was_typed_in(cx: &mut gpui_kit::TestAppContext) {
        cx.executor().allow_parking();
        let (owner, window, _, _dirs) = shortcuts::tests::window_with_chats(cx, &["One"]);
        let run = |command: &str, cx: &mut gpui_kit::TestAppContext| {
            let ran = cx.update_window(window, |_, window, app| {
                owner.update(app, |this, cx| {
                    this.settings.terminal_shell = "/bin/sh".into();
                    this.run_command(command, window, cx);
                    this.active_terminal_view().unwrap().clone()
                })
            });
            ran.unwrap()
        };
        let wait = |what: &str,
                    done: &dyn Fn(&mut gpui_kit::TestAppContext) -> bool,
                    cx: &mut gpui_kit::TestAppContext| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
            while !done(cx) {
                assert!(std::time::Instant::now() < deadline, "{what}");
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        };
        let first = run("echo $((6 * 7)); sleep 60", cx);
        let shows = |view: &Entity<TerminalView>, text: &str, cx: &mut gpui_kit::TestAppContext| {
            cx.read(|app| view.read(app).recent_text(100).contains(text))
        };
        wait("the first command", &|cx| shows(&first, "42", cx), cx);
        wait("sleep", &|cx| cx.read(|app| first.read(app).is_busy()), cx);
        let second = run("echo $((7 * 7))", cx);
        assert!(first != second);
        // The second command may still be about to start.
        assert!(run("echo $((8 * 8))", cx) != second);
        wait("the second command", &|cx| shows(&second, "49", cx), cx);
        // Nor does it go behind what the user left at a prompt.
        let own = cx.update_window(window, |_, window, app| {
            owner.update(app, |this, cx| {
                this.add_terminal_tab(window, cx);
                this.active_terminal_view().unwrap().clone()
            })
        });
        let own = own.unwrap();
        wait(
            "the shell",
            &|cx| cx.read(|app| own.read(app).is_fresh()),
            cx,
        );
        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string("rm -rf ".into()));
        cx.update_window(window, |_, window, app| {
            window.focus(&own.read(app).focus_handle(), app);
            window.render_frame(app);
            window.dispatch_action(Box::new(crate::terminal_view::PasteClipboard), app);
        })
        .unwrap();
        cx.run_until_parked();
        assert!(!cx.read(|app| own.read(app).is_fresh()));
        assert!(run("echo $((9 * 9))", cx) != own);
        // Without its folder the command would run in another one.
        cx.update_window(window, |_, window, app| {
            owner.update(app, |this, cx| {
                this.open.as_mut().unwrap().workdir = "/no/such/folder".into();
                this.run_command("ls", window, cx);
                assert!(this.active_terminal_view().is_none());
                assert!(this.notice.as_ref().unwrap().contains("missing"));
            })
        })
        .unwrap();
    }

    #[test]
    fn a_fence_names_its_file() {
        for (meta, name) in [
            ("title=\"src/my file.ts\"", Some("src/my file.ts")),
            ("showLines file=a.ts", Some("a.ts")),
            ("FileName='b.rs' x", Some("b.rs")),
            ("src/main.rs", Some("src/main.rs")),
            (
                ".github/workflows/ci.yml {1,3}",
                Some(".github/workflows/ci.yml"),
            ),
            ("subtitle=x", None),
            ("1.5 --flag.x $a.b", None),
            ("title=\"\"", None),
        ] {
            assert_eq!(file_name(meta).as_deref(), name, "{meta}");
        }
    }
}
