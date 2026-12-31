//! Recording a whole `Runner`: every value of a stream, and a topic that starts
//! over.

use aurorus::debug_format::DebugFileReader;
use aurorus::{Captain, DebugRecorder, Executor, Next, Runner, Ticker};
use std::any::Any;
use std::time::Duration;

/// Writes `count` numbers at 1 kHz: far faster than the recorder looks.
struct Sensor {
    id: u16,
    count: u32,
}

impl Executor for Sensor {
    fn init(&mut self, id: u16) {
        self.id = id;
    }
    fn claim_writing_topics(&mut self, captain: &Captain) {
        captain.claim_stream::<u32>("samples", self.id, 1000);
    }
    fn run(&mut self, captain: &Captain) {
        let stream = captain.claim_stream::<u32>("samples", self.id, 1000);
        let mut ticker = Ticker::new(1000.0);
        for i in 0..self.count {
            stream.write(self.id, i).unwrap();
            ticker.wait();
        }
        while captain.is_running(self.id) {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    fn name(&self) -> String {
        "Sensor".to_string()
    }
    fn fresh(&self) -> Box<dyn Executor> {
        Box::new(Self {
            id: 0,
            count: self.count,
        })
    }
}

/// Adds up everything it reads, and stops the runner once it has it all.
struct Sum {
    id: u16,
    count: u32,
    stop: aurorus::StopHandle,
    sum: u64,
}

impl Executor for Sum {
    fn init(&mut self, id: u16) {
        self.id = id;
    }
    fn run(&mut self, captain: &Captain) {
        assert!(
            captain
                .subscribe_stream::<u32>("no such stream", self.id)
                .is_none()
        );
        assert!(
            captain
                .subscribe_stream::<String>("samples", self.id)
                .is_none()
        );
        let mut samples = captain.subscribe_stream::<u32>("samples", self.id).unwrap();
        let mut seen = 0;
        while captain.is_running(self.id) && seen < self.count {
            let Next::New(batch) = samples.next(Duration::from_millis(100)) else {
                continue;
            };
            assert_eq!(batch.missed, 0);
            seen += batch.values.len() as u32;
            self.sum += batch.values.iter().map(|v| u64::from(v.value)).sum::<u64>();
        }
        // Long enough for the recorder to look once more.
        std::thread::sleep(Duration::from_millis(200));
        self.stop.stop();
    }
    fn name(&self) -> String {
        "Sum".to_string()
    }
    fn fresh(&self) -> Box<dyn Executor> {
        unreachable!("never restarted")
    }
}

#[test]
fn a_recording_holds_every_value_of_a_stream() {
    const COUNT: u32 = 400;
    let path = std::env::temp_dir().join(format!("aurorus_stream_{}.debug", std::process::id()));
    let mut runner = Runner::new();
    let stop = runner.stop_handle();
    runner.add_executor(
        Sensor {
            id: 0,
            count: COUNT,
        }
        .boxed(),
    );
    runner.add_executor(
        Sum {
            id: 0,
            count: COUNT,
            stop,
            sum: 0,
        }
        .boxed(),
    );
    let recorder = DebugRecorder::new();
    // Looking 20 times a second at 1000 values a second.
    runner.add_group("debug", vec![recorder.begin(path.clone(), 20.0).unwrap()]);
    let finished = runner.run_until_stopped();

    let sum = finished
        .iter()
        .find_map(|e| (&**e as &dyn Any).downcast_ref::<Sum>())
        .unwrap()
        .sum;
    assert_eq!(sum, u64::from(COUNT) * u64::from(COUNT - 1) / 2);

    let recording = DebugFileReader::open(&path).unwrap();
    std::fs::remove_file(&path).ok();
    let samples: Vec<u32> = recording
        .samples
        .iter()
        .map(|sample| {
            bincode::serde::decode_from_slice(&sample.payload, bincode::config::standard())
                .unwrap()
                .0
        })
        .collect();
    // The recorder may start a few values after the sensor: those written
    // before it did aren't its to record. From there on, every one.
    let first = samples[0];
    assert!(first < 50, "{first}");
    assert_eq!(samples, (first..COUNT).collect::<Vec<_>>());
    assert_eq!(recorder.status().missed_writes, 0);
}

/// Writes `values` to the topic "again", then waits for the end.
struct Again {
    id: u16,
    values: std::ops::Range<u32>,
}

impl Executor for Again {
    fn init(&mut self, id: u16) {
        self.id = id;
    }
    fn claim_writing_topics(&mut self, captain: &Captain) {
        captain.claim_writer::<u32>("again", self.id, || 0);
    }
    fn run(&mut self, captain: &Captain) {
        let topic = captain.topic::<u32>("again");
        for i in self.values.clone() {
            topic.write(self.id, i).unwrap();
        }
        while captain.is_running(self.id) {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    fn name(&self) -> String {
        "Again".to_string()
    }
    fn fresh(&self) -> Box<dyn Executor> {
        unreachable!("never restarted")
    }
}

/// Starts [`Again`] twice, one after the other, the second writing less.
struct Restarter {
    id: u16,
}

impl Executor for Restarter {
    fn init(&mut self, id: u16) {
        self.id = id;
    }
    fn run(&mut self, captain: &Captain) {
        for values in [0..100, 500..510] {
            captain.spawn_group("again", vec![Again { id: 0, values }.boxed()]);
            std::thread::sleep(Duration::from_millis(150));
            captain.stop_group("again");
        }
        captain.stop();
    }
    fn name(&self) -> String {
        "Restarter".to_string()
    }
    fn fresh(&self) -> Box<dyn Executor> {
        unreachable!("never restarted")
    }
}

#[test]
fn a_topic_that_starts_over_is_still_recorded() {
    let path = std::env::temp_dir().join(format!("aurorus_again_{}.debug", std::process::id()));
    let mut runner = Runner::new();
    runner.add_executor(Restarter { id: 0 }.boxed());
    let recorder = DebugRecorder::for_topics("debug", vec!["again".to_string()]);
    runner.add_group("debug", vec![recorder.begin(path.clone(), 100.0).unwrap()]);
    runner.run_until_stopped();

    let recording = DebugFileReader::open(&path).unwrap();
    std::fs::remove_file(&path).ok();
    let last = recording.samples.last().unwrap();
    assert_eq!(last.decode::<u32>(), Ok(509));
}

/// Claims the topic "config", seeded with 7, and writes 8 to it later on if it
/// `writes`.
struct Config {
    id: u16,
    writes: bool,
}

impl Executor for Config {
    fn init(&mut self, id: u16) {
        self.id = id;
    }
    fn claim_writing_topics(&mut self, captain: &Captain) {
        captain.claim_writer::<u32>("config", self.id, || 7);
        captain.claim_writer::<u32>("not_asked_for", self.id, || 1);
        captain.claim_stream::<u32>("empty", self.id, 10);
    }
    fn run(&mut self, captain: &Captain) {
        std::thread::sleep(Duration::from_millis(150));
        if self.writes {
            let topic = captain.topic::<u32>("config");
            topic.write(self.id, 8).unwrap();
        }
        std::thread::sleep(Duration::from_millis(150));
        captain.stop();
    }
    fn name(&self) -> String {
        "Config".to_string()
    }
    fn fresh(&self) -> Box<dyn Executor> {
        unreachable!("never restarted")
    }
}

fn with_seeds() -> DebugRecorder {
    let topics = ["config", "empty", "unclaimed", "no_such_topic"];
    DebugRecorder::new().with_seeds_of(topics.map(str::to_string).to_vec())
}

/// What `recorder` records of a [`Config`]: when, and the value.
fn record_config(recorder: DebugRecorder, name: &str, writes: bool) -> Vec<(u64, u32)> {
    let path = std::env::temp_dir().join(format!("aurorus_{name}_{}.debug", std::process::id()));
    let mut runner = Runner::new();
    runner.add_executor(Config { id: 0, writes }.boxed());
    // Claimed by nobody: never recorded.
    runner.register_topic("unclaimed", || 1_u32);
    runner.add_group("debug", vec![recorder.begin(path.clone(), 100.0).unwrap()]);
    runner.run_until_stopped();

    let recording = DebugFileReader::open(&path).unwrap();
    std::fs::remove_file(&path).ok();
    let status = recorder.status();
    assert_eq!(status.samples, recording.samples.len() as u64);
    assert_eq!(status.missed_writes, 0);
    assert!(recording.topics.iter().all(|topic| topic.name == "config"));
    recording
        .samples
        .iter()
        .map(|sample| (sample.timestamp_us, sample.decode().unwrap()))
        .collect()
}

#[test]
fn seeds_are_recorded_only_if_asked_for() {
    assert_eq!(record_config(DebugRecorder::new(), "no_seed", false), []);
    let seeds = record_config(with_seeds(), "seed", false);
    assert_eq!(seeds, [(0, 7)], "once, from the start");
}

#[test]
fn what_replaces_a_seed_is_recorded_after_it() {
    let samples = record_config(with_seeds(), "replaced", true);
    let [(0, 7), (written_us, 8)] = samples[..] else {
        panic!("{samples:?}");
    };
    assert!(written_us > 0);
}
