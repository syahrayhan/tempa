//! The pull requests and issues linked to a chat: by hand, by the branch's pull request, or
//! by the issue a chat started from. They are of the host the chat's `origin` is on, and may
//! be of other repositories there.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};

use perihelion_acp::McpServerSpec;
use perihelion_core::ThreadId;
use perihelion_git::{ItemRef, RepoId, origin_repo};
use serde::{Deserialize, Serialize};

use crate::engine::{Engine, is_git_repo};
use crate::error::{Error, Result};
use crate::linked_lines::PullSeen;

/// One pull request or issue linked to a chat.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkedItem {
    pub url: String,
    pub number: u64,
    pub issue: bool,
    /// As the host named it when it was linked; empty when not read.
    #[serde(default)]
    pub title: String,
}

#[derive(Default, Serialize, Deserialize)]
struct LinkRecord {
    #[serde(default)]
    items: Vec<LinkedItem>,
    /// Links the user removed, so the branch does not put them back.
    #[serde(default)]
    removed: Vec<String>,
    /// What settling needs to know of each linked pull request, by its address.
    #[serde(default)]
    pulls: BTreeMap<String, PullLink>,
    /// Pull requests linked since the chat's panel was last offered them.
    #[serde(default)]
    unoffered: Vec<String>,
}

/// One linked pull request, for settling.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct PullLink {
    pub linked_at: i64,
    /// Linked because the chat's branch has it, not opened or asked for here.
    pub from_branch: bool,
    /// "OPEN", "MERGED" or "CLOSED" as last read; empty before the first read.
    pub state: String,
    /// When it merged or closed; 0 when unknown.
    pub ended_at: i64,
    /// For the Linked items tab only; settling goes by the fields above.
    pub seen: PullSeen,
}

impl PullLink {
    /// Opened or asked for in the chat. A record from before this was kept
    /// cannot tell, so it does not count.
    pub fn opened_here(&self) -> bool {
        !self.from_branch && self.linked_at > 0
    }
}

/// Held over each read and write of a link record: links arrive from several threads.
fn links_lock() -> MutexGuard<'static, ()> {
    static LINKS: Mutex<()> = Mutex::new(());
    LINKS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// How many removed links are remembered per chat.
const REMOVED_MEMORY: usize = 100;

const LINK_PREFIX: &str = "linked:";

pub(crate) fn link_key(thread_id: &ThreadId) -> String {
    format!("{LINK_PREFIX}{thread_id}")
}

fn tool_repo_key(thread_id: &ThreadId) -> String {
    format!("tool_repo:{thread_id}")
}

/// Whether two specs start the same server; its environment also names the calling chat.
pub(crate) fn same_server(a: &McpServerSpec, b: &McpServerSpec) -> bool {
    // A gateway relay runs the same command for a server of the user's.
    let relay = |spec: &McpServerSpec| {
        let gateway = crate::mcp_gateway::GATEWAY_ENV;
        spec.env.iter().any(|(name, _)| name == gateway)
    };
    !relay(a)
        && !relay(b)
        && a.name == b.name
        && a.command == b.command
        && a.args == b.args
        && a.url == b.url
}

/// What `input` (a web address, or `12` / `#12`) names, on the host of `origin`.
fn resolve(origin: &RepoId, input: &str) -> Result<ItemRef> {
    let input = input.trim();
    let item = match input.trim_start_matches('#').parse::<u64>() {
        Ok(number) => ItemRef {
            repo: origin.clone(),
            number,
            issue: false,
        },
        Err(_) => ItemRef::parse(input).ok_or_else(|| {
            Error::Invalid("enter a pull request or issue number, or its web address".into())
        })?,
    };
    if !item.repo.domain.eq_ignore_ascii_case(&origin.domain) {
        return Err(Error::Invalid(format!(
            "this chat's repository is on {}; link pull requests and issues of that host",
            origin.domain
        )));
    }
    Ok(item)
}

impl Engine {
    /// Gives a chat on GitHub or GitLab, or whose project reads an issue tracker,
    /// Perihelion's own MCP server, for its pull request and issue tools, when chat
    /// sharing has not handed it out already. Runs `git`, so call it off the UI thread.
    pub fn offer_forge_tools(&self, servers: &mut Vec<McpServerSpec>, chat: &ThreadId) {
        if let Some(own) = self.builtin_mcp()
            && !servers.iter().any(|server| same_server(server, &own))
            && (self.origin_of(chat).is_ok() || self.reads_tracker(chat))
        {
            servers.push(own);
        }
    }

    fn reads_tracker(&self, chat: &ThreadId) -> bool {
        self.thread_of(chat)
            .and_then(|thread| self.approved_tracker(&thread.project_id))
            .is_ok_and(|tracker| tracker.is_some())
    }

    /// The repository `chat`'s forge tools act on, as "domain/owner/name"; `None` until
    /// they were handed to it, and empty when its folder had none then.
    pub(crate) fn tool_repo(&self, chat: &ThreadId) -> Result<Option<String>> {
        Ok(self.inner.store.get_setting(&tool_repo_key(chat))?)
    }

    /// Keeps `slug` as the repository of `chat`'s forge tools, unless one is kept already,
    /// and returns the kept one: a remote changed later redirects nothing.
    pub(crate) fn pin_tool_repo(&self, chat: &ThreadId, slug: &str) -> Result<String> {
        if let Some(kept) = self.tool_repo(chat)? {
            return Ok(kept);
        }
        self.inner.store.set_setting(&tool_repo_key(chat), slug)?;
        Ok(slug.to_owned())
    }

    pub(crate) fn forget_tool_repo(&self, chat: &ThreadId) -> Result<()> {
        self.inner.store.delete_setting(&tool_repo_key(chat))?;
        Ok(())
    }

    fn link_record(&self, thread_id: &ThreadId) -> Result<LinkRecord> {
        Ok(self
            .inner
            .store
            .get_setting(&link_key(thread_id))?
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default())
    }

    fn save_link_record(&self, thread_id: &ThreadId, record: &LinkRecord) -> Result<()> {
        let json = serde_json::to_string(record)
            .map_err(|e| Error::Invalid(format!("couldn't save the link: {e}")))?;
        self.inner.store.set_setting(&link_key(thread_id), &json)?;
        *self.pull_chats() = None;
        Ok(())
    }

    fn pull_chats(&self) -> MutexGuard<'_, Option<(i64, HashSet<String>)>> {
        self.inner
            .pull_chats
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether a pull request is linked to `thread_id`. The sidebar asks for
    /// every chat on each draw, so all are read at once and kept until this process
    /// saves a link or another one, such as an agent's tools, writes anything.
    pub fn has_pull_request(&self, thread_id: &ThreadId) -> bool {
        let version = self.inner.store.changes_elsewhere().unwrap_or_default();
        let mut chats = self.pull_chats();
        if chats
            .as_ref()
            .is_none_or(|(read_at, _)| *read_at != version)
        {
            let rows = match self.inner.store.settings_with_prefix(LINK_PREFIX) {
                Ok(rows) => rows,
                Err(error) => {
                    log::warn!("couldn't read the linked pull requests: {error}");
                    return false;
                }
            };
            let with_pull = rows.into_iter().filter_map(|(key, json)| {
                let record: LinkRecord = serde_json::from_str(&json).ok()?;
                let pull = record.items.iter().any(|item| !item.issue);
                pull.then(|| key[LINK_PREFIX.len()..].to_owned())
            });
            *chats = Some((version, with_pull.collect()));
        }
        chats
            .as_ref()
            .is_some_and(|(_, chats)| chats.contains(thread_id.as_str()))
    }

    /// The pull requests and issues linked to `thread_id`, oldest link first.
    pub fn linked_items(&self, thread_id: &ThreadId) -> Result<Vec<LinkedItem>> {
        Ok(self.link_record(thread_id)?.items)
    }

    /// The repository `thread_id`'s `origin` names.
    pub(crate) fn origin_of(&self, thread_id: &ThreadId) -> Result<RepoId> {
        let dir = self.workdir(&self.thread_of(thread_id)?)?;
        is_git_repo(&dir)
            .then(|| origin_repo(Path::new(&dir)))
            .flatten()
            .ok_or_else(|| {
                let why = perihelion_git::origin_alias_refusal(Path::new(&dir));
                Error::Invalid(
                    why.unwrap_or_else(|| {
                        "this chat has no remote on a host Perihelion reads".into()
                    }),
                )
            })
    }

    /// Links what `input` names to `thread_id`, because someone asked. Blocking (runs `git`).
    pub fn link_item(&self, thread_id: &ThreadId, input: &str, title: &str) -> Result<LinkedItem> {
        // A Linear or Jira address needs no repository.
        if let Some(linked) = self.link_tracker_issue(thread_id, input, title) {
            return linked;
        }
        let item = resolve(&self.origin_of(thread_id)?, input)?;
        self.add_link(thread_id, &item, title, true)
    }

    /// Records the link. Without `asked`, a link the user removed stays removed.
    pub(crate) fn add_link(
        &self,
        thread_id: &ThreadId,
        item: &ItemRef,
        title: &str,
        asked: bool,
    ) -> Result<LinkedItem> {
        let linked = LinkedItem {
            url: ItemRef::url(&item.repo, item.number, item.issue),
            number: item.number,
            issue: item.issue,
            title: title.trim().to_owned(),
        };
        self.add_item(thread_id, linked, asked)
    }

    pub(crate) fn add_item(
        &self,
        thread_id: &ThreadId,
        linked: LinkedItem,
        asked: bool,
    ) -> Result<LinkedItem> {
        self.refuse_subagent(thread_id)?;
        let url = linked.url.clone();
        let _links = links_lock();
        let mut record = self.link_record(thread_id)?;
        if let Some(known) = record.items.iter_mut().find(|known| known.url == url) {
            if !linked.title.is_empty() && known.title != linked.title {
                known.title = linked.title;
                let known = known.clone();
                self.save_link_record(thread_id, &record)?;
                return Ok(known);
            }
            return Ok(known.clone());
        }
        if !asked && record.removed.contains(&url) {
            return Ok(linked);
        }
        record.removed.retain(|removed| *removed != url);
        record.items.push(linked.clone());
        if !linked.issue {
            let link = record.pulls.entry(url.clone()).or_default();
            link.linked_at = perihelion_core::now_ms();
            record.unoffered.push(url);
        }
        self.save_link_record(thread_id, &record)?;
        Ok(linked)
    }

    /// Links the pull request at `url`, found on the chat's branch or opened by
    /// it, to the chat whose folder that is.
    pub(crate) fn auto_link(&self, thread_id: &ThreadId, url: &str, title: &str) {
        let Some(item) = ItemRef::parse(url) else {
            return;
        };
        let chat = self.linking_chat(thread_id);
        if let Err(error) = self.add_link(&chat, &item, title, false) {
            log::warn!("couldn't link {url} to {thread_id}: {error}");
        }
    }

    /// The chat that keeps the links made from `thread_id`: a subagent's go to
    /// the chat it works for.
    fn linking_chat(&self, thread_id: &ThreadId) -> ThreadId {
        let owner = |thread| Ok(self.folder_owner(&thread)?.id.clone());
        let owner: Result<_> = self.thread_of(thread_id).and_then(owner);
        owner.unwrap_or_else(|_| thread_id.clone())
    }

    /// [`Engine::auto_link`] for the pull request of the chat's branch.
    pub(crate) fn auto_link_branch(&self, thread_id: &ThreadId, url: &str, title: &str) {
        let thread_id = &self.linking_chat(thread_id);
        let known = |engine: &Self| engine.pull_links(thread_id).unwrap_or_default().len();
        let before = known(self);
        self.auto_link(thread_id, url, title);
        if known(self) > before {
            self.change_pull_link(thread_id, url, |link| link.from_branch = true);
        }
    }

    /// The pull requests linked to `thread_id`, with what was last read of each.
    pub(crate) fn pull_links(&self, thread_id: &ThreadId) -> Result<Vec<(LinkedItem, PullLink)>> {
        let mut links = self.linked_with_links(thread_id)?;
        links.retain(|(item, _)| !item.issue);
        Ok(links)
    }

    /// Every linked item, an issue with an empty record.
    pub(crate) fn linked_with_links(
        &self,
        thread_id: &ThreadId,
    ) -> Result<Vec<(LinkedItem, PullLink)>> {
        let mut record = self.link_record(thread_id)?;
        Ok(record
            .items
            .into_iter()
            .map(|item| {
                let link = record.pulls.remove(&item.url).unwrap_or_default();
                (item, link)
            })
            .collect())
    }

    pub(crate) fn change_pull_link(
        &self,
        thread_id: &ThreadId,
        url: &str,
        change: impl FnOnce(&mut PullLink),
    ) {
        let _links = links_lock();
        let saved = self.link_record(thread_id).and_then(|mut record| {
            // Unlinked meanwhile: nothing to keep.
            if !record.items.iter().any(|item| item.url == url) {
                return Ok(());
            }
            change(record.pulls.entry(url.to_owned()).or_default());
            self.save_link_record(thread_id, &record)
        });
        if let Err(error) = saved {
            log::warn!("couldn't note {url} of {thread_id}: {error}");
        }
    }

    /// Keeps what a read of the pull request at `url` said, if it is linked. Saves
    /// only a change, as reads come every few minutes.
    pub(crate) fn note_pull(
        &self,
        thread_id: &ThreadId,
        url: &str,
        read: impl FnOnce(&mut PullSeen),
    ) {
        let thread_id = &self.linking_chat(thread_id);
        let _links = links_lock();
        let saved = self.link_record(thread_id).and_then(|mut record| {
            if !record.items.iter().any(|item| item.url == url) {
                return Ok(());
            }
            let link = record.pulls.entry(url.to_owned()).or_default();
            let before = link.seen.clone();
            read(&mut link.seen);
            if link.seen == before {
                return Ok(());
            }
            self.save_link_record(thread_id, &record)
        });
        if let Err(error) = saved {
            log::warn!("couldn't note {url} of {thread_id}: {error}");
        }
    }

    /// The chat's pull requests, when one was linked since this was last asked, else none.
    /// So each link is told once, also across restarts.
    pub fn take_new_pulls(&self, thread_id: &ThreadId) -> Result<Vec<LinkedItem>> {
        let _links = links_lock();
        let mut record = self.link_record(thread_id)?;
        if record.unoffered.is_empty() {
            return Ok(Vec::new());
        }
        record.unoffered.clear();
        self.save_link_record(thread_id, &record)?;
        record.items.retain(|item| !item.issue);
        Ok(record.items)
    }

    /// Removes a link and any watch on it.
    pub fn unlink_item(&self, thread_id: &ThreadId, url: &str) -> Result<()> {
        let _links = links_lock();
        let mut record = self.link_record(thread_id)?;
        record.items.retain(|item| item.url != url);
        record.pulls.remove(url);
        record.unoffered.retain(|new| new != url);
        if !record.removed.iter().any(|removed| removed == url) {
            record.removed.push(url.to_owned());
        }
        let extra = record.removed.len().saturating_sub(REMOVED_MEMORY);
        record.removed.drain(..extra);
        self.unwatch(thread_id, url);
        self.save_link_record(thread_id, &record)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use perihelion_git::repo_of_remote;

    #[test]
    fn links_stay_on_the_chats_host() {
        let origin = repo_of_remote("git@github.com:o/r.git").unwrap();
        assert_eq!(resolve(&origin, "#4").unwrap().repo.path, "o/r");
        let other = resolve(&origin, "https://github.com/a/b/issues/9").unwrap();
        assert!(other.issue && other.repo.path == "a/b");
        assert!(resolve(&origin, "https://gitlab.com/a/b/-/issues/9").is_err());
        assert!(resolve(&origin, "--repo").is_err());
    }

    #[test]
    fn a_chat_on_a_forge_gets_perihelions_server_for_its_tools() {
        let dir = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let engine = Engine::open(dir.path()).unwrap();
        let project = engine.add_project(folder.path()).unwrap();
        let chat = engine
            .create_thread(&project.id, "t", crate::Isolation::ProjectRoot)
            .unwrap();
        let own = perihelion_acp::McpServerSpec {
            name: "perihelion".into(),
            command: "perihelion".into(),
            ..Default::default()
        };
        engine.set_builtin_mcp(Some(own));
        let mut servers = Vec::new();
        engine.offer_forge_tools(&mut servers, &chat.id);
        assert!(servers.is_empty());
        // A turn without them settles nothing: a remote added later is served.
        engine.name_caller_chat(&mut servers, &chat.id);
        assert_eq!(engine.tool_repo(&chat.id).unwrap(), None);
        for args in [
            vec!["init", "-q"],
            vec!["remote", "add", "origin", "git@github.com:o/r.git"],
        ] {
            let done = std::process::Command::new("git")
                .args(args)
                .current_dir(folder.path())
                .status()
                .unwrap();
            assert!(done.success());
        }
        engine.offer_forge_tools(&mut servers, &chat.id);
        engine.offer_forge_tools(&mut servers, &chat.id);
        engine.name_caller_chat(&mut servers, &chat.id);
        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0].env.len(), 1);
        // A restore offered and named them already; the turn does both again.
        engine.offer_forge_tools(&mut servers, &chat.id);
        engine.name_caller_chat(&mut servers, &chat.id);
        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0].env.len(), 1);
        let claude = engine
            .agents()
            .into_iter()
            .find(|choice| choice.provider == "claude-code")
            .unwrap();
        assert!(engine.hands_own_server(&claude, folder.path(), &servers));
        assert!(engine.tool_repo(&chat.id).unwrap().is_some());
        // A chat that is moved gets its tools anew, for the folder it is in then.
        engine.move_thread(&chat.id, None).unwrap();
        assert_eq!(engine.tool_repo(&chat.id).unwrap(), None);
    }

    #[test]
    fn a_removed_link_stays_removed_until_asked_for() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        let id = ThreadId::from("t".to_owned());
        let url = "https://github.com/o/r/pull/1";
        engine.auto_link(&id, url, "One");
        engine.auto_link(&id, url, "One");
        assert_eq!(engine.linked_items(&id).unwrap().len(), 1);
        engine.unlink_item(&id, url).unwrap();
        engine.auto_link(&id, url, "One");
        assert!(engine.linked_items(&id).unwrap().is_empty());
        let item = ItemRef::parse(url).unwrap();
        engine.add_link(&id, &item, "One", true).unwrap();
        assert_eq!(engine.linked_items(&id).unwrap().len(), 1);
    }

    #[test]
    fn what_is_opened_from_a_subagents_chat_is_linked_to_its_parent() {
        let dir = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        let project = engine.add_project(folder.path()).unwrap();
        let chat = engine
            .create_thread(&project.id, "Chat", crate::Isolation::ProjectRoot)
            .unwrap();
        let mut child = chat.clone();
        child.id = ThreadId::from("child".to_owned());
        child.parent_thread_id = Some(chat.id.clone());
        let store = &engine.inner.store;
        store.insert_thread(&child).unwrap();
        store
            .save_subagent(&perihelion_store::Subagent {
                thread_id: child.id.clone(),
                agent_session: "a".into(),
                description: None,
                model: None,
                status: perihelion_store::SubagentStatus::Ended,
                started_at: 0,
                ended_at: None,
            })
            .unwrap();
        engine.auto_link(&child.id, "https://github.com/o/r/pull/1", "One");
        engine.auto_link_branch(&child.id, "https://github.com/o/r/pull/2", "Two");
        assert!(engine.linked_items(&child.id).unwrap().is_empty());
        let links = engine.pull_links(&chat.id).unwrap();
        let of_branch: Vec<_> = links.iter().map(|(_, link)| link.from_branch).collect();
        assert_eq!(of_branch, [false, true]);
    }

    #[test]
    fn each_linked_pull_request_is_new_once() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(dir.path()).unwrap();
        let id = ThreadId::from("t".to_owned());
        let url = |n: u32| format!("https://github.com/o/r/pull/{n}");
        // A record written before the update: what it holds was offered already.
        let old = format!(
            r#"{{"items":[{{"url":"{}","number":7,"issue":false}}]}}"#,
            url(7)
        );
        engine
            .inner
            .store
            .set_setting(&link_key(&id), &old)
            .unwrap();
        assert!(engine.take_new_pulls(&id).unwrap().is_empty());
        engine.auto_link(&id, "https://github.com/o/r/issues/1", "Why");
        assert!(engine.take_new_pulls(&id).unwrap().is_empty());
        engine.auto_link(&id, &url(8), "Two");
        assert_eq!(engine.take_new_pulls(&id).unwrap().len(), 2);
        assert!(engine.take_new_pulls(&id).unwrap().is_empty());
        engine.unlink_item(&id, &url(8)).unwrap();
        assert!(engine.take_new_pulls(&id).unwrap().is_empty());
    }
}
