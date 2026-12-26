//! The programs Perihelion is running, what they use, and a way to stop one.

use std::collections::VecDeque;
use std::time::Duration;

use super::{Look, SettingsEvent, SettingsTab, SettingsView, format_bytes, setting_row};
use crate::motion::Button;
use gpui_kit::component::button::ButtonVariant;
use gpui_kit::component::{Sizable as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, Context, Hsla, InteractiveElement as _, IntoElement as _, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, Task, Window, div, px, relative,
};
use perihelion_engine::{Process, ProcessOwner, stop_process};

const EVERY: Duration = Duration::from_secs(2);
/// Two minutes of samples.
const HISTORY: usize = 60;

#[derive(Default)]
pub(super) struct ProcessPanel {
    open: bool,
    rows: Vec<Process>,
    /// Total CPU percent and memory bytes, oldest first.
    // shortcut: sampled only while the list is open; sample from launch if
    // people need to see what happened before they looked.
    history: VecDeque<(f32, u64)>,
    note: Option<SharedString>,
    sampling: bool,
    ticker: Option<Task<()>>,
}

fn age(secs: u64) -> String {
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 => format!("{}m", secs / 60),
        3600..86_400 => format!("{}h {}m", secs / 3600, secs % 3600 / 60),
        _ => format!("{}d {}h", secs / 86_400, secs % 86_400 / 3600),
    }
}

/// One bar per sample, scaled to the largest.
fn bars(
    id: &'static str,
    label: String,
    values: impl Iterator<Item = f32> + Clone,
    color: Hsla,
) -> AnyElement {
    let max = values.clone().fold(f32::MIN_POSITIVE, f32::max);
    v_flex()
        .flex_1()
        .gap_1()
        .child(div().text_xs().child(label.clone()))
        .child(
            h_flex()
                .id(id)
                .aria_label(label)
                .h(px(28.))
                .items_end()
                .gap(px(1.))
                .children(values.map(|value| {
                    div()
                        .flex_1()
                        .max_w(px(4.))
                        .h(relative((value / max).max(0.04)))
                        .bg(color)
                })),
        )
        .into_any_element()
}

impl SettingsView {
    pub(super) fn process_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let panel = &self.processes;
        let toggle = Button::new("show-processes")
            .label(if panel.open { "Hide" } else { "Show" })
            .outline()
            .small()
            .on_click(cx.listener(|this, _, _, cx| this.toggle_processes(cx)));
        let mut rows = vec![setting_row(
            look,
            "Running processes",
            Some("What Perihelion started: agents, terminals and the programs they run.".into()),
            toggle,
        )];
        if !panel.open {
            return rows;
        }
        if let Some(note) = &panel.note {
            rows.push(div().px_4().py_3().child(note.clone()).into_any_element());
        }
        // A sum of no floats is -0.0.
        let cpu = panel.rows.iter().fold(0.0, |total, p| total + p.cpu);
        let memory: u64 = panel.rows.iter().map(|p| p.memory_bytes).sum();
        rows.push(
            h_flex()
                .px_4()
                .py_3()
                .gap_4()
                .text_color(look.muted)
                .child(bars(
                    "cpu-history",
                    format!("CPU {cpu:.0}%"),
                    panel.history.iter().map(|sample| sample.0),
                    look.muted,
                ))
                .child(bars(
                    "memory-history",
                    format!("Memory {}", format_bytes(memory)),
                    panel.history.iter().map(|sample| sample.1 as f32),
                    look.muted,
                ))
                .into_any_element(),
        );
        if panel.rows.is_empty() && !panel.history.is_empty() {
            rows.push(
                div()
                    .px_4()
                    .py_3()
                    .text_sm()
                    .text_color(look.muted)
                    .child("No processes running.")
                    .into_any_element(),
            );
        }
        for process in &panel.rows {
            let owner = process.owner.clone().unwrap_or_else(|| "Perihelion".into());
            let (pid, started) = (process.pid, process.started.clone());
            let name = process.name.clone();
            let used_by = owner.clone();
            let stop = Button::new(("stop-process", pid as usize))
                .label("Stop")
                .outline()
                .xsmall()
                .accessibility_label(format!("Stop {name} (process {pid})"))
                .on_click(cx.listener(move |_, _, window, cx| {
                    confirm_stop(pid, &started, &name, &used_by, window, cx)
                }));
            rows.push(
                h_flex()
                    .px_4()
                    .py_2()
                    .gap_3()
                    .items_center()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().truncate().text_sm().child(process.name.clone()))
                            .child(
                                div()
                                    .truncate()
                                    .text_xs()
                                    .text_color(look.muted)
                                    .child(format!("{owner} · {}", age(process.age_secs))),
                            ),
                    )
                    .child(
                        div()
                            .w(px(52.))
                            .text_sm()
                            .child(format!("{:.1}%", process.cpu)),
                    )
                    .child(
                        div()
                            .w(px(76.))
                            .text_sm()
                            .child(format_bytes(process.memory_bytes)),
                    )
                    .child(stop)
                    .into_any_element(),
            );
        }
        rows
    }

    fn toggle_processes(&mut self, cx: &mut Context<Self>) {
        let open = !self.processes.open;
        self.processes = ProcessPanel::default();
        if open {
            self.processes.open = true;
            cx.emit(SettingsEvent::ReadProcesses);
            self.processes.ticker = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(EVERY).await;
                    let watching = this.update(cx, |this, cx| {
                        let watching = this.tab == SettingsTab::Maintenance;
                        if watching {
                            cx.emit(SettingsEvent::ReadProcesses);
                        } else {
                            this.processes = ProcessPanel::default();
                        }
                        watching
                    });
                    if !watching.unwrap_or(false) {
                        break;
                    }
                }
            }));
        }
        cx.notify();
    }

    /// Reads the list off the UI thread.
    pub(crate) fn sample_processes(
        &mut self,
        roots: Vec<(u32, ProcessOwner)>,
        cx: &mut Context<Self>,
    ) {
        if !(self.processes.open || self.resources.open) || self.processes.sampling {
            return;
        }
        self.processes.sampling = true;
        let engine = self.engine.clone();
        let window = self.resources.open.then_some(self.resources.window);
        cx.spawn(async move |this, cx| {
            let (read, history) = cx
                .background_executor()
                .spawn(async move {
                    let read = engine.processes(&roots);
                    let history = window.map(|w| (w, engine.resource_history(w)));
                    (read, history)
                })
                .await;
            this.update(cx, |this, cx| {
                let panel = &mut this.processes;
                panel.sampling = false;
                if let Some((window, history)) = history {
                    this.show_history(window, history, cx);
                }
                let panel = &mut this.processes;
                if !panel.open {
                    return;
                }
                match read {
                    Ok(rows) => {
                        panel.history.push_back((
                            rows.iter().map(|p| p.cpu).sum(),
                            rows.iter().map(|p| p.memory_bytes).sum(),
                        ));
                        if panel.history.len() > HISTORY {
                            panel.history.pop_front();
                        }
                        panel.rows = rows;
                    }
                    Err(error) => panel.note = Some(error.into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn stop_child(&mut self, pid: u32, started: String, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let stopped = cx
                .background_executor()
                .spawn(async move { stop_process(pid, &started) })
                .await;
            this.update(cx, |this, cx| {
                this.processes.note = stopped.err().map(Into::into);
                cx.emit(SettingsEvent::ReadProcesses);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

fn confirm_stop(
    pid: u32,
    started: &str,
    name: &str,
    owner: &str,
    window: &mut Window,
    cx: &mut Context<SettingsView>,
) {
    let view = cx.weak_entity();
    let title = format!("Stop {name}?");
    let description = format!(
        "Perihelion ends process {pid} and every process it started. What it is doing for {owner} is lost."
    );
    let started = started.to_string();
    crate::dialogs::alert(window, cx, move |alert, _, _| {
        let (view, started) = (view.clone(), started.clone());
        alert
            .title(title.clone())
            .description(description.clone())
            .ok_text("Stop")
            .ok_variant(ButtonVariant::Danger)
            .confirm()
            .on_ok(move |_, _, cx| {
                view.update(cx, |this, cx| this.stop_child(pid, started.clone(), cx))
                    .ok();
                true
            })
    });
}
