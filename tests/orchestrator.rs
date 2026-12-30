//! Switching algorithms: one at a time, whatever each is at.

use aurorus::{
    Algorithm, AlgorithmState, Captain, Next, Orchestrator, OrchestratorStatus, Runner,
    RwLockTopic, Selection, Subscription, Ticker, Turn, selection_topic, status_topic,
};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::thread::sleep;
use std::time::{Duration, Instant};

const MS: Duration = Duration::from_millis(1);
const STALE: Duration = Duration::from_millis(200);
const SAFE: u32 = 0;
/// The id the test writes topics with.
const TEST: u16 = 60_000;

/// What the test and the algorithms share.
#[derive(Default)]
struct Seen {
    running: AtomicUsize,
    most_at_once: AtomicUsize,
    /// Lets [`How::Hangs`] go.
    release: AtomicBool,
    log: Mutex<Vec<String>>,
}

impl Seen {
    fn note(&self, what: impl Into<String>) {
        self.log.lock().unwrap().push(what.into());
    }

    fn has(&self, what: &str) -> bool {
        self.log.lock().unwrap().iter().any(|seen| seen == what)
    }
}

/// How an algorithm spends its time.
#[derive(Clone, Copy, PartialEq)]
enum How {
    /// Computes without a pause, publishing every now and then.
    AlwaysBusy,
    /// Waits, forever if need be, for "input".
    Waits,
    /// Publishes at a set rate, too slow for any switch to wait for.
    Paced,
    /// Publishes once, then doesn't look at its turn until released.
    Hangs,
    /// Publishes once and goes on, silently.
    GoesSilent,
    Finishes,
    Panics,
    PreparesLong,
}

struct Probe {
    command: u32,
    how: How,
    seen: Arc<Seen>,
    input: Option<Subscription<u32>>,
}

impl Probe {
    fn new(command: u32, how: How, seen: &Arc<Seen>) -> Self {
        Self {
            command,
            how,
            seen: seen.clone(),
            input: None,
        }
    }
}

impl Algorithm<u32> for Probe {
    fn name(&self) -> String {
        format!("p{}", self.command)
    }

    fn prepare(&mut self, id: u16, captain: &Captain) {
        self.input = captain.try_subscribe("input", id);
        if self.how == How::PreparesLong {
            // Being selected doesn't cut it short.
            let next = self.input.as_mut().unwrap().next(100 * MS);
            assert_eq!(next, Next::Timeout);
        }
        self.seen.note(format!("{} prepared", self.name()));
    }

    fn standby(&mut self, _: &Captain) {
        let name = self.name();
        self.seen.note(format!("{name} stands by"));
        if self.how == How::Waits {
            while let Next::New(input) = self.input.as_mut().unwrap().next(Duration::MAX) {
                self.seen.note(format!("{name} kept {}", input.value));
            }
        }
    }

    fn run(&mut self, turn: &Turn<u32>, _: &Captain) {
        let now = self.seen.running.fetch_add(1, SeqCst) + 1;
        self.seen.most_at_once.fetch_max(now, SeqCst);
        match self.how {
            How::AlwaysBusy | How::PreparesLong => {
                while turn.is_active() {
                    let started = Instant::now();
                    while turn.is_active() && started.elapsed() < 5 * MS {
                        std::hint::spin_loop();
                    }
                    turn.publish(self.command);
                }
                assert!(!turn.publish(999), "published after its turn");
            }
            How::Waits => {
                turn.publish(self.command);
                while let Next::New(input) = self.input.as_mut().unwrap().next(Duration::MAX) {
                    turn.publish(self.command + input.value);
                }
            }
            How::Paced => {
                let mut ticker = Ticker::from_interval(Duration::from_secs(5));
                turn.publish(self.command);
                while turn.wait(&mut ticker) {
                    turn.publish(self.command);
                }
            }
            How::Hangs => {
                turn.publish(self.command);
                while !self.seen.release.load(SeqCst) {
                    sleep(MS);
                }
                assert!(turn.is_active() || !turn.publish(999));
            }
            How::GoesSilent => {
                turn.publish(self.command);
                while turn.is_active() {
                    sleep(MS);
                }
            }
            How::Finishes => {
                turn.publish(self.command);
            }
            How::Panics => panic!("on purpose"),
        }
        self.seen.running.fetch_sub(1, SeqCst);
        self.seen.note(format!("{} left", self.name()));
    }

    fn fresh(&self) -> Box<dyn Algorithm<u32>> {
        Box::new(Self::new(self.command, self.how, &self.seen))
    }
}

struct Rig {
    runner: Runner,
    seen: Arc<Seen>,
    selection: Arc<RwLockTopic<Selection>>,
    status: Arc<RwLockTopic<OrchestratorStatus>>,
    output: Arc<RwLockTopic<u32>>,
    input: Arc<RwLockTopic<u32>>,
}

/// Algorithms called p1, p2, ... commanding 1, 2, ..., each spending its time as told.
fn rig(first: Option<&str>, how: &[How]) -> Rig {
    let seen = Arc::new(Seen::default());
    let mut orchestrator = Orchestrator::new("control", "output", SAFE, STALE);
    if let Some(first) = first {
        orchestrator = orchestrator.selected(first);
    }
    for (i, &how) in how.iter().enumerate() {
        orchestrator = orchestrator.with(Probe::new(i as u32 + 1, how, &seen).boxed());
    }
    let mut runner = Runner::new();
    runner.register_topic("input", || 0u32);
    orchestrator.add_to(&mut runner);
    runner.run_all();
    let selection = runner.topic::<Selection>(&selection_topic("control"));
    selection.set_writer(TEST).unwrap();
    let input = runner.topic::<u32>("input");
    input.set_writer(TEST).unwrap();
    Rig {
        selection,
        status: runner.topic(&status_topic("control")),
        output: runner.topic("output"),
        input,
        runner,
        seen,
    }
}

impl Rig {
    fn select(&self, name: Option<&str>) {
        let selection = name.map(str::to_string);
        self.selection.write(TEST, selection).unwrap();
    }

    fn status(&self) -> OrchestratorStatus {
        self.status.read().into_value()
    }

    fn state(&self, algorithm: usize) -> AlgorithmState {
        // Empty until the orchestrator's first status.
        let algorithms = self.status().algorithms;
        algorithms
            .get(algorithm - 1)
            .map(|a| a.state)
            .unwrap_or_default()
    }

    fn output(&self) -> u32 {
        self.output.read().into_value()
    }

    #[track_caller]
    fn eventually(&self, what: &str, holds: impl Fn(&Self) -> bool) {
        let started = Instant::now();
        while !holds(self) {
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "never: {what}; {:?}, {:?}",
                self.status(),
                self.seen.log.lock().unwrap()
            );
            sleep(MS);
        }
    }

    fn end(mut self) -> Arc<Seen> {
        self.seen.release.store(true, SeqCst);
        self.runner.stop();
        self.runner.join_all();
        assert_eq!(self.output(), SAFE, "the last command isn't the safe one");
        self.seen
    }
}

#[test]
fn everyone_is_prepared_and_only_the_selected_one_computes() {
    let rig = rig(None, &[How::AlwaysBusy, How::AlwaysBusy]);
    rig.eventually("both ready", |rig| {
        rig.state(1) == AlgorithmState::Standby && rig.state(2) == AlgorithmState::Standby
    });
    assert_eq!((rig.output(), rig.status().safe), (SAFE, true));
    rig.select(Some("p2"));
    rig.eventually("p2 commands", |rig| rig.output() == 2);
    rig.eventually("told so", |rig| {
        !rig.status().safe && rig.state(2) == AlgorithmState::Running
    });
    assert_eq!(rig.state(1), AlgorithmState::Standby);
    rig.select(None);
    rig.eventually("nobody commands", |rig| rig.output() == SAFE);
    rig.end();
}

#[test]
fn an_algorithm_at_a_set_rate_leaves_between_two_ticks() {
    let rig = rig(Some("p1"), &[How::Paced, How::Waits]);
    rig.eventually("p1 commands", |rig| rig.output() == 1);
    rig.select(Some("p2"));
    // It isn't given up on after `leave_within`: it left.
    rig.eventually("p1 left", |rig| rig.seen.has("p1 left"));
    rig.eventually("p2 commands", |rig| rig.output() == 2);
    assert_eq!(rig.state(1), AlgorithmState::Standby);
    rig.end();
}

#[test]
fn switching_back_and_forth_never_runs_two_at_once() {
    let rig = rig(Some("p1"), &[How::AlwaysBusy, How::Waits, How::AlwaysBusy]);
    for round in 0..150 {
        let next = [2, 3, 1][round % 3];
        rig.select(Some(&format!("p{next}")));
        // Sometimes before it even started, sometimes well into it.
        if round % 4 == 0 {
            sleep(MS * (round % 7) as u32);
        } else {
            rig.eventually("the new one commands", |rig| rig.output() == next);
        }
    }
    rig.select(Some("p1"));
    rig.eventually("p1 commands", |rig| rig.output() == 1);
    rig.eventually("the switch is timed", |rig| {
        let switch = rig.status().last_switch.unwrap();
        switch.left_after_us.is_some() && switch.first_command_after_us.is_some()
    });
    assert_eq!(rig.end().most_at_once.load(SeqCst), 1);
}

#[test]
fn one_that_hangs_is_replaced_and_what_it_says_later_ignored() {
    let rig = rig(Some("p1"), &[How::Hangs, How::AlwaysBusy]);
    rig.eventually("p1 commands", |rig| rig.output() == 1);
    rig.select(Some("p2"));
    rig.eventually("p2 commands", |rig| rig.output() == 2);
    rig.eventually("p1 is found stuck", |rig| {
        rig.state(1) == AlgorithmState::Stuck
    });
    let switch = rig.status().last_switch.unwrap();
    assert_eq!(switch.left_after_us, None);
    assert!(switch.first_command_after_us.unwrap() >= 50_000);

    // Back to it, while it still hangs in its old turn: nothing to rely on.
    rig.select(Some("p1"));
    rig.eventually("p2 left", |rig| rig.seen.has("p2 left"));
    rig.eventually("the safe command", |rig| rig.output() == SAFE);
    // Once it lets go, it gets its new turn; its old one's command is lost.
    rig.seen.release.store(true, SeqCst);
    rig.eventually("p1 commanded in its new turn", |rig| {
        let switch = rig.status().last_switch.unwrap();
        switch.to.as_deref() == Some("p1") && switch.first_command_after_us.is_some()
    });
    rig.end();
}

#[test]
fn going_silent_finishing_and_crashing_all_end_in_the_safe_command() {
    let rig = rig(
        Some("p1"),
        &[How::GoesSilent, How::Finishes, How::Panics, How::AlwaysBusy],
    );
    rig.eventually("p1 commands", |rig| rig.output() == 1);
    rig.eventually("p1's command is stale", |rig| rig.output() == SAFE);
    assert_eq!(rig.state(1), AlgorithmState::Running);

    rig.select(Some("p2"));
    rig.eventually("p2 finished", |rig| {
        rig.state(2) == AlgorithmState::Finished && rig.output() == SAFE
    });
    rig.select(Some("p3"));
    rig.eventually("p3 crashed", |rig| rig.state(3) == AlgorithmState::Crashed);
    rig.eventually("safe", |rig| rig.output() == SAFE);

    rig.select(Some("p4"));
    rig.eventually("p4 commands", |rig| rig.output() == 4);
    // A name nobody has is like none.
    rig.select(Some("p5"));
    rig.eventually("safe again", |rig| rig.output() == SAFE);
    assert_eq!(rig.status().selected.as_deref(), Some("p5"));
    assert_eq!(rig.status().active, None);
    rig.end();
}

#[test]
fn standing_by_it_keeps_up_and_a_turn_ends_its_waiting() {
    let rig = rig(None, &[How::Waits]);
    rig.eventually("it stands by", |rig| rig.seen.has("p1 stands by"));
    rig.input.write(TEST, 10).unwrap();
    rig.eventually("it kept the input", |rig| rig.seen.has("p1 kept 10"));
    rig.select(Some("p1"));
    rig.eventually("it commands", |rig| rig.output() == 1);
    rig.input.write(TEST, 20).unwrap();
    rig.eventually("it reacts", |rig| rig.output() == 21);
    // Stopped while it waits forever.
    let started = Instant::now();
    rig.end();
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn being_selected_does_not_cut_preparing_short() {
    let rig = rig(Some("p1"), &[How::PreparesLong]);
    rig.eventually("it commands", |rig| rig.output() == 1);
    assert!(rig.end().has("p1 prepared"));
}

#[test]
fn a_restart_brings_everyone_back() {
    let seen = Arc::new(Seen::default());
    let mut runner = Runner::new();
    Orchestrator::new("control", "output", SAFE, STALE)
        .with(Probe::new(1, How::AlwaysBusy, &seen).boxed())
        .selected("p1")
        .add_to(&mut runner);
    let stop = runner.stop_handle();
    /// Restarts once it saw a command, and stops once it saw another.
    struct Judge(u16, Arc<AtomicUsize>, aurorus::StopHandle);
    impl aurorus::Executor for Judge {
        fn init(&mut self, id: u16) {
            self.0 = id;
        }
        fn run(&mut self, captain: &Captain) {
            let mut output = captain.subscribe::<u32>("output", self.0);
            while let Next::New(command) = output.next(Duration::from_secs(10)) {
                if command.value == 1 {
                    match self.1.fetch_add(1, SeqCst) {
                        0 => captain.request_restart(),
                        _ => self.2.stop(),
                    }
                    return;
                }
            }
        }
        fn name(&self) -> String {
            "Judge".to_string()
        }
        fn fresh(&self) -> Box<dyn aurorus::Executor> {
            Box::new(Judge(0, self.1.clone(), self.2.clone()))
        }
    }
    let commands = Arc::new(AtomicUsize::new(0));
    runner.add_executor(Box::new(Judge(0, commands.clone(), stop)));
    runner.run_until_stopped();
    assert_eq!(commands.load(SeqCst), 2);
}

#[test]
#[should_panic(expected = "two algorithms are called")]
fn two_algorithms_of_one_name_are_refused() {
    let seen = Arc::default();
    let _ = Orchestrator::new("control", "output", SAFE, STALE)
        .with(Probe::new(1, How::Waits, &seen).boxed())
        .with(Probe::new(1, How::Hangs, &seen).boxed());
}
