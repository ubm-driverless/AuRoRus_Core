//! Who is there, and who asked for which topic: what a [`crate::Captain`] notes
//! by itself, for recordings to hold and for [`crate::Captain::links`].

use crate::clock;
use std::cell::Cell;
use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

/// What an executor has to do with a topic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Role {
    /// It claimed the topic, to write it.
    Writer,
    /// It asked for the topic, or subscribed to it. Whether it ever looks at a
    /// value isn't known.
    Reader,
}

/// That an executor has to do with a topic: see [`crate::Captain::links`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Link {
    /// The executor.
    pub executor_id: u16,
    /// The topic's name.
    pub topic: String,
    /// What the executor has to do with it.
    pub role: Role,
}

/// One executor's life, on [`crate::clock`].
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Life {
    pub(crate) name: String,
    pub(crate) started_us: u64,
    /// `None` while it runs.
    pub(crate) stopped_us: Option<u64>,
    /// Whether its topics are gone as well. Until then others may read them,
    /// though it stopped.
    pub(crate) is_forgotten: bool,
}

/// Everything noted so far. Nothing is ever taken out.
#[derive(Debug, Clone, Default)]
pub(crate) struct Notes {
    pub(crate) executors: BTreeMap<u16, Life>,
    /// Since when each executor has to do with each topic, on [`crate::clock`].
    pub(crate) links: BTreeMap<(u16, String, Role), u64>,
}

/// The [`Notes`], and how often they changed.
#[derive(Default)]
pub(crate) struct Graph {
    notes: Mutex<Notes>,
    version: AtomicU64,
}

impl Graph {
    /// Notes that the executor `id` is there, and called `name`.
    pub(crate) fn name(&self, id: u16, name: String) {
        let mut notes = self.notes.lock().unwrap();
        notes
            .executors
            .entry(id)
            .and_modify(|life| life.name.clone_from(&name))
            .or_insert_with(|| Life {
                name,
                started_us: clock::now_unix_us(),
                stopped_us: None,
                is_forgotten: false,
            });
        self.version.fetch_add(1, Ordering::Release);
    }

    pub(crate) fn name_of(&self, id: u16) -> Option<String> {
        let notes = self.notes.lock().unwrap();
        notes.executors.get(&id).map(|life| life.name.clone())
    }

    /// Notes that the executor `id` returned, or panicked.
    pub(crate) fn stopped(&self, id: u16) {
        // Also called while panicking, when a second panic would abort.
        if let Ok(mut notes) = self.notes.lock()
            && let Some(life) = notes.executors.get_mut(&id)
        {
            life.stopped_us = Some(clock::now_unix_us());
            self.version.fetch_add(1, Ordering::Release);
        }
    }

    /// Notes that the topics of the executors `ids` are gone.
    pub(crate) fn forgotten(&self, ids: &[u16]) {
        let mut notes = self.notes.lock().unwrap();
        for id in ids {
            if let Some(life) = notes.executors.get_mut(id) {
                life.is_forgotten = true;
            }
        }
        self.version.fetch_add(1, Ordering::Release);
    }

    /// Notes what the executor `id` has to do with `topic`.
    pub(crate) fn link(&self, id: u16, topic: &str, role: Role) {
        let mut notes = self.notes.lock().unwrap();
        notes
            .links
            .entry((id, topic.to_string(), role))
            .or_insert_with(|| {
                self.version.fetch_add(1, Ordering::Release);
                clock::now_unix_us()
            });
    }

    /// Every link, but for those of executors whose topics are gone.
    pub(crate) fn links(&self) -> Vec<Link> {
        let notes = self.notes.lock().unwrap();
        let is_there = |id| {
            !notes
                .executors
                .get(id)
                .is_some_and(|life| life.is_forgotten)
        };
        notes
            .links
            .keys()
            .filter(|(id, ..)| is_there(id))
            .map(|(id, topic, role)| Link {
                executor_id: *id,
                topic: topic.clone(),
                role: *role,
            })
            .collect()
    }

    /// Everything noted, if that is more than at `version`, which becomes the
    /// current one.
    pub(crate) fn news(&self, version: &mut u64) -> Option<Notes> {
        if self.version.load(Ordering::Acquire) == *version {
            return None;
        }
        let notes = self.notes.lock().unwrap();
        // It only changes under the lock.
        *version = self.version.load(Ordering::Acquire);
        Some(notes.clone())
    }
}

thread_local! {
    /// The captain (by its epoch) and the executor this thread works for.
    static ACTING: Cell<Option<(u64, u16)>> = const { Cell::new(None) };
}

/// While it exists, this thread works for one executor.
pub(crate) struct Acting {
    before: Option<(u64, u16)>,
}

impl Acting {
    pub(crate) fn new(epoch: u64, id: u16) -> Self {
        Self {
            before: ACTING.replace(Some((epoch, id))),
        }
    }

    /// The executor of the captain `epoch` this thread works for, if any.
    pub(crate) fn current(epoch: u64) -> Option<u16> {
        ACTING
            .get()
            .filter(|(captain, _)| *captain == epoch)
            .map(|(_, id)| id)
    }
}

impl Drop for Acting {
    fn drop(&mut self) {
        ACTING.set(self.before);
    }
}
