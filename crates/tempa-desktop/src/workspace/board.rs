//! The board: every live chat across projects as cards in three columns,
//! what needs you, what is working, and what is idle, for running many agents
//! at once without opening each chat.

use super::*;

/// A column of the board.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BoardColumn {
    NeedsYou,
    Working,
    Idle,
}

impl BoardColumn {
    pub(super) const ALL: [BoardColumn; 3] = [
        BoardColumn::NeedsYou,
        BoardColumn::Working,
        BoardColumn::Idle,
    ];

    pub(super) fn title(self) -> &'static str {
        match self {
            BoardColumn::NeedsYou => "Needs you",
            BoardColumn::Working => "Working",
            BoardColumn::Idle => "Idle",
        }
    }
}

/// Where a chat goes on the board. `needs_you` is its "Needs you" reason.
pub(super) fn board_column(status: ThreadStatus, needs_you: Option<&str>) -> Option<BoardColumn> {
    match status {
        ThreadStatus::Archived => None,
        _ if needs_you.is_some() => Some(BoardColumn::NeedsYou),
        ThreadStatus::Running => Some(BoardColumn::Working),
        _ => Some(BoardColumn::Idle),
    }
}

/// One card.
struct BoardCard {
    thread_id: ThreadId,
    title: String,
    project: String,
    detail: String,
    updated_at: i64,
}

impl Workspace {
    /// Shows or hides the board.
    pub(super) fn toggle_board(&mut self, cx: &mut Context<Self>) {
        self.panel = if self.panel == Panel::Board {
            Panel::Chat
        } else {
            Panel::Board
        };
        cx.notify();
    }

    fn board_cards(&self) -> Vec<(BoardColumn, BoardCard)> {
        let reasons: HashMap<ThreadId, &'static str> = self
            .threads_needing_you()
            .into_iter()
            .map(|(thread, _, reason)| (thread.id.clone(), reason))
            .collect();
        let mut cards = Vec::new();
        for entry in &self.projects {
            for thread in &entry.threads {
                let reason = reasons.get(&thread.id).copied();
                let Some(column) = board_column(thread.status, reason) else {
                    continue;
                };
                let place = if thread.worktree_path.is_some() {
                    "worktree"
                } else {
                    "project folder"
                };
                let detail = match (column, reason) {
                    (_, Some(reason)) => reason.to_owned(),
                    (BoardColumn::Working, _) => format!("Agent running · {place}"),
                    _ => format!("Idle · {place}"),
                };
                cards.push((
                    column,
                    BoardCard {
                        thread_id: thread.id.clone(),
                        title: if thread.title.is_empty() {
                            UNTITLED.to_owned()
                        } else {
                            thread.title.clone()
                        },
                        project: entry.project.name.clone(),
                        detail,
                        updated_at: thread.updated_at,
                    },
                ));
            }
        }
        cards.sort_by_key(|card| std::cmp::Reverse(card.1.updated_at));
        cards
    }

    pub(super) fn render_board(&self, cx: &mut Context<Self>) -> AnyElement {
        let palette = theme::palette(cx);
        let border = cx.theme().border;
        let muted = cx.theme().muted_foreground;
        let cards = self.board_cards();
        let open_id = self.open.as_ref().map(|open| open.thread.id.clone());
        let columns = BoardColumn::ALL.into_iter().map(|column| {
            let in_column: Vec<&BoardCard> = cards
                .iter()
                .filter(|(c, _)| *c == column)
                .map(|(_, card)| card)
                .collect();
            let count = in_column.len();
            let items = in_column.into_iter().map(|card| {
                let id = card.thread_id.clone();
                let selected = open_id.as_ref() == Some(&card.thread_id);
                v_flex()
                    .id(SharedString::from(format!("board-{}", card.thread_id)))
                    .p_3()
                    .gap_1()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(if selected { palette.accent } else { border })
                    .bg(palette.surface)
                    .cursor_pointer()
                    .hover(|style| style.bg(palette.inset))
                    .child(div().text_sm().truncate().child(card.title.clone()))
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .truncate()
                            .child(format!("{} · {}", card.project, card.detail)),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.panel = Panel::Chat;
                        this.open_thread(&id, window, cx);
                        cx.notify();
                    }))
            });
            v_flex()
                .flex_1()
                .min_w_0()
                .max_h_full()
                .p_3()
                .gap_2p5()
                .rounded(cx.theme().radius_lg)
                .bg(palette.inset)
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(div().text_sm().font_medium().child(column.title()))
                        .child(
                            div()
                                .px_2()
                                .py_0p5()
                                .rounded_full()
                                .bg(palette.surface)
                                .text_xs()
                                .text_color(muted)
                                .child(count.to_string()),
                        ),
                )
                .child(
                    v_flex()
                        .id(SharedString::from(format!("board-col-{}", column.title())))
                        .flex_1()
                        .min_h_0()
                        .gap_2()
                        .overflow_y_scroll()
                        .children(items)
                        .when(count == 0, |this| {
                            this.child(div().text_xs().text_color(muted).child("Nothing here."))
                        }),
                )
        });
        v_flex()
            .size_full()
            .child(
                theme::layout::panel_header(cx)
                    .justify_between()
                    .child(div().text_sm().font_medium().child("Board"))
                    .child(
                        Button::new("board-close")
                            .ghost()
                            .small()
                            .label("Back to chat")
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_board(cx))),
                    ),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .p_6()
                    .gap_5()
                    .items_start()
                    .children(columns),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chats_land_in_the_right_column() {
        assert_eq!(board_column(ThreadStatus::Archived, None), None);
        assert_eq!(
            board_column(ThreadStatus::NeedsApproval, Some("Needs approval")),
            Some(BoardColumn::NeedsYou)
        );
        assert_eq!(
            board_column(ThreadStatus::Running, None),
            Some(BoardColumn::Working)
        );
        assert_eq!(
            board_column(ThreadStatus::Idle, None),
            Some(BoardColumn::Idle)
        );
        assert_eq!(
            board_column(ThreadStatus::Idle, Some("Done, not seen yet")),
            Some(BoardColumn::NeedsYou)
        );
        assert_eq!(
            board_column(ThreadStatus::Failed, None),
            Some(BoardColumn::Idle)
        );
    }
}
