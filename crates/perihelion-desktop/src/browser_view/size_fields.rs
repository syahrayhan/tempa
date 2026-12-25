//! The width and height fields of a sized viewport, used by the device
//! toolbar and the Browser settings.

use std::{cell::Cell, rc::Rc};

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::{AppContext as _, Context, Entity, Subscription, Window};
use perihelion_engine::BrowserViewport;

pub(crate) struct SizeFields {
    pub(crate) width: Entity<InputState>,
    pub(crate) height: Entity<InputState>,
    /// The size the fields were last filled with.
    shown: Rc<Cell<Option<(u16, u16)>>>,
    _committed: [Subscription; 2],
}

impl SizeFields {
    /// `commit` receives the typed size on Enter or leaving a field, when it
    /// is in range and differs from what the fields were filled with.
    pub(crate) fn new<V: 'static>(
        window: &mut Window,
        cx: &mut Context<V>,
        commit: fn(&mut V, BrowserViewport, &mut Context<V>),
    ) -> Self {
        let width = cx.new(|cx| InputState::new(window, cx));
        let height = cx.new(|cx| InputState::new(window, cx));
        let shown: Rc<Cell<Option<(u16, u16)>>> = Rc::default();
        let committed = [width.clone(), height.clone()].map(|field| {
            let (width, height, shown) = (width.clone(), height.clone(), shown.clone());
            cx.subscribe_in(&field, window, move |this, _, event: &InputEvent, _, cx| {
                if !matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                    return;
                }
                let read = |field: &Entity<InputState>| field.read(cx).value().trim().parse().ok();
                if let (Some(width), Some(height)) = (read(&width), read(&height))
                    && shown.get() != Some((width, height))
                    && let Some(viewport) = BrowserViewport::freeform(width, height)
                {
                    commit(this, viewport, cx);
                }
            })
        });
        Self {
            width,
            height,
            shown,
            _committed: committed,
        }
    }

    /// Fills the fields when the viewport's size changed.
    pub(crate) fn sync<V>(&mut self, size: (u16, u16), window: &mut Window, cx: &mut Context<V>) {
        if self.shown.get() == Some(size) {
            return;
        }
        self.shown.set(Some(size));
        for (field, value) in [(&self.width, size.0), (&self.height, size.1)] {
            field.update(cx, |field, cx| {
                field.set_value(value.to_string(), window, cx)
            });
        }
    }
}
