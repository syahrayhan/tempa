//! What the user keeps about a project besides its folder: whether it is
//! pinned or archived, and its icon. Stored as one setting per project, with a
//! picture's file in the data folder.

use std::io::{Cursor, Read as _};
use std::path::{Path, PathBuf};

use perihelion_core::{ProjectId, now_ms};
use serde::{Deserialize, Serialize};

use crate::engine::Engine;
use crate::error::{Error, Result};
use crate::worktree_setup::ProjectConfig;

/// The user's choices about one project.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectMeta {
    /// Listed before the other projects.
    pub pinned: bool,
    /// Out of the project pickers. Its chats and files stay.
    pub archived: bool,
    /// `None` shows the monogram made from the name.
    pub icon: Option<ProjectIcon>,
}

/// The icon the user chose for a project.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectIcon {
    Emoji(String),
    /// One or two letters or numbers; `color` indexes the tile colours.
    Monogram {
        letters: String,
        color: Option<u8>,
    },
    /// A PNG in the data folder. Stored by file name, read back as a path.
    Image(PathBuf),
}

/// The most a stored project picture may weigh.
const MAX_ICON_BYTES: usize = 1024 * 1024;

/// The widest and tallest a picture of the repository may be.
const MAX_ICON_SIDE: u32 = 4096;

fn settings_key(project_id: &ProjectId) -> String {
    format!("project_meta.{}", project_id.as_str())
}

impl Engine {
    /// The project's choices; the defaults when none were made. Without a
    /// chosen icon it is the one `iconPath` of the repository's file names.
    pub fn project_meta(&self, project_id: &ProjectId) -> Result<ProjectMeta> {
        let mut meta = self.stored_project_meta(project_id)?;
        match &mut meta.icon {
            Some(ProjectIcon::Image(file)) => *file = self.icons_dir().join(&*file),
            Some(_) => {}
            None => meta.icon = self.file_icon(project_id).map(ProjectIcon::Image),
        }
        Ok(meta)
    }

    /// A checked copy of the picture `iconPath` names, in the data folder. The
    /// repository wrote the path: the picture must be a file inside the
    /// project, small, and point nowhere else.
    fn file_icon(&self, project_id: &ProjectId) -> Option<PathBuf> {
        let project = self.project_of(project_id).ok()?;
        let root = Path::new(&project.root_path);
        let named = ProjectConfig::load(root).ok()?.icon_path?;
        let root = root.canonicalize().ok()?;
        // Where it really is: a link can lead anywhere.
        let path = root.join(named.trim()).canonicalize().ok()?;
        let meta = std::fs::symlink_metadata(&path).ok()?;
        if !path.starts_with(&root) || !meta.is_file() || meta.len() > MAX_ICON_BYTES as u64 {
            return None;
        }
        let changed = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH);
        let prefix = format!("{}.file-", project_id.as_str());
        let stem = format!("{prefix}{}-{}", meta.len(), changed.ok()?.as_nanos());
        let dir = self.icons_dir();
        for extension in ["png", "jpg", "webp", "gif", "svg"] {
            let copy = dir.join(format!("{stem}.{extension}"));
            if copy.is_file() {
                return Some(copy);
            }
        }
        let bytes = read_picture(&path)?;
        let extension = picture_kind(&bytes)?;
        std::fs::create_dir_all(&dir).ok()?;
        self.remove_file_icons(project_id);
        let copy = dir.join(format!("{stem}.{extension}"));
        std::fs::write(&copy, bytes).ok()?;
        Some(copy)
    }

    fn remove_file_icons(&self, project_id: &ProjectId) {
        let prefix = format!("{}.file-", project_id.as_str());
        let Ok(entries) = std::fs::read_dir(self.icons_dir()) else {
            return;
        };
        for entry in entries.flatten() {
            if entry.file_name().to_string_lossy().starts_with(&prefix) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }

    fn icons_dir(&self) -> PathBuf {
        self.data_dir().join("project-icons")
    }

    fn stored_project_meta(&self, project_id: &ProjectId) -> Result<ProjectMeta> {
        let Some(json) = self.inner.store.get_setting(&settings_key(project_id))? else {
            return Ok(ProjectMeta::default());
        };
        serde_json::from_str(&json)
            .map_err(|e| Error::Invalid(format!("settings of project {project_id}: {e}")))
    }

    fn update_project_meta(
        &self,
        project_id: &ProjectId,
        change: impl FnOnce(&mut ProjectMeta),
    ) -> Result<()> {
        self.project_of(project_id)?;
        let before = self.stored_project_meta(project_id)?;
        let mut meta = before.clone();
        change(&mut meta);
        if meta == before {
            return Ok(());
        }
        let json = serde_json::to_string(&meta)
            .map_err(|e| Error::Invalid(format!("project settings: {e}")))?;
        Ok(self
            .inner
            .store
            .set_setting(&settings_key(project_id), &json)?)
    }

    /// Gives the project another name. Its folder is not touched.
    pub fn rename_project(&self, project_id: &ProjectId, name: &str) -> Result<()> {
        let name = name.trim();
        if name.is_empty() {
            return Err(Error::Invalid("Project title cannot be empty".into()));
        }
        if name.chars().count() > 120 || name.chars().any(char::is_control) {
            return Err(Error::Invalid(
                "A project name is one line of at most 120 characters.".into(),
            ));
        }
        let mut project = self.project_of(project_id)?;
        project.name = name.into();
        Ok(self.inner.store.upsert_project(&project)?)
    }

    pub fn set_project_pinned(&self, project_id: &ProjectId, pinned: bool) -> Result<()> {
        self.update_project_meta(project_id, |meta| meta.pinned = pinned)
    }

    pub fn set_project_archived(&self, project_id: &ProjectId, archived: bool) -> Result<()> {
        self.update_project_meta(project_id, |meta| meta.archived = archived)
    }

    /// Sets an emoji or monogram icon; `None` goes back to the automatic one.
    /// Pictures go through [`Self::set_project_image`].
    pub fn set_project_icon(
        &self,
        project_id: &ProjectId,
        icon: Option<ProjectIcon>,
    ) -> Result<()> {
        let icon = match icon {
            Some(ProjectIcon::Emoji(emoji)) => {
                let emoji = emoji.trim().to_string();
                // Plain ASCII is never an emoji, and a long string isn't one.
                if emoji.is_empty() || emoji.is_ascii() || emoji.chars().count() > 16 {
                    return Err(Error::Invalid("Enter one emoji.".into()));
                }
                Some(ProjectIcon::Emoji(emoji))
            }
            Some(ProjectIcon::Monogram { letters, color }) => {
                let letters = letters.trim().to_string();
                if !(1..=2).contains(&letters.chars().count())
                    || !letters.chars().all(char::is_alphanumeric)
                {
                    return Err(Error::Invalid(
                        "Enter one or two letters or numbers.".into(),
                    ));
                }
                Some(ProjectIcon::Monogram { letters, color })
            }
            Some(ProjectIcon::Image(_)) => {
                return Err(Error::Invalid("Choose an image file.".into()));
            }
            None => None,
        };
        self.replace_project_icon(project_id, icon)
    }

    /// Copies a picture, already scaled and encoded as PNG, into the data
    /// folder and makes it the project's icon.
    pub fn set_project_image(&self, project_id: &ProjectId, png: &[u8]) -> Result<()> {
        if !png.starts_with(b"\x89PNG\r\n\x1a\n") || png.len() > MAX_ICON_BYTES {
            return Err(Error::Invalid(
                "The project icon must be a small PNG.".into(),
            ));
        }
        self.project_of(project_id)?;
        let dir = self.icons_dir();
        std::fs::create_dir_all(&dir).map_err(|e| Error::io("creating the icons folder", e))?;
        // A new name each time, so no picture cache shows the old one.
        let file = format!("{}-{}.png", project_id.as_str(), now_ms());
        std::fs::write(dir.join(&file), png)
            .map_err(|e| Error::io("saving the project icon", e))?;
        self.replace_project_icon(project_id, Some(ProjectIcon::Image(file.into())))
    }

    /// Saves `icon` and removes the picture it replaces.
    fn replace_project_icon(
        &self,
        project_id: &ProjectId,
        icon: Option<ProjectIcon>,
    ) -> Result<()> {
        let old = self.stored_project_meta(project_id)?.icon;
        let kept = icon.clone();
        self.update_project_meta(project_id, |meta| meta.icon = icon)?;
        if old != kept {
            self.remove_icon_file(old);
        }
        Ok(())
    }

    fn remove_icon_file(&self, icon: Option<ProjectIcon>) {
        if let Some(ProjectIcon::Image(file)) = icon
            // Only a bare name of ours, never a path from the database.
            && file.file_name() == Some(file.as_os_str())
        {
            let _ = std::fs::remove_file(self.icons_dir().join(file));
        }
    }

    /// Drops what is kept about a project that left Perihelion.
    pub(crate) fn forget_project_meta(&self, project_id: &ProjectId) -> Result<()> {
        self.remove_icon_file(self.stored_project_meta(project_id)?.icon);
        self.remove_file_icons(project_id);
        self.inner.store.delete_setting(&settings_key(project_id))?;
        Ok(())
    }
}

/// The bytes of the file at `path`, which must still not be a link or a pipe.
fn read_picture(path: &Path) -> Option<Vec<u8>> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use rustix::fs::OFlags;
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32);
    }
    let mut bytes = Vec::new();
    options
        .open(path)
        .and_then(|file| file.take(MAX_ICON_BYTES as u64 + 1).read_to_end(&mut bytes))
        .ok()?;
    (bytes.len() <= MAX_ICON_BYTES).then_some(bytes)
}

/// The file extension of `bytes` when they are a picture of a sane size.
fn picture_kind(bytes: &[u8]) -> Option<&'static str> {
    use image::ImageFormat;
    let reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let Some(format) = reader.format() else {
        return svg_is_sane(bytes).then_some("svg");
    };
    let extension = match format {
        ImageFormat::Png => "png",
        ImageFormat::Jpeg => "jpg",
        ImageFormat::WebP => "webp",
        ImageFormat::Gif => "gif",
        _ => return None,
    };
    let (width, height) = reader.into_dimensions().ok()?;
    (width.max(height) <= MAX_ICON_SIDE).then_some(extension)
}

/// Whether `bytes` are an SVG that draws small and reads no other file. The
/// parser refuses a DTD, so no entity can blow it up.
fn svg_is_sane(bytes: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    let Ok(document) = roxmltree::Document::parse(text) else {
        return false;
    };
    let root = document.root_element();
    if root.tag_name().name() != "svg" {
        return false;
    }
    let fits = |length: &str| {
        let length = length.trim().trim_end_matches("px");
        // A share of the view box, which is checked below.
        length.ends_with('%')
            || (length.parse::<f32>()).is_ok_and(|n| n > 0. && n <= MAX_ICON_SIDE as f32)
    };
    let box_fits = root.attribute("viewBox").is_none_or(|view| {
        let numbers: Vec<_> = view
            .split([' ', ','])
            .filter(|part| !part.is_empty())
            .collect();
        numbers.len() == 4 && numbers[2..].iter().all(|n| fits(n))
    });
    box_fits
        && ["width", "height"]
            .into_iter()
            .all(|side| root.attribute(side).is_none_or(fits))
        && document.descendants().all(|node| {
            node.tag_name().name() != "image"
                && node
                    .attributes()
                    .all(|a| a.name() != "href" || a.value().starts_with('#'))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_name_stays_when_the_folder_is_added_again() {
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        let folder = tempfile::tempdir().unwrap();
        let id = engine.add_project(folder.path()).unwrap().id;
        engine.rename_project(&id, "  Storefront  ").unwrap();
        assert_eq!(
            engine.add_project(folder.path()).unwrap().name,
            "Storefront"
        );
        assert!(engine.rename_project(&id, "   ").is_err());
        assert!(engine.rename_project(&id, "two\nlines").is_err());
        assert_eq!(engine.projects().unwrap()[0].name, "Storefront");
    }

    #[test]
    fn pin_and_archive_last_until_the_folder_is_added_again() {
        let data = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let id = engine.add_project(folder.path()).unwrap().id;
        assert_eq!(engine.project_meta(&id).unwrap(), ProjectMeta::default());

        engine.set_project_pinned(&id, true).unwrap();
        engine.set_project_archived(&id, true).unwrap();
        let meta = engine.project_meta(&id).unwrap();
        assert!(meta.pinned && meta.archived);

        assert_eq!(engine.add_project(folder.path()).unwrap().id, id);
        let meta = engine.project_meta(&id).unwrap();
        assert!(meta.pinned && !meta.archived);

        engine.remove_project(&id).unwrap();
        assert!(engine.set_project_pinned(&id, true).is_err());
        assert_eq!(engine.project_meta(&id).unwrap(), ProjectMeta::default());
    }

    #[test]
    fn an_icon_is_checked_and_its_picture_is_ours() {
        let data = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let id = engine.add_project(folder.path()).unwrap().id;
        let icon = |engine: &Engine| engine.project_meta(&id).unwrap().icon;

        for bad in [
            ProjectIcon::Emoji("ab".into()),
            ProjectIcon::Monogram {
                letters: "abc".into(),
                color: None,
            },
            ProjectIcon::Image("/etc/passwd".into()),
        ] {
            assert!(engine.set_project_icon(&id, Some(bad)).is_err());
        }
        assert!(engine.set_project_image(&id, b"GIF89a").is_err());

        engine
            .set_project_image(&id, b"\x89PNG\r\n\x1a\nfake")
            .unwrap();
        let Some(ProjectIcon::Image(first)) = icon(&engine) else {
            panic!("no picture");
        };
        assert!(first.starts_with(data.path()) && first.exists());

        engine
            .set_project_icon(&id, Some(ProjectIcon::Emoji(" \u{1F680} ".into())))
            .unwrap();
        assert_eq!(icon(&engine), Some(ProjectIcon::Emoji("\u{1F680}".into())));
        assert!(!first.exists(), "the replaced picture is gone");
        engine.set_project_icon(&id, None).unwrap();
        assert_eq!(icon(&engine), None);
    }

    #[test]
    fn the_files_icon_stays_inside_the_project_and_small() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("code");
        std::fs::create_dir_all(root.join("assets")).unwrap();
        let engine = Engine::in_memory(&dir.path().join("data")).unwrap();
        let id = engine.add_project(&root).unwrap().id;
        let icon = || engine.project_meta(&id).unwrap().icon;
        let name = |path: &str| {
            let file = serde_json::json!({ "iconPath": path });
            std::fs::write(root.join("perihelion.json"), file.to_string()).unwrap();
        };
        let svg = |body: &str| format!("<svg xmlns='http://www.w3.org/2000/svg' {body}</svg>");
        let small = svg("width='64' height='64'><rect width='1' height='1'/>");
        std::fs::write(root.join("assets/logo.svg"), &small).unwrap();
        std::fs::write(dir.path().join("outside.svg"), &small).unwrap();

        name("assets/logo.svg");
        let Some(ProjectIcon::Image(copy)) = icon() else {
            panic!("no icon");
        };
        assert!(copy.starts_with(dir.path().join("data")));
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), small);
        // What the user chose wins.
        engine
            .set_project_icon(&id, Some(ProjectIcon::Emoji("\u{1f680}".into())))
            .unwrap();
        assert!(matches!(icon(), Some(ProjectIcon::Emoji(_))));
        engine.set_project_icon(&id, None).unwrap();

        // Out of the project, by path or by link.
        name("../outside.svg");
        assert_eq!(icon(), None);
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.path().join("outside.svg"), root.join("link.svg"))
                .unwrap();
            name("link.svg");
            assert_eq!(icon(), None);
        }
        for (file, bytes) in [
            ("huge.svg", svg("width='100000' height='10'>")),
            ("wide.svg", svg("viewBox='0 0 100000 10'>")),
            ("reads.svg", svg("><image href='/etc/hosts'/>")),
            ("text.png", "not a picture".to_owned()),
            ("big.svg", svg(&format!(">{}", " ".repeat(MAX_ICON_BYTES)))),
        ] {
            std::fs::write(root.join(file), bytes).unwrap();
            name(file);
            assert_eq!(icon(), None, "{file}");
        }
    }
}
