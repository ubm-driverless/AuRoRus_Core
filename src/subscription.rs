//! Waiting for topics instead of polling them: a [`Subscription`] for a
//! [`RwLockTopic`], a [`StreamSubscription`] for a [`StreamTopic`], and
//! [`wait_any`] for several at once.
//!
//! All of them wake up the moment something is published - and, unlike a sleep,
//! also when the executor is told to stop or, inside an [`crate::Algorithm`],
//! when its turn begins or ends ([`Next::Stopped`]).

use crate::attention::Attention;
use crate::stream::{StreamBatch, StreamTopic};
use crate::topic::{RwLockTopic, Stamped};
use std::sync::Arc;
use std::time::Duration;

/// How waiting for something new ended.
#[derive(Debug, Clone, PartialEq)]
pub enum Next<V> {
    /// Something was published.
    New(V),
    /// Nothing was, for as long as it was waited for: whoever writes the topic
    /// is late, or gone.
    Timeout,
    /// Whoever waits has to leave its loop: it was told to stop, or its turn
    /// changed. Comes before anything new.
    Stopped,
}

impl<V> Next<V> {
    /// What was published, if anything was.
    pub fn new_value(self) -> Option<V> {
        match self {
            Self::New(value) => Some(value),
            Self::Timeout | Self::Stopped => None,
        }
    }

    /// Whether to leave the loop.
    pub fn is_stopped(&self) -> bool {
        matches!(self, Self::Stopped)
    }
}

/// One executor's view of a [`RwLockTopic`], which remembers what it has seen
/// already. Made by [`crate::Captain::subscribe`].
///
/// "New" means written since this subscription last returned a value - or ever,
/// the first time - so a value published while the executor was busy is handed
/// out at once, and only the latest of several is. The seed a topic is
/// registered with is never new.
pub struct Subscription<T> {
    topic: Arc<RwLockTopic<T>>,
    attention: Arc<Attention>,
    /// The `write_count` of the last value handed out.
    seen: u64,
}

impl<T: Clone + Send + Sync + 'static> Subscription<T> {
    pub(crate) fn new(topic: Arc<RwLockTopic<T>>, attention: Arc<Attention>) -> Self {
        topic.access().listeners.add(&attention);
        Self {
            topic,
            attention,
            seen: 0,
        }
    }

    /// The next new value, waiting for it up to `timeout` - forever, with
    /// [`Duration::MAX`].
    pub fn next(&mut self, timeout: Duration) -> Next<Stamped<T>> {
        match wait_any(&[&*self], timeout) {
            Next::New(()) => Next::New(self.latest()),
            Next::Timeout => Next::Timeout,
            Next::Stopped => Next::Stopped,
        }
    }

    /// The new value, if there is one. Never waits.
    pub fn take(&mut self) -> Option<Stamped<T>> {
        let value = self.topic.read_newer(self.seen)?;
        self.seen = value.meta.write_count;
        Some(value)
    }

    /// The latest value, new or not, which counts as seen from now on. Never
    /// waits: for whoever always has something to compute.
    pub fn latest(&mut self) -> Stamped<T> {
        let value = self.topic.read();
        self.seen = value.meta.write_count;
        value
    }
}

/// One executor's place in a [`StreamTopic`]. Made by
/// [`crate::Captain::subscribe_stream`].
pub struct StreamSubscription<T> {
    topic: Arc<StreamTopic<T>>,
    attention: Arc<Attention>,
    /// The `write_count` of the last value handed out.
    seen: u64,
}

impl<T: Clone + Send + Sync + 'static> StreamSubscription<T> {
    pub(crate) fn new(topic: Arc<StreamTopic<T>>, attention: Arc<Attention>) -> Self {
        topic.access().listeners.add(&attention);
        Self {
            seen: topic.before_the_oldest(),
            topic,
            attention,
        }
    }

    /// Every value not read yet, waiting up to `timeout` for at least one -
    /// forever, with [`Duration::MAX`].
    pub fn next(&mut self, timeout: Duration) -> Next<StreamBatch<T>> {
        match wait_any(&[&*self], timeout) {
            Next::New(()) => Next::New(self.take()),
            Next::Timeout => Next::Timeout,
            Next::Stopped => Next::Stopped,
        }
    }

    /// Every value not read yet - none if there is nothing new. Never waits.
    pub fn take(&mut self) -> StreamBatch<T> {
        let batch = self.topic.since(self.seen);
        self.seen += batch.missed + batch.values.len() as u64;
        batch
    }

    /// Skips whatever hasn't been read yet.
    pub fn skip(&mut self) {
        self.seen = self.topic.meta().write_count;
    }
}

mod sealed {
    pub trait Sealed {
        fn attention(&self) -> &std::sync::Arc<crate::attention::Attention>;
    }
}

/// What [`wait_any`] can wait for: either kind of subscription.
pub trait Awaited: sealed::Sealed {
    /// Whether there is something not handed out yet.
    fn has_new(&self) -> bool;
}

impl<T> sealed::Sealed for Subscription<T> {
    fn attention(&self) -> &Arc<Attention> {
        &self.attention
    }
}

impl<T: Clone + Send + Sync + 'static> Awaited for Subscription<T> {
    fn has_new(&self) -> bool {
        self.topic.meta().write_count > self.seen
    }
}

impl<T> sealed::Sealed for StreamSubscription<T> {
    fn attention(&self) -> &Arc<Attention> {
        &self.attention
    }
}

impl<T: Clone + Send + Sync + 'static> Awaited for StreamSubscription<T> {
    fn has_new(&self) -> bool {
        self.topic.meta().write_count > self.seen
    }
}

/// Waits up to `timeout` until any of `sources` has something new. Which one is
/// for the caller to find out, with `take`:
///
/// ```no_run
/// # use aurorus::{Captain, Next, wait_any};
/// # use std::time::Duration;
/// # fn run(captain: &Captain, id: u16) {
/// let mut position = captain.subscribe::<f64>("position", id);
/// let mut target = captain.subscribe::<f64>("target", id);
/// while !wait_any(&[&position, &target], Duration::from_millis(100)).is_stopped() {
///     if let Some(target) = target.take() { /* ... */ }
///     if let Some(position) = position.take() { /* ... */ }
/// }
/// # }
/// ```
///
/// # Panics
///
/// Panics if `sources` is empty, or if they belong to different executors.
pub fn wait_any(sources: &[&dyn Awaited], timeout: Duration) -> Next<()> {
    let attention = sources
        .first()
        .expect("wait_any: nothing to wait for")
        .attention();
    assert!(
        sources
            .iter()
            .all(|source| Arc::ptr_eq(source.attention(), attention)),
        "wait_any: the subscriptions belong to different executors"
    );
    attention
        .wait_until(timeout, || {
            if attention.is_interrupted() {
                Some(Next::Stopped)
            } else if sources.iter().any(|source| source.has_new()) {
                Some(Next::New(()))
            } else {
                None
            }
        })
        .unwrap_or(Next::Timeout)
}
