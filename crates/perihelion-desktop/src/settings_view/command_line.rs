//! Settings, About: "Install command line tool", which links `perihelion` into
//! `~/.local/bin`, as T3 Code does for `t3`.

use std::path::PathBuf;

use perihelion_engine::CliCommand;

use gpui_kit::component::Disableable as _;

use super::*;

/// The command as last looked at, and the program it would run.
#[derive(Clone, Default)]
pub(super) struct CommandLine {
    exe: PathBuf,
    state: Option<CliCommand>,
}

/// Looks at the link off the UI thread; reading the login shell's PATH can take a while.
pub(super) fn look(window: &mut Window, cx: &mut Context<SettingsView>) {
    // Tests set the state themselves: they never touch the real home folder.
    if cfg!(test) || cfg!(windows) {
        return;
    }
    cx.spawn_in(window, async move |this, cx| {
        let found = cx
            .background_spawn(async move {
                let exe = std::env::current_exe().ok()?;
                let home = std::env::var_os("HOME").map(PathBuf::from)?;
                let state = CliCommand::state(&exe, &home, perihelion_acp::login_path(), &|name| {
                    std::env::var(name).ok()
                });
                Some(CommandLine {
                    exe,
                    state: Some(state),
                })
            })
            .await;
        let _ = this.update(cx, |this, cx| {
            if let Some(found) = found {
                this.command_line = found;
                cx.notify();
            }
        });
    })
    .detach();
}

impl SettingsView {
    pub(super) fn command_line_row(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let CommandLine { exe, state } = &self.command_line;
        let button =
            |id: &'static str, label: &'static str| Button::new(id).outline().small().label(label);
        let (note, control) = match state {
            Some(CliCommand::Installed { link }) => (
                format!(
                    "{} runs {}. Open a new terminal to use it.",
                    link.display(),
                    exe.display()
                ),
                button("remove-command-line", "Remove").on_click(
                    cx.listener(|this, _, window, cx| this.change_command_line(None, window, cx)),
                ),
            ),
            Some(CliCommand::Missing(plan)) => {
                let (link, exe) = plan.links();
                let line = plan.file().map_or_else(String::new, |file| {
                    format!(" It also adds one line to {file}, so that folder is on your PATH.")
                });
                let plan = plan.clone();
                (
                    format!("Links {} to {}.{line}", link.display(), exe.display()),
                    button("install-command-line", "Install command line tool").on_click(
                        cx.listener(move |this, _, window, cx| {
                            this.change_command_line(Some(plan.clone()), window, cx)
                        }),
                    ),
                )
            }
            Some(CliCommand::Blocked) => (
                "Perihelion did not add the command: another perihelion comes first, or your \
                 shell is not one it writes for."
                    .to_owned(),
                button("install-command-line", "Install command line tool").disabled(true),
            ),
            None => (
                "Run Perihelion's command line as perihelion from any terminal.".to_owned(),
                button("install-command-line", "Install command line tool").disabled(true),
            ),
        };
        setting_row(look, "perihelion command", Some(note.into()), control)
    }

    /// Installs `plan`, or removes the link when there is none.
    fn change_command_line(
        &mut self,
        plan: Option<perihelion_engine::CliPath>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let exe = self.command_line.exe.clone();
        cx.spawn_in(window, async move |this, cx| {
            let done = cx
                .background_spawn(async move {
                    match plan {
                        Some(plan) => plan.apply(),
                        None => std::env::var_os("HOME")
                            .map_or(Ok(()), |home| CliCommand::remove(&exe, home.as_ref())),
                    }
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                if let Err(error) = done {
                    this.status = Some(format!("Couldn't change the command: {error}").into());
                }
                look(window, cx);
                cx.notify();
            });
        })
        .detach();
    }
}
