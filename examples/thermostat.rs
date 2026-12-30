//! The program `documentation/getting_started.md` builds: a room, and a
//! thermostat that keeps it warm. Ends on Ctrl-C.
//!
//! ```sh
//! cargo run --example thermostat
//! ```

use aurorus::{Captain, Executor, Next, Runner, Ticker};
use std::time::Duration;

const TEMPERATURE: &str = "temperature"; // °C
const HEATER: &str = "heater"; // on or off

/// A simulated room: warms up while the heater is on, cools down otherwise.
struct Room {
    id: u16,
}

impl Executor for Room {
    fn init(&mut self, id: u16) {
        self.id = id;
    }

    fn claim_writing_topics(&mut self, captain: &Captain) {
        captain.claim_writer(TEMPERATURE, self.id, || 15.0);
    }

    fn run(&mut self, captain: &Captain) {
        let temperature = captain.topic::<f64>(TEMPERATURE);
        let heater = captain.topic::<bool>(HEATER);
        let mut ticker = Ticker::new(50.0); // Hz
        let mut now = 15.0;
        while captain.is_running(self.id) {
            let per_second = if heater.read().value { 4.0 } else { -2.0 };
            now += per_second * ticker.interval().as_secs_f64();
            temperature
                .write(self.id, now)
                .expect("it claimed the topic");
            ticker.wait();
        }
    }

    fn name(&self) -> String {
        "Room".to_string()
    }

    fn fresh(&self) -> Box<dyn Executor> {
        Box::new(Self { id: 0 })
    }
}

/// Switches the heater on below 20 °C, and off above 21 °C.
struct Thermostat {
    id: u16,
}

impl Executor for Thermostat {
    fn init(&mut self, id: u16) {
        self.id = id;
    }

    fn claim_writing_topics(&mut self, captain: &Captain) {
        captain.claim_writer(HEATER, self.id, || false);
    }

    fn run(&mut self, captain: &Captain) {
        let mut temperatures = captain.subscribe::<f64>(TEMPERATURE, self.id);
        let heater = captain.topic::<bool>(HEATER);
        let mut is_on = false;
        loop {
            let wanted = match temperatures.next(Duration::from_millis(200)) {
                Next::New(temperature) if temperature.value < 20.0 => true,
                Next::New(temperature) if temperature.value > 21.0 => false,
                Next::New(_) => is_on,
                // Nobody knows how warm it is: better cold than on fire.
                Next::Timeout => false,
                Next::Stopped => break,
            };
            if wanted != is_on {
                is_on = wanted;
                println!("heater {}", if is_on { "on" } else { "off" });
                heater.write(self.id, is_on).expect("it claimed the topic");
            }
        }
        heater.write(self.id, false).expect("it claimed the topic");
        println!("heater off for good");
    }

    fn name(&self) -> String {
        "Thermostat".to_string()
    }

    fn fresh(&self) -> Box<dyn Executor> {
        Box::new(Self { id: 0 })
    }
}

fn main() -> std::io::Result<()> {
    let mut runner = Runner::new();
    runner.activate_verbose();
    runner.add_executor(Room { id: 0 }.boxed());
    runner.add_executor(Thermostat { id: 0 }.boxed());
    runner.stop_handle().on_signals()?;
    runner.run_until_stopped();
    Ok(())
}
