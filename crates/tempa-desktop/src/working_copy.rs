//! Shared editable working copy used by Files and Review. A pending save belongs to this
//! entity, not the selection of the view that happened to start it.
mod disk;
pub(crate) use disk::{Document, FileKey};

use gpui_kit::component::input::{Editor, EditorState, InputEvent};
use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    KeyDownEvent, ParentElement as _, Render, SharedString, Styled as _, Subscription, Window, div,
};
use std::path::Path;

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
    file: Document,
    disk: String,
    clean: String,
    _subscription: Subscription,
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
            .soft_wrap(crate::theme::code_wrap())
            .line_number(true)
            .default_value(text)
    })
}

impl WorkingCopy {
    /// Whether `text` is what this copy last read from or wrote to the file.
    pub fn is(&self, text: &str) -> bool {
        self.disk == text
    }

    pub fn new(file: Document, disk: String, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = editor_state(&file.key.path, disk.clone(), window, cx);
        let clean = input.read(cx).text().to_string();
        let subscription = cx.subscribe(&input, |this, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.dirty = input.read(cx).text() != this.clean.as_str();
                this.error = None;
                cx.emit(EditEvent::Changed);
                cx.notify();
            }
        });
        input.update(cx, |s, cx| s.focus(window, cx));
        Self {
            input,
            file,
            disk,
            clean,
            dirty: false,
            saving: false,
            error: None,
            _subscription: subscription,
        }
    }
    pub fn save(&mut self, cx: &mut Context<Self>) {
        if !self.dirty || self.saving {
            return;
        }
        self.saving = true;
        self.error = None;
        let file = self.file.clone();
        let expected = self.disk.clone();
        let text = self.input.read(cx).text().to_string();
        cx.spawn(async move |this, cx| {
            let (result, text) = cx
                .background_spawn(async move { (file.write(&expected, &text), text) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.saving = false;
                match result {
                    Ok(()) => {
                        this.disk = text.clone();
                        this.clean = text;
                        this.dirty = this.input.read(cx).text() != this.clean.as_str();
                        cx.emit(EditEvent::Saved);
                    }
                    Err(e) => {
                        this.error = Some(e.into());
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
}
impl Render for WorkingCopy {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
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
            .child(Editor::new(&self.input).bordered(false).size_full())
    }
}
