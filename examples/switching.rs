//! Two ways to steer a value to its target, swapped while everything runs: one
//! that reacts to every measurement, and one that never stops computing.
//!
//! ```sh
//! cargo run --example switching
//! ```

use aurorus::{
    Algorithm, Captain, Executor, Next, Orchestrator, OrchestratorStatus, Runner, Selection,
    Subscription, Ticker, Turn, selection_topic, status_topic,
};
use std::time::Duration;

const POSITION: &str = "position";
const VELOCITY: &str = "velocity_command";
const TARGET: f64 = 1.0;

/// Waits for a position, answers with a velocity.
#[derive(Default)]
struct Proportional {
    position: Option<Subscription<f64>>,
}

impl Algorithm<f64> for Proportional {
    fn name(&self) -> String {
        "proportional".to_string()
    }

    fn prepare(&mut self, id: u16, captain: &Captain) {
        self.position = Some(captain.subscribe(POSITION, id));
    }

    fn run(&mut self, turn: &Turn<f64>, _: &Captain) {
        let position = self.position.as_mut().expect("prepared");
        // Ends by itself when the turn does - or if the position stops coming.
        while let Next::New(position) = position.next(Duration::from_millis(100)) {
            turn.publish(2.0 * (TARGET - position.value));
        }
    }

    fn fresh(&self) -> Box<dyn Algorithm<f64>> {
        Box::new(Self::default())
    }
}

/// Searches for the best velocity over and over, on whatever position is the
/// latest. It has no steps, and never waits.
#[derive(Default)]
struct Searching {
    position: Option<Subscription<f64>>,
    best: f64,
}

impl Searching {
    /// How bad `velocity` is: how far off half a second later, and how fast.
    fn cost(position: f64, velocity: f64) -> f64 {
        (TARGET - position - 0.5 * velocity).powi(2) + 0.01 * velocity.powi(2)
    }
}

impl Algorithm<f64> for Searching {
    fn name(&self) -> String {
        "searching".to_string()
    }

    fn prepare(&mut self, id: u16, captain: &Captain) {
        self.position = Some(captain.subscribe(POSITION, id));
    }

    fn run(&mut self, turn: &Turn<f64>, _: &Captain) {
        let position = self.position.as_mut().expect("prepared");
        // What it found in an earlier turn is of no use now.
        self.best = 0.0;
        while turn.is_active() {
            let now = position.latest().into_value();
            let mut step = 1.0;
            // Looks at its turn in every iteration, so it leaves at once.
            while turn.is_active() && step > 1e-6 {
                let better = [self.best - step, self.best + step]
                    .into_iter()
                    .find(|&v| Self::cost(now, v) < Self::cost(now, self.best));
                match better {
                    Some(velocity) => self.best = velocity,
                    None => step /= 2.0,
                }
            }
            turn.publish(self.best);
        }
    }

    fn fresh(&self) -> Box<dyn Algorithm<f64>> {
        Box::new(Self::default())
    }
}

/// What is steered: moves as fast as it's told.
struct Plant {
    id: u16,
}

impl Executor for Plant {
    fn init(&mut self, id: u16) {
        self.id = id;
    }

    fn claim_writing_topics(&mut self, captain: &Captain) {
        captain.claim_writer(POSITION, self.id, || 0.0);
    }

    fn run(&mut self, captain: &Captain) {
        let position = captain.topic::<f64>(POSITION);
        let velocity = captain.topic::<f64>(VELOCITY);
        let mut ticker = Ticker::new(100.0);
        let mut at = 0.0;
        while captain.is_running(self.id) {
            at += velocity.read().value * ticker.interval().as_secs_f64();
            position.write(self.id, at).expect("it claimed the topic");
            ticker.wait();
        }
    }

    fn name(&self) -> String {
        "Plant".to_string()
    }

    fn fresh(&self) -> Box<dyn Executor> {
        Box::new(Self { id: 0 })
    }
}

/// Decides who steers. Here by the clock; it could as well be a person, or the
/// situation.
struct Supervisor {
    id: u16,
}

impl Executor for Supervisor {
    fn init(&mut self, id: u16) {
        self.id = id;
    }

    fn claim_writing_topics(&mut self, captain: &Captain) {
        captain.claim_writer::<Selection>(&selection_topic("control"), self.id, || None);
    }

    fn run(&mut self, captain: &Captain) {
        let selection = captain.topic::<Selection>(&selection_topic("control"));
        let status = captain.topic::<OrchestratorStatus>(&status_topic("control"));
        let position = captain.topic::<f64>(POSITION);
        let choices = ["searching", "proportional"].into_iter().cycle();
        let mut ticker = Ticker::new(2.0);
        for choice in choices.take_while(|_| captain.is_running(self.id)) {
            ticker.wait();
            println!("at {:.3}: {choice}, please", position.read().value);
            selection
                .write(self.id, Some(choice.to_string()))
                .expect("it claimed the topic");
            ticker.wait();
            if let Some(switch) = status.read().into_value().last_switch {
                println!("  {switch:?}");
            }
        }
    }

    fn name(&self) -> String {
        "Supervisor".to_string()
    }

    fn fresh(&self) -> Box<dyn Executor> {
        Box::new(Self { id: 0 })
    }
}

fn main() {
    let mut runner = Runner::new();
    // Standing still is what's safe, and no command is good for over 100 ms.
    Orchestrator::new("control", VELOCITY, 0.0, Duration::from_millis(100))
        .with(Proportional::default().boxed())
        .with(Searching::default().boxed())
        .selected("proportional")
        .add_to(&mut runner);
    runner.add_executor(Plant { id: 0 }.boxed());
    runner.add_executor(Supervisor { id: 0 }.boxed());
    runner.run_all();
    std::thread::sleep(Duration::from_secs(4));
    runner.stop();
    runner.join_all();
}
