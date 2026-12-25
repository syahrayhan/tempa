//! Changed files as a folder tree, shared by the chat's changes card and the diff panel.

use std::cmp::Ordering;

use gpui_kit::component::h_flex;
use gpui_kit::{App, ParentElement as _, Styled as _, div, prelude::FluentBuilder as _};

use crate::theme;

/// One line of the changed-files tree.
#[derive(Debug, PartialEq)]
pub(crate) struct ChangeRow {
    pub(crate) depth: usize,
    /// Directory chains with a single child read as one, like `src/app`.
    pub(crate) name: String,
    pub(crate) path: String,
    pub(crate) folder: bool,
    pub(crate) additions: u32,
    pub(crate) deletions: u32,
}

/// A changed file: its path, added and removed lines.
pub(crate) type Change<'a> = (&'a str, u32, u32);

/// `changes` as a tree, showing what is inside the folders `open` names.
pub(crate) fn change_rows(changes: &[Change<'_>], open: &dyn Fn(&str) -> bool) -> Vec<ChangeRow> {
    fn level(
        changes: &[Change<'_>],
        prefix: &str,
        depth: usize,
        open: &dyn Fn(&str) -> bool,
        rows: &mut Vec<ChangeRow>,
    ) {
        let mut folders: std::collections::BTreeMap<&str, Vec<Change<'_>>> = Default::default();
        let mut files = Vec::new();
        for &change in changes {
            match change.0[prefix.len()..].split_once('/') {
                Some((folder, _)) => folders.entry(folder).or_default().push(change),
                None => files.push(change),
            }
        }
        for (folder, inside) in folders {
            // Extend the folder while everything below it shares the next one.
            let mut path = format!("{prefix}{folder}");
            while let Some(next) = inside[0].0[path.len() + 1..]
                .split_once('/')
                .map(|(next, _)| format!("{path}/{next}"))
                .filter(|next| inside.iter().all(|c| c.0.starts_with(&format!("{next}/"))))
            {
                path = next;
            }
            rows.push(ChangeRow {
                depth,
                name: path[prefix.len()..].to_owned(),
                folder: true,
                additions: inside.iter().map(|c| c.1).sum(),
                deletions: inside.iter().map(|c| c.2).sum(),
                path: path.clone(),
            });
            if open(&path) {
                level(&inside, &format!("{path}/"), depth + 1, open, rows);
            }
        }
        rows.extend(
            files
                .into_iter()
                .map(|(path, additions, deletions)| ChangeRow {
                    depth,
                    name: path[prefix.len()..].to_owned(),
                    path: path.to_owned(),
                    folder: false,
                    additions,
                    deletions,
                }),
        );
    }
    let mut rows = Vec::new();
    level(changes, "", 0, open, &mut rows);
    rows
}

/// The order [`change_rows`] lists paths in: folders before files, then by name.
pub(crate) fn tree_order(a: &str, b: &str) -> Ordering {
    let (mut a, mut b) = (a.split('/').peekable(), b.split('/').peekable());
    loop {
        let (Some(left), Some(right)) = (a.next(), b.next()) else {
            return Ordering::Equal;
        };
        let by_name = left.cmp(right);
        match (a.peek().is_some(), b.peek().is_some()) {
            (true, false) => return Ordering::Less,
            (false, true) => return Ordering::Greater,
            _ if by_name != Ordering::Equal => return by_name,
            _ => {}
        }
    }
}

/// `+71 −2`, leaving out a side without lines.
pub(crate) fn diff_stat(additions: u64, deletions: u64, cx: &App) -> gpui_kit::Div {
    let palette = theme::palette(cx);
    h_flex()
        .flex_none()
        .gap_1p5()
        .text_xs()
        .when(additions > 0, |this| {
            this.child(
                div()
                    .text_color(palette.added)
                    .child(format!("+{additions}")),
            )
        })
        .when(deletions > 0, |this| {
            this.child(
                div()
                    .text_color(palette.removed)
                    .child(format!("\u{2212}{deletions}")),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changed_files_group_into_folders_that_open_one_by_one() {
        let changes = [
            ("README.md", 1, 0),
            ("src/app/a.rs", 2, 1),
            ("src/app/b/c.rs", 3, 0),
        ];
        let shape = |open: &dyn Fn(&str) -> bool| -> Vec<(usize, String, u32)> {
            change_rows(&changes, open)
                .into_iter()
                .map(|row| (row.depth, row.name, row.additions))
                .collect()
        };
        let folder = (0, "src/app".to_owned(), 5);
        let readme = (0, "README.md".to_owned(), 1);
        assert_eq!(shape(&|_| false), [folder.clone(), readme.clone()]);
        assert_eq!(
            shape(&|path| path == "src/app"),
            [
                folder.clone(),
                (1, "b".to_owned(), 3),
                (1, "a.rs".to_owned(), 2),
                readme.clone()
            ]
        );
        assert_eq!(shape(&|_| true).len(), 5);
    }

    #[test]
    fn the_flat_order_matches_the_open_tree() {
        let mut paths = ["b.rs", "a/z.rs", "a/b/c.rs", "a-b/x.rs", "a.rs", "a/b.rs"];
        paths.sort_by(|a, b| tree_order(a, b));
        let changes: Vec<Change<'_>> = paths.iter().map(|path| (*path, 1, 0)).collect();
        let listed: Vec<String> = change_rows(&changes, &|_| true)
            .into_iter()
            .filter(|row| !row.folder)
            .map(|row| row.path)
            .collect();
        assert_eq!(listed, paths);
        assert_eq!(tree_order("a/b", "a/b"), Ordering::Equal);
    }
}
