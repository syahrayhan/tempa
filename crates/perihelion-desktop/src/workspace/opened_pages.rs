//! Web pages opened with the app: dropped on its Dock icon or chosen with "Open With". They open
//! in the in-app browser, with no more rights than a page opened from the file panel.

use super::*;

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

impl Workspace {
    pub(super) fn show_page(&mut self, url: String, window: &mut Window, cx: &mut Context<Self>) {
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
}
