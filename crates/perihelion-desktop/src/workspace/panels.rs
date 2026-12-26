//! Side panels: review, PRs, devices, preview, terminal, explorer, settings, memory.

use super::*;
use crate::writer::Writer;
use perihelion_engine::{ChatWidth, HtmlPreviewWidth};

impl Workspace {
    pub(super) fn open_review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_surface(Surface::Diff, window, cx);
    }

    /// The changes, read again.
    pub(super) fn ensure_review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((review, _)) = &self.review {
            return review.update(cx, |view, cx| view.refresh(cx));
        }
        let Some(open) = &self.open else { return };
        let workdir = open.workdir.clone();
        // A view with unsaved text, a commit message or a git step is kept and shown again.
        self.reviews
            .retain(|(_, view)| view.read(cx).holds_state(cx));
        let kept = self.reviews.iter().find(|(dir, _)| *dir == workdir);
        let review = match kept {
            Some((_, view)) => {
                view.update(cx, |review, cx| review.refresh(cx));
                view.clone()
            }
            None => {
                let view = cx.new(|cx| ReviewView::new(workdir.clone(), window, cx));
                let mode = diff_mode_for(self.settings.default_diff_layout);
                view.update(cx, |review, cx| {
                    review.set_view(self.settings.diff_view, cx);
                    review.set_diff_mode(mode, cx);
                    review.set_diff_options(
                        self.settings.diff_ignore_whitespace,
                        self.settings.diff_files_collapsed,
                        cx,
                    );
                });
                self.reviews.push((workdir, view.clone()));
                view
            }
        };
        let repositories = self.review_repositories();
        review.update(cx, |review, cx| {
            review.set_thread(open.thread.id.as_str(), cx);
            review.set_repositories(repositories, cx);
            review.set_pending_comments(self.review_comments.clone(), self.diff_box.clone(), cx);
            review.set_git_actions(self.settings.show_git_actions, cx);
            review.set_writer(Writer::new(&self.engine, &open.thread.id), window, cx);
        });
        let subscription = cx.subscribe_in(
            &review,
            window,
            |this, _, event: &ReviewEvent, window, cx| {
                match event {
                    ReviewEvent::OpenFile(path) => this.open_file(path, window, cx),
                    // Only what was picked: the rest may have been changed elsewhere since.
                    &ReviewEvent::ViewChanged(change) => this.edit_settings(
                        |settings| match change {
                            ViewChange::Scope(scope) => settings.diff_view.scope = scope,
                            ViewChange::FileTree(shown) => settings.diff_view.file_tree = shown,
                            ViewChange::HideTests(hidden) => settings.diff_view.hide_tests = hidden,
                            ViewChange::Layout(mode) => {
                                settings.default_diff_layout = match mode {
                                    DiffMode::Split => DiffLayout::Split,
                                    _ => DiffLayout::Unified,
                                }
                            }
                        },
                        cx,
                    ),
                    ReviewEvent::ChangesReverted => this.refresh_side_data(cx),
                    ReviewEvent::ShowCandidate(thread_id) => {
                        this.show_candidate(&thread_id.clone(), window, cx);
                    }
                    ReviewEvent::PickCandidate {
                        comparison_id,
                        thread_id,
                    } => {
                        let (comparison_id, thread_id) = (comparison_id.clone(), thread_id.clone());
                        this.pick_candidate(&comparison_id, &thread_id, window, cx);
                    }
                    &ReviewEvent::ShowGitActions(shown) => {
                        this.show_git_actions(shown, cx);
                    }
                }
                cx.notify();
            },
        );
        self.review = Some((review, subscription));
        self.refresh_compare_strip(cx);
    }

    /// Appends `text` to what is typed in the chat's composer and focuses it. Nothing is sent.
    pub(super) fn add_to_composer(
        &mut self,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.uncover_chat(window, cx);
        let current = self.composer.read(cx).value().to_string();
        let text = if current.trim().is_empty() {
            text.to_string()
        } else {
            format!("{current}\n\n{text}")
        };
        self.write_draft_text(text, window, cx);
        self.composer
            .update(cx, |state, cx| state.focus(window, cx));
    }

    /// Toggles the page with the pull requests of every project.
    pub(super) fn open_prs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_list_page(PageKind::PullRequests, window, cx);
    }

    /// Toggles the page with the issues of every project.
    pub(super) fn open_issues(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_list_page(PageKind::Issues, window, cx);
    }

    /// The panel beside the chat, read again.
    pub(super) fn ensure_prs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let layout = PrLayout::Panel;
        if let Some((view, _)) = &self.pr_view {
            return view.update(cx, |view, cx| {
                view.set_layout(layout, cx);
                view.refresh(cx);
            });
        }
        let Some(open) = &self.open else { return };
        let workdir = open.workdir.clone();
        let auto_fix = self.auto_fix_state();
        let auto_send = self.auto_send_state();
        let ship = self.ship_status();
        self.pull_requests
            .retain(|(_, view)| view.read(cx).holds_state(cx));
        let view = match self.pull_requests.iter().find(|(dir, _)| *dir == workdir) {
            Some((_, view)) => {
                view.update(cx, |view, cx| {
                    view.set_layout(layout, cx);
                    view.refresh(cx);
                });
                view.clone()
            }
            None => {
                let engine = self.engine.clone();
                let view = cx.new(|cx| PrView::new(engine, workdir.clone(), layout, window, cx));
                self.pull_requests.push((workdir, view.clone()));
                view
            }
        };
        view.update(cx, |view, cx| {
            view.set_auto_fix(auto_fix, cx);
            view.set_auto_send(auto_send, cx);
            view.set_ship(ship, cx);
            view.set_writer(Writer::new(&self.engine, &open.thread.id), cx);
            view.set_project(open.project.id.clone());
        });
        let subscription =
            cx.subscribe_in(&view, window, |this, _, event: &PrViewEvent, window, cx| {
                match event {
                    PrViewEvent::Close => this.close_surface(Surface::PullRequest, window, cx),
                    PrViewEvent::CheckedOut(_) => {
                        this.reload_open_thread();
                        this.refresh_side_data(cx);
                    }
                    PrViewEvent::SetAutoFix(enabled) => this.set_auto_fix(*enabled, cx),
                    PrViewEvent::FixChecks => this.fix_checks_now(window, cx),
                    PrViewEvent::SetAutoSendReview(enabled) => this.set_auto_send(*enabled, cx),
                    PrViewEvent::SendReview => this.send_review_now(window, cx),
                    PrViewEvent::UpdateBranch => this.update_from_base(window, cx),
                    PrViewEvent::Ship(true) => this.confirm_ship(window, cx),
                    PrViewEvent::Ship(false) => this.stop_shipping(cx),
                    PrViewEvent::StartFromIssue(issue) => {
                        this.start_from_issue(issue.clone(), window, cx)
                    }
                    PrViewEvent::StartFromTrackerIssue { account, key } => {
                        this.start_from_tracker_issue(account.clone(), key.clone(), window, cx)
                    }
                    PrViewEvent::AddToChat(text) => this.add_to_composer(text, window, cx),
                    PrViewEvent::OpenPage if this.panel != Panel::Prs => this.open_prs(window, cx),
                    PrViewEvent::OpenPage | PrViewEvent::IssueFiled(_) => {}
                    PrViewEvent::Changed(_) | PrViewEvent::IssuesChanged => {
                        this.refresh_side_data(cx)
                    }
                    PrViewEvent::LinkToThread { url, title } => {
                        if let Some(id) = this.open.as_ref().map(|open| open.thread.id.clone()) {
                            this.link_item(id, url.clone(), title.clone(), cx);
                        }
                    }
                }
                cx.notify();
            });
        self.pr_view = Some((view, subscription));
    }

    /// Where the terminal for the current screen runs.
    pub(super) fn terminal_dir(&self) -> PathBuf {
        self.open
            .as_ref()
            .map(|open| open.workdir.clone())
            .unwrap_or_else(|| self.data_dir.clone())
    }

    /// Makes sure the current directory has at least one shell.
    pub(super) fn ensure_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let cwd = self.terminal_dir();
        if self
            .terminals
            .get(&cwd)
            .is_some_and(|tabs| !tabs.is_empty())
        {
            return;
        }
        self.push_terminal(cwd, window, cx);
    }

    pub(super) fn push_terminal(
        &mut self,
        cwd: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.held_by_cleanup(&cwd, cx) {
            return;
        }
        let mut env = self.shell_env_for(&cwd);
        let shell = match self.open.as_ref().filter(|open| open.workdir == cwd) {
            Some(open) => match self.engine.project_defaults(&open.project.id) {
                Ok(defaults) => defaults.shell,
                Err(error) => {
                    self.fail("Couldn't read project terminal defaults", error);
                    cx.notify();
                    return;
                }
            },
            None => None,
        };
        if shell.is_some_and(|shell| !shell.available()) {
            self.notice = Some(
                "The project's shell is unavailable. Choose another in Project defaults.".into(),
            );
            cx.notify();
            return;
        }
        // The project's choice wins over the app-wide "Terminal shell".
        let program = shell
            .map(|shell| shell.executable().to_string())
            .or_else(|| {
                let environment = std::env::var("PERIHELION_TERMINAL_SHELL").ok();
                let path = self.settings.new_terminal_shell(environment.as_deref())?;
                Some(path.to_string_lossy().into_owned())
            });
        if let Some(program) = &program {
            env.retain(|(name, _)| name != "SHELL");
            env.push(("SHELL".into(), program.clone()));
        }
        let view = cx.new(|cx| match &program {
            Some(program) => TerminalView::with_command_env(
                cwd.clone(),
                program,
                // PowerShell and cmd do not take a login flag.
                if cfg!(windows) { &[] } else { &["-l"] },
                env,
                Vec::new(),
                window,
                cx,
            ),
            None => TerminalView::with_env(cwd.clone(), env, window, cx),
        });
        let open = Workspace::link_opener(cx);
        view.update(cx, |view, _| view.set_link_opener(open));
        let tabs = self.terminals.entry(cwd.clone()).or_default();
        tabs.push(view);
        self.active_terminal.insert(cwd, tabs.len() - 1);
    }

    /// The shell tab on screen for the current directory.
    pub(super) fn active_terminal_view(&self) -> Option<&Entity<TerminalView>> {
        let cwd = self.terminal_dir();
        let tabs = self.terminals.get(&cwd)?;
        let ix = self.active_terminal.get(&cwd).copied().unwrap_or(0);
        tabs.get(ix.min(tabs.len().checked_sub(1)?))
    }

    /// Puts the active shell's recent output into the composer, so the agent
    /// sees the error or log without copy and paste.
    pub(super) fn terminal_to_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.open.is_none() {
            self.notice = Some("Open a thread to send terminal output to it.".into());
            cx.notify();
            return;
        }
        let Some(view) = self.active_terminal_view() else {
            return;
        };
        let ix = self
            .active_terminal
            .get(&self.terminal_dir())
            .copied()
            .unwrap_or(0);
        let view = view.read(cx);
        let output = view.recent_text(TERMINAL_EXCERPT_LINES);
        let label = view
            .label()
            .map(|label| label.to_string())
            .unwrap_or_else(|| format!("Shell {}", ix + 1));
        if output.trim().is_empty() {
            self.notice = Some("That shell has no output yet.".into());
            cx.notify();
            return;
        }
        let current = self.composer.read(cx).value().trim_end().to_string();
        let gap = if current.is_empty() { "" } else { "\n\n" };
        let value = format!("{current}{gap}{}", terminal_excerpt(&output, &label));
        self.uncover_chat(window, cx);
        self.write_draft_text(value, window, cx);
        self.composer
            .update(cx, |state, cx| state.focus(window, cx));
        self.schedule_composer_draft_save(cx);
        cx.notify();
    }

    pub(super) fn focus_terminal(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(terminal) = self.active_terminal_view() {
            terminal.read(cx).focus_handle().focus(window, cx);
        }
    }

    pub(super) fn toggle_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The lists have no terminal, as in T3 Code.
        if self.page_panel().is_some() {
            return;
        }
        if self.terminal_open && !self.chat_covered(window) {
            self.terminal_open = false;
            self.focus_content(window, cx);
        } else {
            // The shells move here from the right panel.
            self.close_surface(Surface::Terminal, window, cx);
            self.show_terminal(window, cx);
        }
        cx.notify();
    }

    /// Shows the shells: in the right panel while they are there, else in the
    /// drawer under the chat.
    pub(super) fn show_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.terminal_open = self.surface() != Some(Surface::Terminal);
        if self.terminal_open {
            self.close_surface(Surface::Terminal, window, cx);
            self.uncover_chat(window, cx);
        }
        self.ensure_terminal(window, cx);
        self.focus_terminal(window, cx);
        cx.notify();
    }

    pub(super) fn add_terminal_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let cwd = self.terminal_dir();
        self.push_terminal(cwd, window, cx);
        self.focus_terminal(window, cx);
        cx.notify();
    }

    pub(super) fn select_terminal_tab(
        &mut self,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cwd = self.terminal_dir();
        self.active_terminal.insert(cwd, ix);
        self.focus_terminal(window, cx);
        cx.notify();
    }

    /// Shows the shell tab `step` places from the active one, wrapping around.
    pub(super) fn cycle_terminal_tab(
        &mut self,
        step: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cwd = self.terminal_dir();
        let Some(count) = self.terminals.get(&cwd).map(Vec::len).filter(|&n| n > 1) else {
            return;
        };
        let ix = self.active_terminal.get(&cwd).copied().unwrap_or(0);
        let next = (ix.min(count - 1) as isize + step).rem_euclid(count as isize) as usize;
        self.select_terminal_tab(next, window, cx);
    }

    /// Closes shell tab `ix`, asking first while its shell runs, when the settings say so.
    pub(super) fn ask_close_terminal(
        &mut self,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dir = self.terminal_dir();
        let Some(shell) = self.terminals.get(&dir).and_then(|tabs| tabs.get(ix)) else {
            return;
        };
        if !self.settings.confirm_terminal_close || !shell.read(cx).is_alive() {
            return self.close_terminal_tab(ix, window, cx);
        }
        let (label, shell) = (self.terminal_label(ix, shell, cx), shell.entity_id());
        let owner = cx.entity().downgrade();
        crate::dialogs::alert(window, cx, move |alert, _, _| {
            let owner = owner.clone();
            alert
                .title(format!("Close terminal “{label}”?"))
                .description("This stops the running process and clears its history.")
                .confirm()
                .ok_text("Close terminal")
                .ok_variant(ButtonVariant::Danger)
                .on_ok(move |_, window, cx| {
                    let _ = owner.update(cx, |this, cx| {
                        // The tabs and the chat may have changed under the question.
                        let found = this.terminals.iter().find_map(|(dir, tabs)| {
                            let ix = tabs.iter().position(|tab| tab.entity_id() == shell)?;
                            Some((dir.clone(), ix))
                        });
                        if let Some((dir, ix)) = found {
                            this.close_terminal_in(dir, ix, window, cx);
                        }
                    });
                    true
                })
        });
    }

    /// What tab `ix` is called: what runs in it, or its number.
    pub(super) fn terminal_label(
        &self,
        ix: usize,
        shell: &Entity<TerminalView>,
        cx: &App,
    ) -> SharedString {
        let label = shell.read(cx).label();
        label.unwrap_or_else(|| format!("Shell {}", ix + 1).into())
    }

    /// Closes shell tab `ix`; closing the last one hides the terminal.
    pub(super) fn close_terminal_tab(
        &mut self,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_terminal_in(self.terminal_dir(), ix, window, cx);
    }

    /// [`Self::close_terminal_tab`] in folder `cwd`. In another folder than the open chat's
    /// the panels and the focus stay.
    fn close_terminal_in(
        &mut self,
        cwd: PathBuf,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let shown = cwd == self.terminal_dir();
        let Some(tabs) = self.terminals.get_mut(&cwd) else {
            return;
        };
        if ix < tabs.len() {
            tabs.remove(ix);
        }
        if tabs.is_empty() {
            self.terminals.remove(&cwd);
            self.active_terminal.remove(&cwd);
            if shown {
                self.terminal_open = false;
                self.close_surface(Surface::Terminal, window, cx);
                self.focus_content(window, cx);
            }
        } else {
            let last = tabs.len() - 1;
            let active = self.active_terminal.entry(cwd).or_insert(0);
            if ix < *active {
                *active -= 1;
            }
            *active = (*active).min(last);
            if shown {
                self.focus_terminal(window, cx);
            }
        }
        cx.notify();
    }

    pub(super) fn ensure_explorer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((explorer, _)) = &self.file_explorer {
            return explorer.update(cx, |explorer, cx| explorer.refresh(cx));
        }
        let Some(open) = &self.open else { return };
        let (root, changes) = (open.workdir.clone(), open.changes.clone());
        let view = cx.new(|cx| FileExplorerView::new(root, changes, window, cx));
        view.update(cx, |view, cx| {
            view.set_pending_comments(self.review_comments.clone(), self.file_box.clone(), cx);
            view.set_prefs(self.settings.file_view, cx);
        });
        let subscription = cx.subscribe_in(
            &view,
            window,
            |this, _, event: &FileExplorerEvent, window, cx| {
                match event {
                    FileExplorerEvent::Open { rel, kept } => {
                        this.open_file_tab(std::path::Path::new(rel), *kept, window, cx)
                    }
                    FileExplorerEvent::Arrived(rel) => {
                        // A file tab has it on show already; the list gives way to it.
                        if this.surface() == Some(Surface::Files) {
                            this.open_file_tab(std::path::Path::new(rel), false, window, cx)
                        }
                    }
                    FileExplorerEvent::Edited(rel) => this.keep_edited_tab(rel),
                    FileExplorerEvent::Renamed { root, from, to } => {
                        this.rename_file_tabs(root, from, to, window, cx)
                    }
                    FileExplorerEvent::MentionFile(path) => {
                        this.mention_file(path, window, cx);
                        this.uncover_chat(window, cx);
                        this.composer
                            .update(cx, |state, cx| state.focus(window, cx));
                    }
                    FileExplorerEvent::CopyMention(path) => cx
                        .write_to_clipboard(gpui_kit::ClipboardItem::new_string(mention_ref(path))),
                    FileExplorerEvent::OpenInBrowser(path) => {
                        if let Ok(url) = url::Url::from_file_path(path) {
                            this.browser_urls
                                .insert(this.terminal_dir(), url.to_string());
                            this.show_browser(window, cx);
                            this.sync_browser(cx);
                        }
                    }
                    FileExplorerEvent::PrefsChanged(prefs) => {
                        this.edit_settings(|settings| settings.file_view = *prefs, cx)
                    }
                    FileExplorerEvent::FileSaved(root) => {
                        if this.open.as_ref().is_some_and(|open| &open.workdir == root) {
                            this.refresh_side_data(cx);
                            if let Some((review, _)) = &this.review {
                                review.update(cx, |view, cx| view.refresh(cx));
                            }
                        }
                    }
                    FileExplorerEvent::Close => this.close_surface(Surface::Files, window, cx),
                }
                cx.notify();
            },
        );
        self.file_explorer = Some((view, subscription));
    }

    /// Shows the file in the panel's preview tab.
    fn open_file(&mut self, path: &std::path::Path, window: &mut Window, cx: &mut Context<Self>) {
        self.open_file_tab(path, false, window, cx);
        self.focus_file(window, cx);
    }

    pub(super) fn toggle_file_explorer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_surface(Surface::Files, window, cx);
    }

    /// Appends ` @path ` to the composer.
    pub(super) fn mention_file(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.composer.read(cx).value().to_string();
        let gap = if current.is_empty() || current.ends_with(char::is_whitespace) {
            ""
        } else {
            " "
        };
        let text = format!("{current}{gap}{} ", mention_ref(path));
        self.write_draft_text(text, window, cx);
        self.schedule_composer_draft_save(cx);
    }

    /// Replaces the composer's text and leaves the cursor at its end, where
    /// `set_value` alone puts it at the start.
    pub(super) fn write_draft_text(
        &mut self,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let end = text.len();
        self.composer.update(cx, |state, cx| {
            state.set_value(text, window, cx);
            state.set_selected_range(end..end, cx);
        });
    }

    pub(super) fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.panel == Panel::Settings {
            self.close_settings(window, cx);
        } else {
            self.show_settings(false, window, cx);
        }
    }

    /// Goes back to what Settings was opened over.
    pub(super) fn close_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // What stays unsaved is kept with the view, so nothing is asked here.
        self.commit_settings(window, cx);
        self.composer_scopes = composer_scopes(&self.engine, &self.agents);
        self.panel = self.page();
        self.focus_content(window, cx);
        cx.notify();
    }

    /// The page on screen, also while Settings lies over it.
    pub(super) fn page(&self) -> Panel {
        match self.panel {
            Panel::Settings => self.behind_settings,
            page => page,
        }
    }

    pub(super) fn open_provider_setup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // A blocked chat lands on its own provider.
        let blocked = self.blocked_named_scope.clone();
        self.show_settings(true, window, cx);
        if let (Some(scope), Some((view, _))) = (blocked, &self.settings_view) {
            view.update(cx, |view, cx| view.show_provider(&scope, cx));
        }
    }

    pub(super) fn show_settings(
        &mut self,
        providers: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current_project = self.open.as_ref().map(|open| open.project.id.clone());
        self.behind_settings = self.page();
        self.panel = Panel::Settings;
        // Text not saved yet and a running sign-in are still there.
        if let Some((view, _)) = &self.settings_view
            && view.read(cx).unfinished(cx)
        {
            view.clone().update(cx, |view, cx| {
                view.resume(current_project, providers, window, cx);
                view.focus_surface(window, cx);
            });
            self.sync_archived(cx);
            cx.notify();
            return;
        }
        let view = cx.new(|cx| {
            if providers {
                SettingsView::provider_setup(self.engine.clone(), current_project, window, cx)
            } else {
                SettingsView::new(self.engine.clone(), current_project, window, cx)
            }
        });
        let subscription = cx.subscribe_in(
            &view,
            window,
            |this, _, event: &SettingsEvent, window, cx| {
                match event {
                    SettingsEvent::Close => this.close_settings(window, cx),
                    SettingsEvent::UsageAccessChanged => {
                        if let Err(error) = this.sync_usage_access(cx) {
                            this.fail("Couldn't read usage settings", error);
                        }
                    }
                    SettingsEvent::AccountStatusChanged(status) => {
                        this.account_status_changed(status, cx);
                    }
                    SettingsEvent::SettingsChanged(settings) => {
                        this.apply_settings((**settings).clone(), cx)
                    }
                    SettingsEvent::PortableAppearanceChanged(settings) => {
                        this.settings
                            .theme_preset
                            .clone_from(&settings.theme_preset);
                        this.settings.theme_light.clone_from(&settings.theme_light);
                        this.settings.theme_dark.clone_from(&settings.theme_dark);
                        this.settings.dark_mode = settings.dark_mode;
                        this.settings.follow_system_appearance = settings.follow_system_appearance;
                        this.settings.font_size = settings.font_size;
                        this.settings.mono_font_size = settings.mono_font_size;
                        this.settings.message_width = settings.message_width;
                        this.settings.html_preview_width = settings.html_preview_width;
                        this.settings.shared_panel_width = settings.shared_panel_width;
                        this.settings.show_usage_consumed = settings.show_usage_consumed;
                        this.settings.always_reduce_motion = settings.always_reduce_motion;
                        this.settings.default_diff_layout = settings.default_diff_layout;
                        this.transcript_scroll.remeasure();
                    }
                    SettingsEvent::KeybindingsChanged(keys) => {
                        let send = this.settings.send_shortcut;
                        crate::keybindings::install_for(keys, send, cx);
                        this.settings.keybindings.clone_from(keys);
                    }
                    SettingsEvent::ProvidersChanged => this.reload_agents(),
                    SettingsEvent::OpenOnboarding => this.open_onboarding(window, cx),
                    SettingsEvent::RunWorkflow(id) => this.run_workflow(id.clone(), window, cx),
                    SettingsEvent::RunTask(id) => this.run_task_now(id, window, cx),
                    SettingsEvent::OpenThread(id) => this.open_task_thread(id, window, cx),
                    SettingsEvent::CleanUpNow => {
                        this.preview_cleanup(perihelion_engine::CleanupScope::Rules, window, cx)
                    }
                    SettingsEvent::RemoveUnused => {
                        this.preview_cleanup(perihelion_engine::CleanupScope::Unused, window, cx)
                    }
                    SettingsEvent::ReadProcesses => this.read_processes(cx),
                    SettingsEvent::RestoreArchived(id) => this.restore_thread(id, cx),
                    SettingsEvent::DeleteArchived(id) => {
                        this.delete_archived(id.clone(), window, cx)
                    }
                }
                cx.notify();
            },
        );
        view.update(cx, |view, cx| view.focus_surface(window, cx));
        self.settings_view = Some((view, subscription));
        self.sync_archived(cx);
        cx.notify();
    }

    /// Takes `settings` live: the composer, the chat column and the sidebar
    /// read them on every render.
    pub(super) fn apply_settings(&mut self, settings: AppSettings, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        self.note_removed_profiles(&settings, cx);
        self.apply_device_settings(&settings, cx);
        if !settings.desktop_notifications {
            crate::dock_badge::clear(cx);
        }
        let recover_changed =
            self.settings.recover_composer_drafts != settings.recover_composer_drafts;
        if self.settings.keybindings != settings.keybindings
            || self.settings.send_shortcut != settings.send_shortcut
        {
            crate::keybindings::install_for(&settings.keybindings, settings.send_shortcut, cx);
        }
        let plan_changed = self.settings.interaction_mode != settings.interaction_mode;
        let enter_sends = settings.send_shortcut == SendShortcut::Enter;
        self.composer
            .update(cx, |state, cx| state.set_submit_on_enter(enter_sends, cx));
        self.transcript_scroll.remeasure();
        perihelion_engine::set_time_format(settings.time_format);
        let fetched_every = perihelion_engine::Background::of(&self.settings).git_fetch_secs;
        // The caller's copy may predate an answer given on the Usage page.
        let usage = std::mem::take(&mut self.settings.usage);
        self.settings = settings;
        self.settings.usage = usage;
        crate::snapshot::sync(&self.settings.snap_shot, cx);
        if let Some((review, _)) = &self.review {
            let shown = self.settings.show_git_actions;
            review.update(cx, |review, cx| review.set_git_actions(shown, cx));
        }
        self.provider_env_changed(cx);
        // An open chat keeps its own permissions; Settings only sets new chats'.
        self.show_chat_modes();
        if plan_changed {
            self.interaction_mode = self.settings.interaction_mode;
            self.push_mode_to_live();
        }
        if perihelion_engine::Background::of(&self.settings).git_fetch_secs != fetched_every {
            self.start_auto_fetch(true, cx);
        }
        if recover_changed {
            self.flush_composer_draft(cx);
            // Enabling recovery includes text already parked in other chats.
            if self.settings.recover_composer_drafts {
                for (id, draft) in &self.drafts {
                    self.persist_composer_draft(id, draft);
                }
                for id in self.spare_drafts.keys() {
                    self.persist_spare_drafts(id);
                }
            }
        }
    }

    /// Widest the transcript and composer column may grow.
    pub(super) fn chat_max_width(&self) -> Pixels {
        self.column_width(self.settings.message_width.rems())
    }

    /// Widest a page in a reply may grow: never less than the column it is in.
    pub(super) fn visual_max_width(&self) -> Pixels {
        let own = match self.settings.html_preview_width {
            HtmlPreviewWidth::Chat => return self.chat_max_width(),
            HtmlPreviewWidth::Wide => ChatWidth::Wide.rems(),
            HtmlPreviewWidth::Full => None,
        };
        self.column_width(own).max(self.chat_max_width())
    }

    fn column_width(&self, rems: Option<f32>) -> Pixels {
        // Far wider than any screen, for no limit.
        let rem = f32::from(self.settings.font_size.clamp(11, 20));
        px(rems.map_or(100_000., |rems| rems * rem))
    }

    /// Re-reads the agent list, keeping the current pick when it still exists.
    pub(super) fn reload_agents(&mut self) {
        // A sign-in, removal, or replacement invalidates old account readings and
        // any profile handle captured by a turn still being prepared.
        self.quota_profile_revision = self.quota_profile_revision.wrapping_add(1);
        self.forget_limits(None);
        for live in self.live.values_mut() {
            live.quota = None;
            live.connection.forget_account_quota();
        }
        self.reload_off_providers();
        self.project_agents = (self.open.as_ref())
            .map(|open| self.engine.project_agents_on(&open.project.id))
            .unwrap_or_default();
        self.set_agents(self.engine.workspace_agents());
    }

    /// Takes `agents` as the list to pick from. Unlike [`Self::reload_agents`]
    /// it keeps what is known about accounts and limits.
    pub(super) fn set_agents(&mut self, mut agents: Vec<AgentChoice>) {
        self.turn_on_for_project(&mut agents);
        let current = self.blocked_named_scope.clone().or_else(|| {
            self.agents
                .get(self.agent_ix)
                .map(AgentChoice::provider_scope)
        });
        let current_provider = self
            .agents
            .get(self.agent_ix)
            .map(|agent| agent.provider.clone());
        self.agents = agents;
        self.composer_scopes = composer_scopes(&self.engine, &self.agents);
        self.blocked_named_scope = current.clone().filter(|scope| {
            guarded_named_scope(scope)
                && !self
                    .agents
                    .iter()
                    .any(|candidate| candidate.provider_scope() == *scope)
        });
        self.agent_ix = current
            .as_ref()
            .and_then(|id| {
                self.agents
                    .iter()
                    .position(|agent| agent.provider_scope() == *id)
            })
            .or_else(|| {
                current_provider.and_then(|provider| {
                    self.agents
                        .iter()
                        .position(|agent| agent.provider == provider)
                })
            })
            .or_else(|| {
                (self.agents.iter()).position(|agent| agent.available && !self.off_here(agent))
            })
            .unwrap_or(0);
        if self.blocked_named_scope.is_some() {
            self.agent_ix = usize::MAX;
        }
        if self
            .agents
            .get(self.agent_ix)
            .map(AgentChoice::provider_scope)
            != current
        {
            self.selected_model = None;
            self.selected_options.clear();
        }
    }

    /// Leaves the Welcome page. A page with work on it is kept, so that the
    /// work goes on and can be seen again.
    fn close_onboarding(&mut self, cx: &mut Context<Self>) {
        self.panel = Panel::Chat;
        if self
            .onboarding
            .as_ref()
            .is_some_and(|(view, _)| !view.read(cx).has_work())
        {
            self.onboarding = None;
        }
    }

    /// Every way off the Welcome page changes `panel`, so this catches them all.
    pub(super) fn leave_welcome(&mut self, cx: &mut Context<Self>) {
        if self.panel != Panel::Onboarding
            && let Some((view, _)) = &self.onboarding
        {
            view.update(cx, |view, _| view.left());
        }
    }

    pub(super) fn open_onboarding(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((view, _)) = &self.onboarding
            && view.read(cx).has_work()
        {
            view.clone().update(cx, |view, cx| view.reopened(cx));
            self.panel = Panel::Onboarding;
            cx.notify();
            return;
        }
        let view = cx.new(|cx| OnboardingView::new(self.engine.clone(), window, cx));
        let subscription = cx.subscribe_in(
            &view,
            window,
            |this, _, event: &OnboardingEvent, window, cx| {
                match event {
                    OnboardingEvent::SettingsChanged(settings) => {
                        this.apply_settings((**settings).clone(), cx);
                        if let Some(id) = &settings.default_provider_id
                            && let Some(ix) = default_agent_position(id, &this.agents)
                        {
                            this.agent_ix = ix;
                        }
                    }
                    OnboardingEvent::OpenFolder => {
                        this.close_onboarding(cx);
                        this.open_folder(window, cx);
                    }
                    OnboardingEvent::OpenDemo => {
                        this.close_onboarding(cx);
                        this.open_demo(window, cx);
                    }
                    OnboardingEvent::Finish => {
                        this.close_onboarding(cx);
                    }
                    OnboardingEvent::ProjectsImported => this.reload_projects(),
                    OnboardingEvent::ProvidersChanged => {
                        this.reload_agents();
                        cx.notify();
                    }
                    OnboardingEvent::AccountStatusChanged(status) => {
                        this.account_status_changed(status, cx);
                    }
                }
                cx.notify();
            },
        );
        self.onboarding = Some((view, subscription));
        self.panel = Panel::Onboarding;
        cx.notify();
    }

    /// Starts a thread for the saved workflow `workflow_id` and sends its prompt.
    pub(super) fn run_workflow(
        &mut self,
        workflow_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.start_workflow(workflow_id, window, cx);
    }

    /// The project a run of `workflow_id` starts in: the workflow's own
    /// project when it still exists, otherwise the open one, otherwise the
    /// first.
    fn workflow_project(&self, workflow_id: &str) -> Option<ProjectId> {
        let bound = self
            .settings
            .workflows
            .iter()
            .find(|w| w.id == workflow_id)
            .and_then(|w| w.project_id.clone())
            .filter(|id| self.projects.iter().any(|entry| entry.project.id == *id));
        bound
            .or_else(|| self.open.as_ref().map(|open| open.project.id.clone()))
            .or_else(|| self.projects.first().map(|entry| entry.project.id.clone()))
    }

    /// Opens a new thread for `workflow_id` and starts a turn with its prompt.
    /// When no agent can take the prompt it waits in the composer instead.
    fn start_workflow(&mut self, workflow_id: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(project_id) = self.workflow_project(&workflow_id) else {
            self.notice = Some("Open a project before running a workflow.".into());
            self.panel = Panel::Chat;
            cx.notify();
            return;
        };
        self.panel = Panel::Chat;
        let engine = self.engine.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let (thread, prompt) =
                        engine.start_workflow_thread(&workflow_id, &project_id)?;
                    // A new worktree runs the project's setup script.
                    let scripts = match thread.worktree_path {
                        Some(_) => engine.worktree_scripts(&thread).ok(),
                        None => None,
                    };
                    Ok::<_, perihelion_engine::Error>((thread, prompt, scripts))
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.reload_projects();
                match result {
                    Ok((thread, prompt, scripts)) => {
                        this.open_thread(&thread.id, window, cx);
                        if let Some(scripts) = &scripts {
                            this.start_setup(scripts, window, cx);
                        }
                        if !this.start_turn(
                            TurnMessage::Typed(prompt.clone()),
                            Vec::new(),
                            window,
                            cx,
                        ) {
                            this.composer
                                .update(cx, |state, cx| state.set_value(prompt, window, cx));
                        }
                    }
                    Err(error) => this.fail("Couldn't run the workflow", error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn open_command_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.is_some() {
            self.close_palette(window, cx);
            return;
        }
        let previous_focus = window.focused(cx).map(|handle| handle.downgrade());
        let context = self.palette_context(cx);
        let view =
            cx.new(|cx| CommandPaletteView::with_context(self.engine.clone(), context, window, cx));
        let subscription = cx.subscribe_in(&view, window, Self::palette_event);
        self.palette = Some((view, subscription, previous_focus));
        cx.notify();
    }

    /// "Go to file" and the content search; their shortcut closes them again.
    pub(super) fn open_palette_search(
        &mut self,
        mode: SearchMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match &self.palette {
            Some((view, ..)) if view.read(cx).search_mode() == Some(mode) => {
                return self.close_palette(window, cx);
            }
            Some(_) => {}
            None => self.open_command_palette(window, cx),
        }
        if let Some((view, ..)) = &self.palette {
            view.clone()
                .update(cx, |view, cx| view.show_search(mode, window, cx));
        }
    }

    fn palette_context(&self, cx: &App) -> PaletteContext {
        let thread = self.open.as_ref().map(|open| &open.thread);
        PaletteContext {
            project: self.open.as_ref().map(|open| open.project.id.clone()),
            thread: thread.map(|thread| thread.id.clone()),
            // As the chat menu disables a move: what is running or waits for an answer.
            busy: thread.is_some_and(|thread| {
                self.thread_busy(&thread.id)
                    || self
                        .projects
                        .iter()
                        .flat_map(|entry| &entry.threads)
                        .any(|other| {
                            other.id == thread.id
                                && matches!(
                                    other.status,
                                    perihelion_core::ThreadStatus::Running
                                        | perihelion_core::ThreadStatus::NeedsApproval
                                )
                        })
            }),
            subagents: thread.is_some_and(|thread| {
                thread.parent_thread_id.is_some()
                    || self.projects.iter().any(|entry| {
                        entry
                            .threads
                            .iter()
                            .any(|other| other.parent_thread_id.as_ref() == Some(&thread.id))
                    })
            }),
            unread: thread.and_then(|thread| self.unread(&thread.id)),
            browser: self.browser.is_some(),
            popout: self.settings.thread_popout_windows,
            settings: self.panel == Panel::Settings,
            written: self.open.is_some() && !self.composer.read(cx).value().trim().is_empty(),
            grouped: self.settings.project_folders,
            folder: self
                .open
                .as_ref()
                .map(|open| (open.workdir.clone(), open.project.name.clone().into())),
        }
    }

    fn palette_event(
        &mut self,
        view: &Entity<CommandPaletteView>,
        event: &PaletteEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let PaletteEvent::PinProject(project, pinned) = event {
            self.set_project_pinned(project, *pinned, cx);
            let context = self.palette_context(cx);
            view.update(cx, |palette, cx| palette.pinned(context, cx));
            return;
        }
        // The palette floats over the current page; only a command that
        // navigates leaves that page.
        if matches!(
            event,
            PaletteEvent::Close
                | PaletteEvent::ToggleAppearance
                | PaletteEvent::SetAppearance(_)
                | PaletteEvent::SetTheme(_)
                | PaletteEvent::ToggleSidebar
                | PaletteEvent::CopyChatLink
                | PaletteEvent::CopyPromptLink(_)
                | PaletteEvent::ToggleThreadGrouping
                | PaletteEvent::FocusArea(_)
        ) {
            self.close_palette(window, cx);
        } else {
            self.palette = None;
            self.panel = Panel::Chat;
            self.focus_content(window, cx);
        }
        // What acts on the open chat names it, so it never lands on another one.
        let open = self.open.as_ref().map(|open| open.thread.id.clone());
        match event {
            PaletteEvent::Close | PaletteEvent::PinProject(..) => {}
            PaletteEvent::OpenThread(id) => self.open_thread(id, window, cx),
            PaletteEvent::OpenThreadAt { thread, item, term } => {
                self.open_thread(thread, window, cx);
                self.find_in_thread(item, term, window, cx);
            }
            PaletteEvent::OpenProject(project) => self.open_project(project, window, cx),
            PaletteEvent::OpenSetting(key) => {
                self.show_settings(false, window, cx);
                if let Some((settings, _)) = &self.settings_view {
                    settings.update(cx, |view, cx| view.show_setting(*key, window, cx));
                }
            }
            PaletteEvent::NewChat => self.new_chat(window, cx),
            PaletteEvent::NewChatIn(project) => self.new_thread(project, window, cx),
            PaletteEvent::NewScratchChat => self.new_scratch_chat(window, cx),
            PaletteEvent::TriageIssue => self.triage_issue(window, cx),
            PaletteEvent::OpenWorkflows => self.open_runs(window, cx),
            PaletteEvent::MoveTo(thread, target) => {
                self.open_move_thread(thread, Some(target.clone()), window, cx)
            }
            PaletteEvent::RegenerateTitle(id) => {
                if open.as_ref() == Some(id) {
                    self.regenerate_title(id.clone(), cx);
                }
            }
            PaletteEvent::ToggleRead(id) => self.toggle_read(id, cx),
            PaletteEvent::InitializeGit(id) => {
                if open.as_ref() == Some(id) {
                    self.initialize_git(id, window, cx);
                }
            }
            PaletteEvent::AddProjectFrom(source) => self.add_project_from(*source, window, cx),
            PaletteEvent::PublishRepository => self.publish_open_project(window, cx),
            PaletteEvent::ProjectSettings(project) => {
                let project = self
                    .projects
                    .iter()
                    .find(|entry| entry.project.id == *project)
                    .map(|entry| entry.project.clone());
                if let Some(project) = project {
                    self.open_project_defaults(&project, window, cx);
                }
            }
            PaletteEvent::FindInThread => self.open_thread_find(window, cx),
            PaletteEvent::FindOnPage => {
                self.open_surface(Surface::Browser, window, cx);
                if let Some((browser, _)) = &self.browser {
                    browser.update(cx, |browser, cx| browser.request_find(cx));
                }
            }
            PaletteEvent::CopyChatLink => {
                self.copy_reference(false, cx);
            }
            PaletteEvent::PopOut => self.pop_out_open(cx),
            PaletteEvent::CopyPromptLink(with_context) => self.copy_prompt_link(*with_context, cx),
            PaletteEvent::ToggleThreadGrouping => self.toggle_thread_grouping(cx),
            PaletteEvent::ToggleThemeEditor => {
                self.toggle_theme_editor(&ToggleThemeEditor, window, cx)
            }
            PaletteEvent::ShowSubagents => self.open_surface(Surface::Subagents, window, cx),
            PaletteEvent::OpenFile { thread, .. } if *thread != open => {}
            PaletteEvent::OpenFile { path, line, .. } => {
                self.open_file_tab(std::path::Path::new(path), false, window, cx);
                self.focus_file(window, cx);
                if let (Some(line), Some((explorer, _))) = (line, &self.file_explorer) {
                    explorer.update(cx, |files, cx| files.open_at(path, *line, 1, window, cx));
                }
            }
            PaletteEvent::OpenUsage => self.open_usage(window, cx),
            PaletteEvent::FocusArea(forward) => {
                self.cycle_area(*forward, window, cx);
            }
            PaletteEvent::ToggleTerminal => self.toggle_terminal(window, cx),
            PaletteEvent::ToggleFileExplorer => self.toggle_file_explorer(window, cx),
            PaletteEvent::ToggleBrowser => self.toggle_browser(window, cx),
            PaletteEvent::ToggleSideChat => self.toggle_side_chat(window, cx),
            PaletteEvent::ToggleSidebar => self.toggle_sidebar(window, cx),
            PaletteEvent::OpenReview => self.open_review(window, cx),
            PaletteEvent::OpenPrs => {
                self.show_list_page(PageKind::PullRequests, window, cx);
            }
            PaletteEvent::OpenIssues => {
                self.show_list_page(PageKind::Issues, window, cx);
            }
            PaletteEvent::OpenDevices => self.open_surface(Surface::Device(0), window, cx),
            PaletteEvent::OpenPreview => self.open_preview(None, window, cx),
            PaletteEvent::DelegateSubagent => self.toggle_delegate_bar(window, cx),
            PaletteEvent::RestartAgentSession => self.restart_agent_session(cx),
            PaletteEvent::OpenMemory => {
                self.panel = Panel::Memory;
                self.refresh_side_data(cx);
            }
            PaletteEvent::OpenSettings => self.open_settings(window, cx),
            PaletteEvent::ToggleAppearance => self.toggle_appearance(window, cx),
            PaletteEvent::SetAppearance(mode) => self.set_appearance(*mode, window, cx),
            PaletteEvent::SetTheme(id) => self.set_theme(id, window, cx),
            PaletteEvent::OpenOnboarding => self.open_onboarding(window, cx),
            PaletteEvent::RunWorkflow(id) => self.run_workflow(id.clone(), window, cx),
        }
        cx.notify();
    }

    /// The project's latest chat, or a new one when it has none.
    fn open_project(&mut self, project: &ProjectId, window: &mut Window, cx: &mut Context<Self>) {
        let latest = self
            .projects
            .iter()
            .find(|entry| entry.project.id == *project)
            .and_then(|entry| {
                entry
                    .threads
                    .iter()
                    .filter(|thread| thread.status != perihelion_core::ThreadStatus::Archived)
                    .max_by_key(|thread| thread.updated_at)
            })
            .map(|thread| thread.id.clone());
        match latest {
            Some(thread) => self.open_thread(&thread, window, cx),
            None => self.new_thread(project, window, cx),
        }
    }

    /// Restore the previous control when dismissing without navigation.
    pub(super) fn close_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let previous_focus = self
            .palette
            .take()
            .and_then(|(_, _, focus)| focus)
            .and_then(|focus| focus.upgrade());
        if let Some(focus) = previous_focus.filter(|focus| focus.is_rendered(window)) {
            focus.focus(window, cx);
        } else {
            self.focus_content(window, cx);
        }
        cx.notify();
    }

    pub(super) fn focus_content(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.panel == Panel::Settings
            && let Some((view, _)) = &self.settings_view
        {
            view.update(cx, |view, cx| view.focus_surface(window, cx));
        } else if self.chat_covered(window) {
            self.areas.dock.focus(window, cx);
        } else if self.open.is_some() && self.panel == Panel::Chat {
            self.composer
                .update(cx, |state, cx| state.focus(window, cx));
        } else {
            self.focus_handle.focus(window, cx);
        }
    }

    pub(super) fn toggle_appearance(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_appearance(Some(!cx.theme().is_dark()), window, cx);
    }

    /// Saves the note typed in the memory panel.
    pub(super) fn add_memory(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.memory_text.read(cx).value().to_string();
        self.save_memory(text, None, true, window, cx);
    }

    /// Saves `text` as a project memory off the UI thread (the engine parses
    /// code to find an anchor). On failure, `restore_composer` goes back into
    /// the composer and the panel input keeps its text.
    pub(super) fn save_memory(
        &mut self,
        text: String,
        restore_composer: Option<(String, Vec<references::ChatReference>)>,
        clear_panel_input: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = text.trim().to_string();
        let Some(open) = &self.open else { return };
        if text.is_empty() {
            return;
        }
        let engine = self.engine.clone();
        let project_id = open.project.id.clone();
        let workdir = open.workdir.clone();
        let thread_id = open.thread.id.clone();
        // Clear the panel input immediately so double-Enter cannot create duplicates.
        if clear_panel_input {
            self.memory_text
                .update(cx, |state, cx| state.set_value("", window, cx));
        }
        let restore_panel = clear_panel_input.then(|| text.clone());
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    // Anchored to this thread's checkout, the one freshness is checked against.
                    engine.add_memory_in(
                        &project_id,
                        &workdir,
                        &text,
                        None,
                        MemoryScope::Project,
                        Some(&thread_id),
                    )
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(_) => {
                        this.notice = Some("Saved to project memory".into());
                        this.refresh_side_data(cx);
                    }
                    Err(error) => {
                        if let Some((text, cites)) = restore_composer {
                            this.write_with_cites(text, cites, window, cx);
                        }
                        if let Some(text) = restore_panel {
                            this.memory_text
                                .update(cx, |state, cx| state.set_value(text, window, cx));
                        }
                        this.fail("Couldn't save the memory", error);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn verify_memory(&mut self, memory: &Memory, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        if let Err(error) = self.engine.verify_memory(&memory.id, &open.workdir) {
            self.fail("Couldn't verify the memory", error);
        }
        self.refresh_side_data(cx);
        cx.notify();
    }

    /// Forgets a memory, from the panel or from a chat message's memory card.
    pub(super) fn forget_memory(&mut self, id: &MemoryId, cx: &mut Context<Self>) {
        if self.editing_memory.as_ref() == Some(id) {
            self.editing_memory = None;
        }
        if let Err(error) = self.engine.forget_memory(id) {
            self.fail("Couldn't remove the memory", error);
        }
        self.refresh_side_data(cx);
        cx.notify();
    }

    pub(super) fn start_memory_edit(
        &mut self,
        memory: &Memory,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.editing_memory = Some(memory.id.clone());
        let text = memory.text.clone();
        self.memory_edit_input.update(cx, |state, cx| {
            state.set_value(text, window, cx);
            state.focus(window, cx);
        });
        cx.notify();
    }

    pub(super) fn cancel_memory_edit(&mut self, cx: &mut Context<Self>) {
        self.editing_memory = None;
        cx.notify();
    }

    /// Saves the rewritten note; the row stays in edit mode if that fails.
    pub(super) fn commit_memory_edit(&mut self, cx: &mut Context<Self>) {
        let (Some(id), Some(open)) = (self.editing_memory.clone(), &self.open) else {
            return;
        };
        let text = self.memory_edit_input.read(cx).value().trim().to_string();
        if text.is_empty() {
            return;
        }
        let engine = self.engine.clone();
        let workdir = open.workdir.clone();
        let edited = id.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { engine.update_memory(&edited, &text, &workdir) })
                .await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(_) => {
                        if this.editing_memory.as_ref() == Some(&id) {
                            this.editing_memory = None;
                        }
                        this.notice = Some("Updated project memory".into());
                        this.refresh_side_data(cx);
                    }
                    Err(error) => this.fail("Couldn't update the memory", error),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(all(test, unix))]
mod terminal_tab_tests {
    use super::*;
    use gpui_kit::component::WindowExt as _;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{base::Root, px, size};

    #[gpui_kit::test]
    fn keys_move_between_terminal_tabs(cx: &mut gpui_kit::TestAppContext) {
        cx.executor().allow_parking();
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        cx.update(|app| {
            gpui_kit::init(app);
            super::super::init(app);
        });
        let mut owner = None;
        let frame = cx.open_window(size(px(1200.), px(780.)), |window, app| {
            let entity = app.new(|cx| Workspace::new(engine, data.path().into(), window, cx));
            owner = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let owner = owner.unwrap();
        cx.run_until_parked();
        let (next, previous) = if cfg!(target_os = "macos") {
            ("cmd-}", "cmd-{")
        } else {
            ("ctrl-alt-]", "ctrl-alt-[")
        };
        cx.update_window(frame.into(), |_, window, app| {
            owner.update(app, |view, cx| {
                view.toggle_terminal(window, cx);
                view.add_terminal_tab(window, cx);
            });
            let active = |app: &App| {
                let view = owner.read(app);
                view.active_terminal[&view.terminal_dir()]
            };
            window.render_frame(app);
            assert_eq!(active(app), 1);
            window.press(next, app);
            assert_eq!(active(app), 0);
            window.render_frame(app);
            window.press(previous, app);
            assert_eq!(active(app), 1);
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn closing_a_shell_asks_and_moves_to_the_next(cx: &mut gpui_kit::TestAppContext) {
        cx.executor().allow_parking();
        let (owner, window, ids, _dirs) =
            super::super::shortcuts::tests::window_with_chats(cx, &["One"]);
        let close = if cfg!(target_os = "macos") {
            "cmd-w"
        } else {
            "ctrl-w"
        };
        let mut step = |act: &dyn Fn(&mut Workspace, &mut Window, &mut Context<Workspace>),
                        key: &str| {
            cx.update_window(window, |_, window, app| {
                owner.update(app, |view, cx| act(view, window, cx));
                window.render_frame(app);
                for key in key.split_whitespace() {
                    window.press(key, app);
                }
                window.render_frame(app);
            })
            .unwrap();
            cx.run_until_parked();
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                let asks = window.has_active_dialog(app);
                let view = owner.read(app);
                let shells = view.terminals.get(&view.terminal_dir());
                let shell = view.active_terminal_view();
                (
                    shells.map_or(0, Vec::len),
                    asks,
                    shell.is_some_and(|shell| shell.read(app).focus_handle().is_focused(window)),
                )
            })
            .unwrap()
        };
        let open = |view: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>| {
            view.open_thread(&ids[0], window, cx);
            view.toggle_terminal(window, cx);
            view.add_terminal_tab(window, cx);
        };
        assert_eq!(step(&open, ""), (2, false, true));
        assert_eq!(step(&|_, _, _| {}, close), (2, true, false));
        assert_eq!(step(&|_, _, _| {}, "escape"), (2, false, true));
        assert_eq!(step(&|_, _, _| {}, close), (2, true, false));
        // The question opens on Cancel.
        assert_eq!(step(&|_, _, _| {}, "enter"), (2, false, true));
        assert_eq!(step(&|_, _, _| {}, close), (2, true, false));
        assert_eq!(step(&|_, _, _| {}, "tab enter"), (1, false, true));
        let unasked = |view: &mut Workspace, _: &mut Window, _: &mut Context<Workspace>| {
            view.settings.confirm_terminal_close = false;
        };
        assert_eq!(step(&unasked, close), (0, false, false));
        // With nothing left to close, the window stays.
        assert_eq!(step(&|_, _, _| {}, close), (0, false, false));
        // A chat with another folder came up under the question.
        let again = |view: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>| {
            view.settings.confirm_terminal_close = true;
            view.toggle_terminal(window, cx);
        };
        step(&again, "");
        assert_eq!(step(&|_, _, _| {}, close), (1, true, false));
        let elsewhere = |view: &mut Workspace, _: &mut Window, _: &mut Context<Workspace>| {
            let tabs = view.terminals.remove(&view.terminal_dir()).unwrap();
            view.terminals.insert("/elsewhere".into(), tabs);
        };
        step(&elsewhere, "tab enter");
        owner.read_with(cx, |view, _| assert!(view.terminals.is_empty()));
    }

    #[gpui_kit::test]
    fn new_terminals_run_the_chosen_shell(cx: &mut gpui_kit::TestAppContext) {
        cx.executor().allow_parking();
        let data = tempfile::tempdir().unwrap();
        let engine = Engine::open(data.path()).unwrap();
        cx.update(|app| {
            gpui_kit::init(app);
            super::super::init(app);
        });
        let mut owner = None;
        cx.open_window(size(px(1200.), px(780.)), |window, app| {
            let entity = app.new(|cx| Workspace::new(engine, data.path().into(), window, cx));
            entity.update(app, |view, cx| {
                view.settings.terminal_shell = "/bin/sh".into();
                view.toggle_terminal(window, cx);
            });
            owner = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let terminal = cx.read(|app| owner.unwrap().read(app).active_terminal_view().cloned());
        let terminal = terminal.unwrap();
        cx.read(|app| terminal.read(app).send_text("echo \"<$SHELL>\"\n"));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !cx.read(|app| terminal.read(app).recent_text(100).contains("</bin/sh>")) {
            assert!(std::time::Instant::now() < deadline, "wrong shell");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
}
