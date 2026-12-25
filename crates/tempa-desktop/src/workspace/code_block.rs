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
        .rounded(cx.theme().radius_lg)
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

/// The command of a shell block, when there is exactly one that shows as what
/// it is and is not the unfinished end of `text`.
fn command_of(language: &str, code: &str, text: &str) -> Option<String> {
    const SHELLS: [&str; 7] = ["sh", "bash", "zsh", "fish", "shell", "powershell", "pwsh"];
    let command = code.trim();
    let hidden = |c: char| {
        // Control characters and the invisible format characters of Unicode.
        c.is_control()
            || matches!(c,
                '\u{ad}' | '\u{600}'..='\u{605}' | '\u{61c}' | '\u{6dd}' | '\u{70f}'
                | '\u{890}'..='\u{891}' | '\u{8e2}' | '\u{180e}' | '\u{200b}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}'
                | '\u{fff9}'..='\u{fffb}' | '\u{110bd}' | '\u{110cd}' | '\u{13430}'..='\u{1343f}'
                | '\u{1bca0}'..='\u{1bca3}' | '\u{1d173}'..='\u{1d17a}' | '\u{e0001}'..='\u{e007f}')
    };
    let unfinished = || text.trim_end().ends_with(command);
    (SHELLS.contains(&language)
        && !command.is_empty()
        && !command.ends_with('\\')
        && !command.contains(hidden)
        && !unfinished())
    .then(|| command.to_owned())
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
    pub(super) fn command_runner(cx: &mut Context<Self>) -> RunCommand {
        let this = cx.weak_entity();
        Arc::new(move |command, window, cx| {
            let _ = this.update(cx, |this, cx| this.run_command(command, window, cx));
        })
    }

    /// Runs `command` in the chat's folder: in the shell on screen while that
    /// one waits for a command, else in a new one.
    fn run_command(&mut self, command: &str, window: &mut Window, cx: &mut Context<Self>) {
        let taken = (self.active_terminal_view())
            .filter(|view| !view.read(cx).is_alive() || view.read(cx).is_busy())
            .cloned();
        self.show_terminal(window, cx);
        if taken.is_some() {
            self.add_terminal_tab(window, cx);
        }
        // No new shell came: nothing is typed into the program that runs there.
        if let Some(terminal) = (self.active_terminal_view()).filter(|v| taken.as_ref() != Some(v))
        {
            terminal.read(cx).send_text(&format!("{command}\n"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_one_finished_command_that_shows_as_it_is_can_run() {
        let reply = |code: &str| format!("Try:\n```sh\n{code}\n```\n");
        let command = |language: &str, code: &str| command_of(language, code, &reply(code));
        assert_eq!(command("sh", "git status\n").as_deref(), Some("git status"));
        assert_eq!(command("ts", "git status"), None);
        assert_eq!(command("sh", " \n"), None);
        assert_eq!(command("sh", "ls\nrm -r x"), None);
        assert_eq!(command("sh", "ls \\"), None);
        assert_eq!(command("sh", "echo \u{202e}olleh"), None);
        assert_eq!(command("sh", "echo a\u{200b}b"), None);
        // The reply was stopped inside the block.
        assert_eq!(
            command_of("sh", "rm -rf build", "Try:\n```sh\nrm -rf build"),
            None
        );
    }

    #[gpui_kit::test]
    fn a_command_goes_to_a_shell_that_waits_for_one(cx: &mut gpui_kit::TestAppContext) {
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
        wait("the second command", &|cx| shows(&second, "49", cx), cx);
        wait(
            "the shell",
            &|cx| !cx.read(|app| second.read(app).is_busy()),
            cx,
        );
        assert!(run("echo $((8 * 8))", cx) == second);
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
