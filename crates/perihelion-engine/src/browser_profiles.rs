//! Browser profiles: separate cookie and storage sets for the browser pane, as T3 Code has them.

use serde::{Deserialize, Serialize};

use crate::settings::AppSettings;

/// The profile every install has; it keeps the data the pane had before profiles.
pub const DEFAULT_PROFILE: &str = "default";
/// Keeps nothing once its page is gone.
pub const INCOGNITO_PROFILE: &str = "incognito";
/// Profiles the user can add.
pub const MAX_BROWSER_PROFILES: usize = 24;
pub const BROWSER_PROFILE_NAME_MAX: usize = 48;

/// A profile the user added.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserProfile {
    pub id: String,
    pub name: String,
}

impl BrowserProfile {
    fn built_in(id: &str, name: &str) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
        }
    }
}

/// Where WebKit keeps a profile's data; the built-in ones have no store of their own.
pub fn profile_store_id(id: &str) -> Option<[u8; 16]> {
    if id == DEFAULT_PROFILE || id == INCOGNITO_PROFILE {
        return None;
    }
    let mut store = [0; 16];
    store.copy_from_slice(&crate::sha256::digest(id.as_bytes())[..16]);
    Some(store)
}

impl AppSettings {
    /// Default, Incognito, then the user's own.
    pub fn browser_profile_list(&self) -> Vec<BrowserProfile> {
        let mut list = vec![
            BrowserProfile::built_in(DEFAULT_PROFILE, "Default"),
            BrowserProfile::built_in(INCOGNITO_PROFILE, "Incognito"),
        ];
        for profile in &self.browser_profiles {
            // A repeated id would share one store under two names.
            if !list.iter().any(|known| known.id == profile.id) {
                list.push(profile.clone());
            }
        }
        list
    }

    /// The profile new pages open in. Never Incognito, and never a removed one.
    pub fn browser_default_profile_id(&self) -> &str {
        let chosen = self.browser_default_profile.as_str();
        let known = self.browser_profiles.iter().any(|p| p.id == chosen);
        if known && chosen != INCOGNITO_PROFILE {
            chosen
        } else {
            DEFAULT_PROFILE
        }
    }

    /// The new profile's id, unless there are [`MAX_BROWSER_PROFILES`] already. A taken name
    /// gets a number.
    pub fn add_browser_profile(&mut self, base: &str) -> Option<String> {
        if self.browser_profiles.len() >= MAX_BROWSER_PROFILES {
            return None;
        }
        let base = clean_name(base).unwrap_or_else(|| "New profile".into());
        let taken = self.browser_profile_list();
        let mut name = base.clone();
        let mut number = 2;
        while taken.iter().any(|profile| profile.name == name) {
            name = format!("{base} {number}");
            number += 1;
        }
        let id = format!("profile-{}", uuid::Uuid::new_v4());
        self.browser_profiles.push(BrowserProfile {
            id: id.clone(),
            name,
        });
        Some(id)
    }

    pub fn rename_browser_profile(&mut self, id: &str, name: &str) {
        let Some(name) = clean_name(name) else { return };
        if let Some(profile) = self.browser_profiles.iter_mut().find(|p| p.id == id) {
            profile.name = name;
        }
    }

    pub fn remove_browser_profile(&mut self, id: &str) {
        self.browser_profiles.retain(|profile| profile.id != id);
        if self.browser_default_profile == id {
            self.browser_default_profile = DEFAULT_PROFILE.into();
        }
    }
}

fn clean_name(name: &str) -> Option<String> {
    let name: String = name
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(BROWSER_PROFILE_NAME_MAX)
        .collect();
    (!name.is_empty()).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles_are_added_renamed_removed_and_keep_their_own_store() {
        let mut settings = AppSettings::default();
        assert_eq!(settings.browser_default_profile_id(), DEFAULT_PROFILE);
        assert_eq!(settings.browser_profile_list().len(), 2);

        let first = settings.add_browser_profile("Work").unwrap();
        let second = settings.add_browser_profile("Work").unwrap();
        let names: Vec<_> = settings
            .browser_profile_list()
            .into_iter()
            .map(|p| p.name)
            .collect();
        assert_eq!(names, ["Default", "Incognito", "Work", "Work 2"]);
        assert!(profile_store_id(&first).is_some());
        assert_ne!(profile_store_id(&first), profile_store_id(&second));
        assert_eq!(profile_store_id(DEFAULT_PROFILE), None);
        assert_eq!(profile_store_id(INCOGNITO_PROFILE), None);

        settings.rename_browser_profile(&first, "  Home\u{7} ");
        settings.rename_browser_profile(&second, "   ");
        assert_eq!(settings.browser_profiles[0].name, "Home");
        assert_eq!(settings.browser_profiles[1].name, "Work 2");

        settings.browser_default_profile = first.clone();
        assert_eq!(settings.browser_default_profile_id(), first);
        settings.browser_default_profile = INCOGNITO_PROFILE.into();
        assert_eq!(settings.browser_default_profile_id(), DEFAULT_PROFILE);
        settings.browser_default_profile = first.clone();
        settings.remove_browser_profile(&first);
        assert_eq!(settings.browser_default_profile, DEFAULT_PROFILE);

        while settings.add_browser_profile("x").is_some() {}
        assert_eq!(settings.browser_profiles.len(), MAX_BROWSER_PROFILES);
    }
}
