//! The browser pane beside the chat. By default it shows the open
//! worktree's running app: the address the Run script prints, else
//! `previewUrl` from `tempa.json`, else `http://localhost:$TEMPA_PORT`. An
//! address the user types or a link they follow is kept per worktree until
//! they press the pane's Play button again.

use super::*;
use crate::browser_view::{BrowserEvent, BrowserView};

/// How often the pane looks at the Run tab for a dev server address.
const WATCH_INTERVAL: Duration = Duration::from_secs(1);

impl Workspace {
    pub(super) fn toggle_browser(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.browser_open = !self.browser_open;
        if self.browser_open {
            self.ensure_browser(window, cx);
            self.sync_browser(cx);
        }
        self.sync_browser_visibility(cx);
        cx.notify();
    }

    /// Opens the pane (if closed) on the worktree's own app.
    pub(super) fn show_browser(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.browser_open {
            self.browser_open = true;
            self.ensure_browser(window, cx);
        }
        self.sync_browser(cx);
        self.sync_browser_visibility(cx);
        cx.notify();
    }

    fn ensure_browser(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.browser.is_some() {
            return;
        }
        let view = cx.new(|cx| BrowserView::new(window, cx));
        let subscription = cx.subscribe_in(
            &view,
            window,
            |this, _, event: &BrowserEvent, window, cx| {
                match event {
                    BrowserEvent::Close => {
                        this.browser_open = false;
                        this.sync_browser_visibility(cx);
                    }
                    BrowserEvent::Navigated(url) => {
                        let dir = this.terminal_dir();
                        let auto = this.browser_auto_url(cx);
                        if auto
                            .as_deref()
                            .is_some_and(|auto| tempa_engine::same_page(auto, url))
                        {
                            this.browser_urls.remove(&dir);
                        } else {
                            this.browser_urls.insert(dir, url.clone());
                        }
                    }
                    BrowserEvent::SendToChat(text) => this.append_to_composer(text, window, cx),
                    BrowserEvent::Home => {
                        let dir = this.terminal_dir();
                        this.browser_urls.remove(&dir);
                        this.sync_browser(cx);
                    }
                }
                cx.notify();
            },
        );
        self.browser = Some((view, subscription));
    }

    /// Adds `text` to the end of the composer, on its own paragraph, and
    /// focuses it so the user can edit before sending.
    fn append_to_composer(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.composer.read(cx).value().to_string();
        let joined = if current.trim().is_empty() {
            text.to_owned()
        } else {
            format!("{}\n\n{text}", current.trim_end())
        };
        self.panel = Panel::Chat;
        self.composer.update(cx, |state, cx| {
            state.set_value(joined, window, cx);
            state.focus(window, cx);
        });
    }

    /// The worktree's own app: the address its Run tab printed, else
    /// `previewUrl` from `tempa.json`, else its `TEMPA_PORT`.
    fn browser_auto_url(&self, _cx: &App) -> Option<String> {
        let dir = self.terminal_dir();
        if let Some(url) = self.browser_run_urls.get(&dir) {
            return Some(url.clone());
        }
        let scripts = self.open.as_ref()?.scripts.as_ref()?;
        scripts
            .preview_url
            .clone()
            .or_else(|| tempa_engine::default_preview_url(&scripts.env))
    }

    /// Points the pane at the open worktree's page: the one the user chose
    /// there, else its own app.
    pub(super) fn sync_browser(&mut self, cx: &mut Context<Self>) {
        if !self.browser_open {
            return;
        }
        let Some((view, _)) = &self.browser else {
            return;
        };
        let dir = self.terminal_dir();
        let target = self
            .browser_urls
            .get(&dir)
            .cloned()
            .or_else(|| self.browser_auto_url(cx));
        let Some(target) = target else { return };
        if view.read(cx).url() != Some(target.as_str()) {
            view.update(cx, |view, cx| view.navigate(target, cx));
        }
    }

    /// The native page draws above everything in its bounds, so it is hidden
    /// while the pane is closed or the command palette or onboarding is up.
    pub(super) fn sync_browser_visibility(&mut self, cx: &mut Context<Self>) {
        let shown = self.browser_open && self.palette.is_none() && self.panel != Panel::Onboarding;
        if let Some((view, _)) = &self.browser {
            view.update(cx, |view, cx| view.set_shown(shown, cx));
        }
    }

    /// Remembers that Run was just started in `dir`, so the pane opens once
    /// the script prints its address.
    pub(super) fn browser_run_started(&mut self, dir: PathBuf) {
        self.browser_run_urls.remove(&dir);
        self.browser_open_on_url.insert(dir);
    }

    /// Looks at the Run tab once a second for the address of a dev server.
    pub(super) fn start_browser_watch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(WATCH_INTERVAL).await;
                let alive = this.update_in(cx, |this, window, cx| this.watch_run_tab(window, cx));
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn watch_run_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.open.is_none() {
            return;
        }
        let dir = self.terminal_dir();
        let wants_url = self.browser_open || self.browser_open_on_url.contains(&dir);
        if wants_url
            && let Some(view) = self.run_tab(cx)
            && view.read(cx).is_alive()
            && let Some(url) = tempa_engine::find_local_url(&view.read(cx).screen_text())
            && self.browser_run_urls.get(&dir) != Some(&url)
        {
            self.browser_run_urls.insert(dir.clone(), url);
            if self.browser_open_on_url.remove(&dir) && !self.browser_open {
                self.show_browser(window, cx);
                return;
            }
            cx.notify();
        }
        self.sync_browser(cx);
    }
}
