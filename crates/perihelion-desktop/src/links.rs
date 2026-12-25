//! Clicked links in chat and terminals, routed by Settings → Browser → "Open links in".

use std::sync::Arc;

use gpui_kit::{App, ClickEvent, Pixels, Point, SharedString, Window};

/// Opens a link; the flag asks for the default browser whatever the setting says.
pub(crate) type LinkOpener = Arc<dyn Fn(&str, bool, &mut Window, &mut App) + Send + Sync>;

/// What a right click on a link offers, where it was clicked.
pub(crate) type LinkMenu = Arc<dyn Fn(&str, Point<Pixels>, &mut Window, &mut App) + Send + Sync>;

/// Hands a web or mail address to the system. Any other stays, and the reason comes back
/// for a notice.
pub(crate) fn open_url(url: &str, cx: &App) -> Result<(), String> {
    if perihelion_engine::is_web_link(url) {
        cx.open_url(url);
        return Ok(());
    }
    let start: String = url.chars().take(80).collect();
    Err(format!(
        "Not opened: only web and mail links leave Perihelion, and {start} is neither."
    ))
}

/// Adapts a [`LinkOpener`] and a [`LinkMenu`] to `TextView::on_link_click`.
pub(crate) fn on_click(
    open: LinkOpener,
    menu: LinkMenu,
) -> impl Fn(&SharedString, &ClickEvent, &mut Window, &mut App) + Send + Sync + 'static {
    move |url, event, window, cx| {
        if event.is_right_click() {
            menu(url, event.position(), window, cx);
            return;
        }
        let held = event.modifiers();
        let default_browser =
            held.platform || held.control || held.shift || held.alt || event.is_middle_click();
        open(url, default_browser, window, cx);
    }
}
