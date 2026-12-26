//! `theme_read` and `theme_set`: Perihelion's own themes and sidebar rows. A
//! change only picks: the themes the user had stay, to go back to.

use super::*;
use crate::theme::{CUSTOM_PREFIX, ThemePreset};
use perihelion_engine::{
    AppSettings, RowLayout, StoredRowLayout, row_layout_problem, theme_guide, theme_id_from_name,
};
use serde_json::{Value, json};

/// The mode the settings ask for, as the tools name it.
fn appearance_of(settings: &AppSettings) -> &'static str {
    match (settings.follow_system_appearance, settings.dark_mode) {
        (true, _) => "system",
        (false, true) => "dark",
        (false, false) => "light",
    }
}

fn current(settings: &AppSettings) -> Value {
    let id = |id: &str| id.strip_prefix(CUSTOM_PREFIX).unwrap_or(id).to_owned();
    let mut current = json!({
        "themeId": id(&settings.theme_preset),
        "appearance": appearance_of(settings),
    });
    if let Some(light) = &settings.theme_light {
        current["lightThemeId"] = json!(id(light));
    }
    if let Some(dark) = &settings.theme_dark {
        current["darkThemeId"] = json!(id(dark));
    }
    current
}

impl Workspace {
    pub(super) fn agent_theme(
        &mut self,
        tool: &str,
        args: &Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Value, String> {
        let failed = |e: perihelion_engine::Error| e.to_string();
        let settings = self.engine.settings().map_err(failed)?;
        let themes = self.engine.custom_themes().map_err(failed)?;
        if tool == "theme_read" {
            let built_in: Vec<&str> = ThemePreset::all().iter().map(|p| p.id()).collect();
            let published: Vec<Value> = themes
                .iter()
                .map(|theme| json!({"id": theme.id, "name": theme.name}))
                .collect();
            let layout = RowLayout::resolve(&settings.sidebar_row_layout);
            // Written out, so an agent moving one item knows where the others are.
            let layout: StoredRowLayout = perihelion_engine::RowLine::ALL
                .into_iter()
                .map(|line| {
                    let items = layout.line(line).iter().map(|token| token.stored());
                    (line.id().into(), items.collect())
                })
                .collect();
            let mut said = json!({
                "current": current(&settings),
                "sidebarRowLayout": layout,
                "builtIn": built_in,
                "published": published,
                "guide": theme_guide(),
            });
            if let Some(id) = args["themeId"].as_str() {
                let theme = themes.iter().find(|theme| theme.id == id);
                let theme = theme.ok_or_else(|| format!("No published theme {id}."))?;
                said["theme"] = serde_json::from_str(&theme.export()).map_err(|e| e.to_string())?;
            }
            return Ok(said);
        }

        let theme_id = args["themeId"].as_str().filter(|id| !id.is_empty());
        let file = args.get("theme").filter(|file| !file.is_null());
        let appearance = args["appearance"].as_str();
        let layout = args.get("sidebarRowLayout").filter(|l| !l.is_null());
        let nothing = theme_id.is_none() && appearance.is_none() && layout.is_none();
        if nothing || (theme_id.is_none() && file.is_some()) {
            return Err(
                "Give `themeId`, `appearance`, `sidebarRowLayout`, or several. `theme` \
                        needs a `themeId`."
                    .into(),
            );
        }
        // All read before anything is written.
        if appearance.is_some_and(|mode| !["light", "dark", "system"].contains(&mode)) {
            return Err("appearance is light, dark or system.".into());
        }
        let layout = match layout {
            Some(layout) => {
                let unset = |why: String| format!("`sidebarRowLayout` was not set: {why}");
                let stored: StoredRowLayout = serde_json::from_value(layout.clone())
                    .map_err(|_| unset("it is lines of item names.".into()))?;
                if let Some(why) = row_layout_problem(&stored) {
                    return Err(unset(why));
                }
                Some(RowLayout::resolve(&stored).stored())
            }
            None => None,
        };
        let built_in = |id: &str| ThemePreset::all().iter().any(|p| p.id() == id);
        let chosen = match theme_id {
            Some(id) if file.is_some() => {
                if built_in(id) || theme_id_from_name(id) != id {
                    return Err(
                        "themeId of a theme to publish is lowercase words joined by \
                                dashes, and not a built-in theme's."
                            .into(),
                    );
                }
                let file = file.unwrap_or(&Value::Null);
                self.engine.publish_agent_theme(id, file)?;
                Some(format!("{CUSTOM_PREFIX}{id}"))
            }
            Some(id) if built_in(id) => Some(id.to_owned()),
            Some(id) if themes.iter().any(|theme| theme.id == id) => {
                Some(format!("{CUSTOM_PREFIX}{id}"))
            }
            Some(id) => return Err(format!("No theme {id}. theme_read lists them.")),
            None => None,
        };
        let previous = current(&settings);
        let themes = self.engine.custom_themes().map_err(failed)?;
        let mut next = settings.clone();
        if let Some(id) = &chosen {
            crate::theme::pick_theme(&mut next, &themes, id, None);
        }
        if let Some(mode) = appearance {
            next.follow_system_appearance = mode == "system";
            next.dark_mode = match mode {
                "system" => crate::theme::system_is_dark(window),
                mode => mode == "dark",
            };
        }
        if let Some(layout) = layout {
            next.sidebar_row_layout = layout;
        }
        self.engine.save_settings(&next).map_err(failed)?;
        // A managed policy keeps what it locks.
        let saved = self.engine.settings().map_err(failed)?;
        if saved != next {
            // All of it or nothing.
            self.engine.save_settings(&settings).map_err(failed)?;
            return Err("A policy of this machine locks a setting this would change.".into());
        }
        let mode = if saved.dark_mode {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        };
        self.apply_settings(saved, cx);
        crate::theme::apply_settings(&self.settings, &themes, mode, Some(window), cx);
        self.save_appearance(cx);
        self.keep_line(
            super::toasts::Kind::Info,
            "An agent changed how Perihelion looks. Settings, Appearance changes it back.",
        );
        cx.notify();
        let mut said = json!({"published": file.is_some(), "previous": previous});
        if let Some(id) = theme_id {
            said["themeId"] = json!(id);
        }
        if let Some(mode) = appearance {
            said["appearance"] = json!(mode);
        }
        Ok(said)
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::memory_window;
    use gpui_kit::{AppContext as _, TestAppContext};
    use serde_json::json;

    #[gpui_kit::test]
    fn an_agent_theme_is_published_without_touching_the_users_own(cx: &mut TestAppContext) {
        let (owner, window, _, _dirs) = memory_window(cx, &["One"]);
        cx.update_window(window, |_, window, app| {
            owner.update(app, |owner, cx| {
                let file = json!({"version": 1, "name": "Mine", "appearance": "dark",
                    "colors": {"canvas": "#101010"}});
                let theirs = perihelion_engine::parse_theme_import(&file.to_string()).unwrap();
                let theirs = owner.engine.add_custom_theme(theirs.theme).unwrap();
                let mut set = |args| owner.agent_theme("theme_set", &args, window, cx);
                let over = set(json!({"themeId": theirs.id, "theme": file}));
                assert!(over.unwrap_err().contains("the user made"));
                let done =
                    set(json!({"themeId": "dusk", "theme": file, "appearance": "dark"})).unwrap();
                assert_eq!(done["previous"]["themeId"], "perihelion");
                let layout = json!({"sidebarRowLayout": {"hidden": ["title"]}});
                assert!(set(layout).unwrap_err().contains("can't be hidden"));
                let read = owner
                    .agent_theme("theme_read", &json!({}), window, cx)
                    .unwrap();
                // A dark-only theme is picked for dark mode.
                assert_eq!(read["current"]["darkThemeId"], "dusk");
                assert_eq!(read["published"].as_array().unwrap().len(), 2);
                assert_eq!(owner.engine.custom_themes().unwrap()[0], theirs);
            });
        })
        .unwrap();
    }
}
