//! Settings, Labs: features still being tried out, each off until switched on.
//! Order and wording follow T3 Code's page.

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Sizable as _, StyledExt as _, button::ButtonVariants as _, h_flex, v_flex,
};
use gpui_kit::{
    AnyElement, Context, InteractiveElement as _, IntoElement as _, ParentElement as _,
    Styled as _, div,
};

use super::{Group, Sections, SettingsView};
use crate::motion::Button;
use crate::theme;

impl SettingsView {
    pub(super) fn labs_page(&self, cx: &mut Context<Self>) -> Sections {
        let look = self.look(cx);
        let s = &self.settings;
        let mut rows = vec![self.switch_row(
            &look,
            "project-folders",
            "Group threads by project",
            "Folders in place of one list with the newest thread first.",
            s.project_folders,
            |s, v| s.project_folders = v,
            cx,
        )];
        if s.project_folders {
            let row = self.switch_row(
                &look,
                "two-line-folder-rows",
                "Two-line folder rows",
                "Show folder threads on two lines: the title, then the items you place on the sidebar thread card in Appearance.",
                s.two_line_folder_rows,
                |s, v| s.two_line_folder_rows = v,
                cx,
            );
            // Indented under the switch it belongs to.
            rows.push(
                div()
                    .ml_4()
                    .border_l_2()
                    .border_color(look.border)
                    .child(row)
                    .into_any_element(),
            );
        }
        if cfg!(target_os = "macos") {
            rows.push(self.switch_row(
                &look,
                "broadcast-mode",
                "Broadcast mode",
                "Hide detected emails, IP addresses and API keys on screen. Some details may still be visible. Sent and copied text stays unchanged.",
                s.broadcast_mode,
                |s, v| s.broadcast_mode = v,
                cx,
            ));
        }
        rows.push(self.switch_row(
            &look,
            "thread-popout-windows",
            "Thread pop-out windows",
            "Follow a chat in a window of its own. You keep typing in the main window.",
            s.thread_popout_windows,
            |s, v| s.thread_popout_windows = v,
            cx,
        ));
        if cfg!(target_os = "macos") {
            rows.push(self.switch_row(
                &look,
                "fast-worktree-checkout",
                "Fast worktree checkout",
                "Clone unchanged files from the project's checkout copy-on-write (APFS). Sparse checkouts and repositories with filters check out as usual.",
                s.fast_worktree_checkout,
                |s, v| s.fast_worktree_checkout = v,
                cx,
            ));
        }
        let (group, section) = self.section(&look, Group::Labs, rows);
        let body = v_flex()
            .gap_6()
            .children((!s.labs_warning_accepted).then(|| self.labs_warning(cx)))
            .child(section);
        vec![(group, body.into_any_element())]
    }

    /// T3 Code's warning, shown until it is dismissed once.
    fn labs_warning(&self, cx: &mut Context<Self>) -> AnyElement {
        let look = self.look(cx);
        let warning = theme::palette(cx).warning;
        h_flex()
            .id("labs-warning")
            .px_4()
            .py_3()
            .gap_3()
            .items_start()
            .rounded(look.radius)
            .border_1()
            .border_color(warning.opacity(0.4))
            .bg(warning.opacity(0.08))
            .child(
                Icon::new(IconName::TriangleAlert)
                    .small()
                    .text_color(warning),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(
                        div()
                            .text_sm()
                            .font_medium()
                            .child("These are EXPERIMENTAL features."),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(look.muted)
                            .child("Things here can break, change and disappear at any point"),
                    ),
            )
            .child(
                Button::new("labs-warning-dismiss")
                    .ghost()
                    .xsmall()
                    .icon(IconName::X)
                    .accessibility_label("Dismiss")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.set(cx, |s| s.labs_warning_accepted = true);
                    })),
            )
            .into_any_element()
    }
}
