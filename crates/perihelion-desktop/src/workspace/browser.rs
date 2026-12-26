//! The browser pane beside the chat. By default it shows the open
//! worktree's running app: the address the Run script prints, else
//! `previewUrl` from `perihelion.json`, else `http://localhost:$PERIHELION_PORT`. An
//! address the user types or a link they follow is kept per worktree until
//! they press the pane's Play button again.

use super::*;
use crate::browser_view::{BrowserEvent, BrowserView};
use crate::links::LinkOpener;
use gpui_kit::component::WindowExt as _;

/// How often the pane looks at the Run tab for a dev server address.
const WATCH_INTERVAL: Duration = Duration::from_secs(1);

impl Workspace {
    pub(super) fn toggle_browser(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_surface(Surface::Browser, window, cx);
    }

    /// Opens the pane (if closed) on the worktree's own app.
    pub(super) fn show_browser(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_surface(Surface::Browser, window, cx);
    }

    pub(super) fn ensure_browser(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.browser.is_some() {
            return;
        }
        let view = cx.new(|cx| BrowserView::new(window, cx));
        view.update(cx, |view, cx| view.apply_settings(&self.settings, cx));
        #[cfg(target_os = "macos")]
        view.update(cx, |view, _| {
            view.set_recording_folder(self.data_dir.join("screenshots"))
        });
        let subscription = cx.subscribe_in(
            &view,
            window,
            |this, _, event: &BrowserEvent, window, cx| {
                match event {
                    BrowserEvent::Close => this.close_surface(Surface::Browser, window, cx),
                    BrowserEvent::Navigated(url) => {
                        let dir = this.terminal_dir();
                        let auto = this.browser_auto_url(cx);
                        if auto
                            .as_deref()
                            .is_some_and(|auto| perihelion_engine::same_page(auto, url))
                        {
                            this.browser_urls.remove(&dir);
                        } else {
                            this.browser_urls.insert(dir, url.clone());
                        }
                    }
                    BrowserEvent::SendToChat(text) => this.append_to_composer(text, window, cx),
                    // Only an agent's tab changes hands.
                    BrowserEvent::ControlChanged => {}
                    BrowserEvent::Refused(reason) => this.notice = Some(reason.clone().into()),
                    #[cfg(target_os = "macos")]
                    BrowserEvent::Failed(message) => this.notice = Some((*message).into()),
                    #[cfg(target_os = "macos")]
                    BrowserEvent::InsertElementContext {
                        thread,
                        origin,
                        text,
                    } => {
                        if this.surface() == Some(Surface::Browser)
                            && this.local_preview_scope(cx).is_some_and(|scope| {
                                scope.thread == *thread && scope.origin == *origin
                            })
                        {
                            this.append_to_composer(text, window, cx);
                        }
                    }
                    #[cfg(target_os = "macos")]
                    BrowserEvent::Annotation {
                        thread,
                        origin,
                        png,
                        text,
                    } => {
                        if this.surface() == Some(Surface::Browser)
                            && this.local_preview_scope(cx).is_some_and(|scope| {
                                scope.thread == *thread && scope.origin == *origin
                            })
                        {
                            this.attach_annotation(
                                thread.clone(),
                                png.clone(),
                                text.clone(),
                                window,
                                cx,
                            );
                        }
                    }
                    #[cfg(target_os = "macos")]
                    BrowserEvent::RecordingStarted(written) => {
                        this.recording_started(written.clone(), cx);
                    }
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

    /// Where a clicked chat or terminal link goes.
    pub(super) fn open_link(
        &mut self,
        url: &str,
        default_browser: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.open_file_link(url, window, cx) {
            return;
        }
        if !default_browser && self.open_forge_link(url, window, cx) {
            return;
        }
        self.open_web_link(url, default_browser, window, cx);
    }

    pub(super) fn open_web_link(
        &mut self,
        url: &str,
        default_browser: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The embedded browser exists on macOS only, and belongs to a thread.
        if cfg!(target_os = "macos")
            && self.open.is_some()
            && perihelion_engine::link_opens_in_app(
                url,
                default_browser,
                self.settings.browser_link_target,
            )
        {
            self.open_in_app_browser(url, window, cx);
        } else if let Err(reason) = crate::links::open_url(url, cx) {
            self.notice = Some(reason.into());
            cx.notify();
        }
    }

    /// Shows `url` in the embedded browser, whatever "Open links in" says.
    pub(super) fn open_in_app_browser(
        &mut self,
        url: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.browser_urls
            .insert(self.terminal_dir(), url.to_owned());
        self.show_browser(window, cx);
        self.sync_browser(cx);
    }

    /// [`Self::open_link`] for chat Markdown and terminals to call on click.
    pub(super) fn link_opener(cx: &mut Context<Self>) -> LinkOpener {
        let this = cx.weak_entity();
        std::sync::Arc::new(move |url, default_browser, window, cx| {
            let opened = this.update(cx, |this, cx| {
                this.open_link(url, default_browser, window, cx);
            });
            if opened.is_err() {
                // No window left to say why.
                let _ = crate::links::open_url(url, cx);
            }
        })
    }

    /// Saves an annotated region beside the device screenshots and adds it,
    /// with its note, to the draft of the thread it was drawn for.
    #[cfg(target_os = "macos")]
    fn attach_annotation(
        &mut self,
        thread: ThreadId,
        png: Vec<u8>,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dir = self.data_dir.join("screenshots");
        let path = dir.join(format!("annotation-{}.png", perihelion_core::now_ms()));
        cx.spawn_in(window, async move |this, cx| {
            let file = path.clone();
            let written = cx
                .background_spawn(async move {
                    std::fs::create_dir_all(&dir)?;
                    std::fs::write(&file, png)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.open.as_ref().map(|open| &open.thread.id) != Some(&thread) {
                    return;
                }
                match written {
                    Ok(()) => {
                        let shown = attachment_label(&path, &this.terminal_dir());
                        this.attached_files.push(shown);
                        this.append_to_composer(&text, window, cx);
                    }
                    Err(error) => this.fail_and_keep("Couldn't save the annotation", error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Adds `text` to the end of the composer, on its own paragraph, and
    /// focuses it so the user can edit before sending.
    pub(super) fn append_to_composer(
        &mut self,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = self.composer.read(cx).value().to_string();
        let joined = if current.trim().is_empty() {
            text.to_owned()
        } else {
            format!("{}\n\n{text}", current.trim_end())
        };
        self.panel = Panel::Chat;
        self.uncover_chat(window, cx);
        self.write_draft_text(joined, window, cx);
        self.composer
            .update(cx, |state, cx| state.focus(window, cx));
        self.schedule_composer_draft_save(cx);
    }

    /// The worktree's own app: the address its Run tab printed, else
    /// `previewUrl` from `perihelion.json`, else its `PERIHELION_PORT`.
    fn browser_auto_url(&self, _cx: &App) -> Option<String> {
        let dir = self.terminal_dir();
        if let Some(url) = self.browser_run_urls.get(&dir) {
            return Some(url.clone());
        }
        let scripts = self.open.as_ref()?.scripts.as_ref()?;
        scripts
            .preview_url
            .clone()
            .or_else(|| perihelion_engine::default_preview_url(&scripts.env))
    }

    #[cfg(target_os = "macos")]
    fn local_preview_scope(&self, cx: &App) -> Option<crate::browser_view::PreviewScope> {
        let open = self.open.as_ref()?;
        let address = self.browser_auto_url(cx)?;
        let origin = crate::browser_view::element_context::origin(&address)?;
        Some(crate::browser_view::PreviewScope {
            project: open.project.id.clone(),
            thread: open.thread.id.clone(),
            worktree: open.workdir.clone(),
            origin,
        })
    }

    /// The open worktree's page: the one the user chose there, else its own app.
    pub(super) fn browser_target(&self, cx: &App) -> Option<String> {
        self.browser_urls
            .get(&self.terminal_dir())
            .cloned()
            .or_else(|| self.browser_auto_url(cx))
    }

    /// Points the pane at the open worktree's page.
    pub(super) fn sync_browser(&mut self, cx: &mut Context<Self>) {
        if self.surface() != Some(Surface::Browser) && !self.pane_floats() {
            return;
        }
        let Some((view, _)) = &self.browser else {
            return;
        };
        #[cfg(target_os = "macos")]
        {
            let scope = self.local_preview_scope(cx);
            view.update(cx, |view, cx| view.set_preview_scope(scope, cx));
        }
        let Some(target) = self.browser_target(cx) else {
            return;
        };
        if view.read(cx).url() != Some(target.as_str()) {
            view.update(cx, |view, cx| view.navigate(target, cx));
        }
    }

    /// Whether something of ours lies over the chat or the panel. A new overlay
    /// is added here.
    pub(super) fn overlay_open(&self) -> bool {
        self.panel == Panel::Settings
            || self.palette.is_some()
            || self.recent.lists()
            || self.link_menu.is_some()
            || self.right.covers_browser()
            || self.popup_open == Some(true)
            || self.visuals.full.is_some()
            || self.toasts.over_page
    }

    /// Looks for an open popover, menu, list or dialog, once before each frame.
    pub(super) fn note_popups(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Asked before any frame was drawn, the focus has no contexts to list.
        let drawn = self.popup_open.is_some();
        self.popup_open = Some(
            gpui_kit::base::GlobalState::is_in_deferred_context(cx)
            || window.has_active_dialog(cx)
            || window.has_active_sheet(cx)
            // A context menu registers nowhere but takes the keyboard.
            || drawn
                && window
                    .context_stack()
                    .iter()
                    .any(|context| context.contains("PopupMenu"))
            || self.composer_menu_open(window)
            || self.suggestion_trigger(cx).is_some()
            || self.reference_picker.is_some()
            || self.branch_bar_open
            || self.delegate_bar_open
            || self.compare_bar_open,
        );
    }

    /// The native views (the browser's page, device screens) draw above all of
    /// GPUI, so each asks here before it draws.
    pub(super) fn native_views_covered(&self) -> bool {
        self.panel != Panel::Chat || self.overlay_open()
    }

    /// The native page draws above everything in its bounds, so it is hidden
    /// while the pane is closed or [`Self::native_views_covered`].
    pub(super) fn sync_browser_visibility(&mut self, cx: &mut Context<Self>) {
        self.sync_device_visibility(cx);
        self.sync_agent_browser_visibility(cx);
        let shown = match self.pane_floats() {
            true => !self.float_covered(),
            false => self.surface() == Some(Surface::Browser) && !self.native_views_covered(),
        };
        if let Some((view, _)) = &self.browser {
            #[cfg(target_os = "macos")]
            let scope = self.local_preview_scope(cx);
            #[cfg(target_os = "macos")]
            let full = self.open.as_ref().and_then(|open| {
                self.full_pane_for(Surface::Browser, &open.thread.id, self.pane_floats())
            });
            view.update(cx, |view, cx| {
                view.apply_settings(&self.settings, cx);
                #[cfg(target_os = "macos")]
                view.follow_screen(full, cx);
                #[cfg(target_os = "macos")]
                view.set_preview_scope(scope, cx);
                view.set_shown(shown, cx);
            });
        }
    }

    /// The chat, when `surface` of it is the pane the panel shows in full. Menus and popups
    /// that pass over it for a moment do not count.
    #[cfg(target_os = "macos")]
    pub(super) fn full_pane_for(
        &self,
        surface: Surface,
        chat: &ThreadId,
        floated: bool,
    ) -> Option<ThreadId> {
        let open = self
            .open
            .as_ref()
            .is_some_and(|open| &open.thread.id == chat);
        let in_full = open
            && !floated
            && self.panel == Panel::Chat
            && self.visuals.full.is_none()
            && self.surface() == Some(surface);
        in_full.then(|| chat.clone())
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
        let browser_active = self.surface() == Some(Surface::Browser);
        let wants_url = browser_active || self.browser_open_on_url.contains(&dir);
        if wants_url
            && let Some(view) = self.run_tab(cx)
            && view.read(cx).is_alive()
            && let Some(url) = perihelion_engine::find_local_url(&view.read(cx).screen_text())
            && self.browser_run_urls.get(&dir) != Some(&url)
        {
            self.browser_run_urls.insert(dir.clone(), url);
            if self.browser_open_on_url.remove(&dir) && !browser_active {
                self.show_browser(window, cx);
                return;
            }
            cx.notify();
        }
        self.sync_browser(cx);
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use gpui_kit::{TestAppContext, base::Root, size};

    #[gpui_kit::test]
    fn a_link_hands_only_web_and_mail_addresses_to_the_system(cx: &mut TestAppContext) {
        use super::super::shortcuts::tests::window_with_chats;
        let (owner, window, _ids, _dirs) = window_with_chats(cx, &["One"]);
        for url in [
            "file:///Applications/Calculator.app/",
            "FILE:///tmp/evil.command",
            "file://LOCALHOST/tmp/evil.command",
            "file:/tmp/evil.command",
            "/tmp/evil.app/",
        ] {
            cx.update_window(window, |_, window, app| {
                owner.update(app, |view, cx| {
                    view.notice = None;
                    view.open_link(url, true, window, cx);
                    assert!(view.notice.is_some(), "{url} says why");
                });
            })
            .unwrap();
            assert_eq!(cx.opened_url(), None, "{url}");
        }
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                view.open_link("HTTPS://example.com", true, window, cx)
            });
        })
        .unwrap();
        assert_eq!(cx.opened_url().as_deref(), Some("HTTPS://example.com"));
    }

    #[gpui_kit::test]
    fn element_context_inserts_only_into_the_reviewed_thread_without_sending(
        cx: &mut TestAppContext,
    ) {
        let data = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let project = engine.add_project(repo.path()).unwrap();
        let [first, second] = ["First thread", "Second thread"].map(|name| {
            engine
                .create_thread(&project.id, name, Isolation::ProjectRoot)
                .unwrap()
                .id
        });
        // A cached catalog keeps the test from opening a real provider session.
        for agent in engine.workspace_agents() {
            engine
                .store()
                .set_setting(
                    &format!("model_cache_v2:catalog:{}", agent.provider_scope()),
                    &serde_json::to_string(&SessionConfig::default()).unwrap(),
                )
                .unwrap();
        }
        cx.update(gpui_kit::init);
        let mut workspace = None;
        let frame = cx.open_window(size(px(1200.), px(780.)), |window, cx| {
            let view = cx.new(|cx| Workspace::new(engine, data.path().into(), window, cx));
            workspace = Some(view.clone());
            Root::new(view, window, cx)
        });
        cx.run_until_parked();
        let workspace = workspace.unwrap();
        let origin = "http://127.0.0.1:43821";
        let text = "Local preview element. CSS selector: `:root:nth-child(1)`";
        let event = |thread: &ThreadId, origin: &str| BrowserEvent::InsertElementContext {
            thread: thread.clone(),
            origin: origin.into(),
            text: text.into(),
        };
        cx.update_window(frame.into(), |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.open_thread(&first, window, cx);
                let dir = workspace.terminal_dir();
                workspace.browser_run_urls.insert(dir, origin.into());
                workspace.show_browser(window, cx);
                workspace.composer.update(cx, |state, cx| {
                    state.set_value("Existing text", window, cx);
                });
                let (browser, _) = workspace.browser.as_ref().unwrap();
                browser.update(cx, |_, cx| cx.emit(event(&first, "http://127.0.0.1:43822")));
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, _, cx| {
            let view = workspace.read(cx);
            assert_eq!(view.current_draft(cx).text, "Existing text");
            let browser = view.browser.as_ref().unwrap().0.clone();
            browser.update(cx, |_, cx| cx.emit(event(&first, origin)));
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                assert_eq!(
                    workspace.current_draft(cx).text,
                    format!("Existing text\n\n{text}")
                );
                assert!(workspace.live.is_empty());
                assert!(workspace.preparing.is_empty());
                assert!(workspace.open.as_ref().unwrap().items.is_empty());
                workspace.open_thread(&second, window, cx);
                let (browser, _) = workspace.browser.as_ref().unwrap();
                browser.update(cx, |_, cx| cx.emit(event(&first, origin)));
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, _, cx| {
            let view = workspace.read(cx);
            assert!(view.current_draft(cx).is_empty());
            assert!(view.live.is_empty());
        })
        .unwrap();

        // An annotated region is saved and attached, for its own thread only.
        let annotation = |thread: &ThreadId| BrowserEvent::Annotation {
            thread: thread.clone(),
            origin: origin.into(),
            png: b"picture".to_vec(),
            text: "Annotated region".into(),
        };
        cx.update_window(frame.into(), |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                // The second thread is open: the first one's picture is dropped.
                workspace.show_browser(window, cx);
                let dir = workspace.terminal_dir();
                workspace.browser_run_urls.insert(dir, origin.into());
                let (browser, _) = workspace.browser.as_ref().unwrap();
                browser.update(cx, |_, cx| cx.emit(annotation(&first)));
                browser.update(cx, |_, cx| cx.emit(annotation(&second)));
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, _, cx| {
            let view = workspace.read(cx);
            assert_eq!(view.current_draft(cx).text, "Annotated region");
            let [file] = &view.attached_files[..] else {
                panic!("one attachment, got {:?}", view.attached_files);
            };
            assert_eq!(std::fs::read(file).unwrap(), b"picture");
        })
        .unwrap();

        // A failed capture is said to the user, not written into the prompt.
        cx.update_window(frame.into(), |_, _, cx| {
            let browser = workspace.read(cx).browser.as_ref().unwrap().0.clone();
            browser.update(cx, |_, cx| cx.emit(BrowserEvent::Failed("No capture")));
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(frame.into(), |_, _, cx| {
            let view = workspace.read(cx);
            assert_eq!(view.notice.as_deref(), Some("No capture"));
            assert_eq!(view.current_draft(cx).text, "Annotated region");
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_link_opens_in_the_pane_only_when_the_setting_says_so(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        let project = engine.add_project(repo.path()).unwrap();
        let thread = engine
            .create_thread(&project.id, "Links", Isolation::ProjectRoot)
            .unwrap()
            .id;
        for agent in engine.workspace_agents() {
            engine
                .store()
                .set_setting(
                    &format!("model_cache_v2:catalog:{}", agent.provider_scope()),
                    &serde_json::to_string(&SessionConfig::default()).unwrap(),
                )
                .unwrap();
        }
        cx.update(gpui_kit::init);
        let mut workspace = None;
        let frame = cx.open_window(size(px(1200.), px(780.)), |window, cx| {
            let view = cx.new(|cx| Workspace::new(engine, data.path().into(), window, cx));
            workspace = Some(view.clone());
            Root::new(view, window, cx)
        });
        cx.run_until_parked();
        let workspace = workspace.unwrap();
        let url = "http://127.0.0.1:43821/page";
        cx.update_window(frame.into(), |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.open_thread(&thread, window, cx);
                // The default is the default browser.
                workspace.open_link(url, false, window, cx);
                assert_ne!(workspace.surface(), Some(Surface::Browser));
                workspace.settings.browser_link_target = perihelion_engine::BrowserLinkTarget::App;
                workspace.open_link(url, true, window, cx);
                assert_ne!(workspace.surface(), Some(Surface::Browser));
                workspace.open_link(url, false, window, cx);
                assert_eq!(workspace.surface(), Some(Surface::Browser));
                let (browser, _) = workspace.browser.as_ref().unwrap();
                assert_eq!(browser.read(cx).url(), Some(url));
            });
        })
        .unwrap();
        assert_eq!(cx.opened_url().as_deref(), Some(url));
    }
}
