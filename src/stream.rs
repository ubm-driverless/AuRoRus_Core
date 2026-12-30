//! A [`StreamTopic`] is a channel that hands every reader every value: one
//! authorized writer, any number of readers, each keeping its own place in a
//! bounded ring. A reader that falls a whole ring behind loses the oldest
//! values - and is told how many ([`StreamBatch::missed`]), rather than being
//! left to integrate across a gap it doesn't know of. The writer never waits
//! for a reader.

use crate::topic::{Access, Stamped, TopicError, WriteMeta};
use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard};

/// Hands every reader every value. It is read through a
/// [`crate::StreamSubscription`]. For anything large make `T` an
/// [`Arc`](std::sync::Arc), so readers share it instead of copying it.
///
/// ```
/// use aurorus::Captain;
///
/// let captain = Captain::new();
/// let ticks = captain.claim_stream::<u32>("ticks", 0, 2);
/// let mut reader = captain.subscribe_stream::<u32>("ticks", 1).unwrap();
/// for i in 0..3 {
///     ticks.write(0, i).unwrap();
/// }
/// let batch = reader.take();
/// assert_eq!(batch.values.len(), 2, "all it holds");
/// assert_eq!(batch.missed, 1);
/// ```
pub struct StreamTopic<T> {
    ring: Mutex<Ring<T>>,
    capacity: usize,
    access: Access,
}

struct Ring<T> {
    /// Oldest first; the last one's `write_count` is `count`.
    values: VecDeque<Stamped<T>>,
    /// How many were ever written.
    count: u64,
}

/// What a reader got in one go.
#[derive(Debug, Clone, PartialEq)]
pub struct StreamBatch<T> {
    /// Every value written since the last read, oldest first.
    pub values: Vec<Stamped<T>>,
    /// How many were written since the last read but are gone: the reader was
    /// too slow for the ring.
    pub missed: u64,
}

impl<T: Clone + Send + Sync + 'static> StreamTopic<T> {
    /// A stream with no writer yet, keeping the last `capacity` values (at
    /// least one).
    pub fn new(capacity: usize) -> Self {
        let capacity = capacity.max(1);
        Self {
            ring: Mutex::new(Ring {
                values: VecDeque::with_capacity(capacity),
                count: 0,
            }),
            capacity,
            access: Access::default(),
        }
    }

    pub(crate) fn access(&self) -> &Access {
        &self.access
    }

    /// Makes `executor_id` the stream's only writer - see
    /// [`crate::RwLockTopic::set_writer`].
    pub fn set_writer(&self, executor_id: u16) -> Result<(), TopicError> {
        self.access.claim(executor_id)
    }

    /// The stream's writer, if it has one.
    pub fn writer(&self) -> Option<u16> {
        self.access.writer()
    }

    fn ring(&self) -> MutexGuard<'_, Ring<T>> {
        self.ring.lock().expect("StreamTopic: lock poisoned")
    }

    /// Appends `value`, if `executor_id` is the stream's writer, and wakes
    /// whoever subscribed.
    pub fn write(&self, executor_id: u16, value: T) -> Result<(), TopicError> {
        self.access.check(executor_id)?;
        let mut ring = self.ring();
        ring.count += 1;
        let meta = WriteMeta::now(ring.count);
        let oldest = if ring.values.len() == self.capacity {
            ring.values.pop_front()
        } else {
            None
        };
        ring.values.push_back(Stamped { value, meta });
        drop(ring);
        // Only now: freeing something large takes a while.
        drop(oldest);
        self.access.listeners.ring();
        Ok(())
    }

    /// The latest value, or `None` before the first.
    pub fn latest(&self) -> Option<Stamped<T>> {
        self.ring().values.back().cloned()
    }

    /// The [`WriteMeta`] of the latest write.
    pub fn meta(&self) -> WriteMeta {
        self.ring()
            .values
            .back()
            .map(|last| last.meta)
            .unwrap_or_default()
    }

    /// Every value still held that was written after the `count`th.
    pub fn since(&self, count: u64) -> StreamBatch<T> {
        let ring = self.ring();
        let new = ring.count.saturating_sub(count);
        let held = ring.values.len() as u64;
        let take = new.min(held);
        StreamBatch {
            values: ring
                .values
                .range((held - take) as usize..)
                .cloned()
                .collect(),
            missed: new - take,
        }
    }

    /// The `count` of [`Self::since`] that gives every value still held, and
    /// misses none.
    pub(crate) fn before_the_oldest(&self) -> u64 {
        let ring = self.ring();
        ring.count - ring.values.len() as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream(capacity: usize) -> StreamTopic<u32> {
        let topic = StreamTopic::new(capacity);
        topic.set_writer(1).unwrap();
        topic
    }

    fn values(batch: &StreamBatch<u32>) -> Vec<u32> {
        batch.values.iter().map(|v| v.value).collect()
    }

    #[test]
    fn it_holds_the_last_ones_and_tells_how_many_are_gone() {
        let topic = stream(4);
        assert_eq!(topic.before_the_oldest(), 0);
        for i in 0..10 {
            topic.write(1, i).unwrap();
        }
        assert_eq!(topic.before_the_oldest(), 6);
        let batch = topic.since(0);
        assert_eq!((batch.missed, values(&batch)), (6, vec![6, 7, 8, 9]));
        let batch = topic.since(9);
        assert_eq!((batch.missed, values(&batch)), (0, vec![9]));
        assert!(topic.since(10).values.is_empty());
    }

    #[test]
    fn only_its_writer_writes() {
        let topic = stream(4);
        assert_eq!(topic.set_writer(2), Err(TopicError::WriterAlreadySet));
        assert_eq!(topic.write(2, 0), Err(TopicError::UnauthorizedWriter));
        assert_eq!(topic.latest(), None);
        assert_eq!(topic.meta(), WriteMeta::default());
    }
}
