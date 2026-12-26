//! Answers the device tools of agents, and shows what they open: floating over
//! its chat, or in that chat's panel. The work is the engine's.

use std::collections::HashSet;

use perihelion_engine::{BridgeCall, Device, DeviceContext};

use super::right_panel::Surface;
use super::*;

impl Workspace {
    pub(super) fn on_device_call(
        &mut self,
        call: BridgeCall,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let chat = call.chat.clone();
        let running: HashSet<ThreadId> = self
            .live
            .values()
            .filter(|live| live.recorder.is_some())
            .map(|live| live.thread_id.clone())
            .collect();
        let context = DeviceContext {
            open: self.devices.open_in(&chat, cx),
            running: running.into_iter().collect(),
            stopped: call.stop_flag(),
        };
        let engine = self.engine.clone();
        let (asked, tool, args) = (chat.clone(), call.tool.clone(), call.args.clone());
        let work = cx
            .background_spawn(async move { engine.device_request(&asked, &tool, &args, &context) });
        cx.spawn_in(window, async move |this, cx| {
            let reply = work.await.map(|outcome| {
                let _ = this.update_in(cx, |this, window, cx| {
                    if let Some(device) = outcome.opened {
                        this.present_agent_device(&chat, device, window, cx);
                    }
                    for device in &outcome.closed {
                        this.close_agent_device(&chat, device, window, cx);
                    }
                });
                outcome.content
            });
            call.answer(reply);
        })
        .detach();
    }

    /// Shows a device the agent of `chat` opened: floating over the chat when
    /// "Auto-show floating preview" is on, else in its panel.
    pub(super) fn present_agent_device(
        &mut self,
        chat: &ThreadId,
        device: Device,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(slot) = self.device_slot(chat, &device, cx) else {
            self.notice = Some("Too many device tabs are open to show the agent's device.".into());
            return;
        };
        let surface = Surface::Device(slot);
        let key = (chat.clone(), slot);
        let view = self.ensure_device_view(key, window, cx);
        view.update(cx, |view, cx| view.show(device, cx));
        // A panel over the chat is not opened or floated past on its own.
        let narrow = self.panel_would_cover(window);
        let on_screen = self.panel_shows(chat, surface);
        let float = self.settings.browser_auto_float && !narrow;
        let dock = !self.settings.browser_auto_float && !narrow;
        let moved = self.right.moved(chat);
        self.add_panel_tab(chat, surface, dock, window, cx);
        self.right.note_agent(chat, moved);
        if float && !on_screen {
            self.devices.floating.insert(chat.clone(), slot);
            view.update(cx, |view, cx| view.set_floating(true, cx));
        }
        cx.notify();
    }

    /// The tab of `chat` that shows `device`, else a free one.
    fn device_slot(&self, chat: &ThreadId, device: &Device, cx: &App) -> Option<u8> {
        self.devices.slot_of(chat, device, cx).or_else(|| {
            (1..=right_panel::MAX_DEVICE_TABS).find(|slot| {
                !self.devices.has_view(&(chat.clone(), *slot))
                    && !self.panel_has(chat, Surface::Device(*slot))
            })
        })
    }

    /// Closes the tabs of `chat` that show the device its agent closed.
    fn close_agent_device(
        &mut self,
        chat: &ThreadId,
        device: &Device,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        while let Some(slot) = self.devices.slot_of(chat, device, cx) {
            self.close_device_tab(&(chat.clone(), slot), window, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts::tests::window_with_chats;
    use super::*;
    use gpui_kit::{TestAppContext, test::TestWindowExt as _};

    fn iphone() -> Device {
        Device {
            id: "AAA".into(),
            name: "iPhone".into(),
            version: "iOS 27.0".into(),
            platform: perihelion_engine::Platform::Ios,
            booted: true,
            physical: false,
            source: String::new(),
        }
    }

    #[gpui_kit::test]
    fn an_agents_device_floats_over_its_own_chat_or_docks(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One", "Two"]);
        let (one, two) = (ids[0].clone(), ids[1].clone());
        cx.update_window(window, |_, window, app| {
            owner.update(app, |this, cx| {
                this.open_thread(&one, window, cx);
                // Chat Two is not on screen: its device waits for it.
                this.present_agent_device(&two, iphone(), window, cx);
                this.present_agent_device(&two, iphone(), window, cx);
            });
            window.render_frame(app);
            assert!(window.try_find("device-floating").is_none());
            owner.update(app, |this, cx| this.open_thread(&two, window, cx));
            window.render_frame(app);
            assert!(window.try_find("device-floating").is_some());
            owner.update(app, |this, cx| {
                assert_eq!(this.devices.open_in(&two, cx), [iphone()]);
                assert!(this.devices.open_in(&one, cx).is_empty());
                this.close_agent_device(&two, &iphone(), window, cx);
                assert!(this.devices.open_in(&two, cx).is_empty());

                this.settings.browser_auto_float = false;
                this.present_agent_device(&two, iphone(), window, cx);
                assert!(!this.devices.floats_over(&two));
                assert_eq!(this.surface(), Some(Surface::Device(1)));
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn another_machines_tab_with_the_same_id_is_left_alone(cx: &mut TestAppContext) {
        let (owner, window, ids, _dirs) = window_with_chats(cx, &["One"]);
        let one = ids[0].clone();
        let remote = Device {
            source: "mac".into(),
            ..iphone()
        };
        cx.update_window(window, |_, window, app| {
            owner.update(app, |this, cx| {
                this.open_thread(&one, window, cx);
                this.present_agent_device(&one, remote.clone(), window, cx);
                this.present_agent_device(&one, iphone(), window, cx);
                assert_eq!(this.devices.open_in(&one, cx), [remote.clone(), iphone()]);
                this.close_agent_device(&one, &iphone(), window, cx);
                assert_eq!(
                    this.devices.open_in(&one, cx),
                    std::slice::from_ref(&remote)
                );
            });
        })
        .unwrap();
    }
}
