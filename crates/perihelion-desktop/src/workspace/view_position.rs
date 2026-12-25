//! Chat navigation remembers the visible history item, not a pixel offset
//! measured in a different conversation or an outdated row index.
use super::*;

pub(super) struct ViewPosition {
    /// The top item, the kind of row that drew it, and how far into that row.
    anchor: Option<(ItemId, std::mem::Discriminant<transcript::Row>, Pixels)>,
    expanded: HashSet<ItemId>,
    expanded_runs: HashSet<ItemId>,
}

impl Workspace {
    pub(super) fn park_view_position(&mut self) {
        let Some(open) = &self.open else { return };
        let rows = open.transcript.sync(open, &self.transcript_scroll);
        let offset = self.transcript_scroll.logical_scroll_top();
        let anchor = (!self.transcript_scroll.is_following_tail())
            .then(|| rows.entries.get(offset.item_ix))
            .flatten()
            .and_then(|row| Some((open.items.get(row.item())?, row)))
            .map(|(item, row)| {
                let kind = std::mem::discriminant(row);
                (item.id.clone(), kind, offset.offset_in_item)
            });
        self.view_positions.insert(
            open.thread.id.clone(),
            ViewPosition {
                anchor,
                expanded: open.expanded.clone(),
                expanded_runs: open.expanded_runs.clone(),
            },
        );
    }

    pub(super) fn restore_view_position(&mut self) {
        let Some(open) = &mut self.open else { return };
        let Some(saved) = self.view_positions.remove(&open.thread.id) else {
            return;
        };
        open.expanded = saved.expanded;
        open.expanded_runs = saved.expanded_runs;
        let rows = open.transcript.sync(open, &self.transcript_scroll);
        if let Some((id, kind, offset)) = saved.anchor
            && let Some(index) = open.items.iter().position(|item| item.id == id)
        {
            let item_ix = rows.row_for(index);
            // The turn may have folded since; an offset into the old row
            // means nothing in the one that replaced it.
            let same = rows
                .entries
                .get(item_ix)
                .is_some_and(|row| std::mem::discriminant(row) == kind);
            self.transcript_scroll
                .set_follow_mode(gpui_kit::FollowMode::Normal);
            self.transcript_scroll.scroll_to(gpui_kit::ListOffset {
                item_ix,
                offset_in_item: if same { offset } else { px(0.) },
            });
        }
    }
}
