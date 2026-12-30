//! Records a stream and a latest-value topic for a second, then reads the file
//! back.
//!
//! ```sh
//! cargo run --example recording
//! ```

use aurorus::debug_format::DebugFileReader;
use aurorus::{Captain, DebugRecorder, Executor, Runner, Ticker};
use serde::{Deserialize, Serialize};
use std::error::Error;
use std::time::Duration;

const SAMPLES: &str = "samples";
const STATE: &str = "state";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct State {
    angle_rad: f64,
    turns: u32,
}

/// Something that goes round, measured 500 times a second.
struct Wheel {
    id: u16,
}

impl Executor for Wheel {
    fn init(&mut self, id: u16) {
        self.id = id;
    }

    fn claim_writing_topics(&mut self, captain: &Captain) {
        captain.claim_stream::<f64>(SAMPLES, self.id, 500);
        captain.claim_writer(STATE, self.id, || State {
            angle_rad: 0.0,
            turns: 0,
        });
    }

    fn run(&mut self, captain: &Captain) {
        // Claiming again returns the stream claimed before.
        let samples = captain.claim_stream::<f64>(SAMPLES, self.id, 500);
        let state = captain.topic::<State>(STATE);
        let mut ticker = Ticker::new(500.0);
        let mut angle: f64 = 0.0;
        while captain.is_running(self.id) {
            angle += 0.02;
            let turns = angle / std::f64::consts::TAU;
            let now = State {
                angle_rad: angle % std::f64::consts::TAU,
                turns: turns as u32,
            };
            samples.write(self.id, angle.sin()).expect("it is ours");
            state.write(self.id, now).expect("it is ours");
            ticker.wait();
        }
    }

    fn name(&self) -> String {
        "Wheel".to_string()
    }

    fn fresh(&self) -> Box<dyn Executor> {
        Box::new(Self { id: 0 })
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let path = std::env::temp_dir().join("aurorus_recording_example.debug");
    let recorder = DebugRecorder::new();

    let mut runner = Runner::new();
    runner.add_executor(Wheel { id: 0 }.boxed());
    // As a group from the start: a recording needs `run_until_stopped`.
    runner.add_group("debug", vec![recorder.begin(path.clone(), 100.0)?]);
    let stop = runner.stop_handle();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(1));
        stop.stop();
    });
    runner.run_until_stopped();

    let status = recorder.status();
    println!(
        "{} samples in {:.1} s, {} writes not looked at in time",
        status.samples, status.duration_s, status.missed_writes
    );

    let recording = DebugFileReader::open(&path)?;
    for (id, topic) in recording.topics.iter().enumerate() {
        let count = recording
            .samples
            .iter()
            .filter(|sample| usize::from(sample.topic_id) == id)
            .count();
        println!("{} by {}: {count} samples", topic.name, topic.writer_name);
    }
    let last = recording
        .samples
        .iter()
        .rfind(|sample| recording.topics[usize::from(sample.topic_id)].name == STATE)
        .ok_or("the state was never recorded")?;
    let state: State = last.decode()?;
    println!(
        "last state, after {:.3} s: {state:?}",
        last.timestamp_us as f64 / 1e6
    );
    std::fs::remove_file(&path)?;
    Ok(())
}
