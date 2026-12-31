//! Recording a whole `Runner`: every value of a stream, and a topic that starts
//! over.

use aurorus::debug_format::DebugFileReader;
use aurorus::{
    Captain, DebugRecorder, Executor, Field, Next, Role, Runner, Structure, Ticker, Value,
};
use std::any::Any;
use std::sync::atomic::{AtomicU32, Ordering};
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

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Pose {
    x_m: f64,
    label: Option<String>,
}

/// Writes the topic "pose" `writes` times, and claims "silent" without ever
/// writing it.
struct Localizer {
    id: u16,
    writes: u32,
}

impl Executor for Localizer {
    fn init(&mut self, id: u16) {
        self.id = id;
    }
    fn claim_writing_topics(&mut self, captain: &Captain) {
        let seed = || Pose {
            x_m: 0.0,
            label: None,
        };
        captain.claim_writer("pose", self.id, seed);
        captain.claim_writer("silent", self.id, || 0_u8);
    }
    fn run(&mut self, captain: &Captain) {
        // Its own: doesn't make it a reader.
        let pose = captain.topic::<Pose>("pose");
        for i in 1..=self.writes {
            let label = (i == self.writes).then(|| "last".to_string());
            let x_m = f64::from(i);
            pose.write(self.id, Pose { x_m, label }).unwrap();
        }
    }
    fn name(&self) -> String {
        "Localizer".to_string()
    }
    fn fresh(&self) -> Box<dyn Executor> {
        unreachable!("never restarted")
    }
}

/// Only reads: "pose" by asking for it, "silent" by subscribing.
struct Display {
    id: u16,
}

impl Executor for Display {
    fn init(&mut self, id: u16) {
        self.id = id;
    }
    fn run(&mut self, captain: &Captain) {
        let _pose = captain.topic::<Pose>("pose");
        let mut silent = captain.subscribe::<u8>("silent", self.id);
        assert!(captain.try_topic::<u8>("no such topic").is_none());
        silent.next(Duration::from_millis(150));
        captain.stop();
    }
    fn name(&self) -> String {
        "Display".to_string()
    }
    fn fresh(&self) -> Box<dyn Executor> {
        unreachable!("never restarted")
    }
}

/// Records a [`Localizer`] and a [`Display`].
fn record_display(recorder: DebugRecorder, name: &str) -> DebugFileReader {
    let path = std::env::temp_dir().join(format!("aurorus_{name}_{}.debug", std::process::id()));
    let mut runner = Runner::new();
    runner.add_executor(Localizer { id: 0, writes: 5 }.boxed());
    runner.add_executor(Display { id: 0 }.boxed());
    // 10 times a second: the first look may come before the writes, or after.
    runner.add_group("debug", vec![recorder.begin(path.clone(), 10.0).unwrap()]);
    runner.run_until_stopped();
    let recording = DebugFileReader::open(&path).unwrap();
    std::fs::remove_file(&path).ok();
    recording
}

/// Who has to do with what, by name.
fn links(recording: &DebugFileReader) -> Vec<(&str, Role, &str)> {
    let name = |id| {
        let executor = recording.executors.iter().find(|it| it.id == id);
        executor.unwrap().name.as_str()
    };
    let mut links: Vec<_> = recording
        .links
        .iter()
        .map(|link| (name(link.executor_id), link.role, link.topic.as_str()))
        .collect();
    links.sort();
    links
}

#[test]
fn a_recording_tells_who_reads_what() {
    let recording = record_display(DebugRecorder::new(), "links");
    assert_eq!(
        links(&recording),
        [
            ("Display", Role::Reader, "pose"),
            ("Display", Role::Reader, "silent"),
            ("Localizer", Role::Writer, "pose"),
            ("Localizer", Role::Writer, "silent"),
        ]
    );
    let names: Vec<_> = recording.executors.iter().map(|it| &it.name).collect();
    assert_eq!(names, ["Localizer", "Display"], "not the recorder");
    let localizer = &recording.executors[0];
    assert!(localizer.stopped_us.is_some(), "it returned by itself");

    let only = DebugRecorder::for_topics("debug", vec!["silent".to_string()]);
    let recording = record_display(only, "some_links");
    assert!(recording.links.iter().all(|link| link.topic == "silent"));
    assert_eq!(recording.links.len(), 2);
    assert!(recording.details.keys().eq(["silent"]));
}

#[test]
fn a_recording_is_read_without_its_types() {
    let recording = record_display(DebugRecorder::new(), "structure");
    let field = |name: &str, structure| Field {
        name: name.to_string(),
        structure,
    };
    let pose = &recording.details["pose"];
    assert_eq!(
        pose.structure,
        Structure::Struct {
            name: "Pose".to_string(),
            fields: vec![
                field("x_m", Structure::F64),
                field("label", Structure::Option(Box::new(Structure::String))),
            ],
        }
    );
    assert!(!pose.is_stream);
    // Known from its seed.
    assert_eq!(recording.details["silent"].structure, Structure::U8);

    let last = recording.samples.last().unwrap();
    assert_eq!(last.write_count, 5);
    let label = Value::String("last".to_string());
    assert_eq!(
        last.decode_with(&pose.structure),
        Ok(Value::Items(vec![
            Value::F64(5.0),
            Value::Option(Some(Box::new(label))),
        ]))
    );
}

/// Counts how often the recorder's own thread takes one apart.
#[derive(Clone)]
struct Counted;

static ON_THE_RECORDER: AtomicU32 = AtomicU32::new(0);

impl serde::Serialize for Counted {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if std::thread::current().name() == Some("Debug") {
            ON_THE_RECORDER.fetch_add(1, Ordering::Relaxed);
        }
        serializer.serialize_u8(1)
    }
}

/// Writes one [`Counted`].
struct Counting {
    id: u16,
}

impl Executor for Counting {
    fn init(&mut self, id: u16) {
        self.id = id;
    }
    fn claim_writing_topics(&mut self, captain: &Captain) {
        captain.claim_stream::<Counted>("counted", self.id, 1);
    }
    fn run(&mut self, captain: &Captain) {
        std::thread::sleep(Duration::from_millis(100));
        let topic = captain.claim_stream::<Counted>("counted", self.id, 1);
        topic.write(self.id, Counted).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        captain.stop();
    }
    fn name(&self) -> String {
        "Counting".to_string()
    }
    fn fresh(&self) -> Box<dyn Executor> {
        unreachable!("never restarted")
    }
}

/// While it did, it would miss writes of other topics.
#[test]
fn the_recorder_does_not_find_out_structures_itself() {
    let path = std::env::temp_dir().join(format!("aurorus_counted_{}.debug", std::process::id()));
    let recorder = DebugRecorder::new();
    let mut runner = Runner::new();
    runner.add_executor(Counting { id: 0 }.boxed());
    runner.add_group("debug", vec![recorder.begin(path.clone(), 100.0).unwrap()]);
    runner.run_until_stopped();
    let recording = DebugFileReader::open(&path).unwrap();
    std::fs::remove_file(&path).ok();
    assert_eq!(recording.samples.len(), 1);
    assert_eq!(recording.details["counted"].structure, Structure::U8);
    let times = ON_THE_RECORDER.load(Ordering::Relaxed);
    assert_eq!(times, 1, "to encode it, and no more");
}
