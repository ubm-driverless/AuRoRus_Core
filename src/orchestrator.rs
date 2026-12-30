//! An [`Orchestrator`] owns several interchangeable [`Algorithm`]s, lets the
//! selected one compute, and is the only writer of the command that counts.
//!
//! For an orchestrator called `control`, besides its output topic:
//!
//! | Topic | Type | Written by |
//! |---|---|---|
//! | `control/selection` ([`selection_topic`]) | [`Selection`] | whoever decides |
//! | `control/status` ([`status_topic`]) | [`OrchestratorStatus`] | the orchestrator |
//! | `control/command/<algorithm>` ([`command_topic`]) | [`Proposal`] | the algorithm |
//! | `control/report/<algorithm>` ([`report_topic`]) | [`AlgorithmReport`] | the algorithm |

use crate::algorithm::{
    Algorithm, AlgorithmExecutor, AlgorithmReport, AlgorithmState, Command, Proposal,
};
use crate::attention::{Attention, NO_TURN};
use crate::captain::Captain;
use crate::executor::Executor;
use crate::runner::Runner;
use crate::subscription::{Awaited, Subscription, wait_any};
use crate::topic::RwLockTopic;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The name of the algorithm to run, or `None` for none.
pub type Selection = Option<String>;

/// Where the orchestrator called `orchestrator` reads its [`Selection`]. One
/// executor may claim it with [`Captain::claim_writer`]; it should be one that
/// stays for as long as the orchestrator does.
pub fn selection_topic(orchestrator: &str) -> String {
    format!("{orchestrator}/selection")
}

/// Where the orchestrator called `orchestrator` publishes its
/// [`OrchestratorStatus`], whenever it changes.
pub fn status_topic(orchestrator: &str) -> String {
    format!("{orchestrator}/status")
}

/// Where `algorithm` publishes its commands, as [`Proposal`]s.
pub fn command_topic(orchestrator: &str, algorithm: &str) -> String {
    format!("{orchestrator}/command/{algorithm}")
}

/// Where `algorithm` publishes its [`AlgorithmReport`].
pub fn report_topic(orchestrator: &str, algorithm: &str) -> String {
    format!("{orchestrator}/report/{algorithm}")
}

/// One algorithm, as its orchestrator sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlgorithmStatus {
    /// What it is selected by.
    pub name: String,
    /// What it is at.
    pub state: AlgorithmState,
}

/// How long the last switch took. The times are from when the orchestrator
/// learned of the new selection.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Switch {
    /// Who was selected before, if anybody.
    pub from: Option<String>,
    /// Who is selected since, if anybody.
    pub to: Option<String>,
    /// Until the old algorithm left. `None` if it hasn't, or there was none.
    pub left_after_us: Option<u64>,
    /// Until the new one's first command. `None` if there is none so far.
    pub first_command_after_us: Option<u64>,
}

/// What an [`Orchestrator`] is at.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrchestratorStatus {
    /// What was asked for, whether there is such an algorithm or not.
    pub selected: Selection,
    /// Whose turn it is. `None` while the previous one is still leaving.
    pub active: Option<String>,
    /// Whether the output is the safe command, rather than an algorithm's.
    pub safe: bool,
    /// Every algorithm, in the order they were added.
    pub algorithms: Vec<AlgorithmStatus>,
    /// The latest change of who is selected, `None` before the first.
    pub last_switch: Option<Switch>,
}

/// Several [`Algorithm`]s computing the same kind of command `C`, one at a time.
///
/// It forwards the commands of the one [selected](selection_topic) to the
/// output topic. The **safe command** takes over whenever there is nothing to
/// forward: nothing (or something unknown) is selected, the selected algorithm
/// finished or crashed, or its last command is older than `stale_after`. It is
/// repeated every `stale_after`, and written once more at the very end.
///
/// To switch, it takes the turn from the old algorithm, waits for it to leave
/// [`Algorithm::run`], and gives the turn to the new one. The old one's last
/// command holds meanwhile, until it's stale. If the old one hasn't left
/// [in time](Self::leave_within) it is reported [`AlgorithmState::Stuck`], and
/// the new one starts regardless: what the old one still publishes is ignored.
///
/// ```no_run
/// # use aurorus::{Algorithm, Captain, Orchestrator, Runner, Turn};
/// # use std::time::Duration;
/// # struct Zero;
/// # impl Algorithm<f64> for Zero {
/// #     fn name(&self) -> String { "zero".into() }
/// #     fn run(&mut self, turn: &Turn<f64>, _: &Captain) { turn.publish(0.0); }
/// #     fn fresh(&self) -> Box<dyn Algorithm<f64>> { Box::new(Zero) }
/// # }
/// # let mut runner = Runner::new();
/// Orchestrator::new("control", "motor_command", 0.0, Duration::from_millis(100))
///     .with(Zero.boxed())
///     .selected("zero")
///     .add_to(&mut runner);
/// ```
pub struct Orchestrator<C: Command> {
    settings: Settings<C>,
    algorithms: Vec<Box<dyn Algorithm<C>>>,
}

#[derive(Clone)]
struct Settings<C> {
    name: String,
    output: String,
    safe: C,
    stale_after: Duration,
    leave_within: Duration,
    selected: Selection,
}

impl<C: Command> Orchestrator<C> {
    /// How long an algorithm has to leave, unless told otherwise.
    pub const DEFAULT_LEAVE_WITHIN: Duration = Duration::from_millis(50);

    /// An orchestrator called `name`, writing the topic `output`. `safe` is the
    /// command for when there is no other, and `stale_after` how long one of an
    /// algorithm's may be relied on: longer than it ever takes between two.
    ///
    /// # Panics
    ///
    /// Panics if `stale_after` is zero.
    pub fn new(
        name: impl Into<String>,
        output: impl Into<String>,
        safe: C,
        stale_after: Duration,
    ) -> Self {
        assert!(
            !stale_after.is_zero(),
            "Orchestrator: stale_after must be positive"
        );
        Self {
            settings: Settings {
                name: name.into(),
                output: output.into(),
                safe,
                stale_after,
                leave_within: Self::DEFAULT_LEAVE_WITHIN,
                selected: None,
            },
            algorithms: Vec::new(),
        }
    }

    /// Adds an algorithm.
    ///
    /// # Panics
    ///
    /// Panics if there is one of that name already.
    pub fn with(mut self, algorithm: Box<dyn Algorithm<C>>) -> Self {
        let name = algorithm.name();
        assert!(
            self.algorithms.iter().all(|other| other.name() != name),
            "Orchestrator: two algorithms are called {name:?}"
        );
        self.algorithms.push(algorithm);
        self
    }

    /// What runs until somebody writes the selection topic. Nothing, by default.
    pub fn selected(mut self, algorithm: impl Into<String>) -> Self {
        self.settings.selected = Some(algorithm.into());
        self
    }

    /// How long the next algorithm waits for the previous one to leave:
    /// [`Self::DEFAULT_LEAVE_WITHIN`] by default.
    pub fn leave_within(mut self, limit: Duration) -> Self {
        self.settings.leave_within = limit;
        self
    }

    /// The executors it consists of: itself and one for each algorithm. To be
    /// started together, e.g. with [`Captain::spawn_group`].
    pub fn into_executors(self) -> Vec<Box<dyn Executor>> {
        let Self {
            settings,
            algorithms,
        } = self;
        let mut executors = vec![
            OrchestratorExecutor {
                id: 0,
                algorithms: algorithms.iter().map(|a| a.name()).collect(),
                settings: settings.clone(),
            }
            .boxed(),
        ];
        executors.extend(algorithms.into_iter().map(|algorithm| {
            AlgorithmExecutor::new(settings.name.clone(), settings.safe.clone(), algorithm).boxed()
        }));
        executors
    }

    /// Adds every one of [`Self::into_executors`] to `runner`.
    pub fn add_to(self, runner: &mut Runner) {
        for executor in self.into_executors() {
            runner.add_executor(executor);
        }
    }
}

struct OrchestratorExecutor<C> {
    id: u16,
    settings: Settings<C>,
    /// The algorithms' names.
    algorithms: Vec<String>,
}

/// What the orchestrator holds of one algorithm.
struct Seat<C> {
    name: String,
    attention: Arc<Attention>,
    reports: Subscription<AlgorithmReport>,
    report: AlgorithmReport,
    commands: Subscription<Proposal<C>>,
    /// The turn it was given up on in.
    stuck_in: Option<u64>,
}

impl<C> Seat<C> {
    fn is_serving(&self, turn: u64) -> bool {
        self.attention.serving() == turn
    }

    fn state(&self) -> AlgorithmState {
        match self.stuck_in {
            Some(turn) if self.is_serving(turn) => AlgorithmState::Stuck,
            _ => self.report.state,
        }
    }

    /// Whether nothing more is to be expected of it in `turn`.
    fn is_over(&self, turn: u64) -> bool {
        match self.report.state {
            AlgorithmState::Crashed => true,
            AlgorithmState::Finished => self.report.turn == turn,
            _ => false,
        }
    }
}

/// The output topic, and how long what was written last may be relied on.
struct Output<C> {
    id: u16,
    topic: Arc<RwLockTopic<C>>,
    safe_command: C,
    stale_after: Duration,
    is_safe: bool,
    good_from: Instant,
}

impl<C: Command> Output<C> {
    fn write(&mut self, command: C) {
        self.topic
            .write(self.id, command)
            .expect("lost writer authorization for the orchestrator's output topic");
    }

    fn forward(&mut self, command: C, written_at: Instant) {
        self.write(command);
        self.is_safe = false;
        self.good_from = written_at;
    }

    fn be_safe(&mut self) {
        self.write(self.safe_command.clone());
        self.is_safe = true;
        self.good_from = Instant::now();
    }

    /// How long until it's stale.
    fn lasts_for(&self) -> Duration {
        self.stale_after.saturating_sub(self.good_from.elapsed())
    }
}

/// One algorithm's turn.
#[derive(Clone, Copy)]
struct Term {
    /// Its index.
    seat: usize,
    turn: u64,
}

/// An orchestrator at work: what [`OrchestratorExecutor::run`] goes through,
/// over and over.
struct Office<C: Command> {
    seats: Vec<Seat<C>>,
    leave_within: Duration,
    output: Output<C>,
    selections: Subscription<Selection>,
    selected: Selection,
    /// Whom the selection means, if anybody.
    wanted: Option<usize>,
    active: Option<Term>,
    /// Who is still to leave, and since when.
    leaving: Option<(Term, Instant)>,
    last_turn: u64,
    last_switch: Option<(Switch, Instant)>,
}

impl<C: Command> Office<C> {
    /// Takes in what the others published.
    fn listen(&mut self) {
        for seat in &mut self.seats {
            if let Some(report) = seat.reports.take() {
                seat.report = report.into_value();
            }
        }
        if let Some(selection) = self.selections.take() {
            self.selected = selection.into_value();
        }
    }

    /// Takes the turn from whoever isn't wanted any more.
    fn dismiss(&mut self) {
        let wanted = self
            .selected
            .as_ref()
            .and_then(|name| self.seats.iter().position(|seat| seat.name == *name));
        if wanted == self.wanted {
            return;
        }
        let now = Instant::now();
        let name = |seat: usize| self.seats[seat].name.clone();
        let switch = Switch {
            from: self.wanted.map(name),
            to: wanted.map(name),
            ..Switch::default()
        };
        self.last_switch = Some((switch, now));
        self.wanted = wanted;
        if let Some(old) = self.active.take() {
            self.seats[old.seat].attention.grant(NO_TURN);
            self.leaving = Some((old, now));
        }
    }

    /// Gives the turn to whoever is wanted, once nobody is in the way.
    fn appoint(&mut self) {
        if let Some((old, since)) = self.leaving {
            let seat = &mut self.seats[old.seat];
            if !seat.is_serving(old.turn) {
                if let Some((switch, _)) = &mut self.last_switch {
                    switch.left_after_us = Some(since.elapsed().as_micros() as u64);
                }
            } else if since.elapsed() >= self.leave_within {
                seat.stuck_in = Some(old.turn);
            } else {
                return;
            }
            self.leaving = None;
        }
        if let (None, Some(seat)) = (self.active, self.wanted) {
            self.last_turn += 1;
            let turn = self.last_turn;
            self.seats[seat].attention.grant(turn);
            self.active = Some(Term { seat, turn });
        }
    }

    /// Passes on the active algorithm's command, or the safe one.
    fn command(&mut self) {
        if let Some(Term { seat, turn }) = self.active
            && let Some(proposal) = self.seats[seat].commands.take()
            && proposal.turn == turn
            && let Some(written_at) = proposal.meta.written_at
            && written_at.elapsed() < self.output.stale_after
        {
            self.output
                .forward(proposal.into_value().command, written_at);
            if let Some((switch, since)) = &mut self.last_switch {
                let after = written_at.saturating_duration_since(*since);
                switch
                    .first_command_after_us
                    .get_or_insert(after.as_micros() as u64);
            }
        }
        let nobody_will = self.wanted.is_none()
            || self
                .active
                .is_some_and(|active| self.seats[active.seat].is_over(active.turn));
        if self.output.lasts_for().is_zero() || (nobody_will && !self.output.is_safe) {
            self.output.be_safe();
        }
    }

    fn status(&self) -> OrchestratorStatus {
        OrchestratorStatus {
            selected: self.selected.clone(),
            active: self
                .active
                .map(|active| self.seats[active.seat].name.clone()),
            safe: self.output.is_safe,
            algorithms: self
                .seats
                .iter()
                .map(|seat| AlgorithmStatus {
                    name: seat.name.clone(),
                    state: seat.state(),
                })
                .collect(),
            last_switch: self.last_switch.as_ref().map(|(switch, _)| switch.clone()),
        }
    }

    /// Until something was published, or it's time for something.
    fn wait(&self) {
        let mut timeout = self.output.lasts_for();
        if let Some((_, since)) = self.leaving {
            timeout = timeout.min(self.leave_within.saturating_sub(since.elapsed()));
        }
        let mut sources: Vec<&dyn Awaited> = vec![&self.selections];
        sources.extend(self.seats.iter().map(|seat| &seat.reports as &dyn Awaited));
        if let Some(active) = self.active {
            sources.push(&self.seats[active.seat].commands);
        }
        wait_any(&sources, timeout);
    }
}

impl<C: Command> OrchestratorExecutor<C> {
    fn seat(&self, captain: &Captain, algorithm: &str) -> Seat<C> {
        let reports = report_topic(&self.settings.name, algorithm);
        let id = captain
            .topic::<AlgorithmReport>(&reports)
            .writer()
            .expect("an algorithm claims its report topic before anybody runs");
        Seat {
            name: algorithm.to_string(),
            attention: captain.attention(id),
            reports: captain.subscribe(&reports, self.id),
            report: AlgorithmReport::default(),
            commands: captain.subscribe(&command_topic(&self.settings.name, algorithm), self.id),
            stuck_in: None,
        }
    }

    fn office(&self, captain: &Captain) -> Office<C> {
        let settings = &self.settings;
        let mut selections =
            captain.subscribe::<Selection>(&selection_topic(&settings.name), self.id);
        let first = selections.latest();
        let nobody_chose = first.is_seed() && first.value.is_none();
        Office {
            seats: self
                .algorithms
                .iter()
                .map(|algorithm| self.seat(captain, algorithm))
                .collect(),
            leave_within: settings.leave_within,
            output: Output {
                id: self.id,
                topic: captain.topic(&settings.output),
                safe_command: settings.safe.clone(),
                stale_after: settings.stale_after,
                is_safe: true,
                good_from: Instant::now(),
            },
            selections,
            selected: if nobody_chose {
                settings.selected.clone()
            } else {
                first.into_value()
            },
            wanted: None,
            active: None,
            leaving: None,
            last_turn: NO_TURN,
            last_switch: None,
        }
    }
}

impl<C: Command> Executor for OrchestratorExecutor<C> {
    fn init(&mut self, id: u16) {
        self.id = id;
    }

    fn claim_writing_topics(&mut self, captain: &Captain) {
        let Settings {
            name, output, safe, ..
        } = &self.settings;
        captain.claim_writer(output, self.id, || safe.clone());
        captain.claim_writer(&status_topic(name), self.id, OrchestratorStatus::default);
        // Registered, but left for somebody else to claim.
        captain.register_topic::<Selection>(&selection_topic(name), None);
    }

    fn run(&mut self, captain: &Captain) {
        let statuses = captain.topic::<OrchestratorStatus>(&status_topic(&self.settings.name));
        let mut last_status = None;
        let mut office = self.office(captain);
        office.output.be_safe();
        while captain.is_running(self.id) {
            office.listen();
            office.dismiss();
            office.appoint();
            office.command();
            let status = office.status();
            if last_status.as_ref() != Some(&status) {
                statuses
                    .write(self.id, status.clone())
                    .expect("lost writer authorization for the orchestrator's status topic");
                last_status = Some(status);
            }
            office.wait();
        }
        office.output.be_safe();
    }

    fn name(&self) -> String {
        self.settings.name.clone()
    }

    fn fresh(&self) -> Box<dyn Executor> {
        Box::new(Self {
            id: 0,
            settings: self.settings.clone(),
            algorithms: self.algorithms.clone(),
        })
    }
}
