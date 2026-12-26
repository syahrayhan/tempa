//! What the user keeps about a project besides its folder: whether it is
//! pinned or archived, and its icon. Stored as one setting per project, with a
//! picture's file in the data folder.

use std::collections::HashMap;
use std::hash::{Hash as _, Hasher as _};
use std::io::{Cursor, Read as _};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use perihelion_core::{Project, ProjectId, now_ms};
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
/// The most memory reading one of its frames may take.
const MAX_ICON_ALLOC: u64 = 128 * 1024 * 1024;
/// The side the still copy of it is scaled down to.
const ICON_EDGE: u32 = 256;

/// Per project, the file last looked at and the copy made of it, `None` when it
/// was refused.
pub(crate) type FileIcons = Mutex<HashMap<ProjectId, (String, Option<PathBuf>)>>;

fn settings_key(project_id: &ProjectId) -> String {
    format!("project_meta.{}", project_id.as_str())
}

impl Engine {
    /// The project's choices; the defaults when none were made. Without a
    /// chosen icon it is the one `iconPath` of the repository's file names, as
    /// [`Self::refresh_file_icons`] last found it.
    pub fn project_meta(&self, project_id: &ProjectId) -> Result<ProjectMeta> {
        let mut meta = self.stored_project_meta(project_id)?;
        match &mut meta.icon {
            Some(ProjectIcon::Image(file)) => *file = self.icons_dir().join(&*file),
            Some(_) => {}
            None => {
                let icons = self.file_icons();
                let copy = icons.get(project_id).and_then(|(_, copy)| copy.clone());
                meta.icon = copy.map(ProjectIcon::Image);
            }
        }
        Ok(meta)
    }

    fn file_icons(
        &self,
    ) -> std::sync::MutexGuard<'_, HashMap<ProjectId, (String, Option<PathBuf>)>> {
        (self.inner.file_icons.lock()).unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Looks at the picture each project's `iconPath` names and copies a new or
    /// changed one. Whether an icon changed. Blocking.
    pub fn refresh_file_icons(&self) -> bool {
        let mut changed = false;
        for project in self.projects().unwrap_or_default() {
            changed |= self.refresh_file_icon(&project);
        }
        changed
    }

    /// The repository wrote the path: the picture must be a file inside the
    /// project, small, and point nowhere else.
    fn refresh_file_icon(&self, project: &Project) -> bool {
        let Some((path, key)) = icon_source(Path::new(&project.root_path)) else {
            let gone = self.file_icons().remove(&project.id);
            return gone.is_some_and(|(_, copy)| copy.is_some());
        };
        let seen = self.file_icons().get(&project.id).cloned();
        if seen.as_ref().is_some_and(|(last, _)| *last == key) {
            return false;
        }
        let copy = self.copy_icon(&project.id, &path, &key);
        let had = seen.and_then(|(_, copy)| copy);
        let changed = had != copy;
        self.file_icons().insert(project.id.clone(), (key, copy));
        changed
    }

    fn copy_icon(&self, project_id: &ProjectId, path: &Path, key: &str) -> Option<PathBuf> {
        let dir = self.icons_dir();
        let stem = format!("{}.file-{key}", project_id.as_str());
        // Made by an earlier run.
        let made = ["png", "svg"].map(|extension| dir.join(format!("{stem}.{extension}")));
        if let Some(copy) = made.into_iter().find(|copy| copy.is_file()) {
            return Some(copy);
        }
        let (extension, bytes) = still_picture(&read_picture(path)?)?;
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
        self.file_icons().remove(project_id);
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

/// Where the file `iconPath` names really is, and what tells it from the file
/// last read.
fn icon_source(root: &Path) -> Option<(PathBuf, String)> {
    let named = ProjectConfig::load(root).ok()?.icon_path?;
    let root = root.canonicalize().ok()?;
    // Where it really is: a link can lead anywhere.
    let path = root.join(named.trim()).canonicalize().ok()?;
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if !path.starts_with(&root) || !meta.is_file() || meta.len() > MAX_ICON_BYTES as u64 {
        return None;
    }
    let changed = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH);
    let mut name = std::hash::DefaultHasher::new();
    path.hash(&mut name);
    let key = format!(
        "{:x}-{}-{}",
        name.finish(),
        meta.len(),
        changed.ok()?.as_nanos()
    );
    Some((path, key))
}

/// What is shown for a picture of the repository, with its extension: the first
/// frame alone, scaled down, or an SVG that draws small. gpui would decode and
/// keep every frame of an animation.
fn still_picture(bytes: &[u8]) -> Option<(&'static str, Vec<u8>)> {
    use image::ImageFormat;
    let mut reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    match reader.format() {
        None => return svg_is_sane(bytes).then(|| ("svg", bytes.to_vec())),
        Some(ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP | ImageFormat::Gif) => {}
        Some(_) => return None,
    }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_ICON_SIDE);
    limits.max_image_height = Some(MAX_ICON_SIDE);
    limits.max_alloc = Some(MAX_ICON_ALLOC);
    reader.limits(limits);
    let still = reader.decode().ok()?;
    let mut png = Cursor::new(Vec::new());
    (still.thumbnail(ICON_EDGE, ICON_EDGE))
        .write_to(&mut png, ImageFormat::Png)
        .ok()?;
    Some(("png", png.into_inner()))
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
    let within =
        |length: &str, most: f32| (length.parse::<f32>()).is_ok_and(|n| n > 0. && n <= most);
    let fits = |length: &str| within(length.trim().trim_end_matches("px"), MAX_ICON_SIDE as f32);
    let box_fits = root.attribute("viewBox").is_none_or(|view| {
        let numbers: Vec<_> = view
            .split([' ', ','])
            .filter(|part| !part.is_empty())
            .collect();
        numbers.len() == 4 && numbers[2..].iter().all(|n| fits(n))
    });
    // Without a view box a side that is a share, or not given, has no limit.
    let boxed = root.attribute("viewBox").is_some();
    let side_fits = |side: &str| match root.attribute(side).map(str::trim) {
        None => boxed,
        Some(length) => match length.strip_suffix('%') {
            Some(share) => boxed && within(share, 100.),
            None => fits(length),
        },
    };
    box_fits
        && side_fits("width")
        && side_fits("height")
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
        let icon = || {
            engine.refresh_file_icons();
            engine.project_meta(&id).unwrap().icon
        };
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
            (
                "reads.svg",
                svg("width='1' height='1'><image href='/etc/hosts'/>"),
            ),
            (
                "share.svg",
                svg("width='1000%' height='10' viewBox='0 0 10 10'>"),
            ),
            ("unsized.svg", svg("><rect width='100000' height='1'/>")),
            ("open.svg", svg("width='100%' height='100%'>")),
            ("text.png", "not a picture".to_owned()),
            ("big.svg", svg(&format!(">{}", " ".repeat(MAX_ICON_BYTES)))),
        ] {
            std::fs::write(root.join(file), bytes).unwrap();
            name(file);
            assert_eq!(icon(), None, "{file}");
        }
    }

    #[test]
    fn the_files_picture_is_one_small_frame_read_once() {
        use image::codecs::gif::GifEncoder;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("code");
        std::fs::create_dir_all(&root).unwrap();
        let engine = Engine::in_memory(&dir.path().join("data")).unwrap();
        let id = engine.add_project(&root).unwrap().id;
        let copy = || match engine.project_meta(&id).unwrap().icon {
            Some(ProjectIcon::Image(copy)) => Some(copy),
            _ => None,
        };
        let name = serde_json::json!({ "iconPath": "logo.gif" }).to_string();
        std::fs::write(root.join("perihelion.json"), name).unwrap();
        let mut gif = Vec::new();
        let frames = (0..20).map(|_| image::Frame::new(image::RgbaImage::new(600, 600)));
        GifEncoder::new(&mut gif).encode_frames(frames).unwrap();
        let logo = root.join("logo.gif");
        std::fs::write(&logo, &gif).unwrap();
        // Asking reads nothing.
        assert_eq!(copy(), None);
        assert!(engine.refresh_file_icons());
        let shown = copy().unwrap();
        assert_eq!(shown.extension().unwrap(), "png");
        assert_eq!(image::image_dimensions(&shown).unwrap(), (256, 256));
        // The same file is not read again, not even to make its copy anew.
        std::fs::remove_file(&shown).unwrap();
        assert!(!engine.refresh_file_icons());
        assert!(!shown.exists());
        // Nor a refused one: same size and time, so still refused.
        let changed = std::fs::metadata(&logo).unwrap().modified().unwrap();
        let later = changed + std::time::Duration::from_secs(5);
        let write = |bytes: &[u8]| {
            std::fs::write(&logo, bytes).unwrap();
            let file = std::fs::File::options().write(true).open(&logo).unwrap();
            file.set_modified(later).unwrap();
        };
        write(&vec![0; gif.len()]);
        assert!(engine.refresh_file_icons());
        assert_eq!(copy(), None);
        write(&gif);
        assert!(!engine.refresh_file_icons());
        assert_eq!(copy(), None);
    }
}
