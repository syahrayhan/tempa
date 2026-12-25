//! Settings, Tools: agents outside Perihelion that may use its chats over MCP,
//! as under T3 Code's Sharing & access. See `engine/src/outside_agents.rs`.

use gpui_kit::ClipboardItem;
use gpui_kit::component::input::Input;
use perihelion_engine::{ClientTier, OUTSIDE_TOKEN_ENV};

use super::*;

const TITLE: &str = "Add an outside agent";

/// What the section holds between two draws.
pub(super) struct OutsideAgents {
    name: Entity<InputState>,
    tier: ClientTier,
    /// The commands of the client just added; its token is in them and is not
    /// kept anywhere else.
    added: Option<[(&'static str, String); 2]>,
}

impl OutsideAgents {
    pub(super) fn new(window: &mut Window, cx: &mut Context<SettingsView>) -> Self {
        Self {
            name: new_input(window, cx, "Name, such as Codex", ""),
            tier: ClientTier::ReadOnly,
            added: None,
        }
    }
}

/// `text` as one word of a POSIX shell.
fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// The commands that add `exe` to Claude Code and to Codex.
fn commands(exe: &str, data_dir: &str, token: &str) -> [(&'static str, String); 2] {
    let env = [
        format!("{OUTSIDE_TOKEN_ENV}={token}"),
        format!("PERIHELION_DATA_DIR={data_dir}"),
    ];
    let line = |start: &str, flag: &str| {
        let env: Vec<String> = env
            .iter()
            .map(|pair| format!("{flag} {}", quoted(pair)))
            .collect();
        format!("{start} {} -- {} mcp-server", env.join(" "), quoted(exe))
    };
    // Not `perihelion`: that is the server the app hands its own agents, and one in the
    // agent's settings takes its place.
    [
        (
            "Claude Code",
            line("claude mcp add perihelion-chats", "--env"),
        ),
        ("Codex", line("codex mcp add perihelion-chats", "--env")),
    ]
}

impl SettingsView {
    pub(super) fn outside_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let tiers = ClientTier::ALL.map(|tier| (tier.label(), tier));
        let tier = self.segmented(
            "outside-tier",
            "Access of the new client",
            &tiers,
            self.outside.tier,
            |this, tier, _, cx| {
                this.outside.tier = tier;
                cx.notify();
            },
            cx,
        );
        let add = h_flex()
            .gap_2()
            .flex_wrap()
            .child(
                div()
                    .w(px(220.))
                    .child(Input::new(&self.outside.name).small()),
            )
            .child(tier)
            .child(
                Button::new("add-outside-agent")
                    .outline()
                    .small()
                    .label("Add")
                    .on_click(cx.listener(|this, _, window, cx| this.add_outside(window, cx))),
            );
        let mut rows = vec![setting_row(
            look,
            TITLE,
            Some(
                "An agent in your terminal can then use Perihelion's chats over MCP while the \
                 app is open. Read only looks; Supervised asks you before each message, chat or \
                 stop; Full access does not ask. Access ends after 30 days."
                    .into(),
            ),
            add,
        )];
        for (ix, (app, command)) in self.outside.added.iter().flatten().enumerate() {
            let copy = command.clone();
            rows.push(
                h_flex()
                    .px_4()
                    .py_3()
                    .gap_3()
                    .justify_between()
                    .items_center()
                    .child(div().text_xs().text_color(look.muted).child(format!(
                        "{app}: run this once in a terminal. It holds the token, which is \
                             not shown again."
                    )))
                    .child(
                        Button::new(("copy-outside-command", ix))
                            .outline()
                            .small()
                            .label(format!("Copy {app} command"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                                this.status = Some("Command copied.".into());
                                cx.notify();
                            })),
                    )
                    .into_any_element(),
            );
        }
        let now = perihelion_core::now_ms();
        for (ix, client) in self
            .engine
            .outside_clients()
            .unwrap_or_default()
            .into_iter()
            .enumerate()
        {
            let days = (client.expires_at - now + 86_399_999) / 86_400_000;
            let left = match days {
                ..=0 => "expired".to_owned(),
                1 => "1 day left".to_owned(),
                days => format!("{days} days left"),
            };
            let id = client.id.clone();
            rows.push(
                h_flex()
                    .px_4()
                    .py_3()
                    .gap_3()
                    .justify_between()
                    .items_center()
                    .child(
                        v_flex()
                            .min_w_0()
                            .child(div().text_sm().child(client.name.clone()))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(look.muted)
                                    .child(format!("{}, {left}", client.tier.label())),
                            ),
                    )
                    .child(
                        Button::new(("revoke-outside-agent", ix))
                            .outline()
                            .small()
                            .label("Revoke")
                            .accessibility_label(format!("Revoke {}", client.name))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Err(error) = this.engine.revoke_outside_client(&id) {
                                    this.notice = Some(format!("Couldn't revoke: {error}").into());
                                }
                                this.outside.added = None;
                                cx.notify();
                            })),
                    )
                    .into_any_element(),
            );
        }
        rows
    }

    fn add_outside(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = read_text(&self.outside.name, cx);
        match self.engine.add_outside_client(&name, self.outside.tier) {
            Ok((_, token)) => {
                let exe = std::env::current_exe()
                    .map_or_else(|_| "perihelion".into(), |exe| exe.display().to_string());
                let data_dir = self.engine.data_dir().display().to_string();
                self.outside.added = Some(commands(&exe, &data_dir, &token));
                self.notice = None;
                self.outside
                    .name
                    .update(cx, |input, cx| input.set_value("", window, cx));
            }
            Err(error) => self.notice = Some(error.to_string().into()),
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_with_quotes_stays_one_word_of_the_command() {
        let [(_, claude), (_, codex)] = commands("/A b/pe'ri", "/data", "t0k");
        assert_eq!(
            claude,
            r#"claude mcp add perihelion-chats --env 'PERIHELION_MCP_TOKEN=t0k' --env 'PERIHELION_DATA_DIR=/data' -- '/A b/pe'\''ri' mcp-server"#
        );
        assert!(codex.starts_with("codex mcp add perihelion-chats --env "));
    }
}
