//! A [`RwLockTopic`] is a single, typed slot of shared state with exactly one
//! authorized writer and any number of readers. Every write is stamped by the
//! topic itself (see [`WriteMeta`]), so readers always know how old - and how
//! often rewritten - the value they got is.

use crate::attention::Listeners;
use crate::clock;
use std::ops::Deref;
use std::sync::{OnceLock, RwLock};
use std::time::{Duration, Instant};

/// Why a topic can't be claimed or written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TopicError {
    /// Another executor is its writer already.
    WriterAlreadySet,
    /// Whoever tried to write isn't its writer.
    UnauthorizedWriter,
}

/// Who may write a topic, and whom every write wakes: the same for both kinds.
#[derive(Default)]
pub(crate) struct Access {
    writer: OnceLock<u16>,
    pub(crate) listeners: Listeners,
}

impl Access {
    /// Makes `executor_id` the writer, for good. Again and again, if it likes.
    pub(crate) fn claim(&self, executor_id: u16) -> Result<(), TopicError> {
        if *self.writer.get_or_init(|| executor_id) == executor_id {
            Ok(())
        } else {
            Err(TopicError::WriterAlreadySet)
        }
    }

    pub(crate) fn writer(&self) -> Option<u16> {
        self.writer.get().copied()
    }

    pub(crate) fn check(&self, executor_id: u16) -> Result<(), TopicError> {
        if self.writer() == Some(executor_id) {
            Ok(())
        } else {
            Err(TopicError::UnauthorizedWriter)
        }
    }
}

/// What a topic notes about every write - by itself, so that no writer can
/// forget or fake it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WriteMeta {
    /// How many times the topic has been written since it was registered. `0`
    /// means nobody has yet. A [`crate::Captain::request_restart`] starts it over.
    pub write_count: u64,
    /// When the latest write happened, on the monotonic clock. `None` while
    /// `write_count` is `0`.
    pub written_at: Option<Instant>,
    /// The same as `written_at`, in microseconds since the Unix epoch on
    /// [`crate::clock`] - for whatever leaves the process, where an [`Instant`]
    /// means nothing. `0` while `write_count` is `0`.
    pub written_at_unix_us: u64,
}

impl WriteMeta {
    /// The meta of a write happening now, as the `write_count`th. To be made
    /// under the topic's lock, so that times run in the order of the writes.
    pub(crate) fn now(write_count: u64) -> Self {
        let written_at = Instant::now();
        Self {
            write_count,
            written_at: Some(written_at),
            written_at_unix_us: clock::unix_us(written_at),
        }
    }
}

/// A topic's value together with the [`WriteMeta`] of the write that published
/// it. Derefs to `T`; [`into_value`](Self::into_value) gives an owned one.
#[derive(Debug, Clone, PartialEq)]
pub struct Stamped<T> {
    /// The value itself.
    pub value: T,
    /// When it was written, and how many writes there had been.
    pub meta: WriteMeta,
}

impl<T> Stamped<T> {
    /// How long ago this value was written, or `None` for the
    /// [seed](Self::is_seed).
    pub fn age(&self) -> Option<Duration> {
        self.meta.written_at.map(|written_at| written_at.elapsed())
    }

    /// Whether this is still the initial value the topic was registered with.
    pub fn is_seed(&self) -> bool {
        self.meta.write_count == 0
    }

    /// Just the value.
    pub fn into_value(self) -> T {
        self.value
    }
}

impl<T> Deref for Stamped<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.value
    }
}

/// A channel that holds the latest value: one authorized writer, any number of
/// readers.
///
/// A reader polling faster than the writer publishes gets the same value again,
/// and can tell by its `write_count`. To be woken by the next write instead, see
/// [`crate::Captain::subscribe`].
///
/// Reading clones the value, so the lock is only ever held for a copy and never
/// for as long as a reader's code runs. Make `T` an [`Arc`](std::sync::Arc) of
/// anything large.
///
/// ```
/// use aurorus::Captain;
///
/// let captain = Captain::new();
/// let speed = captain.claim_writer("speed", 0, || 0.0);
/// speed.write(0, 3.5).unwrap();
/// assert_eq!(speed.read().value, 3.5);
/// assert_eq!(speed.read().meta.write_count, 1);
/// assert!(speed.write(1, 9.9).is_err(), "1 isn't its writer");
/// ```
pub struct RwLockTopic<T> {
    data: RwLock<Stamped<T>>,
    access: Access,
}

impl<T: Clone + Send + Sync + 'static> RwLockTopic<T> {
    /// A topic with no writer yet, seeded with `initial`.
    pub fn new(initial: T) -> Self {
        Self {
            data: RwLock::new(Stamped {
                value: initial,
                meta: WriteMeta::default(),
            }),
            access: Access::default(),
        }
    }

    pub(crate) fn access(&self) -> &Access {
        &self.access
    }

    /// Makes `executor_id` the topic's only writer. Claiming it again is fine;
    /// it fails if somebody else has.
    pub fn set_writer(&self, executor_id: u16) -> Result<(), TopicError> {
        self.access.claim(executor_id)
    }

    /// The topic's writer, if it has one.
    pub fn writer(&self) -> Option<u16> {
        self.access.writer()
    }

    /// The [`WriteMeta`] of the latest write, without cloning the value.
    pub fn meta(&self) -> WriteMeta {
        self.data.read().expect("RwLockTopic: lock poisoned").meta
    }

    /// Replaces the value, if `executor_id` is the topic's writer, and wakes
    /// whoever subscribed. No reader ever sees a value with another one's meta.
    pub fn write(&self, executor_id: u16, value: T) -> Result<(), TopicError> {
        self.access.check(executor_id)?;
        let mut data = self.data.write().expect("RwLockTopic: lock poisoned");
        let meta = WriteMeta::now(data.meta.write_count + 1);
        let old = std::mem::replace(&mut *data, Stamped { value, meta });
        drop(data);
        // Only now: freeing something large takes a while.
        drop(old);
        self.access.listeners.ring();
        Ok(())
    }

    /// The latest value.
    pub fn read(&self) -> Stamped<T> {
        self.data
            .read()
            .expect("RwLockTopic: lock poisoned")
            .clone()
    }

    /// The latest value, if it was written after the `count`th write.
    pub(crate) fn read_newer(&self, count: u64) -> Option<Stamped<T>> {
        let data = self.data.read().expect("RwLockTopic: lock poisoned");
        (data.meta.write_count > count).then(|| data.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_writer_by_a_different_id_fails() {
        let topic = RwLockTopic::new(0u32);
        assert_eq!(topic.set_writer(1), Ok(()));
        assert_eq!(topic.set_writer(2), Err(TopicError::WriterAlreadySet));
    }

    #[test]
    fn set_writer_reclaiming_the_same_id_is_idempotent() {
        let topic = RwLockTopic::new(0u32);
        assert_eq!(topic.set_writer(1), Ok(()));
        assert_eq!(topic.set_writer(1), Ok(()));
        assert_eq!(topic.writer(), Some(1));
    }

    #[test]
    fn writer_reports_the_registered_id_once_set() {
        let topic = RwLockTopic::new(0u32);
        assert_eq!(topic.writer(), None);
        topic.set_writer(7).unwrap();
        assert_eq!(topic.writer(), Some(7));
    }

    #[test]
    fn write_from_non_writer_is_rejected() {
        let topic = RwLockTopic::new(0u32);
        assert_eq!(topic.write(1, 42), Err(TopicError::UnauthorizedWriter));

        topic.set_writer(1).unwrap();
        assert_eq!(topic.write(2, 42), Err(TopicError::UnauthorizedWriter));
        assert_eq!(topic.write(1, 42), Ok(()));
        assert_eq!(*topic.read(), 42);
    }

    #[test]
    fn seed_value_has_no_write_meta() {
        let topic = RwLockTopic::new(5u32);
        let read = topic.read();
        assert_eq!(*read, 5);
        assert!(read.is_seed());
        assert_eq!(read.age(), None);
        assert_eq!(read.meta, WriteMeta::default());
    }

    #[test]
    fn each_write_bumps_the_count_and_advances_the_stamp() {
        let topic = RwLockTopic::new(0u32);
        topic.set_writer(1).unwrap();

        topic.write(1, 10).unwrap();
        let first = topic.read();
        assert_eq!(first.meta.write_count, 1);
        assert!(first.meta.written_at.is_some());
        assert!(first.meta.written_at_unix_us > 0);

        topic.write(1, 10).unwrap();
        let second = topic.read();
        assert_eq!(second.meta.write_count, 2);
        assert!(second.meta.written_at >= first.meta.written_at);
        assert_eq!(topic.meta(), second.meta);
    }

    #[test]
    fn rejected_write_leaves_the_meta_untouched() {
        let topic = RwLockTopic::new(0u32);
        topic.set_writer(1).unwrap();
        topic.write(1, 1).unwrap();
        let before = topic.meta();

        assert_eq!(topic.write(2, 99), Err(TopicError::UnauthorizedWriter));
        assert_eq!(topic.meta(), before);
        assert_eq!(*topic.read(), 1);
    }
}
