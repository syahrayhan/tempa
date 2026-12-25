//! Writes a value off the UI thread once it has stopped changing, and at the latest when asked
//! to flush, so that a drag or a flick is one write and quitting right after loses nothing.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use gpui_kit::{App, AppContext as _, Task};

/// How long a value has to stay before it is written.
const SETTLE: Duration = Duration::from_millis(500);

struct Inner<T> {
    value: Mutex<Option<T>>,
    /// Held over a write, so that a flush waits for one under way and none lands out of order.
    writing: Mutex<()>,
    write: Box<dyn Fn(T) + Send + Sync>,
}

pub(crate) struct Later<T>(Arc<Inner<T>>);

impl<T> Clone for Later<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T: Send + 'static> Later<T> {
    pub(crate) fn new(write: impl Fn(T) + Send + Sync + 'static) -> Self {
        Self(Arc::new(Inner {
            value: Mutex::default(),
            writing: Mutex::default(),
            write: Box::new(write),
        }))
    }

    /// Replaces what waits to be written. Keep the task: dropping it puts the write off.
    pub(crate) fn set(&self, value: T, cx: &mut App) -> Task<()> {
        *self.0.value.lock().unwrap_or_else(PoisonError::into_inner) = Some(value);
        let this = self.clone();
        cx.spawn(async move |cx| {
            cx.background_executor().timer(SETTLE).await;
            cx.background_spawn(async move { this.flush() }).await;
        })
    }

    /// Writes what waits, now.
    pub(crate) fn flush(&self) {
        let _writing = self
            .0
            .writing
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let value = self
            .0
            .value
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(value) = value {
            (self.0.write)(value);
        }
    }
}
