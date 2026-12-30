//! An [`Executor`] is one independently scheduled unit of work that reads and
//! writes topics through a shared [`Captain`].

use crate::captain::Captain;
use std::any::Any;

/// One participant in the program, run by a [`crate::Runner`] on a thread of
/// its own.
///
/// As it is [`Any`], a finished one can be downcast, e.g. to read out results
/// after [`crate::Runner::join_all`].
pub trait Executor: Any + Send {
    /// Called once, before anything else, with this executor's identity: what
    /// it claims topics with, and asks whether it is still to run.
    fn init(&mut self, id: u16);

    /// Claims every topic it writes, with [`Captain::claim_writer`] or
    /// [`Captain::claim_stream`]. Called for every executor before any of their
    /// threads starts, so that two claiming the same topic are found out up
    /// front, and every topic is there at the top of [`run`](Self::run).
    ///
    /// Default: does nothing, for executors that only read.
    fn claim_writing_topics(&mut self, _captain: &Captain) {}

    /// The executor's main loop: works until [`Captain::is_running`] is `false`
    /// for its id, or a subscription says [`crate::Next::Stopped`], then
    /// returns.
    fn run(&mut self, captain: &Captain);

    /// A short name for people: of its thread, in messages and in recordings.
    fn name(&self) -> String;

    /// A brand-new instance, constructed the same but with nothing of what
    /// piled up while running: what replaces it after
    /// [`Captain::request_restart`].
    fn fresh(&self) -> Box<dyn Executor>;

    /// Boxes this executor, e.g. for [`crate::Runner::add_executor`].
    fn boxed(self) -> Box<dyn Executor>
    where
        Self: Sized,
    {
        Box::new(self)
    }
}
