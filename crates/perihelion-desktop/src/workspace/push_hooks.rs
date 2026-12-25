//! Names the repository's `pre-push` hook on the card that asks to push or to open a pull
//! request, as T3 Code does below Full access.

use super::*;

/// Reads, off the UI thread, the hook the waiting `request` would run and adds it to the card
/// of `live`, the agent under `key`.
pub(super) fn name_push_hook(
    live: &Live,
    key: &str,
    request: &str,
    tool_call: &str,
    title: &str,
    opens_pr: bool,
    cx: &mut Context<Workspace>,
) {
    let pushes = opens_pr
        || perihelion_git::asks_to_push(title)
        || live.tool_subjects.get(tool_call).is_some_and(|subject| {
            let mut commands = subject.commands.iter();
            commands.any(|command| perihelion_git::asks_to_push(command))
        });
    if !pushes {
        return;
    }
    // shortcut: looks in the chat's folder, not one the command changes to; follow `cd` and
    // `-C` if agents push from elsewhere.
    let workdir = live.workdir.clone();
    let key = key.to_owned();
    let request = request.to_owned();
    cx.spawn(async move |this, cx| {
        let rows = cx
            .background_spawn(async move {
                let hook = perihelion_git::pre_push_hook(&workdir).ok()??;
                let mut rows = Vec::new();
                // Only a pull request is sure to push the branch checked out.
                if opens_pr && let Ok(Some(branch)) = perihelion_git::head_branch(&workdir) {
                    rows.push(SharedString::from(format!("Branch: {branch}")));
                }
                rows.push(SharedString::from(format!("Hook file: {hook}")));
                Some(rows)
            })
            .await;
        let Some(rows) = rows else { return };
        let _ = this.update(cx, |this, cx| {
            let Some(live) = this.live.get_mut(&key) else {
                return;
            };
            live.push_hook = Some((request, rows));
            let permission = live.permission();
            if let Some(open) = &mut this.open
                && open.running.as_ref() == Some(&key)
            {
                open.permission = permission;
                cx.notify();
            }
        });
    })
    .detach();
}
