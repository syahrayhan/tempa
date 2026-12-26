//! Which shells of a folder share the screen, as T3 Code's terminal groups.
//! Plain data over the shells' ids; the shells stay in the folder's own list,
//! in the order they were started.

/// The most shells side by side or stacked.
pub(super) const MAX_PER_GROUP: usize = 4;

/// Shells drawn together.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Group<T> {
    pub ids: Vec<T>,
    /// Over one another instead of side by side.
    pub stacked: bool,
}

/// One folder's groups. Only what was split is kept: every other shell is a
/// group of its own, so a shell that is started elsewhere needs no bookkeeping
/// and none is left without a pane.
#[derive(Clone, Debug)]
pub(super) struct Groups<T>(Vec<Group<T>>);

impl<T> Default for Groups<T> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<T: Copy + PartialEq> Groups<T> {
    /// The groups of the shells `all`: what is gone is left out, an emptied
    /// group with it, and what is in none follows as a group of its own.
    pub fn of(&self, all: &[T]) -> Vec<Group<T>> {
        let mut groups: Vec<Group<T>> = self
            .0
            .iter()
            .map(|group| Group {
                ids: group
                    .ids
                    .iter()
                    .copied()
                    .filter(|id| all.contains(id))
                    .collect(),
                stacked: group.stacked,
            })
            .filter(|group| !group.ids.is_empty())
            .collect();
        let alone: Vec<_> = all
            .iter()
            .copied()
            .filter(|id| !groups.iter().any(|group| group.ids.contains(id)))
            .map(|id| Group {
                ids: vec![id],
                stacked: false,
            })
            .collect();
        groups.extend(alone);
        groups
    }

    /// The group that holds `id`.
    pub fn group_of(&self, all: &[T], id: T) -> Option<Group<T>> {
        self.of(all)
            .into_iter()
            .find(|group| group.ids.contains(&id))
    }

    /// Whether the group of `id` takes no more shells.
    pub fn full(&self, all: &[T], id: T) -> bool {
        self.group_of(all, id)
            .is_some_and(|group| group.ids.len() >= MAX_PER_GROUP)
    }

    /// Moves `new` beside `anchor`, after it, and turns the group to `stacked`.
    /// Nothing happens when that group is full.
    pub fn split(&mut self, all: &[T], anchor: T, new: T, stacked: bool) {
        if new == anchor || !all.contains(&anchor) || self.full(all, anchor) {
            return;
        }
        let mut groups = self.of(all);
        for group in &mut groups {
            group.ids.retain(|id| *id != new);
        }
        groups.retain(|group| !group.ids.is_empty());
        for group in &mut groups {
            if let Some(ix) = group.ids.iter().position(|id| *id == anchor) {
                group.ids.insert(ix + 1, new);
                group.stacked = stacked;
            }
        }
        self.0 = groups;
    }

    /// `new` takes the place of `old`, which is gone.
    pub fn replace(&mut self, old: T, new: T) {
        for id in self.0.iter_mut().flat_map(|group| &mut group.ids) {
            if *id == old {
                *id = new;
            }
        }
    }

    /// The shells in the order Next and Previous go through them: group by
    /// group, the group with the oldest shell first.
    pub fn order(&self, all: &[T]) -> Vec<T> {
        let mut groups = self.of(all);
        groups.sort_by_key(|group| {
            all.iter()
                .position(|id| group.ids.contains(id))
                .unwrap_or(usize::MAX)
        });
        groups.into_iter().flat_map(|group| group.ids).collect()
    }

    /// The shell to show once `closed`, the active one, goes: the next of its
    /// group, else the one before, else the one that moves into its place.
    pub fn after_close(&self, all: &[T], closed: T) -> Option<T> {
        let ids = self.group_of(all, closed)?.ids;
        let ix = ids.iter().position(|id| *id == closed)?;
        let beside = ids
            .get(ix + 1)
            .or_else(|| ix.checked_sub(1).and_then(|ix| ids.get(ix)));
        beside.copied().or_else(|| {
            let at = all.iter().position(|id| *id == closed)?;
            let rest: Vec<T> = all.iter().copied().filter(|id| *id != closed).collect();
            rest.get(at.min(rest.len().checked_sub(1)?)).copied()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn group(ids: &[u8], stacked: bool) -> Group<u8> {
        Group {
            ids: ids.to_vec(),
            stacked,
        }
    }

    #[test]
    fn a_shell_nobody_split_is_alone() {
        let groups = Groups::<u8>::default();
        assert_eq!(groups.of(&[]), vec![]);
        assert_eq!(
            groups.of(&[1, 2]),
            vec![group(&[1], false), group(&[2], false)]
        );
        assert_eq!(groups.group_of(&[1, 2], 2), Some(group(&[2], false)));
    }

    #[test]
    fn splitting_puts_the_new_shell_after_the_active_one() {
        let mut groups = Groups::default();
        groups.split(&[1, 2], 1, 2, false);
        assert_eq!(groups.of(&[1, 2]), vec![group(&[1, 2], false)]);
        // The group turns with the last split.
        groups.split(&[1, 2, 3], 1, 3, true);
        assert_eq!(groups.of(&[1, 2, 3]), vec![group(&[1, 3, 2], true)]);
        groups.split(&[1, 2, 3, 4], 2, 4, false);
        assert_eq!(groups.of(&[1, 2, 3, 4]), vec![group(&[1, 3, 2, 4], false)]);
    }

    #[test]
    fn a_group_holds_four_at_most() {
        let all = [1, 2, 3, 4, 5];
        let mut groups = Groups::default();
        for new in 2..=4 {
            groups.split(&all[..usize::from(new)], 1, new, false);
        }
        assert!(groups.full(&all, 1));
        assert!(!groups.full(&all, 5));
        groups.split(&all, 1, 5, true);
        assert_eq!(
            groups.of(&all),
            vec![group(&[1, 4, 3, 2], false), group(&[5], false)]
        );
    }

    #[test]
    fn a_closed_shell_leaves_its_group_and_an_empty_group_goes() {
        let mut groups = Groups::default();
        groups.split(&[1, 2], 1, 2, true);
        groups.split(&[1, 2, 3, 4], 3, 4, false);
        assert_eq!(
            groups.of(&[2, 3, 4]),
            vec![group(&[2], true), group(&[3, 4], false)]
        );
        assert_eq!(groups.of(&[3, 4]), vec![group(&[3, 4], false)]);
        assert_eq!(groups.of(&[]), vec![]);
    }

    #[test]
    fn closing_shows_the_neighbour_first() {
        let mut groups = Groups::default();
        // 1 | 2 | 3 side by side, 4 alone, 5 alone.
        let all = [1, 2, 3, 4, 5];
        groups.split(&all[..2], 1, 2, false);
        groups.split(&all[..3], 2, 3, false);
        assert_eq!(groups.after_close(&all, 1), Some(2));
        assert_eq!(groups.after_close(&all, 2), Some(3));
        assert_eq!(groups.after_close(&all, 3), Some(2));
        // Alone, the shell that takes its place in the list, else the last one.
        assert_eq!(groups.after_close(&all, 4), Some(5));
        assert_eq!(groups.after_close(&all, 5), Some(4));
        assert_eq!(groups.after_close(&[1], 1), None);
    }

    #[test]
    fn next_and_previous_go_group_by_group() {
        let mut groups = Groups::default();
        groups.split(&[1, 2, 3], 1, 3, false);
        assert_eq!(groups.order(&[1, 2, 3]), vec![1, 3, 2]);
        // With its oldest shell gone, the group falls behind.
        assert_eq!(groups.order(&[2, 3]), vec![2, 3]);
    }

    #[test]
    fn a_restarted_script_keeps_its_pane() {
        let mut groups = Groups::default();
        groups.split(&[1, 2], 1, 2, true);
        groups.replace(2, 7);
        assert_eq!(groups.of(&[1, 7]), vec![group(&[1, 7], true)]);
    }
}
