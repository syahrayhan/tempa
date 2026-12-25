//! Web pages opened with the app: dropped on its Dock icon or chosen with "Open With". They open
//! in the in-app browser, with no more rights than a page opened from the file panel.

use gpui_kit::{AnyWindowHandle, Global, WeakEntity};

use super::*;

/// The window pages go to, and the pages that arrived before there was one.
#[derive(Default)]
struct OpenedPages {
    pending: Vec<String>,
    window: Option<(AnyWindowHandle, WeakEntity<Workspace>)>,
}

impl Global for OpenedPages {}

/// The address to show for what the system asked the app to open: a web page on this machine,
/// never anything of another kind or scheme.
pub fn opened_page(url: &str) -> Option<String> {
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

/// Shows the page in the app's window, or keeps it until there is one.
pub fn show_opened_page(page: String, cx: &mut App) {
    cx.default_global::<OpenedPages>().pending.push(page);
    flush(cx);
}

/// `view`'s window takes the pages from now on.
pub fn take_opened_pages(window: AnyWindowHandle, view: &Entity<Workspace>, cx: &mut App) {
    cx.default_global::<OpenedPages>().window = Some((window, view.downgrade()));
    flush(cx);
}

fn flush(cx: &mut App) {
    let state = cx.default_global::<OpenedPages>();
    if state.pending.is_empty() {
        return;
    }
    let Some((window, view)) = state.window.clone() else {
        return;
    };
    let Some(view) = view.upgrade() else {
        return;
    };
    // A window that is closing keeps the pages for the next one.
    let _ = window.update(cx, |_, window, cx| {
        let pages = std::mem::take(&mut cx.default_global::<OpenedPages>().pending);
        view.update(cx, |view, cx| {
            for page in pages {
                view.show_page(page, window, cx);
            }
        });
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
            assert_eq!(opened_page(&page), Some(page.clone()), "{name}");
        }
        for name in ["run.command", "notes.txt", "html", "a.html.app"] {
            assert_eq!(opened_page(&url(name)), None, "{name}");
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
            assert_eq!(opened_page(&other), None, "{other}");
        }
    }
}
