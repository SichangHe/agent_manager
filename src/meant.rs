//! Which agent an action means, so that it never hits the one that has just replaced it.
//!
//! A decision to close, replace or move an agent takes time: looks at sessions, network calls, a queue. Meanwhile the task can get another
//! agent, and an action that goes by the task's name then hits that one. So the decision keeps a `Meant`, made from the task it looked at,
//! and changing the task takes a `Confirmed`, which only `Meant::confirm` makes: under the lock, from the task as it is now.
//! What the types cannot see: a `Meant` made from a task that was loaded again after the decision. Make it from the task you judged.

use crate::store::{Held, Store};
use crate::tasks::Task;

/// In every refusal because the task has another agent now: whoever judged may look again.
pub const CHANGED: &str = "changed agents meanwhile";

/// The agent that a task had when somebody looked at it.
#[derive(Clone)]
pub struct Meant {
    task: String,
    address: String,
}

impl Meant {
    pub fn of(seen: &Task) -> Self {
        Self { task: seen.name.clone(), address: seen.address().to_owned() }
    }

    pub fn task(&self) -> &str {
        &self.task
    }

    pub fn address(&self) -> &str {
        &self.address
    }

    /// The task as it is now, if it still has this agent.
    pub fn load(&self, store: &Store) -> Result<Task, String> {
        let task = store.load(&self.task)?;
        match task.address() == self.address {
            true => Ok(task),
            false => Err(format!("amh: {} {CHANGED}, from {} to {}; nothing was done to the new one; check again", self.task, self.address, task.address())),
        }
    }

    /// As `load`, and it stays so for as long as the lock is held.
    pub fn confirm<'lock>(&self, store: &Store, _lock: &'lock Held) -> Result<Confirmed<'lock>, String> {
        Ok(Confirmed { task: self.load(store)?, _lock: std::marker::PhantomData })
    }
}

/// A task that has the meant agent, for as long as the store lock is held.
pub struct Confirmed<'lock> {
    task: Task,
    _lock: std::marker::PhantomData<&'lock Held>,
}

impl Confirmed<'_> {
    /// To change and save it, under the same lock.
    pub fn into_task(self) -> Task {
        self.task
    }
}

impl std::ops::Deref for Confirmed<'_> {
    type Target = Task;
    fn deref(&self) -> &Task {
        &self.task
    }
}

#[cfg(test)]
mod tests {
    use super::Meant;
    use crate::{agents, store::Store, tasks::Task};

    /// The recurring fault: somebody decides about an agent, the task gets another one, and the action hits that.
    #[test]
    fn nothing_hits_the_agent_that_replaced_the_meant_one() -> Result<(), String> {
        let root = std::env::temp_dir().join(format!("amh-meant-{}", std::process::id()));
        let store = Store { root: root.clone(), state_dir: root.join("state") };
        // Nothing answers here, so an action that got past the check would fail with another error.
        let settings = std::collections::BTreeMap::from([("omnigent.url".to_owned(), "http://127.0.0.1:1".to_owned())]);
        let task = |at: &str| Task::parse("t.md", &format!("---\nstatus: running\nrunat: omnigent://{at}\npending_task_items:\n  - work left\n---\n"));
        drop(store.lock()?);
        store.save(&task("old")?)?;
        let judged = Meant::of(&store.load("t.md")?);
        store.save(&task("new")?)?;
        let before = store.load("t.md")?.items;
        for refused in [
            agents::close_task(&settings, &store, &judged, true, false, false),
            agents::replace(&settings, &store, &judged, "", None, "in a test"),
            agents::rotate(&settings, &store, &judged, None, None, None),
            agents::move_to_meta_harness(&settings, &store, &judged),
            crate::actions::drop_open_work(&store, &judged, "in a test").map(|()| String::new()),
        ] {
            assert!(refused.as_ref().is_err_and(|why| why.contains(super::CHANGED)), "{refused:?}");
        }
        let now = store.load("t.md")?;
        assert_eq!((now.address(), now.status(), &now.items), ("omnigent://new", "running", &before));
        assert!(Meant::of(&now).confirm(&store, &store.lock()?).is_ok());
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }
}
