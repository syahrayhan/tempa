//! Web pages opened with the app: dropped on its Dock icon or chosen with "Open With". They open
//! in the in-app browser, with no more rights than a page opened from the file panel.

use gpui_kit::{AnyWindowHandle, Global, WeakEntity};

use super::*;

/// The window pages go to, and the page that arrived before there was one.
#[derive(Default)]
struct OpenedPages {
    /// One: the browser shows one page, so a later one takes an earlier one's place.
    pending: Option<String>,
    /// A window is on its way, so no page asks for another.
    opening: bool,
    window: Option<(AnyWindowHandle, WeakEntity<Workspace>)>,
}

impl Global for OpenedPages {}

/// The address to show for what the system asked the app to open: the last web page on this
/// machine among `urls`, never anything of another kind or scheme. One drop opens one page.
pub fn opened_page(urls: &[String]) -> Option<String> {
    urls.iter().rev().find_map(|url| local_page(url))
}

fn local_page(url: &str) -> Option<String> {
    let path = url::Url::parse(url)
        .ok()
        .filter(|url| url.scheme() == "file")?
        .to_file_path()
        .ok()?;
    let kind = path.extension()?.to_str()?.to_ascii_lowercase();
    if !matches!(kind.as_str(), "html" | "htm" | "xhtml" | "xhtm") || !path.is_file() {
        return None;
    }
    url::Url::from_file_path(path).ok().map(String::from)
}

/// Called when the app starts to open its window.
pub fn opening_window(cx: &mut App) {
    cx.default_global::<OpenedPages>().opening = true;
}

/// Called when that window could not be opened: the next page asks for another.
pub fn opening_failed(cx: &mut App) {
    cx.default_global::<OpenedPages>().opening = false;
}

/// Shows the page in the app's window, or keeps it until there is one. True when there is
/// none, neither here nor on its way: the caller opens one.
pub fn show_opened_page(page: String, cx: &mut App) -> bool {
    let none = cx.windows().is_empty();
    let state = cx.default_global::<OpenedPages>();
    state.pending = Some(page);
    let wanted = none && !state.opening;
    flush(cx);
    wanted
}

/// `view`'s window takes the pages from now on.
pub fn take_opened_pages(window: AnyWindowHandle, view: &Entity<Workspace>, cx: &mut App) {
    let state = cx.default_global::<OpenedPages>();
    state.opening = false;
    state.window = Some((window, view.downgrade()));
    flush(cx);
}

fn flush(cx: &mut App) {
    let state = cx.default_global::<OpenedPages>();
    if state.pending.is_none() {
        return;
    }
    let Some((window, view)) = state.window.clone() else {
        return;
    };
    let Some(view) = view.upgrade() else {
        return;
    };
    // A window that is closing keeps the page for the next one.
    let _ = window.update(cx, |_, window, cx| {
        let Some(page) = cx.default_global::<OpenedPages>().pending.take() else {
            return;
        };
        view.update(cx, |view, cx| view.show_page(page, window, cx));
        window.activate_window();
        cx.activate(true);
    });
}

impl Workspace {
    fn show_page(&mut self, url: String, window: &mut Window, cx: &mut Context<Self>) {
        // The browser belongs to a chat.
        if self.open.is_none() {
            self.new_scratch_chat(window, cx);
        }
        if self.open.is_none() {
            return;
        }
        self.browser_urls.insert(self.terminal_dir(), url);
        self.show_browser(window, cx);
        self.sync_browser(cx);
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_web_pages_on_this_machine_are_opened() {
        let folder = tempfile::tempdir().unwrap();
        let url = |name: &str| {
            let path = folder.path().join(name);
            std::fs::write(&path, "<p>hi</p>").unwrap();
            url::Url::from_file_path(path).unwrap().to_string()
        };
        for name in ["a.html", "B.HTM", "c d.xhtml"] {
            let page = url(name);
            assert_eq!(local_page(&page), Some(page.clone()), "{name}");
        }
        for name in ["run.command", "notes.txt", "html", "a.html.app"] {
            assert_eq!(local_page(&url(name)), None, "{name}");
        }
        let page = url("a.html");
        for other in [
            page.replacen("file:", "https:", 1),
            page.replacen("file://", "file://elsewhere", 1),
            url::Url::from_file_path(folder.path().join("gone.html"))
                .unwrap()
                .to_string(),
            "javascript:alert(1)".to_owned(),
            "perihelion://a.html".to_owned(),
        ] {
            assert_eq!(local_page(&other), None, "{other}");
        }
    }

    #[test]
    fn one_drop_opens_one_page() {
        let folder = tempfile::tempdir().unwrap();
        let urls: Vec<String> = ["a.html", "b.html", "c.txt"]
            .iter()
            .map(|name| {
                let path = folder.path().join(name);
                std::fs::write(&path, "<p>hi</p>").unwrap();
                url::Url::from_file_path(path).unwrap().to_string()
            })
            .collect();
        assert_eq!(opened_page(&urls), Some(urls[1].clone()));
    }

    #[gpui_kit::test]
    fn pages_arriving_without_a_window_ask_for_one(cx: &mut gpui_kit::TestAppContext) {
        cx.update(|cx| {
            assert!(show_opened_page("file:///a.html".into(), cx));
            opening_window(cx);
            assert!(!show_opened_page("file:///b.html".into(), cx));
            assert!(!show_opened_page("file:///c.html".into(), cx));
            let pending = &cx.global::<OpenedPages>().pending;
            assert_eq!(pending.as_deref(), Some("file:///c.html"));
            opening_failed(cx);
            assert!(show_opened_page("file:///d.html".into(), cx));
        });
    }
}
