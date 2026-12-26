//! The browser tabs agents drive, the requests their tools send, and the page
//! floating over the chat. A chat's agent reaches only the tabs made here for
//! that chat, never the user's own pane.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::{AsyncWindowContext, Task};
use perihelion_engine::{
    BridgeCall, BridgeReply, BrowserCommand, BrowserRequest, EVALUATE_BYTES, MAX_AGENT_TABS, Mask,
    SCREENSHOT_WIDTH, SNAPSHOT_TEXT, cut, page_block, page_json, parse_browser_request,
};
use serde_json::{Value, json};

use super::right_panel::Surface;
use super::util::base64_encode;
use super::*;
use crate::browser_view::{BrowserEvent, BrowserView, Picture};

const CLOSED: &str = "This browser tab is closed. Call preview_open.";
const NO_TAB: &str = "No active preview tab. Call preview_open first.";
const HUMAN: &str = "A human controls this browser tab. Wait until they release control.";
const TAKEN_OVER: &str = "Browser control changed. Take a fresh snapshot before trying again.";
const SILENT: &str = "The page did not answer in time. A busy script may be blocking it.";
const STOPPED: &str = "The user stopped this turn, so Perihelion ended this browser request.";
const UNCHECKED: &str = "Perihelion could not read which values of this page are secret, so it \
                         returns nothing from it.";
/// In place of a screenshot.
const WITHHELD: &str = "withheld: the page shows a filled-in password, card or one-time code field";
/// Looks at a page's answer and at a waiting condition this often.
const STEP: Duration = Duration::from_millis(20);
const RETRY: Duration = Duration::from_millis(100);
/// Size of the floating box, and the room the device box beside it takes.
const FLOAT: (f32, f32) = (420., 300.);
const DEVICE_FLOAT_W: f32 = 316.;

/// A chat and the slot of one of its agent's tabs.
type Key = (ThreadId, u8);

/// What floats over a chat.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Float {
    /// The user's own browser pane.
    Pane,
    Agent(u8),
}

impl Float {
    fn surface(self) -> Surface {
        match self {
            Self::Pane => Surface::Browser,
            Self::Agent(slot) => Surface::AgentBrowser(slot),
        }
    }
}

#[derive(Default)]
pub(super) struct AgentBrowsers {
    tabs: HashMap<Key, (Entity<BrowserView>, Subscription)>,
    /// The tab each chat's agent used last.
    current: HashMap<ThreadId, u8>,
    floating: HashMap<ThreadId, Float>,
    /// Takes the requests; dropped with the window, which hands them back.
    calls: Option<Task<()>>,
}

impl AgentBrowsers {
    pub(super) fn view(&self, key: &Key) -> Option<&Entity<BrowserView>> {
        self.tabs.get(key).map(|(view, _)| view)
    }

    pub(super) fn floating(&self, chat: &ThreadId) -> Option<Float> {
        self.floating.get(chat).copied()
    }

    /// Forgets a tab that closed; requests waiting on it end at once.
    pub(super) fn close(&mut self, key: &Key) {
        self.tabs.remove(key);
        if self.floating.get(&key.0) == Some(&Float::Agent(key.1)) {
            self.floating.remove(&key.0);
        }
        if self.current.get(&key.0) == Some(&key.1) {
            self.current.remove(&key.0);
            let other = self.slots(&key.0).last().copied();
            if let Some(other) = other {
                self.current.insert(key.0.clone(), other);
            }
        }
    }

    fn slots(&self, chat: &ThreadId) -> Vec<u8> {
        let mut slots: Vec<u8> = self
            .tabs
            .keys()
            .filter(|key| key.0 == *chat)
            .map(|key| key.1)
            .collect();
        slots.sort_unstable();
        slots
    }

    pub(super) fn drop_chats(&mut self, gone: impl Fn(&ThreadId) -> bool) {
        self.tabs.retain(|(chat, _), _| !gone(chat));
        self.current.retain(|chat, _| !gone(chat));
        self.floating.retain(|chat, _| !gone(chat));
    }
}

fn tab_id(slot: u8) -> String {
    format!("tab_{slot}")
}

fn text_block(text: String) -> Value {
    json!({"type": "text", "text": text})
}

/// The secrets a script answer listed, to hide in everything sent on; `None`
/// when the page script could not read them.
fn secrets_of(answer: &Value) -> Option<Vec<String>> {
    let found = answer["secrets"].as_array()?;
    Some(
        found
            .iter()
            .filter_map(|value| value.as_str().map(str::to_owned))
            .collect(),
    )
}

/// Why nothing of the page of `answer` may be sent on.
fn unread(answer: &Value) -> String {
    answer["unread"].as_str().unwrap_or(UNCHECKED).to_owned()
}

/// What an action reports. Whether it was done does not depend on the secrets
/// being readable; anything of the page in the report does. That can be long,
/// so it runs off the UI thread.
fn act_reply(answer: &Value) -> BridgeReply {
    let hidden = secrets_of(answer).map(|secrets| Mask::new(&secrets));
    if let Some(error) = answer["error"].as_str() {
        return Err(match &hidden {
            Some(hidden) => cut(&hidden.text(error), 4_000),
            None => "The action failed.".into(),
        });
    }
    let selected = (answer.get("selected").zip(hidden))
        .map(|(selected, hidden)| hidden.value(selected))
        .filter(|selected| selected.to_string().len() <= 4_000);
    let done = match selected {
        Some(selected) => json!({"ok": true, "selected": selected}),
        None => json!({"ok": true}),
    };
    Ok(vec![text_block(done.to_string())])
}

/// What an evaluation reports, from the page's answer `text`. That can be long,
/// so it runs off the UI thread.
fn evaluated(text: &str, secrets: &[String]) -> BridgeReply {
    let answer = page_json(text)
        .map_err(|_| "The value could not be read; it may be too large.".to_owned())?;
    if let Some(error) = answer["error"].as_str() {
        return Err(page_block(&cut(&Mask::new(secrets).text(error), 4_000)));
    }
    let size = answer["value"].to_string().len();
    if size > EVALUATE_BYTES {
        return Err(format!(
            "Evaluation result is {size} bytes; the limit is {EVALUATE_BYTES}."
        ));
    }
    let value = Mask::new(secrets).value(&answer["value"]).to_string();
    Ok(vec![text_block(page_block(&value))])
}

/// PNG bytes and their size from WebKit's picture, no wider than an agent gets.
/// Encodes both ways, so it runs off the UI thread.
#[cfg(target_os = "macos")]
fn png(picture: &Picture) -> Result<(Vec<u8>, u32, u32), String> {
    const FAILED: &str = "The screenshot could not be read.";
    let tiff = picture.0.TIFFRepresentation().ok_or(FAILED)?.to_vec();
    let failed = |_| FAILED.to_owned();
    let mut shot =
        image::load_from_memory_with_format(&tiff, image::ImageFormat::Tiff).map_err(failed)?;
    if shot.width() > SCREENSHOT_WIDTH {
        shot = shot.resize(
            SCREENSHOT_WIDTH,
            u32::MAX,
            image::imageops::FilterType::Triangle,
        );
    }
    let mut out = std::io::Cursor::new(Vec::new());
    shot.to_rgb8()
        .write_to(&mut out, image::ImageFormat::Png)
        .map_err(failed)?;
    Ok((out.into_inner(), shot.width(), shot.height()))
}

#[cfg(not(target_os = "macos"))]
fn png(_: &Picture) -> Result<(Vec<u8>, u32, u32), String> {
    let _ = SCREENSHOT_WIDTH;
    Err("Screenshots are not supported on this system yet.".into())
}

/// One request while it runs: what it works on and until when.
struct Run {
    workspace: gpui_kit::WeakEntity<Workspace>,
    chat: ThreadId,
    deadline: Instant,
    stopped: Arc<AtomicBool>,
}

impl Run {
    async fn pause(&self, cx: &mut AsyncWindowContext, time: Duration) {
        cx.background_executor().timer(time).await;
    }

    /// Fails once the user stopped the turn or the session ended.
    fn check(&self) -> Result<(), String> {
        match self.stopped.load(Ordering::SeqCst) {
            true => Err(STOPPED.into()),
            false => Ok(()),
        }
    }

    /// Calls into the workspace; a closed window ends the request.
    fn on<R>(
        &self,
        cx: &mut AsyncWindowContext,
        f: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) -> R,
    ) -> Result<R, String> {
        self.workspace
            .update_in(cx, f)
            .map_err(|_| "Perihelion is closing.".to_owned())
    }

    /// Calls into the tab in `slot`, while it is open.
    fn tab<R>(
        &self,
        cx: &mut AsyncWindowContext,
        slot: u8,
        f: impl FnOnce(&mut BrowserView, &mut Window, &mut Context<BrowserView>) -> R,
    ) -> Result<R, String> {
        let key = (self.chat.clone(), slot);
        self.on(cx, |this, window, cx| {
            let view = this.agent_browsers.view(&key)?.clone();
            Some(view.update(cx, |view, cx| f(view, window, cx)))
        })?
        .ok_or_else(|| CLOSED.to_owned())
    }

    /// [`Self::tab`] for what changes the page or the tab: asked right before
    /// each change, as Stop and Take control may come at any time.
    fn change<R>(
        &self,
        cx: &mut AsyncWindowContext,
        slot: u8,
        f: impl FnOnce(&mut BrowserView, &mut Window, &mut Context<BrowserView>) -> R,
    ) -> Result<R, String> {
        self.check()?;
        self.tab(cx, slot, |view, window, cx| match view.user_controls() {
            true => Err(TAKEN_OVER.to_owned()),
            false => Ok(f(view, window, cx)),
        })?
    }

    async fn answer<T>(
        &self,
        cx: &mut AsyncWindowContext,
        slot: u8,
        reply: async_channel::Receiver<Option<T>>,
    ) -> Result<T, String> {
        loop {
            self.check()?;
            match reply.try_recv() {
                Ok(Some(value)) => return Ok(value),
                Err(async_channel::TryRecvError::Empty) => {}
                Ok(None) | Err(async_channel::TryRecvError::Closed) => {
                    return Err("The page could not answer. It may still be loading.".into());
                }
            }
            self.tab(cx, slot, |_, _, _| ())?;
            if Instant::now() >= self.deadline {
                return Err(SILENT.into());
            }
            self.pause(cx, STEP).await;
        }
    }

    /// Runs one operation of the page script.
    async fn page(
        &self,
        cx: &mut AsyncWindowContext,
        slot: u8,
        op: &str,
        input: &Value,
    ) -> Result<Value, String> {
        let reply = self.tab(cx, slot, |view, _, cx| view.run_page(op, input, cx))?;
        self.parsed(cx, slot, reply).await
    }

    async fn parsed(
        &self,
        cx: &mut AsyncWindowContext,
        slot: u8,
        reply: async_channel::Receiver<Option<String>>,
    ) -> Result<Value, String> {
        let text = self.answer(cx, slot, reply).await?;
        cx.background_spawn(async move { page_json(&text) })
            .await
            .map_err(|_| "The page's answer could not be read.".into())
    }

    /// Waits until the tab is done loading.
    async fn loaded(&self, cx: &mut AsyncWindowContext, slot: u8) -> Result<(), String> {
        loop {
            self.check()?;
            let (loading, failure) =
                self.tab(cx, slot, |view, _, _| (view.loading(), view.failure()))?;
            if let Some(failure) = failure {
                return Err(failure);
            }
            if !loading {
                return Ok(());
            }
            if Instant::now() >= self.deadline {
                return Err(
                    "The page did not finish loading in time; it may not be reachable.".into(),
                );
            }
            self.pause(cx, RETRY).await;
        }
    }

    /// Loads `url`, saying at once when nothing on this machine listens there.
    async fn load(
        &self,
        cx: &mut AsyncWindowContext,
        slot: u8,
        url: String,
        wait: bool,
    ) -> Result<(), String> {
        if let Some((host, port)) = perihelion_engine::local_endpoint(&url) {
            let listening = cx
                .background_spawn(async move { crate::browser_view::is_listening(&(host, port)) })
                .await;
            if !listening {
                return Err(format!(
                    "Nothing is listening at {url}. Start the server first."
                ));
            }
        }
        self.change(cx, slot, |view, window, cx| {
            view.agent_load(url, window, cx)
        })?;
        if wait {
            self.loaded(cx, slot).await?;
        }
        Ok(())
    }

    /// The state of the chat's tabs, `slot` first.
    async fn status(&self, cx: &mut AsyncWindowContext, slot: Option<u8>) -> Result<Value, String> {
        let tabs = self.on(cx, |this, _, cx| this.agent_tab_list(&self.chat, cx))?;
        let Some(slot) = slot else {
            let state = json!({"available": true, "tabId": null, "tabs": tabs});
            return Ok(text_block(page_block(&state.to_string())));
        };
        let (url, loading, visible, taken, setting) = self.tab(cx, slot, |view, _, _| {
            (
                view.url().map(str::to_owned),
                view.loading(),
                view.is_shown(),
                view.user_controls(),
                view.viewport_setting().label(),
            )
        })?;
        // A page that does not answer still has a state.
        let page = self
            .page(cx, slot, "viewport", &json!({}))
            .await
            .unwrap_or(Value::Null);
        // Without the secrets the script gives no title, its one page text here.
        let hide = async move {
            let hidden = Mask::new(&secrets_of(&page).unwrap_or_default());
            let state = json!({
                "available": true,
                "tabId": tab_id(slot),
                "url": hidden.value(&json!(url)),
                "title": hidden.value(&page["title"]),
                "loading": loading,
                "visible": visible,
                "control": if taken { "human" } else { "agent" },
                "viewportSetting": setting,
                "viewport": {"width": page["width"], "height": page["height"]},
                "tabs": hidden.value(&tabs),
            });
            text_block(page_block(&state.to_string()))
        };
        Ok(cx.background_spawn(hide).await)
    }

    async fn run(&self, cx: &mut AsyncWindowContext, request: BrowserRequest) -> BridgeReply {
        let BrowserRequest { tab, command, .. } = request;
        let changes = command.changes_page();
        self.check()?;
        // The tab the request names, or the chat's current one.
        let slot = self.on(cx, |this, _, _| this.agent_slot(&self.chat, tab.as_deref()))??;
        if changes
            && !matches!(command, BrowserCommand::Open { reuse: false, .. })
            && let Some(slot) = slot
            && self.tab(cx, slot, |view, _, _| view.user_controls())?
        {
            return Err(HUMAN.into());
        }
        if let BrowserCommand::Status = command {
            return Ok(vec![self.status(cx, slot).await?]);
        }
        if let BrowserCommand::Open { url, show, reuse } = command {
            let slot = match slot.filter(|_| reuse) {
                Some(slot) => slot,
                None => {
                    self.check()?;
                    self.on(cx, |this, window, cx| {
                        this.new_agent_tab(&self.chat, window, cx)
                    })??
                }
            };
            let url = url.or_else(|| {
                let empty = self
                    .tab(cx, slot, |view, _, _| view.url().is_none())
                    .unwrap_or(false);
                empty.then(|| "about:blank".to_owned())
            });
            self.on(cx, |this, window, cx| {
                this.present_agent_tab(&self.chat, slot, show, window, cx)
            })?;
            if let Some(url) = url {
                self.acting(cx, slot, true)?;
                let loaded = self.load(cx, slot, url, true).await;
                self.acting(cx, slot, false)?;
                loaded?;
            }
            return Ok(vec![self.status(cx, Some(slot)).await?]);
        }
        let slot = slot.ok_or(NO_TAB)?;
        self.on(cx, |this, _, _| {
            this.agent_browsers.current.insert(self.chat.clone(), slot);
        })?;
        if let BrowserCommand::Close = command {
            self.change(cx, slot, |_, _, _| ())?;
            self.on(cx, |this, window, cx| {
                this.close_agent_tab(&(self.chat.clone(), slot), window, cx)
            })?;
            return Ok(vec![text_block(format!("Closed {}.", tab_id(slot)))]);
        }
        if changes {
            self.acting(cx, slot, true)?;
        }
        let answer = self.in_tab(cx, slot, command).await;
        if changes {
            // The tab may be gone; the answer still goes out.
            let _ = self.acting(cx, slot, false);
        }
        answer
    }

    fn acting(&self, cx: &mut AsyncWindowContext, slot: u8, started: bool) -> Result<(), String> {
        self.tab(cx, slot, |view, _, cx| view.set_acting(started, cx))
    }

    async fn in_tab(
        &self,
        cx: &mut AsyncWindowContext,
        slot: u8,
        command: BrowserCommand,
    ) -> BridgeReply {
        match command {
            BrowserCommand::Navigate { url, no_wait } => {
                self.load(cx, slot, url, !no_wait).await?;
                Ok(vec![self.status(cx, Some(slot)).await?])
            }
            BrowserCommand::Snapshot { image, save } => self.snapshot(cx, slot, image, save).await,
            BrowserCommand::Act { input } => {
                let answer = loop {
                    let reply =
                        self.change(cx, slot, |view, _, cx| view.run_page("act", &input, cx))?;
                    let answer = self.parsed(cx, slot, reply).await?;
                    if answer["retry"] != true || Instant::now() >= self.deadline {
                        break answer;
                    }
                    self.pause(cx, RETRY).await;
                };
                // Lets a navigation the action started begin.
                self.pause(cx, RETRY).await;
                cx.background_spawn(async move { act_reply(&answer) }).await
            }
            BrowserCommand::Evaluate {
                expression,
                await_promise,
            } => {
                // Taken before and after: the script may clear the field it read.
                let before = self.page(cx, slot, "secrets", &json!({})).await?;
                let mut secrets = secrets_of(&before).ok_or_else(|| unread(&before))?;
                let reply = self.change(cx, slot, |view, _, cx| {
                    view.evaluate(&expression, await_promise, cx)
                })?;
                let text = self.answer(cx, slot, reply).await?;
                let after = self.page(cx, slot, "secrets", &json!({})).await?;
                secrets.extend(secrets_of(&after).ok_or_else(|| unread(&after))?);
                cx.background_spawn(async move { evaluated(&text, &secrets) })
                    .await
            }
            BrowserCommand::WaitFor { input } => loop {
                let answer = self.page(cx, slot, "check", &input).await?;
                let error = answer["error"].as_str();
                match error {
                    None => break Ok(vec![text_block(r#"{"ok":true}"#.into())]),
                    Some(error) if answer["retry"] != true => break Err(error.to_owned()),
                    Some(error) if Instant::now() >= self.deadline => {
                        break Err(format!("Timed out waiting. {error}"));
                    }
                    Some(_) => self.pause(cx, RETRY).await,
                }
            },
            BrowserCommand::Resize(viewport) => {
                let setting = viewport.label();
                self.change(cx, slot, |view, _, cx| view.agent_resize(viewport, cx))?;
                self.pause(cx, RETRY).await;
                let page = self.page(cx, slot, "viewport", &json!({})).await?;
                let state = json!({
                    "tabId": tab_id(slot),
                    "setting": setting,
                    "viewport": {"width": page["width"], "height": page["height"]},
                });
                Ok(vec![text_block(state.to_string())])
            }
            BrowserCommand::Appearance(appearance) => {
                self.change(cx, slot, |view, _, cx| view.set_appearance(appearance, cx))?;
                let state = json!({"tabId": tab_id(slot), "colorScheme": appearance});
                Ok(vec![text_block(state.to_string())])
            }
            BrowserCommand::Status | BrowserCommand::Open { .. } | BrowserCommand::Close => {
                Err(NO_TAB.into())
            }
        }
    }

    async fn snapshot(
        &self,
        cx: &mut AsyncWindowContext,
        slot: u8,
        image: bool,
        save: bool,
    ) -> BridgeReply {
        let page = self.page(cx, slot, "snapshot", &json!({})).await?;
        if let Some(error) = page["error"].as_str() {
            return Err(error.to_owned());
        }
        let secrets = secrets_of(&page).ok_or_else(|| unread(&page))?;
        let mut head = json!({
            "tabId": tab_id(slot),
            "loading": self.tab(cx, slot, |view, _, _| view.loading())?,
            "viewport": {"width": page["width"], "height": page["height"], "scrollY": page["scrollY"]},
        });
        let mut picture = None;
        if image || save {
            let width = page["width"].as_f64().unwrap_or_default();
            let width = width.min(f64::from(SCREENSHOT_WIDTH));
            let reply = self.tab(cx, slot, |view, _, cx| view.picture(width, cx))?;
            let shot = self.answer(cx, slot, reply).await?;
            // Asked before and after, since the user may be typing.
            let after = self.page(cx, slot, "secrets", &json!({})).await?;
            if [&page, &after].iter().any(|at| at["showsSecret"] != false) {
                head["screenshot"] = json!(WITHHELD);
            } else {
                let (bytes, width, height) = cx.background_spawn(async move { png(&shot) }).await?;
                head["screenshot"] = json!({"width": width, "height": height});
                picture = Some(bytes);
            }
            if let Some(bytes) = picture.as_ref().filter(|_| save) {
                let dir = self.on(cx, |this, _, _| this.data_dir.join("screenshots"))?;
                let path = dir.join(format!("browser-{}.png", perihelion_core::now_ms()));
                let (file, data) = (path.clone(), bytes.clone());
                cx.background_spawn(async move {
                    std::fs::create_dir_all(&dir)?;
                    std::fs::write(file, data)
                })
                .await
                .map_err(|error| format!("The screenshot could not be saved: {error}"))?;
                head["screenshotPath"] = json!(path);
            }
        }
        let errors = self.tab(cx, slot, |view, _, _| view.page_errors().join("\n"))?;
        let hide = async move {
            let hidden = Mask::new(&secrets);
            let field = |key: &str| hidden.text(page[key].as_str().unwrap_or(""));
            format!(
                "url: {}\ntitle: {}\n\nvisible text:\n{}\n\nelements:\n{}\n\nconsole errors:\n{}",
                field("url"),
                cut(&field("title"), 500),
                cut(&field("text"), SNAPSHOT_TEXT),
                cut(&field("elements"), SNAPSHOT_TEXT),
                cut(&hidden.text(&errors), 4_000),
            )
        };
        let body = cx.background_spawn(hide).await;
        let mut content = vec![text_block(format!("{head}\n{}", page_block(&body)))];
        if let Some(bytes) = picture.filter(|_| image) {
            let data = cx.background_spawn(async move { base64_encode(&bytes) });
            content.push(json!({
                "type": "image",
                "data": data.await,
                "mimeType": "image/png",
            }));
        }
        Ok(content)
    }
}

impl Workspace {
    /// Takes the requests of agents' browser tools for as long as the window lives.
    pub(super) fn start_agent_browser(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(calls) = self.engine.start_bridge() else {
            return;
        };
        self.agent_browsers.calls = Some(cx.spawn_in(window, async move |this, cx| {
            while let Ok(call) = calls.recv().await {
                let handled = this.update_in(cx, |this, window, cx| {
                    this.on_browser_call(call, window, cx)
                });
                if handled.is_err() {
                    break;
                }
            }
        }));
    }

    pub(super) fn on_browser_call(
        &mut self,
        call: BridgeCall,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let known = matches!(self.engine.store().get_thread(&call.chat), Ok(Some(_)));
        if !known {
            return call.answer(Err("This chat is gone.".into()));
        }
        if call.tool == perihelion_engine::REQUEST_SECRET_TOOL {
            return self.on_secret_request(call, window, cx);
        }
        if perihelion_engine::is_agent_tool(&call.tool) {
            return self.on_agent_tool(call, window, cx);
        }
        if call.tool.starts_with("device_") {
            return self.on_device_call(call, window, cx);
        }
        let request = match parse_browser_request(&call.tool, &call.args) {
            Ok(request) => request,
            Err(error) => return call.answer(Err(error)),
        };
        // Also here: whoever holds the token can leave the tools' server out.
        if let Some(refusal) = self.engine.browser_refusal(&call.chat, &request.command) {
            return call.answer(Err(refusal));
        }
        cx.spawn_in(window, async move |this, cx| {
            let run = Run {
                workspace: this,
                chat: call.chat.clone(),
                deadline: call.deadline.min(Instant::now() + request.timeout),
                stopped: call.stop_flag(),
            };
            let reply = run.run(cx, request).await;
            call.answer(reply);
        })
        .detach();
    }

    /// The slot `id` names among `chat`'s own tabs, else the current one.
    fn agent_slot(&self, chat: &ThreadId, id: Option<&str>) -> Result<Option<u8>, String> {
        let Some(id) = id else {
            return Ok(self.agent_browsers.current.get(chat).copied());
        };
        id.strip_prefix("tab_")
            .and_then(|slot| slot.parse().ok())
            .filter(|slot| self.agent_browsers.tabs.contains_key(&(chat.clone(), *slot)))
            .map(Some)
            .ok_or_else(|| {
                format!("Preview tab {id} was not found. Omit tabId to use the current tab, or call preview_open.")
            })
    }

    fn agent_tab_list(&self, chat: &ThreadId, cx: &App) -> Value {
        let tab = |slot: u8| {
            let view = self.agent_browsers.view(&(chat.clone(), slot))?.read(cx);
            Some(json!({"tabId": tab_id(slot), "url": view.url()}))
        };
        self.agent_browsers
            .slots(chat)
            .into_iter()
            .filter_map(tab)
            .collect()
    }

    pub(super) fn new_agent_tab(
        &mut self,
        chat: &ThreadId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<u8, String> {
        let slot = (1..=MAX_AGENT_TABS)
            .find(|slot| !self.agent_browsers.tabs.contains_key(&(chat.clone(), *slot)))
            .ok_or_else(|| {
                format!("Too many browser tabs are open ({MAX_AGENT_TABS}). Close one with preview_close, or reuse a tabId.")
            })?;
        let view = cx.new(|cx| BrowserView::new(window, cx));
        view.update(cx, |view, cx| {
            view.for_agent();
            view.apply_settings(&self.settings, cx);
            #[cfg(target_os = "macos")]
            view.set_recording_folder(self.data_dir.join("screenshots"));
        });
        let subscription = cx.subscribe_in(
            &view,
            window,
            |this, _, event: &BrowserEvent, window, cx| {
                match event {
                    #[cfg(target_os = "macos")]
                    BrowserEvent::RecordingStarted(written) => {
                        this.recording_started(written.clone(), cx);
                    }
                    BrowserEvent::SendToChat(text) => this.append_to_composer(text, window, cx),
                    BrowserEvent::Refused(reason) => this.notice = Some(reason.clone().into()),
                    _ => {}
                }
                cx.notify();
            },
        );
        self.agent_browsers
            .tabs
            .insert((chat.clone(), slot), (view, subscription));
        self.agent_browsers.current.insert(chat.clone(), slot);
        Ok(slot)
    }

    /// Shows a tab the agent opened, as `show` and the settings say: floating
    /// over its chat, or else in the chat's panel.
    pub(super) fn present_agent_tab(
        &mut self,
        chat: &ThreadId,
        slot: u8,
        show: Option<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.agent_browsers.current.insert(chat.clone(), slot);
        let surface = Surface::AgentBrowser(slot);
        let auto = self.settings.browser_auto_float;
        // A panel over the chat is not opened or floated past on its own.
        let narrow = self.panel_would_cover(window);
        let on_screen = self.panel_shows(chat, surface);
        let float = show != Some(false) && (auto || show == Some(true)) && !narrow;
        let dock = show != Some(false) && !auto && show.is_none() && !narrow;
        let moved = self.right.moved(chat);
        self.add_panel_tab(chat, surface, dock, window, cx);
        self.right.note_agent(chat, moved);
        if float && !on_screen {
            self.agent_browsers
                .floating
                .insert(chat.clone(), Float::Agent(slot));
        }
        cx.notify();
    }

    fn close_agent_tab(&mut self, key: &Key, window: &mut Window, cx: &mut Context<Self>) {
        let surface = Surface::AgentBrowser(key.1);
        let moved = self.right.moved(&key.0);
        if self
            .open
            .as_ref()
            .is_some_and(|open| open.thread.id == key.0)
        {
            self.close_surface(surface, window, cx);
        } else {
            self.forget_tab(&key.0, surface);
        }
        self.right.note_agent(&key.0, moved);
        self.agent_browsers.close(key);
        cx.notify();
    }

    /// Floats the browser the panel shows as the panel closes, when the
    /// settings ask for it and it has a page.
    pub(super) fn float_panel_browser(&mut self, window: &Window, cx: &mut Context<Self>) {
        if !self.settings.browser_auto_float || self.right_panel_floats(window) {
            return;
        }
        let Some(chat) = self.open.as_ref().map(|open| open.thread.id.clone()) else {
            return;
        };
        let float = match self.surface() {
            Some(Surface::Browser) => self
                .browser
                .as_ref()
                .filter(|(view, _)| view.read(cx).url().is_some())
                .map(|_| Float::Pane),
            Some(Surface::AgentBrowser(slot)) => self
                .agent_browsers
                .view(&(chat.clone(), slot))
                .filter(|view| view.read(cx).url().is_some_and(|url| url != "about:blank"))
                .map(|_| Float::Agent(slot)),
            _ => return,
        };
        if let Some(float) = float {
            self.agent_browsers.floating.insert(chat, float);
        }
    }

    /// Whether the user's own pane floats over the open chat.
    pub(super) fn pane_floats(&self) -> bool {
        self.open
            .as_ref()
            .is_some_and(|open| self.agent_browsers.floating(&open.thread.id) == Some(Float::Pane))
    }

    /// Whether the floating box must be out of the way: it draws over the chat,
    /// where an approval or a question may wait for the user.
    pub(super) fn float_covered(&self) -> bool {
        self.native_views_covered()
            || self.open.as_ref().is_some_and(|open| {
                open.permission.is_some() || self.plan_to_approve(open).is_some()
            })
    }

    /// Tells every agent tab whether it is on screen, and where.
    pub(super) fn sync_agent_browser_visibility(&mut self, cx: &mut Context<Self>) {
        let open = self.open.as_ref().map(|open| open.thread.id.clone());
        let surface = self.surface();
        // The panel showing what floats takes it back.
        if let Some(open) = &open
            && self
                .agent_browsers
                .floating(open)
                .is_some_and(|float| Some(float.surface()) == surface)
        {
            self.agent_browsers.floating.remove(open);
        }
        let uncovered = !self.native_views_covered();
        let float_uncovered = !self.float_covered();
        let floating = &self.agent_browsers.floating;
        for ((chat, slot), (view, _)) in &self.agent_browsers.tabs {
            let floated = floating.get(chat) == Some(&Float::Agent(*slot));
            let shown = open.as_ref() == Some(chat)
                && match floated {
                    true => float_uncovered,
                    false => uncovered && surface == Some(Surface::AgentBrowser(*slot)),
                };
            #[cfg(target_os = "macos")]
            let full = self.full_pane_for(Surface::AgentBrowser(*slot), chat, floated);
            view.update(cx, |view, cx| {
                view.apply_settings(&self.settings, cx);
                #[cfg(target_os = "macos")]
                view.follow_screen(full, cx);
                view.set_floating(floated, cx);
                view.set_shown(shown, cx);
            });
        }
        if let Some((view, _)) = &self.browser {
            let floated = self.pane_floats();
            view.update(cx, |view, cx| view.set_floating(floated, cx));
        }
    }

    /// The browser floating over the chat, bottom right.
    pub(super) fn render_floating_browser(
        &self,
        dock_w: Pixels,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.float_covered() {
            return None;
        }
        let chat = self.open.as_ref()?.thread.id.clone();
        let float = self.agent_browsers.floating(&chat)?;
        let view = match float {
            Float::Pane => self.browser.as_ref()?.0.clone(),
            Float::Agent(slot) => self.agent_browsers.view(&(chat.clone(), slot))?.clone(),
        };
        let title = view
            .read(cx)
            .url()
            .and_then(crate::browser_view::host)
            .unwrap_or_else(|| "Browser".into());
        let beside = if self.devices.floats_over(&chat) {
            DEVICE_FLOAT_W
        } else {
            0.
        };
        let width = px(FLOAT.0).min(window.viewport_size().width - px(32.));
        let dock = chat.clone();
        let right = dock_w + px(16. + beside);
        let room = window.viewport_size().height
            - px(120.)
            - self.top_under_toasts(dock_w, right, width, window);
        let height = px(FLOAT.1).min(room).max(px(0.));
        Some(
            v_flex()
                .id("browser-floating")
                .test_support()
                .absolute()
                .right(right)
                .bottom(px(120.))
                .w(width)
                .h(height)
                .overflow_hidden()
                .rounded(crate::theme::layout::radius_lg())
                .border_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().background)
                .shadow_lg()
                .occlude()
                .child(
                    h_flex()
                        .gap_1()
                        .px_2()
                        .py_1()
                        .border_b_1()
                        .border_color(cx.theme().border)
                        .child(
                            Icon::new(IconName::Globe)
                                .xsmall()
                                .text_color(cx.theme().muted_foreground),
                        )
                        .child(div().flex_1().min_w_0().truncate().text_xs().child(title))
                        .child(
                            Button::new("browser-float-dock")
                                .ghost()
                                .xsmall()
                                .icon(IconName::PanelRight)
                                .accessibility_label("Open in the panel")
                                .tooltip("Open in the panel")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.agent_browsers.floating.remove(&dock);
                                    this.open_surface(float.surface(), window, cx);
                                })),
                        )
                        .child(
                            Button::new("browser-float-close")
                                .ghost()
                                .xsmall()
                                .icon(IconName::X)
                                .accessibility_label("Close the floating preview")
                                .tooltip("Close the floating preview")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.agent_browsers.floating.remove(&chat);
                                    this.sync_browser_visibility(cx);
                                    cx.notify();
                                })),
                        ),
                )
                .child(div().flex_1().min_h_0().child(view))
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use super::*;
    use gpui_kit::{AnyWindowHandle, TestAppContext, base::Root, size};

    fn on<R>(
        cx: &mut TestAppContext,
        (owner, window): (&Entity<Workspace>, AnyWindowHandle),
        f: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) -> R,
    ) -> R {
        let result = cx
            .update_window(window, |_, window, app| {
                owner.update(app, |this, cx| f(this, window, cx))
            })
            .unwrap();
        cx.run_until_parked();
        result
    }

    async fn ask(
        cx: &mut TestAppContext,
        (owner, window): (&Entity<Workspace>, AnyWindowHandle),
        chat: &ThreadId,
        tool: &str,
        args: Value,
    ) -> BridgeReply {
        let request = parse_browser_request(tool, &args).unwrap();
        let run = Run {
            workspace: owner.downgrade(),
            chat: chat.clone(),
            deadline: Instant::now() + request.timeout,
            stopped: Default::default(),
        };
        let task = cx
            .update_window(window, |_, window, app| {
                window.spawn(app, async move |cx| run.run(cx, request).await)
            })
            .unwrap();
        task.await
    }

    #[gpui_kit::test]
    async fn an_agent_reaches_only_its_chats_tabs_and_yields_to_the_user(cx: &mut TestAppContext) {
        let (owner, window, ids, _keep) = window_with_chats(cx, &["One", "Two"]);
        let at = (&owner, window);
        let (one, two) = (ids[0].clone(), ids[1].clone());
        let slot = on(cx, at, |this, window, cx| {
            this.new_agent_tab(&one, window, cx).unwrap()
        });

        // Another chat cannot name it, and has no tab of its own.
        let named = json!({"tabId": tab_id(slot)});
        let other = ask(cx, at, &two, "preview_snapshot", named.clone()).await;
        assert!(other.unwrap_err().contains("was not found"));
        let none = ask(cx, at, &two, "preview_snapshot", json!({})).await;
        assert_eq!(none.unwrap_err(), NO_TAB);

        on(cx, at, |this, _, cx| {
            let view = this.agent_browsers.view(&(one.clone(), slot)).unwrap();
            view.update(cx, |view, cx| view.toggle_control(cx));
        });
        let click = json!({"action": "click", "selector": "button"});
        let held = ask(cx, at, &one, "preview_act", click.clone()).await;
        assert_eq!(held.unwrap_err(), HUMAN);
        assert_eq!(
            ask(cx, at, &one, "preview_close", json!({})).await,
            Err(HUMAN.to_owned())
        );
        // Looking is still allowed.
        assert!(ask(cx, at, &one, "preview_status", json!({})).await.is_ok());

        on(cx, at, |this, _, cx| {
            let view = this.agent_browsers.view(&(one.clone(), slot)).unwrap();
            view.update(cx, |view, cx| view.toggle_control(cx));
        });
        let released = ask(cx, at, &one, "preview_act", click).await;
        assert_ne!(released.unwrap_err(), HUMAN);
        assert!(ask(cx, at, &one, "preview_close", named).await.is_ok());
        on(cx, at, |this, _, _| {
            assert!(this.agent_browsers.tabs.is_empty());
        });
    }

    #[gpui_kit::test]
    fn an_agents_tab_leaves_a_removed_profile(cx: &mut TestAppContext) {
        let (owner, window, ids, _keep) = window_with_chats(cx, &["One"]);
        on(cx, (&owner, window), |this, window, cx| {
            let mut settings = this.settings.clone();
            let work = settings.add_browser_profile("Work").unwrap();
            settings.browser_default_profile = work.clone();
            this.apply_settings(settings.clone(), cx);
            let slot = this.new_agent_tab(&ids[0], window, cx).unwrap();
            let view = this.agent_browsers.view(&(ids[0].clone(), slot));
            let view = view.unwrap().clone();
            assert_eq!(view.read(cx).profile(), work);

            settings.remove_browser_profile(&work);
            this.apply_settings(settings, cx);
            this.sync_agent_browser_visibility(cx);
            assert_eq!(view.read(cx).profile(), perihelion_engine::DEFAULT_PROFILE);
        });
    }

    #[gpui_kit::test]
    fn a_chat_has_a_limit_of_tabs_and_they_go_with_the_chat(cx: &mut TestAppContext) {
        let (owner, window, ids, _keep) = window_with_chats(cx, &["One"]);
        on(cx, (&owner, window), |this, window, cx| {
            let chat = ids[0].clone();
            for _ in 0..MAX_AGENT_TABS {
                this.new_agent_tab(&chat, window, cx).unwrap();
            }
            let full = this.new_agent_tab(&chat, window, cx);
            assert!(full.unwrap_err().contains("Too many browser tabs"));
            this.drop_right_panels(|thread| *thread == chat);
            assert!(this.agent_browsers.tabs.is_empty());
        });
    }

    #[gpui_kit::test]
    fn an_agents_tab_floats_or_docks_as_the_setting_says(cx: &mut TestAppContext) {
        let (owner, window, ids, _keep) = window_with_chats(cx, &["One"]);
        let at = (&owner, window);
        let chat = ids[0].clone();
        let slot = on(cx, at, |this, window, cx| {
            let slot = this.new_agent_tab(&chat, window, cx).unwrap();
            this.present_agent_tab(&chat, slot, None, window, cx);
            slot
        });
        let surface = Surface::AgentBrowser(slot);
        on(cx, at, |this, window, cx| {
            assert_eq!(
                this.agent_browsers.floating(&chat),
                Some(Float::Agent(slot))
            );
            assert!(!this.panel_shows(&chat, surface));
            // Showing it in the panel takes it back.
            this.open_surface(surface, window, cx);
        });
        on(cx, at, |this, window, cx| {
            assert_eq!(this.agent_browsers.floating(&chat), None);
            // Closing the panel floats it again once it has a page.
            let view = this.agent_browsers.view(&(chat.clone(), slot)).unwrap();
            view.clone().update(cx, |view, cx| {
                view.agent_load("https://example.invalid/".into(), window, cx)
            });
            this.close_right_panel(window, cx);
            assert_eq!(
                this.agent_browsers.floating(&chat),
                Some(Float::Agent(slot))
            );
            this.close_agent_tab(&(chat.clone(), slot), window, cx);
            assert_eq!(this.agent_browsers.floating(&chat), None);

            this.settings.browser_auto_float = false;
            let docked = this.new_agent_tab(&chat, window, cx).unwrap();
            this.present_agent_tab(&chat, docked, None, window, cx);
            assert!(this.panel_shows(&chat, Surface::AgentBrowser(docked)));
            assert_eq!(this.agent_browsers.floating(&chat), None);
        });
    }

    #[gpui_kit::test]
    fn an_agents_tab_is_not_the_users_choice(cx: &mut TestAppContext) {
        let (owner, window, ids, _keep) = window_with_chats(cx, &["One"]);
        let chat = ids[0].clone();
        on(cx, (&owner, window), |this, window, cx| {
            this.open_thread(&chat, window, cx);
            for float in [true, false] {
                this.settings.browser_auto_float = float;
                let slot = this.new_agent_tab(&chat, window, cx).unwrap();
                this.present_agent_tab(&chat, slot, None, window, cx);
                assert!(!this.right.moved(&chat), "float {float}");
                this.close_agent_tab(&(chat.clone(), slot), window, cx);
                assert!(!this.right.moved(&chat), "float {float}");
            }
            // What the user chose stays theirs when the agent opens and closes a page.
            this.open_surface(Surface::Files, window, cx);
            let slot = this.new_agent_tab(&chat, window, cx).unwrap();
            this.present_agent_tab(&chat, slot, None, window, cx);
            this.close_agent_tab(&(chat.clone(), slot), window, cx);
            assert!(this.right.moved(&chat));

            // Also when the agent shows the page the user had turned away from.
            for closed in [false, true] {
                this.close_right_panel(window, cx);
                this.right.note(&chat);
                let slot = this.new_agent_tab(&chat, window, cx).unwrap();
                this.present_agent_tab(&chat, slot, None, window, cx);
                assert!(!this.right.moved(&chat), "closed {closed}");
                if closed {
                    this.close_right_panel(window, cx);
                } else {
                    this.open_surface(Surface::Files, window, cx);
                }
                this.present_agent_tab(&chat, slot, None, window, cx);
                assert!(this.right.moved(&chat), "closed {closed}");
                this.close_agent_tab(&(chat.clone(), slot), window, cx);
                assert!(this.right.moved(&chat), "closed {closed}");
            }
        });
    }

    #[test]
    fn an_evaluation_is_masked_and_has_a_limit() {
        let secrets = ["hunter22".to_owned()];
        let done = evaluated(r#"{"value":{"ok":true,"pw":"hunter22"}}"#, &secrets).unwrap();
        let text = done[0]["text"].as_str().unwrap();
        assert!(text.contains(r#"{"ok":true,"pw":"[hidden]"}"#), "{text}");
        let failed = evaluated(r#"{"error":"no hunter22"}"#, &secrets).unwrap_err();
        assert!(failed.contains("no [hidden]"), "{failed}");
        let long = json!({"value": "x".repeat(EVALUATE_BYTES)}).to_string();
        assert!(
            evaluated(&long, &secrets)
                .unwrap_err()
                .contains("the limit is")
        );
    }

    #[test]
    fn unreadable_secrets_send_nothing_of_the_page_on() {
        assert_eq!(secrets_of(&json!({"secrets": null})), None);
        assert_eq!(secrets_of(&json!({})), None);
        let reply = |answer: Value| act_reply(&answer);
        // The action was done, whatever follows it, but nothing of the page goes out.
        let done = reply(json!({"selected": ["4111111111111111"], "secrets": null}));
        assert_eq!(done, Ok(vec![text_block(r#"{"ok":true}"#.into())]));
        let failed = reply(json!({"error": "no option hunter2", "secrets": null}));
        assert_eq!(failed, Err("The action failed.".into()));
        let masked = reply(json!({"error": "no option hunter2", "secrets": ["hunter2"]}));
        assert_eq!(masked, Err("no option [hidden]".into()));
        // A long choice is left out.
        let long = reply(json!({"selected": ["a".repeat(5_000)], "secrets": []}));
        assert_eq!(long, Ok(vec![text_block(r#"{"ok":true}"#.into())]));
        // Why, when the page script says it.
        assert_eq!(unread(&json!({"secrets": null})), UNCHECKED);
        assert_eq!(unread(&json!({"unread": "too many"})), "too many");
    }

    #[gpui_kit::test]
    async fn stop_and_take_control_are_asked_right_before_each_change(cx: &mut TestAppContext) {
        let (owner, window, ids, _keep) = window_with_chats(cx, &["One"]);
        let at = (&owner, window);
        let chat = ids[0].clone();
        let slot = on(cx, at, |this, window, cx| {
            this.new_agent_tab(&chat, window, cx).unwrap()
        });
        let stopped = Arc::new(AtomicBool::new(false));
        let run = Run {
            workspace: owner.downgrade(),
            chat: chat.clone(),
            deadline: Instant::now() + Duration::from_secs(60),
            stopped: stopped.clone(),
        };
        let take = |cx: &mut TestAppContext| {
            on(cx, at, |this, _, cx| {
                let view = this.agent_browsers.view(&(chat.clone(), slot)).unwrap();
                view.update(cx, |view, cx| view.toggle_control(cx));
            })
        };
        take(cx);
        let changed = cx
            .update_window(window, |_, window, app| {
                window.spawn(app, async move |cx| {
                    let taken = run.change(cx, slot, |_, _, _| ());
                    run.stopped.store(true, Ordering::SeqCst);
                    let ended = run.change(cx, slot, |_, _, _| ());
                    let request = parse_browser_request("preview_open", &json!({})).unwrap();
                    (taken, ended, run.run(cx, request).await)
                })
            })
            .unwrap()
            .await;
        assert_eq!(changed.0, Err(TAKEN_OVER.to_owned()));
        assert_eq!(changed.1, Err(STOPPED.to_owned()));
        assert_eq!(changed.2, Err(STOPPED.to_owned()));
    }

    #[gpui_kit::test]
    fn the_floating_page_makes_way_for_what_the_user_has_to_see(cx: &mut TestAppContext) {
        let (owner, window, ids, _keep) = window_with_chats(cx, &["One"]);
        let at = (&owner, window);
        let chat = ids[0].clone();
        let slot = on(cx, at, |this, window, cx| {
            let slot = this.new_agent_tab(&chat, window, cx).unwrap();
            this.present_agent_tab(&chat, slot, None, window, cx);
            slot
        });
        let shown = |cx: &mut TestAppContext| {
            on(cx, at, |this, window, cx| {
                this.note_popups(window, cx);
                this.sync_browser_visibility(cx);
                let view = this.agent_browsers.view(&(chat.clone(), slot)).unwrap();
                let shown = view.read(cx).is_shown();
                let boxed = this.render_floating_browser(px(0.), window, cx).is_some();
                assert_eq!(shown, boxed, "the box and the page go together");
                shown
            })
        };
        assert!(shown(cx));
        on(cx, at, |this, _, _| {
            this.open.as_mut().unwrap().permission = Some(Permission {
                hook: Vec::new(),
                request_id: "1".into(),
                title: "rm -rf build".into(),
                options: Vec::new(),
            });
        });
        assert!(!shown(cx), "an approval waits");
        on(cx, at, |this, _, _| {
            this.open.as_mut().unwrap().permission = None
        });
        assert!(shown(cx));
        // Any popover, drop-down or completion list of the kit.
        let popover = cx.update(gpui_kit::base::GlobalState::register_deferred_popover);
        assert!(!shown(cx), "a menu is open");
        drop(popover);
        assert!(shown(cx));
    }

    /// Sends what the MCP server would, without it.
    #[cfg(unix)]
    fn over_the_bridge(
        env: &HashMap<String, String>,
        chat: &ThreadId,
        tool: &'static str,
        args: Value,
    ) -> std::thread::JoinHandle<Value> {
        use std::io::{BufRead as _, BufReader, Write as _};
        let socket = env["PERIHELION_BRIDGE_SOCKET"].clone();
        let line = json!({
            "token": env["PERIHELION_BRIDGE_TOKEN"],
            "chat": chat.to_string(),
            "tool": tool,
            "args": args,
            "timeout_ms": 5_000,
        });
        std::thread::spawn(move || {
            let mut stream = std::os::unix::net::UnixStream::connect(socket).unwrap();
            writeln!(stream, "{line}").unwrap();
            let mut answer = String::new();
            BufReader::new(stream).read_line(&mut answer).unwrap();
            serde_json::from_str(&answer).unwrap()
        })
    }

    #[cfg(unix)]
    #[gpui_kit::test]
    fn a_window_opened_again_takes_the_requests_over(cx: &mut TestAppContext) {
        // Socket paths are short.
        let data = tempfile::Builder::new()
            .prefix("tw")
            .tempdir_in("/tmp")
            .unwrap();
        let folder = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(data.path()).unwrap();
        engine.set_builtin_mcp(Some(perihelion_acp::McpServerSpec {
            name: perihelion_engine::MCP_SERVER_NAME.to_owned(),
            command: "perihelion".to_owned(),
            ..Default::default()
        }));
        let project = engine.add_project(folder.path()).unwrap();
        let chat = engine
            .create_thread(&project.id, "One", Isolation::ProjectRoot)
            .unwrap()
            .id;
        cx.update(|app| {
            gpui_kit::init(app);
            super::super::init(app);
        });
        cx.executor().allow_parking();
        let open = |cx: &mut TestAppContext| {
            let (engine, data) = (engine.clone(), data.path().to_path_buf());
            let mut owner = None;
            let window = cx.open_window(size(px(1200.), px(780.)), |window, app| {
                let entity = app.new(|cx| Workspace::new(engine, data, window, cx));
                owner = Some(entity.clone());
                Root::new(entity, window, app)
            });
            cx.run_until_parked();
            (owner.unwrap(), AnyWindowHandle::from(window))
        };
        let close = |cx: &mut TestAppContext, (owner, window): (Entity<Workspace>, _)| {
            drop(owner);
            cx.update_window(window, |_, window, _| window.remove_window())
                .unwrap();
            cx.run_until_parked();
        };
        let first = open(cx);
        let mut launch = perihelion_engine::McpLaunch::default();
        engine.offer_browser_tools(&mut launch, &chat);
        let env: HashMap<_, _> = launch.servers[0].env.iter().cloned().collect();
        let ask = |cx: &mut TestAppContext, tool: &'static str, args: Value| {
            let asked = over_the_bridge(&env, &chat, tool, args);
            while !asked.is_finished() {
                cx.run_until_parked();
                std::thread::sleep(Duration::from_millis(5));
            }
            asked.join().unwrap()
        };
        let answered = |answer: &Value| answer["content"].is_array();
        assert!(answered(&ask(cx, "preview_status", json!({}))));

        close(cx, first);
        let between = ask(cx, "preview_status", json!({}));
        assert!(
            between["error"]
                .as_str()
                .unwrap()
                .contains("no window open"),
            "{between}"
        );
        let second = open(cx);
        assert!(answered(&ask(cx, "preview_status", json!({}))));

        // Planning refuses here too, for a caller that skips the tools' server.
        let mut settings = engine.settings().unwrap();
        settings.interaction_mode = perihelion_engine::InteractionMode::Plan;
        engine.save_settings(&settings).unwrap();
        let planned = ask(cx, "preview_evaluate", json!({"expression": "1"}));
        assert!(
            planned["error"].as_str().unwrap().contains("planning"),
            "{planned}"
        );
        close(cx, second);
    }
}
