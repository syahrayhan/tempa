//! What Settings says under a managed policy: who manages this Mac and what
//! they fix. A control of a fixed setting is disabled and says who fixed it.

use super::*;

/// The settings each drop-down writes, by its ID, or by the start of it for
/// those numbered. None for one that only changes what a page shows. Every
/// drop-down is here: [`SettingsView::pick`] asks.
const DROP_DOWNS: &[(&str, &[&str])] = &[
    ("branch-naming", &["text_generation.branch_naming"]),
    ("browser-appearance", &["browser_appearance"]),
    ("browser-link-target", &["browser_link_target"]),
    (
        "browser-recording-frame-rate",
        &["browser_recording_frame_rate"],
    ),
    ("browser-search-engine", &["browser_search_engine"]),
    ("browser-viewport", &["browser_viewport"]),
    ("browser-zoom", &["browser_zoom"]),
    ("chat-width", &["message_width"]),
    ("cleanup-artifacts", &["cleanup.artifacts_after_days"]),
    ("cleanup-inactive", &["cleanup.worktree_after_days"]),
    ("cleanup-keep", &["cleanup.keep_when"]),
    ("cleanup-logs", &["cleanup.logs_after_days"]),
    ("cleanup-settled", &["cleanup.worktree_settled_after_days"]),
    ("diff-colors", &["diff_colors"]),
    ("diff-file-state", &["diff_files_collapsed"]),
    ("diff-layout", &["default_diff_layout"]),
    ("effort-display", &["effort_bars"]),
    ("fallback-model", &["fallback_model"]),
    ("fetch", &["auto_fetch_secs"]),
    ("file-links", &["open_file_links_in_panel"]),
    ("follow-up-behavior", &["queue_follow_ups"]),
    ("generator-kind", &[]),
    ("html-preview-width", &["html_preview_width"]),
    ("interaction", &["interaction_mode"]),
    ("isolation", &["new_thread_worktree"]),
    ("mcp-found-agent", &[]),
    ("mcp-only", &[]),
    ("merge-method", &["merge_method"]),
    ("mono-font", &["mono_font_size"]),
    ("motion-mode", &["always_reduce_motion"]),
    (
        "notify-mode",
        &["desktop_notifications", "notification_sound"],
    ),
    ("order", &["project_order"]),
    ("outside-tier", &[]),
    ("power", &["power_profile"]),
    (
        "project-cleanup-mode",
        &[
            "cleanup.worktree_on_delete",
            "cleanup.worktree_on_merge",
            "cleanup.worktree_after_days",
            "cleanup.worktree_settled_after_days",
            "cleanup.worktree_unchanged",
            "cleanup.keep_when",
        ],
    ),
    ("prompt-font-size", &["prompt_font_size"]),
    ("provider-health", &["provider_health_secs"]),
    ("quit", &["quit_shortcut"]),
    ("resource-window", &[]),
    ("review-guide-model", &["review_guide_model"]),
    ("runtime", &["runtime_mode"]),
    (
        "screen-reader-announcements",
        &["screen_reader_announcements"],
    ),
    ("send", &["send_shortcut"]),
    ("side-thread-open-target", &["open_side_threads_in_main"]),
    ("shared-policy", &["power_profile"]),
    (
        "snapshot-sound",
        &["snap_shot.sound", "snap_shot.play_sound"],
    ),
    ("snooze-unit-", &["snooze_presets"]),
    ("snooze-when-", &["snooze_presets"]),
    (
        "source-control-model",
        &["text_generation.source_control_model"],
    ),
    ("stream", &["streaming_mode"]),
    ("submodules", &["worktree_submodules"]),
    ("terminal-font-size", &["terminal_font_size"]),
    ("text-model", &["text_generation.model"]),
    ("theme-editor-mode", &[]),
    ("time-format", &["time_format"]),
    ("tool-calls", &["tool_calls"]),
    ("ui-font", &["font_size"]),
    ("update-track", &["update_track"]),
    ("voice-cleanup-model", &["voice.cleanup_model"]),
    ("voice-destination", &["voice.destination"]),
    ("voice-language", &["voice.language"]),
    (
        "voice-read-aloud",
        &["voice.read_aloud", "voice.read_cloud"],
    ),
    ("voice-read-model", &["voice.read_model"]),
    ("voice-read-speed", &["voice.read_speed"]),
    ("voice-read-voice", &["voice.read_voice"]),
    ("voice-shortcut", &["voice.shortcut"]),
    ("writing-style", &["text_generation.style"]),
];

/// The settings the drop-down `id` writes; `None` for one not listed.
pub(super) fn drop_down_writes(id: &str) -> Option<&'static [&'static str]> {
    DROP_DOWNS
        .iter()
        .find(|(listed, _)| *listed == id || (listed.ends_with('-') && id.starts_with(listed)))
        .map(|(_, settings)| *settings)
}

/// `control`, which the caller disables, with who fixed it beside it.
pub(super) fn managed_note(by: Option<String>, control: impl IntoElement) -> AnyElement {
    let Some(by) = by else {
        return control.into_any_element();
    };
    h_flex()
        .gap_2()
        .items_center()
        .child(div().text_xs().child(format!("Managed by {by}")))
        .child(control)
        .into_any_element()
}

/// [`managed_note`] for a control as wide as its card.
pub(super) fn managed_block(by: Option<String>, control: impl IntoElement) -> AnyElement {
    let Some(by) = by else {
        return control.into_any_element();
    };
    v_flex()
        .w_full()
        .gap_1()
        .child(div().text_xs().child(format!("Managed by {by}")))
        .child(control)
        .into_any_element()
}

impl SettingsView {
    /// Who manages this Mac, when they fix any of `settings`.
    pub(super) fn locked_by(&self, settings: &[&str]) -> Option<String> {
        let policy = self.engine.managed_policy()?;
        settings
            .iter()
            .any(|path| policy.locks(path))
            .then(|| policy.organization().to_owned())
    }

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
                .bg(look.surface)
                .text_xs()
                .text_color(look.muted)
                .child(
                    h_flex()
                        .gap_2()
                        .child(Icon::new(IconName::Building).xsmall().flex_none())
                        .child(div().min_w_0().child(format!(
                            "This computer is managed by {}.",
                            policy.organization()
                        )))
                        .when_some(support, |this, url| {
                            this.child(
                                Button::new("managed-policy-support")
                                    .link()
                                    .xsmall()
                                    .label("Get help")
                                    .on_click(move |_, _, cx| cx.open_url(&url)),
                            )
                        }),
                )
                .children(
                    (policy.in_words().into_iter())
                        // Under the words above, beside the icon.
                        .map(|line| div().pl(px(20.)).child(line)),
                )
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
    fn a_locked_control_says_so_and_does_not_move(cx: &mut gpui_kit::TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        let path = data.path().join("policy.json");
        std::fs::write(
            &path,
            r#"{"schemaVersion":1,"organization":"Example Corp","supportUrl":"https://it.example.com",
                "settings":{"in_app_notifications":{"value":false,"locked":true},
                    "desktop_notifications":{"value":false,"locked":true}}}"#,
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
            window.click("notify-in-app", app);
            window.render_frame(app);
            window.click("notify-mode", app);
            window.render_frame(app);
            assert!(
                window.try_find("popup-menu").is_none(),
                "no menu to pick from"
            );
        })
        .unwrap();
        cx.run_until_parked();
        assert!(!engine.settings().unwrap().in_app_notifications);
    }

    #[test]
    fn every_drop_down_names_settings_there_are() {
        let defaults = serde_json::to_value(AppSettings::default()).unwrap();
        for (id, settings) in DROP_DOWNS {
            for path in *settings {
                let found = path
                    .split('.')
                    .try_fold(&defaults, |value, key| value.get(key));
                assert!(found.is_some(), "{id} names {path}, which is no setting");
            }
        }
    }
}
