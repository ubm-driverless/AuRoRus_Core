//! Debug recording: [`DebugRecorder`], the handle that starts/stops a recording and
//! reports how it's going, and the [`DebugExecutor`] it runs to record every topic
//! somebody is writing - or only some named ones, see [`DebugRecorder::for_topics`] -
//! into a `.debug` file - see [`crate::debug_format`] for the file layout.
//!
//! A recording runs as its own group of executors ([`DEBUG_GROUP`] by default, see
//! [`Captain::spawn_group`]), so it can start and stop while everything else keeps
//! running - and, like any group, ends for good on a restart
//! ([`Captain::request_restart`]). Recorders with different groups (e.g. a debug
//! recording and a mapping session) can run at the same time.

use crate::captain::Captain;
use crate::debug_format::DebugFileWriter;
use crate::debug_topic::DebugTopic;
use crate::executor::Executor;
use crate::rate::Ticker;
use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Name of the group a recording runs as - see [`Captain::spawn_group`].
pub const DEBUG_GROUP: &str = "debug";
/// Recording rate, in Hz, when nobody asks for another one.
pub const DEFAULT_DEBUG_FREQUENCY_HZ: f64 = 100.0;

/// How long a rolling window is, for measuring the achieved recording rate against
/// the requested one - see [`Pace`].
const RATE_WINDOW: Duration = Duration::from_secs(5);
/// The achieved rate must fall below this fraction of the requested one, over one
/// [`RATE_WINDOW`], before a warning is printed.
const RATE_WARNING_THRESHOLD: f64 = 0.8;
/// Minimum time between two consecutive rate warnings, so a sustained shortfall
/// doesn't spam stderr once per window.
const RATE_WARNING_COOLDOWN: Duration = Duration::from_secs(10);

/// Where a [`DebugRecorder`] is at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DebugState {
    /// Nothing recorded yet.
    Idle,
    /// Recording into [`DebugStatus::path`].
    Recording,
    /// Asked to stop: the final flush hasn't finished yet.
    Saving,
    /// The last recording is complete, at [`DebugStatus::path`].
    Saved,
    /// The last recording couldn't be opened or written - see [`DebugStatus::error`].
    Failed,
}

/// A snapshot of a [`DebugRecorder`] - see [`DebugRecorder::status`].
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct DebugStatus {
    /// What it is at.
    pub state: DebugState,
    /// The file of the current or last recording, `None` while [`DebugState::Idle`].
    pub path: Option<PathBuf>,
    /// The requested recording rate, in Hz ([`DEFAULT_DEBUG_FREQUENCY_HZ`] while idle).
    pub frequency_hz: f64,
    /// How long the current or last recording has been/was running, in seconds.
    pub duration_s: f64,
    /// Samples written so far.
    pub samples: u64,
    /// Writes never recorded, because the topic was written again before the
    /// recorder polled it: the jumps in [`crate::WriteMeta::write_count`] between two
    /// samples of the same topic, summed. Expected for a topic written faster than
    /// the recording rate; writes from before the recording started aren't counted.
    pub missed_writes: u64,
    /// The rate actually achieved over the last full window, in Hz, if one has passed yet.
    pub achieved_hz: Option<f64>,
    /// Whether [`achieved_hz`](Self::achieved_hz) is noticeably short of `frequency_hz`.
    pub falling_behind: bool,
    /// Whether the last recording ended without [`DebugRecorder::stop`] asking -
    /// a restart or a shutdown. The file is complete all the same.
    pub interrupted: bool,
    /// Why the last recording failed, while [`DebugState::Failed`].
    pub error: Option<String>,
}

/// A record written once, at the very start of a recording, under its own topic
/// name - e.g. what a session was recorded with. Its `payload` is opaque to the
/// file format, like any sample's.
#[derive(Debug, Clone, PartialEq)]
pub struct DebugPreamble {
    /// The topic it is recorded as: different from every real one's.
    pub topic: String,
    /// Recorded as the topic's writer.
    pub writer: String,
    /// The value, as [`encode`](crate::debug_format::encode) returns it.
    pub payload: Vec<u8>,
}

/// What a [`DebugRecorder`] and the [`DebugExecutor`] it started share.
#[derive(Debug)]
struct Shared {
    /// The group recordings run as - see [`Captain::spawn_group`].
    group: String,
    /// The only topics recorded, or `None` for every topic somebody writes.
    topics: Option<Vec<String>>,
    /// The topics whose seed is recorded - see [`DebugRecorder::with_seeds_of`].
    seeds_of: Vec<String>,
    status: DebugStatus,
    started_at: Option<Instant>,
    ended_at: Option<Instant>,
}

/// Starts and stops debug recordings, and reports how the current or last one is
/// going. Cheap to clone - every clone is the same recorder - so it can outlive
/// any one [`Captain`], e.g. carried across a restart by whoever offers the
/// controls.
#[derive(Debug, Clone)]
pub struct DebugRecorder(Arc<Mutex<Shared>>);

impl Default for DebugRecorder {
    fn default() -> Self {
        Self::new()
    }
}

impl DebugRecorder {
    /// A recorder of every topic somebody writes, as the group [`DEBUG_GROUP`].
    pub fn new() -> Self {
        Self::with(DEBUG_GROUP.to_string(), None)
    }

    /// A recorder of only `topics` (those of them somebody writes), as the group
    /// `group` - which must differ from every other recorder's that may run at the
    /// same time.
    pub fn for_topics(group: impl Into<String>, topics: Vec<String>) -> Self {
        Self::with(group.into(), Some(topics))
    }

    fn with(group: String, topics: Option<Vec<String>>) -> Self {
        Self(Arc::new(Mutex::new(Shared {
            group,
            topics,
            seeds_of: Vec::new(),
            status: DebugStatus {
                state: DebugState::Idle,
                path: None,
                frequency_hz: DEFAULT_DEBUG_FREQUENCY_HZ,
                duration_s: 0.0,
                samples: 0,
                missed_writes: 0,
                achieved_hz: None,
                falling_behind: false,
                interrupted: false,
                error: None,
            },
            started_at: None,
            ended_at: None,
        })))
    }

    /// Records the seeds of `topics` as well, while nobody has written them, e.g.
    /// of a configuration set once when it is claimed. Only of those this recorder
    /// records anyway, and somebody claimed. In the file a seed looks like any
    /// other value, so not of a sensor: its seed was never measured. Every clone
    /// does so, from its next recording on.
    pub fn with_seeds_of(self, topics: Vec<String>) -> Self {
        self.0.lock().unwrap().seeds_of = topics;
        self
    }

    /// Starts recording into `path` (created, or overwritten if it already exists)
    /// at `frequency_hz`, as this recorder's group. Fails if a recording is
    /// already running or still saving.
    pub fn start(&self, captain: &Captain, path: PathBuf, frequency_hz: f64) -> Result<(), String> {
        self.start_with(captain, path, frequency_hz, Vec::new())
    }

    /// Like [`start`](Self::start), writing `preamble` first.
    pub fn start_with(
        &self,
        captain: &Captain,
        path: PathBuf,
        frequency_hz: f64,
        preamble: Vec<DebugPreamble>,
    ) -> Result<(), String> {
        let executor = self.begin_with(path, frequency_hz, preamble)?;
        let group = self.0.lock().unwrap().group.clone();
        captain.spawn_group(group, vec![executor]);
        Ok(())
    }

    /// Like [`start`](Self::start), but hands back the executor to run instead of
    /// asking a [`Captain`] to - for starting a recording before anything runs, via
    /// [`crate::Runner::add_group`].
    pub fn begin(&self, path: PathBuf, frequency_hz: f64) -> Result<Box<dyn Executor>, String> {
        self.begin_with(path, frequency_hz, Vec::new())
    }

    fn begin_with(
        &self,
        path: PathBuf,
        frequency_hz: f64,
        preamble: Vec<DebugPreamble>,
    ) -> Result<Box<dyn Executor>, String> {
        if !(frequency_hz.is_finite() && frequency_hz > 0.0) {
            return Err(format!("invalid recording rate {frequency_hz} Hz"));
        }
        let mut shared = self.0.lock().unwrap();
        if matches!(
            shared.status.state,
            DebugState::Recording | DebugState::Saving
        ) {
            return Err("a recording is already running".to_string());
        }
        shared.status = DebugStatus {
            state: DebugState::Recording,
            path: Some(path.clone()),
            frequency_hz,
            duration_s: 0.0,
            samples: 0,
            missed_writes: 0,
            achieved_hz: None,
            falling_behind: false,
            interrupted: false,
            error: None,
        };
        shared.started_at = Some(Instant::now());
        shared.ended_at = None;
        let topics = shared.topics.clone();
        let seeds_of = shared.seeds_of.clone();
        Ok(DebugExecutor {
            id: 0,
            path,
            frequency_hz,
            topics,
            seeds_of,
            preamble,
            recorder: self.clone(),
        }
        .boxed())
    }

    /// Stops the running recording: its file is complete once
    /// [`status`](Self::status) says [`DebugState::Saved`]. Fails if nothing is recording.
    pub fn stop(&self, captain: &Captain) -> Result<(), String> {
        let mut shared = self.0.lock().unwrap();
        if shared.status.state != DebugState::Recording {
            return Err("nothing is recording".to_string());
        }
        shared.status.state = DebugState::Saving;
        captain.stop_group(shared.group.clone());
        Ok(())
    }

    /// Where the current or last recording is at.
    pub fn status(&self) -> DebugStatus {
        let shared = self.0.lock().unwrap();
        let mut status = shared.status.clone();
        if let Some(started_at) = shared.started_at {
            let end = shared.ended_at.unwrap_or_else(Instant::now);
            status.duration_s = end.duration_since(started_at).as_secs_f64();
        }
        status
    }

    fn update(&self, f: impl FnOnce(&mut DebugStatus)) {
        f(&mut self.0.lock().unwrap().status);
    }

    /// Marks the recording over: saved, or failed with `error`.
    fn finish(&self, error: Option<String>) {
        let mut shared = self.0.lock().unwrap();
        shared.ended_at = Some(Instant::now());
        let status = &mut shared.status;
        // Still `Recording` means nobody called `stop` - a restart or a shutdown did.
        status.interrupted = status.state == DebugState::Recording;
        status.state = if error.is_some() {
            DebugState::Failed
        } else {
            DebugState::Saved
        };
        status.error = error;
    }
}

/// Snapshots every topic somebody is currently writing, at `frequency_hz`, into a
/// `.debug` file - but only when a topic was written again since the last snapshot
/// (its [`crate::WriteMeta::write_count`] moved), so a topic nobody is updating
/// doesn't bloat the file with repeats. Each sample is timestamped with when it was
/// *written* (its [`crate::WriteMeta::written_at_unix_us`]), not when this recorder
/// happened to poll it - or at 0, for a value written before the recording
/// started. A writer re-publishing an identical value is recorded each time it
/// does - that is itself information - but only once per tick at most, since
/// writes landing between two ticks collapse into the latest one. A
/// [`crate::StreamTopic`] is the exception: every one of its values is recorded.
///
/// Only ever started by a [`DebugRecorder`], which it reports its progress to.
/// Never claims any topic's writer slot, so it can never appear as a topic's
/// writer itself - it therefore never records itself, with no special casing
/// needed.
pub(crate) struct DebugExecutor {
    id: u16,
    path: PathBuf,
    frequency_hz: f64,
    /// The only topics recorded, or `None` for every topic.
    topics: Option<Vec<String>>,
    /// The topics whose seed is recorded, while they were never written.
    seeds_of: Vec<String>,
    /// Written once, before anything else.
    preamble: Vec<DebugPreamble>,
    recorder: DebugRecorder,
}

impl DebugExecutor {
    /// Records until told to stop, then flushes.
    fn record(&self, captain: &Captain) -> io::Result<()> {
        let mut file = DebugFileWriter::create(&self.path, self.frequency_hz)?;
        println!("recording debug session to {:?}", self.path);
        for preamble in &self.preamble {
            let topic_id = file.topic_id(&preamble.topic, &preamble.writer)?;
            file.write_sample(topic_id, 0, &preamble.payload)?;
        }

        // The `write_count` each topic was last recorded at.
        let mut recorded: HashMap<String, u64> = HashMap::new();
        let mut ticker = Ticker::new(self.frequency_hz);
        let mut pace = Pace::new(self.frequency_hz);
        // When a seed found now is said to be from: what is there at the first
        // look held from the start. Taken before looking, so that no write that
        // replaces the seed is earlier.
        let mut seeds_at_us = 0;
        while captain.is_running(self.id) {
            for (name, topic) in captain.debug_topics_snapshot() {
                let is_wanted = self.topics.as_ref().is_none_or(|only| only.contains(&name));
                if let Some(writer) = topic.writer()
                    && is_wanted
                {
                    let writer = captain.name_of(writer);
                    self.record_topic(
                        &mut file,
                        &name,
                        &writer,
                        &*topic,
                        seeds_at_us,
                        &mut recorded,
                    )?;
                }
            }
            file.maybe_flush()?;
            ticker.wait();
            let now_us = u128::from(crate::clock::now_unix_us());
            seeds_at_us = now_us.saturating_sub(file.session_start_unix_micros()) as u64;
            if let Some(achieved_hz) = pace.tick() {
                self.recorder.update(|status| {
                    status.achieved_hz = Some(achieved_hz);
                    status.falling_behind = pace.is_behind(achieved_hz);
                });
            }
        }
        file.flush()
    }

    /// Records what was written to one topic since last time.
    fn record_topic(
        &self,
        file: &mut DebugFileWriter,
        name: &str,
        writer: &str,
        topic: &dyn DebugTopic,
        seeds_at_us: u64,
        recorded: &mut HashMap<String, u64>,
    ) -> io::Result<()> {
        let count = topic.meta().write_count;
        // One that counts less than before is a new topic of the same name,
        // e.g. of a group stopped and started again.
        let last = recorded.get(name).copied().filter(|&last| last <= count);
        if last.is_none()
            && self.seeds_of.iter().any(|topic| topic == name)
            && let Some(seed) = topic.read_encoded_seed()
        {
            let topic_id = file.topic_id(name, writer)?;
            file.write_sample(topic_id, seeds_at_us, &seed)?;
            recorded.insert(name.to_string(), 0);
            self.recorder.update(|status| status.samples += 1);
            return Ok(());
        }
        // Without encoding anything, if there is nothing new.
        if count == last.unwrap_or(0) {
            return Ok(());
        }
        let started_us = file.session_start_unix_micros();
        let topic_id = file.topic_id(name, writer)?;
        let mut previous = last;
        for (payload, meta) in topic.read_encoded_since(last.unwrap_or(0)) {
            let written_us = u128::from(meta.written_at_unix_us);
            // A latest value from before the recording still held when it
            // started; a stream's was over by then.
            let is_over = topic.is_stream() && written_us < started_us;
            if !is_over {
                let elapsed_us = written_us.saturating_sub(started_us) as u64;
                file.write_sample(topic_id, elapsed_us, &payload)?;
            }
            // What came before the first one seen isn't missed.
            let missed = previous.map_or(0, |count| meta.write_count.saturating_sub(count + 1));
            previous = Some(meta.write_count);
            self.recorder.update(|status| {
                status.samples += u64::from(!is_over);
                status.missed_writes += missed;
            });
        }
        recorded.extend(previous.map(|count| (name.to_string(), count)));
        Ok(())
    }
}

/// Measures the rate achieved, over one [`RATE_WINDOW`] after the other.
struct Pace {
    frequency_hz: f64,
    window_start: Instant,
    ticks: u32,
    last_warned: Option<Instant>,
}

impl Pace {
    fn new(frequency_hz: f64) -> Self {
        Self {
            frequency_hz,
            window_start: Instant::now(),
            ticks: 0,
            last_warned: None,
        }
    }

    fn is_behind(&self, achieved_hz: f64) -> bool {
        achieved_hz < self.frequency_hz * RATE_WARNING_THRESHOLD
    }

    /// Counts one more round. At the end of a window returns its rate, in Hz,
    /// having warned if that is too low.
    fn tick(&mut self) -> Option<f64> {
        self.ticks += 1;
        let elapsed = self.window_start.elapsed();
        if elapsed < RATE_WINDOW {
            return None;
        }
        let achieved_hz = f64::from(self.ticks) / elapsed.as_secs_f64();
        self.window_start = Instant::now();
        self.ticks = 0;
        let is_quiet = self
            .last_warned
            .is_none_or(|warned| warned.elapsed() >= RATE_WARNING_COOLDOWN);
        if self.is_behind(achieved_hz) && is_quiet {
            eprintln!(
                "recording is falling behind: ~{achieved_hz:.1} Hz of {:.1} Hz requested",
                self.frequency_hz
            );
            self.last_warned = Some(Instant::now());
        }
        Some(achieved_hz)
    }
}

impl Executor for DebugExecutor {
    fn init(&mut self, id: u16) {
        self.id = id;
    }

    fn run(&mut self, captain: &Captain) {
        match self.record(captain) {
            Ok(()) => {
                println!("debug session saved to {:?}", self.path);
                self.recorder.finish(None);
            }
            Err(err) => {
                eprintln!("DebugExecutor: recording to {:?} failed: {err}", self.path);
                self.recorder.finish(Some(err.to_string()));
            }
        }
    }

    fn name(&self) -> String {
        "Debug".to_string()
    }

    /// Never called in practice: a recording always runs as a group, and a restart
    /// doesn't bring groups back.
    fn fresh(&self) -> Box<dyn Executor> {
        Box::new(Self {
            id: 0,
            path: self.path.clone(),
            frequency_hz: self.frequency_hz,
            topics: self.topics.clone(),
            seeds_of: self.seeds_of.clone(),
            preamble: self.preamble.clone(),
            recorder: self.recorder.clone(),
        })
    }
}
