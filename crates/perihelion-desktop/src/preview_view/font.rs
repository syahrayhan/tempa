//! A font file's sample, drawn with the font itself.

use std::borrow::Cow;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::io::Read;
use std::sync::{Arc, Mutex};

use gpui_kit::{
    AnyElement, App, Global, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, Styled as _, TextSystem, base::TestSupportExt as _, component::v_flex, div,
    prelude::FluentBuilder as _, px,
};

use super::Palette;

/// The largest font file that is read.
const FONT_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Clone, Debug)]
pub(super) struct Font {
    pub family: SharedString,
    /// The file's bytes, until they are handed to the text system.
    bytes: Vec<u8>,
    /// A font of this name was there already, so the sample shows that one.
    taken: bool,
}

pub(super) fn load(file: impl Read) -> Result<Font, String> {
    let mut bytes = Vec::new();
    file.take(FONT_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if bytes.len() as u64 > FONT_BYTES {
        return Err("The font is over the 16 MiB preview limit.".into());
    }
    let family = family(&bytes).ok_or("This is not a TrueType or OpenType font.")?;
    Ok(Font {
        family: family.into(),
        bytes,
        taken: false,
    })
}

/// The families Perihelion added to the text system, each with a hash of its file's bytes.
pub(super) type Added = Arc<Mutex<HashMap<String, u64>>>;

#[derive(Default)]
struct AddedFonts(Added);

impl Global for AddedFonts {}

pub(super) fn added(cx: &mut App) -> Added {
    cx.default_global::<AddedFonts>().0.clone()
}

/// Makes the font usable, unless its name already means another font: a file that
/// calls itself after an installed one must not change how the app's text looks.
/// Listing the installed names is slow, so this runs off the UI thread.
/// shortcut: added fonts stay until Perihelion quits, and a second file of the same family
/// shows the first; the text system has no way to remove one.
pub(super) fn register(font: &mut Font, text: &TextSystem, added: &Added) {
    register_with(
        font,
        added,
        || text.all_font_names(),
        |bytes| text.add_fonts(vec![Cow::Owned(bytes)]),
    );
}

fn register_with(
    font: &mut Font,
    added: &Added,
    installed: impl FnOnce() -> Vec<String>,
    add: impl FnOnce(Vec<u8>) -> anyhow::Result<()>,
) {
    let bytes = std::mem::take(&mut font.bytes);
    if bytes.is_empty() {
        return;
    }
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    let hash = hasher.finish();
    let family = font.family.to_lowercase();
    // Held until the font is in, so that two views cannot add one name twice.
    let mut added = added
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(held) = added.get(&family) {
        // This very file is no news; another one of the name shows the first.
        font.taken = *held != hash;
        return;
    }
    font.taken = installed()
        .iter()
        .any(|name| name.eq_ignore_ascii_case(&font.family));
    if font.taken {
        return;
    }
    match add(bytes) {
        Ok(()) => {
            added.insert(family, hash);
        }
        Err(error) => log::warn!("loading a previewed font: {error}"),
    }
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(
        bytes.get(at..at.checked_add(2)?)?.try_into().ok()?,
    ))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<usize> {
    let value = bytes.get(at..at.checked_add(4)?)?.try_into().ok()?;
    usize::try_from(u32::from_be_bytes(value)).ok()
}

/// The family name in the `name` table of a TrueType, OpenType or collection file.
fn family(bytes: &[u8]) -> Option<String> {
    // A collection starts with the offsets of its fonts; the first one is shown.
    let font = match bytes.get(..4)? {
        b"ttcf" => u32_at(bytes, 12)?,
        [0, 1, 0, 0] | b"OTTO" | b"true" => 0,
        _ => return None,
    };
    let tables = usize::from(u16_at(bytes, font.checked_add(4)?)?);
    let record = (0..tables)
        .map(|index| font + 12 + index * 16)
        .find(|record| bytes.get(*record..record + 4) == Some(b"name"))?;
    let table = u32_at(bytes, record + 8)?;
    let count = usize::from(u16_at(bytes, table.checked_add(2)?)?);
    let strings = table.checked_add(usize::from(u16_at(bytes, table + 4)?))?;
    let mut best: Option<((bool, bool), String)> = None;
    for index in 0..count {
        let at = table + 6 + index * 12;
        let (platform, name) = (u16_at(bytes, at)?, u16_at(bytes, at + 6)?);
        // 16 is the typographic family, 1 the plain one.
        if !matches!(name, 1 | 16) {
            continue;
        }
        let start = strings.checked_add(usize::from(u16_at(bytes, at + 10)?))?;
        let text = bytes.get(start..start.checked_add(usize::from(u16_at(bytes, at + 8)?))?)?;
        let text = if platform == 1 {
            text.iter().map(|byte| char::from(*byte)).collect()
        } else {
            let units: Vec<u16> = text
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| u16::from_be_bytes(*pair))
                .collect();
            String::from_utf16_lossy(&units)
        };
        let rank = (name == 16, platform != 1);
        if !text.is_empty() && best.as_ref().is_none_or(|(held, _)| rank > *held) {
            best = Some((rank, text));
        }
    }
    best.map(|(_, name)| name)
}

pub(super) fn render(font: &Font, palette: Palette) -> AnyElement {
    let sample = |size: f32, text: &'static str| {
        div()
            .font_family(font.family.clone())
            .text_size(px(size))
            .child(text)
    };
    v_flex()
        .id("preview-font")
        .test_support()
        .p_4()
        .gap_3()
        .child(
            div()
                .text_xs()
                .text_color(palette.text_secondary)
                .child(font.family.clone()),
        )
        .when(font.taken, |this| {
            this.child(
                div().text_xs().text_color(palette.warning).child(
                    "A font with this name is installed already, so the sample shows that one.",
                ),
            )
        })
        .child(sample(32., "ABCDEFGHIJKLMNOPQRSTUVWXYZ"))
        .child(sample(32., "abcdefghijklmnopqrstuvwxyz"))
        .child(sample(32., "0123456789 .,:;!?()[]{}<>+-=*/"))
        .children(
            [12., 16., 24., 48.]
                .map(|size| sample(size, "The quick brown fox jumps over the lazy dog.")),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A font file that has only a name table with the family `name`.
    fn named(name: &str) -> Vec<u8> {
        let text: Vec<u8> = name.encode_utf16().flat_map(u16::to_be_bytes).collect();
        let mut bytes = vec![0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0];
        bytes.extend_from_slice(b"name");
        bytes.extend([0; 4]);
        bytes.extend(28_u32.to_be_bytes());
        bytes.extend([0; 4]);
        for value in [0, 1, 18, 3, 1, 0x409, 1, text.len() as u16, 0] {
            bytes.extend(u16::to_be_bytes(value));
        }
        bytes.extend(text);
        bytes
    }

    #[test]
    fn a_font_perihelion_added_is_not_called_installed_when_reopened() {
        let added = Added::default();
        let installed = std::cell::RefCell::new(vec!["Helvetica".to_string()]);
        let open = |name: &str, bytes: Vec<u8>| {
            let mut font = load(&bytes[..]).unwrap();
            register_with(
                &mut font,
                &added,
                || installed.borrow().clone(),
                |_| {
                    installed.borrow_mut().push(name.to_string());
                    Ok(())
                },
            );
            font.taken
        };
        assert!(!open("Sample Sans", named("Sample Sans")));
        assert!(!open("Sample Sans", named("Sample Sans")), "reopened");
        let mut other = named("Sample Sans");
        other.push(0);
        assert!(open("Sample Sans", other), "another file of that name");
        assert!(open("Helvetica", named("Helvetica")), "an installed one");
    }

    #[test]
    fn reads_the_family_and_refuses_what_is_not_a_font() {
        let font = named("Sample Sans");
        assert_eq!(family(&font).as_deref(), Some("Sample Sans"));
        for end in 0..font.len() - 1 {
            assert_eq!(family(&font[..end]), None, "cut at {end}");
        }
        assert_eq!(family(b"<svg></svg>"), None);
        assert!(load(&b"not a font"[..]).is_err());
    }
}
