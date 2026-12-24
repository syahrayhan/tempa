//! Shared editable working copy used by Files and Review. A pending save belongs to this
//! entity, not the selection of the view that happened to start it.
mod disk;
pub(crate) use disk::{Document, FileKey};

use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::input::{Editor, EditorState, InputEvent};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::{
    App, AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    KeyDownEvent, ParentElement as _, Render, SharedString, Styled as _, Subscription, Task,
    Window, div, prelude::FluentBuilder as _,
};
use std::path::Path;
use std::time::Duration;

use crate::motion::Button;

/// How long typing has to stop before the file is saved.
const AUTOSAVE_DELAY: Duration = Duration::from_millis(500);

pub(crate) enum EditEvent {
    Changed,
    Status,
    Saved,
}

pub(crate) struct WorkingCopy {
    pub input: Entity<EditorState>,
    pub dirty: bool,
    pub saving: bool,
    pub error: Option<SharedString>,
    /// The file changed on disk under unsaved edits; both texts stay until the user picks one.
    pub conflict: bool,
    /// The user threw the edits away, so closing must not save them.
    discarded: bool,
    file: Document,
    disk: String,
    clean: String,
    /// The text a save in flight is writing.
    writing: Option<String>,
    _autosave: Task<()>,
    _subscriptions: Vec<Subscription>,
}
impl EventEmitter<EditEvent> for WorkingCopy {}

pub(crate) fn editor_state<T: 'static>(
    path: &str,
    text: String,
    window: &mut Window,
    cx: &mut Context<T>,
) -> Entity<EditorState> {
    let language = Path::new(path)
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_lowercase)
        .unwrap_or_else(|| "text".into());
    cx.new(|cx| {
        EditorState::new(window, cx)
            .language(language)
            .soft_wrap(false)
            .line_number(true)
            .default_value(text)
    })
}

impl WorkingCopy {
    pub fn new(file: Document, disk: String, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = editor_state(&file.key.path, disk.clone(), window, cx);
        let clean = input.read(cx).text().to_string();
        let subscriptions = vec![
            cx.subscribe(&input, |this, input, event: &InputEvent, cx| match event {
                InputEvent::Change => {
                    this.dirty = input.read(cx).text() != this.clean.as_str();
                    this.error = None;
                    this.schedule_save(cx);
                    cx.emit(EditEvent::Changed);
                    cx.notify();
                }
                InputEvent::Blur => this.save(cx),
                _ => {}
            }),
            cx.on_release(|this, cx| this.flush(cx).detach()),
            cx.on_app_quit(|this, cx| this.flush(cx)),
        ];
        input.update(cx, |s, cx| s.focus(window, cx));
        Self {
            input,
            file,
            disk,
            clean,
            dirty: false,
            saving: false,
            error: None,
            conflict: false,
            discarded: false,
            writing: None,
            _autosave: Task::ready(()),
            _subscriptions: subscriptions,
        }
    }

    fn schedule_save(&mut self, cx: &mut Context<Self>) {
        self._autosave = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(AUTOSAVE_DELAY).await;
            let _ = this.update(cx, |this, cx| this.save(cx));
        });
    }

    pub fn save(&mut self, cx: &mut Context<Self>) {
        if !self.dirty || self.saving || self.conflict {
            return;
        }
        self.write(false, cx);
    }

    /// The user keeps their text, whatever the file holds by now.
    fn save_over(&mut self, cx: &mut Context<Self>) {
        if !self.saving {
            self.write(true, cx);
        }
    }

    fn write(&mut self, over: bool, cx: &mut Context<Self>) {
        self.saving = true;
        self.error = None;
        let file = self.file.clone();
        let expected = self.disk.clone();
        let text = self.input.read(cx).text().to_string();
        self.writing = Some(text.clone());
        cx.spawn(async move |this, cx| {
            let (result, text, file) = cx
                .background_spawn(async move {
                    let result = if over {
                        file.replace(None, &text)
                    } else {
                        file.write(&expected, &text)
                    };
                    (result, text, file)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.saving = false;
                this.writing = None;
                match result {
                    Ok(()) => {
                        this.conflict = false;
                        this.disk = text.clone();
                        this.clean = text;
                        this.dirty = this.input.read(cx).text() != this.clean.as_str();
                        // Typed while the save ran.
                        if this.dirty {
                            this.schedule_save(cx);
                        }
                        cx.emit(EditEvent::Saved);
                    }
                    Err(e) => {
                        this.conflict = e == file.changed_message();
                        this.error = (!this.conflict).then(|| e.into());
                        cx.emit(EditEvent::Status);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.emit(EditEvent::Status);
        cx.notify();
    }

    /// Writes what is still unsaved when the editor closes or the app quits.
    fn flush(&mut self, cx: &mut App) -> Task<()> {
        if !self.dirty || self.discarded || self.conflict {
            return Task::ready(());
        }
        let file = self.file.clone();
        let disk = self.disk.clone();
        let writing = self.writing.clone();
        let text = self.input.read(cx).text().to_string();
        cx.background_executor().spawn(async move {
            // A save still in flight may or may not have landed yet.
            let mut expected = vec![disk.as_str()];
            expected.extend(writing.as_deref());
            if file.replace(Some(&expected), &text).is_err() {
                log::warn!("couldn't save a file while closing its editor");
            }
        })
    }

    /// Marks the edits thrown away, so closing the editor leaves the file alone.
    pub fn discard(&mut self) {
        self.discarded = true;
        self._autosave = Task::ready(());
    }

    /// Takes the text on disk and drops the user's own.
    fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let key = self.file.key.clone();
        self._autosave = Task::ready(());
        cx.spawn_in(window, async move |this, cx| {
            let result = cx.background_spawn(async move { key.read() }).await;
            let _ = this.update_in(cx, |this, window, cx| {
                match result {
                    Ok((file, text)) => {
                        this.file = file;
                        this.disk = text.clone();
                        this.input
                            .update(cx, |input, cx| input.set_value(text, window, cx));
                        this.clean = this.input.read(cx).text().to_string();
                        this.dirty = false;
                        this.conflict = false;
                        this.error = None;
                        cx.emit(EditEvent::Changed);
                        cx.emit(EditEvent::Saved);
                    }
                    Err(e) => this.error = Some(e.into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn render_conflict(&self, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .id("file-changed-on-disk")
            .test_support()
            .flex_none()
            .flex_wrap()
            .gap_2()
            .px_3()
            .py_1p5()
            .border_b_1()
            .border_color(cx.theme().border)
            .text_xs()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_color(cx.theme().muted_foreground)
                    .child(
                        "The file changed on disk while you were editing. \
                         Saving replaces that change.",
                    ),
            )
            .child(
                Button::new("file-conflict-save")
                    .outline()
                    .xsmall()
                    .label("Save")
                    .disabled(self.saving)
                    .on_click(cx.listener(|this, _, _, cx| this.save_over(cx))),
            )
            .child(
                Button::new("file-conflict-load")
                    .outline()
                    .xsmall()
                    .label("Load the file and drop my changes")
                    .disabled(self.saving)
                    .on_click(cx.listener(|this, _, window, cx| this.reload(window, cx))),
            )
    }
}
impl Render for WorkingCopy {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .id("worktree-editor")
            .size_full()
            .min_w_0()
            .min_h_0()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                let m = &event.keystroke.modifiers;
                if (if cfg!(target_os = "macos") {
                    m.platform
                } else {
                    m.control
                }) && event.keystroke.key.as_str() == "s"
                {
                    this.save(cx);
                    cx.stop_propagation();
                }
            }))
            .when(self.conflict, |this| this.child(self.render_conflict(cx)))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(Editor::new(&self.input).bordered(false).size_full()),
            )
    }
}
