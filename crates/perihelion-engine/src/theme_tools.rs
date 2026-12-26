//! What the theme tools keep on this side: the themes an agent published and
//! the words that tell it how. The app applies them, as it holds the built-in
//! themes.

use serde_json::Value;

use crate::engine::Engine;
use crate::row_layout::{RowForm, RowItem, RowLine};
use crate::theme_file::{CustomTheme, parse_theme_import};
use crate::theme_palettes::THEME_COLOR_ROLES;

/// The ids of the themes agents published; only those are written over.
const AGENT_THEMES_KEY: &str = "agent_themes";

/// How to write a theme file and a sidebar row layout.
pub fn theme_guide() -> String {
    let lines: Vec<&str> = RowLine::ALL.iter().map(|line| line.id()).collect();
    let items: Vec<String> = RowItem::ALL
        .iter()
        .map(|item| {
            let forms: Vec<&str> = item.forms().iter().copied().map(RowForm::id).collect();
            match forms.is_empty() {
                true => item.id().to_owned(),
                false => format!("{} ({})", item.id(), forms.join("/")),
            }
        })
        .collect();
    format!(
        "A theme file is {{\"version\":1,\"name\":…,\"appearance\":\"light\"|\"dark\",\
         \"colors\":{{role:css color}},\"variants\":{{the other appearance:{{…}}}}}}. Roles not \
         given take the defaults; there is no custom CSS. Color roles: {}.\n\
         A sidebar row layout is {{line:[item or item:form]}}. Lines: {}. Items: {}. The title \
         can't be hidden, and only the spacer may repeat.",
        THEME_COLOR_ROLES.join(", "),
        lines.join(", "),
        items.join(", "),
    )
}

impl Engine {
    fn agent_theme_ids(&self) -> Result<Vec<String>, String> {
        let kept = self.store().get_setting(AGENT_THEMES_KEY);
        let kept = kept.map_err(|e| e.to_string())?;
        Ok(kept
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default())
    }

    /// Before `themes` replace the saved ones: a theme that goes or changes is
    /// no longer an agent's, so none is written over under a name used again.
    pub(crate) fn keep_agent_themes(&self, themes: &[CustomTheme]) -> crate::Result<()> {
        let mut mine = self.agent_theme_ids().unwrap_or_default();
        let count = mine.len();
        let saved = self.custom_themes().unwrap_or_default();
        let find = |list: &[CustomTheme], id: &str| list.iter().find(|t| t.id == id).cloned();
        mine.retain(|id| {
            let theme = find(themes, id);
            theme.is_some() && theme == find(&saved, id)
        });
        if mine.len() == count {
            return Ok(());
        }
        self.save_agent_theme_ids(&mine)
    }

    fn save_agent_theme_ids(&self, ids: &[String]) -> crate::Result<()> {
        let ids = serde_json::to_string(ids).unwrap_or_else(|_| "[]".into());
        Ok(self.store().set_setting(AGENT_THEMES_KEY, &ids)?)
    }

    /// Saves `file` as the theme `id`, writing over only a theme an agent
    /// published: the user's own stay.
    pub fn publish_agent_theme(&self, id: &str, file: &Value) -> Result<CustomTheme, String> {
        let mut theme = parse_theme_import(&file.to_string())?.theme;
        theme.id = id.to_owned();
        let failed = |e: crate::Error| e.to_string();
        let _write = self.settings_write();
        let mut themes = self.custom_themes().map_err(failed)?;
        let mine = self.agent_theme_ids()?;
        match themes.iter().position(|other| other.id == id) {
            Some(at) if mine.iter().any(|own| own == id) => themes[at] = theme.clone(),
            Some(_) => {
                return Err(format!(
                    "{id} is a theme the user made or installed; publish under another themeId."
                ));
            }
            None => themes.push(theme.clone()),
        }
        self.write_custom_themes(&themes).map_err(failed)?;
        let mut mine = self.agent_theme_ids()?;
        if !mine.iter().any(|own| own == id) {
            mine.push(id.to_owned());
        }
        self.save_agent_theme_ids(&mine).map_err(failed)?;
        Ok(theme)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::Engine;
    use crate::row_layout::row_layout_problem;

    #[test]
    fn an_agent_writes_over_its_own_theme_until_the_user_touches_it() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        let file = |color: &str| {
            json!({"version": 1, "name": "Dusk", "appearance": "dark",
                "colors": {"canvas": color}})
        };
        let publish = |color: &str| engine.publish_agent_theme("dusk", &file(color));
        publish("#101010").unwrap();
        publish("#202020").unwrap();
        // The user changes it: theirs now.
        let mut themes = engine.custom_themes().unwrap();
        themes[0].name = "My dusk".into();
        engine.save_custom_themes(&themes).unwrap();
        assert!(publish("#303030").is_err());
        // The user removes an agent's theme and makes one of that name.
        engine.save_custom_themes(&[]).unwrap();
        let theirs = publish("#404040").unwrap();
        engine.save_custom_themes(&[]).unwrap();
        let theirs = engine.add_custom_theme(theirs).unwrap();
        assert_eq!(theirs.id, "dusk");
        assert!(publish("#505050").is_err());
        assert_eq!(engine.custom_themes().unwrap(), [theirs]);
    }

    #[test]
    fn a_layout_asked_for_is_read_strictly() {
        let problem = |line: &str, items: &[&str]| {
            let items = items.iter().map(|item| (*item).to_owned()).collect();
            row_layout_problem(&[(line.to_owned(), items)].into())
        };
        assert_eq!(problem("top", &["spacer", "time", "spacer"]), None);
        assert_eq!(problem("middle", &["title:wrap"]), None);
        for (line, items) in [
            ("side", &["time"][..]),
            ("top", &["clock"]),
            ("top", &["time:big"]),
            ("top", &["time", "time"]),
            ("hidden", &["title"]),
        ] {
            assert!(problem(line, items).is_some(), "{line} {items:?}");
        }
    }
}
