//! Tells the process list which chat or terminal each child belongs to.

use gpui_kit::Context;
use perihelion_engine::ProcessOwner;

use super::{Panel, Workspace};

impl Workspace {
    pub(super) fn read_processes(&mut self, cx: &mut Context<Self>) {
        if self.panel != Panel::Settings {
            return;
        }
        let Some((view, _)) = &self.settings_view else {
            return;
        };
        let view = view.clone();
        let roots = self.process_roots(cx);
        view.update(cx, |view, cx| view.sample_processes(roots, cx));
    }

    fn process_roots(&self, cx: &Context<Self>) -> Vec<(u32, ProcessOwner)> {
        let mut roots = Vec::new();
        for live in self.live.values() {
            roots.push((
                live.connection.pid(),
                ProcessOwner::Chat(live.thread_id.clone()),
            ));
        }
        for (thread, side) in &self.side_chats {
            if let Some(pid) = side.pid() {
                roots.push((pid, ProcessOwner::Chat(thread.clone())));
            }
        }
        for (folder, views) in &self.terminals {
            let leaf = folder.file_name().unwrap_or(folder.as_os_str());
            let name = format!("Terminal in {}", leaf.to_string_lossy());
            for view in views {
                if let Some(pid) = view.read(cx).process_id() {
                    roots.push((pid, ProcessOwner::Named(name.clone())));
                }
            }
        }
        roots
    }
}
