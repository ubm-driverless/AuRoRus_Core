//! One executor measures at its own pace, another reacts to every measurement
//! the moment it is there - without a sleep, and without polling.
//!
//! ```sh
//! cargo run --example waiting
//! ```

use aurorus::{Captain, Executor, Next, Runner, Ticker};
use std::time::Duration;

const MEASUREMENT: &str = "measurement";

/// Writes a number 20 times a second.
struct Sensor {
    id: u16,
}

impl Executor for Sensor {
    fn init(&mut self, id: u16) {
        self.id = id;
    }

    fn claim_writing_topics(&mut self, captain: &Captain) {
        captain.claim_writer(MEASUREMENT, self.id, || 0.0);
    }

    fn run(&mut self, captain: &Captain) {
        let measurement = captain.topic::<f64>(MEASUREMENT);
        // Whoever sets the pace still needs a clock of its own.
        let mut ticker = Ticker::new(20.0);
        let mut angle: f64 = 0.0;
        while captain.is_running(self.id) {
            angle += 0.3;
            measurement
                .write(self.id, angle.sin())
                .expect("it claimed the topic");
            ticker.wait();
        }
    }

    fn name(&self) -> String {
        "Sensor".to_string()
    }

    fn fresh(&self) -> Box<dyn Executor> {
        Box::new(Self { id: 0 })
    }
}

/// Prints every measurement, and how long it took to get here.
struct Printer {
    id: u16,
}

impl Executor for Printer {
    fn init(&mut self, id: u16) {
        self.id = id;
    }

    fn run(&mut self, captain: &Captain) {
        let mut measurements = captain.subscribe::<f64>(MEASUREMENT, self.id);
        loop {
            match measurements.next(Duration::from_millis(200)) {
                Next::New(measurement) => println!(
                    "{:+.3}, {:?} after it was written",
                    measurement.value,
                    measurement.age().unwrap_or_default()
                ),
                Next::Timeout => println!("the sensor is silent"),
                Next::Stopped => return,
            }
        }
    }

    fn name(&self) -> String {
        "Printer".to_string()
    }

    fn fresh(&self) -> Box<dyn Executor> {
        Box::new(Self { id: 0 })
    }
}

fn main() {
    let mut runner = Runner::new();
    runner.add_executor(Sensor { id: 0 }.boxed());
    runner.add_executor(Printer { id: 0 }.boxed());
    runner.run_all();
    std::thread::sleep(Duration::from_secs(1));
    runner.stop();
    runner.join_all();
}
