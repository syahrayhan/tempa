//! Forward the platform accessibility setting to existing GPUI motion consumers.

#[cfg(any(target_os = "macos", test))]
use gpui_kit::Task;
use gpui_kit::{
    App, Global,
    base::{ReduceMotionPreference, set_reduce_motion_preference},
};

#[derive(Default)]
struct MotionState {
    system: Option<bool>,
    forced: bool,
}
impl Global for MotionState {}

/// Apply a local preference, never writing the operating system setting.
pub(super) fn choose(forced: bool, cx: &mut App) {
    let initial = cx.reduce_motion();
    let state = cx.default_global::<MotionState>();
    state.forced = forced;
    // Preserve GPUI's original value when no platform source is available.
    let system = *state.system.get_or_insert(initial);
    if forced {
        set_reduce_motion_preference(ReduceMotionPreference::Reduce, cx);
    } else {
        cx.set_reduce_motion(system);
        // Also releases explicit ownership for live system updates (e.g. Linux).
        set_reduce_motion_preference(ReduceMotionPreference::System, cx);
    }
}

#[cfg(any(target_os = "macos", test))]
fn system_changed(value: bool, cx: &mut App) {
    let state = cx.default_global::<MotionState>();
    state.system = Some(value);
    if !state.forced {
        cx.set_reduce_motion(value);
    }
}

/// Initialize before opening any Perihelion windows.
pub fn install(forced: bool, cx: &mut App) {
    #[cfg(target_os = "macos")]
    macos::install(cx);
    choose(forced, cx);
}

/// Synchronize before the first window renders. Notifications carry no value:
/// read the source on the foreground thread so a burst uses the latest value.
#[cfg(any(target_os = "macos", test))]
fn follow(
    cx: &mut App,
    changed: async_channel::Receiver<()>,
    read: impl Fn() -> bool + 'static,
) -> Task<()> {
    system_changed(read(), cx);
    cx.spawn(async move |cx| {
        while changed.recv().await.is_ok() {
            cx.update(|cx| system_changed(read(), cx));
        }
    })
}

#[cfg(target_os = "macos")]
pub(crate) mod macos {
    use std::ptr::NonNull;

    use block2::RcBlock;
    use gpui_kit::Global;
    use objc2::{rc::Retained, runtime::ProtocolObject};
    use objc2_app_kit::{NSWorkspace, NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification};
    use objc2_foundation::{NSNotification, NSNotificationCenter, NSObjectProtocol};

    use super::*;

    /// Own both the native registration and its foreground receiver for this App.
    struct Monitor {
        _observer: Observer,
        _updates: Task<()>,
    }

    impl Global for Monitor {}

    struct Observer {
        center: Retained<NSNotificationCenter>,
        token: Retained<ProtocolObject<dyn NSObjectProtocol>>,
    }

    impl Observer {
        fn register(
            center: Retained<NSNotificationCenter>,
            changed: async_channel::Sender<()>,
        ) -> Self {
            // NSNotificationCenter copies the block and may invoke it from any
            // thread. Its only capture is a Send + Sync sender; it never reads
            // AppKit or calls GPUI and duplicates coalesce in the bounded channel.
            let callback = RcBlock::new(move |_: NonNull<NSNotification>| {
                let _ = changed.try_send(());
            });
            // SAFETY: the name is the AppKit notification constant, object and
            // queue are unrestricted, and the callback's only capture is sendable.
            let token = unsafe {
                center.addObserverForName_object_queue_usingBlock(
                    Some(NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification),
                    None,
                    None,
                    &callback,
                )
            };
            Self { center, token }
        }
    }

    impl Drop for Observer {
        fn drop(&mut self) {
            // SAFETY: use the token returned by this same notification center.
            unsafe { self.center.removeObserver(self.token.as_ref()) };
        }
    }

    pub(crate) fn install(cx: &mut App) {
        let workspace = NSWorkspace::sharedWorkspace();
        let (sender, receiver) = async_channel::bounded(1);
        let observer = Observer::register(workspace.notificationCenter(), sender);
        let updates = follow(cx, receiver, move || {
            workspace.accessibilityDisplayShouldReduceMotion()
        });
        cx.set_global(Monitor {
            _observer: observer,
            _updates: updates,
        });
    }

    #[gpui_kit::test]
    fn installation_applies_the_actual_system_value(cx: &mut gpui_kit::TestAppContext) {
        let expected = NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion();
        cx.update(|cx| {
            cx.set_reduce_motion(!expected);
            install(cx);
            assert_eq!(cx.reduce_motion(), expected);
        });
    }

    #[test]
    fn workspace_notification_is_observed_and_unregistered() {
        // A synthetic post to the shared workspace center can wake the GPUI
        // scheduler of a parallel test from our thread. Keep posts private.
        let center = NSNotificationCenter::new();
        let (sender, receiver) = async_channel::bounded(1);
        let observer = Observer::register(center.clone(), sender.clone());
        // Use the real notification name without changing a system preference.
        let post = || {
            // SAFETY: pass AppKit's notification name and no associated object.
            unsafe {
                center.postNotificationName_object(
                    NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification,
                    None,
                )
            };
        };
        post();
        assert_eq!(receiver.try_recv(), Ok(()));
        drop(observer);
        post();
        assert_eq!(receiver.try_recv(), Err(async_channel::TryRecvError::Empty));
        drop(sender);
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, rc::Rc};

    use gpui_kit::TestAppContext;

    use super::*;

    #[gpui_kit::test]
    fn forcing_reduced_motion_ignores_changes_until_follow_system_is_restored(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            system_changed(true, cx);
            // Explicitly choosing the already-current value must still win later.
            choose(true, cx);
            system_changed(false, cx);
            assert!(cx.reduce_motion());
            choose(false, cx);
            assert!(!cx.reduce_motion());
            system_changed(true, cx);
            assert!(cx.reduce_motion());
        });
    }

    #[gpui_kit::test]
    fn initializes_and_updates_gpui_without_writing_the_source(cx: &mut TestAppContext) {
        let source = Rc::new(Cell::new(true));
        let (sender, receiver) = async_channel::bounded(1);
        let monitor = cx.update(|cx| {
            let source = source.clone();
            follow(cx, receiver, move || source.get())
        });
        assert!(cx.update(|cx| cx.reduce_motion()));

        source.set(false);
        cx.run_until_parked();
        assert!(cx.update(|cx| cx.reduce_motion()), "no polling");
        sender.try_send(()).unwrap();
        cx.run_until_parked();
        assert!(!cx.update(|cx| cx.reduce_motion()));

        sender.try_send(()).unwrap();
        source.set(true);
        assert_eq!(
            sender.try_send(()),
            Err(async_channel::TrySendError::Full(()))
        );
        cx.run_until_parked();
        assert!(cx.update(|cx| cx.reduce_motion()), "reads the latest value");
        drop(monitor);
    }
}
