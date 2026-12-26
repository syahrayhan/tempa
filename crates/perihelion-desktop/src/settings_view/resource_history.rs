//! What Perihelion and its processes used lately: CPU, memory and disk traffic
//! over a chosen period, as T3 Code's resource timeline.

use std::time::Duration;

use super::{Look, SettingsEvent, SettingsTab, SettingsView, format_bytes, setting_row};
use crate::motion::Button;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, Context, Hsla, InteractiveElement as _, IntoElement as _, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, Task, div, px, relative,
};
use perihelion_engine::{RESOURCE_WINDOWS, ResourceHistory, ResourceWindow};

const EVERY: Duration = Duration::from_secs(2);

pub(super) struct ResourcePanel {
    pub(super) open: bool,
    pub(super) window: ResourceWindow,
    pub(super) history: ResourceHistory,
    ticker: Option<Task<()>>,
}

impl Default for ResourcePanel {
    fn default() -> Self {
        Self {
            open: false,
            window: RESOURCE_WINDOWS[0],
            history: Default::default(),
            ticker: None,
        }
    }
}

#[cfg(target_os = "macos")]
fn thermal_state() -> &'static str {
    use objc2_foundation::{NSProcessInfo, NSProcessInfoThermalState as State};
    match NSProcessInfo::processInfo().thermalState() {
        State::Nominal => "Nominal",
        State::Fair => "Fair",
        State::Serious => "Serious",
        State::Critical => "Critical",
        _ => "Unknown",
    }
}

#[cfg(not(target_os = "macos"))]
fn thermal_state() -> &'static str {
    "Unknown"
}

fn window_label(window: ResourceWindow) -> &'static str {
    match window.minutes {
        5 => "5m",
        15 => "15m",
        30 => "30m",
        _ => "1h",
    }
}

fn cpu_time(secs: f64) -> String {
    if secs < 60.0 {
        format!("{secs:.1}s")
    } else {
        let secs = secs as u64;
        format!("{}m {}s", secs / 60, secs % 60)
    }
}

/// The share of the full height; a value above zero stays visible.
fn share(value: f64, max: f64) -> f32 {
    if value <= 0.0 {
        0.0
    } else {
        ((value / max.max(1.0)) as f32).max(0.02)
    }
}

impl SettingsView {
    pub(super) fn resource_rows(&self, look: &Look, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let panel = &self.resources;
        let toggle = Button::new("show-resource-history")
            .label(if panel.open { "Hide" } else { "Show" })
            .outline()
            .small()
            .accessibility_label(if panel.open {
                "Hide resource history"
            } else {
                "Show resource history"
            })
            .on_click(cx.listener(|this, _, _, cx| this.toggle_resources(cx)));
        let mut rows = vec![setting_row(
            look,
            "Resource history",
            Some(
                "What Perihelion and its processes used. Sampled every 2 seconds while the process list or this history is shown, kept in memory for an hour and never saved."
                    .into(),
            ),
            toggle,
        )];
        if !panel.open {
            return rows;
        }
        let windows = RESOURCE_WINDOWS.map(|window| (window_label(window), window));
        let period = self.segmented(
            "resource-window",
            "Resource history period",
            &windows,
            panel.window,
            |this, window, _, cx| {
                this.resources.window = window;
                this.read_history(cx);
                cx.notify();
            },
            cx,
        );
        rows.push(setting_row(
            look,
            "Period",
            Some(format!("Thermal state: {}", thermal_state()).into()),
            period,
        ));
        let history = &panel.history;
        let total = history.total;
        let cpu_color = look.muted;
        let read_color = cx.theme().info;
        let write_color = cx.theme().warning;
        let key = |color: Hsla, label: &'static str| {
            h_flex()
                .gap_1()
                .items_center()
                .child(div().w(px(10.)).h(px(6.)).rounded_full().bg(color))
                .child(label)
        };
        let max_cpu = history
            .buckets
            .iter()
            .fold(0.0, |max: f32, b| max.max(b.cpu_average));
        let max_io = history
            .buckets
            .iter()
            .map(|b| b.read.max(b.written))
            .max()
            .unwrap_or(0);
        let chart = h_flex().h(px(96.)).items_end().gap(px(2.)).children(
            history.buckets.iter().enumerate().map(|(index, bucket)| {
                let label: SharedString = format!(
                    "CPU avg {:.1}% · CPU peak {:.1}% · Read {} · Write {}",
                    bucket.cpu_average,
                    bucket.cpu_peak,
                    format_bytes(bucket.read),
                    format_bytes(bucket.written),
                )
                .into();
                let bar = |value: f32, color: Hsla| div().flex_1().h(relative(value)).bg(color);
                h_flex()
                    .id(("resource-bucket", index))
                    .aria_label(label.clone())
                    .flex_1()
                    .h_full()
                    .items_end()
                    .gap(px(1.))
                    .child(bar(
                        share(bucket.cpu_average.into(), max_cpu.into()),
                        cpu_color,
                    ))
                    .child(bar(share(bucket.read as f64, max_io as f64), read_color))
                    .child(bar(
                        share(bucket.written as f64, max_io as f64),
                        write_color,
                    ))
                    .tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx))
                    .test_support()
            }),
        );
        rows.push(
            v_flex()
                .px_4()
                .py_3()
                .gap_2()
                .child(div().text_sm().child(format!(
                    "CPU average {:.1}% · CPU peak {:.1}% · Memory peak {} · Read {} · Written {}",
                    total.cpu_average,
                    total.cpu_peak,
                    format_bytes(total.memory_peak),
                    format_bytes(total.read),
                    format_bytes(total.written),
                )))
                .child(
                    h_flex()
                        .gap_4()
                        .text_xs()
                        .text_color(look.muted)
                        .child(key(cpu_color, "CPU average"))
                        .child(key(read_color, "I/O reads"))
                        .child(key(write_color, "I/O writes")),
                )
                .child(chart)
                .into_any_element(),
        );
        if history.processes.is_empty() {
            rows.push(
                div()
                    .px_4()
                    .py_3()
                    .text_sm()
                    .text_color(look.muted)
                    .child("No retained process samples in this window.")
                    .into_any_element(),
            );
            return rows;
        }
        let line = |name: AnyElement, cells: [String; 5]| {
            h_flex()
                .px_4()
                .py_1()
                .gap_2()
                .items_center()
                .child(div().flex_1().min_w_0().child(name))
                .children(
                    cells
                        .into_iter()
                        .map(|cell| div().w(px(72.)).flex_none().text_xs().child(cell)),
                )
                .into_any_element()
        };
        rows.push(line(
            div().text_xs().child("Process").into_any_element(),
            ["CPU time", "Peak CPU", "Peak mem", "Read", "Write"].map(String::from),
        ));
        for process in &history.processes {
            let owner = process.owner.as_deref().unwrap_or("Perihelion");
            let name = v_flex()
                .child(div().truncate().text_sm().child(process.name.clone()))
                .child(
                    div()
                        .truncate()
                        .text_xs()
                        .text_color(look.muted)
                        .child(format!(
                            "{owner} · PID {} · {} samples",
                            process.pid, process.samples
                        )),
                )
                .into_any_element();
            rows.push(line(
                name,
                [
                    cpu_time(process.cpu_secs),
                    format!("{:.1}%", process.cpu_peak),
                    format_bytes(process.memory_peak),
                    format_bytes(process.read),
                    format_bytes(process.written),
                ],
            ));
        }
        rows
    }

    /// Sums the chosen period off the UI thread.
    fn read_history(&mut self, cx: &mut Context<Self>) {
        let (engine, window) = (self.engine.clone(), self.resources.window);
        cx.spawn(async move |this, cx| {
            let history = cx
                .background_executor()
                .spawn(async move { engine.resource_history(window) })
                .await;
            this.update(cx, |this, cx| this.show_history(window, history, cx))
                .ok();
        })
        .detach();
    }

    /// Shows a sum unless the period was changed or closed since it was asked.
    pub(super) fn show_history(
        &mut self,
        window: ResourceWindow,
        history: ResourceHistory,
        cx: &mut Context<Self>,
    ) {
        if self.resources.open && self.resources.window == window {
            self.resources.history = history;
            cx.notify();
        }
    }

    fn toggle_resources(&mut self, cx: &mut Context<Self>) {
        let open = !self.resources.open;
        self.resources = ResourcePanel::default();
        if open {
            self.resources.open = true;
            self.read_history(cx);
            cx.emit(SettingsEvent::ReadProcesses);
            self.resources.ticker = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(EVERY).await;
                    let watching = this.update(cx, |this, cx| {
                        let watching = this.tab == SettingsTab::Maintenance;
                        if watching {
                            cx.emit(SettingsEvent::ReadProcesses);
                        } else {
                            this.resources = ResourcePanel::default();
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{AppContext as _, TestAppContext, base::Root, size, test::TestWindowExt as _};
    use perihelion_engine::Engine;

    #[gpui_kit::test]
    fn the_history_fills_while_shown_and_not_while_hidden(cx: &mut TestAppContext) {
        let temp = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(temp.path()).unwrap();
        cx.update(gpui_kit::init);
        let mut view = None;
        let handle = cx.open_window(size(px(1200.), px(2000.)), |window, app| {
            let entity = app.new(|cx| SettingsView::new_unprobed(engine.clone(), None, window, cx));
            view = Some(entity.clone());
            Root::new(entity, window, app)
        });
        let view = view.unwrap();
        let click = |cx: &mut TestAppContext, id: &'static str| {
            cx.update_window(handle.into(), |_, window, app| {
                window.render_frame(app);
                window.click(id, app);
            })
            .unwrap();
            cx.run_until_parked();
        };
        let sample = |cx: &mut TestAppContext| {
            view.update(cx, |view, cx| view.sample_processes(Vec::new(), cx));
            cx.run_until_parked();
        };
        click(cx, "tab-Maintenance");
        sample(cx);
        assert!(
            engine
                .resource_history(RESOURCE_WINDOWS[0])
                .processes
                .is_empty()
        );

        click(cx, "show-resource-history");
        sample(cx);
        view.read_with(cx, |view, _| {
            // This process at least.
            assert!(!view.resources.history.processes.is_empty());
        });
        cx.update_window(handle.into(), |_, window, app| {
            window.render_frame(app);
            assert!(window.try_find(("resource-bucket", 0usize)).is_some());
        })
        .unwrap();

        click(cx, "show-resource-history");
        view.read_with(cx, |view, _| assert!(!view.resources.open));
    }
}
