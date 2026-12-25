//! "Open workflows": what workflows and scheduled tasks have run, those that
//! wait for an answer first.

use gpui_kit::component::WindowExt as _;
use gpui_kit::{Entity, WeakEntity};
use perihelion_core::now_ms;
use perihelion_engine::ListedRun;

use super::*;
use crate::motion::Button;

struct RunsList {
    owner: WeakEntity<Workspace>,
    runs: Vec<ListedRun>,
}

fn line(run: &ListedRun, now: i64) -> String {
    let kind = if run.workflow {
        "Workflow"
    } else {
        "Scheduled task"
    };
    let age = crate::review_view::relative_age(now.max(0) as u64, run.started_at.max(0) as u64);
    format!("{kind} · {} · {age}", run.state)
}

impl RunsList {
    fn row(&self, ix: usize, run: &ListedRun, now: i64, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let thread = run.thread_id.clone();
        let owner = self.owner.clone();
        h_flex()
            .w_full()
            .gap_3()
            .py_2()
            .items_center()
            .border_t_1()
            .border_color(theme.border)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_sm().truncate().child(run.name.clone()))
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(line(run, now)),
                    )
                    .when_some(run.error.clone(), |column, error| {
                        column.child(div().text_xs().text_color(theme.danger).child(error))
                    }),
            )
            .when_some(thread, |row, thread| {
                row.child(
                    Button::new(("run-open", ix))
                        .ghost()
                        .small()
                        .label("Open thread")
                        .accessibility_label(format!("Open the thread of {}", run.name))
                        .on_click(move |_, window, cx| {
                            window.close_dialog(cx);
                            let _ = owner.update(cx, |this, cx| {
                                this.open_task_thread(&thread, window, cx);
                            });
                        }),
                )
            })
            .into_any_element()
    }
}

impl Render for RunsList {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = now_ms();
        let muted = cx.theme().muted_foreground;
        if self.runs.is_empty() {
            return div()
                .text_sm()
                .text_color(muted)
                .child("Nothing has run yet. Run a workflow or a scheduled task.");
        }
        // Those that need an answer are at the front of the list.
        let waiting = self.runs.iter().take_while(|run| run.needs_you).count();
        let heading =
            |title: &'static str| div().pt_3().pb_1().text_xs().text_color(muted).child(title);
        let mut list = v_flex();
        for (ix, run) in self.runs.iter().enumerate() {
            if ix == 0 && waiting > 0 {
                list = list.child(heading("Needs you"));
            }
            if ix == waiting {
                list = list.child(heading("All runs"));
            }
            list = list.child(self.row(ix, run, now, cx));
        }
        list
    }
}

impl Workspace {
    pub(super) fn open_runs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let engine = self.engine.clone();
        cx.spawn_in(window, async move |this, cx| {
            let runs = cx
                .background_spawn(async move { engine.listed_runs() })
                .await;
            let _ = this.update_in(cx, |this, window, cx| match runs {
                Ok(runs) => this.show_runs(runs, window, cx),
                Err(error) => this.fail("Couldn't list the runs", error),
            });
        })
        .detach();
    }

    fn show_runs(&mut self, runs: Vec<ListedRun>, window: &mut Window, cx: &mut Context<Self>) {
        let owner = cx.entity().downgrade();
        let list: Entity<RunsList> = cx.new(|_| RunsList { owner, runs });
        window.open_dialog(cx, move |dialog, window, _| {
            let room = window.viewport_size() - gpui_kit::size(px(48.), px(48.));
            dialog.title("Workflows").w(px(640.).min(room.width)).child(
                div()
                    .id("runs-dialog")
                    // Room for a focus ring at the edges.
                    .px_1()
                    .max_h((room.height - px(96.)).min(px(560.)))
                    .overflow_y_scroll()
                    .child(list.clone()),
            )
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_says_what_ran_how_and_when() {
        let mut run = ListedRun {
            name: "Nightly".into(),
            workflow: false,
            thread_id: None,
            started_at: 0,
            state: "Failed",
            error: None,
            needs_you: false,
        };
        assert_eq!(line(&run, 3_600_000), "Scheduled task · Failed · 1h ago");
        run.workflow = true;
        assert_eq!(line(&run, 0), "Workflow · Failed · just now");
    }
}
