//! What Settings says under a managed policy: who manages this Mac and what
//! they fix. Locked switches are drawn in `pages.rs`.

use super::*;

impl SettingsView {
    /// Who fixed the switch that is `on` and changes what `apply` sets.
    pub(super) fn managed_by(&self, on: bool, apply: fn(&mut AppSettings, bool)) -> Option<String> {
        let policy = self.engine.managed_policy()?;
        let mut flipped = self.settings.clone();
        apply(&mut flipped, !on);
        self.engine
            .policy_locks_change(&self.settings, &flipped)
            .then(|| policy.organization().to_owned())
    }

    pub(super) fn policy_banner(&self, look: &Look) -> Option<AnyElement> {
        let policy = self.engine.managed_policy()?;
        let support = policy.support_url().map(str::to_owned);
        Some(
            v_flex()
                .px_4()
                .py_3()
                .gap_1()
                .rounded(look.radius)
                .border_1()
                .border_color(look.border)
                .text_xs()
                .child(div().text_sm().font_medium().child(format!(
                    "{} manages some settings on this Mac.",
                    policy.organization()
                )))
                .children(
                    policy
                        .in_words()
                        .into_iter()
                        .map(|line| div().text_color(look.muted).child(line)),
                )
                .when_some(support, |this, url| {
                    this.child(
                        h_flex().child(
                            Button::new("managed-policy-support")
                                .ghost()
                                .small()
                                .label("Get help")
                                .on_click(move |_, _, cx| cx.open_url(&url)),
                        ),
                    )
                })
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    use gpui_kit::component::Root;
    use gpui_kit::test::TestWindowExt as _;

    use super::*;

    #[gpui_kit::test]
    fn a_locked_switch_says_so_and_does_not_move(cx: &mut gpui_kit::TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        let path = data.path().join("policy.json");
        std::fs::write(
            &path,
            r#"{"schemaVersion":1,"organization":"Example Corp","supportUrl":"https://it.example.com",
                "settings":{"desktop_notifications":{"value":false,"locked":true}}}"#,
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        std::fs::set_permissions(data.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        let owner = std::fs::metadata(&path).unwrap().uid();
        engine.load_managed_policy(&path, owner).unwrap();
        cx.update(gpui_kit::init);
        let window = cx.open_window(gpui_kit::size(px(1200.), px(740.)), |window, app| {
            let settings =
                app.new(|cx| SettingsView::new_unprobed(engine.clone(), None, window, cx));
            Root::new(settings, window, app)
        });
        cx.update_window(window.into(), |_, window, app| {
            window.render_frame(app);
            assert!(window.try_find("managed-policy-support").is_some());
            window.click("notify-desktop", app);
        })
        .unwrap();
        cx.run_until_parked();
        assert!(!engine.settings().unwrap().desktop_notifications);
    }
}
