//! A small framework for programs made of independent threads that share data
//! through named, typed topics. It knows nothing of what the data is about.
//!
//! - An [`Executor`] is one participant, running on its own thread at its own
//!   pace.
//! - A topic is a named, typed channel with exactly one authorized writer and
//!   any number of readers. There are two kinds:
//!   - a [`RwLockTopic`] holds the **latest** value. Reading faster than the
//!     writer publishes re-observes the same value, and reading slower skips
//!     some. What a controller wants.
//!   - a [`StreamTopic`] hands every reader **every** value, in order, and
//!     tells it if it fell so far behind that some were lost. What an
//!     estimator integrating a sensor needs.
//! - The [`Captain`] owns every topic and is shared with every executor; the
//!   [`Runner`] owns every executor, and starts and stops them.
//! - A [`Subscription`] waits for a topic's next value, instead of polling it.
//! - An [`Orchestrator`] owns several interchangeable [`Algorithm`]s, of which
//!   only the selected one computes, and which can be swapped at any time.
//!
//! - A [`DebugRecorder`] records any of the topics to a file, for
//!   [`debug_format`] to read back.
//!
//! [`Executor`], [`Captain`] and [`Runner`] are where to start. The examples, and
//! the guides in `documentation/`, take it from there: `getting_started.md` builds
//! a first program step by step.

#![warn(missing_docs)]

/// The code in the README and the guides, compiled as tests.
#[cfg(doctest)]
mod documentation {
    #[doc = include_str!("../README.md")]
    struct Readme;
    #[doc = include_str!("../documentation/getting_started.md")]
    struct GettingStarted;
    #[doc = include_str!("../documentation/executors.md")]
    struct Executors;
    #[doc = include_str!("../documentation/topics.md")]
    struct Topics;
    #[doc = include_str!("../documentation/waiting.md")]
    struct Waiting;
    #[doc = include_str!("../documentation/algorithms.md")]
    struct Algorithms;
    #[doc = include_str!("../documentation/recording.md")]
    struct Recording;
    #[doc = include_str!("../documentation/testing.md")]
    struct Testing;
}

mod algorithm;
mod attention;
mod captain;
pub mod clock;
mod debug_executor;
pub mod debug_format;
mod debug_topic;
mod executor;
mod graph;
mod log;
mod orchestrator;
mod rate;
mod runner;
pub mod signals;
mod stream;
mod structure;
mod subscription;
mod topic;

pub use algorithm::{Algorithm, AlgorithmReport, AlgorithmState, Command, Proposal, Turn};
pub use captain::Captain;
pub use debug_executor::{
    DEBUG_GROUP, DEFAULT_DEBUG_FREQUENCY_HZ, DebugPreamble, DebugRecorder, DebugState, DebugStatus,
};
pub use debug_topic::DebugTopic;
pub use executor::Executor;
pub use graph::{Link, Role};
pub use orchestrator::{
    AlgorithmStatus, Orchestrator, OrchestratorStatus, Selection, Switch, command_topic,
    report_topic, selection_topic, status_topic,
};
pub use rate::Ticker;
pub use runner::{Runner, StopHandle};
pub use stream::{StreamBatch, StreamTopic};
pub use structure::{Field, Structure, Value};
pub use subscription::{Awaited, Next, StreamSubscription, Subscription, wait_any};
pub use topic::{RwLockTopic, Stamped, TopicError, WriteMeta};
