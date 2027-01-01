//! [`Captain`] is what every running [`crate::Executor`] answers to: it owns
//! every topic, and tells everyone when to stop.

use crate::attention::{Attention, RunFlags};
use crate::debug_topic::DebugTopic;
use crate::executor::Executor;
use crate::graph::{Acting, Graph, Link, Notes, Role};
use crate::log::{self, LogColor};
use crate::stream::StreamTopic;
use crate::subscription::{StreamSubscription, Subscription};
use crate::topic::{RwLockTopic, TopicError};
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::any::Any;
use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, RwLock};

/// What a [`Captain`] asks of its [`crate::Runner`] while everything runs.
pub(crate) enum Request {
    /// Start `executors`, as one group called `group`.
    Spawn {
        group: String,
        executors: Vec<Box<dyn Executor>>,
    },
    /// Stop every executor of the group called `group`.
    StopGroup { group: String },
    /// Everything was told to stop.
    End,
}

/// A value never handed out before in this process, and - being microseconds
/// since the Unix epoch - almost surely never by an earlier run of it either.
fn next_epoch() -> u64 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = crate::clock::now_unix_us();
    // Two in the same microsecond still differ.
    let last = LAST.update(Ordering::Relaxed, Ordering::Relaxed, |last| {
        now.max(last + 1)
    });
    now.max(last + 1)
}

/// Every topic, by name, and the signals to stop: what a [`crate::Runner`]
/// hands to every executor's [`crate::Executor::run`].
///
/// Topics hold different types. Whoever asks for one says which it expects, and
/// a name that isn't registered, or not with that type, is a mistake in the
/// program: [`topic`](Self::topic), [`subscribe`](Self::subscribe) and the
/// methods that claim print what is wrong and **end the process**, as no
/// executor could sensibly go on. Those returning an [`Option`] don't.
pub struct Captain {
    topics: RwLock<HashMap<String, Arc<dyn DebugTopic>>>,
    flags: Arc<RunFlags>,
    /// What wakes each executor that ever waited for something, by id.
    attentions: Mutex<HashMap<u16, Arc<Attention>>>,
    graph: Graph,
    verbose: AtomicBool,
    restart_requested: AtomicBool,
    epoch: u64,
    requests: Sender<Request>,
    incoming_requests: Mutex<Receiver<Request>>,
}

impl Captain {
    /// Creates an empty, running captain - for testing an executor by hand,
    /// outside any [`crate::Runner`], which otherwise makes its own.
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        let (requests, incoming_requests) = mpsc::channel();
        Self {
            topics: RwLock::default(),
            flags: Arc::new(RunFlags::new()),
            attentions: Mutex::default(),
            graph: Graph::default(),
            verbose: AtomicBool::new(false),
            restart_requested: AtomicBool::new(false),
            epoch: next_epoch(),
            requests,
            incoming_requests: Mutex::new(incoming_requests),
        }
    }

    /// Identifies this generation of topics. A
    /// [restart](Self::request_restart) starts every
    /// [`crate::WriteMeta::write_count`] over from 0, so a count alone can't
    /// tell "unchanged" from "written as often since"; the pair
    /// `(epoch, write_count)` can.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    // ---- Topics ----

    /// The topic `name`, if there is one and it is an `X`.
    fn find<X: DebugTopic>(&self, name: &str) -> Option<Arc<X>> {
        let topic: Arc<dyn Any + Send + Sync> = self.topics.read().unwrap().get(name)?.clone();
        topic.downcast().ok()
    }

    /// The topic `name`, made by `make` if there is none. Ends the process if
    /// there is one of another type; `by` names who asked.
    fn find_or_register<X: DebugTopic>(
        &self,
        name: &str,
        by: &str,
        make: impl FnOnce() -> X,
    ) -> Arc<X> {
        let mut topics = self.topics.write().unwrap();
        if let Some(topic) = topics.get(name) {
            let topic: Arc<dyn Any + Send + Sync> = topic.clone();
            return topic.downcast().unwrap_or_else(|_| {
                fatal(format!(
                    "{by} tried to register topic {name:?} as {}, but it is registered with \
                     another type",
                    log::short_type_name::<X>(),
                ))
            });
        }
        self.log(
            LogColor::Pink,
            format!(
                "{by} registered topic {name:?} [{}]",
                log::short_type_name::<X>()
            ),
        );
        let topic = Arc::new(make());
        topics.insert(name.to_string(), topic.clone());
        topic
    }

    /// Finds or registers a topic, and makes `executor_id` its writer.
    fn claim<X: DebugTopic>(
        &self,
        name: &str,
        executor_id: u16,
        make: impl FnOnce() -> X,
        set_writer: impl FnOnce(&X, u16) -> Result<(), TopicError>,
    ) -> Arc<X> {
        let topic = self.find_or_register(name, &self.name_of(executor_id), make);
        if set_writer(&topic, executor_id).is_err() {
            fatal(format!(
                "{} (id {executor_id}) tried to become the writer of topic {name:?}, but {} \
                 already is - a topic has only one",
                self.name_of(executor_id),
                topic
                    .writer()
                    .map(|writer| format!("{} (id {writer})", self.name_of(writer)))
                    .unwrap_or_default(),
            ));
        }
        self.graph.link(executor_id, name, Role::Writer);
        topic
    }

    /// Registers a topic nobody writes yet, seeded with `initial`. Changes
    /// nothing if it's registered already.
    pub fn register_topic<T: Clone + Send + Sync + Serialize + DeserializeOwned + 'static>(
        &self,
        name: &str,
        initial: T,
    ) {
        self.find_or_register(name, "Runner", || RwLockTopic::new(initial));
    }

    /// Makes `executor_id` the writer of the topic `name`, registering it first,
    /// seeded by `initial`, if need be. To be called from
    /// [`crate::Executor::claim_writing_topics`]; calling it again with the same
    /// id just returns the topic. Ends the process if somebody else is its
    /// writer.
    pub fn claim_writer<T: Clone + Send + Sync + Serialize + DeserializeOwned + 'static>(
        &self,
        name: &str,
        executor_id: u16,
        initial: impl FnOnce() -> T,
    ) -> Arc<RwLockTopic<T>> {
        self.claim(
            name,
            executor_id,
            || RwLockTopic::new(initial()),
            RwLockTopic::set_writer,
        )
    }

    /// [`claim_writer`](Self::claim_writer) for a stream, keeping its last
    /// `capacity` values.
    pub fn claim_stream<T: Clone + Send + Sync + Serialize + 'static>(
        &self,
        name: &str,
        executor_id: u16,
        capacity: usize,
    ) -> Arc<StreamTopic<T>> {
        self.claim(
            name,
            executor_id,
            || StreamTopic::new(capacity),
            StreamTopic::set_writer,
        )
    }

    /// The topic `name`. Ends the process if there is none of `T`.
    ///
    /// On an executor's own thread, [`links`](Self::links) and recordings note
    /// that it reads the topic, unless it is the writer. They don't on a thread
    /// that it started itself.
    pub fn topic<T: Clone + Send + Sync + Serialize + DeserializeOwned + 'static>(
        &self,
        name: &str,
    ) -> Arc<RwLockTopic<T>> {
        let topic = self.expect_topic(name);
        self.note_reader(name, &*topic);
        topic
    }

    /// Notes that whoever this thread works for asked for `topic`.
    fn note_reader(&self, name: &str, topic: &dyn DebugTopic) {
        if let Some(id) = Acting::current(self.epoch)
            && topic.writer() != Some(id)
        {
            self.graph.link(id, name, Role::Reader);
        }
    }

    /// The topic `name`. Ends the process if there is none of `T`.
    fn expect_topic<T: Clone + Send + Sync + Serialize + DeserializeOwned + 'static>(
        &self,
        name: &str,
    ) -> Arc<RwLockTopic<T>> {
        self.find(name).unwrap_or_else(|| {
            let what = if self.topics.read().unwrap().contains_key(name) {
                "it is registered with another type"
            } else {
                "nobody registered it - is it misspelled, or not claimed in \
                 claim_writing_topics?"
            };
            fatal(format!(
                "{:?} tried to read topic {name:?} as {}, but {what}",
                std::thread::current().name().unwrap_or("a nameless thread"),
                log::short_type_name::<T>(),
            ))
        })
    }

    /// The topic `name`, or `None` if there is none of `T`.
    pub fn try_topic<T: Clone + Send + Sync + Serialize + DeserializeOwned + 'static>(
        &self,
        name: &str,
    ) -> Option<Arc<RwLockTopic<T>>> {
        let topic = self.find::<RwLockTopic<T>>(name)?;
        self.note_reader(name, &*topic);
        Some(topic)
    }

    /// Subscribes the executor `executor_id` - the caller's own id - to the
    /// topic `name`, to wait for its next value rather than poll it: see
    /// [`Subscription`]. Ends the process if there is no such topic of `T`.
    pub fn subscribe<T: Clone + Send + Sync + Serialize + DeserializeOwned + 'static>(
        &self,
        name: &str,
        executor_id: u16,
    ) -> Subscription<T> {
        let topic = self.expect_topic(name);
        self.graph.link(executor_id, name, Role::Reader);
        Subscription::new(topic, self.attention(executor_id))
    }

    /// [`subscribe`](Self::subscribe), or `None` if there is no such topic of
    /// `T`.
    pub fn try_subscribe<T: Clone + Send + Sync + Serialize + DeserializeOwned + 'static>(
        &self,
        name: &str,
        executor_id: u16,
    ) -> Option<Subscription<T>> {
        let topic = self.find(name)?;
        self.graph.link(executor_id, name, Role::Reader);
        Some(Subscription::new(topic, self.attention(executor_id)))
    }

    /// Subscribes the executor `executor_id` to the stream `name`, starting from
    /// the oldest value it still holds. `None` if there is no such stream of
    /// `T`, e.g. of a sensor that isn't there.
    pub fn subscribe_stream<T: Clone + Send + Sync + Serialize + 'static>(
        &self,
        name: &str,
        executor_id: u16,
    ) -> Option<StreamSubscription<T>> {
        let topic = self.find(name)?;
        self.graph.link(executor_id, name, Role::Reader);
        Some(StreamSubscription::new(topic, self.attention(executor_id)))
    }

    /// Every topic there is right now, by name and whatever its type - for
    /// recording or displaying them.
    pub fn debug_topics_snapshot(&self) -> Vec<(String, Arc<dyn DebugTopic>)> {
        self.topics
            .read()
            .unwrap()
            .iter()
            .map(|(name, topic)| (name.clone(), topic.clone()))
            .collect()
    }

    /// Who writes and who reads each topic there is right now, ordered by
    /// executor - for displaying how everything is connected. [`Role`] says what
    /// counts as reading, and [`name_of`](Self::name_of) what an executor is
    /// called.
    ///
    /// An executor that returned or panicked is still in it, as its topics are
    /// still there, until its group is stopped.
    pub fn links(&self) -> Vec<Link> {
        let mut links = self.graph.links();
        let topics = self.topics.read().unwrap();
        links.retain(|link| topics.contains_key(&link.topic));
        links
    }

    // ---- Executors ----

    /// Notes what the executor `id` is called, for [`name_of`](Self::name_of).
    /// The [`crate::Runner`] does so for all of its own.
    pub fn set_name(&self, id: u16, name: String) {
        self.graph.name(id, name);
    }

    /// What the executor `id` is called.
    pub fn name_of(&self, id: u16) -> String {
        self.graph
            .name_of(id)
            .unwrap_or_else(|| format!("executor {id}"))
    }

    /// Whether the executor `id` is to go on: neither it nor everything was told
    /// to stop.
    pub fn is_running(&self, id: u16) -> bool {
        self.flags.is_running(id)
    }

    /// Tells every executor to stop, and wakes those waiting for a topic.
    pub fn stop(&self) {
        self.flags.stop_all();
        for attention in self.attentions.lock().unwrap().values() {
            attention.ring();
        }
        self.request(Request::End);
    }

    /// [`stop`](Self::stop)s everything, for
    /// [`crate::Runner::run_until_stopped`] to start it over: fresh topics, and
    /// a [`fresh`](crate::Executor::fresh) instance of every executor.
    pub fn request_restart(&self) {
        self.restart_requested.store(true, Ordering::Relaxed);
        self.stop();
    }

    /// Whether a [restart](Self::request_restart) was requested. An executor that
    /// was told to stop can tell by it whether everything is about to start over,
    /// or to end.
    ///
    /// A [`crate::StopHandle::stop`] before or after the request keeps the restart
    /// from happening, which this doesn't say: see
    /// [`is_stopped`](crate::StopHandle::is_stopped).
    pub fn is_restart_requested(&self) -> bool {
        self.restart_requested.load(Ordering::Relaxed)
    }

    /// Asks the [`crate::Runner`] to start `executors` while everything else
    /// keeps running, as one group called `group`. All of them claim their
    /// topics before any of them starts, and each gets an id never used before.
    ///
    /// Only [`crate::Runner::run_until_stopped`] acts on it. It refuses a second
    /// group of the same name, and a restart brings no group back.
    pub fn spawn_group(&self, group: impl Into<String>, executors: Vec<Box<dyn Executor>>) {
        self.request(Request::Spawn {
            group: group.into(),
            executors,
        });
    }

    /// Asks the [`crate::Runner`] to stop every executor of the group `group`,
    /// wait for them, and remove the topics they wrote. Whoever still holds one
    /// of those can go on reading its last value. Does nothing if there is no
    /// such group.
    pub fn stop_group(&self, group: impl Into<String>) {
        self.request(Request::StopGroup {
            group: group.into(),
        });
    }

    fn request(&self, request: Request) {
        // The receiver lives as long as `self`.
        let _ = self.requests.send(request);
    }

    // ---- For the runner and the orchestrator ----

    /// Waits for the next [`Request`].
    pub(crate) fn next_request(&self) -> Request {
        self.incoming_requests
            .lock()
            .unwrap()
            .recv()
            .expect("the sender lives as long as the captain")
    }

    /// Tells the executors `ids` to stop.
    pub(crate) fn stop_executors(&self, ids: &[u16]) {
        for &id in ids {
            self.flags.stop(id);
            self.attention(id).ring();
        }
    }

    /// Forgets everything about the executors `ids`, which have finished for
    /// good - including the topics they wrote.
    pub(crate) fn forget_executors(&self, ids: &[u16]) {
        self.graph.forgotten(ids);
        self.attentions
            .lock()
            .unwrap()
            .retain(|id, _| !ids.contains(id));
        self.topics
            .write()
            .unwrap()
            .retain(|_, topic| topic.writer().is_none_or(|writer| !ids.contains(&writer)));
    }

    /// Has this thread work for the executor `id`, as long as what is returned
    /// exists.
    pub(crate) fn act_as(&self, id: u16) -> Acting {
        Acting::new(self.epoch, id)
    }

    /// Notes that the executor `id` returned, or panicked.
    pub(crate) fn note_stopped(&self, id: u16) {
        self.graph.stopped(id);
    }

    /// Who is there and who asked for which topic, if anything changed since
    /// `version`, which becomes the current one. To start with, it is 0.
    pub(crate) fn graph_news(&self, version: &mut u64) -> Option<Notes> {
        self.graph.news(version)
    }

    /// What wakes the executor `id`.
    pub(crate) fn attention(&self, id: u16) -> Arc<Attention> {
        self.attentions
            .lock()
            .unwrap()
            .entry(id)
            .or_insert_with(|| Arc::new(Attention::new(id, self.flags.clone())))
            .clone()
    }

    /// Whether to [`log`](Self::log).
    pub(crate) fn set_verbose(&self, verbose: bool) {
        self.verbose.store(verbose, Ordering::Relaxed);
    }

    /// Prints `message`, if verbose.
    pub(crate) fn log(&self, color: LogColor, message: impl fmt::Display) {
        if self.verbose.load(Ordering::Relaxed) {
            println!("{}", log::format_line(color, message));
        }
    }
}

/// Ends the process over a mistake in the program. Panicking would only end the
/// thread it happens on, and leave the others running without it.
fn fatal(message: impl fmt::Display) -> ! {
    eprintln!(
        "{}",
        log::format_line(LogColor::Red, format!("fatal: {message}. Stopping."))
    );
    std::process::exit(1);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn try_topic_is_none_for_a_missing_or_differently_typed_topic() {
        let captain = Captain::new();
        captain.register_topic("count", 7u32);

        assert!(captain.try_topic::<u32>("missing").is_none());
        assert!(captain.try_topic::<String>("count").is_none());
        assert_eq!(captain.try_topic::<u32>("count").unwrap().read().value, 7);
    }

    #[test]
    fn forgetting_an_executor_removes_only_its_topics() {
        let captain = Captain::new();
        captain.set_name(1, "Gone".to_string());
        captain.set_name(2, "Kept".to_string());
        captain.claim_writer::<u32>("gone", 1, || 0);
        captain.claim_writer::<String>("also_gone", 1, String::new);
        captain.claim_writer::<u32>("kept", 2, || 0);

        captain.forget_executors(&[1]);

        assert!(captain.try_topic::<u32>("gone").is_none());
        assert!(captain.try_topic::<String>("also_gone").is_none());
        assert!(captain.try_topic::<u32>("kept").is_some());
        let names: Vec<String> = captain
            .debug_topics_snapshot()
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        assert_eq!(names, vec!["kept".to_string()]);
    }

    #[test]
    fn links_say_who_writes_and_reads_the_topics_there_are() {
        let captain = Captain::new();
        captain.claim_writer::<u32>("kept", 1, || 0);
        captain.claim_writer::<u32>("gone", 2, || 0);
        captain.claim_stream::<u32>("stream", 1, 4);
        captain.set_name(2, "Gone".to_string());
        captain.subscribe::<u32>("kept", 2);
        captain.subscribe::<u32>("gone", 3);
        captain.subscribe_stream::<u32>("stream", 3);
        {
            let _acting = captain.act_as(1);
            captain.topic::<u32>("gone");
            // Its own: it only writes it.
            captain.topic::<u32>("kept");
        }
        // Nobody in particular.
        captain.topic::<u32>("kept");

        let link = |executor_id, topic: &str, role| Link {
            executor_id,
            topic: topic.to_string(),
            role,
        };
        use Role::{Reader, Writer};
        assert_eq!(
            captain.links(),
            [
                link(1, "gone", Reader),
                link(1, "kept", Writer),
                link(1, "stream", Writer),
                link(2, "gone", Writer),
                link(2, "kept", Reader),
                link(3, "gone", Reader),
                link(3, "stream", Reader),
            ]
        );

        // Takes its topics along, and whoever read those.
        captain.forget_executors(&[2]);
        assert_eq!(
            captain.links(),
            [
                link(1, "kept", Writer),
                link(1, "stream", Writer),
                link(3, "stream", Reader),
            ]
        );
    }

    #[test]
    fn only_a_restart_is_a_restart() {
        let captain = Captain::new();
        assert!(!captain.is_restart_requested());
        captain.stop();
        assert!(!captain.is_restart_requested());

        let captain = Captain::new();
        captain.request_restart();
        assert!(captain.is_restart_requested());
        assert!(!captain.is_running(1));
    }

    #[test]
    fn every_captain_gets_a_later_epoch_than_the_one_before() {
        let first = Captain::new().epoch();
        let second = Captain::new().epoch();
        assert!(second > first);
    }
}
