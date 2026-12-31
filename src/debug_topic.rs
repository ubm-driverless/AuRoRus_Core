//! Topics as whoever records or displays them sees them: without knowing the
//! type of their values.

use crate::debug_format::encode;
use crate::stream::StreamTopic;
use crate::structure::Structure;
use crate::topic::{RwLockTopic, WriteMeta};
use serde::Serialize;
use std::any::Any;
use std::io::{self, Write};

/// Values yet to be learnt from. That may take long, so the recorder has another
/// thread do it.
#[doc(hidden)]
pub struct Lesson(Box<dyn FnOnce(&mut Structure) -> bool + Send>);

impl Lesson {
    fn of<T: Serialize + Send + 'static>(values: Vec<T>) -> Self {
        Self(Box::new(move |structure| {
            let mut is_new = false;
            for value in &values {
                is_new |= structure.learn(value);
            }
            is_new
        }))
    }

    /// Adds to `structure` what the values tell. Returns whether that was anything
    /// new.
    pub(crate) fn learn(self, structure: &mut Structure) -> bool {
        (self.0)(structure)
    }
}

/// Either kind of topic, whatever its values are: see
/// [`crate::Captain::debug_topics_snapshot`].
pub trait DebugTopic: Any + Send + Sync {
    /// The topic's writer, if it has one.
    fn writer(&self) -> Option<u16>;

    /// The [`WriteMeta`] of the latest write, without encoding the value.
    fn meta(&self) -> WriteMeta;

    /// Whether it's a [`StreamTopic`], whose values each happened at their own
    /// time - rather than a [`RwLockTopic`], whose value holds until the next.
    fn is_stream(&self) -> bool;

    /// What was written after the `write_count`th write, oldest first, as
    /// [`encode`] encodes it: of a stream, everything still held; otherwise
    /// only the latest value.
    fn read_encoded_since(&self, write_count: u64) -> Vec<(Vec<u8>, WriteMeta)>;

    /// [`read_encoded_since`](Self::read_encoded_since), adding to `structure`
    /// what the values tell. Also returns whether that was anything new.
    fn read_and_learn_since(
        &self,
        write_count: u64,
        structure: &mut Structure,
    ) -> (Vec<(Vec<u8>, WriteMeta)>, bool);

    /// Adds to `structure` what the latest value tells, or the seed. Returns
    /// whether that was anything new.
    fn learn_latest(&self, structure: &mut Structure) -> bool;

    /// [`read_encoded_since`](Self::read_encoded_since), with the same values to
    /// learn from later.
    #[doc(hidden)]
    fn read_with_lesson_since(
        &self,
        write_count: u64,
    ) -> (Vec<(Vec<u8>, WriteMeta)>, Option<Lesson>) {
        (self.read_encoded_since(write_count), None)
    }

    /// The latest value, or the seed, to learn from later.
    #[doc(hidden)]
    fn latest_lesson(&self) -> Option<Lesson> {
        None
    }

    /// The value the topic was registered with, as [`encode`] encodes it, while
    /// nobody has written another. `None` from then on, and of a [`StreamTopic`],
    /// which starts empty.
    fn read_encoded_seed(&self) -> Option<Vec<u8>> {
        None
    }

    /// The latest value as JSON - `None` if there is none yet, or if it would
    /// take more than `max_bytes`: it is given up on right then, so looking at
    /// something huge costs little.
    fn read_json(&self, max_bytes: usize) -> (Option<serde_json::Value>, WriteMeta);
}

impl<T: Clone + Send + Sync + Serialize + 'static> DebugTopic for RwLockTopic<T> {
    fn writer(&self) -> Option<u16> {
        self.writer()
    }

    fn meta(&self) -> WriteMeta {
        self.meta()
    }

    fn is_stream(&self) -> bool {
        false
    }

    fn read_and_learn_since(
        &self,
        write_count: u64,
        structure: &mut Structure,
    ) -> (Vec<(Vec<u8>, WriteMeta)>, bool) {
        let Some(latest) = self.read_newer(write_count) else {
            return (Vec::new(), false);
        };
        let is_new = structure.learn(&latest.value);
        (vec![(encode(&latest.value), latest.meta)], is_new)
    }

    fn learn_latest(&self, structure: &mut Structure) -> bool {
        structure.learn(&self.read().value)
    }

    fn read_with_lesson_since(
        &self,
        write_count: u64,
    ) -> (Vec<(Vec<u8>, WriteMeta)>, Option<Lesson>) {
        let Some(latest) = self.read_newer(write_count) else {
            return (Vec::new(), None);
        };
        let encoded = vec![(encode(&latest.value), latest.meta)];
        (encoded, Some(Lesson::of(vec![latest.value])))
    }

    fn latest_lesson(&self) -> Option<Lesson> {
        Some(Lesson::of(vec![self.read().value]))
    }

    fn read_encoded_since(&self, write_count: u64) -> Vec<(Vec<u8>, WriteMeta)> {
        self.read_newer(write_count)
            .map(|latest| (encode(&latest.value), latest.meta))
            .into_iter()
            .collect()
    }

    fn read_encoded_seed(&self) -> Option<Vec<u8>> {
        // Without copying the value, if it isn't the seed.
        if self.meta().write_count > 0 {
            return None;
        }
        let latest = self.read();
        latest.is_seed().then(|| encode(&latest.value))
    }

    fn read_json(&self, max_bytes: usize) -> (Option<serde_json::Value>, WriteMeta) {
        let latest = self.read();
        (limited_json(&latest.value, max_bytes), latest.meta)
    }
}

impl<T: Clone + Send + Sync + Serialize + 'static> DebugTopic for StreamTopic<T> {
    fn writer(&self) -> Option<u16> {
        self.writer()
    }

    fn meta(&self) -> WriteMeta {
        self.meta()
    }

    fn is_stream(&self) -> bool {
        true
    }

    fn read_and_learn_since(
        &self,
        write_count: u64,
        structure: &mut Structure,
    ) -> (Vec<(Vec<u8>, WriteMeta)>, bool) {
        let mut is_new = false;
        let encoded = self
            .since(write_count)
            .values
            .iter()
            .map(|stamped| {
                is_new |= structure.learn(&stamped.value);
                (encode(&stamped.value), stamped.meta)
            })
            .collect();
        (encoded, is_new)
    }

    fn learn_latest(&self, structure: &mut Structure) -> bool {
        self.latest()
            .is_some_and(|latest| structure.learn(&latest.value))
    }

    fn read_with_lesson_since(
        &self,
        write_count: u64,
    ) -> (Vec<(Vec<u8>, WriteMeta)>, Option<Lesson>) {
        let values = self.since(write_count).values;
        let encoded = values
            .iter()
            .map(|stamped| (encode(&stamped.value), stamped.meta))
            .collect();
        let values = values.into_iter().map(|stamped| stamped.value).collect();
        (encoded, Some(Lesson::of::<T>(values)))
    }

    fn latest_lesson(&self) -> Option<Lesson> {
        self.latest().map(|latest| Lesson::of(vec![latest.value]))
    }

    fn read_encoded_since(&self, write_count: u64) -> Vec<(Vec<u8>, WriteMeta)> {
        self.since(write_count)
            .values
            .iter()
            .map(|stamped| (encode(&stamped.value), stamped.meta))
            .collect()
    }

    fn read_json(&self, max_bytes: usize) -> (Option<serde_json::Value>, WriteMeta) {
        match self.latest() {
            Some(latest) => (limited_json(&latest.value, max_bytes), latest.meta),
            None => (None, WriteMeta::default()),
        }
    }
}

/// Fails once more than `limit` bytes are written to it.
struct LimitedWriter {
    buf: Vec<u8>,
    limit: usize,
}

impl Write for LimitedWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.buf.len() + data.len() > self.limit {
            return Err(io::Error::other("value exceeds the JSON size limit"));
        }
        self.buf.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// `value` as JSON - `None` if that takes over `max_bytes`.
fn limited_json<T: Serialize>(value: &T, max_bytes: usize) -> Option<serde_json::Value> {
    let mut writer = LimitedWriter {
        buf: Vec::new(),
        limit: max_bytes,
    };
    serde_json::to_writer(&mut writer, value).ok()?;
    serde_json::from_slice(&writer.buf).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_is_given_up_on_over_the_size_limit() {
        let topic = RwLockTopic::new(vec![0u8; 100]);
        assert!(topic.read_json(50).0.is_none());
        assert_eq!(
            topic.read_json(1000).0,
            Some(serde_json::json!(vec![0u8; 100]))
        );
        assert!(StreamTopic::<u8>::new(1).read_json(1000).0.is_none());
    }
}
