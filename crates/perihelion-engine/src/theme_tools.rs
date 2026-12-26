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

    /// Saves `file` as the theme `id`, writing over only a theme an agent
    /// published: the user's own stay.
    pub fn publish_agent_theme(&self, id: &str, file: &Value) -> Result<CustomTheme, String> {
        let mut theme = parse_theme_import(&file.to_string())?.theme;
        theme.id = id.to_owned();
        let failed = |e: crate::Error| e.to_string();
        let mut themes = self.custom_themes().map_err(failed)?;
        let mut mine = self.agent_theme_ids()?;
        match themes.iter().position(|other| other.id == id) {
            Some(at) if mine.iter().any(|own| own == id) => themes[at] = theme.clone(),
            Some(_) => {
                return Err(format!(
                    "{id} is a theme the user made or installed; publish under another themeId."
                ));
            }
            None => themes.push(theme.clone()),
        }
        if !mine.iter().any(|own| own == id) {
            mine.push(id.to_owned());
        }
        let mine = serde_json::to_string(&mine).map_err(|e| e.to_string())?;
        self.store()
            .set_setting(AGENT_THEMES_KEY, &mine)
            .map_err(|e| e.to_string())?;
        self.save_custom_themes(&themes).map_err(failed)?;
        Ok(theme)
    }
}

#[cfg(test)]
mod tests {
    use crate::row_layout::row_layout_problem;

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
