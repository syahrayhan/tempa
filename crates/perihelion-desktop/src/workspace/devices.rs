//! The Device tabs of the right panel, and the device floating over the chat.
//! Every tab has its own [`DeviceView`]; closing a tab ends its stream and
//! leaves the device running.

use super::right_panel::Surface;
use super::*;
use gpui_kit::base::TestSupportExt as _;

/// Ends the device hub and its helpers with Perihelion; devices keep running. The
/// hook is the app's and holds the engine itself: on macOS the window, and the
/// workspace with it, can be long closed when Perihelion quits.
pub fn stop_devices_on_quit(engine: Engine, cx: &mut App) {
    cx.on_app_quit(move |_| {
        engine.devices().close();
        std::future::ready(())
    })
    .detach();
}

/// A chat and the slot of one of its Device tabs.
type Key = (ThreadId, u8);

#[derive(Default)]
pub(super) struct DeviceTabs {
    views: HashMap<Key, (Entity<DeviceView>, Subscription)>,
    /// The slot of the device floating over each chat.
    pub(super) floating: HashMap<ThreadId, u8>,
}

impl DeviceTabs {
    /// Forgets the views of chats that are gone.
    pub(super) fn drop_chats(&mut self, gone: impl Fn(&ThreadId) -> bool) {
        self.views.retain(|(thread, _), _| !gone(thread));
        self.floating.retain(|thread, _| !gone(thread));
    }

    /// Whether a device floats over `chat`.
    pub(super) fn floats_over(&self, chat: &ThreadId) -> bool {
        self.floating.contains_key(chat)
    }

    /// Forgets the view of a tab that closed.
    pub(super) fn close(&mut self, key: &Key) {
        self.views.remove(key);
        if self.floating.get(&key.0) == Some(&key.1) {
            self.floating.remove(&key.0);
        }
    }

    pub(super) fn has_view(&self, key: &Key) -> bool {
        self.views.contains_key(key)
    }

    /// The tab of `chat` that shows `device`.
    pub(super) fn slot_of(
        &self,
        chat: &ThreadId,
        device: &perihelion_engine::Device,
        cx: &App,
    ) -> Option<u8> {
        let found = self.views.iter().find(|(key, (view, _))| {
            key.0 == *chat && view.read(cx).device().is_some_and(|d| d.same(device))
        });
        found.map(|(key, _)| key.1)
    }

    /// The devices the Device tabs of `chat` show.
    pub(super) fn open_in(&self, chat: &ThreadId, cx: &App) -> Vec<perihelion_engine::Device> {
        let mut views: Vec<_> = self
            .views
            .iter()
            .filter(|(key, _)| key.0 == *chat)
            .collect();
        views.sort_by_key(|(key, _)| key.1);
        views
            .into_iter()
            .filter_map(|(_, (view, _))| view.read(cx).device().cloned())
            .collect()
    }
}

impl Workspace {
    fn device_key(&self, slot: u8) -> Option<Key> {
        Some((self.open.as_ref()?.thread.id.clone(), slot))
    }

    /// The view of the open chat's Device tab in `slot`.
    pub(super) fn device_view(&self, slot: u8) -> Option<&Entity<DeviceView>> {
        let (view, _) = self.devices.views.get(&self.device_key(slot)?)?;
        Some(view)
    }

    pub(super) fn ensure_devices(&mut self, slot: u8, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(key) = self.device_key(slot) {
            self.ensure_device_view(key, window, cx);
        }
    }

    pub(super) fn ensure_device_view(
        &mut self,
        key: Key,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<DeviceView> {
        if let Some((view, _)) = self.devices.views.get(&key) {
            return view.clone();
        }
        let engine = self.engine.clone();
        let dir = self.data_dir.join("screenshots");
        let view = cx.new(|cx| DeviceView::new(engine, dir, window, cx));
        let owner = key.clone();
        let subscription = cx.subscribe_in(&view, window, move |this, view, event, window, cx| {
            this.on_device_event(&owner, view, event, window, cx);
            cx.notify();
        });
        self.devices.views.insert(key, (view.clone(), subscription));
        view
    }

    fn on_device_event(
        &mut self,
        key: &Key,
        view: &Entity<DeviceView>,
        event: &DeviceEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            // Closing the floating box keeps the tab; powering off does not.
            DeviceEvent::Close
                if self.devices.floating.get(&key.0) == Some(&key.1)
                    && view.read(cx).device_id().is_some() =>
            {
                self.dock_device(&key.0, cx)
            }
            DeviceEvent::Close => self.close_device_tab(key, window, cx),
            DeviceEvent::AttachScreenshot(path) => {
                let workdir = self.terminal_dir();
                let shown = attachment_label(path, &workdir);
                if !self.attached_files.contains(&shown) {
                    self.attached_files.push(shown);
                    self.schedule_composer_draft_save(cx);
                }
                self.uncover_chat(window, cx);
                self.composer
                    .update(cx, |state, cx| state.focus(window, cx));
            }
            DeviceEvent::Float => {
                self.dock_device(&key.0, cx);
                self.devices.floating.insert(key.0.clone(), key.1);
                view.update(cx, |view, cx| view.set_floating(true, cx));
                self.close_right_panel(window, cx);
            }
            DeviceEvent::Dock => {
                self.dock_device(&key.0, cx);
                self.open_surface(Surface::Device(key.1), window, cx);
            }
            // A device has one tab: show the one that already has it.
            DeviceEvent::Opened(device) => {
                let other = self.devices.views.iter().find(|(other, (view, _))| {
                    other.0 == key.0
                        && **other != *key
                        && view.read(cx).device().is_some_and(|d| d.same(device))
                });
                if let Some(slot) = other.map(|(other, _)| other.1) {
                    self.close_device_tab(key, window, cx);
                    self.open_surface(Surface::Device(slot), window, cx);
                }
            }
            DeviceEvent::SettingsChanged(settings) => self.apply_settings((**settings).clone(), cx),
        }
    }

    fn dock_device(&mut self, chat: &ThreadId, cx: &mut Context<Self>) {
        if let Some(slot) = self.devices.floating.remove(chat)
            && let Some((view, _)) = self.devices.views.get(&(chat.clone(), slot))
        {
            view.update(cx, |view, cx| view.set_floating(false, cx));
        }
    }

    pub(super) fn close_device_tab(
        &mut self,
        key: &Key,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .open
            .as_ref()
            .is_some_and(|open| open.thread.id == key.0)
        {
            self.close_surface(Surface::Device(key.1), window, cx);
        } else {
            self.forget_tab(&key.0, Surface::Device(key.1));
            self.drop_device_view(key, cx);
        }
    }

    /// Forgets the view of a tab that closed, and releases what the chat's
    /// agent held of its device.
    pub(super) fn drop_device_view(&mut self, key: &Key, cx: &mut Context<Self>) {
        let device = self
            .devices
            .views
            .get(key)
            .and_then(|(view, _)| view.read(cx).device().cloned());
        self.devices.close(key);
        if let Some(device) = device {
            let (devices, chat) = (self.engine.devices(), key.0.clone());
            cx.background_spawn(async move { devices.release_agent_device(&chat, &device) })
                .detach();
        }
    }

    /// Screens are native views: each is told whether it may draw.
    pub(super) fn sync_device_visibility(&mut self, cx: &mut Context<Self>) {
        let open = self.open.as_ref().map(|open| open.thread.id.clone());
        let surface = self.surface();
        // The panel showing the floating device takes it back.
        if let Some(thread) = &open
            && self
                .devices
                .floating
                .get(thread)
                .is_some_and(|slot| surface == Some(Surface::Device(*slot)))
        {
            self.dock_device(thread, cx);
        }
        let uncovered = !self.native_views_covered();
        for ((thread, slot), (view, _)) in &self.devices.views {
            let shown = uncovered
                && open.as_ref() == Some(thread)
                && (surface == Some(Surface::Device(*slot))
                    || self.devices.floating.get(thread) == Some(slot));
            view.update(cx, |view, cx| view.set_shown(shown, cx));
        }
    }

    pub(super) fn apply_device_settings(&mut self, settings: &AppSettings, cx: &mut Context<Self>) {
        for (view, _) in self.devices.views.values() {
            view.update(cx, |view, cx| view.apply_settings(settings, cx));
        }
        let agents = |s: &AppSettings| s.use_devices && s.agent_device_access;
        if agents(&self.settings) && !agents(settings) {
            // What agents hold ends now, not with their next session.
            let devices = self.engine.devices();
            cx.background_spawn(async move { devices.end_agents() })
                .detach();
        }
        if self.settings.use_devices && !settings.use_devices {
            let floating: Vec<ThreadId> = self.devices.floating.keys().cloned().collect();
            for chat in floating {
                self.dock_device(&chat, cx);
            }
            // Cancelled now, so that turning them on again is not undone by it.
            let end = self.engine.devices().begin_stop();
            cx.background_spawn(async move { end() }).detach();
        }
    }

    /// The device floating over the chat, bottom right.
    pub(super) fn render_floating_device(
        &self,
        dock_w: Pixels,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.panel != Panel::Chat {
            return None;
        }
        let slot = *self.devices.floating.get(&self.open.as_ref()?.thread.id)?;
        let view = self.device_view(slot)?.clone();
        let (right, width) = (dock_w + px(16.), px(300.));
        let viewport = window.viewport_size().height;
        let room = viewport - px(120.) - self.top_under_toasts(dock_w, right, width, window);
        let height = (viewport - px(200.)).min(px(560.)).min(room).max(px(0.));
        Some(
            div()
                .id("device-floating")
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
                .child(view)
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use super::*;
    use gpui_kit::{TestAppContext, test::TestWindowExt as _};

    #[gpui_kit::test]
    fn turning_devices_off_stops_the_hub(cx: &mut TestAppContext) {
        let (owner, _window, _ids, _dirs) = window_with_chats(cx, &["One"]);
        let devices = cx.read(|app| owner.read(app).engine.devices());
        let mut settings = cx.read(|app| owner.read(app).settings.clone());
        settings.use_devices = true;
        cx.update(|app| owner.update(app, |view, cx| view.apply_settings(settings.clone(), cx)));
        devices.attach(1, "secret");
        settings.use_devices = false;
        cx.update(|app| owner.update(app, |view, cx| view.apply_settings(settings, cx)));
        assert_eq!(devices.access(), None);
    }

    #[gpui_kit::test]
    fn turning_agent_access_off_keeps_the_devices_and_the_hub(cx: &mut TestAppContext) {
        let (owner, _window, _ids, _dirs) = window_with_chats(cx, &["One"]);
        let devices = cx.read(|app| owner.read(app).engine.devices());
        let mut settings = cx.read(|app| owner.read(app).settings.clone());
        settings.use_devices = true;
        settings.agent_device_access = true;
        cx.update(|app| owner.update(app, |view, cx| view.apply_settings(settings.clone(), cx)));
        devices.attach(1, "secret");
        settings.agent_device_access = false;
        cx.update(|app| owner.update(app, |view, cx| view.apply_settings(settings, cx)));
        cx.run_until_parked();
        assert!(devices.access().is_some());
    }

    #[gpui_kit::test]
    fn quitting_with_the_window_closed_stops_the_hub(cx: &mut TestAppContext) {
        let (owner, window, _ids, _dirs) = window_with_chats(cx, &["One"]);
        let engine = cx.read(|app| owner.read(app).engine.clone());
        cx.update(|app| stop_devices_on_quit(engine.clone(), app));
        engine.devices().attach(1, "secret");
        // As on macOS: the window and its workspace go, the app stays.
        drop(owner);
        cx.update_window(window, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
        cx.update(|app| app.shutdown());
        assert_eq!(engine.devices().access(), None);
    }

    #[gpui_kit::test]
    fn a_deleted_chat_takes_its_device_views_with_it(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                view.open_surface(Surface::Device(0), window, cx);
                view.devices.floating.insert(ids[0].clone(), 1);
            });
            window.render_frame(app);
            owner.update(app, |view, _| view.drop_right_panels(|id| *id == ids[0]));
        })
        .unwrap();
        cx.read(|app| {
            let devices = &owner.read(app).devices;
            assert!(devices.views.is_empty() && devices.floating.is_empty());
        });
    }

    #[gpui_kit::test]
    fn each_device_has_a_tab_which_floats_and_closes(cx: &mut TestAppContext) {
        let (owner, window, _ids, _dirs) = window_with_chats(cx, &["One"]);
        let emit = |app: &mut App, slot: u8, event: DeviceEvent| {
            let view = owner.read(app).device_view(slot).unwrap().clone();
            view.update(app, |_, cx| cx.emit(event));
        };
        cx.update_window(window, |_, window, app| {
            owner.update(app, |view, cx| {
                view.open_surface(Surface::Device(0), window, cx)
            });
            window.render_frame(app);
            assert_eq!(owner.read(app).surface(), Some(Surface::Device(1)));
            window.click("panel-add", app);
            window.render_frame(app);
            window.press("m", app);
            window.render_frame(app);
            assert_eq!(owner.read(app).surface(), Some(Surface::Device(2)));
            assert!(window.try_find("panel-tab-device-2").is_some());
            emit(app, 2, DeviceEvent::Float);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            assert!(!owner.read(app).right_panel_shown());
            assert!(window.try_find("device-floating").is_some());
            // The panel showing that tab takes the device back.
            owner.update(app, |view, cx| view.toggle_right_panel(window, cx));
            window.render_frame(app);
            window.render_frame(app);
            assert!(window.try_find("device-floating").is_none());

            // A device already open in a tab is shown there.
            for (slot, id) in [(1, "AAA"), (2, "AAA")] {
                let view = owner.read(app).device_view(slot).unwrap().clone();
                view.update(app, |view, _| view.show_for_test(id));
            }
            let view = owner.read(app).device_view(2).unwrap();
            let opened = view.read(app).device().unwrap().clone();
            emit(app, 2, DeviceEvent::Opened(opened));
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            assert_eq!(owner.read(app).surface(), Some(Surface::Device(1)));
            assert!(owner.read(app).device_view(2).is_none());
            emit(app, 1, DeviceEvent::Close);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, window, app| {
            window.render_frame(app);
            assert_eq!(owner.read(app).surface(), None);
            assert!(owner.read(app).device_view(1).is_none());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn the_recent_threads_list_hides_the_device_screen(cx: &mut TestAppContext) {
        use gpui_kit::{Modifiers, VisualTestContext};
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two"]);
        let screen_shown = |cx: &mut TestAppContext| {
            cx.run_until_parked();
            cx.update_window(window, |_, window, app| {
                window.render_frame(app);
                let view = owner.read(app).device_view(1).unwrap();
                view.read(app).is_shown()
            })
            .unwrap()
        };
        cx.update_window(window, |_, window, app| {
            owner.update(app, |this, cx| {
                this.open_thread(&ids[0], window, cx);
                this.open_thread(&ids[1], window, cx);
                this.open_surface(Surface::Device(0), window, cx);
            });
        })
        .unwrap();
        assert!(screen_shown(cx));
        VisualTestContext::from_window(window, cx).simulate_modifiers_change(Modifiers {
            control: true,
            ..Default::default()
        });
        cx.update_window(window, |_, window, app| {
            window.dispatch_action(Box::new(super::super::RecentThreadNext), app);
        })
        .unwrap();
        cx.background_executor
            .advance_clock(Duration::from_millis(250));
        assert!(!screen_shown(cx));
        cx.update_window(window, |_, window, app| window.press("escape", app))
            .unwrap();
        assert!(screen_shown(cx));
    }
}
