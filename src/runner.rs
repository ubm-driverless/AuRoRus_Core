//! [`Runner`] owns every [`Executor`], and runs them in parallel against a
//! shared [`Captain`].

use crate::captain::{Captain, Request};
use crate::executor::Executor;
use crate::log::LogColor;
use crate::topic::RwLockTopic;
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

/// Stops everything from any thread, e.g. on Ctrl-C (see
/// [`on_signals`](Self::on_signals)), and for good: a restart requested before
/// or meanwhile doesn't happen.
#[derive(Clone)]
pub struct StopHandle(Arc<SharedStop>);

/// What a [`Runner`] and its [`StopHandle`]s share.
struct SharedStop {
    /// The [`Captain`] currently running - replaced on every restart.
    current: Mutex<Arc<Captain>>,
    stopped: AtomicBool,
}

impl StopHandle {
    /// Tells every executor to stop.
    pub fn stop(&self) {
        // Set before stopping the current captain, so that a restart putting a
        // new one in its place right now sees it.
        self.0.stopped.store(true, Ordering::SeqCst);
        self.0.current.lock().unwrap().stop();
    }

    /// Whether [`Self::stop`] was called.
    pub fn is_stopped(&self) -> bool {
        self.0.stopped.load(Ordering::SeqCst)
    }
}

/// Notes that an executor stopped, however it did.
struct Stopping<'a>(&'a Captain, u16);

impl Drop for Stopping<'_> {
    fn drop(&mut self) {
        self.0.note_stopped(self.1);
    }
}

/// Repeats a [`Runner::register_topic`] on the new [`Captain`] of a restart.
type TopicRegistration = Box<dyn Fn(&Captain) + Send + Sync>;

/// Owns every [`Executor`] and drives them all.
///
/// Add them with [`add_executor`](Self::add_executor), then either call
/// [`run_until_stopped`](Self::run_until_stopped), or start them with
/// [`run_all`](Self::run_all) and end them with [`stop`](Self::stop) and
/// [`join_all`](Self::join_all).
///
/// ```
/// use aurorus::{Captain, Executor, Runner};
///
/// struct Once {
///     id: u16,
/// }
///
/// impl Executor for Once {
///     fn init(&mut self, id: u16) {
///         self.id = id;
///     }
///     fn claim_writing_topics(&mut self, captain: &Captain) {
///         captain.claim_writer("answer", self.id, || 0);
///     }
///     fn run(&mut self, captain: &Captain) {
///         captain.topic::<i32>("answer").write(self.id, 42).unwrap();
///         captain.stop();
///     }
///     fn name(&self) -> String {
///         "Once".to_string()
///     }
///     fn fresh(&self) -> Box<dyn Executor> {
///         Box::new(Self { id: 0 })
///     }
/// }
///
/// let mut runner = Runner::new();
/// runner.add_executor(Once { id: 0 }.boxed());
/// runner.run_until_stopped();
/// assert_eq!(runner.topic::<i32>("answer").read().value, 42);
/// ```
pub struct Runner {
    captain: Arc<Captain>,
    next_id: u16,
    /// Added, but not started yet.
    pending: Vec<(u16, Box<dyn Executor>)>,
    running: HashMap<u16, JoinHandle<Box<dyn Executor>>>,
    registered_topics: Vec<TopicRegistration>,
    verbose: bool,
    /// The ids of each group's executors.
    groups: HashMap<String, Vec<u16>>,
    shared_stop: Arc<SharedStop>,
}

impl Runner {
    /// Creates a runner with no topics or executors yet.
    pub fn new() -> Self {
        let captain = Arc::new(Captain::new());
        Self {
            shared_stop: Arc::new(SharedStop {
                current: Mutex::new(captain.clone()),
                stopped: AtomicBool::new(false),
            }),
            captain,
            next_id: 0,
            pending: Vec::new(),
            running: HashMap::new(),
            registered_topics: Vec::new(),
            verbose: false,
            groups: HashMap::new(),
        }
    }

    /// From now on, prints a line about everything that happens: topics
    /// registered, executors and groups started and stopped.
    pub fn activate_verbose(&mut self) {
        self.verbose = true;
        self.captain.set_verbose(true);
    }

    /// What stops this runner from another thread.
    pub fn stop_handle(&self) -> StopHandle {
        StopHandle(self.shared_stop.clone())
    }

    /// Registers a topic no executor writes, seeded by `initial` - now, and
    /// again after every restart. A topic with a writer doesn't need it: see
    /// [`Captain::claim_writer`].
    pub fn register_topic<T: Clone + Send + Sync + Serialize + DeserializeOwned + 'static>(
        &mut self,
        name: impl Into<String>,
        initial: impl Fn() -> T + Send + Sync + 'static,
    ) {
        let name = name.into();
        let register = move |captain: &Captain| captain.register_topic(&name, initial());
        register(&self.captain);
        self.registered_topics.push(Box::new(register));
    }

    /// The topic `name`, e.g. to read it after everything stopped. See
    /// [`Captain::topic`].
    pub fn topic<T: Clone + Send + Sync + Serialize + DeserializeOwned + 'static>(
        &self,
        name: &str,
    ) -> Arc<RwLockTopic<T>> {
        self.captain.topic(name)
    }

    /// Adds `executor`, to be started by the next [`run_all`](Self::run_all) or
    /// [`run_until_stopped`](Self::run_until_stopped). Returns the id it gets.
    pub fn add_executor(&mut self, executor: Box<dyn Executor>) -> u16 {
        let id = self.next_id;
        self.next_id = id
            .checked_add(1)
            .expect("Runner: more executors than there are ids");
        self.captain.log(
            LogColor::Orange,
            format!("added executor {:?} (id {id})", executor.name()),
        );
        self.pending.push((id, executor));
        id
    }

    /// Adds `executors` as one group called `group` - what
    /// [`Captain::spawn_group`] does, but before anything runs. Refused, with
    /// `false`, if there is a group of that name.
    pub fn add_group(
        &mut self,
        group: impl Into<String>,
        executors: Vec<Box<dyn Executor>>,
    ) -> bool {
        let group = group.into();
        if self.groups.contains_key(&group) {
            self.captain.log(
                LogColor::Red,
                format!("group {group:?} is already running - not starting it again"),
            );
            return false;
        }
        let ids = executors
            .into_iter()
            .map(|executor| self.add_executor(executor))
            .collect();
        self.groups.insert(group, ids);
        true
    }

    /// Starts every executor added since the last call, and returns.
    ///
    /// All of them claim their topics before any of them runs, so each finds the
    /// others' whatever order they were added in.
    pub fn run_all(&mut self) {
        let mut starting = std::mem::take(&mut self.pending);
        for (id, executor) in &mut starting {
            executor.init(*id);
            self.captain.set_name(*id, executor.name());
            let _acting = self.captain.act_as(*id);
            executor.claim_writing_topics(&self.captain);
        }
        for (id, mut executor) in starting {
            let captain = self.captain.clone();
            let thread = thread::Builder::new()
                .name(executor.name())
                .spawn(move || {
                    let _stopping = Stopping(&captain, id);
                    let _acting = captain.act_as(id);
                    executor.run(&captain);
                    executor
                })
                .expect("failed to spawn an executor's thread");
            self.running.insert(id, thread);
        }
        self.captain.log(LogColor::Green, "all executors started");
    }

    /// Tells every executor to stop.
    pub fn stop(&self) {
        self.captain.log(LogColor::Yellow, "stop requested");
        self.captain.stop();
    }

    /// Waits for every executor to finish, and returns them.
    ///
    /// # Panics
    ///
    /// Panics if one of them did.
    pub fn join_all(&mut self) -> Vec<Box<dyn Executor>> {
        self.join_all_with_ids()
            .into_iter()
            .map(|(_, executor)| executor)
            .collect()
    }

    fn join_all_with_ids(&mut self) -> Vec<(u16, Box<dyn Executor>)> {
        let finished = self
            .running
            .drain()
            .map(|(id, thread)| (id, join(thread)))
            .collect();
        self.captain
            .log(LogColor::Green, "all executors stopped successfully");
        finished
    }

    /// Runs every executor until a stop, and returns them. Meanwhile, starts and
    /// stops groups as [`Captain::spawn_group`] and [`Captain::stop_group`] ask,
    /// and starts everything over - under the same ids, but for the groups - on
    /// [`Captain::request_restart`].
    pub fn run_until_stopped(&mut self) -> Vec<Box<dyn Executor>> {
        loop {
            self.run_all();
            self.serve_requests();
            let finished = self.join_all_with_ids();
            if !self.captain.is_restart_requested() || !self.replace_captain() {
                return finished.into_iter().map(|(_, executor)| executor).collect();
            }
            let grouped: Vec<u16> = self.groups.drain().flat_map(|(_, ids)| ids).collect();
            self.pending = finished
                .into_iter()
                .filter(|(id, _)| !grouped.contains(id))
                .map(|(id, executor)| (id, executor.fresh()))
                .collect();
        }
    }

    /// Does what the captain asks, until everything is told to stop.
    fn serve_requests(&mut self) {
        loop {
            match self.captain.next_request() {
                Request::Spawn { group, executors } => {
                    if self.add_group(group, executors) {
                        self.run_all();
                    }
                }
                Request::StopGroup { group } => self.stop_group(&group),
                Request::End => return,
            }
        }
    }

    fn stop_group(&mut self, group: &str) {
        let Some(ids) = self.groups.remove(group) else {
            self.captain.log(
                LogColor::Red,
                format!("group {group:?} isn't running - nothing to stop"),
            );
            return;
        };
        // All of them first, so that they finish in parallel.
        self.captain.stop_executors(&ids);
        for thread in ids.iter().filter_map(|id| self.running.remove(id)) {
            join(thread);
        }
        self.captain.forget_executors(&ids);
        self.captain
            .log(LogColor::Green, format!("stopped group {group:?}"));
    }

    /// Puts a new captain in place for a restart. `false` if a
    /// [`StopHandle::stop`] came first; one from now on stops the new captain.
    fn replace_captain(&mut self) -> bool {
        self.captain
            .log(LogColor::Green, "restarting every executor");
        self.captain = Arc::new(Captain::new());
        *self.shared_stop.current.lock().unwrap() = self.captain.clone();
        if self.shared_stop.stopped.load(Ordering::SeqCst) {
            return false;
        }
        self.captain.set_verbose(self.verbose);
        for register in &self.registered_topics {
            register(&self.captain);
        }
        true
    }
}

fn join(thread: JoinHandle<Box<dyn Executor>>) -> Box<dyn Executor> {
    thread.join().expect("an executor panicked")
}

impl Default for Runner {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::any::Any;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Duration;

    /// A minimal executor that records its assigned id, counts loop iterations,
    /// flags when it's finished, and (once, if `restart_after`/`stop_after` is
    /// set) asks the captain to restart everything or do a final stop after
    /// that many iterations - just enough to observe `run_until_stopped`'s
    /// effects.
    struct CountingExecutor {
        id: u16,
        iterations: Arc<AtomicUsize>,
        finished: Arc<AtomicBool>,
        restart_after: Option<usize>,
        stop_after: Option<usize>,
    }

    impl Executor for CountingExecutor {
        fn init(&mut self, id: u16) {
            self.id = id;
        }

        fn run(&mut self, captain: &Captain) {
            while captain.is_running(self.id) {
                let count = self.iterations.fetch_add(1, Ordering::Relaxed) + 1;
                if self.restart_after == Some(count) {
                    captain.request_restart();
                } else if self.stop_after == Some(count) {
                    captain.stop();
                }
                thread::sleep(Duration::from_millis(1));
            }
            self.finished.store(true, Ordering::Relaxed);
        }

        fn name(&self) -> String {
            format!("Counting {}", self.id)
        }

        fn fresh(&self) -> Box<dyn Executor> {
            Box::new(CountingExecutor {
                id: self.id,
                iterations: Arc::new(AtomicUsize::new(0)),
                finished: Arc::new(AtomicBool::new(false)),
                restart_after: None,
                stop_after: self.stop_after,
            })
        }
    }

    /// Claims `topic` - taking its time about it, so an executor already running
    /// by then would get to read it first - and does nothing else.
    struct Writer {
        id: u16,
    }

    impl Executor for Writer {
        fn init(&mut self, id: u16) {
            self.id = id;
        }

        fn claim_writing_topics(&mut self, captain: &Captain) {
            thread::sleep(Duration::from_millis(50));
            captain.claim_writer::<u32>("topic", self.id, || 0);
        }

        fn run(&mut self, _captain: &Captain) {}

        fn name(&self) -> String {
            "Writer".to_string()
        }

        fn fresh(&self) -> Box<dyn Executor> {
            Box::new(Writer { id: self.id })
        }
    }

    /// Reads `topic` - which it doesn't write - as soon as it starts.
    struct Reader;

    impl Executor for Reader {
        fn init(&mut self, _id: u16) {}

        fn run(&mut self, captain: &Captain) {
            captain.topic::<u32>("topic").read();
        }

        fn name(&self) -> String {
            "Reader".to_string()
        }

        fn fresh(&self) -> Box<dyn Executor> {
            Box::new(Reader)
        }
    }

    /// Claims `topic` (a `u32`) and idles until stopped, flagging when it's finished. Never
    /// meant to be restarted: its `fresh` panics, so a test fails if a restart brings it back.
    struct GroupMember {
        id: u16,
        topic: String,
        finished: Arc<AtomicBool>,
    }

    impl Executor for GroupMember {
        fn init(&mut self, id: u16) {
            self.id = id;
        }

        fn claim_writing_topics(&mut self, captain: &Captain) {
            captain.claim_writer::<u32>(&self.topic, self.id, || 0);
        }

        fn run(&mut self, captain: &Captain) {
            while captain.is_running(self.id) {
                thread::sleep(Duration::from_millis(1));
            }
            self.finished.store(true, Ordering::Relaxed);
        }

        fn name(&self) -> String {
            format!("Member {}", self.topic)
        }

        fn fresh(&self) -> Box<dyn Executor> {
            panic!("a group's executors must not be brought back by a restart");
        }
    }

    /// Polls `condition` every millisecond for up to a second; whether it became true.
    fn eventually(condition: impl Fn() -> bool) -> bool {
        (0..1000).any(|_| {
            thread::sleep(Duration::from_millis(1));
            condition()
        })
    }

    /// What [`Spawner`] saw, for the test to check once everything stopped.
    #[derive(Default)]
    struct SpawnerLog {
        topics_appeared: AtomicBool,
        topics_disappeared: AtomicBool,
        members_finished: AtomicBool,
    }

    /// Starts a group of two [`GroupMember`]s from inside its own `run`, waits for their topics,
    /// then - if `restart` - requests a restart with the group still running, or else stops the
    /// group, waits for its topics to go away, and stops everything. A fresh one (after a
    /// restart) stops everything right away.
    struct Spawner {
        id: u16,
        restart: bool,
        log: Arc<SpawnerLog>,
        members_finished: [Arc<AtomicBool>; 2],
    }

    impl Executor for Spawner {
        fn init(&mut self, id: u16) {
            self.id = id;
        }

        fn run(&mut self, captain: &Captain) {
            let members = self
                .members_finished
                .iter()
                .enumerate()
                .map(|(i, finished)| {
                    Box::new(GroupMember {
                        id: 0,
                        topic: format!("group/{i}"),
                        finished: finished.clone(),
                    }) as Box<dyn Executor>
                })
                .collect();
            captain.spawn_group("group", members);
            let registered = |name: &str| captain.try_topic::<u32>(name).is_some();
            let appeared = eventually(|| registered("group/0") && registered("group/1"));
            self.log.topics_appeared.store(appeared, Ordering::Relaxed);

            if self.restart {
                captain.request_restart();
                return;
            }

            captain.stop_group("group");
            let gone = eventually(|| !registered("group/0") && !registered("group/1"));
            self.log.topics_disappeared.store(gone, Ordering::Relaxed);
            let finished = self
                .members_finished
                .iter()
                .all(|finished| finished.load(Ordering::Relaxed));
            self.log.members_finished.store(finished, Ordering::Relaxed);
            captain.stop();
        }

        fn name(&self) -> String {
            "Spawner".to_string()
        }

        fn fresh(&self) -> Box<dyn Executor> {
            Box::new(Stopper)
        }
    }

    /// Stops everything as soon as it starts.
    struct Stopper;

    impl Executor for Stopper {
        fn init(&mut self, _id: u16) {}

        fn run(&mut self, captain: &Captain) {
            captain.stop();
        }

        fn name(&self) -> String {
            "Stopper".to_string()
        }

        fn fresh(&self) -> Box<dyn Executor> {
            Box::new(Stopper)
        }
    }

    fn spawner(restart: bool) -> (Spawner, Arc<SpawnerLog>, [Arc<AtomicBool>; 2]) {
        let log = Arc::new(SpawnerLog::default());
        let members_finished = [
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(false)),
        ];
        let spawner = Spawner {
            id: 0,
            restart,
            log: log.clone(),
            members_finished: members_finished.clone(),
        };
        (spawner, log, members_finished)
    }

    #[test]
    fn a_group_can_be_started_and_stopped_while_everything_runs() {
        let mut runner = Runner::new();
        let (spawner, log, _) = spawner(false);
        runner.add_executor(Box::new(spawner));
        let other_iterations = Arc::new(AtomicUsize::new(0));
        runner.add_executor(Box::new(CountingExecutor {
            id: 0,
            iterations: other_iterations.clone(),
            finished: Arc::new(AtomicBool::new(false)),
            restart_after: None,
            stop_after: None,
        }));

        let finished = runner.run_until_stopped();

        assert!(log.topics_appeared.load(Ordering::Relaxed));
        assert!(log.topics_disappeared.load(Ordering::Relaxed));
        assert!(log.members_finished.load(Ordering::Relaxed));
        // Stopping the group left everyone else running.
        assert!(other_iterations.load(Ordering::Relaxed) > 0);
        assert_eq!(finished.len(), 2);
        assert!(runner.groups.is_empty());
    }

    #[test]
    fn a_restart_does_not_bring_a_group_back() {
        let mut runner = Runner::new();
        let (spawner, log, members_finished) = spawner(true);
        runner.add_executor(Box::new(spawner));

        // A group member's `fresh` panics, which would fail the test here.
        let finished = runner.run_until_stopped();

        assert!(log.topics_appeared.load(Ordering::Relaxed));
        assert!(members_finished.iter().all(|f| f.load(Ordering::Relaxed)));
        // Only the spawner came back (as a `Stopper`), without its group.
        assert_eq!(finished.len(), 1);
        assert!((&*finished[0] as &dyn Any).is::<Stopper>());
        assert!(runner.groups.is_empty());
    }

    #[test]
    fn stopping_a_group_that_is_not_running_is_harmless() {
        let mut runner = Runner::new();
        runner.captain.stop_group("nothing");
        runner.add_executor(Box::new(Stopper));
        assert_eq!(runner.run_until_stopped().len(), 1);
    }

    /// A reader added before the writer of the topic it reads must still find that
    /// topic registered - reading an unregistered topic terminates the process, which
    /// would fail this whole test binary.
    #[test]
    fn run_all_claims_every_topic_before_starting_any_executor() {
        let mut runner = Runner::new();
        runner.add_executor(Box::new(Reader));
        runner.add_executor(Box::new(Writer { id: 0 }));

        runner.run_all();
        runner.join_all();
    }

    #[test]
    fn a_stop_handle_still_stops_everything_after_a_restart() {
        let mut runner = Runner::new();
        // Restarts once, then - as a fresh instance, with no `stop_after` -
        // would run forever.
        runner.add_executor(Box::new(CountingExecutor {
            id: 0,
            iterations: Arc::new(AtomicUsize::new(0)),
            finished: Arc::new(AtomicBool::new(false)),
            restart_after: Some(3),
            stop_after: None,
        }));
        let stop_handle = runner.stop_handle();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        thread::spawn(move || {
            runner.run_until_stopped();
            done_tx.send(()).unwrap();
        });

        // Well after the restart.
        thread::sleep(Duration::from_millis(200));
        stop_handle.stop();

        assert!(
            done_rx.recv_timeout(Duration::from_secs(2)).is_ok(),
            "run_until_stopped should return once the handle stops it"
        );
    }

    #[test]
    fn a_stop_handle_stop_is_final_even_with_a_restart_requested() {
        let mut runner = Runner::new();
        runner.add_executor(Box::new(CountingExecutor {
            id: 0,
            iterations: Arc::new(AtomicUsize::new(0)),
            finished: Arc::new(AtomicBool::new(false)),
            restart_after: None,
            stop_after: None,
        }));
        // Both land before anything runs: the stop wins, no restart.
        runner.captain.request_restart();
        runner.stop_handle().stop();
        assert_eq!(runner.run_until_stopped().len(), 1);
    }

    #[test]
    fn run_until_stopped_gives_every_executor_a_fresh_start_on_restart() {
        let mut runner = Runner::new();

        let old_finished = Arc::new(AtomicBool::new(false));
        let old_iterations = Arc::new(AtomicUsize::new(0));
        let trigger_id = runner.add_executor(Box::new(CountingExecutor {
            id: 0,
            iterations: old_iterations.clone(),
            finished: old_finished.clone(),
            restart_after: Some(3),
            stop_after: Some(20),
        }));
        let other_id = runner.add_executor(Box::new(CountingExecutor {
            id: 0,
            iterations: Arc::new(AtomicUsize::new(0)),
            finished: Arc::new(AtomicBool::new(false)),
            restart_after: None,
            stop_after: None,
        }));

        let finished = runner.run_until_stopped();

        // The pre-restart instance actually stopped...
        assert!(old_finished.load(Ordering::Relaxed));
        assert_eq!(finished.len(), 2);

        let trigger = finished
            .iter()
            .map(|executor| {
                (&**executor as &dyn Any)
                    .downcast_ref::<CountingExecutor>()
                    .unwrap()
            })
            .find(|executor| executor.id == trigger_id)
            .expect("trigger executor should be among the finished ones");

        // ...and the executor returned after the final stop is a genuinely
        // fresh instance (its own counter), not the same one continuing on.
        assert!(!Arc::ptr_eq(&old_iterations, &trigger.iterations));
        assert!(trigger.finished.load(Ordering::Relaxed));

        assert!(finished.iter().any(|executor| {
            (&**executor as &dyn Any)
                .downcast_ref::<CountingExecutor>()
                .unwrap()
                .id
                == other_id
        }));
    }
}
