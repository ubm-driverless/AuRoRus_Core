//! An [`Algorithm`] is one of several interchangeable ways to compute the same
//! kind of command. All of them are prepared and ready, but only the one an
//! [`crate::Orchestrator`] gives the [`Turn`] to computes.

use crate::attention::{Attention, NO_TURN};
use crate::captain::Captain;
use crate::executor::Executor;
use crate::orchestrator::{command_topic, report_topic};
use crate::rate::Ticker;
use crate::topic::RwLockTopic;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// What an [`Algorithm`] computes: anything a topic can hold.
pub trait Command: Clone + Send + Sync + Serialize + DeserializeOwned + 'static {}

impl<C: Clone + Send + Sync + Serialize + DeserializeOwned + 'static> Command for C {}

/// One way to compute commands of type `C`, on a thread of its own.
///
/// Its life: [`prepare`](Self::prepare) once, then [`standby`](Self::standby)
/// and [`run`](Self::run) in turn, as it is selected and deselected. What is in
/// `self` lasts from one to the next.
///
/// How it spends its time is its own business: there is no step the framework
/// calls. `run` is a loop like an [`Executor`]'s, that may compute without ever
/// pausing, wait for topics, or both. All it owes is to return soon after its
/// turn ends - **a thread can't be interrupted from outside**, so until it
/// returns, the next algorithm waits (see [`crate::Orchestrator::leave_within`]).
/// Waiting on a [`crate::Subscription`] made with its own id, or with
/// [`Turn::wait`], ends by itself; a
/// long computation has to look at [`Turn::is_active`] now and then, which
/// costs next to nothing.
///
/// While switching away from one that is stuck, two may run at once for a
/// while: algorithms must not share anything they change.
pub trait Algorithm<C: Command>: Send {
    /// What it is selected by: different from every other algorithm's of the
    /// same orchestrator.
    fn name(&self) -> String;

    /// Claims whatever topics it writes besides its commands, as
    /// [`Executor::claim_writing_topics`] does.
    fn claim_writing_topics(&mut self, _executor_id: u16, _captain: &Captain) {}

    /// Gets ready, once: subscribes to topics as `executor_id`, loads and
    /// allocates whatever takes long. Every algorithm does so at the start,
    /// each on its own thread, selected or not.
    fn prepare(&mut self, _executor_id: u16, _captain: &Captain) {}

    /// Called whenever its turn doesn't come yet: keeps up to date what would
    /// take long to make once selected. Either returns - then nothing happens
    /// until it is selected - or loops on a subscription, whose
    /// [`next`](crate::Subscription::next) says [`crate::Next::Stopped`] the
    /// moment it is.
    fn standby(&mut self, _captain: &Captain) {}

    /// Computes, from being selected until [`Turn::is_active`] says no more.
    ///
    /// What it left in `self` last time may be old by now: start by resetting
    /// what depends on it. Returning earlier means having finished: the safe
    /// command takes over until something else is selected.
    fn run(&mut self, turn: &Turn<C>, captain: &Captain);

    /// A brand-new instance, as [`Executor::fresh`].
    fn fresh(&self) -> Box<dyn Algorithm<C>>;

    /// This algorithm in the form [`crate::Orchestrator::with`] takes.
    fn boxed(self) -> Box<dyn Algorithm<C>>
    where
        Self: Sized + 'static,
    {
        Box::new(self)
    }
}

/// A command, and the turn it was computed in: what an algorithm's own command
/// topic holds (see [`command_topic`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Proposal<C> {
    /// The [`Turn::number`] it was computed in, 0 for the seed.
    pub turn: u64,
    /// The command itself.
    pub command: C,
}

/// The right to command, from being selected to being deselected.
///
/// Every turn has its own number, so one left over from an earlier turn of the
/// same algorithm stays worthless. Can be cloned and given to threads the
/// algorithm starts itself, as long as it ends them before returning.
pub struct Turn<C> {
    number: u64,
    executor_id: u16,
    attention: Arc<Attention>,
    commands: Arc<RwLockTopic<Proposal<C>>>,
}

impl<C> Clone for Turn<C> {
    fn clone(&self) -> Self {
        Self {
            number: self.number,
            executor_id: self.executor_id,
            attention: self.attention.clone(),
            commands: self.commands.clone(),
        }
    }
}

impl<C> Turn<C> {
    /// Whether it still lasts. Two atomic reads: cheap enough for every
    /// iteration of a solver.
    pub fn is_active(&self) -> bool {
        self.attention.is_running() && self.attention.granted() == self.number
    }

    /// Waits for `ticker`'s next tick, for an algorithm that computes at a set
    /// rate - but not beyond the end of the turn. Returns whether it still lasts.
    pub fn wait(&self, ticker: &mut Ticker) -> bool {
        let timeout = ticker.advance().saturating_duration_since(Instant::now());
        self.attention
            .wait_until(timeout, || (!self.is_active()).then_some(()))
            .is_none()
    }

    /// Counts up with every turn anybody gets.
    pub fn number(&self) -> u64 {
        self.number
    }
}

impl<C: Command> Turn<C> {
    /// Publishes a command, as often as there is a better one. Returns whether
    /// it was let through: not once the turn is over.
    pub fn publish(&self, command: C) -> bool {
        if !self.is_active() {
            return false;
        }
        let turn = self.number;
        self.commands
            .write(self.executor_id, Proposal { turn, command })
            .expect("lost writer authorization for an algorithm's command topic");
        true
    }
}

/// What an algorithm is at.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AlgorithmState {
    /// Still in [`Algorithm::prepare`]. Selected already, it starts right after.
    #[default]
    Preparing,
    /// Ready, not selected.
    Standby,
    /// In [`Algorithm::run`].
    Running,
    /// Returned from [`Algorithm::run`] though its turn lasts. To run it again,
    /// select something else, or nothing, in between.
    Finished,
    /// Panicked. It doesn't run again before a restart.
    Crashed,
    /// Hasn't returned from [`Algorithm::run`] within
    /// [`crate::Orchestrator::leave_within`] of its turn's end.
    Stuck,
}

/// What an algorithm says of itself (see [`report_topic`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlgorithmReport {
    /// Never [`AlgorithmState::Stuck`]: that is for the orchestrator to tell.
    pub state: AlgorithmState,
    /// The turn it runs in or finished, 0 for none.
    pub turn: u64,
}

/// Runs one [`Algorithm`] as an [`Executor`].
pub(crate) struct AlgorithmExecutor<C: Command> {
    id: u16,
    /// The orchestrator's name, which its topics start with.
    orchestrator: String,
    /// Seeds the command topic.
    safe: C,
    algorithm: Box<dyn Algorithm<C>>,
}

impl<C: Command> AlgorithmExecutor<C> {
    pub(crate) fn new(orchestrator: String, safe: C, algorithm: Box<dyn Algorithm<C>>) -> Self {
        Self {
            id: 0,
            orchestrator,
            safe,
            algorithm,
        }
    }
}

/// Calls `f`; `false` if it panicked - which the panic hook has reported by now.
fn survives(f: impl FnOnce()) -> bool {
    // An algorithm that panicked is never called again: nobody gets to see
    // what it left half done.
    catch_unwind(AssertUnwindSafe(f)).is_ok()
}

impl<C: Command> Executor for AlgorithmExecutor<C> {
    fn init(&mut self, id: u16) {
        self.id = id;
    }

    fn claim_writing_topics(&mut self, captain: &Captain) {
        let name = self.algorithm.name();
        captain.claim_writer(&command_topic(&self.orchestrator, &name), self.id, || {
            Proposal {
                turn: NO_TURN,
                command: self.safe.clone(),
            }
        });
        captain.claim_writer(
            &report_topic(&self.orchestrator, &name),
            self.id,
            AlgorithmReport::default,
        );
        self.algorithm.claim_writing_topics(self.id, captain);
    }

    fn run(&mut self, captain: &Captain) {
        let name = self.algorithm.name();
        let commands = captain.topic::<Proposal<C>>(&command_topic(&self.orchestrator, &name));
        let reports = captain.topic::<AlgorithmReport>(&report_topic(&self.orchestrator, &name));
        let report = |state, turn| {
            reports
                .write(self.id, AlgorithmReport { state, turn })
                .expect("lost writer authorization for an algorithm's report topic");
        };
        let attention = captain.attention(self.id);
        let algorithm = &mut self.algorithm;

        // Selected or not, preparing goes on to its end.
        attention.heed_no_turns();
        let mut sound = survives(|| algorithm.prepare(self.id, captain));

        while sound && attention.is_running() {
            let number = attention.granted();
            if !attention.serve(number) {
                continue;
            }
            if number == NO_TURN {
                report(AlgorithmState::Standby, NO_TURN);
                sound = survives(|| algorithm.standby(captain));
            } else {
                report(AlgorithmState::Running, number);
                let turn = Turn {
                    number,
                    executor_id: self.id,
                    attention: attention.clone(),
                    commands: commands.clone(),
                };
                sound = survives(|| algorithm.run(&turn, captain));
                // From here on it has left, for the orchestrator.
                attention.heed_no_turns();
                if sound && turn.is_active() {
                    report(AlgorithmState::Finished, number);
                }
            }
            if sound {
                attention.wait_until(Duration::MAX, || {
                    (!attention.is_running() || attention.granted() != number).then_some(())
                });
            }
        }
        attention.heed_no_turns();
        if !sound {
            report(AlgorithmState::Crashed, NO_TURN);
        }
    }

    fn name(&self) -> String {
        format!("{}/{}", self.orchestrator, self.algorithm.name())
    }

    fn fresh(&self) -> Box<dyn Executor> {
        Box::new(Self::new(
            self.orchestrator.clone(),
            self.safe.clone(),
            self.algorithm.fresh(),
        ))
    }
}
