//! Choices for the browser pane.

use std::net::{Ipv4Addr, Ipv6Addr};

use serde::{Deserialize, Serialize};

use crate::preview::normalize_address;
use crate::settings::BrowserLinkTarget;

/// Smallest and largest side of a sized viewport, and its largest area.
pub const VIEWPORT_MIN_SIDE: u16 = 240;
pub const VIEWPORT_MAX_SIDE: u16 = 3840;
const VIEWPORT_MAX_AREA: u32 = 3840 * 2160;
/// Where "Responsive" starts when no size has been chosen yet.
pub const RESPONSIVE_VIEWPORT: (u16, u16) = (1280, 800);

/// A device whose CSS viewport size can be picked, portrait or as built.
pub struct ViewportPreset {
    pub id: &'static str,
    pub label: &'static str,
    pub width: u16,
    pub height: u16,
}

macro_rules! presets {
    ($($id:literal $label:literal $width:literal $height:literal)*) => {
        &[$(ViewportPreset { id: $id, label: $label, width: $width, height: $height }),*]
    };
}

/// Chrome DevTools' default devices, in its order.
pub const VIEWPORT_PRESETS: &[ViewportPreset] = presets! {
    "iphone-se" "iPhone SE" 375 667
    "iphone-xr" "iPhone XR" 414 896
    "iphone-12-pro" "iPhone 12 Pro" 390 844
    "iphone-14-pro-max" "iPhone 14 Pro Max" 430 932
    "pixel-7" "Pixel 7" 412 915
    "samsung-galaxy-s8-plus" "Samsung Galaxy S8+" 360 740
    "samsung-galaxy-s20-ultra" "Samsung Galaxy S20 Ultra" 412 915
    "ipad-mini" "iPad Mini" 768 1024
    "ipad-air" "iPad Air" 820 1180
    "ipad-pro" "iPad Pro" 1024 1366
    "surface-pro-7" "Surface Pro 7" 912 1368
    "surface-duo" "Surface Duo" 540 720
    "galaxy-z-fold-5" "Galaxy Z Fold 5" 344 882
    "asus-zenbook-fold" "Asus Zenbook Fold" 853 1280
    "samsung-galaxy-a51-71" "Samsung Galaxy A51/71" 412 914
    "nest-hub" "Nest Hub" 1024 600
    "nest-hub-max" "Nest Hub Max" 1280 800
};

/// The size pages are laid out at.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "lowercase")]
pub enum BrowserViewport {
    /// Whatever the pane measures.
    #[default]
    Fill,
    /// A fixed size; `preset` names the device it came from and is empty for
    /// a size typed by hand.
    Sized {
        width: u16,
        height: u16,
        #[serde(default)]
        preset: String,
    },
}

/// Whether a viewport of this size can be asked for.
fn valid_viewport(width: u16, height: u16) -> bool {
    let side = VIEWPORT_MIN_SIDE..=VIEWPORT_MAX_SIDE;
    side.contains(&width)
        && side.contains(&height)
        && u32::from(width) * u32::from(height) <= VIEWPORT_MAX_AREA
}

impl BrowserViewport {
    /// A size typed by hand, when it is in range.
    pub fn freeform(width: u16, height: u16) -> Option<Self> {
        valid_viewport(width, height).then(|| Self::Sized {
            width,
            height,
            preset: String::new(),
        })
    }

    pub fn preset(id: &str) -> Option<Self> {
        let preset = VIEWPORT_PRESETS.iter().find(|preset| preset.id == id)?;
        Some(Self::Sized {
            width: preset.width,
            height: preset.height,
            preset: preset.id.to_owned(),
        })
    }

    /// The fixed size, or `None` to fill the pane. A saved size out of range
    /// fills the pane too.
    pub fn size(&self) -> Option<(u16, u16)> {
        match *self {
            Self::Sized { width, height, .. } if valid_viewport(width, height) => {
                Some((width, height))
            }
            _ => None,
        }
    }

    /// The id of the device this size came from.
    pub fn preset_id(&self) -> Option<&str> {
        match self {
            Self::Sized { preset, .. } if !preset.is_empty() => Some(preset),
            _ => None,
        }
    }

    /// The same viewport turned a quarter.
    pub fn rotated(&self) -> Self {
        match self.clone() {
            Self::Sized {
                width,
                height,
                preset,
            } => Self::Sized {
                width: height,
                height: width,
                preset,
            },
            Self::Fill => Self::Fill,
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Fill => "Fill panel",
            Self::Sized { preset, .. } => VIEWPORT_PRESETS
                .iter()
                .find(|known| known.id == preset)
                .map_or("Responsive", |known| known.label),
        }
    }
}

/// Where a `device`-sized viewport goes in an `area` of the pane at `zoom`:
/// the width and height of the native view, shrunk to fit, and the page zoom
/// that still lays the page out at the device size.
pub fn fit_viewport(area: (f32, f32), device: (u16, u16), zoom: f32) -> (f32, f32, f32) {
    let (width, height) = (f32::from(device.0) * zoom, f32::from(device.1) * zoom);
    let mut scale = 1f32;
    if area.0 > 0. && area.1 > 0. {
        scale = scale.min(area.0 / width).min(area.1 / height);
    }
    (width * scale, height * scale, zoom * scale)
}

/// Page zoom steps in percent.
pub const BROWSER_ZOOM_LEVELS: [u16; 17] = [
    25, 33, 50, 67, 75, 80, 90, 100, 110, 125, 150, 175, 200, 250, 300, 400, 500,
];

/// The next zoom step above or below `current`, stopping at the ends.
pub fn step_zoom(current: u16, zoom_in: bool) -> u16 {
    let mut levels = BROWSER_ZOOM_LEVELS.into_iter();
    let next = if zoom_in {
        levels.find(|&level| level > current)
    } else {
        levels.rfind(|&level| level < current)
    };
    next.unwrap_or(current)
}

/// Whether a clicked link opens in the browser pane: a web link, when the
/// user chose that and did not ask for the default browser by holding a key.
pub fn link_opens_in_app(url: &str, default_browser: bool, target: BrowserLinkTarget) -> bool {
    let web = ["http://", "https://"].iter().any(|scheme| {
        url.get(..scheme.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(scheme))
    });
    !default_browser && target == BrowserLinkTarget::App && web
}

/// The viewport after a drag of `moved` points on a handle of a page centred in `area`, drawn
/// at `scale` points to a CSS pixel. `handle` is the edges that follow the pointer: -1 for the
/// left one or 1 for the right one, and whether the bottom one does.
pub fn drag_viewport(
    start: (u16, u16),
    moved: (f32, f32),
    area: (f32, f32),
    scale: f32,
    handle: (i8, bool),
) -> (u16, u16) {
    // A centred page grows on both sides, until it fills the area and only the pulled one can.
    let right = |length: f32, moved: f32, area: f32| {
        let edge = if length < area {
            (area + length) / 2.
        } else {
            length
        } + moved;
        if edge <= area { edge * 2. - area } else { edge }
    };
    let left = |length: f32, moved: f32, area: f32| {
        if length > area {
            let excess = length - area;
            return if moved <= excess {
                length - moved
            } else {
                area - (moved - excess) * 2.
            };
        }
        let edge = (area - length) / 2. + moved;
        if edge >= 0. {
            area - edge * 2.
        } else {
            area - edge
        }
    };
    let scale = if scale > 0. { scale } else { 1. };
    let (width, height) = (f32::from(start.0) * scale, f32::from(start.1) * scale);
    let wider = match handle.0 {
        1 => right(width, moved.0, area.0),
        -1 => left(width, moved.0, area.0),
        _ => width,
    };
    let taller = match handle.1 {
        true => right(height, moved.1, area.1),
        false => height,
    };
    let (dx, dy) = ((wider - width) / scale, (taller - height) / scale);
    resize_viewport(start, (dx, dy))
}

/// `start` changed by `(dx, dy)` CSS pixels, kept within what a viewport may be. Past the
/// largest area, the side that moved most gives way.
pub fn resize_viewport(start: (u16, u16), (dx, dy): (f32, f32)) -> (u16, u16) {
    let side = |length: f32| {
        length
            .round()
            .clamp(VIEWPORT_MIN_SIDE.into(), VIEWPORT_MAX_SIDE.into()) as u16
    };
    let (mut width, mut height) = (side(f32::from(start.0) + dx), side(f32::from(start.1) + dy));
    if u32::from(width) * u32::from(height) > VIEWPORT_MAX_AREA {
        let most = |other: u16| {
            (VIEWPORT_MAX_AREA / u32::from(other)).max(VIEWPORT_MIN_SIDE.into()) as u16
        };
        if dx.abs() >= dy.abs() {
            width = most(height);
        } else {
            height = most(width);
        }
    }
    (width, height)
}

/// Whether a custom search URL is an http(s) URL with `%s` where the query
/// goes. `%s` in the host or credentials is rejected: the query would never
/// reach a search page.
pub fn is_search_template(template: &str) -> bool {
    let Some(rest) = template
        .strip_prefix("https://")
        .or_else(|| template.strip_prefix("http://"))
    else {
        return false;
    };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, path) = rest.split_at(end);
    !authority.is_empty()
        && !authority.contains("%s")
        && !template.contains(char::is_whitespace)
        && path.contains("%s")
}

/// `query` percent-encoded, as `encodeURIComponent` does.
fn encode_query(query: &str) -> String {
    query
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
                char::from(byte).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect()
}

/// Schemes that name something other than a web page.
const NON_WEB_SCHEMES: [&str; 14] = [
    "about",
    "blob",
    "chrome",
    "data",
    "file",
    "ftp",
    "javascript",
    "mailto",
    "sms",
    "ssh",
    "tel",
    "view-source",
    "ws",
    "wss",
];

/// The part before the first `:` when it reads as a URL scheme.
fn scheme(input: &str) -> Option<String> {
    let (scheme, _) = input.split_once(':')?;
    let mut chars = scheme.chars();
    (chars.next()?.is_ascii_alphabetic()
        && chars.all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c)))
    .then(|| scheme.to_ascii_lowercase())
}

/// Splits a trailing `:port` off a host.
fn split_port(host: &str) -> (&str, bool) {
    match host.rsplit_once(':') {
        Some((name, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => {
            (name, true)
        }
        _ => (host, false),
    }
}

/// `localhost` or a name under it.
fn is_localhost_name(host: &str) -> bool {
    let host = host.strip_suffix('.').unwrap_or(host).to_ascii_lowercase();
    host == "localhost" || host.ends_with(".localhost")
}

/// A `localhost` name or an IP address.
fn is_address_host(host: &str) -> bool {
    is_localhost_name(host)
        || host.parse::<Ipv4Addr>().is_ok()
        || host
            .strip_prefix('[')
            .and_then(|host| host.strip_suffix(']'))
            .is_some_and(|host| host.parse::<Ipv6Addr>().is_ok())
}

/// `user@domain` and nothing else.
fn is_bare_email(input: &str) -> bool {
    if input.contains(|c: char| c.is_whitespace() || ":/?#\\".contains(c)) {
        return false;
    }
    let Some((user, domain)) = input.split_once('@') else {
        return false;
    };
    let domain = domain.strip_suffix('.').unwrap_or(domain);
    !user.is_empty()
        && !domain.contains('@')
        && domain.contains('.')
        && domain.split('.').all(|label| !label.is_empty())
        && domain
            .rsplit('.')
            .next()
            .and_then(|label| label.chars().next())
            .is_some_and(char::is_alphabetic)
}

/// What the address bar does with `input`: the address it names, else a
/// search for it with `template`. `None` for empty input and for schemes the
/// pane does not open, such as `javascript:`.
pub fn address_or_search(input: &str, template: &str) -> Option<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    let search = || Some(template.replace("%s", &encode_query(trimmed)));
    let port = trimmed.strip_prefix(':').unwrap_or(trimmed);
    let has_authority = trimmed
        .split_once("://")
        .is_some_and(|(before, _)| scheme(&format!("{before}:")).is_some());
    if has_authority
        || trimmed.starts_with("about:")
        || (!port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()))
    {
        return Some(normalize_address(trimmed));
    }
    let relative = trimmed
        .strip_prefix("//")
        .filter(|rest| rest.starts_with(|c: char| !c.is_whitespace() && !"/?#\\".contains(c)));
    let address = relative.unwrap_or(trimmed);
    let authority = &address[..address.find(['/', '?', '#']).unwrap_or(address.len())];
    let (host, has_port) = split_port(authority.rsplit('@').next().unwrap_or(authority));
    if address.contains(char::is_whitespace) {
        // Text with spaces is a search unless it starts with localhost, or an
        // IP address and a port, then a path, query or fragment.
        let local = authority.len() < address.len()
            && !authority.contains('@')
            && if has_port {
                is_address_host(host)
            } else {
                is_localhost_name(host)
            };
        return if local {
            Some(normalize_address(address))
        } else {
            search()
        };
    }
    // "host:port" reads like a scheme, so it is checked before one.
    let host_and_port = !authority.contains('@') && split_port(authority).1;
    if let Some(scheme) = scheme(trimmed) {
        if NON_WEB_SCHEMES.contains(&scheme.as_str()) {
            return None;
        }
        if scheme == "http" || scheme == "https" {
            return Some(trimmed.to_owned());
        }
        if !host_and_port {
            return search();
        }
    }
    if relative.is_none() && is_bare_email(address) && !address.ends_with("localhost") {
        return search();
    }
    let dotted = {
        let name = host.strip_suffix('.').unwrap_or(host);
        name.contains('.') && name.split('.').all(|label| !label.is_empty())
    };
    if has_port || is_address_host(host) || dotted {
        Some(normalize_address(address))
    } else {
        search()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_viewport_is_a_preset_a_size_in_range_or_the_pane() {
        let phone = BrowserViewport::preset("iphone-12-pro").unwrap();
        assert_eq!(phone.size(), Some((390, 844)));
        assert_eq!(phone.label(), "iPhone 12 Pro");
        assert_eq!(phone.rotated().size(), Some((844, 390)));
        assert_eq!(phone.rotated().preset_id(), Some("iphone-12-pro"));
        assert_eq!(
            BrowserViewport::freeform(1280, 800).unwrap().label(),
            "Responsive"
        );
        assert_eq!(BrowserViewport::freeform(239, 800), None);
        assert_eq!(BrowserViewport::freeform(3840, 3840), None);
        assert_eq!(BrowserViewport::preset("unknown"), None);
        assert_eq!(BrowserViewport::Fill.size(), None);
        let saved: BrowserViewport =
            serde_json::from_str(r#"{"mode":"sized","width":1,"height":1}"#).unwrap();
        assert_eq!(saved.size(), None);
    }

    #[test]
    fn a_large_viewport_shrinks_and_keeps_its_css_size() {
        assert_eq!(fit_viewport((800., 900.), (390, 844), 1.), (390., 844., 1.));
        let (width, height, zoom) = fit_viewport((640., 900.), (1280, 800), 1.);
        assert_eq!((width, height, zoom), (640., 400., 0.5));
        assert_eq!((width / zoom, height / zoom), (1280., 800.));
        // Zoom enlarges the view while the page keeps the device size.
        assert_eq!(
            fit_viewport((900., 2000.), (390, 844), 2.),
            (780., 1688., 2.)
        );
    }

    #[test]
    fn a_dragged_handle_resizes_a_centred_page() {
        let area = (1000., 900.);
        // Room on both sides: the page grows twice as far as the pointer moved.
        assert_eq!(
            drag_viewport((400, 600), (50., 0.), area, 1., (1, false)),
            (500, 600)
        );
        assert_eq!(
            drag_viewport((400, 600), (-50., 40.), area, 1., (-1, true)),
            (500, 680)
        );
        // Past the edge of the area only the pulled side grows.
        assert_eq!(
            drag_viewport((900, 600), (100., 0.), area, 1., (1, false)),
            (1050, 600)
        );
        // Coming back from larger than the area, then shrinking on both sides.
        assert_eq!(
            drag_viewport((1200, 600), (250., 0.), area, 1., (-1, false)),
            (900, 600)
        );
        // A page drawn at half size moves two CSS pixels for a point.
        assert_eq!(
            drag_viewport((800, 600), (0., 30.), area, 0.5, (0, true)),
            (800, 720)
        );
        assert_eq!(resize_viewport((250, 250), (-90., -90.)), (240, 240));
        assert_eq!(resize_viewport((3840, 2160), (0., 500.)), (3840, 2160));
        assert_eq!(resize_viewport((2000, 3840), (900., 0.)), (2160, 3840));
    }

    #[test]
    fn addresses_open_and_everything_else_searches() {
        let typed = |input| address_or_search(input, "https://find.test/?q=%s");
        for (input, address) in [
            ("3000", "http://localhost:3000"),
            (":8080", "http://localhost:8080"),
            ("localhost", "http://localhost"),
            ("localhost:3000/a b", "http://localhost:3000/a b"),
            ("127.0.0.1:9", "http://127.0.0.1:9"),
            ("myhost:8080", "https://myhost:8080"),
            ("example.com/path", "https://example.com/path"),
            ("//example.com", "https://example.com"),
            (" https://a.b ", "https://a.b"),
            ("about:blank", "about:blank"),
            ("file:///tmp/a.html", "file:///tmp/a.html"),
        ] {
            assert_eq!(typed(input).as_deref(), Some(address), "{input}");
        }
        for (input, query) in [
            ("rust borrow checker", "rust%20borrow%20checker"),
            ("perihelion", "perihelion"),
            ("std::vector", "std%3A%3Avector"),
            ("alice@example.com", "alice%40example.com"),
            ("16:9/4:3 ratio", "16%3A9%2F4%3A3%20ratio"),
            (
                "10.0.0.0/8 vs 172.16.0.0/12",
                "10.0.0.0%2F8%20vs%20172.16.0.0%2F12",
            ),
            ("a&b=c#d", "a%26b%3Dc%23d"),
        ] {
            assert_eq!(
                typed(input),
                Some(format!("https://find.test/?q={query}")),
                "{input}"
            );
        }
        for input in [
            "",
            "  ",
            "javascript:alert(1)",
            "mailto:a@b.co",
            "data:text/html,x",
        ] {
            assert_eq!(typed(input), None, "{input}");
        }
    }

    #[test]
    fn a_custom_search_url_keeps_the_query_out_of_the_host() {
        assert!(is_search_template("https://example.com/search?q=%s"));
        assert!(is_search_template("http://localhost:8080/%s"));
        for template in [
            "https://example.com/search",
            "https://%s.example.com/?q=1",
            "https://%s@example.com/",
            "https://example.com%s",
            "ftp://example.com/%s",
            "example.com/?q=%s",
        ] {
            assert!(!is_search_template(template), "{template}");
        }
    }

    #[test]
    fn zoom_moves_one_step_and_stops_at_the_ends() {
        assert_eq!(step_zoom(100, true), 110);
        assert_eq!(step_zoom(100, false), 90);
        assert_eq!(step_zoom(105, false), 100);
        assert_eq!(step_zoom(500, true), 500);
        assert_eq!(step_zoom(25, false), 25);
    }

    #[test]
    fn links_open_in_the_pane_only_when_chosen_plain_and_on_the_web() {
        use BrowserLinkTarget::{App, System};
        assert!(link_opens_in_app("https://example.com/a", false, App));
        assert!(link_opens_in_app("HTTP://localhost:3000", false, App));
        assert!(!link_opens_in_app("https://example.com/a", true, App));
        assert!(!link_opens_in_app("https://example.com/a", false, System));
        assert!(!link_opens_in_app("mailto:a@example.com", false, App));
        assert!(!link_opens_in_app("file:///tmp/a.html", false, App));
        assert_eq!(BrowserLinkTarget::default(), System);
    }
}
