//! The `gh` login of one project's repository, in the project's settings. A choice is saved
//! at once: it is a setting of the repository, not of the project.

use gpui_kit::component::{
    Disableable as _, IconName, StyledExt as _,
    menu::{DropdownMenu as _, PopupMenuItem},
    v_flex,
};
use gpui_kit::{
    AnyElement, Context, Hsla, IntoElement, ParentElement as _, SharedString, Styled as _,
    WeakEntity, div,
};
use perihelion_engine::{GithubProjectAccount, LoginScope};

use super::project_defaults::Editor;
use crate::motion::Button;

/// Why the login is what it is, or what the choice is for.
fn note(account: &GithubProjectAccount) -> String {
    let GithubProjectAccount {
        host,
        repository,
        logins,
        choice,
        variable,
        saved,
        ..
    } = account;
    let owner = repository.split('/').next().unwrap_or_default();
    if *saved {
        format!("The token saved in Settings for {host} is used before this choice.")
    } else if let Some(variable) = variable {
        format!("{variable} is set for Perihelion, so it is used before this choice.")
    } else if choice.as_ref().is_some_and(|c| !logins.contains(c)) {
        "The chosen login is no longer signed in, so the default account is used.".to_owned()
    } else {
        format!(
            "The login pull requests in {repository} are read and written as. Default follows \
             the {owner} owner in Source control settings."
        )
    }
}

pub(super) fn row(
    account: &GithubProjectAccount,
    editor: WeakEntity<Editor>,
    muted: Hsla,
) -> AnyElement {
    let follow = account.default.as_ref().map_or_else(
        || "Default".to_owned(),
        |login| format!("Default ({login})"),
    );
    let shown = account.choice.clone().unwrap_or_else(|| follow.clone());
    let (logins, current) = (account.logins.clone(), account.choice.clone());
    let pick = Button::new("project-github-account")
        .outline()
        .label(SharedString::from(shown))
        .accessibility_label(format!("GitHub account for {}", account.repository))
        .icon(IconName::ChevronDown)
        .disabled(logins.is_empty())
        .dropdown_menu(move |menu, _, _| {
            std::iter::once((None, follow.clone()))
                .chain(logins.iter().map(|l| (Some(l.clone()), l.clone())))
                .fold(menu, |menu, (login, text)| {
                    let (editor, checked) = (editor.clone(), login == current);
                    menu.item(PopupMenuItem::new(text).checked(checked).on_click(
                        move |_, _, cx| {
                            let _ = editor.update(cx, |editor, cx| {
                                editor.choose_github_login(login.clone(), cx)
                            });
                        },
                    ))
                })
        });
    v_flex()
        .gap_1()
        .child(div().text_sm().font_medium().child("GitHub account"))
        .child(div().text_xs().text_color(muted).child(note(account)))
        .child(pick)
        .into_any_element()
}

impl Editor {
    pub(super) fn choose_github_login(&mut self, login: Option<String>, cx: &mut Context<Self>) {
        let Some(account) = &mut self.github else {
            return;
        };
        let Some(owner) = self.owner.upgrade() else {
            return;
        };
        let scope = LoginScope::Repository(account.repository.clone());
        match owner
            .read(cx)
            .engine
            .set_github_login(&account.host, scope, login.as_deref())
        {
            Ok(()) => account.choice = login,
            Err(error) => self.error = Some(error.to_string()),
        }
        cx.notify();
    }
}
