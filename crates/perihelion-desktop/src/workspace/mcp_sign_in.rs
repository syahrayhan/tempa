//! The notice in a chat whose MCP server needs a sign-in: "Sign in", or
//! "Don't ask again".

use super::*;

impl Workspace {
    /// Adds the notices written since the last look to the open chat.
    pub(super) fn show_mcp_notices(&mut self, cx: &mut Context<Self>) {
        let notices = self.engine.take_mcp_notices();
        let Some(open) = &mut self.open else {
            return;
        };
        // Another chat's notice is already saved; opening it shows it.
        for item in notices
            .into_iter()
            .filter(|item| item.thread_id == open.thread.id)
        {
            let ix = upsert(&mut open.items, item);
            open.transcript.changed(ix);
            cx.notify();
        }
    }

    pub(super) fn render_mcp_sign_in(
        &self,
        item: &Item,
        server: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self
            .settings
            .dismissed_mcp_sign_ins
            .iter()
            .any(|name| name == server)
        {
            return div().into_any_element();
        }
        let palette = theme::palette(cx);
        let (name, dismissed) = (server.to_owned(), server.to_owned());
        h_flex()
            .px_3()
            .py_1p5()
            .gap_2()
            .items_center()
            .rounded(cx.theme().radius)
            .bg(palette.inset)
            .text_xs()
            .text_color(palette.text_secondary)
            .child(Icon::new(IconName::Info).small())
            .child(div().flex_1().min_w_0().child(item.text.clone()))
            .child(
                Button::new(SharedString::from(format!("mcp-sign-in-{}", item.id)))
                    .small()
                    .primary()
                    .label("Sign in")
                    .accessibility_label(format!("Sign in to {server}"))
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.sign_in_mcp_server(&name, cx)),
                    ),
            )
            .child(
                Button::new(SharedString::from(format!("mcp-dont-ask-{}", item.id)))
                    .small()
                    .ghost()
                    .label("Don't ask again")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        match this.engine.dismiss_mcp_sign_in(&dismissed) {
                            Ok(saved) => {
                                this.settings.dismissed_mcp_sign_ins = saved.dismissed_mcp_sign_ins;
                            }
                            Err(error) => this.notice = Some(error.to_string().into()),
                        }
                        cx.notify();
                    })),
            )
            .into_any_element()
    }

    fn sign_in_mcp_server(&mut self, name: &str, cx: &mut Context<Self>) {
        // The server the open chat's project has under that name.
        let found = self.open.as_ref().and_then(|open| {
            self.engine
                .mcp_servers_of(&open.thread.project_id)
                .into_iter()
                .find(|server| server.name == name)
        });
        let Some(server) = found else {
            self.notice = Some(format!("{name} is no longer in Settings → Tools.").into());
            cx.notify();
            return;
        };
        self.notice = Some(format!("Finish the sign-in to {name} in your browser.").into());
        cx.notify();
        let name = name.to_owned();
        crate::mcp_sign_in::sign_in(self.engine.clone(), server, cx, move |this, result, _| {
            this.notice = Some(match result {
                Ok(()) => format!(
                    "Signed in to {name}. Restart the agent session if its tools are missing."
                )
                .into(),
                Err(why) => why.into(),
            });
        });
    }
}
