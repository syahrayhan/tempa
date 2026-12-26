//! The panel beside the chat: a strip of tabs, one per surface, and the
//! surface on show. Every chat keeps its own tabs while Perihelion runs.

use super::focus::Area;
use super::*;
use crate::menus::{self, Entry};
use crate::motion::FadeIn as _;
use crate::pr_view::PanelState;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::{
    ElementExt as _, WindowExt as _, kbd::Kbd, menu::PopupMenu, tooltip::Tooltip,
};
use gpui_kit::{
    ClickEvent, DismissEvent, Div, FocusHandle, KeyDownEvent, MouseDownEvent, anchored, deferred,
};

/// Below this window width the panel lies over the chat instead of beside it.
const INLINE_MIN_W: f32 = 980.;
/// The least the panel lying over the chat leaves uncovered.
const SHEET_MARGIN_W: f32 = 48.;

/// The most Device tabs one chat can have.
pub(super) const MAX_DEVICE_TABS: u8 = 8;

/// What a tab of the panel can show. Each has at most one tab, files and
/// devices apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Surface {
    Browser,
    Terminal,
    Files,
    /// One file, opened from the files or a link: a tab of [`Tabs::files`].
    File(u32),
    Diff,
    PullRequest,
    /// The chat's pull requests and issues.
    Linked,
    /// One device, by the slot of its tab. Slot 0 asks for whichever there is.
    Device(u8),
    Subagents,
    SideChat,
    /// One subagent's or helper's chat: a tab of [`Tabs::threads`].
    Thread(u32),
    /// A tab the chat's agent drives, by its slot.
    AgentBrowser(u8),
}

impl Surface {
    /// Drawn by the system, above everything of ours.
    pub(super) fn is_native(self) -> bool {
        matches!(
            self,
            Self::Browser | Self::Device(_) | Self::AgentBrowser(_)
        )
    }
}

impl Surface {
    /// The surfaces a new tab can open, in the order they are offered.
    const OFFERED: [Self; 9] = [
        Self::Browser,
        Self::Terminal,
        Self::Files,
        Self::Diff,
        Self::PullRequest,
        Self::Linked,
        Self::Device(0),
        Self::Subagents,
        Self::SideChat,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Browser => "Browser",
            Self::Terminal => "Terminal",
            Self::Files => "Files",
            Self::File(_) => "File",
            Self::Diff => "Diff",
            Self::PullRequest => "Pull request",
            Self::Linked => "Linked items",
            Self::Device(_) => "Device",
            Self::Subagents => "Subagents",
            Self::SideChat => "Side chat",
            Self::Thread(_) => "Subagent",
            Self::AgentBrowser(_) => "Browser",
        }
    }

    fn icon(self) -> IconName {
        match self {
            Self::Browser => IconName::Globe,
            Self::Terminal => IconName::SquareTerminal,
            Self::Files => IconName::Files,
            Self::File(_) => IconName::FileText,
            Self::Diff => IconName::FileDiff,
            Self::PullRequest => IconName::GitPullRequest,
            Self::Linked => IconName::Link,
            Self::Device(_) => IconName::Smartphone,
            Self::Subagents | Self::Thread(_) => IconName::Bot,
            Self::SideChat => IconName::MessagesSquare,
            Self::AgentBrowser(_) => IconName::Globe,
        }
    }

    /// The letter that opens it from the list of surfaces.
    fn letter(self) -> &'static str {
        match self {
            Self::Browser => "B",
            Self::Terminal => "T",
            Self::Files => "F",
            Self::File(_) | Self::AgentBrowser(_) | Self::Thread(_) => "",
            Self::Diff => "D",
            Self::PullRequest => "P",
            Self::Linked => "L",
            Self::Device(_) => "M",
            Self::Subagents => "A",
            Self::SideChat => "S",
        }
    }

    pub(super) fn id(self) -> SharedString {
        match self {
            Self::File(id) => format!("file-{id}").into(),
            Self::Thread(id) => format!("thread-{id}").into(),
            Self::AgentBrowser(slot) => format!("agent-browser-{slot}").into(),
            Self::Device(slot) if slot > 1 => format!("device-{slot}").into(),
            _ => self.label().to_lowercase().replace(' ', "-").into(),
        }
    }

    /// Whether this tab is what `asked` asks for.
    fn answers(self, asked: Self) -> bool {
        self == asked || matches!((self, asked), (Self::Device(_), Self::Device(0)))
    }
}

/// One chat's tabs.
#[derive(Default)]
pub(super) struct Tabs {
    open: bool,
    pub(super) all: Vec<Surface>,
    pub(super) active: Option<Surface>,
    maximized: bool,
    /// The file of each [`Surface::File`] tab.
    pub(super) files: HashMap<u32, file_tabs::FileTab>,
    pub(super) next_file: u32,
    /// The chat of each [`Surface::Thread`] tab.
    pub(super) threads: HashMap<u32, ThreadId>,
    next_thread: u32,
    /// What was on show when the chat was opened or its turn began.
    seen: (bool, Option<Surface>),
    /// The user changed the panel since then, and the agent after them.
    changed: bool,
}

impl Tabs {
    /// Whether another tab is on show, or the panel was opened or closed, since [`Self::seen`].
    fn moved(&self) -> bool {
        self.changed || self.seen != (self.open, self.active)
    }

    /// Brings `surface` forward, adding its tab, and says which tab that is.
    fn show(&mut self, surface: Surface) -> Surface {
        let surface = match surface {
            Surface::Device(0) => self
                .active
                .into_iter()
                .chain(self.all.iter().copied())
                .find(|tab| tab.answers(surface))
                .unwrap_or(Surface::Device(1)),
            _ => surface,
        };
        if !self.all.contains(&surface) {
            self.all.push(surface);
        }
        self.active = Some(surface);
        self.open = true;
        surface
    }

    /// The tab that shows `chat`, made if there is none.
    pub(super) fn thread_tab(&mut self, chat: &ThreadId) -> Surface {
        let known = self.threads.iter().find(|(_, id)| *id == chat);
        let slot = match known {
            Some((slot, _)) => *slot,
            None => {
                self.next_thread += 1;
                self.threads.insert(self.next_thread, chat.clone());
                self.next_thread
            }
        };
        Surface::Thread(slot)
    }

    /// The slot for one more Device tab; the last one when all are taken.
    fn new_device(&self) -> Surface {
        let free = (1..=MAX_DEVICE_TABS).find(|slot| !self.all.contains(&Surface::Device(*slot)));
        Surface::Device(free.unwrap_or(MAX_DEVICE_TABS))
    }

    /// Closes the tabs `keep` turns down. When the one on show goes, the next
    /// one takes its place; closing the last tab closes the panel.
    fn retain(&mut self, keep: impl Fn(Surface) -> bool) {
        let left_before_active = self
            .all
            .iter()
            .take_while(|tab| Some(**tab) != self.active)
            .filter(|tab| keep(**tab))
            .count();
        let had_tabs = !self.all.is_empty();
        self.all.retain(|tab| keep(*tab));
        if self
            .active
            .is_some_and(|active| !self.all.contains(&active))
        {
            let last = self.all.len().saturating_sub(1);
            self.active = self.all.get(left_before_active.min(last)).copied();
        }
        if had_tabs && self.all.is_empty() {
            self.open = false;
            self.maximized = false;
        }
    }

    /// Puts `moved` where `target` is.
    fn move_to(&mut self, moved: Surface, target: Surface) {
        let place = |tab| self.all.iter().position(|other| *other == tab);
        if let (Some(from), Some(to)) = (place(moved), place(target)) {
            let tab = self.all.remove(from);
            self.all.insert(to, tab);
        }
    }
}

/// A menu of the panel, drawn by the workspace because the browser's native
/// page would cover one the kit opens itself.
struct OpenMenu {
    /// The chat it was opened for; it goes when another one comes on screen.
    thread: ThreadId,
    menu: Entity<PopupMenu>,
    /// Typing a surface's letter opens it.
    letters: bool,
    at: gpui_kit::Point<Pixels>,
    _dismissed: Subscription,
}

/// The panels of all chats, and what the one on screen needs to draw.
pub(super) struct RightPanel {
    pub(super) tabs: HashMap<ThreadId, Tabs>,
    menu: Option<OpenMenu>,
    strip: ScrollHandle,
    /// Where the menu of the "+" button opens: below it.
    add_menu_at: Rc<Cell<gpui_kit::Point<Pixels>>>,
    /// The list of surfaces shown while the panel has no tab.
    launcher: FocusHandle,
    highlighted: Option<usize>,
    /// Of each surface's tab that was ever opened.
    tab_focus: HashMap<Surface, FocusHandle>,
    /// A dialog is open, as of the last frame.
    dialog: bool,
}

impl RightPanel {
    /// Takes the panel of `thread` as it is, to tell later whether the user changed it.
    pub(super) fn note(&mut self, thread: &ThreadId) {
        if let Some(tabs) = self.tabs.get_mut(thread) {
            tabs.seen = (tabs.open, tabs.active);
            tabs.changed = false;
        }
    }

    /// What the agent just did to the panel of `thread` is not the user's choice, and does not
    /// undo one: `moved` is what [`Self::moved`] said before.
    pub(super) fn note_agent(&mut self, thread: &ThreadId, moved: bool) {
        if let Some(tabs) = self.tabs.get_mut(thread) {
            tabs.seen = (tabs.open, tabs.active);
            tabs.changed = moved;
        }
    }

    /// Whether the user changed the panel of `thread` since [`Self::note`].
    pub(super) fn moved(&self, thread: &ThreadId) -> bool {
        self.tabs.get(thread).is_some_and(Tabs::moved)
    }
}

impl RightPanel {
    pub(super) fn new(cx: &mut App) -> Self {
        Self {
            tabs: HashMap::new(),
            menu: None,
            strip: ScrollHandle::new(),
            add_menu_at: Rc::default(),
            launcher: cx.focus_handle(),
            highlighted: None,
            tab_focus: HashMap::new(),
            dialog: false,
        }
    }

    /// Whether something of ours is drawn where the browser's page may be.
    pub(super) fn covers_browser(&self) -> bool {
        self.menu.is_some() || self.dialog
    }
}

/// A tab while it is dragged along the strip.
#[derive(Clone)]
struct DraggedTab {
    surface: Surface,
    title: SharedString,
}

impl Render for DraggedTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .max_w(px(144.))
            .px_2()
            .py_0p5()
            .truncate()
            .rounded(cx.theme().radius)
            .bg(cx.theme().accent)
            .text_color(cx.theme().foreground)
            .text_xs()
            .child(self.title.clone())
    }
}

impl Workspace {
    /// The open chat's tabs, while the chat is on screen and shows its panel.
    pub(super) fn shown_tabs(&self) -> Option<&Tabs> {
        let open = self.open.as_ref().filter(|_| self.page() == Panel::Chat)?;
        self.right
            .tabs
            .get(&open.thread.id)
            .filter(|tabs| tabs.open)
    }

    pub(super) fn tabs_mut(&mut self) -> Option<&mut Tabs> {
        let id = &self.open.as_ref()?.thread.id;
        Some(self.right.tabs.entry(id.clone()).or_default())
    }

    /// Whether the right panel is on screen.
    pub(super) fn right_panel_shown(&self) -> bool {
        self.page_panel()
            .map_or_else(|| self.shown_tabs().is_some(), |panel| panel.shown)
    }

    pub(super) fn right_panel_maximized(&self) -> bool {
        self.page_panel().map_or_else(
            || self.shown_tabs().is_some_and(|tabs| tabs.maximized),
            |panel| panel.maximized,
        )
    }

    /// The surface on screen in the right panel.
    pub(super) fn surface(&self) -> Option<Surface> {
        self.shown_tabs()?.active
    }

    /// Why `surface` can't be opened in the open chat, if it can't.
    fn surface_unavailable(&self, surface: Surface) -> Option<&'static str> {
        let Some(open) = &self.open else {
            return Some("Available from a thread.");
        };
        let children = || {
            self.projects
                .iter()
                .flat_map(|entry| &entry.threads)
                .any(|thread| thread.parent_thread_id.as_ref() == Some(&open.thread.id))
        };
        match surface {
            Surface::Diff | Surface::PullRequest
                if open.repository == Some(false)
                    && (surface != Surface::Diff || !open.linked_repositories) =>
            {
                Some("Available for Git repositories.")
            }
            Surface::Linked
                if (open.repository == Some(false) || self.read_only(&open.thread.id))
                    && self
                        .engine
                        .linked_items(&open.thread.id)
                        .is_ok_and(|items| items.is_empty()) =>
            {
                Some("This thread has no linked items.")
            }
            Surface::Subagents
                if open.thread.parent_thread_id.is_none()
                    && !children()
                    && self
                        .engine
                        .subagents_of(&open.thread.id)
                        .is_ok_and(|natives| natives.is_empty()) =>
            {
                Some("No subagents in this thread yet.")
            }
            Surface::SideChat if open.items.is_empty() => {
                Some("Available after the first message.")
            }
            _ => None,
        }
    }

    /// Opens `surface` in the open chat's panel, or brings its tab forward.
    pub(super) fn open_surface(
        &mut self,
        surface: Surface,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let leaving_side = self.surface() == Some(Surface::SideChat);
        self.right
            .tab_focus
            .entry(surface)
            .or_insert_with(|| cx.focus_handle().tab_stop(true));
        let Some(tabs) = self.tabs_mut() else { return };
        let surface = tabs.show(surface);
        let ix = tabs.all.iter().position(|tab| *tab == surface);
        self.right.strip.scroll_to_item(ix.unwrap_or_default());
        self.panel = Panel::Chat;
        if leaving_side && surface != Surface::SideChat {
            // The tab button can take focus before this activation runs. Do
            // not depend on the old input still being the focused element.
            self.focus_content(window, cx);
        }
        if self.chat_covered(window) {
            self.areas.dock.focus(window, cx);
        }
        self.ensure_surface(window, cx);
        match surface {
            Surface::SideChat => self
                .side_chat_input
                .update(cx, |state, cx| state.focus(window, cx)),
            Surface::Terminal => self.focus_terminal(window, cx),
            _ => {}
        }
        cx.notify();
    }

    /// Opens `surface` from the menu of new tabs: a device gets one more tab.
    fn add_surface(&mut self, surface: Surface, window: &mut Window, cx: &mut Context<Self>) {
        let surface = match (surface, self.tabs_mut()) {
            (Surface::Device(_), Some(tabs)) => tabs.new_device(),
            _ => surface,
        };
        self.open_surface(surface, window, cx);
    }

    /// Drops a tab of a chat that is not on screen.
    pub(super) fn forget_tab(&mut self, thread: &ThreadId, surface: Surface) {
        if let Some(tabs) = self.right.tabs.get_mut(thread) {
            tabs.retain(|tab| tab != surface);
        }
    }

    /// Moves the file tabs of `from`, or of files below it, to `to`: in every chat that
    /// works in `root`, and among the closed tabs.
    pub(super) fn rename_file_tabs(
        &mut self,
        root: &std::path::Path,
        from: &str,
        to: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (open, engine) = (&self.open, &self.engine);
        let in_root = |thread: &ThreadId| match open {
            Some(open) if open.thread.id == *thread => open.workdir == root,
            _ => engine.workdir_of(thread).is_ok_and(|dir| dir == root),
        };
        let chats: HashSet<ThreadId> = self
            .right
            .tabs
            .keys()
            .chain(self.keys.closed.iter().map(|(thread, ..)| thread))
            .chain(open.as_ref().map(|open| &open.thread.id))
            .chain(self.drafts.keys())
            .chain(self.spare_drafts.keys())
            .filter(|thread| in_root(thread))
            .cloned()
            .collect();
        for thread in &chats {
            if let Some(tabs) = self.right.tabs.get_mut(thread) {
                for tab in tabs.files.values_mut() {
                    file_tabs::moved(&mut tab.path, root, from, to);
                }
            }
        }
        for (thread, _, file) in &mut self.keys.closed {
            if let Some(file) = file
                && chats.contains(thread)
            {
                file_tabs::moved(file, root, from, to);
            }
        }
        self.rename_comments(&chats, root, from, to, cx);
        self.ensure_surface(window, cx);
        cx.notify();
    }

    /// Whether `chat`'s open panel shows `surface`.
    pub(super) fn panel_shows(&self, chat: &ThreadId, surface: Surface) -> bool {
        self.right
            .tabs
            .get(chat)
            .is_some_and(|tabs| tabs.open && tabs.active == Some(surface))
    }

    /// Whether `chat`'s panel has a tab for `surface`.
    pub(super) fn panel_has(&self, chat: &ThreadId, surface: Surface) -> bool {
        let tabs = self.right.tabs.get(chat);
        tabs.is_some_and(|tabs| tabs.all.contains(&surface))
    }

    /// Whether the panel would lie over the chat in a window this narrow.
    pub(super) fn panel_would_cover(&self, window: &Window) -> bool {
        window.viewport_size().width < px(INLINE_MIN_W)
    }

    /// Adds a tab to `chat`'s panel, on screen or not, and with `show` brings
    /// it forward. The keyboard stays where it is.
    pub(super) fn add_panel_tab(
        &mut self,
        chat: &ThreadId,
        surface: Surface,
        show: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.right
            .tab_focus
            .entry(surface)
            .or_insert_with(|| cx.focus_handle().tab_stop(true));
        let tabs = self.right.tabs.entry(chat.clone()).or_default();
        if show {
            tabs.show(surface);
        } else if !tabs.all.contains(&surface) {
            tabs.all.push(surface);
            tabs.active.get_or_insert(surface);
        }
        self.ensure_surface(window, cx);
    }

    /// Makes the view behind the surface on screen, if it isn't there yet.
    /// Views belong to the open chat, so a visit to another one drops them.
    pub(super) fn ensure_surface(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.surface() {
            Some(Surface::Browser) => {
                self.ensure_browser(window, cx);
                self.sync_browser(cx);
            }
            Some(Surface::Terminal) => {
                // One terminal view can't be on screen twice.
                self.terminal_open = false;
                self.ensure_terminal(window, cx);
            }
            Some(Surface::Files) => {
                self.ensure_explorer(window, cx);
                if let Some((explorer, _)) = &self.file_explorer {
                    explorer.update(cx, |explorer, cx| explorer.close_file(cx));
                }
            }
            Some(Surface::File(id)) => self.ensure_file_tab(id, window, cx),
            Some(Surface::Diff) => self.ensure_review(window, cx),
            Some(Surface::PullRequest) => self.ensure_prs(window, cx),
            Some(Surface::Device(slot)) => self.ensure_devices(slot, window, cx),
            Some(Surface::Subagents) => self.refresh_subagent_list(),
            Some(Surface::Thread(slot)) => self.ensure_thread_tab(slot),
            Some(Surface::Linked | Surface::SideChat | Surface::AgentBrowser(_)) | None => {}
        }
        self.sync_browser_visibility(cx);
    }

    pub(super) fn toggle_surface(
        &mut self,
        surface: Surface,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.surface().is_some_and(|tab| tab.answers(surface)) {
            self.close_right_panel(window, cx);
        } else if self.offer_surface(surface, cx) {
            self.open_surface(surface, window, cx);
        }
    }

    /// Whether `surface` can be opened; says why when it can't.
    pub(super) fn offer_surface(&mut self, surface: Surface, cx: &mut Context<Self>) -> bool {
        let Some(reason) = self.surface_unavailable(surface) else {
            return true;
        };
        self.error_line(format!("Can't open {}. {reason}", surface.label()));
        cx.notify();
        false
    }

    /// The shortcut of `surface`, which leaves other pages alone.
    pub(super) fn surface_key(
        &mut self,
        surface: Surface,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.panel == Panel::Chat && !self.covered(cx) {
            self.toggle_surface(surface, window, cx);
        }
    }

    pub(super) fn close_surface(
        &mut self,
        surface: Surface,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_surfaces(|tab| tab != surface, window, cx);
    }

    /// Closes the tabs `keep` turns down, and remembers them for reopening.
    fn close_surfaces(
        &mut self,
        keep: impl Fn(Surface) -> bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(thread) = self.open.as_ref().map(|open| open.thread.id.clone()) else {
            return;
        };
        let Some(tabs) = self.right.tabs.get_mut(&thread) else {
            return;
        };
        let (was, closed) = (
            tabs.active,
            tabs.all
                .iter()
                .copied()
                .filter(|tab| !keep(*tab))
                .collect::<Vec<_>>(),
        );
        if closed.is_empty() {
            return;
        }
        tabs.retain(keep);
        let now = tabs.active;
        let closed: Vec<_> = closed
            .into_iter()
            .map(|tab| {
                let file = match tab {
                    Surface::File(id) => tabs.files.remove(&id).map(|file| file.path),
                    // Nothing to reopen: the chat stays where it is listed.
                    Surface::Thread(id) => {
                        tabs.threads.remove(&id);
                        None
                    }
                    _ => None,
                };
                (tab, file)
            })
            .collect();
        if let Some((explorer, _)) = &self.file_explorer {
            for path in closed.iter().filter_map(|(_, file)| file.as_deref()) {
                explorer.update(cx, |files, cx| files.forget(path, cx));
            }
        }
        if now.is_none() {
            // Its last tab is gone, so there is nothing to slide out.
            self.motion.dock = Default::default();
        }
        // These start afresh, except that `reviews` and `pull_requests` keep
        // the views holding text the user typed.
        for (tab, _) in &closed {
            match tab {
                Surface::Diff => self.review = None,
                Surface::PullRequest => self.pr_view = None,
                Surface::Device(slot) => self.drop_device_view(&(thread.clone(), *slot), cx),
                Surface::AgentBrowser(slot) => {
                    self.agent_browsers.close(&(thread.clone(), *slot));
                }
                _ => {}
            }
        }
        // An agent's closed tab has nothing to reopen.
        self.keys.closed.extend(
            closed
                .into_iter()
                .filter(|(tab, _)| !matches!(tab, Surface::AgentBrowser(_) | Surface::Thread(_)))
                .map(|(tab, file)| (thread.clone(), tab, file)),
        );
        self.ensure_surface(window, cx);
        if was != now {
            self.focus_content(window, cx);
        }
        cx.notify();
    }

    /// Hides the panel; its tabs stay for the next time.
    pub(super) fn close_right_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(page) = self.shown_page().cloned() {
            page.update(cx, |page, cx| page.show_panel(false, cx));
            self.focus_content(window, cx);
            return cx.notify();
        }
        self.float_panel_browser(window, cx);
        if let Some(tabs) = self.tabs_mut() {
            tabs.open = false;
        }
        self.right.menu = None;
        self.sync_browser_visibility(cx);
        self.focus_content(window, cx);
        cx.notify();
    }

    pub(super) fn toggle_right_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.panel == Panel::Settings {
            return;
        }
        if self.right_panel_shown() {
            self.close_right_panel(window, cx);
            return;
        }
        if let Some(page) = self.shown_page().cloned() {
            page.update(cx, |page, cx| page.show_panel(true, cx));
            if self.chat_covered(window) {
                self.areas.dock.focus(window, cx);
            }
            return cx.notify();
        }
        if self.panel != Panel::Chat {
            return;
        }
        let Some(tabs) = self.tabs_mut() else { return };
        tabs.open = true;
        let empty = tabs.active.is_none();
        self.right.highlighted = None;
        if self.chat_covered(window) {
            self.areas.dock.focus(window, cx);
        }
        self.ensure_surface(window, cx);
        if empty {
            self.right.launcher.focus(window, cx);
        }
        cx.notify();
    }

    pub(super) fn toggle_panel_size(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(page) = self.shown_page().cloned()
            && self.panel != Panel::Settings
        {
            page.update(cx, |page, cx| page.toggle_panel_size(cx));
            if self.chat_covered(window) && !self.areas.dock.contains_focused(window, cx) {
                self.areas.dock.focus(window, cx);
            }
            return cx.notify();
        }
        if !self.right_panel_shown() || self.panel != Panel::Chat {
            return;
        }
        let Some(tabs) = self.tabs_mut() else { return };
        tabs.maximized = !tabs.maximized;
        if self.chat_covered(window) && !self.areas.dock.contains_focused(window, cx) {
            self.areas.dock.focus(window, cx);
        }
        cx.notify();
    }

    /// Makes room for the message box when the panel covers it.
    pub(super) fn uncover_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.page_panel().is_some() {
            return;
        }
        if self.right_panel_maximized() {
            self.toggle_panel_size(window, cx);
        }
        if self.right_panel_floats(window) {
            self.close_right_panel(window, cx);
        }
    }

    /// Closes the tab on show. Its key never closes the window: a second press, or
    /// `Ctrl+W` meant for a word, would take the running work with it.
    pub(super) fn close_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.panel == Panel::Settings && self.palette.is_none() {
            return self.close_settings(window, cx);
        }
        if self.covered(cx) {
            return;
        }
        if let Some(page) = self.shown_page().cloned() {
            if self.right_panel_shown() {
                page.update(cx, |page, cx| page.close_active_tab(window, cx));
            }
            return;
        }
        match self.surface() {
            Some(surface) => self.close_surface(surface, window, cx),
            None if self.right_panel_shown() => self.close_right_panel(window, cx),
            None => {}
        }
    }

    /// Forgets the panels of chats that are gone.
    pub(super) fn drop_right_panels(&mut self, gone: impl Fn(&ThreadId) -> bool) {
        self.right.tabs.retain(|thread, _| !gone(thread));
        self.agent_browsers.drop_chats(&gone);
        self.devices.drop_chats(gone);
    }

    /// Whether the panel lies over the chat, for want of room beside it.
    pub(super) fn right_panel_floats(&self, window: &Window) -> bool {
        window.viewport_size().width < px(INLINE_MIN_W)
            && self.right_panel_shown()
            && !self.right_panel_maximized()
    }

    /// Whether the panel hides the chat, so nothing there may have the focus.
    pub(super) fn chat_covered(&self, window: &Window) -> bool {
        self.right_panel_maximized() || self.right_panel_floats(window)
    }

    /// Before each frame: drops a menu whose chat or panel left the screen,
    /// notes whether a dialog covers the browser's native page, and takes the
    /// focus out of a chat the panel covers.
    pub(super) fn settle_right_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let shown = self
            .open
            .as_ref()
            .filter(|_| self.shown_tabs().is_some())
            .map(|open| &open.thread.id);
        let stale = self
            .right
            .menu
            .as_ref()
            .is_some_and(|menu| Some(&menu.thread) != shown);
        if stale {
            self.right.menu = None;
        }
        self.right.dialog = window.has_active_dialog(cx);
        // The panel's own shell was in the drawer's area until this frame.
        let drawer = self.terminal_open.then_some(Area::Terminal);
        if self.chat_covered(window)
            && [Area::Composer, Area::Conversation]
                .into_iter()
                .chain(drawer)
                .any(|area| self.area_handle(area, cx).contains_focused(window, cx))
        {
            self.areas.dock.focus(window, cx);
        }
    }

    fn surface_title(&self, surface: Surface, cx: &App) -> SharedString {
        let named = match surface {
            Surface::Browser => self
                .browser_target(cx)
                .and_then(|url| crate::browser_view::host(&url)),
            Surface::File(id) => self.file_tab(id).and_then(|tab| {
                let name = tab.path.file_name()?.to_string_lossy();
                Some(name.into_owned().into())
            }),
            Surface::PullRequest => self
                .open
                .as_ref()
                .and_then(|open| open.current_pr.as_ref())
                .map(|pr| format!("#{}", pr.number).into()),
            Surface::Device(slot) => self
                .device_view(slot)
                .and_then(|view| view.read(cx).title()),
            Surface::AgentBrowser(slot) => self
                .open
                .as_ref()
                .and_then(|open| self.agent_browsers.view(&(open.thread.id.clone(), slot)))
                .and_then(|view| view.read(cx).url())
                .and_then(crate::browser_view::host),
            Surface::Thread(slot) => self.thread_tab_title(slot),
            _ => None,
        };
        named.unwrap_or_else(|| surface.label().into())
    }

    /// The panel with its tabs, or `None` while it is closed.
    pub(super) fn render_right_panel(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if let Some(panel) = self.page_panel().filter(|panel| panel.shown) {
            return self.render_page_panel(panel, window, cx);
        }
        Some(self.render_tabs(self.shown_tabs()?, window, cx))
    }

    /// The docked panel as it was, for the moment it takes to slide out. A
    /// view that lives on elsewhere is left out: one view, one place.
    pub(super) fn render_leaving_panel(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if let Some(panel) = self.page_panel() {
            return (panel.any && !panel.shown)
                .then(|| self.render_page_panel(panel, window, cx))
                .flatten();
        }
        let tabs = self.right.tabs.get(&self.open.as_ref()?.thread.id)?;
        if tabs.open
            || matches!(
                tabs.active,
                Some(
                    Surface::Browser
                        | Surface::Terminal
                        | Surface::Device(_)
                        | Surface::AgentBrowser(_)
                )
            )
        {
            return None;
        }
        Some(self.render_tabs(tabs, window, cx))
    }

    /// What was opened from the page on screen.
    fn render_page_panel(
        &self,
        panel: PanelState,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let page = self.shown_page()?.clone();
        let (strip, content) =
            page.update(cx, |page, cx| (page.render_tabs(cx), page.render_detail()));
        Some(self.panel_column(strip, content, panel.maximized, window, cx))
    }

    fn render_tabs(&self, tabs: &Tabs, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let view = |view: Option<AnyElement>| view.unwrap_or_else(|| div().into_any_element());
        let content = match tabs.active {
            None => self.render_launcher(cx),
            Some(Surface::Browser) => view(
                self.browser
                    .as_ref()
                    .map(|(view, _)| view.clone().into_any_element()),
            ),
            Some(Surface::Terminal) => view(self.render_terminal(cx)),
            Some(Surface::Files | Surface::File(_)) => view(
                self.file_explorer
                    .as_ref()
                    .map(|(view, _)| view.clone().into_any_element()),
            ),
            Some(Surface::Diff) => view(
                self.review
                    .as_ref()
                    .map(|(view, _)| view.clone().into_any_element()),
            ),
            Some(Surface::PullRequest) => view(
                self.pr_view
                    .as_ref()
                    .map(|(view, _)| view.clone().into_any_element()),
            ),
            Some(Surface::Device(slot)) => view(
                self.device_view(slot)
                    .map(|view| view.clone().into_any_element()),
            ),
            Some(Surface::AgentBrowser(slot)) => view(
                self.open
                    .as_ref()
                    .and_then(|open| self.agent_browsers.view(&(open.thread.id.clone(), slot)))
                    .map(|view| view.clone().into_any_element()),
            ),
            Some(Surface::Linked) => self.render_linked_panel(cx),
            Some(Surface::Subagents) => self.render_subagents_panel(cx),
            Some(Surface::Thread(slot)) => view(self.render_thread_tab(slot, cx)),
            Some(Surface::SideChat) => view(self.render_side_chat(cx)),
        };
        let strip = self.render_tab_strip(tabs, cx).into_any_element();
        self.panel_column(strip, content, tabs.maximized, window, cx)
    }

    /// The panel's header with the tabs `strip`, over `content`.
    fn panel_column(
        &self,
        strip: AnyElement,
        content: AnyElement,
        maximized: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let size_label = if maximized {
            "Restore panel size"
        } else {
            "Maximize panel"
        };
        let header = h_flex()
            .when(maximized && !self.sidebar_open, |this| {
                this.child(self.sidebar_toggle(cx))
            })
            .child(strip)
            .child(
                header::icon_button(
                    "panel-size",
                    if maximized {
                        IconName::Minimize2
                    } else {
                        IconName::Maximize2
                    },
                )
                .toggled(maximized)
                .selected(maximized)
                .accessibility_label(size_label)
                .tooltip_with_action(size_label, &TogglePanelSize, Some(KEY_CONTEXT))
                .on_click(cx.listener(|this, _, window, cx| this.toggle_panel_size(window, cx))),
            )
            .children(self.panel_toggles(cx));
        v_flex()
            .id("right-panel")
            .test_support()
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .bg(cx.theme().background)
            .child(header::column_header(
                "right-panel-header",
                maximized && !self.sidebar_open,
                true,
                header,
                window,
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .overflow_hidden()
                    .child(content),
            )
            .into_any_element()
    }

    fn render_tab_strip(&self, tabs: &Tabs, cx: &mut Context<Self>) -> Div {
        // Zero until the strip was drawn once.
        let overflow = self.right.strip.max_offset().x > px(0.);
        let scroll = |by: f32| {
            cx.listener(move |this, _, _, cx| {
                let strip = &this.right.strip;
                let mut offset = strip.offset();
                let step = strip.bounds().size.width * 0.8 * by;
                offset.x = (offset.x + step).clamp(-strip.max_offset().x, px(0.));
                strip.set_offset(offset);
                cx.notify();
            })
        };
        let (scroll_left, scroll_right) = (scroll(1.), scroll(-1.));
        let add = Button::new("panel-add")
            .ghost()
            .xsmall()
            .flex_none()
            .icon(IconName::Plus)
            .accessibility_label("Add panel surface")
            .tooltip_with_action("Add panel surface", &NewPanelTab, Some(KEY_CONTEXT))
            .on_click(cx.listener(|this, _, window, cx| this.open_add_menu(window, cx)));
        let below = self.right.add_menu_at.clone();
        let add = div()
            .flex_none()
            .on_prepaint(move |bounds, _, _| {
                below.set(bounds.bottom_left() + gpui_kit::point(px(0.), px(6.)))
            })
            .child(add);
        h_flex()
            .flex_1()
            .min_w_0()
            .gap_1()
            .child(
                h_flex()
                    .id("panel-tabs")
                    .role(gpui_kit::Role::TabList)
                    .aria_label("Panel tabs")
                    .min_w_0()
                    .gap_1()
                    .overflow_x_scroll()
                    .on_scroll(scrolls_sideways)
                    .track_scroll(&self.right.strip)
                    .children(tabs.all.iter().map(|tab| self.render_tab(*tab, tabs, cx)))
                    // The launcher offers the same surfaces already.
                    .when(tabs.active.is_some(), |this| this.child(add)),
            )
            .when(overflow, |this| {
                this.child(div().flex_1())
                    .child(
                        Button::new("panel-tabs-left")
                            .ghost()
                            .xsmall()
                            .icon(IconName::ChevronLeft)
                            .accessibility_label("Scroll tabs left")
                            .tooltip("Scroll tabs left")
                            .on_click(scroll_left),
                    )
                    .child(
                        Button::new("panel-tabs-right")
                            .ghost()
                            .xsmall()
                            .icon(IconName::ChevronRight)
                            .accessibility_label("Scroll tabs right")
                            .tooltip("Scroll tabs right")
                            .on_click(scroll_right),
                    )
            })
    }

    /// One tab. Its icon turns into the close button under the pointer.
    fn render_tab(
        &self,
        tab: Surface,
        tabs: &Tabs,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let title = self.surface_title(tab, cx);
        let active = tabs.active == Some(tab);
        let (icon, preview, unsaved) = match tab {
            Surface::File(id) => (
                crate::file_explorer::file_icon(&title),
                tabs.files.get(&id).is_some_and(|file| file.preview),
                self.file_tab_unsaved(id, cx),
            ),
            _ => (tab.icon(), false, false),
        };
        let hover = SharedString::from(format!("panel-tab-group-{}", tab.id()));
        let (line, ring) = (theme.primary, theme.ring);
        let (accent, foreground) = (theme.accent, theme.foreground);
        let dragged = DraggedTab {
            surface: tab,
            title: title.clone(),
        };
        h_flex()
            .id(SharedString::from(format!("panel-tab-{}", tab.id())))
            .test_support()
            .group(hover.clone())
            .role(gpui_kit::Role::Tab)
            .aria_label(title.clone())
            .aria_selected(active)
            .when_some(self.right.tab_focus.get(&tab), |this, focus| {
                this.track_focus(focus)
            })
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                this.tab_key(tab, event, window, cx)
            }))
            .relative()
            .flex_none()
            .h(px(24.))
            .max_w(px(144.))
            .border_1()
            .border_color(gpui_kit::transparent_black())
            .focus_visible(move |style| style.border_color(ring))
            .pl(px(5.))
            .pr(px(7.))
            .gap_1()
            .items_center()
            .rounded(px(6.))
            .text_xs()
            .cursor_pointer()
            .map(|this| {
                if active {
                    this.bg(accent).text_color(foreground)
                } else {
                    this.text_color(theme.muted_foreground)
                        .hover(move |style| style.bg(accent.opacity(0.6)).text_color(foreground))
                }
            })
            .child(
                div()
                    .relative()
                    .flex_none()
                    .size(px(16.))
                    .child(
                        h_flex()
                            .size_full()
                            .items_center()
                            .justify_center()
                            .group_hover(hover.clone(), |style| style.invisible())
                            .child(Icon::new(icon).size(px(12.))),
                    )
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .invisible()
                            .group_hover(hover, |style| style.visible())
                            .child(
                                Button::new(SharedString::from(format!(
                                    "panel-tab-close-{}",
                                    tab.id()
                                )))
                                .ghost()
                                .xsmall()
                                .size(px(16.))
                                .icon(Icon::new(IconName::X).size(px(12.)))
                                .accessibility_label(format!("Close {title}"))
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        cx.stop_propagation();
                                        this.close_surface(tab, window, cx)
                                    },
                                )),
                            ),
                    ),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .when(preview, |this| this.italic())
                    .child(title),
            )
            .when(unsaved, |this| {
                this.child(
                    div()
                        .id("panel-tab-unsaved")
                        .test_support()
                        .aria_label("Unsaved changes")
                        .flex_none()
                        .size(px(6.))
                        .rounded_full()
                        .bg(foreground),
                )
            })
            // Else the title bar behind takes a drag or a double click as its own.
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                cx.stop_propagation();
                if let (Surface::File(id), true) = (tab, event.click_count() > 1)
                    && let Some(tabs) = this.tabs_mut()
                {
                    tabs.keep(id);
                }
                this.open_surface(tab, window, cx);
                this.focus_file(window, cx);
            }))
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(move |this, _, window, cx| this.close_surface(tab, window, cx)),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.open_tab_menu(tab, event.position, window, cx)
                }),
            )
            .on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
            .drag_over::<DraggedTab>(move |style, _, _, _| style.border_l_2().border_color(line))
            .on_drop(cx.listener(move |this, dragged: &DraggedTab, _, cx| {
                if let Some(tabs) = this.tabs_mut() {
                    tabs.move_to(dragged.surface, tab);
                }
                cx.notify();
            }))
    }

    fn focus_tab(&self, tab: Surface, window: &mut Window, cx: &mut App) {
        if let Some(focus) = self.right.tab_focus.get(&tab) {
            focus.focus(window, cx);
        }
    }

    /// The keys of a focused tab: the arrows, Home and End move between the
    /// tabs, Delete closes, and Shift+F10 opens the menu.
    fn tab_key(
        &mut self,
        tab: Surface,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(all) = self.shown_tabs().map(|tabs| tabs.all.clone()) else {
            return;
        };
        let Some(ix) = all.iter().position(|other| *other == tab) else {
            return;
        };
        let (key, len) = (&event.keystroke, all.len());
        let to = match key.key.as_str() {
            "f10" if key.modifiers.shift => {
                let strip = &self.right.strip;
                let at = strip.bounds_for_item(ix).unwrap_or_default().bottom_left();
                self.open_tab_menu(tab, at + strip.offset(), window, cx);
                return cx.stop_propagation();
            }
            _ if key.modifiers.modified() => return,
            "left" => (ix + len - 1) % len,
            "right" => (ix + 1) % len,
            "home" => 0,
            "end" => len - 1,
            "delete" | "backspace" => {
                self.close_surface(tab, window, cx);
                if let Some(next) = self.surface() {
                    self.focus_tab(next, window, cx);
                }
                return cx.stop_propagation();
            }
            _ => return,
        };
        cx.stop_propagation();
        self.open_surface(all[to], window, cx);
        self.focus_tab(all[to], window, cx);
    }

    /// The surfaces to open, while the panel has no tab.
    fn render_launcher(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let accent = theme.accent.opacity(0.6);
        let available = self.available_surfaces();
        let highlighted = self
            .right
            .highlighted
            .and_then(|ix| available.get(ix).copied());
        v_flex()
            .id("surface-launcher")
            .test_support()
            .track_focus(&self.right.launcher)
            .role(gpui_kit::Role::ListBox)
            .aria_label("Open a surface")
            .on_key_down(cx.listener(Self::launcher_key))
            .size_full()
            .overflow_y_scroll()
            .px_6()
            .pb(px(theme::layout::TOPBAR_H_PX))
            .items_center()
            .child(div().flex_1())
            .child(
                v_flex()
                    .flex_none()
                    .w_full()
                    .max_w(px(320.))
                    .py_6()
                    .gap_0p5()
                    .child(
                        div()
                            .mb_3()
                            .text_center()
                            .text_sm()
                            .font_medium()
                            .child("Open a surface"),
                    )
                    .children(Surface::OFFERED.into_iter().map(|surface| {
                        let reason = self.surface_unavailable(surface);
                        let row = h_flex()
                            .id(SharedString::from(format!("surface-{}", surface.id())))
                            .test_support()
                            .role(gpui_kit::Role::ListBoxOption)
                            .aria_label(surface.label())
                            .aria_selected(highlighted == Some(surface))
                            .when(highlighted == Some(surface), |row| {
                                row.aria_active_descendant()
                            })
                            .h(px(32.))
                            .px_2p5()
                            .gap_2p5()
                            .items_center()
                            .rounded(theme.radius)
                            .text_sm()
                            .child(Icon::new(surface.icon()).size(px(16.)))
                            .child(div().flex_1().min_w_0().truncate().child(surface.label()))
                            .child(Kbd::label(surface.letter()));
                        match reason {
                            Some(reason) => row
                                .opacity(0.5)
                                .aria_description(reason)
                                .tooltip(move |window, cx| Tooltip::new(reason).build(window, cx)),
                            None => row
                                .cursor_pointer()
                                .when(highlighted == Some(surface), |row| row.bg(accent))
                                .hover(move |style| style.bg(accent))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.open_surface(surface, window, cx)
                                })),
                        }
                    })),
            )
            .child(div().flex_1())
            .into_any_element()
    }

    fn available_surfaces(&self) -> Vec<Surface> {
        Surface::OFFERED
            .into_iter()
            .filter(|surface| self.surface_unavailable(*surface).is_none())
            .collect()
    }

    /// The surface whose letter `event` types, if it can be opened.
    fn surface_for_key(&self, event: &KeyDownEvent) -> Option<Surface> {
        let key = &event.keystroke;
        if key.modifiers.modified() {
            return None;
        }
        self.available_surfaces()
            .into_iter()
            .find(|surface| surface.letter().eq_ignore_ascii_case(&key.key))
    }

    fn launcher_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let available = self.available_surfaces();
        let len = available.len();
        let at = self.right.highlighted.filter(|ix| *ix < len);
        let surface = match event.keystroke.key.as_str() {
            _ if len == 0 || event.keystroke.modifiers.modified() => return,
            "down" | "right" => {
                self.right.highlighted = Some(at.map_or(0, |ix| (ix + 1) % len));
                None
            }
            "up" | "left" => {
                self.right.highlighted = Some(at.map_or(len - 1, |ix| (ix + len - 1) % len));
                None
            }
            "enter" => at.map(|ix| available[ix]),
            _ => match self.surface_for_key(event) {
                Some(surface) => Some(surface),
                None => return,
            },
        };
        cx.stop_propagation();
        if let Some(surface) = surface {
            self.open_surface(surface, window, cx);
        }
        cx.notify();
    }

    /// Shows `build`'s menu at `at` until it is dismissed.
    fn open_panel_menu(
        &mut self,
        letters: bool,
        at: gpui_kit::Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
        build: impl FnOnce(PopupMenu) -> PopupMenu + 'static,
    ) {
        let Some(thread) = self.open.as_ref().map(|open| open.thread.id.clone()) else {
            return;
        };
        let before = window.focused(cx);
        let menu = PopupMenu::build(window, cx, |menu, _, _| build(menu));
        menu.focus_handle(cx).focus(window, cx);
        let dismissed = cx.subscribe_in(
            &menu,
            window,
            move |this, menu, _: &DismissEvent, window, cx| {
                this.right.menu = None;
                this.sync_browser_visibility(cx);
                // An item that focused something else keeps it.
                if menu.focus_handle(cx).contains_focused(window, cx) {
                    match before.as_ref().filter(|before| before.is_rendered(window)) {
                        Some(before) => before.focus(window, cx),
                        None => this.focus_content(window, cx),
                    }
                }
                cx.notify();
            },
        );
        self.right.menu = Some(OpenMenu {
            thread,
            menu,
            letters,
            at,
            _dismissed: dismissed,
        });
        self.sync_browser_visibility(cx);
        cx.notify();
    }

    fn open_add_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let at = self.right.add_menu_at.get();
        let owner = cx.entity().downgrade();
        let items = Surface::OFFERED.map(|surface| (surface, self.surface_unavailable(surface)));
        self.open_panel_menu(true, at, window, cx, move |menu| {
            items.into_iter().fold(menu, |menu, (surface, reason)| {
                let owner = owner.clone();
                menu.item(
                    PopupMenuItem::element(move |_, cx| {
                        let muted = cx.theme().muted_foreground;
                        h_flex()
                            .flex_1()
                            .min_w(px(160.))
                            .gap_2()
                            .items_center()
                            .child(
                                Icon::new(surface.icon())
                                    .size_4()
                                    .text_color(muted.opacity(0.8)),
                            )
                            .child(div().flex_1().child(surface.label()))
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                    .text_color(muted)
                                    .child(surface.letter()),
                            )
                    })
                    .accessibility_label(surface.label())
                    .disabled(reason.is_some())
                    .on_click(move |_, window, cx| {
                        let _ = owner.update(cx, |this, cx| this.add_surface(surface, window, cx));
                    }),
                )
            })
        });
    }

    /// The menu for a new tab, under the strip. For the shortcut.
    pub(super) fn new_panel_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.covered(cx) {
            return;
        }
        match self.shown_tabs() {
            None => self.toggle_right_panel(window, cx),
            Some(tabs) if tabs.active.is_none() => self.right.launcher.focus(window, cx),
            Some(_) => self.open_add_menu(window, cx),
        }
    }

    /// The rows of a tab's menu, as T3 Code orders them.
    fn tab_entries(&self, tab: Surface, owner: &WeakEntity<Self>) -> Vec<Entry> {
        let Some(tabs) = self.shown_tabs() else {
            return Vec::new();
        };
        let Some(ix) = tabs.all.iter().position(|other| *other == tab) else {
            return Vec::new();
        };
        let (alone, last) = (tabs.all.len() == 1, ix + 1 == tabs.all.len());
        let kept: Vec<Surface> = tabs.all[..=ix].to_vec();
        let close = |label: &'static str, keep: Rc<dyn Fn(Surface) -> bool>| {
            let owner = owner.clone();
            Entry::new(label).run(move |window, cx| {
                let _ = owner.update(cx, |this, cx| {
                    let keep = keep.clone();
                    this.close_surfaces(move |tab| keep(tab), window, cx)
                });
            })
        };
        let mut rows = Vec::new();
        if let Surface::File(id) = tab
            && let Some(file) = tabs.files.get(&id)
        {
            if file.preview {
                let owner = owner.clone();
                rows.push(Entry::new("Keep open").run(move |_, cx| {
                    let _ = owner.update(cx, |this, cx| {
                        if let Some(tabs) = this.tabs_mut() {
                            tabs.keep(id);
                        }
                        cx.notify();
                    });
                }));
            }
            // A tab's path starts at the chat's folder.
            let root = self.open.as_ref().map(|open| open.workdir.clone());
            let path = root.unwrap_or_default().join(&file.path);
            rows.push(Entry::copy("Copy path", path.display().to_string()));
        }
        rows.extend([
            close("Close", Rc::new(move |other| other != tab)),
            close("Close others", Rc::new(move |other| other == tab)).disabled(alone),
            close(
                "Close to the right",
                Rc::new(move |other| kept.contains(&other)),
            )
            .disabled(last),
            close("Close all", Rc::new(|_| false)),
        ]);
        rows
    }

    fn open_tab_menu(
        &mut self,
        tab: Surface,
        at: gpui_kit::Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rows = self.tab_entries(tab, &cx.entity().downgrade());
        if rows.is_empty() {
            return;
        }
        self.open_panel_menu(false, at, window, cx, move |menu| {
            rows.iter()
                .fold(menu, |menu, row| menu.item(menus::row(row)))
        });
    }

    /// The open menu of the panel, over everything else.
    pub(super) fn render_panel_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let OpenMenu {
            menu, at, letters, ..
        } = self.right.menu.as_ref()?;
        let (menu, letters) = (menu.clone(), *letters);
        Some(
            deferred(
                anchored()
                    .position(*at)
                    .snap_to_window_with_margin(px(8.))
                    .child(
                        div()
                            .occlude()
                            .capture_key_down(cx.listener(
                                move |this, event: &KeyDownEvent, window, cx| {
                                    if letters && let Some(surface) = this.surface_for_key(event) {
                                        cx.stop_propagation();
                                        this.right.menu = None;
                                        this.areas.dock.focus(window, cx);
                                        this.add_surface(surface, window, cx);
                                    }
                                },
                            ))
                            .child(menu),
                    ),
            )
            .with_priority(2)
            .into_any_element(),
        )
    }

    /// The panel lying over the chat in a narrow window.
    pub(super) fn render_floating_panel(
        &self,
        panel: AnyElement,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let width =
            theme::layout::right_dock_w().min(window.viewport_size().width - px(SHEET_MARGIN_W));
        div()
            .absolute()
            .inset_0()
            .child(
                div()
                    .id("right-panel-backdrop")
                    .test_support()
                    .absolute()
                    .inset_0()
                    .occlude()
                    .bg(cx.theme().background.opacity(0.6))
                    .on_click(
                        cx.listener(|this, _, window, cx| this.close_right_panel(window, cx)),
                    ),
            )
            .child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .right_0()
                    .w(width)
                    .occlude()
                    .border_l_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().background)
                    .shadow_lg()
                    .track_focus(&self.areas.dock)
                    // What has the focus in the sheet sees the key first.
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                        if event.keystroke.key == "escape" {
                            cx.stop_propagation();
                            this.close_right_panel(window, cx);
                        }
                    }))
                    .child(panel)
                    .reveal("right-panel-sheet"),
            )
            .into_any_element()
    }
}

impl Workspace {
    /// Whether the open chat's panel is out with `surface` in front.
    pub(super) fn chat_panel_shows(&self, surface: Surface) -> bool {
        self.open
            .as_ref()
            .and_then(|open| self.right.tabs.get(&open.thread.id))
            .is_some_and(|tabs| tabs.open && tabs.active == Some(surface))
    }
}

#[cfg(test)]
mod tests {
    use super::shortcuts::tests::window_with_chats;
    use super::*;
    use gpui_kit::{TestAppContext, size, test::TestWindowExt as _};

    fn tabs(all: &[Surface], active: Surface) -> Tabs {
        Tabs {
            open: true,
            all: all.to_vec(),
            active: Some(active),
            maximized: true,
            ..Tabs::default()
        }
    }

    #[test]
    fn closing_a_tab_shows_its_neighbour_and_the_last_one_closes_the_panel() {
        use Surface::*;
        let mut open = tabs(&[Browser, Files, Diff], Files);
        open.retain(|tab| tab != Files);
        assert_eq!(open.active, Some(Diff));
        open.retain(|tab| tab != Diff);
        assert_eq!(open.active, Some(Browser));
        assert!(open.open && open.maximized);
        open.retain(|_| false);
        assert_eq!(open.active, None);
        assert!(!open.open && !open.maximized);

        // A tab in the background goes without moving the one on show.
        let mut open = tabs(&[Browser, Files, Diff], Diff);
        open.retain(|tab| tab != Browser);
        assert_eq!(open.active, Some(Diff));
    }

    #[test]
    fn a_dragged_tab_takes_the_place_of_the_one_it_lands_on() {
        use Surface::*;
        let mut open = tabs(&[Browser, Files, Diff], Files);
        open.move_to(Browser, Diff);
        assert_eq!(open.all, [Files, Diff, Browser]);
        open.move_to(Browser, Files);
        assert_eq!(open.all, [Browser, Files, Diff]);
        open.move_to(Device(1), Files);
        assert_eq!(open.all, [Browser, Files, Diff]);
    }

    #[gpui_kit::test]
    fn a_letter_opens_a_surface_and_each_chat_keeps_its_tabs(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two"]);
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            window.click("toggle-right-panel", app);
            window.render_frame(app);
            assert!(window.try_find("surface-launcher").is_some());
            window.press("f", app);
            window.render_frame(app);
            assert_eq!(owner.read(app).surface(), Some(Surface::Files));
            assert!(window.try_find("panel-tab-files").is_some());

            owner.update(app, |view, cx| view.open_thread(&ids[1], window, cx));
            assert!(!owner.read(app).right_panel_shown());
            owner.update(app, |view, cx| view.open_thread(&ids[0], window, cx));
            assert_eq!(owner.read(app).surface(), Some(Surface::Files));
        })
        .unwrap();
    }

    /// `cmd-w` on macOS, `ctrl-w` elsewhere.
    fn main_key(key: &str) -> String {
        let main = if cfg!(target_os = "macos") {
            "cmd"
        } else {
            "ctrl"
        };
        format!("{main}-{key}")
    }

    #[gpui_kit::test]
    fn typed_text_outlives_its_tab_and_a_visit_to_another_chat(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two"]);
        let message = |app: &App| {
            let view = owner.read(app).review.as_ref().unwrap().0.read(app);
            view.commit_message().read(app).value().to_string()
        };
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                view.open_surface(Surface::Diff, window, cx);
                let review = view.review.as_ref().unwrap().0.clone();
                let input = review.read(cx).commit_message().clone();
                input.update(cx, |state, cx| {
                    state.set_value("Half a thought", window, cx)
                });
                view.close_surface(Surface::Diff, window, cx);
                assert!(view.review.is_none());
                view.open_surface(Surface::Diff, window, cx);
            });
            assert_eq!(message(app), "Half a thought");
            owner.update(app, |view, cx| {
                view.open_thread(&ids[1], window, cx);
                view.open_thread(&ids[0], window, cx);
            });
            assert_eq!(message(app), "Half a thought");
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_file_tab_comes_back_with_its_file(cx: &mut TestAppContext) {
        let (owner, window, ids, dirs) = window_with_chats(cx, &["One", "Two"]);
        let file = dirs[1].path().join("notes.md");
        std::fs::write(&file, "Hello").unwrap();
        let title = |app: &App| {
            let owner = owner.read(app);
            owner.surface_title(owner.surface().unwrap(), app)
        };
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                view.open_preview(Some(file.clone()), window, cx);
                view.open_thread(&ids[1], window, cx);
                view.open_thread(&ids[0], window, cx);
            });
            assert_eq!(title(app), "notes.md");
            owner.update(app, |view, cx| {
                let tab = view.surface().unwrap();
                view.close_surface(tab, window, cx)
            });
            window.render_frame(app);
            // Not from a page over the chat.
            owner.update(app, |view, _| view.panel = Panel::Settings);
            window.press(&main_key("shift-t"), app);
            owner.update(app, |view, _| {
                assert_eq!(view.panel, Panel::Settings);
                view.panel = Panel::Chat;
            });
            window.press(&main_key("shift-t"), app);
            window.render_frame(app);
            assert_eq!(title(app), "notes.md");
            // The next file picked in the tree takes the preview tab.
            let explorer = owner.read(app).file_explorer.as_ref().unwrap().0.clone();
            explorer.update(app, |_, cx| {
                cx.emit(crate::file_explorer::FileExplorerEvent::Open {
                    rel: "other.md".into(),
                    kept: false,
                })
            });
        })
        .unwrap();
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                view.open_thread(&ids[1], window, cx);
                view.open_thread(&ids[0], window, cx);
            });
            assert_eq!(title(app), "other.md");
        })
        .unwrap();
    }

    /// The next shortcut has to work after whatever had the focus went away.
    #[gpui_kit::test]
    fn shortcuts_keep_working_as_the_panel_changes(cx: &mut TestAppContext) {
        let (owner, window, _ids, _dirs) = window_with_chats(cx, &["One"]);
        cx.run_until_parked();
        let mut press = |key: &str| {
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                window.press(key, app);
                window.render_frame(app);
            })
            .unwrap();
            cx.run_until_parked();
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                let view = owner.read(app);
                (view.surface(), view.right_panel_maximized())
            })
            .unwrap()
        };
        use Surface::*;
        // From the composer to the launcher, and from there to a surface.
        assert_eq!(press(&main_key("alt-b")), (None, false));
        assert_eq!(press("f"), (Some(Files), false));
        assert_eq!(press(&main_key("t")), (Some(Files), false));
        assert_eq!(press("m"), (Some(Device(1)), false));
        assert_eq!(press(&main_key("alt-e")), (Some(Device(1)), true));
        assert_eq!(press(&main_key("alt-e")), (Some(Device(1)), false));
        assert_eq!(press(&main_key("alt-e")), (Some(Device(1)), true));
        // Escape puts the menu away and gives the focus back.
        press(&main_key("t"));
        press("escape");
        assert_eq!(press(&main_key("alt-e")), (Some(Device(1)), false));
    }

    #[gpui_kit::test]
    fn tabs_take_the_pointer_and_the_keyboard(cx: &mut TestAppContext) {
        let (owner, window, _ids, _dirs) = window_with_chats(cx, &["One"]);
        use Surface::*;
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                for surface in [Files, Device(1), Subagents] {
                    view.open_surface(surface, window, cx);
                }
            });
            window.render_frame(app);
            // The title bar behind the tabs would move the window instead.
            window.drag_to("panel-tab-files", "panel-tab-subagents", app);
            window.render_frame(app);
            let order = |app: &App| owner.read(app).shown_tabs().unwrap().all.clone();
            assert_eq!(order(app), [Device(1), Subagents, Files]);
            window.click("panel-tab-device", app);
            window.render_frame(app);
            assert_eq!(owner.read(app).surface(), Some(Device(1)));

            let focus = owner.read(app).right.tab_focus[&Device(1)].clone();
            focus.focus(window, app);
            window.render_frame(app);
            window.press("left", app);
            window.render_frame(app);
            assert_eq!(owner.read(app).surface(), Some(Files));
            window.press("right", app);
            window.render_frame(app);
            assert_eq!(owner.read(app).surface(), Some(Device(1)));
            window.press("delete", app);
            window.render_frame(app);
            assert_eq!(order(app), [Subagents, Files]);
            window.press("shift-f10", app);
            window.render_frame(app);
            assert!(owner.read(app).right.menu.is_some());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn the_strip_keeps_the_keyboard_for_delete_and_the_arrows(cx: &mut gpui_kit::TestAppContext) {
        use super::super::shortcuts::tests::window_with_chats;
        use gpui_kit::test::TestWindowExt as _;
        let (owner, window, _ids, _dirs) = window_with_chats(cx, &["One"]);
        let dir = cx.read(|app| owner.read(app).open.as_ref().unwrap().workdir.clone());
        for name in ["a.txt", "b.txt", "c.txt"] {
            std::fs::write(dir.join(name), "old").unwrap();
        }
        let mut step = |act: &dyn Fn(&mut Window, &mut App)| {
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                act(window, app);
            })
            .unwrap();
            cx.run_until_parked();
        };
        let focus_of = |app: &App, ix: usize| {
            let view = owner.read(app);
            let tab = view.shown_tabs().unwrap().all[ix];
            view.right.tab_focus[&tab].clone()
        };
        step(&|window, app| {
            owner.update(app, |view, cx| {
                for name in ["a.txt", "b.txt", "c.txt"] {
                    view.open_file_tab(name.as_ref(), true, window, cx);
                }
            });
        });
        step(&|_, _| {});
        step(&|window, app| focus_of(app, 2).focus(window, app));
        for key in ["left", "right", "delete"] {
            step(&|window, app| window.press(key, app));
            step(&|_, _| {});
            step(&|_, _| {});
        }
        step(&|window, app| {
            assert!(focus_of(app, 1).is_focused(window), "the next tab");
            window.press("delete", app);
        });
        step(&|_, _| {});
        step(&|window, app| {
            assert!(focus_of(app, 0).is_focused(window));
            // Enter goes into the file.
            window.press("enter", app);
        });
        step(&|_, _| {});
        step(&|_, _| {});
        step(&|window, app| window.input("typed ", app));
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(600));
        cx.run_until_parked();
        let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap();
        assert_eq!(
            [read("a.txt"), read("b.txt"), read("c.txt")],
            ["typed old", "old", "old"]
        );
    }

    #[gpui_kit::test]
    fn a_menu_goes_with_its_chat_and_the_palette_keeps_the_tabs(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two"]);
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                view.open_surface(Surface::Files, window, cx);
                view.open_thread(&ids[1], window, cx);
                view.open_surface(Surface::Files, window, cx);
                view.open_thread(&ids[0], window, cx);
                view.new_panel_tab(window, cx);
                assert!(view.right.menu.is_some());
                view.open_thread(&ids[1], window, cx);
            });
            window.render_frame(app);
            assert!(owner.read(app).right.menu.is_none());
            owner.update(app, |view, cx| view.open_command_palette(window, cx));
            window.render_frame(app);
            window.press(&main_key("w"), app);
            window.press(&main_key("t"), app);
            window.render_frame(app);
            assert_eq!(owner.read(app).surface(), Some(Surface::Files));
            assert!(owner.read(app).right.menu.is_none());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_covered_chat_still_shows_what_belongs_to_it(cx: &mut TestAppContext) {
        // Starts a real shell.
        cx.executor().allow_parking();
        let (owner, window, _ids, _dirs) = window_with_chats(cx, &["One"]);
        cx.run_until_parked();
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                view.open_surface(Surface::Files, window, cx);
                view.toggle_panel_size(window, cx);
                // Not a Git repository, which the notice says.
                view.toggle_surface(Surface::Diff, window, cx);
                assert_eq!(view.surface(), Some(Surface::Files));
            });
            window.render_frame(app);
            assert!(window.try_find("toasts").is_some());
            owner.update(app, |view, cx| view.toggle_terminal(window, cx));
            assert!(owner.read(app).terminal_open);
            assert!(!owner.read(app).right_panel_maximized());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn the_terminal_is_in_one_place_at_a_time(cx: &mut TestAppContext) {
        // Starts a real shell.
        cx.executor().allow_parking();
        let (owner, window, _ids, _dirs) = window_with_chats(cx, &["One"]);
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                view.toggle_terminal(window, cx);
                assert!(view.terminal_open);
                view.open_surface(Surface::Terminal, window, cx);
                assert!(!view.terminal_open);
                view.toggle_terminal(window, cx);
                assert!(view.terminal_open);
                assert_eq!(view.surface(), None);
            });
        })
        .unwrap();
        // Lying over the chat, the panel's shell keeps the focus it got.
        cx.simulate_window_resize(window, size(px(900.), px(640.)));
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            owner.update(app, |view, cx| {
                view.open_surface(Surface::Terminal, window, cx)
            });
            window.render_frame(app);
            window.render_frame(app);
            let shell = owner.read(app).active_terminal_view().unwrap();
            assert!(shell.read(app).focus_handle().is_focused(window));
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_narrow_window_lays_the_panel_over_the_chat(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two"]);
        cx.simulate_window_resize(window, size(px(900.), px(640.)));
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                view.open_surface(Surface::Files, window, cx);
                view.open_thread(&ids[1], window, cx);
            });
            window.render_frame(app);
            assert!(window.try_find("right-panel-backdrop").is_none());
            // The covered message box must not take what is typed.
            owner.update(app, |view, cx| view.open_thread(&ids[0], window, cx));
            window.render_frame(app);
            window.render_frame(app);
            assert!(window.try_find("right-panel-backdrop").is_some());
            assert_eq!(owner.read(app).focused_area(window, app), Some(Area::Dock));
            window.press("escape", app);
            window.render_frame(app);
            assert!(!owner.read(app).right_panel_shown());
            owner.update(app, |view, cx| {
                view.open_surface(Surface::Files, window, cx)
            });
            window.render_frame(app);
            owner.update(app, |view, cx| view.toggle_panel_size(window, cx));
            window.render_frame(app);
            assert!(window.try_find("right-panel-backdrop").is_none());
            assert!(window.try_find("right-panel").is_some());
            owner.update(app, |view, cx| view.uncover_chat(window, cx));
            assert!(!owner.read(app).right_panel_shown());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_file_tabs_menu_has_t3_codes_rows(cx: &mut TestAppContext) {
        let (owner, window, _, _dirs) = window_with_chats(cx, &["One"]);
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                view.open_file_tab(std::path::Path::new("a.txt"), false, window, cx);
            });
            let entity = owner.downgrade();
            let view = owner.read(app);
            let tab = view.surface().unwrap();
            let rows = view.tab_entries(tab, &entity);
            let file = view.open.as_ref().unwrap().workdir.join("a.txt");
            assert_eq!(
                crate::menus::outline(&rows),
                [
                    "Keep open",
                    "Copy path",
                    "Close",
                    "Close others (off)",
                    "Close to the right (off)",
                    "Close all",
                ]
            );
            rows[1].run.as_ref().unwrap()(window, app);
            assert_eq!(
                app.read_from_clipboard().and_then(|item| item.text()),
                Some(file.display().to_string())
            );
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn the_menu_of_the_add_button_opens_below_it(cx: &mut gpui_kit::TestAppContext) {
        let (owner, window, _ids, _dirs) = window_with_chats(cx, &["One"]);
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                view.open_surface(Surface::Files, window, cx)
            });
            window.render_frame(app);
            window.click("panel-add", app);
            let button = window.find("panel-add").bounds();
            let at = owner.read(app).right.menu.as_ref().unwrap().at;
            assert_eq!(at.x, button.left());
            assert!(at.y > button.bottom());
        })
        .unwrap();
    }
}
