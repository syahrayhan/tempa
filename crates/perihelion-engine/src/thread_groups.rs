//! Thread groups (beta), as in T3 Code: named sets of chats the sidebar lists
//! together. A group never changes a chat's project or folder.

use perihelion_core::{ThreadId, now_ms};

use crate::{Engine, Error, Result};

pub use perihelion_store::ThreadGroup;

const NAME_MAX: usize = 80;

/// `text` as a group's name: one line within the length limit. Empty when
/// nothing is left of it.
pub fn thread_group_name(text: &str) -> String {
    let words: Vec<&str> = text
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|word| !word.is_empty())
        .collect();
    let name: String = words.join(" ").chars().take(NAME_MAX).collect();
    name.trim_end().to_owned()
}

fn named(text: &str) -> Result<String> {
    let name = thread_group_name(text);
    if name.is_empty() {
        return Err(Error::Invalid("a thread group needs a name".into()));
    }
    Ok(name)
}

impl Engine {
    /// Every group with someone in it, the newest first. Read whether or not
    /// Thread groups is on; the caller asks that.
    pub fn thread_groups(&self) -> Result<Vec<ThreadGroup>> {
        Ok(self.inner.store.list_thread_groups()?)
    }

    /// A new group of `members`, taking them out of the one they were in.
    pub fn create_thread_group(&self, name: &str, members: &[ThreadId]) -> Result<()> {
        let name = named(name)?;
        let id = ThreadId::generate().to_string();
        self.inner
            .store
            .create_thread_group(&id, &name, &self.can_group(members)?, now_ms())?;
        Ok(())
    }

    pub fn join_thread_group(&self, id: &str, members: &[ThreadId]) -> Result<()> {
        let members = self.can_group(members)?;
        self.inner.store.join_thread_group(id, &members, now_ms())?;
        Ok(())
    }

    pub fn leave_thread_group(&self, members: &[ThreadId]) -> Result<()> {
        Ok(self.inner.store.leave_thread_group(members)?)
    }

    pub fn rename_thread_group(&self, id: &str, name: &str) -> Result<()> {
        let name = named(name)?;
        Ok(self.inner.store.rename_thread_group(id, &name)?)
    }

    pub fn dissolve_thread_group(&self, id: &str) -> Result<()> {
        Ok(self.inner.store.dissolve_thread_group(id)?)
    }

    /// `members` without the agents' own subagents, which stay under their
    /// parent.
    fn can_group(&self, members: &[ThreadId]) -> Result<Vec<ThreadId>> {
        let mut grouped = Vec::new();
        for id in members {
            if self.subagent(id)?.is_none() {
                grouped.push(id.clone());
            }
        }
        Ok(grouped)
    }

    /// A fork of `source`, or a chat its agent started, joins its group; with
    /// none, the two join a new one named after `source`. Only while Thread
    /// groups is on. The new chat is fine without, so a failure is only logged.
    pub fn group_started_thread(&self, source: &ThreadId, started: &ThreadId) {
        if let Err(error) = self.try_group_started(source, started) {
            log::warn!("couldn't group {started} with {source}: {error}");
        }
    }

    fn try_group_started(&self, source: &ThreadId, started: &ThreadId) -> Result<()> {
        if !self.settings()?.thread_groups_enabled || self.subagent(source)?.is_some() {
            return Ok(());
        }
        let groups = self.thread_groups()?;
        match groups.iter().find(|group| group.members.contains(source)) {
            Some(group) => self.join_thread_group(&group.id, std::slice::from_ref(started)),
            None => {
                let title = self.thread_of(source)?.title;
                let title = match thread_group_name(&title) {
                    name if name.is_empty() => "Thread group".to_owned(),
                    name => name,
                };
                self.create_thread_group(&title, &[source.clone(), started.clone()])
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use perihelion_core::{Project, Thread};

    use super::*;
    use crate::Isolation;

    fn chats(names: &[&str]) -> (tempfile::TempDir, Engine, Project, Vec<Thread>) {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::in_memory(&dir.path().join("data")).unwrap();
        let folder = dir.path().join("project");
        std::fs::create_dir(&folder).unwrap();
        let project = engine.add_project(&folder).unwrap();
        let chats = names
            .iter()
            .map(|name| {
                engine
                    .create_thread(&project.id, name, Isolation::ProjectRoot)
                    .unwrap()
            })
            .collect();
        (dir, engine, project, chats)
    }

    fn listed(engine: &Engine) -> Vec<(String, Vec<ThreadId>)> {
        engine
            .thread_groups()
            .unwrap()
            .into_iter()
            .map(|group| (group.name, group.members))
            .collect()
    }

    #[test]
    fn a_chat_is_in_one_group_and_an_empty_group_is_gone() {
        let (_dir, engine, _, chats) = chats(&["a", "b", "c"]);
        let [a, b, c] = [0, 1, 2].map(|at| chats[at].id.clone());
        engine
            .create_thread_group("  Ship\n it\u{7} ", &[a.clone(), b.clone()])
            .unwrap();
        assert_eq!(
            listed(&engine),
            [("Ship it".into(), vec![a.clone(), b.clone()])]
        );
        let first = engine.thread_groups().unwrap()[0].id.clone();
        engine
            .create_thread_group("Later", std::slice::from_ref(&a))
            .unwrap();
        engine
            .join_thread_group(&first, &[c.clone(), b.clone()])
            .unwrap();
        // The newest group first, and members in the order they joined.
        assert_eq!(
            listed(&engine),
            [
                ("Later".into(), vec![a.clone()]),
                ("Ship it".into(), vec![b.clone(), c.clone()]),
            ]
        );
        engine
            .join_thread_group(&first, std::slice::from_ref(&a))
            .unwrap();
        assert_eq!(listed(&engine).len(), 1);
        engine.rename_thread_group(&first, "Shipped").unwrap();
        assert!(engine.rename_thread_group(&first, " \t ").is_err());
        engine.delete_thread(&b, false).unwrap();
        engine.leave_thread_group(std::slice::from_ref(&c)).unwrap();
        assert_eq!(listed(&engine), [("Shipped".into(), vec![a.clone()])]);
        engine.dissolve_thread_group(&first).unwrap();
        assert!(listed(&engine).is_empty());
        assert_eq!(engine.threads(&chats[0].project_id).unwrap().len(), 2);
        assert!(engine.create_thread_group("", &[a]).is_err());
    }

    #[test]
    fn a_fork_or_a_started_chat_joins_only_while_groups_are_on() {
        let (_dir, engine, project, chats) = chats(&["Fix login", "other"]);
        let source = chats[0].id.clone();
        engine.group_started_thread(&source, &chats[1].id);
        assert!(listed(&engine).is_empty());
        engine
            .update_settings(|s| s.thread_groups_enabled = true)
            .unwrap();
        let fork = engine.fork_thread(&source, None, "fork").unwrap().id;
        engine.group_started_thread(&source, &fork);
        let started = engine
            .create_thread_from(&project.id, "started", Isolation::ProjectRoot, Some(&fork))
            .unwrap()
            .id;
        assert_eq!(
            listed(&engine),
            [(
                "Fix login".into(),
                vec![source.clone(), fork.clone(), started]
            )]
        );
        // Taken out, it stays out; the next it starts gets a group with it.
        engine
            .leave_thread_group(std::slice::from_ref(&source))
            .unwrap();
        engine.group_started_thread(&source, &chats[1].id);
        assert_eq!(listed(&engine)[0].1, [source, chats[1].id.clone()]);
        assert_eq!(listed(&engine).len(), 2);
    }
}
