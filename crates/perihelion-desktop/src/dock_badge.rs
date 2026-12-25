//! The number on the Dock icon: the chats that notified while the app was in the background.
//! Looking at the app clears it. Other systems have none.

use std::collections::HashSet;

use gpui_kit::{App, Global};
use perihelion_core::ThreadId;

#[derive(Default)]
struct Badged(HashSet<ThreadId>);

impl Global for Badged {}

/// A notification about `thread` was posted.
pub(crate) fn add(thread: &ThreadId, foreground: bool, cx: &mut App) {
    if !foreground && cx.default_global::<Badged>().0.insert(thread.clone()) {
        show(cx.global::<Badged>().0.len());
    }
}

pub(crate) fn clear(cx: &mut App) {
    if !cx.default_global::<Badged>().0.is_empty() {
        cx.global_mut::<Badged>().0.clear();
        show(0);
    }
}

#[cfg(test)]
pub(crate) fn count(cx: &App) -> usize {
    cx.try_global::<Badged>().map_or(0, |badged| badged.0.len())
}

/// Tests never touch the real Dock.
fn show(count: usize) {
    #[cfg(all(target_os = "macos", not(test)))]
    if let Some(marker) = objc2::MainThreadMarker::new() {
        let label = (count > 0).then(|| objc2_foundation::NSString::from_str(&count.to_string()));
        objc2_app_kit::NSApplication::sharedApplication(marker)
            .dockTile()
            .setBadgeLabel(label.as_deref());
    }
    #[cfg(any(not(target_os = "macos"), test))]
    let _ = count;
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::TestAppContext;

    #[gpui_kit::test]
    fn each_chat_counts_once_until_the_app_is_looked_at(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let (one, two) = (ThreadId::generate(), ThreadId::generate());
            add(&one, true, cx);
            assert_eq!(count(cx), 0, "the app is in front");
            add(&one, false, cx);
            add(&one, false, cx);
            add(&two, false, cx);
            assert_eq!(count(cx), 2);
            clear(cx);
            assert_eq!(count(cx), 0);
        });
    }
}
